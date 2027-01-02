//! Shared macOS Keychain storage and session payload validation.
//!
//! Both the GUI and the Worker include this file through `#[path]`, so the
//! Keychain item layout and structural validation stay identical on each side.

use serde_json::{Map, Value};

pub const DEFAULT_SERVICE: &str = "com.nianqianha.weread-downloader";
pub const DEFAULT_ACCOUNT: &str = "credentials";

#[cfg(target_os = "macos")]
mod platform {
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };

    // errSecItemNotFound from Security/SecBase.h.
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

    pub fn load_item(service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        match get_generic_password(service, account) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(err) => Err(format!("读取钥匙串失败（OSStatus {}）：{err}", err.code())),
        }
    }

    pub fn save_item(service: &str, account: &str, data: &[u8]) -> Result<(), String> {
        set_generic_password(service, account, data)
            .map_err(|err| format!("写入钥匙串失败（OSStatus {}）：{err}", err.code()))
    }

    pub fn delete_item(service: &str, account: &str) -> Result<bool, String> {
        match delete_generic_password(service, account) {
            Ok(()) => Ok(true),
            Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(false),
            Err(err) => Err(format!(
                "删除钥匙串项失败（OSStatus {}）：{err}",
                err.code()
            )),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    const UNSUPPORTED: &str = "macOS Keychain is only available on macOS";

    pub fn load_item(_service: &str, _account: &str) -> Result<Option<Vec<u8>>, String> {
        Err(UNSUPPORTED.to_string())
    }

    pub fn save_item(_service: &str, _account: &str, _data: &[u8]) -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }

    pub fn delete_item(_service: &str, _account: &str) -> Result<bool, String> {
        Err(UNSUPPORTED.to_string())
    }
}

/// Read an item by service/account; `Ok(None)` means the item does not exist.
pub fn load_item(service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
    platform::load_item(service, account)
}

/// Create or overwrite an item by service/account.
pub fn save_item(service: &str, account: &str, data: &[u8]) -> Result<(), String> {
    platform::save_item(service, account, data)
}

/// Delete an item by service/account; `Ok(false)` when it was already absent.
pub fn delete_item(service: &str, account: &str) -> Result<bool, String> {
    platform::delete_item(service, account)
}

/// File-level interface for the application credential item.
pub fn load() -> Result<Option<Vec<u8>>, String> {
    load_item(DEFAULT_SERVICE, DEFAULT_ACCOUNT)
}

pub fn save(data: &[u8]) -> Result<(), String> {
    save_item(DEFAULT_SERVICE, DEFAULT_ACCOUNT, data)
}

pub fn delete() -> Result<bool, String> {
    delete_item(DEFAULT_SERVICE, DEFAULT_ACCOUNT)
}

/// Storage abstraction so GUI/Worker logic can be tested without a real Keychain.
pub trait KeychainStore {
    fn load(&self) -> Result<Option<Vec<u8>>, String>;
    fn save(&self, data: &[u8]) -> Result<(), String>;
    fn delete(&self) -> Result<bool, String>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemStore;

impl KeychainStore for SystemStore {
    fn load(&self) -> Result<Option<Vec<u8>>, String> {
        self::load()
    }

    fn save(&self, data: &[u8]) -> Result<(), String> {
        self::save(data)
    }

    fn delete(&self) -> Result<bool, String> {
        self::delete()
    }
}

/// Validate and normalize a session payload.
///
/// Only a JSON object with a `cookies` object of string values, optional string
/// `api_key`/`wr_ticket`/`wr_wrpa`, and an optional `account` object is accepted.
pub fn parse_session_payload(bytes: &[u8]) -> Option<Map<String, Value>> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    parse_session_value(&value)
}

