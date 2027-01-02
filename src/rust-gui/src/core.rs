// Pure GUI logic ported from weread/weread_core.py.
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[path = "../../rust-shared/platform.rs"]
#[allow(dead_code)]
mod platform;

pub const APP_TITLE: &str = "WeReadDownloader";
pub const PRODUCT_NAME: &str = "WeReadDownloader";
pub const SINGLE_INSTANCE_KEY: &str = "WeReadDownloader-Graphics";
pub const WORKER_NAME: &str = platform::worker_file_name(cfg!(target_os = "macos"));
pub const SKILLS_URL: &str = "https://weread.qq.com/r/weread-skills";

pub fn private_dir() -> PathBuf {
    platform::private_dir()
}

/// macOS 默认数据目录使用系统钥匙串；WEREAD_PRIVATE 或非 macOS 走文件。
pub fn macos_keychain_enabled() -> bool {
    platform::macos_keychain_enabled()
}

pub fn default_output_dir() -> PathBuf {
    private_dir().join("exports")
}

pub fn output_dir() -> PathBuf {
    default_output_dir()
}

pub fn normalize_output_dir_input(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("请填写下载目录路径。".into());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("路径里不能包含换行或控制字符。".into());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err(platform::output_dir_hint(cfg!(target_os = "macos")).into());
    }
    Ok(path)
}

pub fn output_dir_from_prefs(prefs: &Map<String, Value>) -> PathBuf {
    prefs
        .get("output_dir")
        .and_then(|v| v.as_str())
        .and_then(|raw| normalize_output_dir_input(raw).ok())
        .unwrap_or_else(default_output_dir)
}

pub fn log_dir() -> PathBuf {
    private_dir().join("logs")
}

pub fn prefs_path() -> PathBuf {
    private_dir().join("ui-prefs.json")
}

// ----------------------------------------------------------------- single instance

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
pub fn claim_single_instance(key: &str, window_title: &str) -> bool {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *mut c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn GetLastError() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> *mut c_void;
        fn ShowWindow(h_wnd: *mut c_void, n_cmd_show: i32) -> i32;
        fn SetForegroundWindow(h_wnd: *mut c_void) -> i32;
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const SW_RESTORE: i32 = 9;
    static HANDLES: OnceLock<Mutex<Vec<isize>>> = OnceLock::new();
    let name = wide(&format!("Local\\{key}"));
    unsafe {
        let handle = CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr());
        if handle.is_null() {
            return true;
        }
        // GetLastError must be read immediately after CreateMutexW; any Rust
        // allocation or lock in between may overwrite it.
        let already_exists = GetLastError() == ERROR_ALREADY_EXISTS;
        HANDLES
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .unwrap()
            .push(handle as isize);
        if !already_exists {
            return true;
        }
        if !window_title.is_empty() {
            let title = wide(window_title);
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
        }
        false
    }
}

#[cfg(target_os = "macos")]
static INSTANCE_LOCKS: OnceLock<Mutex<Vec<fs::File>>> = OnceLock::new();

#[cfg(target_os = "macos")]
fn instance_lock_path(key: &str) -> PathBuf {
    let safe: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name: &str = if safe.is_empty() {
        "WeReadDesktop"
    } else {
        safe.as_str()
    };
    platform::private_dir().join(format!("{name}.lock"))
}

// flock 锁随打开的文件描述存活；首实例把 File 保存在静态表中直到进程退出。
#[cfg(target_os = "macos")]
fn acquire_instance_lock(path: &Path) -> std::io::Result<Option<fs::File>> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::io::AsRawFd;
    #[link(name = "System")]
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    const EWOULDBLOCK: i32 = 35;
    // O_NOFOLLOW：拒绝被预置成符号链接的锁文件。
    const O_NOFOLLOW: i32 = 0x0100;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "instance lock path is not a regular file",
            ));
        }
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(path)?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(err)
    }
}

