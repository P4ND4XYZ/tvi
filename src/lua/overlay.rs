use std::{
    cell::Ref,
    rc::{Rc, Weak},
};

use mlua::{Error, Lua, Table, UserData, UserDataMethods, Value};

use super::{Runtime, State, live_state};
use crate::ui::overlay::{Anchor, Options, Overlay};

pub(super) struct Active {
    overlay: Overlay,
    token: Rc<()>,
}

struct Handle {
    state: Weak<State>,
    token: Rc<()>,
}

impl UserData for Handle {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("update", |_, handle, table: Table| {
            let state = live_state(&handle.state)?;
            let mut active = state.overlay.borrow_mut();
            let active = active
                .as_mut()
                .filter(|active| Rc::ptr_eq(&active.token, &handle.token))
                .ok_or_else(|| Error::runtime("overlay is closed"))?;
            active.overlay.update(options(&table)?);
            Ok(())
        });
        methods.add_method("close", |_, handle, ()| {
            if let Some(state) = handle.state.upgrade() {
                let mut active = state.overlay.borrow_mut();
                if active
                    .as_ref()
                    .is_some_and(|active| Rc::ptr_eq(&active.token, &handle.token))
                {
                    *active = None;
                }
            }
            Ok(())
        });
    }
}

pub(super) fn install(lua: &Lua, ui: &Table, state: Weak<State>) -> mlua::Result<()> {
    ui.set(
        "open_overlay",
        lua.create_function(move |_, table: Table| {
            let state = live_state(&state)?;
            let mut active = state.overlay.borrow_mut();
            if active.is_some() {
                return Err(Error::runtime("an overlay is already open"));
            }
            let overlay = Overlay::new(options(&table)?);
            let token = Rc::new(());
            *active = Some(Active {
                overlay,
                token: Rc::clone(&token),
            });
            Ok(Handle {
                state: Rc::downgrade(&state),
                token,
            })
        })?,
    )
}

fn options(table: &Table) -> mlua::Result<Options> {
    let anchor = match table.raw_get("anchor")? {
        Value::Nil => None,
        Value::String(anchor) => Some(match &*anchor.to_str()? {
            "top_left" => Anchor::TopLeft,
            "top_right" => Anchor::TopRight,
            "bottom_left" => Anchor::BottomLeft,
            "bottom_right" => Anchor::BottomRight,
            _ => return Err(Error::runtime("unknown overlay anchor")),
        }),
        _ => return Err(Error::runtime("anchor must be a string")),
    };
    let border = match table.raw_get("border")? {
        Value::Nil => None,
        Value::Boolean(border) => Some(border),
        _ => return Err(Error::runtime("border must be a boolean")),
    };
    let title = match table.raw_get("title")? {
        Value::Nil => None,
        Value::String(title) => Some(title.to_str()?.to_owned()),
        _ => return Err(Error::runtime("title must be a string")),
    };
    let lines = match table.raw_get("lines")? {
        Value::Nil => None,
        Value::Table(lines) => {
            let len = lines.raw_len();
            let mut count = 0;
            for pair in lines.pairs::<Value, Value>() {
                let (index, value) = pair?;
                if !matches!(index, Value::Integer(index) if index > 0 && usize::try_from(index).is_ok_and(|i| i <= len))
                    || !matches!(value, Value::String(_))
                {
                    return Err(Error::runtime("lines must be an array of strings"));
                }
                count += 1;
            }
            if count != len {
                return Err(Error::runtime("lines must be a dense array of strings"));
            }
            Some(
                (1..=len)
                    .map(|index| Ok(lines.raw_get::<mlua::String>(index)?.to_str()?.to_owned()))
                    .collect::<mlua::Result<_>>()?,
            )
        }
        _ => return Err(Error::runtime("lines must be an array of strings")),
    };
    Ok(Options {
        anchor,
        border,
        title,
        lines,
    })
}

impl Runtime {
    pub(crate) fn overlay(&self) -> Option<Ref<'_, Overlay>> {
        Ref::filter_map(self.state.overlay.borrow(), |active| {
            active.as_ref().map(|active| &active.overlay)
        })
        .ok()
    }
}
