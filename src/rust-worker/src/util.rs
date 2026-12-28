// Shared text/path helpers mirroring weread_desktop.py.
use crate::appendix::read_text_py;
use std::fs;
use std::io::Write;
use std::path::Path;
#[cfg(windows)]
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

pub fn safe_name(value: &str) -> String {
    let mut out = String::new();
    let mut last_bad = false;
    for ch in value.chars() {
        let bidi =
            ('\u{202a}'..='\u{202e}').contains(&ch) || ('\u{2066}'..='\u{2069}').contains(&ch);
        let bad = ch <= '\u{1f}'
            || ch.is_control()
            || bidi
            || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        if bad {
            if !last_bad {
                out.push('_');
            }
            last_bad = true;
        } else {
            out.push(ch);
            last_bad = false;
        }
    }
    let trimmed = out.trim().trim_matches('.');
    let cut: String = trimmed.chars().take(120).collect();
    if cut.is_empty() {
        "WeRead".to_string()
    } else {
        let stem = cut
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit()
                && stem.as_bytes()[3] != b'0');
        if reserved {
            format!("_{cut}")
        } else {
            cut
        }
    }
}

fn unique_temp_sibling(path: &Path) -> std::path::PathBuf {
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

fn write_new_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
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

pub fn atomic_text(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = unique_temp_sibling(path);
    if let Err(e) = write_new_file(&temp, text.as_bytes()) {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    Ok(())
}

pub fn atomic_bytes(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = unique_temp_sibling(path);
    if let Err(e) = write_new_file(&temp, data) {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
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
    let mut remaining = xhtml;
    let mut bodies: Vec<&str> = Vec::new();
    while !remaining.is_empty() {
        let start = match remaining.find("<body") {
            Some(i) => i,
            None => break,
        };
        let open_end = match remaining[start..].find('>') {
            Some(i) => start + i,
            None => break,
        };
        let close = remaining[open_end + 1..]
            .find("</body>")
            .map(|i| open_end + 1 + i);
        match close {
            None => {
                bodies.push(&remaining[open_end + 1..]);
                break;
            }
            Some(close_idx) => {
                bodies.push(&remaining[open_end + 1..close_idx]);
                remaining = &remaining[close_idx + "</body>".len()..];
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

#[cfg(windows)]
pub fn restrict_acl(path: &Path, directory: bool) -> bool {
    let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) if !u.is_empty() => format!("{d}\\{u}"),
        (_, Ok(u)) if !u.is_empty() => u,
        _ => return false,
    };
    let grant = if directory {
        format!("{user}:(OI)(CI)F")
    } else {
        format!("{user}:F")
    };
    let result = Command::new("icacls")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(&grant)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match result {
        Ok(status) if status.success() => true,
        Ok(status) => {
            crate::logger::err(&format!(
                "[ACL] could not restrict {} to {} (exit {})",
                path.display(),
                user,
                status.code().unwrap_or(-1)
            ));
            false
        }
        Err(e) => {
            crate::logger::err(&format!(
                "[ACL] could not restrict {} to {} ({})",
                path.display(),
                user,
                e
            ));
            false
        }
    }
}

#[cfg(not(windows))]
pub fn restrict_acl(path: &Path, directory: bool) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let mode = if directory { 0o700 } else { 0o600 };
    match fs::set_permissions(path, fs::Permissions::from_mode(mode)) {
        Ok(()) => true,
        Err(e) => {
            crate::logger::err(&format!(
                "[ACL] could not restrict {} to mode {:o} ({})",
                path.display(),
                mode,
                e
            ));
            false
        }
    }
}

pub fn secure_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    if !restrict_acl(path, true) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "could not restrict private directory permissions",
        ));
    }
    Ok(())
}

pub fn secure_file_acl(path: &Path) -> std::io::Result<()> {
    if path.exists() && !restrict_acl(path, false) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "could not restrict credential file permissions",
        ));
    }
    Ok(())
}

/// Minimal standard base64 decoder (RFC 4648 alphabet, whitespace ignored).
pub fn base64_decode(input: &str) -> Vec<u8> {
    let mut table = [255u8; 256];
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for (i, b) in alphabet.iter().enumerate() {
        table[*b as usize] = i as u8;
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for &b in input.as_bytes() {
        if b == b'=' || b.is_ascii_whitespace() {
            continue;
        }
        let v = table[b as usize];
        if v == 255 {
            continue;
        }
        buffer = (buffer << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    out
}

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
