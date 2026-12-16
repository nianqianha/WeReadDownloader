// Credential settings (weread/first_run.py + read-only DPAPI session status).
use crate::core;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const PROTECTED_MAGIC: &[u8] = b"WRDPA1\x00";

pub fn settings_path() -> PathBuf {
    core::private_dir().join("weread-live-settings.lua")
}

pub fn session_path() -> PathBuf {
    core::private_dir().join("session-cookies.json")
}

pub fn lua_quote(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

pub fn build_settings_lua(
    api_key: &str,
    cookies: &[(String, String)],
    wr_ticket: &str,
    wr_wrpa: &str,
) -> String {
    let mut lines = vec![
        "-- Written by the first-run wizard. Edited by hand only if you know".to_string(),
        "-- what load_credentials() in weread_desktop.py requires:".to_string(),
        "--   api_key must be non-empty, and cookies.wr_skey must be non-empty".to_string(),
        "--   before a download can start.".to_string(),
        "return {".to_string(),
        format!("  api_key = \"{}\",", lua_quote(api_key)),
        "  cookies = {".to_string(),
    ];
    for (key, value) in cookies {
        lines.push(format!("    {key} = \"{}\",", lua_quote(value)));
    }
    lines.push("  },".to_string());
    lines.push(format!("  wr_ticket = \"{}\",", lua_quote(wr_ticket)));
    lines.push(format!("  wr_wrpa = \"{}\",", lua_quote(wr_wrpa)));
    lines.push("}".to_string());
    lines.push(String::new());
    lines.join("\n")
}

pub fn validate(api_key: &str) -> String {
    let api_key = api_key.trim();
    if api_key.is_empty() {
        return "请填写 api_key。".to_string();
    }
    if !api_key.starts_with("wrk-") {
        return "api_key 应以 wrk- 开头，请检查是否复制完整。".to_string();
    }
    if api_key.len() < 12 {
        return "api_key 看起来太短了，请确认复制完整。".to_string();
    }
    String::new()
}

pub fn validate_creds(api_key: &str, _skey: &str) -> String {
    let api_key = api_key.trim();
    if api_key.is_empty() {
        return "请填写 API Key。".to_string();
    }
    if !api_key.starts_with("wrk-") {
        return "API Key 应以 wrk- 开头，请检查是否复制完整。".to_string();
    }
    if api_key.len() < 12 {
        return "API Key 看起来太短了，请确认复制完整。".to_string();
    }
    String::new()
}

pub fn write_settings(
    path: &Path,
    api_key: &str,
    cookies: &[(String, String)],
) -> std::io::Result<PathBuf> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = build_settings_lua(api_key.trim(), cookies, "", "");
    let temp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("lua")
    ));
    {
        let mut fh = fs::File::create(&temp)?;
        fh.write_all(text.as_bytes())?;
        fh.flush()?;
        fh.sync_all()?;
    }
    fs::rename(&temp, path)?;
    Ok(path.to_path_buf())
}

// ----------------------------------------------------------------- Lua settings data-table parser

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

pub fn read_base_settings(path: &Path) -> Option<BaseSettings> {
    let raw = fs::read(path).ok()?;
    let needle = b"\nreturn {";
    let start = raw.windows(needle.len()).position(|w| w == needle)?;
    let text = std::str::from_utf8(&raw[start + 8..]).ok()?;
    let table = parse_settings_literal(text).ok()?;
    let api_key = match table.get("api_key") {
        Some(SettingValue::Str(s)) => s.clone(),
        _ => return None,
    };
    let cookies_tbl = match table.get("cookies") {
        Some(SettingValue::Table(t)) => t,
        _ => return None,
    };
    let mut cookies = BTreeMap::new();
    for (k, v) in cookies_tbl {
        match v {
            SettingValue::Str(s) => {
                cookies.insert(k.clone(), s.clone());
            }
            _ => return None,
        }
    }
    let mut base = BaseSettings {
        api_key,
        cookies,
        wr_ticket: String::new(),
        wr_wrpa: String::new(),
    };
    for key in ["wr_ticket", "wr_wrpa"] {
        if let Some(v) = table.get(key) {
            match v {
                SettingValue::Str(s) => {
                    if key == "wr_ticket" {
                        base.wr_ticket = s.clone();
                    } else {
                        base.wr_wrpa = s.clone();
                    }
                }
                _ => return None,
            }
        }
    }
    Some(base)
}

