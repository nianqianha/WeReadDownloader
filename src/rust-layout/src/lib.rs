//! On-disk contract shared by the Windows exporter and library cleanup.
pub mod access;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

pub fn safe_name(value: &str) -> String {
    normalized_name(value, false)
}

fn normalized_name(value: &str, legacy: bool) -> String {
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
    let trimmed = if legacy {
        out.trim().trim_matches('.')
    } else {
        out.trim_matches(|ch: char| ch == '.' || ch.is_whitespace())
    };
    let mut cut: String = trimmed.chars().take(120).collect();
    if !legacy {
        cut.truncate(
            cut.trim_end_matches(|ch: char| ch == '.' || ch.is_whitespace())
                .len(),
        );
    }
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
            if !legacy {
                cut = cut
                    .chars()
                    .take(119)
                    .collect::<String>()
                    .trim_end_matches(|ch: char| ch == '.' || ch.is_whitespace())
                    .to_owned();
            }
            format!("_{cut}")
        } else {
            cut
        }
    }
}

#[cfg(windows)]
pub fn process_time(pid: u32) -> io::Result<Option<f64>> {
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
    unsafe {
        let handle = OpenProcess(0x1000, 0, pid);
        if handle.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(87) {
                Ok(None)
            } else {
                Err(error)
            };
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
        let error = io::Error::last_os_error();
        CloseHandle(handle);
        if ok == 0 {
            return Err(error);
        }
        if exited.high != 0 || exited.low != 0 {
            return Ok(None);
        }
        let ticks = ((created.high as u64) << 32) | created.low as u64;
        Ok(Some(ticks as f64 / 10_000_000.0 - 11_644_473_600.0))
    }
}

// macOS 进程状态：返回 (启动时间 Unix 秒, 是否僵尸进程)。
#[cfg(target_os = "macos")]
fn macos_process_state(pid: u32) -> Option<(f64, bool)> {
    #[link(name = "proc")]
    extern "C" {
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut std::ffi::c_void,
            buffersize: i32,
        ) -> i32;
    }
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    let mut buf = [0u8; 1024];
    // PROC_PIDTBSDINFO = 3；struct proc_bsdinfo 的 pbi_status 位于偏移 4，
    // pbi_start_tvsec、pbi_start_tvusec 分别位于偏移 120、128。
    let rc = unsafe { proc_pidinfo(pid as i32, 3, 0, buf.as_mut_ptr().cast(), buf.len() as i32) };
    if rc <= 0 {
        return None;
    }
    let status = u32::from_le_bytes(buf[4..8].try_into().ok()?);
    let sec = u64::from_le_bytes(buf[120..128].try_into().ok()?);
    let usec = u64::from_le_bytes(buf[128..136].try_into().ok()?);
    // SZOMB = 5，僵尸进程已经退出。
    Some((sec as f64 + usec as f64 / 1_000_000.0, status == 5))
}

#[cfg(target_os = "macos")]
pub fn process_started_at(pid: u32) -> Option<f64> {
    macos_process_state(pid).map(|(started, _)| started)
}

#[cfg(target_os = "macos")]
fn process_exists(pid: u32) -> Option<bool> {
    #[link(name = "System")]
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pid == 0 || pid > i32::MAX as u32 {
        return Some(false);
    }
    if unsafe { kill(pid as i32, 0) } == 0 {
        return Some(true);
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(1) => Some(true),  // EPERM：进程存在但属于其他用户
        Some(3) => Some(false), // ESRCH：进程不存在
        _ => None,
    }
}

// Changing a directory ACL can propagate to a hard-linked file outside it.
#[cfg(windows)]
pub fn single_link(path: &Path) -> std::io::Result<bool> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct StandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        links: u32,
        delete_pending: u8,
        directory: u8,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut c_void,
            class: i32,
            info: *mut StandardInfo,
            size: u32,
        ) -> i32;
    }
    let file = fs::File::open(path)?;
    let mut info = StandardInfo::default();
    // FileStandardInfo = 1. The handle and output buffer live through the call.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            1,
            &mut info,
            size_of::<StandardInfo>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info.links == 1)
}

#[cfg(unix)]
pub fn single_link(path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::symlink_metadata(path)?.nlink() == 1)
}

pub fn plain(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_file() || meta.is_dir()
}

