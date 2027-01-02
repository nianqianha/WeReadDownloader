// Credentials: Lua settings table + sealed session-cookies.json overlay.
// On macOS the Worker is the single owner of the Keychain item; the GUI asks
// this binary for status and mutations over short JSON CLI commands.
use keychain::KeychainStore as _;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const PROTECTED_MAGIC: &[u8] = b"WRDPA1\x00";

#[path = "../../rust-shared/platform.rs"]
#[allow(dead_code)]
mod platform;

#[derive(Clone, Debug)]
pub struct Credentials {
    pub api_key: String,
    pub cookies: BTreeMap<String, String>,
    pub wr_ticket: String,
    pub wr_wrpa: String,
}

pub fn private_dir() -> PathBuf {
    platform::private_dir()
}

pub fn settings_path() -> PathBuf {
    private_dir().join("weread-live-settings.lua")
}
pub fn cookie_state_path() -> PathBuf {
    private_dir().join("session-cookies.json")
}

fn keychain_mode() -> bool {
    platform::macos_keychain_enabled()
}

#[cfg(unix)]
struct CredentialsLock {
    _file: fs::File,
}

#[cfg(not(unix))]
struct CredentialsLock;

#[cfg(unix)]
fn lock_credentials() -> Result<CredentialsLock, String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::io::AsRawFd;
    #[link(name = "System")]
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    let dir = private_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建凭据目录：{e}"))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let path = dir.join(".credentials.lock");
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if !meta.file_type().is_file() {
            return Err("凭据锁路径不是普通文件".into());
        }
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("无法打开凭据锁：{e}"))?;
    loop {
        if unsafe { flock(file.as_raw_fd(), LOCK_EX) } == 0 {
            return Ok(CredentialsLock { _file: file });
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(format!("无法锁定凭据：{err}"));
    }
}

#[cfg(not(unix))]
fn lock_credentials() -> Result<CredentialsLock, String> {
    Ok(CredentialsLock)
}

fn with_credentials_lock<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _guard = lock_credentials()?;
    f()
}

fn lua_str(v: Value) -> String {
    match v {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn empty_payload() -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert("cookies".into(), Value::Object(Map::new()));
    payload.insert("api_key".into(), Value::String(String::new()));
    payload.insert("wr_ticket".into(), Value::String(String::new()));
    payload.insert("wr_wrpa".into(), Value::String(String::new()));
    payload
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
    let mut out = empty_payload();
    out.insert("api_key".into(), Value::String(api_key));
    out
}

fn payload_for_manual_credentials(api_key: &str, skey: &str) -> Map<String, Value> {
    let mut cookies = Map::new();
    cookies.insert("wr_skey".into(), Value::String(skey.to_string()));
    let login_time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut account = Map::new();
    account.insert("name".into(), Value::String(String::new()));
    account.insert("user_vid".into(), Value::String(String::new()));
    account.insert("login_method".into(), Value::String("manual".into()));
    account.insert("login_time".into(), Value::Number(login_time.into()));
    let mut payload = Map::new();
    payload.insert("cookies".into(), Value::Object(cookies));
    payload.insert("api_key".into(), Value::String(api_key.trim().to_string()));
    payload.insert("wr_ticket".into(), Value::String(String::new()));
    payload.insert("wr_wrpa".into(), Value::String(String::new()));
    payload.insert("account".into(), Value::Object(account));
    payload
}

#[cfg(test)]
fn load_payload_from_store(store: &dyn keychain::KeychainStore) -> Value {
    match store.load() {
        Ok(Some(bytes)) => keychain::parse_session_payload(&bytes)
            .map(Value::Object)
            .unwrap_or_else(|| Value::Object(Map::new())),
        _ => Value::Object(Map::new()),
    }
}

fn save_payload_to_store(
    store: &dyn keychain::KeychainStore,
    payload: &Value,
) -> Result<(), String> {
    let raw = keychain::encode_payload_value(payload)
        .map_err(|e| format!("Could not save session: {e}"))?;
    store
        .save(&raw)
        .map_err(|e| format!("Could not save session: {e}"))
}

fn try_load_session_file(target: &Path) -> Result<Value, String> {
    let blob = match fs::read(target) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Object(Map::new())),
        Err(e) => return Err(format!("读取会话文件失败：{e}")),
    };
    let plain = if blob.starts_with(PROTECTED_MAGIC) {
        dpapi::unprotect(&blob[PROTECTED_MAGIC.len()..])?
    } else if cfg!(windows) {
        // Windows 上会话文件必须经过 DPAPI 封装；明文内容即使是合法 JSON 也不接受。
        return Err("会话文件格式无效".into());
    } else {
        // 非 Windows 的明文会话文件同样要经过结构校验（见 parse_session_payload）。
        blob
    };
    match keychain::parse_session_payload(&plain) {
        Some(payload) => Ok(Value::Object(payload)),
        None => Err("会话文件格式无效".into()),
    }
}

