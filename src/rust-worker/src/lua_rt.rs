// LuaJIT bridge: loads the production weread Lua modules (crypto, reader_state,
// protocol, annotation_source, content, annotations) through mlua, same as
// weread_desktop.lua_runtime() does with lupa.
use mlua::{Function, Lua, MultiValue, Table, Value};
use serde_json::{Map, Number, Value as Json};
use std::fs;
use std::path::Path;

pub fn json_to_lua(lua: &Lua, v: &Json) -> mlua::Result<Value> {
    match v {
        Json::Null => Ok(Value::Nil),
        Json::Bool(b) => Ok(Value::Boolean(*b)),
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Value::Integer(i))
            } else {
                Ok(Value::Number(n.as_f64().unwrap_or(0.0)))
            }
        }
        Json::String(s) => Ok(Value::String(lua.create_string(s.as_bytes())?)),
        Json::Array(items) => {
            let t = lua.create_table()?;
            for (i, item) in items.iter().enumerate() {
                t.raw_set(i + 1, json_to_lua(lua, item)?)?;
            }
            Ok(Value::Table(t))
        }
        Json::Object(map) => {
            let t = lua.create_table()?;
            for (k, item) in map {
                t.raw_set(k.as_str(), json_to_lua(lua, item)?)?;
            }
            Ok(Value::Table(t))
        }
    }
}

fn num_json(v: Value) -> Json {
    match v {
        Value::Integer(i) => Json::Number(Number::from(i)),
        Value::Number(f) => Number::from_f64(f).map(Json::Number).unwrap_or(Json::Null),
        _ => Json::Null,
    }
}

pub fn lua_to_json(v: Value) -> Json {
    match v {
        Value::Nil => Json::Null,
        Value::Boolean(b) => Json::Bool(b),
        Value::Integer(_) | Value::Number(_) => num_json(v),
        Value::String(s) => Json::String(String::from_utf8_lossy(&s.as_bytes()).into_owned()),
        Value::Table(t) => {
            let mut pairs: Vec<(Value, Value)> = Vec::new();
            for pair in t.pairs::<Value, Value>() {
                match pair {
                    Ok((k, val)) => pairs.push((k, val)),
                    Err(_) => return Json::Null,
                }
            }
            if pairs.is_empty() {
                return Json::Array(Vec::new());
            }
            let all_int = pairs.iter().all(|(k, _)| matches!(k, Value::Integer(_)));
            if all_int {
                let mut nums: Vec<(i64, Json)> = pairs
                    .into_iter()
                    .map(|(k, val)| {
                        let idx = match k {
                            Value::Integer(i) => i,
                            _ => 0,
                        };
                        (idx, lua_to_json(val))
                    })
                    .collect();
                nums.sort_by_key(|(i, _)| *i);
                Json::Array(nums.into_iter().map(|(_, v)| v).collect())
            } else {
                let mut map = Map::new();
                for (k, val) in pairs {
                    let key = match k {
                        Value::String(s) => String::from_utf8_lossy(&s.as_bytes()).into_owned(),
                        Value::Integer(i) => i.to_string(),
                        Value::Number(f) => f.to_string(),
                        _ => continue,
                    };
                    map.insert(key, lua_to_json(val));
                }
                Json::Object(map)
            }
        }
        _ => Json::Null,
    }
}

fn first_string(v: Value) -> Option<String> {
    match v {
        Value::String(s) => Some(String::from_utf8_lossy(&s.as_bytes()).into_owned()),
        _ => None,
    }
}

