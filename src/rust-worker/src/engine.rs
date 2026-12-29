// Rust port of weread_desktop.py (engine CLI commands, download pipeline,
// checkpoint/resume, annotations/audit, images manifest, unified appendix).
use crate::creds::{self, Credentials};
use crate::error::{
    error_kind_name, is_checksum_fault, is_rate_limited, is_transient, EResult, EngErr,
};
use crate::http_client::{json_value, status_error, HttpClient};
use crate::logger;
use crate::lua_rt;
use crate::util::{now_unix, read_text};
use mlua::Lua;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const CHAPTER_HTML_LIMIT: usize = 16 * 1024 * 1024;
pub const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0";

pub static DROPPED_ANNOTATION_FRAGMENTS: AtomicI64 = AtomicI64::new(0);

#[derive(Clone)]
pub struct Env {
    pub private: PathBuf,
    pub output: PathBuf,
    pub plugin_dir: PathBuf,
    pub web_base: String,
    pub api_url: String,
}

impl Env {
    pub fn from_env(output_override: Option<PathBuf>) -> Result<Self, String> {
        let private = creds::private_dir();
        let output = output_override.unwrap_or_else(|| private.join("exports"));
        let plugin_dir = find_plugin_dir()?;
        let api_url = std::env::var("WEREAD_API_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://i.weread.qq.com/api/agent/gateway".to_string());
        let web_base = std::env::var("WEREAD_WEB_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://weread.qq.com".to_string());
        Ok(Env {
            private,
            output,
            plugin_dir,
            web_base: web_base.trim_end_matches('/').to_string(),
            api_url,
        })
    }
}

pub fn find_plugin_dir() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("WEREAD_PLUGIN_DIR") {
        let path = PathBuf::from(p);
        if path.is_dir() {
            return Ok(path);
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for rel in [
                "kindle_data/03_插件源码与解压文件/weread.koplugin",
                "_internal/kindle_data/03_插件源码与解压文件/weread.koplugin",
                "03_插件源码与解压文件/weread.koplugin",
            ] {
                candidates.push(dir.join(rel));
            }
            if let Some(parent) = dir.parent() {
                candidates.push(
                    parent
                        .join("WeReadWorker")
                        .join("kindle_data")
                        .join("03_插件源码与解压文件")
                        .join("weread.koplugin"),
                );
                candidates.push(
                    parent
                        .join("WeReadWorker")
                        .join("_internal")
                        .join("kindle_data")
                        .join("03_插件源码与解压文件")
                        .join("weread.koplugin"),
                );
            }
        }
    }
    if let Ok(root) = std::env::var("WEREAD_KINDLE_ROOT") {
        candidates.push(
            PathBuf::from(root)
                .join("03_插件源码与解压文件")
                .join("weread.koplugin"),
        );
    }
    for c in &candidates {
        if c.is_dir() {
            return Ok(c.clone());
        }
    }
    Err("未找到微信读书 Lua 插件目录。它应位于 <各类>/Kindle/03_插件源码与解压文件/weread.koplugin；若你移动过它，请设置环境变量 WEREAD_KINDLE_ROOT 指向 Kindle 目录。".to_string())
}

// ----------------------------------------------------------------- values

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub fn str_of(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

pub fn json_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) => {
            if n.as_i64().is_some() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

pub fn int_val(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
        Value::Bool(b) if *b => 1,
        _ => 0,
    }
}

fn get_or<'a>(obj: &'a Map<String, Value>, key: &str, fallback: &'a Value) -> &'a Value {
    obj.get(key).unwrap_or(fallback)
}

fn get_first_truthy<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if truthy(v) {
                return Some(v);
            }
        }
    }
    None
}

pub fn unique_ranges(rows: &[Value]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        if let Some(r) = row.get("range") {
            if truthy(r) {
                let s = str_of(r);
                if seen.insert(s.clone()) {
                    out.push(s);
                }
            }
        }
    }
    out
}

// ----------------------------------------------------------------- WeRead

pub struct WeRead {
    pub http: HttpClient,
    pub lua: Lua,
    pub env: Env,
    pub api_key: String,
    pub wr_ticket: String,
    pub wr_wrpa: String,
    initial_cookies: BTreeMap<String, String>,
}

impl WeRead {
    pub fn new(credentials: &Credentials, lua: Lua, env: Env) -> EResult<Self> {
        let http = HttpClient::new(&env.web_base, credentials.cookies.clone())?;
        let initial = credentials.cookies.clone();
        Ok(WeRead {
            http,
            lua,
            env,
            api_key: credentials.api_key.clone(),
            wr_ticket: credentials.wr_ticket.clone(),
            wr_wrpa: credentials.wr_wrpa.clone(),
            initial_cookies: initial,
        })
    }

    pub fn reader_url(&self, book_id: &str, chapter_uid: Option<&str>) -> Result<String, String> {
        let url = lua_rt::reader_url(&self.lua, book_id, chapter_uid)?;
        if self.env.web_base != "https://weread.qq.com" {
            Ok(url.replacen("https://weread.qq.com", &self.env.web_base, 1))
        } else {
            Ok(url)
        }
    }

    pub fn persist_cookies(&mut self) {
        let current = self.http.cookies.clone();
        let changed: BTreeMap<String, String> = current
            .iter()
            .filter(|(k, v)| {
                self.initial_cookies
                    .get(*k)
                    .map(|old| old != *v)
                    .unwrap_or(true)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if changed.is_empty() {
            return;
        }
        let prev = creds::load_session_payload(None);
        let prev_obj = prev.as_object();
        let prev_cookies = prev_obj
            .and_then(|o| o.get("cookies"))
            .and_then(|c| c.as_object());
        let mut merged_cookies: BTreeMap<String, String> = BTreeMap::new();
        if let Some(m) = prev_cookies {
            for (k, v) in m {
                merged_cookies.insert(k.clone(), str_of(v));
            }
        }
        for (k, v) in &changed {
            merged_cookies.insert(k.clone(), v.clone());
        }
        let prev_str = |key: &str| -> String {
            prev_obj
                .and_then(|o| o.get(key))
                .map(str_of)
                .unwrap_or_default()
        };
        let api_key = prev_str("api_key");
        let wr_ticket = if !self.wr_ticket.is_empty() {
            self.wr_ticket.clone()
        } else {
            prev_str("wr_ticket")
        };
        let wr_wrpa = if !self.wr_wrpa.is_empty() {
            self.wr_wrpa.clone()
        } else {
            prev_str("wr_wrpa")
        };
        let account = prev_obj
            .and_then(|o| o.get("account"))
            .cloned()
            .filter(|v| v.is_object());
        if creds::save_credentials(&merged_cookies, &api_key, &wr_ticket, &wr_wrpa, account).is_ok()
        {
            for (k, v) in changed {
                self.initial_cookies.insert(k, v);
            }
        }
    }

    pub fn gateway(&mut self, name: &str, params: &Value) -> EResult<Value> {
        self.gateway_timeout(name, params, 45)
    }

    pub fn gateway_timeout(
        &mut self,
        name: &str,
        params: &Value,
        timeout_secs: u64,
    ) -> EResult<Value> {
        let mut payload = Map::new();
        payload.insert("api_name".into(), Value::String(name.to_string()));
        payload.insert("skill_version".into(), Value::String("1.0.5".into()));
        if let Value::Object(p) = params {
            for (k, v) in p {
                payload.insert(k.clone(), v.clone());
            }
        }
        let body = Value::Object(payload);
        let url = self.env.api_url.clone();
        let headers = vec![
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.api_key),
            ),
            ("Origin".to_string(), self.env.web_base.clone()),
            ("Referer".to_string(), format!("{}/", self.env.web_base)),
        ];
        let resp = self
            .http
            .post_json(&url, &body, &headers, timeout_secs, false)?;
        let data = json_value(&resp, &url)?;
        let obj = data
            .as_object()
            .ok_or_else(|| EngErr::Msg(format!("Gateway returned invalid data for {name}")))?;
        let err_code = if obj.contains_key("errCode") {
            obj.get("errCode").unwrap()
        } else {
            get_or(obj, "errcode", &Value::Null)
        };
        let ok = match err_code {
            Value::Null => true,
            Value::Number(n) => n.as_i64().unwrap_or(1) == 0,
            Value::String(s) => s == "0",
            _ => false,
        };
        if !ok {
            return Err(EngErr::Msg(format!(
                "WeRead gateway error for {name}: {}",
                str_of(err_code)
            )));
        }
        Ok(data)
    }

