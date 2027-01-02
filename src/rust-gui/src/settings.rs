// Credential settings (weread/first_run.py + read-only DPAPI session status).
use crate::core;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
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
        lines.push(format!(
            "    [\"{}\"] = \"{}\",",
            lua_quote(key),
            lua_quote(value)
        ));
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

pub fn validate_creds(api_key: &str, skey: &str) -> String {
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
    if skey.trim().is_empty() {
        return "请填写 wr_skey。".to_string();
    }
    String::new()
}

fn worker_bridge_active() -> bool {
    cfg!(target_os = "macos") && core::macos_keychain_enabled()
}

/// 仅 macOS 默认数据目录启用：GUI 通过 Worker 子进程读取和写入钥匙串。
pub fn uses_keychain_bridge() -> bool {
    worker_bridge_active()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CredentialSnapshot {
    pub creds_ok: bool,
    pub has_api_key: bool,
    pub has_session: bool,
    pub account_name: String,
    pub error: String,
}

const BRIDGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

fn parse_bridge_json(stdout: &str) -> Result<Value, String> {
    let line = stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| "下载组件没有返回数据。".to_string())?;
    serde_json::from_str(line.trim()).map_err(|_| "下载组件返回了无效数据。".to_string())
}

fn run_worker_bridge_with(
    worker: &Path,
    command: &str,
    payload: Option<&Value>,
) -> Result<Value, String> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    let mut child = Command::new(worker)
        .arg(command)
        .stdin(if payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("无法启动下载组件：{e}"))?;
    if let Some(value) = payload {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(value.to_string().as_bytes());
        }
    }
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stdout) = stdout {
            let _ = stdout.read_to_string(&mut text);
        }
        text
    });
    let deadline = std::time::Instant::now() + BRIDGE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err("等待下载组件响应超时。".into());
            }
        }
    };
    let out = reader.join().unwrap_or_default();
    let value = parse_bridge_json(&out)?;
    let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if ok && status.success() {
        return Ok(value);
    }
    let detail = value
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "下载组件操作失败（退出码 {}）。",
                status.code().unwrap_or(-1)
            )
        });
    Err(detail)
}

fn run_worker_bridge(command: &str, payload: Option<&Value>) -> Result<Value, String> {
    let worker = core::worker_path().ok_or_else(|| "缺少下载组件 WeReadWorker".to_string())?;
    run_worker_bridge_with(&worker, command, payload)
}