pub fn parse_session_value(value: &Value) -> Option<Map<String, Value>> {
    let obj = value.as_object()?;
    let cookies_obj = obj.get("cookies")?.as_object()?;
    let mut cookies = Map::new();
    for (key, value) in cookies_obj {
        let Value::String(text) = value else {
            return None;
        };
        cookies.insert(key.clone(), Value::String(text.clone()));
    }
    let mut out = Map::new();
    out.insert("cookies".into(), Value::Object(cookies));
    for key in ["api_key", "wr_ticket", "wr_wrpa"] {
        let text = match obj.get(key) {
            Some(Value::String(text)) => text.clone(),
            Some(_) => return None,
            None => String::new(),
        };
        out.insert(key.to_string(), Value::String(text));
    }
    if let Some(account) = obj.get("account") {
        if !account.is_object() {
            return None;
        }
        out.insert("account".into(), account.clone());
    }
    Some(out)
}

pub fn encode_session_payload(payload: &Map<String, Value>) -> Result<Vec<u8>, String> {
    serde_json::to_vec(payload).map_err(|err| format!("编码会话数据失败：{err}"))
}

#[allow(dead_code)] // Worker saves arbitrary payloads; GUI only saves typed maps.
pub fn encode_payload_value(value: &Value) -> Result<Vec<u8>, String> {
    serde_json::to_vec(value).map_err(|err| format!("编码会话数据失败：{err}"))
}

#[cfg(test)]
pub(crate) mod test_store {
    use super::KeychainStore;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Inner {
        data: Option<Vec<u8>>,
        fail_load: bool,
        fail_save: bool,
        fail_delete: bool,
    }

    pub struct MemoryStore {
        inner: Mutex<Inner>,
    }

    impl MemoryStore {
        pub fn new(data: Option<Vec<u8>>) -> Self {
            Self {
                inner: Mutex::new(Inner {
                    data,
                    ..Inner::default()
                }),
            }
        }

        pub fn data(&self) -> Option<Vec<u8>> {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .data
                .clone()
        }

        pub fn set_failures(&self, load: bool, save: bool, delete: bool) {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.fail_load = load;
            inner.fail_save = save;
            inner.fail_delete = delete;
        }
    }

    impl KeychainStore for MemoryStore {
        fn load(&self) -> Result<Option<Vec<u8>>, String> {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.fail_load {
                return Err("simulated load failure".into());
            }
            Ok(inner.data.clone())
        }

        fn save(&self, data: &[u8]) -> Result<(), String> {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.fail_save {
                return Err("simulated save failure".into());
            }
            inner.data = Some(data.to_vec());
            Ok(())
        }