#[cfg(target_os = "macos")]
fn activate_running_bundle() {
    if let Ok(exe) = env::current_exe() {
        if let Some(bundle) = platform::bundle_root_from_exe(&exe) {
            let _ = std::process::Command::new("/usr/bin/open")
                .arg("-a")
                .arg(bundle)
                .spawn();
        }
    }
}

#[cfg(target_os = "macos")]
pub fn claim_single_instance(key: &str, _window_title: &str) -> bool {
    match acquire_instance_lock(&instance_lock_path(key)) {
        Ok(Some(file)) => {
            INSTANCE_LOCKS
                .get_or_init(|| Mutex::new(Vec::new()))
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(file);
            true
        }
        Ok(None) => {
            activate_running_bundle();
            false
        }
        // 无法建立锁文件时不阻断启动（与 Windows 创建句柄失败时一致）。
        Err(_) => true,
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn claim_single_instance(_key: &str, _window_title: &str) -> bool {
    true
}

pub fn is_first_instance(key: &str, window_title: &str) -> bool {
    claim_single_instance(key, window_title)
}

// ----------------------------------------------------------------- text helpers

const ERRORS_ZH: &[(&str, &str)] = &[
    (
        "empty body despite catalog wordCount",
        "微信读书目录显示本章有正文，但服务器实际返回空正文。程序没有伪造内容，已保留进度。",
    ),
    (
        "embedded marker(s)",
        "部分划线无法可靠对应到正文，程序已保留正文、略去这些划线，以免标错位置。",
    ),
    ("not text", "章节数据格式异常，程序未能解析出正文。"),
    (
        "[IMAGE]",
        "部分章节引用了服务端已不提供的图片，程序已保留正文、略去这些插图。",
    ),
    (
        "[ANNOTATION]",
        "部分划线未被微信读书嵌入到正文中，程序已保留正文并略去这些划线。",
    ),
    (
        "preserved the previous complete export",
        "想法/划线请求失败，本次没有覆盖上次的完整成品；点“继续下载”只会重取失败的章节。",
    ),
    (
        "underline range(s) were not",
        "部分划线未被微信读书嵌入到正文中，程序已保留正文并略去这些划线。",
    ),
    (
        "Shard MD5 mismatch",
        "章节数据校验失败，多次重新获取仍未通过；已保留断点，可稍后再试。",
    ),
    (
        "marked paid",
        "这本书的某个章节需要购买或当前账号没有阅读权限。已保留已下载章节；请先在微信读书确认该章可读，再点“继续下载”。",
    ),
    (
        "Private credentials need",
        "没有找到本机微信读书登录信息。请检查登录配置后重试。",
    ),
    (
        "Credential file not found",
        "还没有配置微信读书基础凭证。请点右上角「登录 / 切换账号」完成登录后重试。",
    ),
    (
        "unexpected format",
        "凭证文件格式异常（写入可能被中断）。请点右上角「登录 / 切换账号」重新登录，或用之前的 weread-live-settings.lua 备份恢复。",
    ),
    (
        "already running",
        "同一本书已有导出任务正在运行；请等待当前任务结束。",
    ),
    (
        "cannot acquire desktop export lock",
        "未能安全取得任务锁。若没有其他下载窗口，请关闭旧窗口后再重试；断点已保留。",
    ),
    (
        "gateway error",
        "微信读书服务暂时返回异常，请稍后重试；已有进度不会丢失。",
    ),
    (
        "SSLError",
        "与微信读书的安全连接失败，请检查网络后重试。",
    ),
    (
        "Timeout",
        "连接微信读书超时；已下载章节已保留，可以稍后继续。",
    ),
    (
        "426 Client Error",
        "微信读书触发了访问频率限制，程序已自动降速并退避重试；这不是网络故障，也不用重新登录。",
    ),
    (
        "429 Client Error",
        "微信读书触发了访问频率限制，程序已自动降速并退避重试；这不是网络故障，也不用重新登录。",
    ),
    (
        "Upgrade Required",
        "微信读书触发了访问频率限制，程序已自动降速并退避重试；这不是网络故障，也不用重新登录。",
    ),
    (
        "Too Many Requests",
        "微信读书触发了访问频率限制，程序已自动降速并退避重试；这不是网络故障，也不用重新登录。",
    ),
    (
        "HTTPError",
        "连接微信读书服务失败，请检查网络和登录状态后重试。",
    ),
    (
        "ConnectionError",
        "连接微信读书服务失败，请检查网络和登录状态后重试。",
    ),
    (
        "WeRead session expired",
        "微信读书的登录会话已失效，请点右上角账号按钮重新扫码登录，然后点底部「继续下载」或重新下载按钮重试。已下载的章节会保留。",
    ),
    (
        "No readable chapters in WeRead catalog",
        "微信读书没有返回可读章节。这本书可能未购买、已下架，或只支持手机端阅读。已有进度已保留；确认权限后可以重试。",
    ),
];

pub const FALLBACK_ZH: &str = "操作未完成。请查看技术日志，确认原因后再试。";

fn secret_patterns() -> &'static Vec<Regex> {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        vec![
            Regex::new(r"(?i)(authorization\s*[:=]\s*)(?:bearer\s+)?([^\s,;]+)").unwrap(),
            Regex::new(r"(?i)(bearer\s+)([A-Za-z0-9._~+/=-]{6,})").unwrap(),
            Regex::new(
                r#"(?i)((?:"|')?\b(?:api[_-]?key|apikey|wr_skey|skey|wr_ticket|wr_wrpa|vid|sid|access_token|token)(?:"|')?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;}&]+)"#,
            )
            .unwrap(),
            Regex::new(
                r"(?i)\b((?:wr_skey|skey|wr_ticket|wr_wrpa|vid|sid|access_token|token)=)([^&;\s]+)",
            )
            .unwrap(),
            Regex::new(r"(?i)(cookie\s*:\s*)([^\r\n]+)").unwrap(),
            Regex::new(
                r#"(?i)(\[\s*["'](?:api[_-]?key|apikey|wr_skey|skey|wr_ticket|wr_wrpa|vid|sid|access_token|token)["']\s*\]\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;}&]+)"#,
            )
            .unwrap(),
        ]
    })
}

