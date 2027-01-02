// Shared text/path helpers mirroring weread_desktop.py.
use crate::appendix::read_text_py;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub use crate::export::layout::safe_name;

pub(crate) fn unique_temp_sibling(path: &Path) -> std::path::PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    path.with_file_name(format!(
        ".{name}.tmp-{}-{}-{}",
        std::process::id(),
        nanos,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

pub(crate) fn write_new_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(data)?;
    file.flush()
}

// std::fs::rename can replace another writer's file. The visible lock must
// appear complete and only if the destination is still vacant.
#[cfg(windows)]
pub(crate) fn publish_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileW(from: *const u16, to: *const u16) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (src, dst) = (wide(from), wide(to));
    // Both null-terminated buffers remain live for the synchronous call.
    if unsafe { MoveFileW(src.as_ptr(), dst.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn publish_new(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_file() {
        fs::hard_link(from, to)?;
        return fs::remove_file(from);
    }
    if to.try_exists()? {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

pub fn atomic_text(path: &Path, text: &str) -> std::io::Result<()> {
    atomic_bytes(path, text.as_bytes())
}

pub fn atomic_bytes(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = unique_temp_sibling(path);
    write_new_file(&temp, data)?;
    if let Err(e) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    Ok(())
}

pub fn read_text(path: &Path) -> std::io::Result<String> {
    read_text_py(path)
}

pub fn body_fragment(xhtml: &str) -> String {
    let lower = xhtml.to_ascii_lowercase();
    let mut bodies: Vec<&str> = Vec::new();
    let mut cursor = 0usize;
    while cursor < lower.len() {
        let Some(rel) = lower[cursor..].find("<body") else {
            break;
        };
        let start = cursor + rel;
        let after_name = start + "<body".len();
        let next = lower[after_name..].bytes().next();
        if !matches!(
            next,
            Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') | Some(b'/')
        ) {
            cursor = after_name;
            continue;
        }
        let Some(open_rel) = lower[start..].find('>') else {
            break;
        };
        let open_end = start + open_rel;
        // Find the matching closing tag, ignoring whitespace before '>'.
        let close_tag_rel = lower[open_end + 1..].find("</body");
        match close_tag_rel {
            None => {
                bodies.push(&xhtml[open_end + 1..]);
                break;
            }
            Some(rel_close) => {
                let close_idx = open_end + 1 + rel_close;
                let Some(close_gt_rel) = lower[close_idx..].find('>') else {
                    bodies.push(&xhtml[open_end + 1..]);
                    break;
                };
                bodies.push(&xhtml[open_end + 1..close_idx]);
                cursor = close_idx + close_gt_rel + 1;
            }
        }
    }
    if !bodies.is_empty() {
        return bodies.join("\n");
    }
    // re.sub(r"<\?xml.*?\?>|<!DOCTYPE.*?>", "", xhtml, flags=re.S)
    let re = regex::Regex::new(r"(?s)<\?xml.*?\?>|<!DOCTYPE.*?>").unwrap();
    re.replace_all(xhtml, "").into_owned()
}

pub fn clean_field(value: Option<&serde_json::Value>) -> String {
    let raw = match value {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    };
    raw.replace(['\t', '\r', '\n'], " ").trim().to_string()
}

pub fn now_unix() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `urllib.parse.urljoin(base, raw)` for the cases used by the engine.
pub fn join_url(base: &str, raw: &str) -> String {
    if let Ok(u) = url::Url::parse(raw) {
        if matches!(u.scheme(), "http" | "https") {
            return u.to_string();
        }
        return String::new();
    }
    if let Ok(b) = url::Url::parse(base) {
        if let Ok(j) = b.join(raw) {
            return j.to_string();
        }
    }
    raw.to_string()
}

pub(crate) use weread_export_layout::access::{plain_dir_exists, prepare_output};

pub(crate) fn is_redirect(meta: &fs::Metadata) -> bool {
    !weread_export_layout::plain(meta)
}

/// Call only after checking the directory and its contents for conflicts.
pub fn secure_dir(path: &Path) -> std::io::Result<()> {
    if !plain_dir_exists(path)? {
        fs::create_dir(path)?;
    }
    weread_export_layout::access::restrict_access(path, true)
}

pub fn secure_file_acl(path: &Path) -> std::io::Result<()> {
    weread_export_layout::access::restrict_access(path, false)
}

pub use crate::export::layout::base64_decode;

/// Compact JSON with Python's default `json.dumps` separators (`", "` / `": "`).
pub fn json_dumps_py(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(json_dumps_py).collect();
            format!("[{}]", parts.join(", "))
        }
        serde_json::Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, val)| {
                    format!(
                        "{}: {}",
                        serde_json::to_string(k).unwrap(),
                        json_dumps_py(val)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}