/// True for a plain directory at `path`. macOS exposes /var and /tmp as
/// root-owned symlinks to /private/var and /private/tmp; those OS aliases are
/// accepted so default temp paths still pass ancestor checks.
pub fn plain_dir_path(path: &Path) -> bool {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if plain(&meta) && meta.is_dir() {
            return true;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if path == Path::new("/var") || path == Path::new("/tmp") {
            let expected = if path == Path::new("/var") {
                Path::new("/private/var")
            } else {
                Path::new("/private/tmp")
            };
            return fs::canonicalize(path).is_ok_and(|real| {
                real == expected && fs::metadata(&real).is_ok_and(|m| m.is_dir())
            });
        }
    }
    false
}

pub fn metadata_json(path: &Path) -> Option<Value> {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let meta = fs::symlink_metadata(path).ok()?;
    if !plain(&meta) || !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() as u64 > LIMIT {
        return None;
    }
    serde_json::from_slice(&data).ok()
}

pub fn check_guard(dir: &Path) -> io::Result<bool> {
    let path = dir.join(".export-lock-guard");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Ok(m) if plain(&m) && m.is_file() && m.len() == 0 && single_link(&path)? => Ok(true),
        _ => Err(io::Error::other("Invalid export guard")),
    }
}

#[cfg(any(windows, target_os = "macos"))]
const PROCESS_START_TOLERANCE_SECS: f64 = 5.0;

// 锁记录的启动时间与实际进程启动时间相符才算同一进程；缺字段时不能安全接管。
#[cfg(any(windows, target_os = "macos"))]
fn same_process(lock: &Value, actual: f64) -> io::Result<bool> {
    let invalid = || io::Error::other("Export lock is active or cannot be verified");
    let expected = lock["process_started"]
        .as_f64()
        .filter(|t| *t > 0.0)
        .ok_or_else(invalid)?;
    Ok((expected - actual).abs() <= PROCESS_START_TOLERANCE_SECS)
}

