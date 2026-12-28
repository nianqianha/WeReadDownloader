// Credentials: Lua settings table + DPAPI-sealed session-cookies.json overlay.
// Mirrors weread_desktop.load_credentials() and weread_login persistence.
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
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
    } else if cfg!(windows) {
        // Windows 上会话文件必须经过 DPAPI 封装；明文内容即使是合法 JSON 也不接受。
        return Value::Object(Map::new());
    } else {
        // 非 Windows 没有 DPAPI，仅接受结构受约束的明文 JSON（见下方校验）。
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
                let Value::String(text) = v else {
                    return Value::Object(Map::new());
                };
                m.insert(k.clone(), Value::String(text.clone()));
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
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut temp_file = options.open(&temp).map_err(|e| e.to_string())?;
    if !crate::util::restrict_acl(&temp, false) {
        let _ = fs::remove_file(&temp);
        return Err("could not restrict credential temp-file permissions".to_string());
    }
    temp_file.write_all(&stored).map_err(|e| e.to_string())?;
    temp_file.flush().map_err(|e| e.to_string())?;
    drop(temp_file);
    fs::rename(&temp, &target).map_err(|e| e.to_string())?;
    if !crate::util::restrict_acl(&target, false) {
        return Err("could not restrict credential file permissions".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    Str(String),
    Table(BTreeMap<String, SettingValue>),
}

fn tokenize(text: &str) -> Result<Vec<String>, String> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            let mut ok = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    ok = true;
                    break;
                }
                i += 1;
            }
            if !ok {
                return Err("Unsupported settings string".into());
            }
            tokens.push(text[start..i].to_string());
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(text[start..i].to_string());
            continue;
        }
        if b"{}[]=,;".contains(&b) {
            tokens.push((b as char).to_string());
            i += 1;
            continue;
        }
        return Err("Unsupported settings syntax".into());
    }
    Ok(tokens)
}

fn parse_string_token(tok: &str) -> Result<String, String> {
    let bytes = tok.as_bytes();
    if bytes.len() < 2 || (bytes[0] != b'"' && bytes[0] != b'\'') {
        return Err("Unsupported settings string".into());
    }
    let quote = bytes[0];
    let inner = &tok[1..tok.len() - 1];
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let esc = chars.next().ok_or("Unsupported settings string")?;
            match esc {
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                '"' => out.push('"'),
                'a' => out.push('\x07'),
                'b' => out.push('\x08'),
                'f' => out.push('\x0c'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'v' => out.push('\x0b'),
                _ => return Err("Unsupported settings string".into()),
            }
        } else if ch == quote as char {
            return Err("Unsupported settings string".into());
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_table(
    tokens: &[String],
    idx: &mut usize,
    depth: usize,
) -> Result<BTreeMap<String, SettingValue>, String> {
    if depth > 16 {
        return Err("Settings table is too deeply nested".into());
    }
    if tokens.get(*idx).map(|s| s.as_str()) != Some("{") {
        return Err("Malformed settings table".into());
    }
    *idx += 1;
    let mut result = BTreeMap::new();
    while *idx < tokens.len() && tokens[*idx] != "}" {
        let key_tok = tokens.get(*idx).ok_or("Malformed settings table")?;
        let key = if key_tok == "[" {
            *idx += 1;
            let s = parse_string_token(tokens.get(*idx).ok_or("Malformed settings table")?)?;
            *idx += 1;
            if tokens.get(*idx).map(|s| s.as_str()) != Some("]") {
                return Err("Malformed settings table".into());
            }
            *idx += 1;
            s
        } else {
            if !key_tok.chars().enumerate().all(|(i, c)| {
                c == '_' || c.is_ascii_alphanumeric() && (i > 0 || !c.is_ascii_digit())
            }) || key_tok.is_empty()
            {
                return Err("Unsupported settings key".into());
            }
            let k = key_tok.clone();
            *idx += 1;
            k
        };
        if tokens.get(*idx).map(|s| s.as_str()) != Some("=") {
            return Err("Malformed settings table".into());
        }
        *idx += 1;
        let val_tok = tokens.get(*idx).ok_or("Malformed settings table")?;
        let value = if val_tok == "{" {
            SettingValue::Table(parse_table(tokens, idx, depth + 1)?)
        } else {
            let s = parse_string_token(val_tok)?;
            *idx += 1;
            SettingValue::Str(s)
        };
        result.insert(key, value);
        if *idx < tokens.len() && (tokens[*idx] == "," || tokens[*idx] == ";") {
            *idx += 1;
        } else if *idx >= tokens.len() || tokens[*idx] != "}" {
            return Err("Missing settings separator".into());
        }
    }
    if tokens.get(*idx).map(|s| s.as_str()) != Some("}") {
        return Err("Malformed settings table".into());
    }
    *idx += 1;
    Ok(result)
}

pub fn parse_settings_literal(text: &str) -> Result<BTreeMap<String, SettingValue>, String> {
    let tokens = tokenize(text)?;
    let mut idx = 0usize;
    let result = parse_table(&tokens, &mut idx, 0)?;
    if idx != tokens.len() {
        return Err("Unexpected text after settings table".into());
    }
    Ok(result)
}

#[derive(Clone, Debug, Default)]
pub struct BaseSettings {
    pub api_key: String,
    pub cookies: BTreeMap<String, String>,
    pub wr_ticket: String,
    pub wr_wrpa: String,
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
    let text = std::str::from_utf8(&raw[start + 8..])
        .map_err(|_| "Credential file is not valid UTF-8".to_string())?;
    let table = parse_settings_literal(text)
        .map_err(|e| format!("Credential file has an unexpected format: {e}"))?;
    let mut result = Credentials {
        api_key: String::new(),
        cookies: BTreeMap::new(),
        wr_ticket: String::new(),
        wr_wrpa: String::new(),
    };
    if let Some(SettingValue::Str(s)) = table.get("api_key") {
        result.api_key = s.clone();
    }
    if let Some(SettingValue::Table(t)) = table.get("cookies") {
        for (key, val) in t {
            if let SettingValue::Str(s) = val {
                result.cookies.insert(key.clone(), s.clone());
            }
        }
    }
    for key in ["wr_ticket", "wr_wrpa"] {
        if let Some(SettingValue::Str(s)) = table.get(key) {
            if key == "wr_ticket" {
                result.wr_ticket = s.clone();
            } else {
                result.wr_wrpa = s.clone();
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
    // Full local sign-out: remove both the sealed overlay and the legacy Lua
    // base file so no api_key or session cookie survives.
    let mut removed = fs::remove_file(cookie_state_path()).is_ok();
    if fs::remove_file(settings_path()).is_ok() {
        removed = true;
    }
    removed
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

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn settings_literal_rejects_lua_code() {
        let ok = r#"{ api_key = "wrk-fake-0000000000000000", cookies = { ["wr_skey"] = "v" } }"#;
        let parsed = parse_settings_literal(ok).unwrap();
        assert!(
            matches!(parsed.get("api_key"), Some(SettingValue::Str(s)) if s == "wrk-fake-0000000000000000")
        );
        assert!(parse_settings_literal(r#"{ os.execute("calc") }"#).is_err());
        assert!(parse_settings_literal(r#"{ api_key = "x" .. "y" }"#).is_err());
    }
}