pub fn redact_secrets(text: &str) -> String {
    let mut out = text.to_string();
    for re in secret_patterns() {
        let mut replaced = String::with_capacity(out.len());
        let mut last = 0usize;
        for cap in re.captures_iter(&out) {
            let whole = cap.get(0).unwrap();
            let keep = cap.get(1).map(|m| m.as_str()).unwrap_or("");
            replaced.push_str(&out[last..whole.start()]);
            replaced.push_str(keep);
            replaced.push_str("[已隐藏]");
            last = whole.end();
        }
        replaced.push_str(&out[last..]);
        out = replaced;
    }
    out
}

fn is_missing_detail(value: Option<&Value>) -> bool {
    let text = match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(_) => String::new(),
    };
    let trimmed = text.trim();
    let lower = trimmed.to_lowercase();
    if [
        "",
        "0",
        "none",
        "null",
        "undefined",
        "-",
        "暂无",
        "未知",
        "无",
    ]
    .contains(&lower.as_str())
    {
        return true;
    }
    let parts: Vec<i64> = Regex::new(r"\d+")
        .unwrap()
        .find_iter(trimmed)
        .filter_map(|m| m.as_str().parse::<i64>().ok())
        .collect();
    parts.len() >= 3 && parts[0] == 1970 && parts[1] == 1 && parts[2] == 1
}

pub fn rating_text(rating: Option<&str>, count: Option<&str>) -> String {
    let rating = match rating {
        Some(r) if !r.trim().is_empty() => r.trim(),
        _ => return String::new(),
    };
    let numeric = match rating.parse::<f64>() {
        Ok(n) => n,
        Err(_) => return String::new(),
    };
    if numeric <= 0.0 {
        return String::new();
    }
    let display = if numeric >= 100.0 {
        format!("{:.2}", numeric / 100.0)
    } else {
        format!("{:.1}", numeric)
    };
    let count_part = count
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .map(|c| format!("  ·  {c} 人评分"))
        .unwrap_or_default();
    format!("评分：{display} / 10{count_part}")
}

