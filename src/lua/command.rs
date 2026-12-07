use std::{
    collections::{HashMap, hash_map::Entry},
    rc::Weak,
};

use mlua::{Error, Function, Lua, MultiValue, RegistryKey, Table, Value};

use super::{Runtime, State, live_state, log_failure, lua_diagnostic};
use crate::app::is_builtin_command;

#[derive(Default)]
pub(super) struct Commands(HashMap<String, Command>);

struct Command {
    callback: RegistryKey,
    applies_to_markdown: bool,
}

pub(super) fn install(lua: &Lua, tvi: &Table, state: Weak<State>) -> mlua::Result<()> {
    let commands = lua.create_table()?;
    commands.set(
        "add",
        lua.create_function(move |lua, mut args: MultiValue| {
            let Some(Value::String(name)) = args.pop_front() else {
                return Err(Error::runtime("command name must be a string"));
            };
            let name = name.to_str()?;
            if name.is_empty()
                || name
                    .chars()
                    .any(|ch| ch == ':' || ch.is_whitespace() || ch.is_control())
            {
                return Err(Error::runtime(
                    "command name must be a single word without ':'",
                ));
            }
            if is_builtin_command(&name) {
                return Err(Error::runtime(format!("built-in command: {name}")));
            }
            let Some(Value::Function(callback)) = args.pop_front() else {
                return Err(Error::runtime("command callback must be a function"));
            };
            let applies_to_markdown = match args.pop_front() {
                None | Some(Value::Nil) => true,
                Some(Value::Table(opts)) => applies_to_markdown(&opts)?,
                _ => return Err(Error::runtime("command options must be a table")),
            };
            if !args.is_empty() {
                return Err(Error::runtime(
                    "command.add accepts at most three arguments",
                ));
            }
            let state = live_state(&state)?;
            match state.commands.borrow_mut().0.entry(name.to_owned()) {
                Entry::Occupied(_) => Err(Error::runtime(format!(
                    "command already registered: {name}"
                ))),
                Entry::Vacant(entry) => {
                    entry.insert(Command {
                        callback: lua.create_registry_value(callback)?,
                        applies_to_markdown,
                    });
                    Ok(())
                }
            }
        })?,
    )?;
    tvi.set("command", commands)
}

fn applies_to_markdown(opts: &Table) -> mlua::Result<bool> {
    let array_error = || Error::runtime("document_types must be an array of 'md'");
    let types = match opts.raw_get("document_types")? {
        Value::Nil => return Ok(true),
        Value::Table(types) => types,
        _ => return Err(array_error()),
    };
    let len = types.raw_len();
    let mut count = 0;
    for pair in types.pairs::<Value, Value>() {
        let (index, value) = pair?;
        if !matches!(index, Value::Integer(index) if index > 0 && usize::try_from(index).is_ok_and(|i| i <= len))
        {
            return Err(array_error());
        }
        let Value::String(value) = value else {
            return Err(array_error());
        };
        if &*value.to_str()? != "md" {
            return Err(array_error());
        }
        count += 1;
    }
    if count != len {
        return Err(array_error());
    }
    Ok(count != 0)
}

impl Runtime {
    /// Return false if no registered command applies to this input and document.
    pub(crate) fn run_command(&self, name: &str) -> Result<bool, String> {
        self.call_command(name).map_err(|error| {
            log_failure("command", "continue", &error, None);
            lua_diagnostic(&error, None)
        })
    }

    fn call_command(&self, name: &str) -> mlua::Result<bool> {
        let callback = {
            let commands = self.state.commands.borrow();
            let Some(command) = commands
                .0
                .get(name)
                .filter(|command| command.applies_to_markdown)
            else {
                return Ok(false);
            };
            self.lua.registry_value::<Function>(&command.callback)?
        };
        callback.call::<()>(())?;
        Ok(true)
    }
}