        fn delete(&self) -> Result<bool, String> {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.fail_delete {
                return Err("simulated delete failure".into());
            }
            Ok(inner.data.take().is_some())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_store::MemoryStore;
    use super::{
        encode_session_payload, parse_session_payload, parse_session_value, KeychainStore,
    };
    use serde_json::json;

    const TEST_API_KEY: &str = "wrk-test-key";

    #[test]
    fn valid_payload_is_normalized_and_keeps_account() {
        let bytes = serde_json::to_vec(&json!({
            "cookies": {"wr_skey": "s", "extra": "e"},
            "api_key": TEST_API_KEY,
            "account": {"name": "测试账号"},
            "unknown": 1
        }))
        .unwrap();
        let parsed = parse_session_payload(&bytes).unwrap();
        assert_eq!(parsed["cookies"]["wr_skey"], json!("s"));
        assert_eq!(parsed["cookies"]["extra"], json!("e"));
        assert_eq!(parsed["api_key"], json!(TEST_API_KEY));
        assert_eq!(parsed["wr_ticket"], json!(""));
        assert_eq!(parsed["wr_wrpa"], json!(""));
        assert_eq!(parsed["account"]["name"], json!("测试账号"));
        assert!(!parsed.contains_key("unknown"));
    }

    #[test]
    fn malformed_or_mistyped_payload_is_rejected() {
        for bad in [
            r#"[]"#,
            r#"{}"#,
            r#"{"api_key":"x"}"#,
            r#"{"cookies":[]}"#,
            r#"{"cookies":{"wr_skey":1}}"#,
            r#"{"cookies":{},"api_key":1}"#,
            r#"{"cookies":{},"wr_ticket":false}"#,
            r#"{"cookies":{},"wr_wrpa":[]}"#,
            r#"{"cookies":{},"account":"name"}"#,
        ] {
            assert!(parse_session_payload(bad.as_bytes()).is_none(), "{bad}");
        }
        assert!(parse_session_payload(&[0xff, 0xfe]).is_none());
    }

    #[test]
    fn payload_roundtrips_through_utf8_json() {
        let original = json!({
            "cookies": {"wr_skey": "skey", "wr_vid": "vid"},
            "api_key": TEST_API_KEY,
            "wr_ticket": "ticket",
            "wr_wrpa": "wrpa",
            "account": {"name": "账号", "user_vid": "42"}
        });
        let normalized = parse_session_value(&original).unwrap();
        let bytes = encode_session_payload(&normalized).unwrap();
        assert_eq!(parse_session_payload(&bytes).unwrap(), normalized);
    }

    #[test]
    fn memory_store_supports_injection_and_failure_modes() {
        let store = MemoryStore::new(None);
        assert!(store.load().unwrap().is_none());
        store.save(b"one").unwrap();
        assert_eq!(store.load().unwrap().as_deref(), Some(&b"one"[..]));
        assert_eq!(store.data().as_deref(), Some(&b"one"[..]));
        assert!(store.delete().unwrap());
        assert!(!store.delete().unwrap());

        store.save(b"two").unwrap();
        store.set_failures(true, false, false);
        assert!(store.load().is_err());
        store.set_failures(false, true, false);
        assert!(store.save(b"three").is_err());
        assert_eq!(store.data().as_deref(), Some(&b"two"[..]));
        store.set_failures(false, false, true);
        assert!(store.delete().is_err());
        assert_eq!(store.data().as_deref(), Some(&b"two"[..]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_keychain_item_roundtrip_update_and_idempotent_delete() {
        use super::{delete_item, load_item, save_item};
        use std::time::{SystemTime, UNIX_EPOCH};

        struct Cleanup {
            service: String,
            account: String,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = delete_item(&self.service, &self.account);
            }
        }

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let service = format!(
            "com.nianqianha.weread-downloader.test.{}-{stamp}",
            std::process::id()
        );
        let account = "credentials-test";
        let _cleanup = Cleanup {
            service: service.clone(),
            account: account.to_string(),
        };

        // 探测 Keychain 可用性：锁定的钥匙串或受限 CI 环境明确打印跳过原因，
        // 不能静默当作通过。
        if let Err(err) = delete_item(&service, account) {
            eprintln!("SKIP macOS Keychain integration test: Keychain unavailable: {err}");
            return;
        }

        let first = serde_json::to_vec(&json!({
            "cookies": {"wr_skey": "first"},
            "api_key": TEST_API_KEY
        }))
        .unwrap();
        if let Err(err) = save_item(&service, account, &first) {
            eprintln!(
                "SKIP macOS Keychain integration test: Keychain unavailable for write: {err}"
            );
            return;
        }
        assert_eq!(
            load_item(&service, account).unwrap().as_deref(),
            Some(first.as_slice())
        );

        let second = serde_json::to_vec(&json!({
            "cookies": {"wr_skey": "second", "姓名": "测试"},
            "api_key": TEST_API_KEY
        }))
        .unwrap();
        save_item(&service, account, &second).expect("update Keychain item");
        assert_eq!(
            load_item(&service, account).unwrap().as_deref(),
            Some(second.as_slice())
        );

        assert!(delete_item(&service, account).expect("delete Keychain item"));
        assert!(!delete_item(&service, account).expect("second delete is idempotent"));
        assert!(load_item(&service, account).unwrap().is_none());
    }
}