pub fn card_rating_text(rating: Option<&str>, count: Option<&str>) -> String {
    let rating = rating.map(|s| s.trim()).unwrap_or("");
    let numeric = match rating.parse::<f64>() {
        Ok(n) => n,
        Err(_) => return "评分：暂无信息".to_string(),
    };
    if numeric <= 0.0 || rating.is_empty() {
        return "评分：暂无信息".to_string();
    }
    let display = if numeric >= 100.0 {
        format!("{:.2}", numeric / 100.0)
    } else {
        format!("{:.1}", numeric)
    };
    let count_part = count
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .map(|c| format!("  ·  {c} 人评分"))
        .unwrap_or_else(|| "  ·  评分人数暂无信息".to_string());
    format!("评分：{display} / 10{count_part}")
}

pub fn book_detail_lines(data: &Map<String, Value>) -> Vec<String> {
    let mut details = Vec::new();
    for (key, label) in [
        ("category", "分类"),
        ("publisher", "出版社"),
        ("publishTime", "出版时间"),
        ("isbn", "ISBN"),
    ] {
        let value = data.get(key);
        if is_missing_detail(value) {
            continue;
        }
        let text = match value {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::Bool(b)) => b.to_string(),
            _ => continue,
        };
        let text = if key == "publishTime" {
            text.split_whitespace().next().unwrap_or("").to_string()
        } else {
            text
        };
        details.push(format!("{label}：{text}"));
    }
    if details.is_empty() {
        vec!["分类/出版社：暂无信息".to_string()]
    } else {
        details
    }
}