// ----------------------------------------------------------------- DPAPI session overlay

#[cfg(windows)]
fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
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
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }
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
            0x01,
            &mut output,
        );
        if ok == 0 {
            return Err("DPAPI CryptProtectData failed".into());
        }
        let slice = std::slice::from_raw_parts(output.pb_data, output.cb_data as usize).to_vec();
        LocalFree(output.pb_data as *mut c_void);
        let mut out = PROTECTED_MAGIC.to_vec();
        out.extend_from_slice(&slice);
        Ok(out)
    }
}

#[cfg(not(windows))]
fn protect(_plain: &[u8]) -> Result<Vec<u8>, String> {
    Err("DPAPI is Windows-only".into())
}

#[cfg(windows)]
fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }
    #[link(name = "crypt32")]
    extern "system" {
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
            0x01,
            &mut output,
        );
        if ok == 0 {
            return Err("DPAPI CryptUnprotectData failed".into());
        }
        let slice = std::slice::from_raw_parts(output.pb_data, output.cb_data as usize).to_vec();
        LocalFree(output.pb_data as *mut c_void);
        Ok(slice)
    }
}

#[cfg(not(windows))]
fn unprotect(_blob: &[u8]) -> Result<Vec<u8>, String> {
    Err("DPAPI is Windows-only".into())
}

pub fn save_session_overlay(
    api_key: &str,
    cookies: &[(String, String)],
    account_name: &str,
) -> Result<(), String> {
    let mut c = Map::new();
    for (k, v) in cookies {
        c.insert(k.clone(), Value::String(v.clone()));
    }
    let mut payload = Map::new();
    payload.insert("cookies".into(), Value::Object(c));
    payload.insert("api_key".into(), Value::String(api_key.to_string()));
    payload.insert("wr_ticket".into(), Value::String(String::new()));
    payload.insert("wr_wrpa".into(), Value::String(String::new()));
    let mut acc = Map::new();
    acc.insert("name".into(), Value::String(account_name.to_string()));
    acc.insert("user_vid".into(), Value::String(String::new()));
    acc.insert("login_method".into(), Value::String("manual".into()));
    acc.insert(
        "login_time".into(),
        Value::Number(chrono::Utc::now().timestamp().into()),
    );
    payload.insert("account".into(), Value::Object(acc));
    let raw = serde_json::to_vec_pretty(&Value::Object(payload)).map_err(|e| e.to_string())?;
    let stored = protect(&raw)?;
    let path = session_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, stored).map_err(|e| e.to_string())?;
    fs::rename(&temp, &path).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn load_saved_session_from(path: &Path) -> Map<String, Value> {
    let blob = match fs::read(path) {
        Ok(b) => b,
        Err(_) => return Map::new(),
    };
    let plain = if blob.starts_with(PROTECTED_MAGIC) {
        match unprotect(&blob[PROTECTED_MAGIC.len()..]) {
            Ok(p) => p,
            Err(_) => return Map::new(),
        }
    } else {
        blob
    };
    match serde_json::from_slice::<Value>(&plain) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

pub fn load_saved_session() -> Map<String, Value> {
    load_saved_session_from(&session_path())
}

pub fn saved_session_cookies(session: &Map<String, Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(Value::Object(c)) = session.get("cookies") {
        for (k, v) in c {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => String::new(),
            };
            out.insert(k.clone(), s);
        }
    }
    out
}