    pub fn reader_state(&mut self, book: &Value, chapter_uid: Option<&str>) -> EResult<Value> {
        let book_id = str_of(book.get("bookId").unwrap_or(&Value::Null));
        let url = self
            .reader_url(&book_id, chapter_uid)
            .map_err(EngErr::Msg)?;
        let web_base = self.env.web_base.clone();
        let guard = |u: &str| crate::http_client::is_allowed_asset_url(u, &web_base);
        let resp =
            self.http
                .get_guarded(&url, &[("Referer".into(), url.clone())], 30, true, &guard)?;
        if !(200..300).contains(&resp.status) {
            return Err(status_error(resp.status, &url, ""));
        }
        let state = lua_rt::reader_state(&self.lua, &resp.body).map_err(EngErr::Msg)?;
        let psvts_ok = state.get("psvts").map(truthy).unwrap_or(false);
        if !psvts_ok {
            return Err(EngErr::Msg("Reader session has no psvts".into()));
        }
        self.persist_cookies();
        Ok(state)
    }

    pub fn chapter_shard(
        &mut self,
        book: &Value,
        chapter: &Value,
        psvts: &str,
        endpoint: &str,
    ) -> EResult<Vec<u8>> {
        let book_id = str_of(book.get("bookId").unwrap_or(&Value::Null));
        let uid = str_of(chapter.get("chapterUid").unwrap_or(&Value::Null));
        let style = endpoint.ends_with("e_2");
        let params =
            lua_rt::make_content_params(&self.lua, &book_id, &uid, psvts, style, now_unix())
                .map_err(EngErr::Msg)?;
        let reader_url = self.reader_url(&book_id, Some(&uid)).map_err(EngErr::Msg)?;
        let url = format!("{}{}", self.env.web_base, endpoint);
        let headers = vec![
            (
                "Content-Type".to_string(),
                "application/json;charset=UTF-8".to_string(),
            ),
            ("Origin".to_string(), self.env.web_base.clone()),
            ("Referer".to_string(), reader_url),
        ];
        let resp = self.http.post_json(&url, &params, &headers, 45, false)?;
        if !(200..300).contains(&resp.status) {
            return Err(status_error(resp.status, &url, ""));
        }
        Ok(resp.body)
    }

    fn chapter_html_once(&mut self, book: &Value, chapter: &Value) -> EResult<(String, String)> {
        let chapter_uid = chapter.get("chapterUid").unwrap_or(&Value::Null).clone();
        let uid_str = str_of(&chapter_uid);
        let state = self.reader_state(book, Some(&uid_str))?;
        let psvts = str_of(state.get("psvts").unwrap_or(&Value::Null));
        let e0 = self.chapter_shard(book, chapter, &psvts, "/web/book/chapter/e_0")?;
        if e0.starts_with(b"{") && e0.windows(b"\"bookId\"".len()).any(|w| w == b"\"bookId\"") {
            let t0 = self.chapter_shard(book, chapter, &psvts, "/web/book/chapter/t_0")?;
            let t1 = self
                .chapter_shard(book, chapter, &psvts, "/web/book/chapter/t_1")
                .unwrap_or_default();
            if t0.len().saturating_add(t1.len()) > CHAPTER_HTML_LIMIT.saturating_mul(4) {
                return Err(EngErr::Msg(format!(
                    "Chapter {uid_str} plain-text shards exceed safety limit"
                )));
            }
            let plain = lua_rt::decode_shards(&self.lua, &t0, &t1, b"").map_err(EngErr::Msg)?;
            if let Value::String(s) = &plain {
                if s.len() > 128 * 1024 * 1024 {
                    return Err(EngErr::Msg(format!(
                        "Chapter {uid_str} plain text exceeds size limit"
                    )));
                }
            }
            let plain_text = match plain {
                Value::String(s) => s,
                other => {
                    return Err(EngErr::Msg(format!(
                        "Chapter {uid_str} plain-text shards decoded to {}, not text",
                        json_type_name(&other)
                    )));
                }
            };
            if plain_text.len() > CHAPTER_HTML_LIMIT {
                return Err(EngErr::Msg(format!(
                    "Chapter {uid_str} plain text exceeds safety limit"
                )));
            }
            let xhtml =
                lua_rt::txt_to_xhtml(&self.lua, plain_text.as_bytes()).map_err(EngErr::Msg)?;
            if xhtml.len() > CHAPTER_HTML_LIMIT {
                return Err(EngErr::Msg(format!(
                    "Chapter {uid_str} plain-text XHTML exceeds safety limit"
                )));
            }
            return Ok((xhtml, String::new()));
        }
        let e1 = self.chapter_shard(book, chapter, &psvts, "/web/book/chapter/e_1")?;
        let e3 = self.chapter_shard(book, chapter, &psvts, "/web/book/chapter/e_3")?;
        if e0.len() + e1.len() + e3.len() > CHAPTER_HTML_LIMIT * 4 {
            return Err(EngErr::Msg("Encoded chapter exceeds safety limit".into()));
        }
        let decoded = lua_rt::decode_shards(&self.lua, &e0, &e1, &e3).map_err(EngErr::Msg)?;
        let mut xhtml = match decoded {
            Value::String(s) => s,
            other => {
                return Err(EngErr::Msg(format!(
                    "Chapter {uid_str} decoded to {}, not text",
                    json_type_name(&other)
                )));
            }
        };
        if xhtml.len() > CHAPTER_HTML_LIMIT {
            return Err(EngErr::Msg(
                "Decoded chapter exceeds 16 MiB safety limit".into(),
            ));
        }
        xhtml = normalize_chapter_xhtml(xhtml, &self.lua).map_err(EngErr::Msg)?;
        if xhtml.len() > CHAPTER_HTML_LIMIT {
            return Err(EngErr::Msg(
                "Decoded chapter exceeds 16 MiB safety limit".into(),
            ));
        }
        let mut css = String::new();
        let css_result: EResult<Option<lua_rt::SanitizedCss>> = (|| {
            let css_state = self.reader_state(book, Some(&uid_str))?;
            let css_psvts = str_of(css_state.get("psvts").unwrap_or(&Value::Null));
            let shard = self.chapter_shard(book, chapter, &css_psvts, "/web/book/chapter/e_2")?;
            let decoded_css = lua_rt::decode_shard(&self.lua, &shard).map_err(EngErr::Msg)?;
            match decoded_css {
                Value::String(s) => {
                    let bytes = s.into_bytes();
                    Ok(lua_rt::sanitize_css(&self.lua, &bytes))
                }
                _ => Ok(None),
            }
        })();
        match css_result {
            Ok(Some(outcome)) => match outcome.css {
                Some(c) => {
                    if outcome.values > 1 {
                        logger::err(&format!(
                            "[CSS] chapter {uid_str} stylesheet arrived as tuple of {} values; kept the first ({} chars)",
                            outcome.values,
                            c.chars().count()
                        ));
                    }
                    css = c;
                }
                None => {
                    if outcome.values > 1 {
                        logger::err(&format!(
                            "[CSS] chapter {uid_str} stylesheet decoded to tuple, not text; continuing without it"
                        ));
                    } else {
                        logger::err(&format!(
                            "[CSS] chapter {uid_str} stylesheet decoded to non-text; continuing without it"
                        ));
                    }
                }
            },
            Ok(None) => {
                css.clear();
            }
            Err(_) => {
                css.clear();
            }
        }
        Ok((xhtml, css))
    }