pub fn friendly_error(text: &str) -> String {
    for prefix in ["WorkerExit ", "WorkerProtocol ", "WorkerUnavailable "] {
        if let Some(reason) = text.strip_prefix(prefix) {
            return clean_field(&redact_secrets(reason), 300);
        }
    }
    for (needle, message) in ERRORS_ZH {
        if text.contains(needle) {
            return (*message).to_string();
        }
    }
    FALLBACK_ZH.to_string()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookRow {
    #[serde(rename = "bookId")]
    pub book_id: String,
    pub title: String,
    pub author: String,
    pub cover: String,
    #[serde(rename = "newRating")]
    pub new_rating: String,
    #[serde(rename = "newRatingCount")]
    pub new_rating_count: String,
    pub category: String,
}

pub fn is_valid_book_id(book_id: &str) -> bool {
    !book_id.is_empty()
        && !book_id.starts_with('-')
        && book_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn clean_field(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in raw.chars() {
        if count >= max_chars {
            break;
        }
        if ch == '\n' || ch == '\r' || ch == '\t' {
            out.push(' ');
            count += 1;
        } else if !ch.is_control() {
            out.push(ch);
            count += 1;
        }
    }
    out.trim().to_string()
}

impl BookRow {
    pub fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let s = |k: &str, limit: usize| {
            let raw = obj
                .get(k)
                .map(|x| match x {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            clean_field(&raw, limit)
        };
        let book_id = s("bookId", 64);
        if !is_valid_book_id(&book_id) {
            return None;
        }
        Some(BookRow {
            book_id,
            title: s("title", 300),
            author: s("author", 200),
            cover: s("cover", 2048),
            new_rating: s("newRating", 32),
            new_rating_count: s("newRatingCount", 32),
            category: s("category", 100),
        })
    }
}

pub fn parse_search_row(value: &str) -> Option<BookRow> {
    let fields: Vec<&str> = value.split('\t').collect();
    if fields.len() < 6 {
        return None;
    }
    let book_id = fields[0].trim();
    if book_id.is_empty() || !book_id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(BookRow {
        book_id: book_id.to_string(),
        title: clean_field(fields[1], 300),
        author: clean_field(fields[2], 200),
        cover: clean_field(fields[3], 2048),
        new_rating: clean_field(fields[4], 32),
        new_rating_count: clean_field(fields[5], 32),
        category: clean_field(fields.get(6).copied().unwrap_or(""), 100),
    })
}

pub fn parse_search_meta(value: &str) -> Option<(String, String)> {
    if !value.starts_with("SEARCH_META\t") {
        return None;
    }
    let fields: Vec<&str> = value.split('\t').collect();
    if fields.len() < 2 {
        return None;
    }
    let book_id = fields[1].trim();
    if !is_valid_book_id(book_id) {
        return None;
    }
    Some((
        book_id.to_string(),
        fields.get(2).map(|s| s.trim()).unwrap_or("").to_string(),
    ))
}

pub fn parse_book_info_message(value: &str) -> Option<Map<String, Value>> {
    let rest = value.strip_prefix("BOOK_INFO\t")?;
    let payload = rest.trim();
    if payload.is_empty() {
        return None;
    }
    match serde_json::from_str::<Value>(payload) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

// ----------------------------------------------------------------- preferences

pub fn load_ui_prefs() -> Map<String, Value> {
    load_ui_prefs_from(&prefs_path())
}

pub fn load_ui_prefs_from(path: &Path) -> Map<String, Value> {
    let Ok(text) = fs::read_to_string(path) else {
        return Map::new();
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => m,
        _ => {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("ui-prefs.json");
            let backup = path.with_file_name(format!("{name}.corrupt-{stamp}"));
            let _ = fs::rename(path, backup);
            Map::new()
        }
    }
}

pub fn save_ui_prefs_to(path: &Path, prefs: &Map<String, Value>) -> std::io::Result<()> {
    let data = serde_json::to_vec_pretty(prefs).map_err(std::io::Error::other)?;
    write_private_atomic(path, &data)
}

pub(crate) use weread_export_layout::access::write_private_atomic;

// ----------------------------------------------------------------- worker resolution

pub fn worker_command(args: &[String]) -> Option<Vec<String>> {
    let exe = env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    // Never resolve the helper from WEREAD_WORKER_EXE: the environment must not
    // be able to redirect a process that receives session credentials.
    worker_command_from(exe_dir, None, args)
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

pub fn worker_command_from(
    exe_dir: &Path,
    _override_path: Option<&str>,
    args: &[String],
) -> Option<Vec<String>> {
    // Closed install layouts only: never follow an environment override,
    // adjacent fallback, symlink/reparse point, or a path escaping its root.
    let worker_dir = platform::worker_dir_for(exe_dir, cfg!(target_os = "macos"));
    let dir_meta = fs::symlink_metadata(&worker_dir).ok()?;
    if !dir_meta.is_dir() || is_reparse_or_symlink(&dir_meta) {
        return None;
    }
    let candidate = worker_dir.join(WORKER_NAME);
    let meta = fs::symlink_metadata(&candidate).ok()?;
    if !meta.file_type().is_file() || is_reparse_or_symlink(&meta) {
        return None;
    }
    let real_dir = fs::canonicalize(&worker_dir).ok()?;
    let real_candidate = fs::canonicalize(&candidate).ok()?;
    if !real_candidate.starts_with(&real_dir)
        || real_candidate.file_name().and_then(|s| s.to_str()) != Some(WORKER_NAME)
    {
        return None;
    }
    let mut cmd = vec![candidate.to_string_lossy().to_string()];
    cmd.extend(args.iter().cloned());
    Some(cmd)
}

pub fn worker_path() -> Option<PathBuf> {
    worker_command(&[]).map(|mut c| {
        if c.is_empty() {
            PathBuf::new()
        } else {
            PathBuf::from(c.remove(0))
        }
    })
}

// keep HashMap import used by downstream tests/helpers
pub fn cookie_map_to_ordered(cookies: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut keys: Vec<&String> = cookies.keys().collect();
    keys.sort();
    keys.into_iter()
        .map(|k| (k.clone(), cookies[k].clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_secret_shapes() {
        let s = redact_secrets(
            "Authorization: Bearer abcdef123456 wr_skey=testsecret123&x=1 api_key: wrk-testkeyabcdefgh",
        );
        assert!(!s.contains("abcdef123456"));
        assert!(!s.contains("testsecret123"));
        assert!(!s.contains("wrk-testkeyabcdefgh"));
        assert!(s.contains("[已隐藏]"));
    }

    #[test]
    fn rating_formats_match_python() {
        assert_eq!(
            rating_text(Some("850"), Some("12")),
            "评分：8.50 / 10  ·  12 人评分"
        );
        assert_eq!(rating_text(Some("8.8"), Some("")), "评分：8.8 / 10");
        assert_eq!(rating_text(Some("88"), Some("")), "评分：88.0 / 10");
        assert_eq!(rating_text(Some("0"), Some("12")), "");
        assert_eq!(rating_text(None, Some("12")), "");
        assert_eq!(card_rating_text(None, Some("12")), "评分：暂无信息");
        assert_eq!(
            card_rating_text(Some("8.8"), Some("")),
            "评分：8.8 / 10  ·  评分人数暂无信息"
        );
    }

    #[test]
    fn detail_lines_skip_sentinels() {
        let m = serde_json::json!({
            "category": "文学", "publisher": "", "publishTime": "2018-04-01 00:00:00",
            "isbn": "1970-01-01"
        });
        let lines = book_detail_lines(m.as_object().unwrap());
        assert_eq!(lines, vec!["分类：文学", "出版时间：2018-04-01"]);
        let empty = Map::new();
        assert_eq!(book_detail_lines(&empty), vec!["分类/出版社：暂无信息"]);
    }

    #[test]
    fn friendly_error_maps_ordered_needles() {
        assert!(friendly_error("426 Client Error: Upgrade Required").contains("访问频率限制"));
        assert!(friendly_error("empty body despite catalog wordCount=10").contains("空正文"));
        assert_eq!(friendly_error("something else"), FALLBACK_ZH);
        assert!(
            friendly_error("WorkerUnavailable 缺少下载组件 WeReadWorker.exe")
                .contains("缺少下载组件")
        );
        assert_eq!(
            friendly_error("WorkerExit 下载组件退出，退出码 23。"),
            "下载组件退出，退出码 23。"
        );
    }

    #[test]
    fn parses_search_rows_meta_and_book_info() {
        let row = parse_search_row("22297629\t三字经\t王应麟\thttps://c\t849\t2328\t历史").unwrap();
        assert_eq!(row.book_id, "22297629");
        assert_eq!(row.title, "三字经");
        assert_eq!(row.category, "历史");
        assert!(parse_search_row("CB_x\tbad\ta\tc\t1\t2").is_none());
        assert_eq!(
            parse_search_meta("SEARCH_META\t123\t文学"),
            Some(("123".into(), "文学".into()))
        );
        assert!(parse_book_info_message("BOOK_INFO\t{\"bookId\":\"1\"}").is_some());
        assert!(parse_book_info_message("BOOK_INFO\t[]").is_none());
    }

    #[test]
    fn prefs_roundtrip_and_bad_file_fallback() {
        let root = env::temp_dir().join(format!("weread-gui-prefs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let path = root.join("ui-prefs.json");
        assert!(load_ui_prefs_from(&path).is_empty());
        let mut prefs = Map::new();
        prefs.insert("annotation_mode".into(), Value::String("注释和想法".into()));
        prefs.insert("open_output_when_done".into(), Value::Bool(true));
        save_ui_prefs_to(&path, &prefs).unwrap();
        let old_tmp = path.with_extension("json.part");
        fs::write(&old_tmp, "keep").unwrap();
        save_ui_prefs_to(&path, &prefs).unwrap();
        assert_eq!(fs::read_to_string(&old_tmp).unwrap(), "keep");
        let occupied = path.with_extension(format!("json.{}.tmp", std::process::id()));
        fs::write(&occupied, "foreign").unwrap();
        assert!(save_ui_prefs_to(&path, &Map::new()).is_err());
        assert_eq!(fs::read_to_string(occupied).unwrap(), "foreign");
        let loaded = load_ui_prefs_from(&path);
        assert_eq!(loaded.get("annotation_mode").unwrap(), "注释和想法");
        assert_eq!(loaded.get("open_output_when_done").unwrap(), true);
        fs::create_dir_all(&root).unwrap();
        fs::write(&path, "not json").unwrap();
        assert!(load_ui_prefs_from(&path).is_empty());
        let backups: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(backups[0].path()).unwrap(), "not json");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn output_dir_pref_requires_absolute_and_falls_back() {
        let mut prefs = Map::new();
        assert_eq!(output_dir_from_prefs(&prefs), default_output_dir());
        prefs.insert("output_dir".into(), Value::String("relative/path".into()));
        assert_eq!(output_dir_from_prefs(&prefs), default_output_dir());
        let abs = env::temp_dir().join("weread-out-test");
        prefs.insert(
            "output_dir".into(),
            Value::String(format!("  \"{}\"  ", abs.display())),
        );
        assert_eq!(output_dir_from_prefs(&prefs), abs);
        assert!(normalize_output_dir_input("").is_err());
        assert!(normalize_output_dir_input("relative").is_err());
        assert!(normalize_output_dir_input("C:\\bad\npath").is_err());
        let hint = normalize_output_dir_input("relative").unwrap_err();
        if cfg!(target_os = "macos") {
            assert!(hint.contains("/Users/Shared/WeReadExport"));
        } else {
            assert!(hint.contains("D:\\WeReadExport"));
        }
    }

    #[test]
    fn worker_command_candidates_follow_install_layout() {
        let root = env::temp_dir().join(format!("weread-gui-worker-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let gui = root.join("WeReadDesktop");
        fs::create_dir_all(&gui).unwrap();
        let args = vec!["--serve".to_string()];
        assert!(worker_command_from(&gui, None, &args).is_none());
        let worker_dir = if cfg!(target_os = "macos") {
            gui.clone()
        } else {
            root.join("WeReadWorker")
        };
        fs::create_dir_all(&worker_dir).unwrap();
        let worker = worker_dir.join(WORKER_NAME);
        fs::write(&worker, b"x").unwrap();
        let cmd = worker_command_from(&gui, None, &args).unwrap();
        assert_eq!(cmd[0], worker.to_string_lossy());
        assert_eq!(cmd[1], "--serve");
        #[cfg(windows)]
        {
            let moved = root.join("external");
            fs::rename(&worker_dir, &moved).unwrap();
            let junction = std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(&worker_dir)
                .arg(&moved)
                .output()
                .unwrap();
            assert!(junction.status.success());
            assert!(worker_command_from(&gui, None, &args).is_none());
            fs::remove_dir(&worker_dir).unwrap();
            assert!(moved.join(WORKER_NAME).is_file());
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn single_instance_mutex_refuses_second_claim() {
        let key = format!("WeReadDownloader-Test-{}", std::process::id());
        assert!(claim_single_instance(&key, ""));
        assert!(!is_first_instance(&key, ""));
        let other = format!("WeReadDownloader-Test-other-{}", std::process::id());
        assert!(claim_single_instance(&other, ""));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn single_instance_flock_refuses_second_claim() {
        let path = env::temp_dir().join(format!("weread-gui-lock-{}.lock", std::process::id()));
        let _ = fs::remove_file(&path);
        let first = acquire_instance_lock(&path).unwrap().expect("first lock");
        assert!(acquire_instance_lock(&path).unwrap().is_none());
        drop(first);
        assert!(acquire_instance_lock(&path).unwrap().is_some());
        let _ = fs::remove_file(&path);
    }
}