fn snapshot_from_bridge(value: &Value) -> CredentialSnapshot {
    let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
    CredentialSnapshot {
        creds_ok: flag("creds_ok"),
        has_api_key: flag("has_api_key"),
        has_session: flag("has_session"),
        account_name: value
            .get("account_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        error: String::new(),
    }
}

/// 读取登录状态的唯一入口：macOS 默认目录交给 Worker 读钥匙串，其余平台读本地文件。
pub fn credential_snapshot() -> CredentialSnapshot {
    if worker_bridge_active() {
        return match run_worker_bridge("--credential-status", None) {
            Ok(value) => snapshot_from_bridge(&value),
            Err(error) => CredentialSnapshot {
                error,
                ..Default::default()
            },
        };
    }
    let settings = settings_path();
    CredentialSnapshot {
        creds_ok: credentials_usable(&settings),
        has_api_key: has_api_key(&settings),
        has_session: has_saved_session(),
        account_name: account_name(),
        error: String::new(),
    }
}

fn payload_for_session_overlay(
    api_key: &str,
    cookies: &[(String, String)],
    account_name: &str,
) -> Map<String, Value> {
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
    payload
}

#[cfg(test)]
fn payload_for_manual_credentials(api_key: &str, skey: &str) -> Map<String, Value> {
    let cookies = [("wr_skey".to_string(), skey.to_string())];
    payload_for_session_overlay(api_key.trim(), &cookies, "")
}

fn write_settings_file(path: &Path, api_key: &str) -> std::io::Result<()> {
    let text = build_settings_lua(api_key.trim(), &[], "", "");
    core::write_private_atomic(path, text.as_bytes())
}

/// Write only the long-lived api_key into the Lua base file. Session cookies
/// live exclusively in the DPAPI-sealed overlay (save_session_overlay).
pub fn write_settings(path: &Path, api_key: &str) -> std::io::Result<PathBuf> {
    if worker_bridge_active() && path == settings_path() {
        let payload = serde_json::json!({"api_key": api_key.trim()});
        run_worker_bridge("--set-api-key", Some(&payload)).map_err(std::io::Error::other)?;
        return Ok(path.to_path_buf());
    }
    write_settings_file(path, api_key)?;
    Ok(path.to_path_buf())
}

// ----------------------------------------------------------------- Lua settings data-table parser

#[path = "../../rust-shared/settings_literal.rs"]
mod settings_literal;

pub use settings_literal::{parse_settings_literal, SettingValue};

#[derive(Clone, Debug, Default)]
pub struct BaseSettings {
    pub api_key: String,
    pub cookies: BTreeMap<String, String>,
    pub wr_ticket: String,
    pub wr_wrpa: String,
}

pub fn read_base_settings(path: &Path) -> Option<BaseSettings> {
    read_base_settings_file(path)
}

fn read_base_settings_file(path: &Path) -> Option<BaseSettings> {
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
fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    if plain.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = PROTECTED_MAGIC.to_vec();
    out.extend_from_slice(plain);
    Ok(out)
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
fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
    Ok(blob.to_vec())
}

pub fn save_session_overlay(
    api_key: &str,
    cookies: &[(String, String)],
    account_name: &str,
) -> Result<(), String> {
    let payload = payload_for_session_overlay(api_key, cookies, account_name);
    let raw = serde_json::to_vec_pretty(&Value::Object(payload)).map_err(|e| e.to_string())?;
    let stored = protect(&raw)?;
    let path = session_path();
    core::write_private_atomic(&path, &stored).map_err(|e| format!("保存会话失败。{e}"))
}

pub fn load_saved_session_from(path: &Path) -> Map<String, Value> {
    let blob = match fs::read(path) {
        Ok(b) => b,
        Err(_) => return Map::new(),
    };
    if !blob.starts_with(PROTECTED_MAGIC) {
        // Windows 下只接受 DPAPI 密封的 overlay；明文 JSON 不再当作会话。
        return Map::new();
    }
    let plain = match unprotect(&blob[PROTECTED_MAGIC.len()..]) {
        Ok(p) => p,
        Err(_) => return Map::new(),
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

pub fn write_manual_credentials(api_key: &str, skey: &str) -> Result<(), String> {
    if worker_bridge_active() {
        let payload = serde_json::json!({"api_key": api_key.trim(), "skey": skey});
        return run_worker_bridge("--save-manual-credentials", Some(&payload)).map(|_| ());
    }
    let base = settings_path();
    let old_base = fs::read(&base).ok();
    write_settings(&base, api_key).map_err(|e| e.to_string())?;
    let cookies = vec![("wr_skey".to_string(), skey.to_string())];
    if let Err(e) = save_session_overlay(api_key, &cookies, "") {
        let rollback = match old_base {
            Some(bytes) => core::write_private_atomic(&base, &bytes),
            None => match fs::remove_file(&base) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            },
        };
        if let Err(rb) = rollback {
            return Err(format!("{e}; rollback failed: {rb}"));
        }
        return Err(e);
    }
    Ok(())
}

fn extract_api_key_lenient(path: &Path) -> Option<String> {
    let raw = fs::read(path).ok()?;
    let text = std::str::from_utf8(&raw).ok()?;
    for pattern in [
        r#"(?s)\bapi_key\s*=\s*"((?:[^"\\]|\\.)*)""#,
        r#"(?s)\bapi_key\s*=\s*'((?:[^'\\]|\\.)*)'"#,
    ] {
        let Ok(re) = regex::Regex::new(pattern) else {
            continue;
        };
        if let Some(caps) = re.captures(text) {
            let raw_value = caps.get(1)?.as_str().to_string();
            let value = raw_value
                .replace("\\\"", "\"")
                .replace("\\'", "'")
                .replace("\\\\", "\\");
            if validate(&value).is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn clear_session_files(settings: &Path, session: &Path) -> Result<bool, ()> {
    let mut removed = false;
    if fs::symlink_metadata(settings).is_ok() {
        let base = read_base_settings(settings);
        let has_session = base.as_ref().is_some_and(|b| {
            !b.cookies.is_empty() || !b.wr_ticket.is_empty() || !b.wr_wrpa.is_empty()
        });
        if let Some(base) = base {
            if has_session {
                if base.api_key.trim().is_empty() {
                    return Err(());
                }
                write_settings(settings, &base.api_key).map_err(|_| ())?;
                let after = read_base_settings(settings).ok_or(())?;
                if after.api_key != base.api_key
                    || !after.cookies.is_empty()
                    || !after.wr_ticket.is_empty()
                    || !after.wr_wrpa.is_empty()
                {
                    return Err(());
                }
                removed = true;
            }
        } else {
            // Corrupt or hand-edited Lua: recover the API key if possible, but
            // never delete the original file when it cannot be identified.
            let Some(key) = extract_api_key_lenient(settings) else {
                return Err(());
            };
            write_settings(settings, &key).map_err(|_| ())?;
            let after = read_base_settings(settings).ok_or(())?;
            if !after.cookies.is_empty() || !after.wr_ticket.is_empty() || !after.wr_wrpa.is_empty()
            {
                return Err(());
            }
            removed = true;
        }
    }
    if fs::symlink_metadata(session).is_ok() {
        fs::remove_file(session).map_err(|_| ())?;
        if fs::symlink_metadata(session).is_ok() {
            return Err(());
        }
        removed = true;
    }
    Ok(removed)
}

pub fn clear_session() -> bool {
    if worker_bridge_active() {
        return run_worker_bridge("--clear-session", None)
            .ok()
            .and_then(|value| value.get("removed").and_then(Value::as_bool))
            .unwrap_or(false);
    }
    let settings = settings_path();
    let session = session_path();
    clear_session_files(&settings, &session).unwrap_or_default()
}

pub fn clear_all_credentials() -> bool {
    if worker_bridge_active() {
        return run_worker_bridge("--clear-all-credentials", None)
            .ok()
            .and_then(|value| value.get("removed").and_then(Value::as_bool))
            .unwrap_or(false);
    }
    let mut removed = false;
    for p in [session_path(), settings_path()] {
        if fs::symlink_metadata(&p).is_ok() && fs::remove_file(&p).is_ok() {
            removed = true;
        }
    }
    removed
        && fs::symlink_metadata(session_path()).is_err()
        && fs::symlink_metadata(settings_path()).is_err()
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
        assert_eq!(
            validate_creds("wrk-fake-0000000000000000", ""),
            "请填写 wr_skey。"
        );
        assert_eq!(validate_creds("wrk-fake-0000000000000000", "skey"), "");
    }

    #[test]
    fn settings_lua_roundtrip_and_escapes() {
        let root = std::env::temp_dir().join(format!("weread-gui-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let path = root.join("weread-live-settings.lua");
        write_settings(&path, "wrk-testkey123456").unwrap();
        let base = read_base_settings(&path).unwrap();
        assert_eq!(base.api_key, "wrk-testkey123456");
        assert!(base.cookies.is_empty());
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name() != "weread-live-settings.lua")
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cookie_names_are_quoted_and_cannot_escape_lua_table() {
        let key = "wr\"] = \"x\"; os.execute(\"calc\") --\nnext".to_string();
        let text = build_settings_lua("wrk-test", &[(key.clone(), "v".into())], "", "");
        let start = text.find("return ").unwrap();
        let table = parse_settings_literal(&text[start + 7..]).unwrap();
        match table.get("cookies") {
            Some(SettingValue::Table(c)) => {
                assert_eq!(
                    c.get(&key).map(|v| match v {
                        SettingValue::Str(s) => s.as_str(),
                        _ => "",
                    }),
                    Some("v")
                );
            }
            other => panic!("cookies table missing: {:?}", other),
        }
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
        write_settings(&settings, "wrk-testkey123456").unwrap();
        assert!(has_api_key(&settings));
        assert!(!credentials_usable_with(&settings, &session));
        let raw = r#"{"cookies":{"wr_skey":"abc"},"api_key":"fake"}"#;
        fs::write(&session, raw).unwrap();
        assert!(!credentials_usable_with(&settings, &session));
        if let Ok(blob) = protect(raw.as_bytes()) {
            fs::write(&session, blob).unwrap();
            assert!(credentials_usable_with(&settings, &session));
            assert_eq!(
                saved_session_cookies(&load_saved_session_from(&session))
                    .get("wr_skey")
                    .unwrap(),
                "abc"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_session_keeps_api_key_and_removes_overlay() {
        let root = std::env::temp_dir().join(format!(
            "weread-gui-clear-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).unwrap();
        let settings = root.join("weread-live-settings.lua");
        let session = root.join("session-cookies.json");
        fs::write(
            &settings,
            build_settings_lua(
                "wrk-keep-test-key",
                &[("wr_skey".into(), "skey".into())],
                "t",
                "w",
            ),
        )
        .unwrap();
        fs::write(&session, "overlay").unwrap();
        assert!(clear_session_files(&settings, &session).unwrap());
        let base = read_base_settings(&settings).unwrap();
        assert_eq!(base.api_key, "wrk-keep-test-key");
        assert!(base.cookies.is_empty());
        assert!(!session.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_session_recovers_api_key_from_corrupt_lua() {
        let root = std::env::temp_dir().join(format!(
            "weread-gui-clear-corrupt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).unwrap();
        let settings = root.join("weread-live-settings.lua");
        let session = root.join("session-cookies.json");
        fs::write(
            &settings,
            "-- broken\nreturn {\n api_key = \"wrk-recover-test-key\",\n cookies = { [",
        )
        .unwrap();
        fs::write(&session, "overlay").unwrap();
        assert!(clear_session_files(&settings, &session).unwrap());
        let base = read_base_settings(&settings).unwrap();
        assert_eq!(base.api_key, "wrk-recover-test-key");
        assert!(!session.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_session_keeps_files_when_corrupt_lua_has_no_api_key() {
        let root = std::env::temp_dir().join(format!(
            "weread-gui-clear-bad-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).unwrap();
        let settings = root.join("weread-live-settings.lua");
        let session = root.join("session-cookies.json");
        fs::write(&settings, "totally broken").unwrap();
        fs::write(&session, "overlay").unwrap();
        assert!(clear_session_files(&settings, &session).is_err());
        assert_eq!(fs::read_to_string(&settings).unwrap(), "totally broken");
        assert_eq!(fs::read_to_string(&session).unwrap(), "overlay");
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod bridge_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bridge_json_uses_last_non_empty_line_and_rejects_garbage() {
        let value = parse_bridge_json("\n{\"ok\":true,\"removed\":true}\n").unwrap();
        assert_eq!(value["removed"], json!(true));
        assert!(parse_bridge_json("   \n").is_err());
        assert!(parse_bridge_json("not json").is_err());
    }

    #[test]
    fn snapshot_from_bridge_reads_status_flags() {
        let snapshot = snapshot_from_bridge(&json!({
            "ok": true,
            "has_api_key": true,
            "has_session": false,
            "creds_ok": false,
            "account_name": "示例"
        }));
        assert!(snapshot.has_api_key);
        assert!(!snapshot.has_session);
        assert!(!snapshot.creds_ok);
        assert_eq!(snapshot.account_name, "示例");
        assert!(snapshot.error.is_empty());
    }

    #[test]
    fn manual_credentials_payload_shape_is_stable() {
        let payload = payload_for_manual_credentials("  wrk-manual-test-key  ", "skey-value");
        assert_eq!(payload["api_key"], json!("wrk-manual-test-key"));
        assert_eq!(payload["cookies"]["wr_skey"], json!("skey-value"));
        assert_eq!(payload["wr_ticket"], json!(""));
        assert_eq!(payload["wr_wrpa"], json!(""));
        assert_eq!(payload["account"]["name"], json!(""));
        assert_eq!(payload["account"]["login_method"], json!("manual"));
    }

    #[cfg(unix)]
    fn write_bridge_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn worker_bridge_runs_command_and_parses_json() {
        let dir = std::env::temp_dir().join(format!(
            "weread-bridge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let script = write_bridge_script(
            &dir,
            "worker.sh",
            "#!/bin/sh\ncat >/dev/null\nprintf '%s\n' '{\"ok\":true,\"removed\":true}'\n",
        );
        let value = run_worker_bridge_with(
            &script,
            "--clear-session",
            Some(&json!({"api_key": "wrk-test"})),
        )
        .unwrap();
        assert_eq!(value["removed"], json!(true));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn worker_bridge_propagates_error_message() {
        let dir = std::env::temp_dir().join(format!(
            "weread-bridge-err-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let script = write_bridge_script(
            &dir,
            "worker.sh",
            "#!/bin/sh\nprintf '%s\n' '{\"ok\":false,\"error\":\"钥匙串锁定\"}'\nexit 1\n",
        );
        let error = run_worker_bridge_with(&script, "--credential-status", None).unwrap_err();
        assert_eq!(error, "钥匙串锁定");
        let _ = fs::remove_dir_all(&dir);
    }
}