    pub fn chapter_html(&mut self, book: &Value, chapter: &Value) -> EResult<(String, String)> {
        let uid = str_of(chapter.get("chapterUid").unwrap_or(&Value::Null));
        let mut last_err: Option<EngErr> = None;
        for attempt in 0..4 {
            match self.chapter_html_once(book, chapter) {
                Ok(v) => return Ok(v),
                Err(err) => {
                    let reason = err.to_string();
                    let checksum = reason.contains("Shard MD5 mismatch");
                    let transport = matches!(err, EngErr::Transient(_))
                        || reason.contains("UnicodeDecodeError");
                    if !(checksum || transport) {
                        return Err(err);
                    }
                    if attempt == 3 {
                        if checksum {
                            return Err(EngErr::Msg(format!(
                                "Chapter UID {uid} shard MD5 mismatch after 4 full fetch attempts"
                            )));
                        }
                        return Err(err);
                    }
                    let delay = [2.0f64, 8.0, 20.0][attempt];
                    let label = if checksum {
                        "shard checksum mismatch"
                    } else {
                        "ConnectionError"
                    };
                    logger::err(&format!(
                        "[RETRY] UID {uid} {label}; retry {}/3 in {:.1}s",
                        attempt + 1,
                        delay
                    ));
                    last_err = Some(err);
                    std::thread::sleep(Duration::from_secs_f64(delay));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| EngErr::Msg("chapter fetch failed".into())))
    }

    pub fn annotations(
        &mut self,
        book_id: &str,
        chapter_uid: &Value,
        want_thoughts: bool,
        want_underlines: bool,
    ) -> EResult<(Value, Vec<Value>)> {
        if !want_underlines {
            return Ok((
                json!({"underlines": [], "chapterUid": chapter_uid}),
                Vec::new(),
            ));
        }
        let uid_str = str_of(chapter_uid);
        let mut fetch_failures = Map::new();
        fetch_failures.insert("underlines".into(), json!(0));
        fetch_failures.insert("reviews".into(), json!(0));
        let mut underlines: Value;
        match self.gateway(
            "/book/underlines",
            &json!({"bookId": book_id, "chapterUid": chapter_uid}),
        ) {
            Ok(v) if v.is_object() => underlines = v,
            Ok(v) => {
                // gateway validates dict, but be tolerant
                logger::err(&format!("[ANNOTATION] chapter {uid_str}: underlines unavailable (TypeError); keeping the text"));
                fetch_failures["underlines"] = json!(int_val(&fetch_failures["underlines"]) + 1);
                underlines = json!({"underlines": []});
                let _ = v;
            }
            Err(exc) => {
                let detail = annotation_error_name(&exc);
                logger::err(&format!("[ANNOTATION] chapter {uid_str}: underlines unavailable ({detail}); keeping the text"));
                fetch_failures["underlines"] = json!(int_val(&fetch_failures["underlines"]) + 1);
                underlines = json!({"underlines": []});
            }
        }
        let rows_val = underlines.get("underlines").cloned().unwrap_or(Value::Null);
        let rows: Vec<Value> = match rows_val.as_array() {
            Some(a) => a.clone(),
            None => {
                logger::err(&format!("[ANNOTATION] chapter {uid_str}: underline response was {}, not a list; keeping the text", json_type_name(&rows_val)));
                fetch_failures["underlines"] = json!(int_val(&fetch_failures["underlines"]) + 1);
                if let Some(o) = underlines.as_object_mut() {
                    o.insert("underlines".into(), json!([]));
                }
                Vec::new()
            }
        };
        if let Some(o) = underlines.as_object_mut() {
            o.insert("chapterUid".into(), chapter_uid.clone());
        }
        let ranges = unique_ranges(&rows);
        let mut reviews: Vec<Value> = Vec::new();
        let mut start = 0usize;
        while start < ranges.len() {
            if start > 0 {
                std::thread::sleep(Duration::from_millis(300));
            }
            let end = (start + 30).min(ranges.len());
            let batch: Vec<Value> = ranges[start..end]
                .iter()
                .map(|rg| json!({"range": rg, "maxIdx": 0, "count": 30, "synckey": 0}))
                .collect();
            let params = json!({"bookId": book_id, "chapterUid": chapter_uid, "reviews": batch});
            match self.gateway("/book/readreviews", &params) {
                Ok(response) => {
                    let batch_reviews = response.get("reviews").cloned().unwrap_or(Value::Null);
                    match batch_reviews.as_array() {
                        Some(arr) => reviews.extend(arr.iter().cloned()),
                        None => {
                            fetch_failures["reviews"] =
                                json!(int_val(&fetch_failures["reviews"]) + 1);
                            logger::err(&format!("[ANNOTATION] chapter {uid_str}: review batch at {start} was {}, not a list; skipped", json_type_name(&batch_reviews)));
                        }
                    }
                }
                Err(exc) => {
                    fetch_failures["reviews"] = json!(int_val(&fetch_failures["reviews"]) + 1);
                    logger::err(&format!("[ANNOTATION] chapter {uid_str}: reviews batch at {start} failed ({}); keeping the other batches", annotation_error_name(&exc)));
                }
            }
            start += 30;
        }
        if !want_thoughts {
            reviews = strip_thought_bodies(reviews);
        }
        if let Some(o) = underlines.as_object_mut() {
            o.insert(
                "annotation_fetch_failures".into(),
                Value::Object(fetch_failures),
            );
        }
        Ok((underlines, reviews))
    }

    pub fn fetch_book(&mut self, book_id: &str) -> EResult<(Value, Vec<Value>)> {
        let info = self.gateway("/book/info", &json!({"bookId": book_id}))?;
        let info_obj = info.as_object().cloned().unwrap_or_default();
        let book_val = get_first_truthy(&info_obj, &["book", "bookInfo"])
            .cloned()
            .unwrap_or_else(|| info.clone());
        let mut book: Map<String, Value> = book_val.as_object().cloned().unwrap_or_default();
        let existing_id = book.get("bookId").cloned().unwrap_or(Value::Null);
        let bid = if truthy(&existing_id) {
            str_of(&existing_id)
        } else {
            book_id.to_string()
        };
        book.insert("bookId".into(), Value::String(bid.clone()));
        if !book.contains_key("title") {
            book.insert("title".into(), Value::String(book_id.to_string()));
        }
        let book_template = Value::Object(book.clone());
        let state = self.reader_state(&book_template, None)?;
        if let Some(st) = state.as_object() {
            for (k, v) in st {
                book.insert(k.clone(), v.clone());
            }
        }
        let book_val = Value::Object(book.clone());
        let reader_url = self.reader_url(&bid, None).map_err(EngErr::Msg)?;
        let url = format!("{}/web/book/chapterInfos", self.env.web_base);
        let headers = vec![("Referer".to_string(), reader_url)];
        let resp = self
            .http
            .post_json(&url, &json!({"bookIds": [bid]}), &headers, 45, false)?;
        let payload = json_value(&resp, &url)?;
        if let Some(obj) = payload.as_object() {
            if let Some(err_code) = obj.get("errCode") {
                let err_ok = match err_code {
                    Value::Null => true,
                    Value::Number(n) => n.as_i64().unwrap_or(0) == 0,
                    Value::String(s) => s == "0",
                    _ => false,
                };
                if !err_ok {
                    let message = obj
                        .get("errMsg")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let code_int = int_val(err_code);
                    let suffix = if message.is_empty() {
                        String::new()
                    } else {
                        format!(": {message}")
                    };
                    if matches!(code_int, -2010 | -2012 | 2010) || message.contains("登录") {
                        return Err(EngErr::Msg(format!(
                            "WeRead session expired (errCode {}{suffix}). 请重新扫码登录后再试。",
                            str_of(err_code)
                        )));
                    }
                    return Err(EngErr::Msg(format!(
                        "WeRead catalog error {}{suffix}.",
                        str_of(err_code)
                    )));
                }
            }
        }
        let payload_obj = payload.as_object();
        let records_value = payload_obj
            .and_then(|o| o.get("data"))
            .cloned()
            .unwrap_or_else(|| payload.clone());
        let record_list: Vec<&Value> = match records_value.as_array() {
            Some(arr) => arr.iter().collect(),
            None => vec![&records_value],
        };
        let mut chapters_val: Vec<Value> = Vec::new();
        for record in record_list {
            if let Some(rec) = record.as_object() {
                if str_of(get_or(rec, "bookId", &Value::Null)) == bid {
                    let candidates = ["updated", "chapterInfos", "chapters"];
                    for key in candidates {
                        if let Some(v) = rec.get(key) {
                            if let Some(arr) = v.as_array() {
                                if !arr.is_empty() {
                                    chapters_val = arr.clone();
                                    break;
                                }
                            }
                        }
                    }
                    if !chapters_val.is_empty() {
                        break;
                    }
                }
            }
        }
        let raw_count = chapters_val.len();
        chapters_val.retain(|ch| {
            let wc = int_val(ch.get("wordCount").unwrap_or(&Value::Null));
            wc > 0 && str_of(ch.get("title").unwrap_or(&Value::Null)) != "封面"
        });
        if chapters_val.is_empty() {
            return Err(EngErr::Msg("No readable chapters in WeRead catalog".into()));
        }
        let is_annotation_fragment = |ch: &Value| -> bool {
            let title = str_of(ch.get("title").unwrap_or(&Value::Null))
                .trim()
                .to_string();
            if title.is_empty() {
                return false;
            }
            if title == "注" {
                return true;
            }
            Regex::new(r"(?i)^wrfn-\d+-\d+$").unwrap().is_match(&title)
        };
        let is_continuation = |ch: &Value| -> bool {
            let title = str_of(ch.get("title").unwrap_or(&Value::Null))
                .trim()
                .to_string();
            !title.is_empty() && Regex::new(r"_\d+$").unwrap().is_match(&title)
        };
        let fragments: Vec<Value> = chapters_val
            .iter()
            .filter(|ch| is_annotation_fragment(ch))
            .cloned()
            .collect();
        if !fragments.is_empty() {
            let before = chapters_val.len();
            logger::out(&format!(
                "[CATALOG] dropping {} annotation fragment(s) ({} -> {})",
                fragments.len(),
                before,
                before - fragments.len()
            ));
            DROPPED_ANNOTATION_FRAGMENTS.store(fragments.len() as i64, Ordering::SeqCst);
            chapters_val.retain(|ch| !is_annotation_fragment(ch));
        }
        let continuations: Vec<Value> = chapters_val
            .iter()
            .filter(|ch| is_continuation(ch))
            .cloned()
            .collect();
        if !continuations.is_empty() {
            let before = chapters_val.len();
            logger::out(&format!("[CATALOG] dropping {} continuation fragment(s) ({} -> {}); their text is already inside the main entry", continuations.len(), before, before - continuations.len()));
            chapters_val.retain(|ch| !is_continuation(ch));
        }
        if chapters_val.is_empty() {
            return Err(EngErr::Msg(format!(
                "这本书的目录里没有正文：{raw_count} 个条目全部是「注」或脚注编号碎片。微信读书把上传书里的注释拆成了独立章节，正文没有单独登记。请在微信读书里打开这本书确认是否可读，或换一个版本。")));
        }
        if chapters_val.len() > 5000 {
            return Err(EngErr::Msg(format!(
                "WeRead 目录异常：过滤后仍有 {} 个章节（原始 {raw_count} 个）。正常书籍远低于此，这通常是服务端切分异常导致的脏数据；已停止，未生成任何文件。请把章节数反馈给维护者。", chapters_val.len())));
        }
        let mut normalized: Vec<Value> = Vec::new();
        for (idx, chapter) in chapters_val.into_iter().enumerate() {
            let index = idx + 1;
            let mut row = match chapter.as_object() {
                Some(o) => o.clone(),
                None => continue,
            };
            let uid_val = {
                let a = row.get("chapterUid").cloned().unwrap_or(Value::Null);
                if truthy(&a) {
                    Some(a)
                } else {
                    let b = row.get("chapterId").cloned().unwrap_or(Value::Null);
                    if truthy(&b) {
                        Some(b)
                    } else {
                        None
                    }
                }
            };
            let original_uid = match uid_val {
                Some(v) => v,
                None => return Err(EngErr::Msg(format!("Catalog chapter {index} has no UID"))),
            };
            if str_of(&original_uid).is_empty() {
                return Err(EngErr::Msg(format!("Catalog chapter {index} has no UID")));
            }
            row.insert("chapterUid".into(), original_uid);
            if !row.contains_key("chapterIdx") {
                row.insert("chapterIdx".into(), json!(index));
            }
            normalized.push(Value::Object(row));
        }
        // 目录层级：web /book/chapterInfos 不带 level，官方 gateway /book/chapterinfo 带（1/2/3）。
        // 合并后 EPUB 目录可还原「卷/册 → 章」的嵌套结构；失败则降级为单层目录。
        if let Ok(gateway_catalog) =
            self.gateway_timeout("/book/chapterinfo", &json!({"bookId": bid}), 20)
        {
            let mut levels: HashMap<String, i64> = HashMap::new();
            if let Some(arr) = gateway_catalog.get("chapters").and_then(|v| v.as_array()) {
                for ch in arr {
                    let uid = str_of(ch.get("chapterUid").unwrap_or(&Value::Null));
                    let level = int_val(ch.get("level").unwrap_or(&Value::Null));
                    if !uid.is_empty() && level > 0 {
                        levels.insert(uid, level);
                    }
                }
            }
            if !levels.is_empty() {
                for ch in &mut normalized {
                    if let Some(o) = ch.as_object_mut() {
                        let uid = str_of(o.get("chapterUid").unwrap_or(&Value::Null));
                        if let Some(&level) = levels.get(&uid) {
                            o.insert("level".into(), json!(level));
                        }
                    }
                }
            }
        }
        Ok((book_val, normalized))
    }
}

fn annotation_error_name(exc: &EngErr) -> String {
    match exc {
        EngErr::Rate(status, _) | EngErr::Http(status, _) => format!("HTTPError, HTTP {status}"),
        EngErr::Transient(_) => "ConnectionError".to_string(),
        EngErr::Msg(_) => "RuntimeError".to_string(),
    }
}

pub fn strip_thought_bodies(reviews: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::with_capacity(reviews.len());
    for row in reviews {
        let row_obj = match row.as_object() {
            Some(o) => o,
            None => {
                out.push(row);
                continue;
            }
        };
        let pages = row_obj.get("pageReviews");
        let pages_arr = match pages.and_then(|p| p.as_array()) {
            Some(a) => a,
            None => {
                out.push(row);
                continue;
            }
        };
        let mut new_pages = Vec::new();
        for page in pages_arr {
            let page_obj = match page.as_object() {
                Some(o) => o,
                None => {
                    new_pages.push(page.clone());
                    continue;
                }
            };
            let inner_val = page_obj.get("review");
            let inner = match inner_val.and_then(|r| r.as_object()) {
                Some(o) => o,
                None => {
                    new_pages.push(page.clone());
                    continue;
                }
            };
            let author = inner.get("author");
            let mut nick: Value = Value::Null;
            if let Some(ao) = author.and_then(|a| a.as_object()) {
                if let Some(n) = ao.get("nick") {
                    if truthy(n) {
                        nick = n.clone();
                    }
                }
                if !truthy(&nick) {
                    if let Some(n) = ao.get("name") {
                        if truthy(n) {
                            nick = n.clone();
                        }
                    }
                }
            }
            let mut trimmed = Map::new();
            for key in ["range", "abstract", "contextAbstract", "markText"] {
                if let Some(v) = inner.get(key) {
                    trimmed.insert(key.to_string(), v.clone());
                }
            }
            if inner.contains_key("likesCount") || page_obj.contains_key("likesCount") {
                let likes = if inner.contains_key("likesCount") {
                    inner.get("likesCount").cloned().unwrap_or(Value::Null)
                } else {
                    page_obj.get("likesCount").cloned().unwrap_or(json!(0))
                };
                trimmed.insert("likesCount".into(), likes);
            }
            let author_val = if truthy(&nick) { nick } else { json!("匿名") };
            trimmed.insert("author".into(), json!({"nick": author_val}));
            new_pages.push(json!({
                "reviewId": page_obj.get("reviewId").cloned().unwrap_or(Value::Null),
                "review": Value::Object(trimmed),
            }));
        }
        let mut obj = Map::new();
        obj.insert(
            "range".into(),
            row_obj.get("range").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "totalCount".into(),
            row_obj.get("totalCount").cloned().unwrap_or(Value::Null),
        );
        obj.insert("pageReviews".into(), Value::Array(new_pages));
        out.push(Value::Object(obj));
    }
    out
}

pub fn range_ok(s: &str) -> bool {
    let re = Regex::new(r"^\d+-\d+$").unwrap();
    re.is_match(s.trim())
}

pub fn summarize_underline_audit(
    lua: &Lua,
    xhtml: &str,
    underlines: &Value,
    reviews: &[Value],
    book_id: &str,
    chapter_uid: &str,
) -> Map<String, Value> {
    let mut unmeasured = Map::new();
    for k in [
        "verified_underlines",
        "unverified_underlines",
        "refused_underlines",
        "refused_underline_reasons",
        "quote_mismatch_samples",
    ] {
        unmeasured.insert(k.to_string(), Value::Null);
    }
    let rows_val = underlines.get("underlines").cloned().unwrap_or(Value::Null);
    let rows: Vec<Value> = rows_val.as_array().cloned().unwrap_or_default();
    let mut expected_set: HashSet<String> = HashSet::new();
    for row in &rows {
        if let Some(r) = row.get("range") {
            if truthy(r) {
                let s = str_of(r);
                if range_ok(&s) {
                    expected_set.insert(s.trim().to_string());
                }
            }
        }
    }
    let expected = expected_set.len();
    let mut thought_map = Map::new();
    for review in reviews {
        if let Some(obj) = review.as_object() {
            if let Some(r) = obj.get("range") {
                if truthy(r) {
                    thought_map.insert(str_of(r), review.clone());
                }
            }
        }
    }
    let chapter_uid_safe: String = chapter_uid
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let audit_result = lua_rt::audit(
        lua,
        xhtml,
        &Value::Array(rows),
        &Value::Object(thought_map),
        book_id,
    );
    let records = match audit_result {
        Err(e) => {
            logger::err(&format!("[ANNOTATION] chapter UID {chapter_uid_safe}: text audit failed ({e}); highlight placement left unverified"));
            return unmeasured;
        }
        Ok(None) => {
            logger::err(&format!("[ANNOTATION] chapter UID {chapter_uid_safe}: text audit returned NoneType, not a record list; highlight placement left unverified"));
            return unmeasured;
        }
        Ok(Some(records)) => records,
    };
    if records.len() < expected {
        logger::err(&format!("[ANNOTATION] chapter UID {chapter_uid_safe}: text audit answered {} record(s) for {expected} ranged underline(s); highlight placement left unmeasured", records.len()));
        return unmeasured;
    }
    let mut verified = 0i64;
    let mut unverified = 0i64;
    let mut refused = 0i64;
    let mut refused_reasons: BTreeMap<String, i64> = BTreeMap::new();
    let mut mismatch_samples: Vec<Value> = Vec::new();
    for item in &records {
        let obj = match item.as_object() {
            Some(o) => o,
            None => continue,
        };
        let placed_val = obj.get("placed").cloned().unwrap_or(Value::Null);
        let placed = matches!(placed_val, Value::Bool(true))
            || placed_val.as_f64().map(|f| f == 1.0).unwrap_or(false);
        let reason = str_of(obj.get("reason").unwrap_or(&Value::Null));
        if placed {
            if reason == "ok" {
                verified += 1;
            } else {
                unverified += 1;
                if reason == "text_mismatch" && mismatch_samples.len() < 10 {
                    let quote: String = str_of(obj.get("quote").unwrap_or(&Value::Null))
                        .chars()
                        .take(200)
                        .collect();
                    let marked: String = str_of(obj.get("marked").unwrap_or(&Value::Null))
                        .chars()
                        .take(200)
                        .collect();
                    mismatch_samples.push(json!({
                        "range": str_of(obj.get("range").unwrap_or(&Value::Null)),
                        "quote": quote, "marked": marked,
                    }));
                }
            }
        } else {
            refused += 1;
            *refused_reasons.entry(reason).or_insert(0) += 1;
        }
    }
    let mut result = Map::new();
    result.insert("verified_underlines".into(), json!(verified));
    result.insert("unverified_underlines".into(), json!(unverified));
    result.insert("refused_underlines".into(), json!(refused));
    result.insert(
        "refused_underline_reasons".into(),
        Value::Object(
            refused_reasons
                .into_iter()
                .map(|(k, v)| (k, json!(v)))
                .collect(),
        ),
    );
    result.insert(
        "quote_mismatch_samples".into(),
        Value::Array(mismatch_samples),
    );
    result
}

pub fn normalize_chapter_xhtml(xhtml: String, lua: &Lua) -> Result<String, String> {
    if !xhtml.trim().is_empty() {
        let re = Regex::new(r"(?i)<(?:html|body)\b").unwrap();
        if !re.is_match(&xhtml) {
            return lua_rt::txt_to_xhtml(lua, xhtml.as_bytes());
        }
    }
    Ok(xhtml)
}

pub fn validate_chapter_body(xhtml: &str, chapter: &Value) -> EResult<()> {
    let uid = str_of(chapter.get("chapterUid").unwrap_or(&Value::Null));
    if !Regex::new(r"(?i)<body\b").unwrap().is_match(xhtml) {
        return Err(EngErr::Msg(format!(
            "Chapter UID {uid} decoded without an XHTML body"
        )));
    }
    let word_count = int_val(chapter.get("wordCount").unwrap_or(&Value::Null));
    if word_count <= 0 {
        return Ok(());
    }
    // Lightweight visible-text / image check replacing lxml.
    let body_re = Regex::new(r"(?is)<body\b[^>]*>(.*?)</body\s*>").unwrap();
    let open_body_re = Regex::new(r"(?i)<body\b[^>]*>").unwrap();
    let img_re = Regex::new(r"(?i)<img\b").unwrap();
    let clean_re = Regex::new(r"(?s)<!--.*?-->|<[^>]+>").unwrap();
    let mut visible = String::new();
    let mut has_images = false;
    let mut matched_any = false;
    for cap in body_re.captures_iter(xhtml) {
        matched_any = true;
        let body = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        if img_re.is_match(body) {
            has_images = true;
        }
        let cleaned = clean_re.replace_all(body, " ");
        let text = cleaned
            .replace("&nbsp;", " ")
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">");
        visible.push_str(&text);
    }
    if !matched_any {
        // Body may be unclosed; treat its tail as content
        if let Some(pos) = open_body_re.find(xhtml) {
            let body = &xhtml[pos.end()..];
            if img_re.is_match(body) {
                has_images = true;
            }
            let cleaned = clean_re.replace_all(body, " ");
            visible.push_str(&cleaned);
        }
    }
    if visible.trim().is_empty() && !has_images {
        // 目录里 wordCount<=3 的通常是「上册」「下册」「卷一」这类分隔页，
        // 微信读书返回的正文本来就是空的；放行，避免整本书因分隔页被拒发。
        if matched_any && word_count <= 3 {
            logger::err(&format!(
                "[CHAPTER] UID {uid} is an empty section divider (wordCount={word_count}); keeping it"
            ));
            return Ok(());
        }
        return Err(EngErr::Msg(format!(
            "Chapter UID {uid} decoded to an empty body despite catalog wordCount={word_count}"
        )));
    }
    Ok(())
}