pub fn has_saved_session() -> bool {
    let cookies = saved_session_cookies(&load_saved_session());
    cookies
        .get("wr_skey")
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

pub fn account_name() -> String {
    load_saved_session()
        .get("account")
        .and_then(|v| v.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

pub fn credentials_usable_with(settings: &Path, session: &Path) -> bool {
    let base = match read_base_settings(settings) {
        Some(b) if !b.api_key.is_empty() => b,
        _ => return false,
    };
    let mut cookies = base.cookies;
    for (k, v) in saved_session_cookies(&load_saved_session_from(session)) {
        cookies.insert(k, v);
    }
    cookies
        .get("wr_skey")
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

pub fn credentials_usable(settings: &Path) -> bool {
    credentials_usable_with(settings, &session_path())
}

pub fn has_api_key(settings: &Path) -> bool {
    read_base_settings(settings)
        .map(|b| !b.api_key.is_empty())
        .unwrap_or(false)
}

pub fn base_file_shape_ok(settings: &Path) -> bool {
    read_base_settings(settings)
        .map(|b| {
            !b.api_key.is_empty()
                && b.cookies
                    .get("wr_skey")
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
        })
        .unwrap_or(false)
}

pub fn clear_session() -> bool {
    fs::remove_file(session_path()).is_ok()
}

pub fn clear_all_credentials() -> bool {
    let mut removed = false;
    for p in [session_path(), settings_path()] {
        if fs::remove_file(&p).is_ok() {
            removed = true;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_messages_match_python() {
        assert_eq!(validate(""), "请填写 api_key。");
        assert_eq!(
            validate("bad"),
            "api_key 应以 wrk- 开头，请检查是否复制完整。"
        );
        assert_eq!(
            validate("wrk-123"),
            "api_key 看起来太短了，请确认复制完整。"
        );
        assert_eq!(validate("wrk-testkey123456"), "");
        assert_eq!(validate_creds("", ""), "请填写 API Key。");
        assert_eq!(validate_creds("wrk-testkey123456", ""), "");
    }

    #[test]
    fn settings_lua_roundtrip_and_escapes() {
        let root = std::env::temp_dir().join(format!("weread-gui-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let path = root.join("weread-live-settings.lua");
        let cookies = vec![("wr_skey".to_string(), "a\"b\\c".to_string())];
        write_settings(&path, "wrk-testkey123456", &cookies).unwrap();
        let base = read_base_settings(&path).unwrap();
        assert_eq!(base.api_key, "wrk-testkey123456");
        assert_eq!(base.cookies.get("wr_skey").unwrap(), "a\"b\\c");
        assert!(!root.join("weread-live-settings.lua.tmp").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn broken_or_missing_settings_are_unusable() {
        let root =
            std::env::temp_dir().join(format!("weread-gui-settings-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings = root.join("weread-live-settings.lua");
        let session = root.join("session-cookies.json");
        assert!(!credentials_usable_with(&settings, &session));
        fs::write(&settings, "return { broken").unwrap();
        assert!(!has_api_key(&settings));
        assert_eq!(
            build_settings_lua("wrk-x", &[], "", "")
                .lines()
                .next()
                .unwrap(),
            "-- Written by the first-run wizard. Edited by hand only if you know"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn session_overlay_cookies_enable_credentials() {
        let root = std::env::temp_dir().join(format!("weread-gui-session-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let settings = root.join("weread-live-settings.lua");
        let session = root.join("session-cookies.json");
        write_settings(&settings, "wrk-testkey123456", &[]).unwrap();
        assert!(has_api_key(&settings));
        assert!(!credentials_usable_with(&settings, &session));
        fs::write(
            &session,
            r#"{"cookies":{"wr_skey":"abc"},"api_key":"fake"}"#,
        )
        .unwrap();
        assert!(credentials_usable_with(&settings, &session));
        assert_eq!(
            saved_session_cookies(&load_saved_session_from(&session))
                .get("wr_skey")
                .unwrap(),
            "abc"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