fn load_session_payload_file(target: &Path) -> Value {
    try_load_session_file(target).unwrap_or_else(|_| Value::Object(Map::new()))
}

fn try_load_session_payload(path: Option<&Path>) -> Result<Value, String> {
    if keychain_mode() && path.is_none() {
        return match keychain::SystemStore.load() {
            Ok(Some(bytes)) => keychain::parse_session_payload(&bytes)
                .map(Value::Object)
                .ok_or_else(|| "钥匙串中的会话数据格式无效".to_string()),
            Ok(None) => Ok(Value::Object(Map::new())),
            Err(e) => Err(format!("读取钥匙串失败：{e}")),
        };
    }
    let target = path.map(PathBuf::from).unwrap_or_else(cookie_state_path);
    try_load_session_file(&target)
}

pub fn load_session_payload(path: Option<&Path>) -> Value {
    try_load_session_payload(path).unwrap_or_else(|_| Value::Object(Map::new()))
}

pub fn save_session_payload(payload: &Value, path: Option<&Path>) -> Result<(), String> {
    if keychain_mode() && path.is_none() {
        return save_payload_to_store(&keychain::SystemStore, payload);
    }
    let target = path.map(PathBuf::from).unwrap_or_else(cookie_state_path);
    let raw = serde_json::to_vec_pretty(payload).map_err(|e| e.to_string())?;
    let stored = dpapi::seal(&raw)?;
    static SAVE_LOCK: Mutex<()> = Mutex::new(());
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    weread_export_layout::access::write_private_atomic(&target, &stored)
        .map_err(|e| format!("Could not save session: {e}"))
}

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

struct LoadedCredentials {
    credentials: Credentials,
    account: Option<Value>,
}

fn credentials_usable(credentials: &Credentials) -> bool {
    !credentials.api_key.is_empty()
        && credentials
            .cookies
            .get("wr_skey")
            .is_some_and(|skey| !skey.is_empty())
}

fn credentials_from_payload(payload: &Map<String, Value>) -> Credentials {
    let mut cookies = BTreeMap::new();
    if let Some(c) = payload.get("cookies").and_then(Value::as_object) {
        for (key, value) in c {
            if let Some(text) = value.as_str() {
                cookies.insert(key.clone(), text.to_string());
            }
        }
    }
    Credentials {
        api_key: payload
            .get("api_key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        cookies,
        wr_ticket: payload
            .get("wr_ticket")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        wr_wrpa: payload
            .get("wr_wrpa")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    }
}

fn load_credentials_from_files(
    settings: &Path,
    session: &Path,
) -> Result<LoadedCredentials, String> {
    if !settings.is_file() {
        return Err(format!("Credential file not found: {}", settings.display()));
    }
    let raw = fs::read(settings).map_err(|e| e.to_string())?;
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
    let stored = load_session_payload_file(session);
    let mut account = None;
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
        if let Some(acc) = obj.get("account").filter(|v| v.is_object()) {
            account = Some(acc.clone());
        }
    }
    if !credentials_usable(&result) {
        return Err("Private credentials need an API key and WeRead session".to_string());
    }
    Ok(LoadedCredentials {
        credentials: result,
        account,
    })
}

fn payload_from_credentials(loaded: &LoadedCredentials) -> Map<String, Value> {
    let mut cookies = Map::new();
    for (key, value) in &loaded.credentials.cookies {
        cookies.insert(key.clone(), Value::String(value.clone()));
    }
    let mut payload = Map::new();
    payload.insert("cookies".into(), Value::Object(cookies));
    payload.insert(
        "api_key".into(),
        Value::String(loaded.credentials.api_key.clone()),
    );
    payload.insert(
        "wr_ticket".into(),
        Value::String(loaded.credentials.wr_ticket.clone()),
    );
    payload.insert(
        "wr_wrpa".into(),
        Value::String(loaded.credentials.wr_wrpa.clone()),
    );
    if let Some(account) = &loaded.account {
        payload.insert("account".into(), account.clone());
    }
    payload
}

fn legacy_files_exist(settings: &Path, session: &Path) -> bool {
    fs::symlink_metadata(settings).is_ok() || fs::symlink_metadata(session).is_ok()
}