// ----------------------------------------------------------------- checkpoint / locks

#[cfg(windows)]
fn process_started_at(pid: i64) -> Option<f64> {
    use std::ffi::c_void;
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> *mut c_void;
        fn GetProcessTimes(
            h_process: *mut c_void,
            lp_creation_time: *mut FileTime,
            lp_exit_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }
    if pid <= 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(0x1000, 0, pid as u32);
        if handle.is_null() {
            return None;
        }
        let mut created = FileTime { low: 0, high: 0 };
        let mut exited = FileTime { low: 0, high: 0 };
        let mut kernel_time = FileTime { low: 0, high: 0 };
        let mut user_time = FileTime { low: 0, high: 0 };
        let ok = GetProcessTimes(
            handle,
            &mut created,
            &mut exited,
            &mut kernel_time,
            &mut user_time,
        );
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        let ticks = ((created.high as u64) << 32) | created.low as u64;
        Some(ticks as f64 / 10_000_000.0 - 11_644_473_600.0)
    }
}

#[cfg(target_os = "macos")]
fn process_started_at(pid: i64) -> Option<f64> {
    use std::ffi::c_void;
    extern "C" {
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut c_void,
            buffersize: i32,
        ) -> i32;
    }
    if pid <= 0 {
        return None;
    }
    let mut buf = [0u8; 1024];
    // PROC_PIDTBSDINFO = 3; struct proc_bsdinfo::pbi_start_tvsec is at offset 120,
    // followed by pbi_start_tvusec (uint64_t) at offset 128.
    let rc = unsafe {
        proc_pidinfo(
            pid as i32,
            3,
            0,
            buf.as_mut_ptr() as *mut c_void,
            buf.len() as i32,
        )
    };
    if rc <= 0 {
        return None;
    }
    let sec = u64::from_le_bytes(buf[120..128].try_into().ok()?);
    let usec = u64::from_le_bytes(buf[128..136].try_into().ok()?);
    Some(sec as f64 + usec as f64 / 1_000_000.0)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn process_started_at(_pid: i64) -> Option<f64> {
    None
}