// Rust holds the OS guard throughout. Older Python workers release it after
// writing the PID, so an unlocked guard alone does not prove a stale lock.
pub fn stale_lock(dir: &Path, book_id: &str) -> io::Result<bool> {
    let path = dir.join("export.lock");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let invalid = || io::Error::other("Export lock is active or cannot be verified");
    let lock = metadata_json(&path).ok_or_else(invalid)?;
    let pid = lock["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p > 0)
        .ok_or_else(invalid)?;
    if lock["book_id"] != book_id
        || lock["started"].as_f64().is_none_or(|t| t <= 0.0)
        || !single_link(&path)?
    {
        return Err(invalid());
    }
    #[cfg(windows)]
    if let Some(actual) = process_time(pid)? {
        if same_process(&lock, actual)? {
            return Err(invalid());
        }
    }
    #[cfg(target_os = "macos")]
    {
        if pid == std::process::id() {
            return Err(invalid());
        }
        match process_exists(pid) {
            Some(false) => {}
            Some(true) => match macos_process_state(pid) {
                Some((_, true)) => {}
                Some((actual, false)) => {
                    if same_process(&lock, actual)? {
                        return Err(invalid());
                    }
                }
                // 进程存在但读不到启动时间，不能安全接管。
                None => return Err(invalid()),
            },
            None => return Err(invalid()),
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    if pid == std::process::id() || Path::new("/proc").join(pid.to_string()).exists() {
        return Err(invalid());
    }
    Ok(true)
}

fn numeric(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

// A crash can leave a unique_temp_sibling. Never treat it as a completed file.
fn interrupted_write(name: &str, targets: &[&str]) -> bool {
    let Some((base, suffix)) = name.strip_prefix('.').and_then(|n| n.rsplit_once(".tmp-")) else {
        return false;
    };
    targets.contains(&base) && suffix.split('-').count() == 3 && suffix.split('-').all(numeric)
}

fn valid_epub_name(manifest: &Value) -> bool {
    let Some(stem) = manifest["epub"]
        .as_str()
        .and_then(|n| n.strip_suffix(".epub"))
    else {
        return false;
    };
    safe_name(stem) == stem
        || manifest["title"]
            .as_str()
            .is_some_and(|title| normalized_name(&format!("{title} - full"), true) == stem)
}

pub fn file_digest(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
pub fn digest_matches(path: &Path, m: &Value) -> io::Result<bool> {
    Ok(m.get("epub_sha256").is_none() || m["epub_sha256"] == file_digest(path)?)
}

/// Validate an existing file only. An interrupted first publication can have
/// a manifest but no EPUB yet, which the caller handles separately.
pub fn matches_epub(path: &Path, manifest: &Value) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !plain(&meta)
        || !meta.is_file()
        || !valid_epub_name(manifest)
        || path.file_name().and_then(|s| s.to_str()) != manifest["epub"].as_str()
        || meta.len() < 22
        || manifest
            .get("epub_size")
            .is_some_and(|n| n.as_u64() != Some(meta.len()))
        || !single_link(path).unwrap_or(false)
    {
        return false;
    }
    let mut header = [0u8; 4];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok()
        && header == *b"PK\x03\x04"
}

fn chapter_stem(name: &str) -> Option<&str> {
    let name = name.strip_suffix(".part").unwrap_or(name);
    let (stem, "body" | "json" | "css") = name.rsplit_once('.')? else {
        return None;
    };
    Some(stem)
}

fn indexed(stem: &str) -> bool {
    stem.strip_prefix("chapter-")
        .is_some_and(|n| n.len() >= 5 && numeric(n))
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

pub fn note_badge() -> Vec<u8> {
    base64_decode(include_str!("../../rust-worker/data/note_badge.b64"))
}

fn xml_safe_char(c: char) -> bool {
    c == '\t' || c == '\n' || c == '\r' || (c >= ' ' && c != '\u{7f}')
}

// The worker writes non-ASCII attribute values as numeric entities and escapes
// '&' as "&amp;"; ownership checks must compare decoded on-disk names.
pub fn html_unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let window_end = (i + 33).min(bytes.len());
            let end_at = bytes[i + 1..window_end]
                .iter()
                .position(|&b| b == b';')
                .map(|off| i + 1 + off);
            if let Some(end) = end_at {
                let ent = &s[i + 1..end];
                let decoded =
                    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .filter(|c| xml_safe_char(*c))
                            .map(|c| c.to_string())
                    } else if let Some(dec) = ent.strip_prefix('#') {
                        dec.parse::<u32>()
                            .ok()
                            .and_then(char::from_u32)
                            .filter(|c| xml_safe_char(*c))
                            .map(|c| c.to_string())
                    } else {
                        match ent {
                            "amp" => Some("&".to_string()),
                            "lt" => Some("<".to_string()),
                            "gt" => Some(">".to_string()),
                            "quot" => Some("\"".to_string()),
                            "apos" => Some("'".to_string()),
                            "nbsp" => Some("\u{a0}".to_string()),
                            _ => None,
                        }
                    };
                if let Some(d) = decoded {
                    out.push_str(&d);
                    i = end + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

// Worker emits quoted img attributes. Do not grant ownership for a substring
// in text, a data-src attribute, or another attribute's quoted value.
pub fn image_references(body: &str) -> impl Iterator<Item = String> + '_ {
    body.split('<').skip(1).filter_map(|fragment| {
        let tag = fragment.split_once('>')?.0;
        let (element, mut attrs) = tag.split_once(char::is_whitespace)?;
        if !element.eq_ignore_ascii_case("img") {
            return None;
        }
        loop {
            let (key, rest) = attrs.trim_start().split_once('=')?;
            let rest = rest.trim_start();
            let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
            let (value, tail) = rest[1..].split_once(quote)?;
            if key.trim_end().eq_ignore_ascii_case("src") {
                let decoded = html_unescape(value);
                return decoded.strip_prefix("../images/").map(str::to_owned);
            }
            attrs = tail;
        }
    })
}

pub fn image_stamp(path: &Path) -> Option<Value> {
    let m = fs::symlink_metadata(path).ok()?;
    if !plain(&m) || !m.is_file() || !single_link(path).ok()? {
        return None;
    }
    let modified = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(serde_json::json!([
        m.len(),
        modified.as_secs(),
        modified.subsec_nanos()
    ]))
}

pub struct Workspace {
    images: HashSet<String>,
    records: Option<serde_json::Map<String, Value>>,
    tokens: HashSet<String>,
    book_id: String,
    legacy_stems: HashSet<String>,
}

impl Workspace {
    pub fn read(dir: &Path, state: &Value) -> Option<Self> {
        if state.get("version").is_some_and(|v| v != 1) {
            return None;
        }
        let mut tokens = HashSet::new();
        let mut legacy_stems = HashSet::new();
        let legacy = state.get("chapter_uids").is_none();
        if legacy {
            if !state["want_thoughts"].is_boolean() || !state["want_underlines"].is_boolean() {
                return None;
            }
        } else {
            let uids = state["chapter_uids"].as_array()?;
            if state["version"] != 1
                || uids.is_empty()
                || state["total"].as_u64()? != uids.len() as u64
                || state["completed"].as_u64()? > uids.len() as u64
            {
                return None;
            }
            for uid in uids {
                let uid = uid.as_str()?.trim();
                if uid.is_empty() {
                    return None;
                }
                tokens.insert(safe_name(uid));
            }
        }
        // The old index was not a UID. Only authorize the matching triplet
        // when its review actually identifies a chapter.
        for entry in fs::read_dir(dir).ok()? {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            let token = stem.strip_prefix("chapter-uid-");
            if !indexed(stem) && token.is_none_or(|t| tokens.contains(t)) {
                continue;
            }
            let row = metadata_json(&dir.join(&name))?;
            let uid = match &row["chapter_uid"] {
                Value::String(s) if !s.trim().is_empty() => safe_name(s),
                Value::Number(n) if n.is_u64() => n.to_string(),
                _ => return None,
            };
            if token.is_some_and(|t| t != uid) {
                return None;
            }
            if !legacy && !tokens.contains(&uid) && !row["reviews"].is_array() {
                return None;
            }
            tokens.insert(uid);
            if indexed(stem) {
                legacy_stems.insert(stem.to_owned());
            }
        }
        if tokens.is_empty() {
            return None;
        }
        let mut layout = Self {
            images: HashSet::new(),
            records: match state.get("image_files") {
                None => None,
                Some(records) => Some(records.as_object()?.clone()),
            },
            tokens,
            legacy_stems,
            book_id: state["book_id"].as_str()?.to_owned(),
        };
        if layout.records.is_none() {
            for entry in fs::read_dir(dir).ok()? {
                let entry = entry.ok()?;
                let name = entry.file_name().into_string().ok()?;
                if !name.ends_with(".body") || !layout.allows(dir, "", &name) {
                    continue;
                }
                let m = entry.metadata().ok()?;
                if !plain(&m) || !m.is_file() || !single_link(&entry.path()).ok()? {
                    return None;
                }
                let text = fs::read_to_string(entry.path()).ok()?;
                layout.images.extend(image_references(&text));
            }
        }
        Some(layout)
    }

    pub fn allows(&self, dir: &Path, parent: &str, name: &str) -> bool {
        let known = |uid: &str| self.tokens.contains(uid);
        match parent {
            "publish" => publish_file(&dir.join(parent), name, &self.book_id),
            "images" => {
                if name.contains(['/', '\\', ':']) {
                    return false;
                }
                let path = dir.join(parent).join(name);
                if name == "note-badge.png" {
                    let badge = note_badge();
                    return image_stamp(&path).is_some_and(|stamp| stamp[0] == badge.len() as u64)
                        && fs::read(path).is_ok_and(|data| data == badge);
                }
                if !matches!(
                    name.rsplit_once('.'),
                    Some((_, "jpg" | "jpeg" | "png" | "gif" | "webp"))
                ) {
                    return false;
                }
                if let Some(records) = &self.records {
                    return records.get(name).is_some_and(|record| {
                        record["sha256"].as_str().is_some_and(|h| {
                            h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit())
                        }) && image_stamp(&path).is_some_and(|stamp| record["stamp"] == stamp)
                    });
                }
                self.images.contains(name)
                    && name
                        .match_indices('-')
                        .any(|(i, _)| known(&name[..i]) && !name[i + 1..].starts_with('.'))
            }
            "incoming" => {
                name.strip_suffix(".archive.part").is_some_and(known)
                    || name
                        .strip_suffix(".part")
                        .and_then(|n| n.rsplit_once("-remote-"))
                        .is_some_and(|(uid, hash)| {
                            known(uid)
                                && hash.len() == 16
                                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                        })
            }
            "appendix-bodies" => {
                let body = |n: &str| {
                    n.strip_prefix("chapter-")
                        .and_then(|s| s.strip_suffix(".body"))
                        .is_some_and(known)
                };
                body(name)
                    || name
                        .strip_prefix('.')
                        .and_then(|n| n.rsplit_once(".tmp-"))
                        .is_some_and(|(target, _)| {
                            body(target) && interrupted_write(name, &[target])
                        })
            }
            "" => {
                matches!(
                    name,
                    "state.json"
                        | "dead-images.json"
                        | "failed_chapters.json"
                        | "cover.image"
                        | "reviews.jsonl.part"
                        | "book.epub.part"
                        | ".export-lock-guard"
                        | "export.lock"
                ) || interrupted_write(name, &["state.json", "failed_chapters.json", "export.lock"])
                    || chapter_stem(name).is_some_and(|stem| {
                        self.legacy_stems.contains(stem)
                            || stem.strip_prefix("chapter-uid-").is_some_and(known)
                    })
            }
            _ => false,
        }
    }
}

pub fn publish_file(stage: &Path, name: &str, book_id: &str) -> bool {
    interrupted_write(name, &["manifest.json"])
        || (name == "manifest.json"
            && metadata_json(&stage.join(name))
                .is_some_and(|m| m["book_id"] == book_id && valid_manifest(stage, &m)))
}

pub fn valid_manifest(dir: &Path, manifest: &Value) -> bool {
    manifest.get("version").is_none_or(|v| v == 1)
        && manifest["chapters"].is_array()
        && (manifest["review_file"] == "reviews.jsonl"
            || package_file(dir, "bundle.json", manifest)
            || (manifest["epub_size"].is_u64()
                && manifest["title"].is_string()
                && manifest["chapters"].as_array().is_some_and(|c| {
                    !c.is_empty() && c.iter().all(|v| v.get("chapterUid").is_some())
                })))
        && manifest
            .get("review_file")
            .is_none_or(|v| v == "reviews.jsonl")
        && manifest.get("epub_size").is_none_or(Value::is_u64)
        && valid_epub_name(manifest)
}

pub fn package_file(dir: &Path, name: &str, manifest: &Value) -> bool {
    let Some(epub) = manifest["epub"].as_str() else {
        return false;
    };
    match name {
        "manifest.json" => true,
        "bundle.json" => metadata_json(&dir.join(name)).is_some_and(|bundle| {
            bundle.get("version").is_none_or(|v| v == 1)
                && bundle["manifest"] == "manifest.json"
                && bundle["epub"] == epub
                && bundle["reviews"] == "reviews.jsonl"
        }),
        "reviews.jsonl" | "reviews.jsonl.part" => {
            manifest["review_file"] == "reviews.jsonl"
                || metadata_json(&dir.join("bundle.json"))
                    .is_some_and(|bundle| bundle["reviews"] == "reviews.jsonl")
        }
        _ => {
            name == epub
                || name.strip_suffix(".part") == Some(epub)
                || interrupted_write(name, &["manifest.json", "bundle.json"])
        }
    }
}

pub fn work_subdir(name: &str) -> bool {
    matches!(name, "images" | "incoming" | "appendix-bodies" | "publish")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_references_decode_entities_and_ignore_text() {
        let body = "<p>../images/in-text.jpg</p><img alt=\"x\" \
                    src=\"../images/61-&#x5C01;&#x9762; &amp; co.jpg\"/>\
                    <img data-src=\"../images/never.jpg\"/>";
        let refs: Vec<String> = image_references(body).collect();
        assert_eq!(refs, vec!["61-封面 & co.jpg".to_string()]);
    }

    #[test]
    fn html_unescape_decodes_numeric_and_named_entities() {
        assert_eq!(html_unescape("&#x6CE8;&#25991; &amp; &lt;"), "注文 & <");
        assert_eq!(
            html_unescape("&#x110000; &unknown;"),
            "&#x110000; &unknown;"
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn process_start_matches_only_same_process() {
        let lock = serde_json::json!({"process_started": 100.0});
        assert!(same_process(&lock, 103.0).unwrap());
        assert!(!same_process(&lock, 110.0).unwrap());
        assert!(same_process(&serde_json::json!({}), 100.0).is_err());
        assert!(same_process(&serde_json::json!({"process_started": 0}), 100.0).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reports_own_process_start_and_liveness() {
        let pid = std::process::id();
        let started = process_started_at(pid).expect("own process start time");
        assert!(started > 1_000_000_000.0, "unexpected start: {started}");
        assert_eq!(process_exists(pid), Some(true));
        assert_eq!(process_exists(u32::MAX), Some(false));
    }
}
