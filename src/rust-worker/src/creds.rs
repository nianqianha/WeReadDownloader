// Credentials: Lua settings table + DPAPI-sealed session-cookies.json overlay.
// Mirrors weread_desktop.load_credentials() and weread_login persistence.
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const PROTECTED_MAGIC: &[u8] = b"WRDPA1\x00";

#[derive(Clone, Debug)]
pub struct Credentials {
    pub api_key: String,
    pub cookies: BTreeMap<String, String>,
    pub wr_ticket: String,
    pub wr_wrpa: String,
}

pub fn private_dir() -> PathBuf {
    if let Ok(v) = std::env::var("WEREAD_PRIVATE") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    let base = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default())
                .join("AppData")
                .join("Local")
        });
    base.join("WeReadDesktop")
}

pub fn settings_path() -> PathBuf {
    private_dir().join("weread-live-settings.lua")
}
pub fn cookie_state_path() -> PathBuf {
    private_dir().join("session-cookies.json")
}

fn lua_str(v: Value) -> String {
    match v {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn mlua_val_to_json(lua: &mlua::Lua, v: mlua::Value) -> Value {
    match v {
        mlua::Value::Nil => Value::Null,
        mlua::Value::Boolean(b) => Value::Bool(b),
        mlua::Value::Integer(i) => Value::Number(i.into()),
        mlua::Value::Number(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        mlua::Value::String(s) => {
            Value::String(String::from_utf8_lossy(&s.as_bytes()).into_owned())
        }
        mlua::Value::Table(t) => {
            let mut pairs: Vec<(mlua::Value, mlua::Value)> = Vec::new();
            for p in t.pairs::<mlua::Value, mlua::Value>() {
                match p {
                    Ok((k, val)) => pairs.push((k, val)),
                    Err(_) => return Value::Null,
                }
            }
            if pairs.is_empty() {
                return Value::Array(Vec::new());
            }
            if pairs
                .iter()
                .all(|(k, _)| matches!(k, mlua::Value::Integer(_)))
            {
                let mut nums: Vec<(i64, Value)> = pairs
                    .into_iter()
                    .map(|(k, val)| {
                        (
                            match k {
                                mlua::Value::Integer(i) => i,
                                _ => 0,
                            },
                            mlua_val_to_json(lua, val),
                        )
                    })
                    .collect();
                nums.sort_by_key(|(i, _)| *i);
                Value::Array(nums.into_iter().map(|(_, v)| v).collect())
            } else {
                let mut map = Map::new();
                for (k, val) in pairs {
                    let key = match k {
                        mlua::Value::String(s) => {
                            String::from_utf8_lossy(&s.as_bytes()).into_owned()
                        }
                        mlua::Value::Integer(i) => i.to_string(),
                        _ => continue,
                    };
                    map.insert(key, mlua_val_to_json(lua, val));
                }
                Value::Object(map)
            }
        }
        _ => Value::Null,
    }
}

pub fn load_session_payload(path: Option<&Path>) -> Value {
    let target = path.map(PathBuf::from).unwrap_or_else(cookie_state_path);
    let blob = match fs::read(&target) {
        Ok(b) => b,
        Err(_) => return Value::Object(Map::new()),
    };
    let plain = if blob.starts_with(PROTECTED_MAGIC) {
        match dpapi::unprotect(&blob[PROTECTED_MAGIC.len()..]) {
            Ok(p) => p,
            Err(_) => return Value::Object(Map::new()),
        }
    } else {
        blob
    };
    let state: Value = match serde_json::from_slice(&plain) {
        Ok(v) => v,
        Err(_) => return Value::Object(Map::new()),
    };
    let obj = match state.as_object() {
        Some(o) => o,
        None => return Value::Object(Map::new()),
    };
    let cookies = match obj.get("cookies").and_then(|c| c.as_object()) {
        Some(c) => {
            let mut m = Map::new();
            for (k, v) in c {
                m.insert(k.clone(), Value::String(lua_str(v.clone())));
            }
            m
        }
        None => return Value::Object(Map::new()),
    };
    let mut out = Map::new();
    out.insert("cookies".into(), Value::Object(cookies));
    out.insert(
        "api_key".into(),
        Value::String(
            obj.get("api_key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        ),
    );
    out.insert(
        "wr_ticket".into(),
        Value::String(
            obj.get("wr_ticket")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        ),
    );
    out.insert(
        "wr_wrpa".into(),
        Value::String(
            obj.get("wr_wrpa")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        ),
    );
    if let Some(acc) = obj.get("account") {
        if acc.is_object() {
            out.insert("account".into(), acc.clone());
        }
    }
    Value::Object(out)
}

pub fn save_session_payload(payload: &Value, path: Option<&Path>) -> Result<(), String> {
    let target = path.map(PathBuf::from).unwrap_or_else(cookie_state_path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let raw = serde_json::to_vec_pretty(payload).map_err(|e| e.to_string())?;
    let stored = dpapi::seal(&raw)?;
    static SAVE_LOCK: Mutex<()> = Mutex::new(());
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp = target.with_extension(format!("json.{}.{}.tmp", std::process::id(), nanos));
    fs::write(&temp, stored).map_err(|e| e.to_string())?;
    crate::util::restrict_acl(&temp, false);
    fs::rename(&temp, &target).map_err(|e| e.to_string())?;
    crate::util::restrict_acl(&target, false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn load_credentials() -> Result<Credentials, String> {
    let settings = settings_path();
    if !settings.is_file() {
        return Err(format!("Credential file not found: {}", settings.display()));
    }
    let raw = fs::read(&settings).map_err(|e| e.to_string())?;
    let needle = b"\nreturn {";
    let start = raw
        .windows(needle.len())
        .position(|w| w == needle)
        .ok_or_else(|| "Credential file has an unexpected format".to_string())?;
    let chunk = &raw[start + 1..];
    let lua = mlua::Lua::new();
    let table: mlua::Table = lua
        .load(chunk)
        .eval()
        .map_err(|e| format!("Credential file has an unexpected format: {e}"))?;
    let mut result = Credentials {
        api_key: String::new(),
        cookies: BTreeMap::new(),
        wr_ticket: String::new(),
        wr_wrpa: String::new(),
    };
    if let Ok(v) = table.get::<mlua::Value>("api_key") {
        result.api_key = lua_str(mlua_val_to_json(&lua, v));
    }
    if let Ok(mlua::Value::Table(t)) = table.get::<mlua::Value>("cookies") {
        for (k, val) in t.pairs::<mlua::Value, mlua::Value>().flatten() {
            let key = lua_str(mlua_val_to_json(&lua, k));
            if key.is_empty() {
                continue;
            }
            result
                .cookies
                .insert(key, lua_str(mlua_val_to_json(&lua, val)));
        }
    }
    for key in ["wr_ticket", "wr_wrpa"] {
        if let Ok(v) = table.get::<mlua::Value>(key) {
            let s = lua_str(mlua_val_to_json(&lua, v));
            if key == "wr_ticket" {
                result.wr_ticket = s;
            } else {
                result.wr_wrpa = s;
            }
        }
    }
    // Overlay: session overlay owns refreshed cookies and tickets; api_key stays from base.
    let stored = load_session_payload(None);
    if let Some(obj) = stored.as_object() {
        if let Some(c) = obj.get("cookies").and_then(|c| c.as_object()) {
            for (k, v) in c {
                result.cookies.insert(k.clone(), lua_str(v.clone()));
            }
        }
        for key in ["wr_ticket", "wr_wrpa"] {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
                if !s.is_empty() {
                    if key == "wr_ticket" {
                        result.wr_ticket = s.to_string();
                    } else {
                        result.wr_wrpa = s.to_string();
                    }
                }
            }
        }
    }
    if result.api_key.is_empty()
        || result
            .cookies
            .get("wr_skey")
            .map(|s| s.is_empty())
            .unwrap_or(true)
    {
        return Err("Private credentials need an API key and WeRead session".to_string());
    }
    Ok(result)
}

pub fn save_credentials(
    cookies: &BTreeMap<String, String>,
    api_key: &str,
    wr_ticket: &str,
    wr_wrpa: &str,
    account: Option<Value>,
) -> Result<(), String> {
    let mut payload = Map::new();
    let mut c = Map::new();
    for (k, v) in cookies {
        c.insert(k.clone(), Value::String(v.clone()));
    }
    payload.insert("cookies".into(), Value::Object(c));
    payload.insert("api_key".into(), Value::String(api_key.to_string()));
    payload.insert("wr_ticket".into(), Value::String(wr_ticket.to_string()));
    payload.insert("wr_wrpa".into(), Value::String(wr_wrpa.to_string()));
    if let Some(acc) = account {
        payload.insert("account".into(), acc);
    }
    save_session_payload(&Value::Object(payload), None)
}

pub fn clear_saved_session() -> bool {
    fs::remove_file(cookie_state_path()).is_ok()
}

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const c_void,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const c_void,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    const UI_FORBIDDEN: u32 = 0x01;

    pub fn seal(plain: &[u8]) -> Result<Vec<u8>, String> {
        if plain.is_empty() {
            return Ok(Vec::new());
        }
        unsafe {
            let input = DataBlob {
                cb_data: plain.len() as u32,
                pb_data: plain.as_ptr() as *mut u8,
            };
            let mut output = DataBlob {
                cb_data: 0,
                pb_data: std::ptr::null_mut(),
            };
            let desc: Vec<u16> = "WereReadDesktop"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let ok = CryptProtectData(
                &input,
                desc.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                UI_FORBIDDEN,
                &mut output,
            );
            if ok == 0 {
                return Err("DPAPI CryptProtectData failed".to_string());
            }
            let slice =
                std::slice::from_raw_parts(output.pb_data, output.cb_data as usize).to_vec();
            LocalFree(output.pb_data as *mut c_void);
            Ok([b"WRDPA1\x00".as_slice(), &slice].concat())
        }
    }

    pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
        if blob.is_empty() {
            return Ok(Vec::new());
        }
        unsafe {
            let input = DataBlob {
                cb_data: blob.len() as u32,
                pb_data: blob.as_ptr() as *mut u8,
            };
            let mut output = DataBlob {
                cb_data: 0,
                pb_data: std::ptr::null_mut(),
            };
            let ok = CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                UI_FORBIDDEN,
                &mut output,
            );
            if ok == 0 {
                return Err("DPAPI CryptUnprotectData failed".to_string());
            }
            let slice =
                std::slice::from_raw_parts(output.pb_data, output.cb_data as usize).to_vec();
            LocalFree(output.pb_data as *mut c_void);
            Ok(slice)
        }
    }
}

#[cfg(not(windows))]
mod dpapi {
    pub fn seal(plain: &[u8]) -> Result<Vec<u8>, String> {
        Ok(plain.to_vec())
    }
    pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
        Ok(blob.to_vec())
    }
}