pub struct ExportLock {
    path: PathBuf,
    _guard: fs::File,
}
impl Drop for ExportLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(windows)]
fn try_lock_guard(file: &fs::File) -> std::io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: *mut c_void,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LockFileEx(
            h_file: *mut c_void,
            dw_flags: u32,
            dw_reserved: u32,
            n_low: u32,
            n_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }
    let mut overlapped = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        h_event: std::ptr::null_mut(),
    };
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            0x1 | 0x2, // FAIL_IMMEDIATELY | EXCLUSIVE_LOCK
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn try_lock_guard(file: &fs::File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    // LOCK_EX | LOCK_NB
    let rc = unsafe { flock(file.as_raw_fd(), 2 | 4) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub fn acquire_export_lock(workspace: &Path, book_id: &str) -> EResult<ExportLock> {
    // The OS guard is held for the whole export, so it is the sole exclusivity
    // authority. Any pre-existing export.lock is stale metadata once we hold it.
    let guard_path = workspace.join(".export-lock-guard");
    let guard = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&guard_path)?;
    if try_lock_guard(&guard).is_err() {
        return Err(EngErr::Msg(
            "An export for this book is already running".into(),
        ));
    }
    let lock = workspace.join("export.lock");
    if lock.exists() {
        match fs::remove_file(&lock) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(EngErr::Msg(format!("Cannot clear stale export lock: {e}")));
            }
        }
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)?;
    use std::io::Write;
    let payload = json!({
        "pid": std::process::id(),
        "book_id": book_id,
        "started": now_unix(),
        "process_started": process_started_at(std::process::id() as i64),
    });
    let _ = writeln!(
        file,
        "{}",
        serde_json::to_string(&payload).unwrap_or_default()
    );
    crate::util::secure_file_acl(&lock)?;
    Ok(ExportLock {
        path: lock,
        _guard: guard,
    })
}