fn scrub_legacy_files(settings: &Path, session: &Path) -> Result<(), String> {
    for path in [session, settings] {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    return Err(format!("旧凭据路径不是普通文件：{}", path.display()));
                }
                fs::remove_file(path)
                    .map_err(|e| format!("无法删除旧凭据文件 {}：{e}", path.display()))?;
                if fs::symlink_metadata(path).is_ok() {
                    return Err(format!("旧凭据文件仍存在：{}", path.display()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("无法检查旧凭据文件 {}：{e}", path.display())),
        }
    }
    Ok(())
}

fn load_credentials_from_store(
    store: &dyn keychain::KeychainStore,
    settings: &Path,
    session: &Path,
) -> Result<Credentials, String> {
    match store.load() {
        Ok(Some(bytes)) => {
            if let Some(payload) = keychain::parse_session_payload(&bytes) {
                let credentials = credentials_from_payload(&payload);
                if credentials_usable(&credentials) {
                    if legacy_files_exist(settings, session) {
                        scrub_legacy_files(settings, session)?;
                    }
                    return Ok(credentials);
                }
            }
        }
        Ok(None) => {}
        Err(e) => return Err(format!("Could not read macOS Keychain: {e}")),
    }
    // Keychain 中没有可用凭据时尝试迁移旧明文文件；失败时不删除或改写旧文件。
    let legacy = load_credentials_from_files(settings, session)?;
    let payload = payload_from_credentials(&legacy);
    let raw = keychain::encode_session_payload(&payload)
        .map_err(|e| format!("Could not migrate credentials to macOS Keychain: {e}"))?;
    store
        .save(&raw)
        .map_err(|e| format!("Could not migrate credentials to macOS Keychain: {e}"))?;
    scrub_legacy_files(settings, session)?;
    Ok(legacy.credentials)
}

pub fn load_credentials() -> Result<Credentials, String> {
    let settings = settings_path();
    let session = cookie_state_path();
    if keychain_mode() {
        return with_credentials_lock(|| {
            load_credentials_from_store(&keychain::SystemStore, &settings, &session)
        });
    }
    load_credentials_from_files(&settings, &session).map(|loaded| loaded.credentials)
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
    if keychain_mode() {
        return with_credentials_lock(|| {
            save_session_payload(&Value::Object(payload), None)?;
            scrub_legacy_files(&settings_path(), &cookie_state_path())
        });
    }
    save_session_payload(&Value::Object(payload), None)
}

