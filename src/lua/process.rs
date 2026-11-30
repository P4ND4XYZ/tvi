use std::{
    path::Path,
    rc::{Rc, Weak},
};

use mlua::{Function, Lua, RegistryKey, Table, UserData, UserDataMethods};

use super::{Runtime, State, live_state, log_failure};
use crate::process::{
    self,
    jobs::{Child, Event, RequestError},
};

const MAX_CHILDREN: usize = 16;
const CALLBACKS_PER_CHILD: usize = 8;

#[derive(Default)]
pub(super) struct Children {
    active: Vec<Active>,
}

struct Active {
    child: Child,
    token: Rc<()>,
    callbacks: Callbacks,
}

impl Drop for Children {
    fn drop(&mut self) {
        for active in &self.active {
            active.child.terminate();
        }
        // Child drops disconnect the event queues, stop pipe I/O and join workers.
    }
}

#[derive(Default)]
struct Callbacks {
    stdout: Option<RegistryKey>,
    stderr: Option<RegistryKey>,
    error: Option<RegistryKey>,
    exit: Option<RegistryKey>,
}

impl Callbacks {
    fn new(lua: &Lua, opts: &Table) -> mlua::Result<Self> {
        let callback = |name| {
            opts.raw_get::<Option<Function>>(name)?
                .map(|function| lua.create_registry_value(function))
                .transpose()
        };
        Ok(Self {
            stdout: callback("on_stdout")?,
            stderr: callback("on_stderr")?,
            error: callback("on_error")?,
            exit: callback("on_exit")?,
        })
    }

    fn get(&self, event: &Event) -> Option<&RegistryKey> {
        match event {
            Event::Stdout(_) => self.stdout.as_ref(),
            Event::Stderr(_) => self.stderr.as_ref(),
            Event::Error(..) => self.error.as_ref(),
            Event::Exit { .. } => self.exit.as_ref(),
        }
    }
}

struct Handle {
    state: Weak<State>,
    token: Rc<()>,
}

impl Handle {
    fn with_child<T>(&self, f: impl FnOnce(&Child) -> T) -> Option<T> {
        let state = self.state.upgrade()?;
        let children = state.children.borrow();
        let active = children
            .active
            .iter()
            .find(|active| Rc::ptr_eq(&active.token, &self.token))?;
        Some(f(&active.child))
    }
}

impl UserData for Handle {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("write", |_, handle, data: mlua::String| {
            let result = handle
                .with_child(|child| child.write(&data.as_bytes()))
                .unwrap_or(Err(RequestError::Closed));
            Ok(match result {
                Ok(()) => (true, None),
                Err(error) => (false, Some(error.message())),
            })
        });
        methods.add_method("close_stdin", |_, handle, ()| {
            handle.with_child(Child::close_stdin);
            Ok(())
        });
        methods.add_method("terminate", |_, handle, ()| {
            handle.with_child(Child::terminate);
            Ok(())
        });
    }
}

pub(super) fn install(lua: &Lua, tvi: &Table, state: Weak<State>) -> mlua::Result<()> {
    let api = lua.create_table()?;
    api.set(
        "run",
        lua.create_function(|lua, (program, opts): (String, Table)| {
            let args: Vec<String> = opts.get::<Option<_>>("args")?.unwrap_or_default();
            let cwd: Option<String> = opts.get("cwd")?;
            match process::run(&program, &args, cwd.as_deref().map(Path::new)) {
                Ok(output) => {
                    let result = lua.create_table()?;
                    result.set("stdout", lua.create_string(&output.stdout)?)?;
                    result.set("ok", output.status.success())?;
                    result.set("code", output.status.code())?;
                    Ok((Some(result), None))
                }
                Err(error) => Ok((
                    None,
                    Some(failure(lua, error.kind, &error.source.to_string())?),
                )),
            }
        })?,
    )?;
    api.set(
        "spawn",
        lua.create_function(move |lua, (program, opts): (String, Option<Table>)| {
            let state = live_state(&state)?;
            if state.children.borrow().active.len() >= MAX_CHILDREN {
                return Ok((
                    None,
                    Some(failure(lua, "spawn", "too many managed children")?),
                ));
            }
            let (args, cwd, callbacks) = match opts {
                Some(opts) => (
                    opts.raw_get::<Option<Vec<String>>>("args")?
                        .unwrap_or_default(),
                    opts.raw_get::<Option<String>>("cwd")?,
                    Callbacks::new(lua, &opts)?,
                ),
                None => (Vec::new(), None, Callbacks::default()),
            };
            let token = Rc::new(());
            let handle = lua.create_userdata(Handle {
                state: Rc::downgrade(&state),
                token: Rc::clone(&token),
            })?;
            let child = match process::jobs::spawn(&program, &args, cwd.as_deref().map(Path::new)) {
                Ok(child) => child,
                Err(error) => {
                    drop(callbacks);
                    lua.expire_registry_values();
                    return Ok((
                        None,
                        Some(failure(lua, error.kind, &error.source.to_string())?),
                    ));
                }
            };
            state.children.borrow_mut().active.push(Active {
                child,
                token,
                callbacks,
            });
            Ok((Some(handle), None))
        })?,
    )?;
    tvi.set("process", api)
}

fn failure(lua: &Lua, kind: &str, message: &str) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set("kind", kind)?;
    table.set("message", message)?;
    Ok(table)
}

impl Runtime {
    pub(crate) fn poll_processes(&self) -> bool {
        let tokens: Vec<_> = self
            .state
            .children
            .borrow()
            .active
            .iter()
            .map(|active| Rc::clone(&active.token))
            .collect();
        let mut redraw = false;
        for token in tokens {
            for _ in 0..CALLBACKS_PER_CHILD {
                let Some((event, callback)) = self.next_process_event(&token) else {
                    break;
                };
                if let Some(callback) = callback {
                    let result = callback.and_then(|callback| self.call_process(&callback, event));
                    if let Err(error) = result {
                        log_failure("process_event", "continue", &error, None);
                        self.state.host.notify("tvi.process: callback failed");
                    }
                    redraw = true;
                }
            }
        }
        self.lua.expire_registry_values();
        redraw
    }

    fn next_process_event(
        &self,
        token: &Rc<()>,
    ) -> Option<(Event, Option<mlua::Result<Function>>)> {
        let mut children = self.state.children.borrow_mut();
        let index = children
            .active
            .iter()
            .position(|active| Rc::ptr_eq(&active.token, token))?;
        let active = &children.active[index];
        let event = active.child.try_event()?;
        let callback = active
            .callbacks
            .get(&event)
            .map(|key| self.lua.registry_value(key));
        if matches!(event, Event::Exit { .. }) {
            children.active.remove(index).child.detach_finished();
        }
        Some((event, callback))
    }

    fn call_process(&self, callback: &Function, event: Event) -> mlua::Result<()> {
        match event {
            Event::Stdout(bytes) | Event::Stderr(bytes) => {
                callback.call(self.lua.create_string(bytes)?)
            }
            Event::Error(kind, error) => {
                callback.call(failure(&self.lua, kind, &error.to_string())?)
            }
            Event::Exit { status, terminated } => {
                let value = self.lua.create_table()?;
                value.set(
                    "ok",
                    !terminated && status.is_some_and(|status| status.success()),
                )?;
                value.set("code", status.and_then(|status| status.code()))?;
                value.set("terminated", terminated)?;
                callback.call(value)
            }
        }
    }
}