fn find_book_workspaces(output: &Path, book_id: &str, max_depth: usize) -> Vec<PathBuf> {
    let suffix = format!("-{book_id}.work");
    let mut found = Vec::new();
    let mut pending = vec![(output.to_path_buf(), 0usize)];
    while let Some((folder, depth)) = pending.pop() {
        let children: Vec<PathBuf> = match fs::read_dir(&folder) {
            Ok(it) => it
                .flatten()
                .filter(|e| {
                    e.file_type()
                        .map(|t| t.is_dir() && !t.is_symlink())
                        .unwrap_or(false)
                })
                .map(|e| e.path())
                .collect(),
            Err(_) => continue,
        };
        for child in children {
            let name = child
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if name.ends_with(&suffix) && name.len() > suffix.len() {
                found.push(child);
            } else if depth + 1 < max_depth {
                pending.push((child, depth + 1));
            }
        }
    }
    found.sort();
    found
}

pub fn resolve_export_workspace(
    output: &Path,
    book_id: &str,
    package_name: &str,
) -> EResult<PathBuf> {
    let stem = package_name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if package_name.is_empty()
        || package_name == "."
        || package_name == ".."
        || package_name.contains(['/', '\\', ':'])
        || reserved
        || package_name.chars().any(|c| c.is_control())
    {
        return Err(EngErr::Msg("invalid export package name".into()));
    }
    let exact = output.join(format!("{package_name}.work"));
    if exact.is_dir() {
        return Ok(exact);
    }
    let candidates = find_book_workspaces(output, book_id, 2);
    if candidates.len() == 1 {
        logger::out(&format!(
            "[RESUME] Found existing workspace for book {book_id}: {}",
            candidates[0].display()
        ));
        return Ok(candidates[0].clone());
    }
    if candidates.len() > 1 {
        let listing = candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(EngErr::Msg(format!("{} workspaces match book {book_id} under {}: {listing}. Keep one and move or delete the others, then run again.", candidates.len(), output.display())));
    }
    Ok(exact)
}