/// Build the payload for a cookie refresh. Returns `Ok(None)` when another
/// process replaced the login with a different api_key while a request was in flight.
fn build_cookie_refresh_payload(
    prev: Result<Value, String>,
    api_key: &str,
    wr_ticket: &str,
    wr_wrpa: &str,
    cookies: &BTreeMap<String, String>,
    changed: &BTreeMap<String, String>,
) -> Result<Option<Map<String, Value>>, String> {
    let prev = prev?;
    let prev_obj = prev.as_object();
    let prev_api = prev_obj
        .and_then(|o| o.get("api_key"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !prev_api.is_empty() && !api_key.is_empty() && prev_api != api_key {
        return Ok(None);
    }
    let mut merged = BTreeMap::new();
    if let Some(p) = prev_obj
        .and_then(|o| o.get("cookies"))
        .and_then(Value::as_object)
    {
        for (k, v) in p {
            merged.insert(k.clone(), lua_str(v.clone()));
        }
    }
    for (k, v) in cookies {
        merged.insert(k.clone(), v.clone());
    }
    for (k, v) in changed {
        merged.insert(k.clone(), v.clone());
    }
    let mut cookie_map = Map::new();
    for (k, v) in merged {
        cookie_map.insert(k, Value::String(v));
    }
    let mut payload = Map::new();
    payload.insert("cookies".into(), Value::Object(cookie_map));
    let next_api = if !api_key.is_empty() {
        api_key.to_string()
    } else {
        prev_api
    };
    payload.insert("api_key".into(), Value::String(next_api));
    let prev_text = |key: &str| -> String {
        prev_obj
            .and_then(|o| o.get(key))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let next_ticket = if !wr_ticket.is_empty() {
        wr_ticket.to_string()
    } else {
        prev_text("wr_ticket")
    };
    let next_wrpa = if !wr_wrpa.is_empty() {
        wr_wrpa.to_string()
    } else {
        prev_text("wr_wrpa")
    };
    payload.insert("wr_ticket".into(), Value::String(next_ticket));
    payload.insert("wr_wrpa".into(), Value::String(next_wrpa));
    if let Some(account) = prev_obj
        .and_then(|o| o.get("account"))
        .filter(|v| v.is_object())
    {
        payload.insert("account".into(), account.clone());
    }
    Ok(Some(payload))
}

/// Refresh cookies/tickets after a successful request. Refuses to overwrite a
/// newer login (different api_key) and never writes back an empty api_key.
pub fn persist_cookie_refresh(
    api_key: &str,
    wr_ticket: &str,
    wr_wrpa: &str,
    cookies: &BTreeMap<String, String>,
    changed: &BTreeMap<String, String>,
) -> Result<(), String> {
    with_credentials_lock(|| {
        let prev = try_load_session_payload(None);
        if let Some(payload) =
            build_cookie_refresh_payload(prev, api_key, wr_ticket, wr_wrpa, cookies, changed)?
        {
            save_session_payload(&Value::Object(payload), None)?;
        }
        Ok(())
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CredentialStatus {
    pub has_api_key: bool,
    pub has_session: bool,
    pub creds_ok: bool,
    pub account_name: String,
}

fn status_from_payload(payload: &Map<String, Value>) -> CredentialStatus {
    let api_key = payload.get("api_key").and_then(Value::as_str).unwrap_or("");
    let skey = payload
        .get("cookies")
        .and_then(Value::as_object)
        .and_then(|c| c.get("wr_skey"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let account_name = payload
        .get("account")
        .and_then(Value::as_object)
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    CredentialStatus {
        has_api_key: !api_key.is_empty(),
        has_session: !skey.is_empty(),
        creds_ok: !api_key.is_empty() && !skey.is_empty(),
        account_name: account_name.to_string(),
    }
}

fn migrate_legacy_for_status(
    store: &dyn keychain::KeychainStore,
    settings: &Path,
    session: &Path,
) -> Result<Map<String, Value>, String> {
    if !settings.is_file() {
        return Ok(Map::new());
    }
    let legacy = match load_credentials_from_files(settings, session) {
        Ok(legacy) => legacy,
        Err(e)
            if e == "Private credentials need an API key and WeRead session"
                || e.starts_with("Credential file has an unexpected format") =>
        {
            return Ok(Map::new());
        }
        Err(e) => return Err(e),
    };
    let payload = payload_from_credentials(&legacy);
    let raw = keychain::encode_session_payload(&payload)
        .map_err(|e| format!("无法迁移凭据到钥匙串：{e}"))?;
    store
        .save(&raw)
        .map_err(|e| format!("无法迁移凭据到钥匙串：{e}"))?;
    scrub_legacy_files(settings, session)?;
    Ok(payload)
}

pub fn credential_status() -> Result<CredentialStatus, String> {
    let settings = settings_path();
    let session = cookie_state_path();
    if !keychain_mode() {
        if !settings.is_file() {
            return Ok(CredentialStatus::default());
        }
        let loaded = match load_credentials_from_files(&settings, &session) {
            Ok(loaded) => loaded,
            Err(e)
                if e == "Private credentials need an API key and WeRead session"
                    || e.starts_with("Credential file has an unexpected format") =>
            {
                return Ok(CredentialStatus::default());
            }
            Err(e) => return Err(e),
        };
        return Ok(status_from_payload(&payload_from_credentials(&loaded)));
    }
    with_credentials_lock(|| {
        let store = &keychain::SystemStore;
        let payload = match store.load() {
            Ok(Some(bytes)) => match keychain::parse_session_payload(&bytes) {
                Some(payload) => {
                    if legacy_files_exist(&settings, &session) {
                        scrub_legacy_files(&settings, &session)?;
                    }
                    payload
                }
                None => migrate_legacy_for_status(store, &settings, &session)?,
            },
            Ok(None) => migrate_legacy_for_status(store, &settings, &session)?,
            Err(e) => return Err(format!("读取钥匙串失败：{e}")),
        };
        Ok(status_from_payload(&payload))
    })
}

pub fn save_manual_credentials(api_key: &str, skey: &str) -> Result<(), String> {
    if !keychain_mode() {
        return Err("当前未启用 macOS 钥匙串存储".into());
    }
    let payload = payload_for_manual_credentials(api_key, skey);
    with_credentials_lock(|| {
        save_payload_to_store(&keychain::SystemStore, &Value::Object(payload))?;
        scrub_legacy_files(&settings_path(), &cookie_state_path())
    })
}

pub fn set_api_key(api_key: &str) -> Result<(), String> {
    if !keychain_mode() {
        return Err("当前未启用 macOS 钥匙串存储".into());
    }
    with_credentials_lock(|| {
        let store = &keychain::SystemStore;
        let mut payload = match store.load() {
            Ok(Some(bytes)) => {
                keychain::parse_session_payload(&bytes).unwrap_or_else(empty_payload)
            }
            Ok(None) => empty_payload(),
            Err(e) => return Err(format!("读取钥匙串失败：{e}")),
        };
        payload.insert("api_key".into(), Value::String(api_key.trim().to_string()));
        save_payload_to_store(store, &Value::Object(payload))
    })
}

pub fn clear_session_preserving_api_key() -> Result<bool, String> {
    if !keychain_mode() {
        return Err("当前未启用 macOS 钥匙串存储".into());
    }
    with_credentials_lock(|| {
        let store = &keychain::SystemStore;
        let settings = settings_path();
        let session = cookie_state_path();
        let mut removed = false;
        let parsed = match store.load() {
            Ok(Some(bytes)) => match keychain::parse_session_payload(&bytes) {
                Some(payload) => Some(payload),
                None => {
                    store
                        .delete()
                        .map_err(|e| format!("删除损坏的钥匙串项失败：{e}"))?;
                    removed = true;
                    None
                }
            },
            Ok(None) => Some(empty_payload()),
            Err(e) => return Err(format!("读取钥匙串失败：{e}")),
        };
        if let Some(payload) = parsed {
            if payload_has_session(&payload) {
                let cleared = payload_after_clearing_session(&payload);
                let api_key = cleared.get("api_key").and_then(Value::as_str).unwrap_or("");
                if api_key.is_empty() {
                    store
                        .delete()
                        .map_err(|e| format!("删除钥匙串项失败：{e}"))?;
                } else {
                    save_payload_to_store(store, &Value::Object(cleared))?;
                }
                removed = true;
            }
        }
        if legacy_files_exist(&settings, &session) {
            scrub_legacy_files(&settings, &session)?;
            removed = true;
        }
        Ok(removed)
    })
}

pub fn clear_all_credentials() -> Result<bool, String> {
    if !keychain_mode() {
        return Err("当前未启用 macOS 钥匙串存储".into());
    }
    with_credentials_lock(|| {
        let store = &keychain::SystemStore;
        let settings = settings_path();
        let session = cookie_state_path();
        let mut removed = store
            .delete()
            .map_err(|e| format!("删除钥匙串项失败：{e}"))?;
        if legacy_files_exist(&settings, &session) {
            scrub_legacy_files(&settings, &session)?;
            removed = true;
        }
        match store.load() {
            Ok(None) => {}
            Ok(Some(_)) => return Err("钥匙串项仍然存在".into()),
            Err(e) => return Err(format!("复核钥匙串失败：{e}")),
        }
        Ok(removed)
    })
}

pub fn clear_saved_session() -> bool {
    if keychain_mode() {
        return clear_all_credentials().unwrap_or(false);
    }
    let settings = settings_path();
    let session = cookie_state_path();
    let mut removed = fs::remove_file(&session).is_ok();
    if fs::remove_file(&settings).is_ok() {
        removed = true;
    }
    removed
}

#[cfg(test)]
fn clear_saved_session_with(
    store: &dyn keychain::KeychainStore,
    settings: &Path,
    session: &Path,
) -> bool {
    let mut removed = match store.delete() {
        Ok(removed) => removed,
        Err(_) => return false,
    };
    if fs::remove_file(session).is_ok() {
        removed = true;
    }
    if fs::remove_file(settings).is_ok() {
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
    use super::PROTECTED_MAGIC;

    pub fn seal(plain: &[u8]) -> Result<Vec<u8>, String> {
        if plain.is_empty() {
            return Ok(Vec::new());
        }
        Ok([PROTECTED_MAGIC, plain].concat())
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

#[cfg(test)]
mod keychain_tests {
    use super::*;
    use crate::creds::keychain::test_store::MemoryStore;
    use serde_json::json;

    fn test_key(suffix: &str) -> String {
        format!("wrk-{suffix}")
    }

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("weread-creds-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_legacy_files(root: &Path) -> (PathBuf, PathBuf) {
        let settings = root.join("weread-live-settings.lua");
        let session = root.join("session-cookies.json");
        fs::write(
            &settings,
            "-- legacy test\nreturn {\n  api_key = \"wrk-legacy-test-key\",\n  cookies = { [\"wr_skey\"] = \"base-skey\" },\n  wr_ticket = \"base-ticket\",\n  wr_wrpa = \"base-wrpa\",\n}\n",
        )
        .unwrap();
        let legacy_session = json!({
            "cookies": {"wr_skey": "session-skey", "wr_vid": "vid"},
            "api_key": "ignored",
            "wr_ticket": "session-ticket",
            "wr_wrpa": "",
            "account": {"name": "测试账号", "user_vid": "123"}
        });
        save_session_payload(&legacy_session, Some(&session)).unwrap();
        (settings, session)
    }

    #[test]
    fn credentials_from_keychain_payload_are_validated() {
        let payload = json!({
            "cookies": {"wr_skey": "s", "extra": "e"},
            "api_key": test_key("keychain-test-key"),
            "wr_ticket": "ticket",
            "wr_wrpa": "wrpa",
            "account": {"name": "测试账号"}
        });
        let map = keychain::parse_session_value(&payload).unwrap();
        let credentials = credentials_from_payload(&map);
        assert_eq!(credentials.api_key, "wrk-keychain-test-key");
        assert_eq!(
            credentials.cookies.get("wr_skey").map(String::as_str),
            Some("s")
        );
        assert_eq!(credentials.wr_ticket, "ticket");
        assert_eq!(credentials.wr_wrpa, "wrpa");
        assert!(credentials_usable(&credentials));
    }

    #[test]
    fn keychain_session_payload_store_roundtrips_and_rejects_corruption() {
        let store = MemoryStore::new(None);
        let payload = json!({
            "cookies": {"wr_skey": "s"},
            "api_key": test_key("keychain-test-key"),
            "wr_ticket": "",
            "wr_wrpa": ""
        });
        save_payload_to_store(&store, &payload).unwrap();
        let loaded = load_payload_from_store(&store);
        assert_eq!(loaded["cookies"]["wr_skey"], json!("s"));
        assert_eq!(loaded["api_key"], json!("wrk-keychain-test-key"));
        let corrupt = MemoryStore::new(Some(b"not json".to_vec()));
        assert_eq!(load_payload_from_store(&corrupt), json!({}));
        let bad_cookie = MemoryStore::new(Some(br#"{"cookies":{"wr_skey":7}}"#.to_vec()));
        assert_eq!(load_payload_from_store(&bad_cookie), json!({}));
    }

    #[test]
    fn keychain_credentials_take_priority_over_legacy_files() {
        let root = temp_root("priority");
        let (settings, session) = write_legacy_files(&root);
        let payload = json!({
            "cookies": {"wr_skey": "kc-skey", "wr_vid": "kc-vid"},
            "api_key": test_key("keychain-test-key"),
            "wr_ticket": "kc-ticket",
            "wr_wrpa": "kc-wrpa"
        });
        let store = MemoryStore::new(Some(serde_json::to_vec(&payload).unwrap()));
        let credentials = load_credentials_from_store(&store, &settings, &session).unwrap();
        assert_eq!(credentials.api_key, "wrk-keychain-test-key");
        assert_eq!(
            credentials.cookies.get("wr_skey").map(String::as_str),
            Some("kc-skey")
        );
        assert_eq!(
            credentials.cookies.get("wr_vid").map(String::as_str),
            Some("kc-vid")
        );
        assert_eq!(credentials.wr_ticket, "kc-ticket");
        assert_eq!(credentials.wr_wrpa, "kc-wrpa");
        // 钥匙串已有可用凭据时，遗留明文文件也必须清掉。
        assert!(!settings.exists());
        assert!(!session.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_credentials_migrate_to_keychain_store() {
        let root = temp_root("migrate");
        let (settings, session) = write_legacy_files(&root);
        let store = MemoryStore::new(None);
        let credentials = load_credentials_from_store(&store, &settings, &session).unwrap();
        assert_eq!(credentials.api_key, "wrk-legacy-test-key");
        assert_eq!(
            credentials.cookies.get("wr_skey").map(String::as_str),
            Some("session-skey")
        );
        assert_eq!(
            credentials.cookies.get("wr_vid").map(String::as_str),
            Some("vid")
        );
        assert_eq!(credentials.wr_ticket, "session-ticket");
        assert_eq!(credentials.wr_wrpa, "base-wrpa");

        let stored = keychain::parse_session_payload(&store.data().unwrap()).unwrap();
        assert_eq!(stored["api_key"], json!("wrk-legacy-test-key"));
        assert_eq!(stored["cookies"]["wr_skey"], json!("session-skey"));
        assert_eq!(stored["wr_ticket"], json!("session-ticket"));
        assert_eq!(stored["wr_wrpa"], json!("base-wrpa"));
        assert_eq!(stored["account"]["name"], json!("测试账号"));
        assert!(!settings.exists());
        assert!(!session.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_keychain_item_is_replaced_by_migration() {
        let root = temp_root("migrate-corrupt");
        let (settings, session) = write_legacy_files(&root);
        let store = MemoryStore::new(Some(b"not json".to_vec()));
        let credentials = load_credentials_from_store(&store, &settings, &session).unwrap();
        assert_eq!(credentials.api_key, "wrk-legacy-test-key");
        assert!(keychain::parse_session_payload(&store.data().unwrap()).is_some());
        assert!(!settings.exists());
        assert!(!session.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_migration_failure_preserves_plaintext_files() {
        let root = temp_root("migrate-fail");
        let (settings, session) = write_legacy_files(&root);
        let settings_before = fs::read(&settings).unwrap();
        let session_before = fs::read(&session).unwrap();
        let store = MemoryStore::new(None);
        store.set_failures(false, true, false);
        let error = load_credentials_from_store(&store, &settings, &session).unwrap_err();
        assert!(error.contains("macOS Keychain"), "{error}");
        assert_eq!(fs::read(&settings).unwrap(), settings_before);
        assert_eq!(fs::read(&session).unwrap(), session_before);
        assert!(store.data().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn keychain_read_error_is_not_masked_by_legacy_migration() {
        let root = temp_root("read-fail");
        let (settings, session) = write_legacy_files(&root);
        let store = MemoryStore::new(None);
        store.set_failures(true, false, false);
        let error = load_credentials_from_store(&store, &settings, &session).unwrap_err();
        assert!(error.contains("macOS Keychain"), "{error}");
        assert!(settings.exists());
        assert!(session.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_migration_does_not_consume_unusable_files() {
        let root = temp_root("migrate-invalid");
        let settings = root.join("weread-live-settings.lua");
        let session = root.join("session-cookies.json");
        fs::write(
            &settings,
            "-- incomplete\nreturn {\n  api_key = \"wrk-legacy-test-key\",\n  cookies = {},\n}\n",
        )
        .unwrap();
        let before = fs::read(&settings).unwrap();
        let store = MemoryStore::new(None);
        let error = load_credentials_from_store(&store, &settings, &session).unwrap_err();
        assert_eq!(
            error,
            "Private credentials need an API key and WeRead session"
        );
        assert_eq!(fs::read(&settings).unwrap(), before);
        assert!(store.data().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_saved_session_removes_keychain_and_legacy_files() {
        let root = temp_root("clear");
        let (settings, session) = write_legacy_files(&root);
        let store = MemoryStore::new(Some(b"{\"cookies\":{}}".to_vec()));
        assert!(clear_saved_session_with(&store, &settings, &session));
        assert!(store.data().is_none());
        assert!(!settings.exists());
        assert!(!session.exists());
        assert!(!clear_saved_session_with(&store, &settings, &session));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_saved_session_reports_keychain_delete_failure() {
        let root = temp_root("clear-fail");
        let (settings, session) = write_legacy_files(&root);
        let store = MemoryStore::new(Some(b"{\"cookies\":{}}".to_vec()));
        store.set_failures(false, false, true);
        assert!(!clear_saved_session_with(&store, &settings, &session));
        assert!(store.data().is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn status_from_payload_distinguishes_partial_credentials() {
        let full = json!({
            "cookies": {"wr_skey": "s"},
            "api_key": test_key("status-test-key"),
            "account": {"name": "账号名"}
        });
        let status = status_from_payload(&keychain::parse_session_value(&full).unwrap());
        assert!(status.has_api_key && status.has_session && status.creds_ok);
        assert_eq!(status.account_name, "账号名");

        let no_session = json!({"cookies": {}, "api_key": test_key("status-test-key")});
        let status = status_from_payload(&keychain::parse_session_value(&no_session).unwrap());
        assert!(status.has_api_key && !status.has_session && !status.creds_ok);

        let no_key = json!({"cookies": {"wr_skey": "s"}, "api_key": ""});
        let status = status_from_payload(&keychain::parse_session_value(&no_key).unwrap());
        assert!(!status.has_api_key && status.has_session && !status.creds_ok);
    }

    #[test]
    fn status_migration_saves_payload_and_cleans_plaintext() {
        let root = temp_root("status-migrate");
        let (settings, session) = write_legacy_files(&root);
        let store = MemoryStore::new(None);
        let payload = migrate_legacy_for_status(&store, &settings, &session).unwrap();
        assert_eq!(payload["api_key"], json!("wrk-legacy-test-key"));
        assert_eq!(payload["cookies"]["wr_skey"], json!("session-skey"));
        assert_eq!(payload["account"]["name"], json!("测试账号"));
        assert!(!settings.exists());
        assert!(!session.exists());
        let stored = keychain::parse_session_payload(&store.data().unwrap()).unwrap();
        assert_eq!(stored["api_key"], json!("wrk-legacy-test-key"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn status_migration_leaves_plaintext_when_keychain_write_fails() {
        let root = temp_root("status-migrate-fail");
        let (settings, session) = write_legacy_files(&root);
        let store = MemoryStore::new(None);
        store.set_failures(false, true, false);
        let error = migrate_legacy_for_status(&store, &settings, &session).unwrap_err();
        assert!(error.contains("钥匙串"), "{error}");
        assert!(settings.exists());
        assert!(session.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scrub_legacy_files_rejects_directories_without_touching_settings() {
        let root = temp_root("scrub-dir");
        let settings = root.join("weread-live-settings.lua");
        let session = root.join("session-cookies.json");
        fs::write(&settings, "legacy").unwrap();
        fs::create_dir(&session).unwrap();
        assert!(scrub_legacy_files(&settings, &session).is_err());
        assert!(settings.exists(), "settings must survive a failed scrub");
        assert!(session.is_dir());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_credentials_payload_contains_session_and_account() {
        let payload = payload_for_manual_credentials("  wrk-manual-test-key  ", "manual-skey");
        assert_eq!(payload["api_key"], json!("wrk-manual-test-key"));
        assert_eq!(payload["cookies"]["wr_skey"], json!("manual-skey"));
        assert_eq!(payload["wr_ticket"], json!(""));
        assert_eq!(payload["wr_wrpa"], json!(""));
        assert_eq!(payload["account"]["name"], json!(""));
        assert_eq!(payload["account"]["login_method"], json!("manual"));
        assert_eq!(
            payload,
            keychain::parse_session_value(&Value::Object(payload.clone())).unwrap()
        );
    }

    #[test]
    fn cookie_refresh_never_writes_empty_api_key_when_previous_read_fails() {
        let cookies = BTreeMap::from([
            ("wr_skey".to_string(), "new-skey".to_string()),
            ("wr_vid".to_string(), "vid".to_string()),
        ]);
        let changed = BTreeMap::from([("wr_skey".to_string(), "new-skey".to_string())]);
        let error = build_cookie_refresh_payload(
            Err("读取钥匙串失败：locked".into()),
            "wrk-current-test-key",
            "",
            "",
            &cookies,
            &changed,
        )
        .unwrap_err();
        assert!(error.contains("钥匙串"));

        let payload = build_cookie_refresh_payload(
            Ok(Value::Object(Map::new())),
            "wrk-current-test-key",
            "ticket",
            "wrpa",
            &cookies,
            &changed,
        )
        .unwrap()
        .expect("payload");
        assert_eq!(payload["api_key"], json!("wrk-current-test-key"));
        assert_eq!(payload["cookies"]["wr_skey"], json!("new-skey"));
        assert_eq!(payload["cookies"]["wr_vid"], json!("vid"));
        assert_eq!(payload["wr_ticket"], json!("ticket"));
        assert_eq!(payload["wr_wrpa"], json!("wrpa"));
    }

    #[test]
    fn cookie_refresh_keeps_previous_metadata_and_skips_a_newer_login() {
        let previous = json!({
            "cookies": {"wr_skey": "old", "wr_vid": "vid"},
            "api_key": test_key("current-test-key"),
            "wr_ticket": "old-ticket",
            "wr_wrpa": "old-wrpa",
            "account": {"name": "账号"}
        });
        let cookies = BTreeMap::from([("wr_skey".to_string(), "new".to_string())]);
        let changed = BTreeMap::from([("wr_skey".to_string(), "new".to_string())]);
        let payload = build_cookie_refresh_payload(
            Ok(previous.clone()),
            "wrk-current-test-key",
            "",
            "",
            &cookies,
            &changed,
        )
        .unwrap()
        .expect("payload");
        assert_eq!(payload["wr_ticket"], json!("old-ticket"));
        assert_eq!(payload["wr_wrpa"], json!("old-wrpa"));
        assert_eq!(payload["account"]["name"], json!("账号"));
        assert_eq!(payload["cookies"]["wr_vid"], json!("vid"));
        assert_eq!(payload["cookies"]["wr_skey"], json!("new"));

        let skipped = build_cookie_refresh_payload(
            Ok(previous),
            "wrk-other-account-key",
            "",
            "",
            &cookies,
            &changed,
        )
        .unwrap();
        assert!(skipped.is_none());
    }
}
