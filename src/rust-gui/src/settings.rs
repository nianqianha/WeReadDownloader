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

fn keychain_enabled_for_settings(path: &Path) -> bool {
    cfg!(target_os = "macos") && path == settings_path()
}

fn keychain_enabled_for_session(path: &Path) -> bool {
    cfg!(target_os = "macos") && path == session_path()
}

fn empty_session_payload() -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert("cookies".into(), Value::Object(Map::new()));
    payload.insert("api_key".into(), Value::String(String::new()));
    payload.insert("wr_ticket".into(), Value::String(String::new()));
    payload.insert("wr_wrpa".into(), Value::String(String::new()));
    payload
}

fn payload_with_api_key(mut payload: Map<String, Value>, api_key: &str) -> Map<String, Value> {
    payload.insert("api_key".into(), Value::String(api_key.trim().to_string()));
    payload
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

fn payload_for_manual_credentials(api_key: &str, skey: &str) -> Map<String, Value> {
    let cookies = [("wr_skey".to_string(), skey.to_string())];
    payload_for_session_overlay(api_key.trim(), &cookies, "")
}

fn payload_has_session(payload: &Map<String, Value>) -> bool {
    let cookies_non_empty = payload
        .get("cookies")
        .and_then(Value::as_object)
        .is_some_and(|c| !c.is_empty());
    let ticket = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    cookies_non_empty
        || ticket("wr_ticket")
        || ticket("wr_wrpa")
        || payload.get("account").is_some()
}

fn payload_after_clearing_session(payload: &Map<String, Value>) -> Map<String, Value> {
    let api_key = payload
        .get("api_key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut out = empty_session_payload();
    out.insert("api_key".into(), Value::String(api_key));
    out
}

fn keychain_load_session_from_store(store: &dyn keychain::KeychainStore) -> Map<String, Value> {
    match store.load() {
        Ok(Some(bytes)) => keychain::parse_session_payload(&bytes).unwrap_or_default(),
        _ => Map::new(),
    }
}

fn keychain_base_settings_from_store(store: &dyn keychain::KeychainStore) -> Option<BaseSettings> {
    let bytes = store.load().ok().flatten()?;
    let payload = keychain::parse_session_payload(&bytes)?;
    let api_key = payload.get("api_key")?.as_str()?.to_string();
    let mut cookies = BTreeMap::new();
    for (key, value) in payload.get("cookies")?.as_object()? {
        cookies.insert(key.clone(), value.as_str()?.to_string());
    }
    let wr_ticket = payload.get("wr_ticket")?.as_str()?.to_string();
    let wr_wrpa = payload.get("wr_wrpa")?.as_str()?.to_string();
    Some(BaseSettings {
        api_key,
        cookies,
        wr_ticket,
        wr_wrpa,
    })
}

fn save_payload_to_store(
    store: &dyn keychain::KeychainStore,
    payload: &Map<String, Value>,
    action: &str,
) -> Result<(), String> {
    let bytes =
        keychain::encode_session_payload(payload).map_err(|e| format!("{action}失败。{e}"))?;
    store
        .save(&bytes)
        .map_err(|e| format!("{action}到钥匙串失败。{e}"))
}

fn write_settings_to_store(
    store: &dyn keychain::KeychainStore,
    api_key: &str,
) -> Result<(), String> {
    let payload = match store.load() {
        Ok(Some(bytes)) => {
            keychain::parse_session_payload(&bytes).unwrap_or_else(empty_session_payload)
        }
        Ok(None) => empty_session_payload(),
        Err(e) => return Err(format!("读取钥匙串失败。{e}")),
    };
    let payload = payload_with_api_key(payload, api_key);
    save_payload_to_store(store, &payload, "保存 API Key")
}

fn clear_session_keychain(store: &dyn keychain::KeychainStore) -> Result<bool, ()> {
    match store.load() {
        Err(_) => Err(()),
        Ok(None) => Ok(false),
        Ok(Some(bytes)) => match keychain::parse_session_payload(&bytes) {
            Some(payload) => {
                if !payload_has_session(&payload) {
                    return Ok(false);
                }
                // 仅退出会话：清除 cookies/tickets 和属于会话的 account，保留 api_key；
                // 与 Windows 删除 overlay 后 account 一并消失的语义一致。
                let cleared = payload_after_clearing_session(&payload);
                let api_key = cleared.get("api_key").and_then(Value::as_str).unwrap_or("");
                if api_key.is_empty() {
                    return store.delete().map_err(|_| ());
                }
                let bytes = keychain::encode_session_payload(&cleared).map_err(|_| ())?;
                store.save(&bytes).map_err(|_| ())?;
                Ok(true)
            }
            None => store.delete().map_err(|_| ()),
        },
    }
}

fn clear_all_credentials_macos(
    store: &dyn keychain::KeychainStore,
    settings: &Path,
    session: &Path,
) -> bool {
    let mut removed = match store.delete() {
        Ok(removed) => removed,
        Err(_) => return false,
    };
    for p in [session, settings] {
        if fs::symlink_metadata(p).is_ok() && fs::remove_file(p).is_ok() {
            removed = true;
        }
    }
    removed
        && fs::symlink_metadata(session).is_err()
        && fs::symlink_metadata(settings).is_err()
        && matches!(store.load(), Ok(None))
}

fn write_settings_file(path: &Path, api_key: &str) -> std::io::Result<()> {
    let text = build_settings_lua(api_key.trim(), &[], "", "");
    core::write_private_atomic(path, text.as_bytes())
}

/// Write only the long-lived api_key into the Lua base file. Session cookies
/// live exclusively in the DPAPI-sealed overlay (save_session_overlay).
pub fn write_settings(path: &Path, api_key: &str) -> std::io::Result<PathBuf> {
    if keychain_enabled_for_settings(path) {
        write_settings_to_store(&keychain::SystemStore, api_key).map_err(std::io::Error::other)?;
        return Ok(path.to_path_buf());
    }
    write_settings_file(path, api_key)?;
    Ok(path.to_path_buf())
}

fn scrub_legacy_session_files(settings: &Path, session: &Path) -> Result<bool, ()> {
    let mut removed = false;
    if fs::symlink_metadata(session).is_ok() {
        if fs::remove_file(session).is_err() || fs::symlink_metadata(session).is_ok() {
            return Err(());
        }
        removed = true;
    }
    // Legacy base files may still carry session cookies; scrub them while
    // keeping the api_key that the "仅退出会话" choice promises to retain.
    if fs::symlink_metadata(settings).is_ok() {
        let Some(base) = read_base_settings_file(settings) else {
            if fs::remove_file(settings).is_err() || fs::symlink_metadata(settings).is_ok() {
                return Err(());
            }
            return Ok(true);
        };
        if !base.cookies.is_empty() || !base.wr_ticket.is_empty() || !base.wr_wrpa.is_empty() {
            if write_settings_file(settings, &base.api_key).is_err() {
                return Err(());
            }
            match read_base_settings_file(settings) {
                Some(after)
                    if after.cookies.is_empty()
                        && after.wr_ticket.is_empty()
                        && after.wr_wrpa.is_empty() => {}
                _ => return Err(()),
            }
            removed = true;
        }
    }
    Ok(removed)
}

// ----------------------------------------------------------------- Lua settings data-table parser

#[path = "../../rust-shared/settings_literal.rs"]
mod settings_literal;

#[path = "../../rust-shared/keychain.rs"]
mod keychain;

pub use settings_literal::{parse_settings_literal, SettingValue};

#[derive(Clone, Debug, Default)]
pub struct BaseSettings {
    pub api_key: String,
    pub cookies: BTreeMap<String, String>,
    pub wr_ticket: String,
    pub wr_wrpa: String,
}

pub fn read_base_settings(path: &Path) -> Option<BaseSettings> {
    if keychain_enabled_for_settings(path) {
        return keychain_base_settings_from_store(&keychain::SystemStore);
    }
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
    let payload = payload_for_session_overlay(api_key, cookies, account_name);
    if cfg!(target_os = "macos") {
        return save_payload_to_store(&keychain::SystemStore, &payload, "保存会话");
    }
    let raw = serde_json::to_vec_pretty(&Value::Object(payload)).map_err(|e| e.to_string())?;
    let stored = protect(&raw)?;
    let path = session_path();
    core::write_private_atomic(&path, &stored).map_err(|e| format!("保存会话失败。{e}"))
}

pub fn load_saved_session_from(path: &Path) -> Map<String, Value> {
    if keychain_enabled_for_session(path) {
        return keychain_load_session_from_store(&keychain::SystemStore);
    }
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
    if cfg!(target_os = "macos") {
        // 完整 payload 一次写入：保存失败时钥匙串旧项保持不变，无需文件式回滚。
        let payload = payload_for_manual_credentials(api_key, skey);
        return save_payload_to_store(&keychain::SystemStore, &payload, "保存手动凭证");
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

pub fn clear_session() -> bool {
    let settings = settings_path();
    let session = session_path();
    if cfg!(target_os = "macos") {
        let keychain_removed = match clear_session_keychain(&keychain::SystemStore) {
            Ok(removed) => removed,
            Err(()) => return false,
        };
        let file_removed = match scrub_legacy_session_files(&settings, &session) {
            Ok(removed) => removed,
            Err(()) => return false,
        };
        return keychain_removed || file_removed;
    }
    scrub_legacy_session_files(&settings, &session).unwrap_or_default()
}

pub fn clear_all_credentials() -> bool {
    if cfg!(target_os = "macos") {
        return clear_all_credentials_macos(
            &keychain::SystemStore,
            &settings_path(),
            &session_path(),
        );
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
}

#[cfg(test)]
mod keychain_tests {
    use super::keychain::test_store::MemoryStore;
    use super::*;
    use serde_json::json;

    fn test_key(suffix: &str) -> String {
        format!("wrk-{suffix}")
    }

    #[test]
    fn keychain_api_key_update_preserves_existing_session() {
        let existing = json!({
            "cookies": {"wr_skey": "abc", "wr_vid": "vid"},
            "api_key": test_key("old-test-key"),
            "wr_ticket": "ticket",
            "wr_wrpa": "wrpa",
            "account": {"name": "测试账号", "user_vid": "42"}
        });
        let store = MemoryStore::new(Some(serde_json::to_vec(&existing).unwrap()));
        let new_key = test_key("new-test-key");
        write_settings_to_store(&store, &format!("  {new_key}  ")).unwrap();
        let payload = keychain::parse_session_payload(&store.data().unwrap()).unwrap();
        assert_eq!(payload["api_key"], json!(new_key));
        assert_eq!(payload["cookies"]["wr_skey"], json!("abc"));
        assert_eq!(payload["cookies"]["wr_vid"], json!("vid"));
        assert_eq!(payload["wr_ticket"], json!("ticket"));
        assert_eq!(payload["wr_wrpa"], json!("wrpa"));
        assert_eq!(payload["account"]["name"], json!("测试账号"));
        assert_eq!(payload["account"]["user_vid"], json!("42"));
    }

    #[test]
    fn session_overlay_store_roundtrips_and_rejects_corruption() {
        let store = MemoryStore::new(None);
        let payload = payload_for_session_overlay(
            "wrk-overlay-test-key",
            &[("wr_skey".to_string(), "skey".to_string())],
            "账号",
        );
        save_payload_to_store(&store, &payload, "保存会话").unwrap();

        let session = keychain_load_session_from_store(&store);
        assert_eq!(
            saved_session_cookies(&session)
                .get("wr_skey")
                .map(String::as_str),
            Some("skey")
        );
        assert_eq!(session["api_key"], json!(test_key("overlay-test-key")));
        assert_eq!(session["account"]["name"], json!("账号"));
        assert_eq!(session["wr_ticket"], json!(""));
        assert_eq!(session["wr_wrpa"], json!(""));

        let corrupt = MemoryStore::new(Some(b"{\"cookies\":{\"wr_skey\":7}}".to_vec()));
        assert!(keychain_load_session_from_store(&corrupt).is_empty());
        let invalid_utf8 = MemoryStore::new(Some(vec![0xff, 0xfe]));
        assert!(keychain_load_session_from_store(&invalid_utf8).is_empty());

        let failing = MemoryStore::new(None);
        failing.set_failures(false, true, false);
        let error = save_payload_to_store(&failing, &payload, "保存会话").unwrap_err();
        assert!(error.contains("钥匙串"), "{error}");
    }

    #[test]
    fn clear_session_store_keeps_api_key_and_drops_session_data() {
        let existing = json!({
            "cookies": {"wr_skey": "abc"},
            "api_key": test_key("keep-test-key"),
            "wr_ticket": "ticket",
            "wr_wrpa": "wrpa",
            "account": {"name": "账号"}
        });
        let store = MemoryStore::new(Some(serde_json::to_vec(&existing).unwrap()));
        assert!(clear_session_keychain(&store).unwrap());
        let payload = keychain::parse_session_payload(&store.data().unwrap()).unwrap();
        assert_eq!(payload["api_key"], json!(test_key("keep-test-key")));
        assert!(payload["cookies"].as_object().unwrap().is_empty());
        assert_eq!(payload["wr_ticket"], json!(""));
        assert_eq!(payload["wr_wrpa"], json!(""));
        assert!(payload.get("account").is_none());
        assert!(!clear_session_keychain(&store).unwrap());
    }

    #[test]
    fn clear_session_store_deletes_orphan_or_corrupt_item() {
        let orphan = json!({"cookies": {"wr_skey": "abc"}, "api_key": ""});
        let store = MemoryStore::new(Some(serde_json::to_vec(&orphan).unwrap()));
        assert!(clear_session_keychain(&store).unwrap());
        assert!(store.data().is_none());
        assert!(!clear_session_keychain(&store).unwrap());

        let corrupt = MemoryStore::new(Some(b"broken".to_vec()));
        assert!(clear_session_keychain(&corrupt).unwrap());
        assert!(corrupt.data().is_none());

        let failing = MemoryStore::new(Some(b"broken".to_vec()));
        failing.set_failures(false, false, true);
        assert!(clear_session_keychain(&failing).is_err());
    }

    #[test]
    fn manual_credentials_payload_and_save_failure_preserve_old_state() {
        let payload = payload_for_manual_credentials("  wrk-manual-test-key  ", "skey-value");
        assert_eq!(payload["api_key"], json!(test_key("manual-test-key")));
        assert_eq!(payload["cookies"]["wr_skey"], json!("skey-value"));
        assert_eq!(payload["wr_ticket"], json!(""));
        assert_eq!(payload["wr_wrpa"], json!(""));
        assert_eq!(payload["account"]["name"], json!(""));
        assert_eq!(payload["account"]["login_method"], json!("manual"));

        let old = serde_json::to_vec(&json!({
            "cookies": {"wr_skey": "old"},
            "api_key": test_key("old-test-key")
        }))
        .unwrap();
        let store = MemoryStore::new(Some(old.clone()));
        store.set_failures(false, true, false);
        let error = save_payload_to_store(&store, &payload, "保存手动凭证").unwrap_err();
        assert!(error.contains("钥匙串"), "{error}");
        assert_eq!(store.data().unwrap(), old);
    }

    #[test]
    fn clear_all_credentials_macos_removes_keychain_and_legacy_files() {
        let root = std::env::temp_dir().join(format!(
            "weread-gui-keychain-clearall-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings = root.join("weread-live-settings.lua");
        let session = root.join("session-cookies.json");
        fs::write(&settings, "legacy").unwrap();
        fs::write(&session, "legacy").unwrap();
        let store = MemoryStore::new(Some(b"{\"cookies\":{}}".to_vec()));
        assert!(clear_all_credentials_macos(&store, &settings, &session));
        assert!(store.data().is_none());
        assert!(!settings.exists());
        assert!(!session.exists());
        assert!(!clear_all_credentials_macos(&store, &settings, &session));

        let failing = MemoryStore::new(Some(b"{\"cookies\":{}}".to_vec()));
        failing.set_failures(false, false, true);
        assert!(!clear_all_credentials_macos(&failing, &settings, &session));
        assert!(failing.data().is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn base_settings_from_store_reads_keychain_payload() {
        let payload = json!({
            "cookies": {"wr_skey": "abc", "wr_vid": "vid"},
            "api_key": test_key("store-test-key"),
            "wr_ticket": "ticket",
            "wr_wrpa": "wrpa"
        });
        let store = MemoryStore::new(Some(serde_json::to_vec(&payload).unwrap()));
        let base = keychain_base_settings_from_store(&store).unwrap();
        assert_eq!(base.api_key, "wrk-store-test-key");
        assert_eq!(base.cookies.get("wr_skey").map(String::as_str), Some("abc"));
        assert_eq!(base.cookies.get("wr_vid").map(String::as_str), Some("vid"));
        assert_eq!(base.wr_ticket, "ticket");
        assert_eq!(base.wr_wrpa, "wrpa");

        let empty = MemoryStore::new(None);
        assert!(keychain_base_settings_from_store(&empty).is_none());
        let corrupt = MemoryStore::new(Some(b"broken".to_vec()));
        assert!(keychain_base_settings_from_store(&corrupt).is_none());
    }
}