pub fn load_lua(plugin_dir: &Path) -> Result<Lua, String> {
    let lib_dir = plugin_dir.join("weread").join("lib");
    let lua = Lua::new();
    let _ = lua.set_memory_limit(256 * 1024 * 1024);
    let decode = lua
        .create_function(|lua, raw: mlua::String| -> mlua::Result<Value> {
            let bytes = raw.as_bytes().to_vec();
            let v: Json = serde_json::from_slice(&bytes)
                .map_err(|e| mlua::Error::RuntimeError(format!("json decode: {e}")))?;
            json_to_lua(lua, &v)
        })
        .map_err(|e| e.to_string())?;
    lua.globals()
        .set("_weread_json_decode", decode)
        .map_err(|e| e.to_string())?;
    lua.load(r#"
package.loaded["json"] = {decode=function(v) return _weread_json_decode(v) end}
package.loaded["bit"] = require("bit")
package.loaded["logger"] = {dbg=function() end, info=function() end, warn=function() end, err=function() end}
package.loaded["weread.lib.logger"] = package.loaded["logger"]
"#).exec().map_err(|e| format!("lua shim: {e}"))?;
    for module in [
        "crypto",
        "reader_state",
        "protocol",
        "annotation_source",
        "content",
        "annotations",
    ] {
        let path = lib_dir.join(format!("{module}.lua"));
        let source =
            fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let chunk =
            format!("package.loaded[\"weread.lib.{module}\"] = (function()\n{source}\nend)()");
        lua.load(&chunk)
            .set_name(format!("@weread.lib.{module}"))
            .exec()
            .map_err(|e| format!("load {module}: {e}"))?;
    }
    lua.load(r#"
local W = require("weread.lib.protocol")
local C = require("weread.lib.content")
local A = require("weread.lib.annotations")
local R = require("weread.lib.reader_state")
_EXPORT = {
  e=function(v) return W.e(v) end,
  make_content_params=function(b,c,ps,style,ct) return W.make_content_params(b,c,ps,{style=style,ct=ct}) end,
  decode_shards=function(a,b,c) return C.decode_content_shards(a,b,c) end,
  decode_shard=function(a) return C.decode_content_shard(a) end,
  sanitize_css=function(css) return C.sanitize_book_css(css) end,
  txt_to_xhtml=function(text) return C.txt_to_xhtml(text) end,
  reader_state=function(text) return R.extract(text, function(v) return require("json").decode(v) end) end,
  inject=function(xhtml, ul, reviews, book) return A.process(xhtml, ul, reviews, book) end,
  audit=function(xhtml, ul, reviews, book) if not A.audit then return nil end return A.audit(xhtml, ul, reviews, book) end,
  urlencode=function(v) return W.urlencode(v) end,
  reader_url=function(b,c) return W.reader_url(b,c) end,
}
"#).exec().map_err(|e| format!("load export: {e}"))?;
    Ok(lua)
}

fn export_fn(lua: &Lua, name: &str) -> Result<Function, String> {
    let export: Table = lua.globals().get("_EXPORT").map_err(|e| e.to_string())?;
    export.get(name).map_err(|e| format!("_EXPORT.{name}: {e}"))
}

pub fn reader_url(lua: &Lua, book_id: &str, chapter_uid: Option<&str>) -> Result<String, String> {
    let f = export_fn(lua, "reader_url")?;
    let r: MultiValue = match chapter_uid {
        Some(uid) => f.call((book_id, uid)).map_err(|e| e.to_string())?,
        None => f.call((book_id, Value::Nil)).map_err(|e| e.to_string())?,
    };
    let vals: Vec<Value> = r.into_iter().collect();
    vals.first()
        .and_then(|v| match v {
            Value::String(s) => Some(String::from_utf8_lossy(&s.as_bytes()).into_owned()),
            _ => None,
        })
        .ok_or_else(|| "reader_url returned non-string".to_string())
}

pub fn make_content_params(
    lua: &Lua,
    book_id: &str,
    uid: &str,
    psvts: &str,
    style: bool,
    ct: i64,
) -> Result<Json, String> {
    let f = export_fn(lua, "make_content_params")?;
    let r: Value = f
        .call((book_id, uid, psvts, style, ct))
        .map_err(|e| e.to_string())?;
    Ok(lua_to_json(r))
}

pub fn decode_shards(lua: &Lua, a: &[u8], b: &[u8], c: &[u8]) -> Result<Json, String> {
    let f = export_fn(lua, "decode_shards")?;
    let sa = lua.create_string(a).map_err(|e| e.to_string())?;
    let sb = lua.create_string(b).map_err(|e| e.to_string())?;
    let sc = lua.create_string(c).map_err(|e| e.to_string())?;
    let r: MultiValue = f
        .call((sa, sb, sc))
        .map_err(|e| format!("Shard decode failed: {e}"))?;
    let vals: Vec<Value> = r.into_iter().collect();
    match vals.first() {
        Some(v) => match v {
            Value::String(s) => Ok(Json::String(
                String::from_utf8_lossy(&s.as_bytes()).into_owned(),
            )),
            other => Ok(lua_to_json(other.clone())),
        },
        None => Ok(Json::Null),
    }
}

pub fn decode_shard(lua: &Lua, a: &[u8]) -> Result<Json, String> {
    let f = export_fn(lua, "decode_shard")?;
    let sa = lua.create_string(a).map_err(|e| e.to_string())?;
    let r: MultiValue = f
        .call(sa)
        .map_err(|e| format!("Shard decode failed: {e}"))?;
    let vals: Vec<Value> = r.into_iter().collect();
    match vals.first() {
        Some(v) => match v {
            Value::String(s) => Ok(Json::String(
                String::from_utf8_lossy(&s.as_bytes()).into_owned(),
            )),
            other => Ok(lua_to_json(other.clone())),
        },
        None => Ok(Json::Null),
    }
}

pub struct SanitizedCss {
    pub css: Option<String>,
    pub values: usize,
}

pub fn sanitize_css(lua: &Lua, data: &[u8]) -> Option<SanitizedCss> {
    let f = export_fn(lua, "sanitize_css").ok()?;
    let sa = lua.create_string(data).ok()?;
    let r: MultiValue = f.call(sa).ok()?;
    let mut values = 0usize;
    let mut css: Option<String> = None;
    for v in r.into_iter() {
        values += 1;
        if css.is_none() {
            if let Value::String(s) = v {
                if let Ok(text) = std::str::from_utf8(&s.as_bytes()) {
                    if !text.trim().is_empty() {
                        css = Some(text.to_string());
                    }
                }
            }
        }
    }
    Some(SanitizedCss { css, values })
}

pub fn txt_to_xhtml(lua: &Lua, data: &[u8]) -> Result<String, String> {
    let f = export_fn(lua, "txt_to_xhtml")?;
    let s = lua.create_string(data).map_err(|e| e.to_string())?;
    let r: MultiValue = f.call(s).map_err(|e| e.to_string())?;
    let vals: Vec<Value> = r.into_iter().collect();
    let v = vals
        .first()
        .ok_or_else(|| "txt_to_xhtml returned nothing".to_string())?;
    first_string(v.clone()).ok_or_else(|| "txt_to_xhtml returned non-string".to_string())
}

pub fn reader_state(lua: &Lua, data: &[u8]) -> Result<Json, String> {
    let f = export_fn(lua, "reader_state")?;
    let s = lua.create_string(data).map_err(|e| e.to_string())?;
    let r: Value = f.call(s).map_err(|e| format!("reader_state: {e}"))?;
    Ok(lua_to_json(r))
}

pub fn inject(
    lua: &Lua,
    xhtml: &str,
    underlines: &Json,
    reviews: &Json,
    book_id: &str,
) -> Result<(String, String), String> {
    let f = export_fn(lua, "inject")?;
    let sx = lua
        .create_string(xhtml.as_bytes())
        .map_err(|e| e.to_string())?;
    let ul = json_to_lua(lua, underlines).map_err(|e| e.to_string())?;
    let rv = json_to_lua(lua, reviews).map_err(|e| e.to_string())?;
    let r: MultiValue = f
        .call((sx, ul, rv, book_id))
        .map_err(|e| format!("inject: {e}"))?;
    let vals: Vec<Value> = r.into_iter().collect();
    if vals.is_empty() {
        return Err("inject returned nothing".to_string());
    }
    let processed =
        first_string(vals[0].clone()).ok_or_else(|| "inject returned non-string".to_string())?;
    let css = if vals.len() > 1 {
        first_string(vals[1].clone()).unwrap_or_default()
    } else {
        String::new()
    };
    Ok((processed, css))
}

pub fn audit(
    lua: &Lua,
    xhtml: &str,
    rows: &Json,
    thought_map: &Json,
    book_id: &str,
) -> Result<Option<Vec<Json>>, String> {
    let f = export_fn(lua, "audit")?;
    let sx = lua
        .create_string(xhtml.as_bytes())
        .map_err(|e| e.to_string())?;
    let rows_lua = json_to_lua(lua, rows).map_err(|e| e.to_string())?;
    let map_lua = json_to_lua(lua, thought_map).map_err(|e| e.to_string())?;
    let r: Value = f
        .call((sx, rows_lua, map_lua, book_id))
        .map_err(|e| format!("audit: {e}"))?;
    match r {
        Value::Nil => Ok(None),
        Value::Table(_) => {
            let j = lua_to_json(r);
            match j {
                Json::Array(items) => Ok(Some(items)),
                _ => Err("audit returned non-list".to_string()),
            }
        }
        _ => Err("audit returned non-table".to_string()),
    }
}

pub fn e_value(lua: &Lua, value: &str) -> Result<String, String> {
    let f = export_fn(lua, "e")?;
    let r: MultiValue = f.call(value).map_err(|e| e.to_string())?;
    let vals: Vec<Value> = r.into_iter().collect();
    vals.first()
        .and_then(|v| first_string(v.clone()))
        .ok_or_else(|| "e() returned non-string".to_string())
}

pub fn urlencode(lua: &Lua, value: &str) -> Result<String, String> {
    let f = export_fn(lua, "urlencode")?;
    let r: MultiValue = f.call(value).map_err(|e| e.to_string())?;
    let vals: Vec<Value> = r.into_iter().collect();
    vals.first()
        .and_then(|v| first_string(v.clone()))
        .ok_or_else(|| "urlencode returned non-string".to_string())
}