pub fn checkpoint_compatible(old: &Value, state: &Value) -> bool {
    let old_obj = match old.as_object() {
        Some(o) => o,
        None => return false,
    };
    let state_obj = match state.as_object() {
        Some(o) => o,
        None => return false,
    };
    if old_obj.get("book_id") != state_obj.get("book_id") {
        return false;
    }
    for key in ["want_thoughts", "want_underlines", "underline_marks"] {
        let default = if key == "underline_marks" {
            Value::Bool(true)
        } else {
            Value::Null
        };
        let actual = old_obj.get(key).cloned().unwrap_or(default);
        let expected = state_obj.get(key).cloned().unwrap_or(Value::Null);
        if actual != expected {
            return false;
        }
    }
    true
}

pub fn discover_checkpoint_files(
    workspace: &Path,
    chapters: &[Value],
) -> HashMap<String, (PathBuf, PathBuf, PathBuf)> {
    let allowed: HashSet<String> = chapters
        .iter()
        .map(|ch| str_of(ch.get("chapterUid").unwrap_or(&Value::Null)))
        .collect();
    let mut found = HashMap::new();
    let root = match fs::canonicalize(workspace) {
        Ok(p) => p,
        Err(_) => return found,
    };
    let path_safe = |p: &Path| -> bool {
        let meta = match fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(_) => return false,
        };
        if !meta.file_type().is_file() || meta.file_type().is_symlink() {
            return false;
        }
        match fs::canonicalize(p) {
            Ok(real) => real.starts_with(&root),
            Err(_) => false,
        }
    };
    let mut files: Vec<PathBuf> = match fs::read_dir(workspace) {
        Ok(it) => it
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                name.starts_with("chapter-") && name.ends_with(".json") && path_safe(p)
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    files.sort();
    for review_path in files {
        let name = review_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let stem = &name[..name.len() - 5];
        let row: Value = match fs::read_to_string(&review_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
        {
            Some(v) => v,
            None => continue,
        };
        let uid = str_of(row.get("chapter_uid").unwrap_or(&Value::Null));
        let body_path = workspace.join(format!("{stem}.body"));
        let css_path = workspace.join(format!("{stem}.css"));
        if !allowed.contains(&uid)
            || found.contains_key(&uid)
            || !path_safe(&body_path)
            || !path_safe(&css_path)
        {
            continue;
        }
        let body_text = match read_text(&body_path) {
            Ok(t) => t,
            Err(_) => continue,
        };
        if body_text.trim().is_empty() {
            continue;
        }
        found.insert(uid, (body_path, review_path, css_path));
    }
    found
}

pub fn row_has_fetch_failures(row: &Value) -> bool {
    row.get("annotation_fetch_failures")
        .and_then(|v| v.as_object())
        .map(|m| m.values().any(truthy))
        .unwrap_or(false)
}

// ----------------------------------------------------------------- throttle / retry

pub struct Throttle {
    top: i32,
    jobs: i32,
    pub throttled: bool,
    consecutive_ok: i32,
    pause_until: Option<Instant>,
}

impl Throttle {
    pub fn new(jobs: usize) -> Self {
        let top = jobs.max(1) as i32;
        Throttle {
            top,
            jobs: top,
            throttled: false,
            consecutive_ok: 0,
            pause_until: None,
        }
    }
    pub fn max_attempts(&self) -> i32 {
        if self.throttled {
            8
        } else {
            3
        }
    }
    pub fn current_jobs(&self) -> i32 {
        self.jobs
    }
    pub fn top_jobs(&self) -> i32 {
        self.top
    }
    pub fn note_throttled(&mut self) {
        self.throttled = true;
        self.consecutive_ok = 0;
        if self.jobs > 1 {
            self.jobs -= 1;
            logger::out(&format!(
                "[THROTTLE] WeRead is rate limiting; concurrency {} -> {}",
                self.top, self.jobs
            ));
        }
    }
    pub fn note_success(&mut self) {
        if !self.throttled {
            return;
        }
        self.consecutive_ok += 1;
        if self.consecutive_ok >= 20 && self.jobs < self.top {
            self.jobs += 1;
            self.consecutive_ok = 0;
            logger::out(&format!(
                "[THROTTLE] requests are passing again; concurrency -> {}",
                self.jobs
            ));
        }
    }
    pub fn backoff(&mut self) {
        let level = (self.top - self.jobs + 1) as f64;
        let secs = (3.0 * level).min(30.0);
        self.pause_until = Some(Instant::now() + Duration::from_secs_f64(secs));
    }
    pub fn wait_turn(&mut self) {
        if let Some(until) = self.pause_until {
            let now = Instant::now();
            if until > now {
                std::thread::sleep(until - now);
            }
            self.pause_until = None;
        }
    }
}

pub fn run_chapter_with_retries<F>(
    uid: &str,
    mut attempt_once: F,
    throttle: &Mutex<Throttle>,
    unresolved: &Mutex<HashMap<String, String>>,
) -> bool
where
    F: FnMut() -> EResult<()>,
{
    let mut attempt = 0;
    let mut transient = 0;
    loop {
        let allowed = {
            let mut t = throttle.lock().unwrap();
            t.wait_turn();
            attempt < t.max_attempts()
        };
        if !allowed {
            break;
        }
        match attempt_once() {
            Ok(()) => {
                throttle.lock().unwrap().note_success();
                return true;
            }
            Err(exc) => {
                let reason_short: String = exc.to_string().chars().take(240).collect();
                let reason = format!("{}: {reason_short}", error_kind_name(&exc));
                attempt += 1;
                if is_rate_limited(&exc) {
                    let (max_attempts, jobs) = {
                        let mut t = throttle.lock().unwrap();
                        t.note_throttled();
                        t.backoff();
                        (t.max_attempts(), t.jobs)
                    };
                    let uid_safe: String =
                        uid.chars().filter(|c| !c.is_control()).take(64).collect();
                    logger::out(&format!("[THROTTLED] chapter UID {uid_safe} hit a WeRead rate limit (attempt {attempt}/{max_attempts}); concurrency now {jobs}, backing off: {reason}"));
                    continue;
                }
                if is_transient(&exc) {
                    transient += 1;
                    if transient < 3 {
                        let delay = 2.0 * 2f64.powi(transient - 1);
                        let uid_safe: String =
                            uid.chars().filter(|c| !c.is_control()).take(64).collect();
                        logger::out(&format!("[RETRY] chapter UID {uid_safe} transient attempt {transient}/3 failed; retrying in {:.0}s: {reason}", delay));
                        std::thread::sleep(Duration::from_secs_f64(delay));
                        continue;
                    }
                }
                let throttled = throttle.lock().unwrap().throttled;
                let mut final_reason = reason.clone();
                if is_checksum_fault(&exc) {
                    final_reason.push_str("（分片校验失败，可能是网络或风控导致；断点已保留，可在界面点「重试失败项」重试）");
                }
                unresolved
                    .lock()
                    .unwrap()
                    .insert(uid.to_string(), final_reason.clone());
                let kind = if throttled { "THROTTLED" } else { "UNRESOLVED" };
                let uid_safe: String = uid.chars().filter(|c| !c.is_control()).take(64).collect();
                logger::out(&format!("[{kind}] chapter UID {uid_safe} marked INCOMPLETE: {final_reason}; will continue with other UIDs"));
                logger::err(&final_reason);
                return false;
            }
        }
    }
    unresolved
        .lock()
        .unwrap()
        .entry(uid.to_string())
        .or_insert_with(|| "rate limit did not clear".to_string());
    false
}

#[cfg(test)]
mod throttle_tests {
    use super::Throttle;

    #[test]
    fn rate_limit_drops_concurrency_but_not_below_one() {
        let mut t = Throttle::new(4);
        assert_eq!(t.current_jobs(), 4);
        for _ in 0..10 {
            t.note_throttled();
        }
        assert_eq!(t.current_jobs(), 1);
        assert!(t.throttled);
        assert_eq!(t.max_attempts(), 8);
    }

    #[test]
    fn concurrency_recovers_only_after_sustained_success() {
        let mut t = Throttle::new(3);
        t.note_throttled();
        let low = t.current_jobs();
        assert_eq!(low, 2);
        t.note_success();
        assert_eq!(t.current_jobs(), low);
        for _ in 0..200 {
            t.note_success();
        }
        assert_eq!(t.current_jobs(), t.top_jobs());
    }

    #[test]
    fn base_attempts_is_three_and_backoff_pauses() {
        let mut t = Throttle::new(2);
        assert_eq!(t.max_attempts(), 3);
        t.note_throttled();
        assert_eq!(t.current_jobs(), 1);
        t.backoff();
        let started = std::time::Instant::now();
        t.wait_turn();
        assert!(started.elapsed().as_secs_f64() > 0.5);
    }
}
