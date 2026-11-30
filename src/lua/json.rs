use mlua::{Error, Lua, Table, Value};
use serde_json::{Map, Number, Value as Json};

const MAX_DEPTH: usize = 64;
const ARRAY_MARKER: &str = "tvi.json.array";
const NULL: mlua::LightUserData = mlua::LightUserData(std::ptr::null_mut());

pub(super) fn install(lua: &Lua, tvi: &Table) -> mlua::Result<()> {
    lua.set_named_registry_value(ARRAY_MARKER, lua.create_table()?)?;
    let api = lua.create_table()?;
    api.set("null", NULL)?;
    api.set(
        "encode",
        lua.create_function(|lua, value: Value| {
            let marker = lua.named_registry_value::<Table>(ARRAY_MARKER)?;
            let value = from_lua(value, &marker, 0)?;
            serde_json::to_string(&value).map_err(Error::external)
        })?,
    )?;
    api.set(
        "decode",
        lua.create_function(|lua, input: mlua::String| {
            let marker = lua.named_registry_value::<Table>(ARRAY_MARKER)?;
            let value = serde_json::from_slice(&input.as_bytes()).map_err(Error::external)?;
            to_lua(lua, value, &marker, 0)
        })?,
    )?;
    tvi.set("json", api)
}

fn check_depth(depth: usize) -> mlua::Result<()> {
    if depth > MAX_DEPTH {
        return Err(Error::runtime("JSON nesting exceeds 64 levels"));
    }
    Ok(())
}

fn from_lua(value: Value, marker: &Table, depth: usize) -> mlua::Result<Json> {
    check_depth(depth)?;
    Ok(match value {
        Value::Nil => Json::Null,
        Value::LightUserData(ptr) if ptr == NULL => Json::Null,
        Value::Boolean(value) => Json::Bool(value),
        Value::Integer(value) => value.into(),
        Value::Number(value) => Json::Number(
            Number::from_f64(value).ok_or_else(|| Error::runtime("non-finite JSON number"))?,
        ),
        Value::String(value) => Json::String(value.to_str()?.to_owned()),
        Value::Table(table) => {
            let mut object = Map::new();
            let mut count = 0;
            let len = table.raw_len();
            for pair in table.pairs::<Value, Value>() {
                let (key, value) = pair?;
                match key {
                    Value::String(key) => {
                        object.insert(
                            key.to_str()?.to_owned(),
                            from_lua(value, marker, depth + 1)?,
                        );
                    }
                    Value::Integer(index)
                        if index > 0 && usize::try_from(index).is_ok_and(|index| index <= len) =>
                    {
                        count += 1;
                    }
                    _ => return Err(Error::runtime("expected JSON object keys or a dense array")),
                }
            }
            if count > 0 || (object.is_empty() && table.metatable().as_ref() == Some(marker)) {
                if count != len || !object.is_empty() {
                    return Err(Error::runtime("expected a dense JSON array"));
                }
                Json::Array(
                    (1..=len)
                        .map(|index| from_lua(table.raw_get(index)?, marker, depth + 1))
                        .collect::<mlua::Result<_>>()?,
                )
            } else {
                Json::Object(object)
            }
        }
        _ => return Err(Error::runtime("value cannot be encoded as JSON")),
    })
}

fn to_lua(lua: &Lua, value: Json, marker: &Table, depth: usize) -> mlua::Result<Value> {
    check_depth(depth)?;
    Ok(match value {
        Json::Null => Value::LightUserData(NULL),
        Json::Bool(value) => Value::Boolean(value),
        Json::Number(value) => {
            if let Some(value) = value.as_i64() {
                Value::Integer(value)
            } else {
                Value::Number(
                    value
                        .as_f64()
                        .ok_or_else(|| Error::runtime("invalid JSON number"))?,
                )
            }
        }
        Json::String(value) => Value::String(lua.create_string(value)?),
        Json::Array(values) => {
            let array = lua.create_table_with_capacity(values.len(), 0)?;
            array.set_metatable(Some(marker.clone()))?;
            for (index, value) in values.into_iter().enumerate() {
                array.raw_set(index + 1, to_lua(lua, value, marker, depth + 1)?)?;
            }
            Value::Table(array)
        }
        Json::Object(values) => {
            let object = lua.create_table_with_capacity(0, values.len())?;
            for (key, value) in values {
                object.raw_set(key, to_lua(lua, value, marker, depth + 1)?)?;
            }
            Value::Table(object)
        }
    })
}
