// Image pipeline: archive extraction (zip/tar), remote images, content-hash
// dedupe, dead-URL cache, and src rewriting. Mirrors weread_desktop.py.
use crate::appendix::{image_extension, sha256_hex};
use crate::error::{EResult, EngErr};
use crate::http_client::{is_allowed_asset_url, HttpClient};
use crate::logger;
use crate::util::{join_url, safe_name};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const IMAGE_LIMIT: usize = 64 * 1024 * 1024;
pub const ARCHIVE_ENTRY_LIMIT: usize = 128 * 1024 * 1024;
pub const ARCHIVE_LIMIT: usize = 512 * 1024 * 1024;
pub const ARCHIVE_TOTAL_LIMIT: usize = 512 * 1024 * 1024;
pub const ARCHIVE_MAX_ENTRIES: usize = 4096;
const ARCHIVE_TAR_OVERHEAD_LIMIT: usize = 4 * 1024 * 1024;

/// Caps total bytes pulled through a decompressor, including tar headers and
/// skipped/non-file payloads that never reach the entry extraction budget.
struct BoundedReader<R> {
    inner: R,
    read: usize,
    limit: usize,
}

impl<R: Read> BoundedReader<R> {
    fn new(inner: R, limit: usize) -> Self {
        Self {
            inner,
            read: 0,
            limit,
        }
    }
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.read = self.read.saturating_add(n);
            if self.read > self.limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "archive decompression exceeds limit",
                ));
            }
        }
        Ok(n)
    }
}

pub struct ImageState {
    pub root: PathBuf,
    pub used: HashSet<String>,
    pub digests: HashMap<String, String>,
    pub dead: HashSet<String>,
    pub dead_path: PathBuf,
}

fn basename(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or(name).to_string()
}

fn stem_of(name: &str) -> String {
    let base = basename(name);
    match Path::new(&base).file_stem() {
        Some(s) => s.to_string_lossy().to_string(),
        None => base,
    }
}

fn ext_with_dot(data: &[u8]) -> Option<&'static str> {
    image_extension(&data[..data.len().min(12)])
}

pub fn load_dead_cache(path: &Path) -> usize {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return 0,
    };
    let v: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return 0,
    };
    let arr = match v.as_array() {
        Some(a) => a,
        None => return 0,
    };
    let cleaned: HashSet<String> = arr
        .iter()
        .filter_map(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    cleaned.len()
}

pub fn load_dead_cache_into(path: &Path) -> HashSet<String> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return HashSet::new(),
    };
    let v: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return HashSet::new(),
    };
    match v.as_array() {
        Some(arr) => arr
            .iter()
            .filter_map(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect(),
        None => HashSet::new(),
    }
}

pub fn save_dead_cache(state: &ImageState) -> usize {
    if state.dead.is_empty() {
        return 0;
    }
    let mut urls: Vec<String> = state.dead.iter().cloned().collect();
    urls.sort();
    let body = serde_json::to_string_pretty(&urls).unwrap_or_else(|_| "[]".to_string());
    if let Some(parent) = state.dead_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&state.dead_path, body);
    urls.len()
}

impl ImageState {
    pub fn new(root: &Path, dead_path: &Path) -> Self {
        let mut used = HashSet::new();
        let images_dir = root.join("images");
        if let Ok(entries) = fs::read_dir(&images_dir) {
            for e in entries.flatten() {
                if e.path().is_file() {
                    used.insert(e.file_name().to_string_lossy().to_lowercase());
                }
            }
        }
        ImageState {
            root: root.to_path_buf(),
            used,
            digests: HashMap::new(),
            dead: load_dead_cache_into(dead_path),
            dead_path: dead_path.to_path_buf(),
        }
    }
}

/// Returns Ok(Some(name)), Ok(None) (not an image), or Err(len) for oversize.
fn save_image_data(
    data: &[u8],
    state: &mut ImageState,
    stem: &str,
    namespace: &str,
) -> Result<Option<String>, usize> {
    if data.len() > IMAGE_LIMIT {
        return Err(data.len());
    }
    let digest = sha256_hex(data);
    if let Some(existing) = state.digests.get(&digest) {
        return Ok(Some(existing.clone()));
    }
    let ext = match ext_with_dot(data) {
        Some(e) => e,
        None => return Ok(None),
    };
    let stem_base = stem_of(stem);
    let mut candidate = format!("{}{}", safe_name(&format!("{namespace}-{stem_base}")), ext);
    let reserved = [
        "cover.jpg",
        "cover.jpeg",
        "cover.png",
        "cover.gif",
        "cover.webp",
    ];
    let mut suffix = 1usize;
    while state.used.contains(&candidate.to_lowercase())
        || reserved.contains(&candidate.to_lowercase().as_str())
    {
        suffix += 1;
        candidate = format!(
            "{}-{}-{}{}",
            safe_name(namespace),
            safe_name(&stem_base),
            suffix,
            ext
        );
    }
    state.used.insert(candidate.to_lowercase());
    let target = state.root.join("images").join(&candidate);
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::write(&target, data).is_err() {
        return Ok(None);
    }
    state.digests.insert(digest, candidate.clone());
    Ok(Some(candidate))
}

pub fn extract_images(
    chapter: &serde_json::Value,
    http: &mut HttpClient,
    referer: &str,
    state: &mut ImageState,
    web_base: &str,
) -> EResult<(HashMap<String, String>, Vec<String>)> {
    let tar_raw = chapter.get("tar").and_then(|v| v.as_str()).unwrap_or("");
    if tar_raw.trim().is_empty() {
        return Ok((HashMap::new(), Vec::new()));
    }
    let tar_url = join_url(&format!("{web_base}/"), tar_raw);
    if !is_allowed_asset_url(&tar_url, web_base) {
        logger::err(&format!(
            "[IMAGE] refusing an untrusted chapter image archive URL: {tar_url}"
        ));
        return Ok((HashMap::new(), vec![format!("blocked-archive:{tar_url}")]));
    }
    let uid = crate::util::clean_field(chapter.get("chapterUid"));
    let incoming = state.root.join("incoming");
    let _ = fs::create_dir_all(&incoming);
    let archive_guard = |u: &str| is_allowed_asset_url(u, web_base);
    let resp = http.get_guarded_limited(
        &tar_url,
        &[("Referer".into(), referer.to_string())],
        90,
        true,
        &archive_guard,
        ARCHIVE_LIMIT,
    )?;
    if (400..500).contains(&resp.status) && resp.status != 429 {
        logger::err(&format!(
            "[IMAGE] chapter {uid} image archive unavailable (HTTP {}); keeping the text",
            resp.status
        ));
        return Ok((HashMap::new(), vec![format!("archive:{tar_url}")]));
    }
    if !(200..300).contains(&resp.status) {
        return Err(crate::http_client::status_error(resp.status, &tar_url, ""));
    }
    if resp.body.len() > ARCHIVE_LIMIT {
        return Err(EngErr::Msg(format!(
            "chapter image archive exceeds {} MiB",
            ARCHIVE_LIMIT / (1024 * 1024)
        )));
    }
    extract_archive(&resp.body, &uid, state, ARCHIVE_LIMITS)
}

#[derive(Clone, Copy)]
struct ArchiveLimits {
    entry: usize,
    total: usize,
    entries: usize,
    tar_overhead: usize,
}

const ARCHIVE_LIMITS: ArchiveLimits = ArchiveLimits {
    entry: ARCHIVE_ENTRY_LIMIT,
    total: ARCHIVE_TOTAL_LIMIT,
    entries: ARCHIVE_MAX_ENTRIES,
    tar_overhead: ARCHIVE_TAR_OVERHEAD_LIMIT,
};

impl ArchiveLimits {
    fn exceeded(self, used: usize, size: u64) -> bool {
        size > self.entry as u64 || used.saturating_add(size as usize) > self.total
    }
}

fn extract_archive(
    body: &[u8],
    uid: &str,
    state: &mut ImageState,
    limits: ArchiveLimits,
) -> EResult<(HashMap<String, String>, Vec<String>)> {
    let mut mapped: HashMap<String, String> = HashMap::new();
    let mut dropped: Vec<String> = Vec::new();

    let handle_entry = |entry_name: String,
                        data: &[u8],
                        state: &mut ImageState,
                        mapped: &mut HashMap<String, String>,
                        dropped: &mut Vec<String>| {
        if ext_with_dot(data).is_none() {
            return;
        }
        match save_image_data(data, state, &entry_name, uid) {
            Err(len) => {
                let mib = len as f64 / (1024.0 * 1024.0);
                dropped.push(format!("oversize {entry_name} ({mib:.1} MiB)"));
                mapped.insert(entry_name, String::new());
            }
            Ok(Some(target)) => {
                mapped.insert(entry_name.clone(), format!("../images/{target}"));
                mapped.insert(target.clone(), format!("../images/{target}"));
            }
            Ok(None) => {}
        }
    };

    let mut total_uncompressed = 0usize;
    if let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(body)) {
        for i in 0..archive.len() {
            if i >= limits.entries {
                dropped.push("archive-entry-limit".into());
                break;
            }
            let Ok(entry) = archive.by_index(i) else {
                continue;
            };
            if entry.is_dir() {
                continue;
            }
            let entry_name = basename(entry.name());
            if limits.exceeded(total_uncompressed, entry.size()) {
                dropped.push(format!("oversize {entry_name}"));
                mapped.insert(entry_name, String::new());
                continue;
            }
            let remaining = limits.total.saturating_sub(total_uncompressed);
            let cap = limits.entry.min(remaining);
            let mut data = Vec::new();
            if entry.take(cap as u64 + 1).read_to_end(&mut data).is_err() {
                continue;
            }
            if data.len() > cap {
                // A ZIP entry whose actual stream exceeds its declared size or
                // the remaining archive budget: stop instead of decompressing
                // up to `entry` bytes for every remaining header.
                dropped.push(format!("oversize {entry_name}"));
                mapped.insert(entry_name, String::new());
                break;
            }
            total_uncompressed += data.len();
            handle_entry(entry_name, &data, state, &mut mapped, &mut dropped);
        }
    } else {
        let source: Box<dyn Read + '_> = if body.starts_with(b"\x1f\x8b") {
            Box::new(flate2::read::GzDecoder::new(body))
        } else {
            Box::new(body)
        };
        // Bound the decoded stream, including headers and skipped entries.
        let tar_limit = limits.total.saturating_add(limits.tar_overhead);
        let mut archive = tar::Archive::new(BoundedReader::new(source, tar_limit));
        let unreadable = |error| EngErr::Msg(format!("image archive unreadable: {error}"));
        for (i, entry) in archive.entries().map_err(unreadable)?.enumerate() {
            let entry = entry.map_err(unreadable)?;
            if i >= limits.entries {
                dropped.push("archive-entry-limit".into());
                break;
            }
            let size = entry.size();
            if !entry.header().entry_type().is_file() {
                if limits.exceeded(total_uncompressed, size) {
                    dropped.push("archive-nonfile-oversize".into());
                    break;
                }
                total_uncompressed += size as usize;
                continue;
            }
            let entry_name = entry
                .path()
                .map(|p| basename(&p.to_string_lossy()))
                .unwrap_or_default();
            if limits.exceeded(total_uncompressed, size) {
                dropped.push(format!("oversize {entry_name}"));
                mapped.insert(entry_name, String::new());
                break;
            }
            let mut data = Vec::new();
            entry
                .take(limits.entry as u64 + 1)
                .read_to_end(&mut data)
                .map_err(|_| {
                    EngErr::Msg("image archive unreadable: tar entry read failed".into())
                })?;
            if limits.exceeded(total_uncompressed, data.len() as u64) {
                dropped.push(format!("oversize {entry_name}"));
                mapped.insert(entry_name, String::new());
                continue;
            }
            total_uncompressed += data.len();
            handle_entry(entry_name, &data, state, &mut mapped, &mut dropped);
        }
    }
    Ok((mapped, dropped))
}

fn is_note_img_tag(case_sensitive_source: &str, img_start: usize, match_end: usize) -> bool {
    if let Some(start) = case_sensitive_source[..img_start].rfind("<img") {
        let end = case_sensitive_source[match_end.min(case_sensitive_source.len())..]
            .find('>')
            .map(|i| match_end + i + 1)
            .unwrap_or(case_sensitive_source.len());
        let tag = &case_sensitive_source[start..end.min(case_sensitive_source.len())];
        return tag.contains("qqreader-footnote");
    }
    false
}

fn url_basename(url: &str) -> String {
    let clean = url.split('?').next().unwrap_or(url);
    clean.rsplit('/').next().unwrap_or(clean).to_string()
}

pub fn strip_blank_images(xhtml: &str) -> String {
    let tag_re = Regex::new(r"(?i)<img\b[^>]*>").unwrap();
    let src_re = Regex::new(r#"(?is)\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#).unwrap();
    let mut out = String::with_capacity(xhtml.len());
    let mut last = 0usize;
    for m in tag_re.find_iter(xhtml) {
        out.push_str(&xhtml[last..m.start()]);
        last = m.end();
        let tag = m.as_str();
        let lower = tag.to_ascii_lowercase();
        if lower.contains("qqreader-footnote") {
            out.push_str(tag);
            continue;
        }
        let src = src_re
            .captures(tag)
            .and_then(|c| c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)))
            .map(|m| m.as_str().trim())
            .unwrap_or("");
        if !src.is_empty() {
            out.push_str(tag);
        }
    }
    out.push_str(&xhtml[last..]);
    out
}

pub fn download_remote_images(
    xhtml: &str,
    http: &mut HttpClient,
    referer: &str,
    state: &mut ImageState,
    namespace: &str,
    web_base: &str,
) -> EResult<(String, HashMap<String, String>, Vec<String>)> {
    let mut mapping: HashMap<String, String> = HashMap::new();
    let mut url_to_href: HashMap<String, String> = HashMap::new();
    let mut dropped: Vec<String> = Vec::new();
    let mut reported_dead: HashSet<String> = HashSet::new();
    let re = Regex::new(r#"(?i)(\bsrc\s*=\s*)(?:"([^"]*)"|'([^']*)')"#).unwrap();
    let url_guard = |u: &str| is_allowed_asset_url(u, web_base);
    let mut result = String::with_capacity(xhtml.len());
    let mut last = 0usize;
    let mut errors: Option<EngErr> = None;

    for caps in re.captures_iter(xhtml) {
        let m = caps.get(0).unwrap();
        let prefix_m = caps.get(1).unwrap();
        let prefix = prefix_m.as_str();
        let (raw_content, content_group) = if let Some(g) = caps.get(2) {
            (g.as_str().to_string(), g)
        } else if let Some(g) = caps.get(3) {
            (g.as_str().to_string(), g)
        } else {
            continue;
        };
        let _ = content_group;
        let quote_pos = prefix_m.end();
        let quote = xhtml[quote_pos..].chars().next().unwrap_or('"');
        let original = m.as_str();
        let matched_start = m.start();

        result.push_str(&xhtml[last..matched_start]);
        last = m.end();
        let raw_url = raw_content.replace("&amp;", "&");
        let url = join_url(&format!("{web_base}/"), &raw_url);
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            result.push_str(original);
            continue;
        }
        let note_img = is_note_img_tag(xhtml, matched_start, m.end());
        if !url_guard(&url) {
            dropped.push(format!("blocked-url {url}"));
            logger::err(&format!("[IMAGE] refusing an untrusted image URL: {url}"));
            result.push_str(if note_img { "src=\"\"" } else { "" });
            continue;
        }

        if let Some(href) = url_to_href.get(&url).cloned() {
            if href.is_empty() {
                result.push_str(if note_img { "src=\"\"" } else { "" });
            } else {
                result.push_str(&format!("{prefix}{quote}{href}{quote}"));
            }
            continue;
        }
        if state.dead.contains(&url) {
            url_to_href.insert(url.clone(), String::new());
            if !reported_dead.contains(&url) {
                reported_dead.insert(url.clone());
                dropped.push(format!("cached-dead {url}"));
            }
            result.push_str(if note_img { "src=\"\"" } else { "" });
            continue;
        }
        let resp = match http.get_guarded_limited(
            &url,
            &[("Referer".into(), referer.to_string())],
            45,
            true,
            &url_guard,
            IMAGE_LIMIT,
        ) {
            Ok(r) => r,
            Err(EngErr::TooLarge(_)) => {
                dropped.push(format!("oversize {url}"));
                logger::err(&format!(
                    "[IMAGE] image exceeds the size cap and was skipped: {url}"
                ));
                url_to_href.insert(url.clone(), String::new());
                result.push_str(if note_img { "src=\"\"" } else { "" });
                continue;
            }
            Err(e) if e.to_string().starts_with("blocked unsafe URL:") => {
                dropped.push(format!("blocked-url {url}"));
                logger::err(&format!(
                    "[IMAGE] refusing an untrusted image redirect: {url}"
                ));
                url_to_href.insert(url.clone(), String::new());
                result.push_str(if note_img { "src=\"\"" } else { "" });
                continue;
            }
            Err(e) => {
                errors = Some(e);
                break;
            }
        };
        if resp.status == 403 || resp.status == 404 || resp.status == 410 {
            dropped.push(format!("{} {url}", resp.status));
            reported_dead.insert(url.clone());
            state.dead.insert(url.clone());
            logger::err(&format!(
                "[IMAGE] dropping an unavailable image (HTTP {}): {url}",
                resp.status
            ));
            url_to_href.insert(url.clone(), String::new());
            result.push_str(if note_img { "src=\"\"" } else { "" });
            continue;
        }
        if !(200..300).contains(&resp.status) {
            errors = Some(crate::http_client::status_error(resp.status, &url, ""));
            break;
        }
        if resp.body.len() > IMAGE_LIMIT {
            dropped.push(format!("oversize {url}"));
            logger::err(&format!(
                "[IMAGE] image exceeds the size cap and was skipped: {url}"
            ));
            result.push_str(if note_img { "src=\"\"" } else { "" });
            continue;
        }
        let data = resp.body;
        let ext = match ext_with_dot(&data) {
            Some(e) => e,
            None => {
                dropped.push(format!("not-an-image {url}"));
                logger::err(&format!(
                    "[IMAGE] dropping a response that is not an image: {url}"
                ));
                result.push_str("");
                continue;
            }
        };
        let digest = sha256_hex(&data);
        if let Some(reused) = state.digests.get(&digest).cloned() {
            let href = format!("../images/{reused}");
            url_to_href.insert(url.clone(), href.clone());
            let base_key = url_basename(&url);
            mapping.entry(base_key).or_insert_with(|| href.clone());
            result.push_str(&format!("{prefix}{quote}{href}{quote}"));
            continue;
        }
        let filename = format!(
            "{}-remote-{}",
            safe_name(namespace),
            &sha256_hex(url.as_bytes())[..16]
        );
        let mut base = format!("{filename}{ext}");
        let mut suffix = 1usize;
        while state.used.contains(&base.to_lowercase()) {
            suffix += 1;
            base = format!("{filename}-{suffix}{ext}");
        }
        state.used.insert(base.to_lowercase());
        let final_path = state.root.join("images").join(&base);
        if let Some(parent) = final_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(e) = fs::write(&final_path, &data) {
            errors = Some(EngErr::Msg(format!("write image: {e}")));
            break;
        }
        state.digests.insert(digest, base.clone());
        let href = format!("../images/{base}");
        url_to_href.insert(url.clone(), href.clone());
        let base_key = url_basename(&url);
        mapping.entry(base_key).or_insert_with(|| href.clone());
        if quote == '"' {
            result.push_str(&format!("{prefix}\"{href}\""));
        } else {
            result.push_str(&format!("{prefix}'{href}'"));
        }
    }
    if let Some(e) = errors {
        return Err(e);
    }
    result.push_str(&xhtml[last..]);
    if !dropped.is_empty() {
        result = strip_blank_images(&result);
    }
    Ok((result, mapping, dropped))
}

pub(crate) fn encode_attr_value(value: &str) -> String {
    let decoded = crate::appendix::html_unescape(value);
    let mut out = String::with_capacity(decoded.len());
    for ch in decoded.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push_str("&#9;"),
            '\r' => out.push_str("&#13;"),
            c if c.is_ascii() => out.push(c),
            c => out.push_str(&format!("&#x{:X};", c as u32)),
        }
    }
    out
}

fn encode_text_norm(value: &str) -> String {
    let decoded = crate::appendix::html_unescape(value);
    let mut out = String::with_capacity(decoded.len());
    for ch in decoded.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

/// Reproduce lxml's HTML-parse + XML-serialize behavior used by
/// weread_desktop.rewrite_images: leading whitespace dropped, tag/attr names
/// lowercased, double-quoted attrs, non-ASCII attr chars as &#xHEX;, void tags
/// self-closed, text & < > escaped.
pub fn normalize_like_lxml(fragment: &str) -> String {
    // XML 1.0 只允许 TAB/LF/CR 与 >= 0x20 的字符；上游正文偶发混入 0x02/0x0C 等
    // 控制字符，会让整章 XHTML 解析失败，先剔除再规范化。
    let s: String = fragment
        .trim_start_matches(|c: char| c.is_whitespace())
        .chars()
        .filter(|c| {
            *c == '\t'
                || *c == '\n'
                || *c == '\r'
                || (*c >= ' ' && *c != '\u{FFFE}' && *c != '\u{FFFF}')
        })
        .collect();
    let _bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < s.len() {
        let rest = &s[i..];
        if rest.starts_with("<!--") {
            if let Some(end) = rest.find("-->") {
                out.push_str(&rest[..end + 3]);
                i += end + 3;
            } else {
                out.push_str(rest);
                break;
            }
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            if let Some(end) = rest.find('>') {
                out.push_str(&rest[..end + 1]);
                i += end + 1;
            } else {
                out.push_str(rest);
                break;
            }
            continue;
        }
        if rest.starts_with("</") {
            if let Some(end) = rest.find('>') {
                let name = rest[2..end].trim().to_ascii_lowercase();
                out.push_str(&format!("</{}>", name));
                i += end + 1;
            } else {
                out.push_str(rest);
                break;
            }
            continue;
        }
        if rest.starts_with('<') {
            let sb = rest.as_bytes();
            let mut j = 1usize;
            let mut quote = 0u8;
            while j < sb.len() {
                let b = sb[j];
                if quote != 0 {
                    if b == quote {
                        quote = 0;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = b;
                } else if b == b'>' {
                    break;
                }
                j += 1;
            }
            if j >= sb.len() {
                out.push_str(rest);
                break;
            }
            let inner = &rest[1..j];
            let mut body = inner.trim_end();
            let mut self_closing = false;
            if body.ends_with('/') {
                self_closing = true;
                body = body[..body.len() - 1].trim_end();
            }
            let name_end = body.find(|c: char| c.is_whitespace()).unwrap_or(body.len());
            let name = body[..name_end].to_ascii_lowercase();
            if name.is_empty() {
                out.push_str(&rest[..j + 1]);
                i += j + 1;
                continue;
            }
            let mut attrs: Vec<(String, String)> = Vec::new();
            let bb = body.as_bytes();
            let mut k = name_end;
            while k < body.len() {
                while k < bb.len() && bb[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k >= bb.len() {
                    break;
                }
                let start = k;
                while k < bb.len() && !bb[k].is_ascii_whitespace() && bb[k] != b'=' {
                    k += 1;
                }
                let aname = body[start..k].to_ascii_lowercase();
                while k < bb.len() && bb[k].is_ascii_whitespace() {
                    k += 1;
                }
                let mut aval = String::new();
                if k < bb.len() && bb[k] == b'=' {
                    k += 1;
                    while k < bb.len() && bb[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if k < bb.len() && (bb[k] == b'"' || bb[k] == b'\'') {
                        let q = bb[k];
                        k += 1;
                        let vs = k;
                        while k < bb.len() && bb[k] != q {
                            k += 1;
                        }
                        aval = body[vs..k].to_string();
                        if k < bb.len() {
                            k += 1;
                        }
                    } else {
                        let vs = k;
                        while k < bb.len() && !bb[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        aval = body[vs..k].to_string();
                    }
                }
                let valid_attr = !aname.is_empty()
                    && aname.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.')
                    });
                if valid_attr {
                    // WeRead occasionally returns duplicate attributes on <img> tags
                    // (e.g. data-w/data-ratio/data-w-new repeated twice). XML/XHTML
                    // readers reject duplicate attributes, so keep only the last value.
                    if let Some(existing) = attrs.iter_mut().find(|(k, _)| *k == aname) {
                        existing.1 = aval;
                    } else {
                        attrs.push((aname, aval));
                    }
                }
                if k == start {
                    k += 1;
                }
            }
            let void = matches!(
                name.as_str(),
                "area"
                    | "base"
                    | "br"
                    | "col"
                    | "embed"
                    | "hr"
                    | "img"
                    | "input"
                    | "link"
                    | "meta"
                    | "param"
                    | "source"
                    | "track"
                    | "wbr"
            );
            out.push('<');
            out.push_str(&name);
            for (an, av) in attrs {
                out.push(' ');
                out.push_str(&an);
                out.push_str("=\"");
                out.push_str(&encode_attr_value(&av));
                out.push('"');
            }
            if self_closing || void {
                out.push_str("/>");
                i += j + 1;
            } else {
                // lxml serializes an immediately-closed empty element as self-closing.
                let after = &rest[j + 1..];
                let mut closed_at: Option<usize> = None;
                if after.starts_with("</") {
                    let ab = after.as_bytes();
                    let mut m = 2usize;
                    while m < ab.len() && !ab[m].is_ascii_whitespace() && ab[m] != b'>' {
                        m += 1;
                    }
                    let cname = &after[2..m];
                    while m < ab.len() && ab[m].is_ascii_whitespace() {
                        m += 1;
                    }
                    if cname.eq_ignore_ascii_case(&name) && m < ab.len() && ab[m] == b'>' {
                        closed_at = Some(m + 1);
                    }
                }
                if let Some(close_len) = closed_at {
                    out.push_str("/>");
                    i += j + 1 + close_len;
                } else {
                    out.push('>');
                    i += j + 1;
                }
            }
            continue;
        }
        let end = rest.find('<').unwrap_or(rest.len());
        out.push_str(&encode_text_norm(&rest[..end]));
        i += end;
    }
    out
}

pub fn rewrite_images(xhtml: &str, mapping: &HashMap<String, String>) -> String {
    let mut out = xhtml.to_string();
    if !mapping.is_empty() {
        let tag_re = Regex::new(r"(?i)<img\b[^>]*>").unwrap();
        let src_re = Regex::new(r#"(?i)(\bsrc\s*=\s*)(["'])([^"']*)(["'])"#).unwrap();
        let mut rewritten = String::with_capacity(xhtml.len());
        let mut last = 0usize;
        for m in tag_re.find_iter(xhtml) {
            rewritten.push_str(&xhtml[last..m.start()]);
            last = m.end();
            let tag = m.as_str();
            if let Some(c) = src_re.captures(tag) {
                let prefix = c.get(1).unwrap().as_str();
                let q1 = c.get(2).unwrap().as_str();
                let content = c.get(3).unwrap().as_str();
                let q2 = c.get(4).unwrap().as_str();
                let base = url_basename(content);
                if q1 == q2 && mapping.contains_key(&base) {
                    let new_src = &mapping[&base];
                    let whole = c.get(0).unwrap();
                    let new_tag = format!(
                        "{}{}{}{}{q2}{}",
                        &tag[..whole.start()],
                        prefix,
                        q1,
                        new_src,
                        &tag[whole.end()..]
                    );
                    rewritten.push_str(&new_tag);
                    continue;
                }
            }
            rewritten.push_str(tag);
        }
        rewritten.push_str(&xhtml[last..]);
        out = rewritten;
    }
    normalize_like_lxml(&out)
}

fn img_src_attr(tag: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut i = 1usize;
    while i < bytes.len() {
        while i < bytes.len()
            && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/' || bytes[i] == b'>')
        {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let ns = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &tag[ns..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                val = tag[vs..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                val = tag[vs..i].to_string();
            }
        }
        if name.eq_ignore_ascii_case("src") {
            return Some(val);
        }
    }
    None
}

fn img_tag_ranges(xhtml: &str) -> Vec<(usize, usize)> {
    // Quote-aware tag boundary scan: regex [^>]* truncates on '>' inside attributes.
    let b = xhtml.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0usize;
    while i + 4 <= b.len() {
        let is_open = b[i] == b'<'
            && b[i + 1].eq_ignore_ascii_case(&b'i')
            && b[i + 2].eq_ignore_ascii_case(&b'm')
            && b[i + 3].eq_ignore_ascii_case(&b'g')
            && (i + 4 == b.len()
                || b[i + 4].is_ascii_whitespace()
                || b[i + 4] == b'/'
                || b[i + 4] == b'>');
        if !is_open {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i + 4;
        let mut quote = 0u8;
        let mut closed = false;
        while j < b.len() {
            let c = b[j];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'>' {
                j += 1;
                closed = true;
                break;
            }
            j += 1;
        }
        if closed {
            ranges.push((start, j));
            i = j;
        } else {
            ranges.push((start, b.len()));
            break;
        }
    }
    ranges
}

pub fn drop_unresolved_images(xhtml: &str, mapping: &HashMap<String, String>) -> (String, usize) {
    let mut out = String::with_capacity(xhtml.len());
    let mut last = 0usize;
    let mut removed = 0usize;
    for (start, end) in img_tag_ranges(xhtml) {
        if start < last || end <= start || end > xhtml.len() {
            continue;
        }
        out.push_str(&xhtml[last..start]);
        last = end;
        let tag = &xhtml[start..end];
        let raw_src = match img_src_attr(tag) {
            Some(s) => s.trim().to_string(),
            None => {
                removed += 1;
                continue;
            }
        };
        if raw_src.is_empty() {
            removed += 1;
            continue;
        }
        let lower = raw_src.to_ascii_lowercase();
        let protocol_relative = raw_src.starts_with("//");
        let remote =
            lower.starts_with("http://") || lower.starts_with("https://") || protocol_relative;
        let allowed_remote = if protocol_relative {
            crate::http_client::is_allowed_asset_url(
                &format!("https:{raw_src}"),
                "https://weread.qq.com",
            )
        } else {
            crate::http_client::is_allowed_asset_url(&raw_src, "https://weread.qq.com")
        };
        if remote && allowed_remote {
            out.push_str(tag);
            continue;
        }
        if remote {
            removed += 1;
            continue;
        }
        let base = url_basename(&raw_src);
        if mapping.contains_key(&base) {
            out.push_str(tag);
            continue;
        }
        removed += 1;
    }
    out.push_str(&xhtml[last..]);
    (out, removed)
}

pub fn hd_cover_url(url: &str) -> String {
    let (head, rest) = match url.find('?') {
        Some(i) => (&url[..i], &url[i..]),
        None => (url, ""),
    };
    let re = Regex::new(r"/(?:s_|t\d+_)([^/]+)$").unwrap();
    let replaced = re.replace(head, "/t9_$1");
    format!("{replaced}{rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_urls_are_restricted_to_weread_hosts() {
        let base = "https://weread.qq.com";
        assert!(is_allowed_asset_url(
            "https://weread.qq.com/Images/a.png",
            base
        ));
        assert!(is_allowed_asset_url(
            "https://cdn.weread.qq.com/Images/a.png",
            base
        ));
        assert!(is_allowed_asset_url(
            "https://wfqqreader-1.image.myqcloud.com/a.png",
            base
        ));
        assert!(!is_allowed_asset_url(
            "http://cdn.weread.qq.com/a.png",
            base
        ));
        assert!(!is_allowed_asset_url("https://127.0.0.1/a.png", base));
        assert!(!is_allowed_asset_url("https://evil.example/a.png", base));
        assert!(!is_allowed_asset_url(
            "https://weread.qq.com.evil.example/a.png",
            base
        ));
    }

    #[test]
    fn basename_strips_traversal() {
        assert_eq!(basename("../../evil.png"), "evil.png");
        assert_eq!(basename("..\\..\\evil.png"), "evil.png");
        assert_eq!(basename("/abs/path/img.jpg"), "img.jpg");
        assert_eq!(basename("folder/sub/img.png"), "img.png");
    }
}

#[cfg(test)]
mod archive_tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    use tar::{EntryType, Header};

    fn header(path: &str, kind: EntryType, size: usize) -> Header {
        let mut h = Header::new_gnu();
        h.set_path(path).unwrap();
        h.set_entry_type(kind);
        h.set_size(size as u64);
        h.set_cksum();
        h
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut out = GzEncoder::new(Vec::new(), Compression::fast());
        out.write_all(data).unwrap();
        out.finish().unwrap()
    }

    #[test]
    fn strip_blank_images_removes_imgs_without_a_usable_src() {
        let html = "<p><img alt=\"dropped\"/><img src=\"\"/><img src=\"../images/a.png\"/><img class=\"qqreader-footnote\" alt=\"注\"/></p>";
        let out = strip_blank_images(html);
        assert!(!out.contains("dropped"));
        assert!(!out.contains("src=\"\""));
        assert!(out.contains("src=\"../images/a.png\""));
        assert!(out.contains("qqreader-footnote"));
    }

    fn extract(data: &[u8]) -> EResult<(HashMap<String, String>, Vec<String>)> {
        extract_with(data, ARCHIVE_LIMITS)
    }

    fn extract_with(
        data: &[u8],
        limits: ArchiveLimits,
    ) -> EResult<(HashMap<String, String>, Vec<String>)> {
        let root = crate::util::unique_temp_sibling(&std::env::temp_dir().join("archive-test"));
        fs::create_dir(&root).unwrap();
        let mut state = ImageState::new(&root, &root.join("dead.json"));
        let result = extract_archive(data, "77", &mut state, limits);
        fs::remove_dir_all(root).unwrap();
        result
    }

    #[test]
    fn both_tar_formats_map_images_and_deduplicate_bytes() {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, data) in [
            ("a/pic.gif", b"GIF89a-one".as_slice()),
            ("b/copy.gif", b"GIF89a-one"),
            ("c/pic.gif", b"GIF89a-two"),
            ("not-an-image.gif", b"plain text"),
        ] {
            tar.append(&header(name, EntryType::Regular, data.len()), data)
                .unwrap();
        }
        let tar = tar.into_inner().unwrap();
        for body in [&tar, &gzip(&tar)] {
            let (mapped, dropped) = extract(body).unwrap();
            assert!(dropped.is_empty());
            assert_eq!(mapped["copy.gif"], "../images/77-pic.gif");
            assert_eq!(mapped["pic.gif"], "../images/77-pic-2.gif");
            assert_eq!(mapped["77-pic.gif"], mapped["copy.gif"]);
            assert!(!mapped.contains_key("not-an-image.gif"));
        }
    }

    #[test]
    fn both_tar_formats_stop_at_oversized_headers_and_entry_limit() {
        for kind in [EntryType::Regular, EntryType::Directory] {
            let h = header("a/file", kind, ARCHIVE_ENTRY_LIMIT + 1);
            for data in [h.as_bytes().as_slice(), &gzip(h.as_bytes())] {
                let (mapped, dropped) = extract(data).unwrap();
                if kind.is_file() {
                    assert_eq!(mapped["file"], "");
                    assert_eq!(dropped, ["oversize file"]);
                } else {
                    assert!(mapped.is_empty());
                    assert_eq!(dropped, ["archive-nonfile-oversize"]);
                }
            }
        }
        let h = header("dir", EntryType::Directory, 0);
        let mut tar = tar::Builder::new(Vec::new());
        for _ in 1..ARCHIVE_MAX_ENTRIES {
            tar.append(&h, std::io::empty()).unwrap();
        }
        for name in ["last.gif", "excess.gif"] {
            tar.append(&header(name, EntryType::Regular, 6), b"GIF89a".as_slice())
                .unwrap();
        }
        let tar = tar.into_inner().unwrap();
        for data in [&tar, &gzip(&tar)] {
            let (mapped, dropped) = extract(data).unwrap();
            assert_eq!(mapped["last.gif"], "../images/77-last.gif");
            assert!(!mapped.contains_key("excess.gif"));
            assert_eq!(dropped, ["archive-entry-limit"]);
        }
    }

    #[test]
    fn broken_tar_fails_even_after_a_valid_image() {
        let mut tar = header("ok.gif", EntryType::Regular, 6).as_bytes().to_vec();
        tar.extend_from_slice(b"GIF89a");
        tar.resize(1024, 0);
        tar.extend_from_slice(header("missing.gif", EntryType::Regular, 24).as_bytes());
        tar.extend_from_slice(b"short");
        for data in [&tar, &gzip(&tar)] {
            // tar may detect the short payload only when advancing to the next header.
            let err = extract(data).unwrap_err();
            assert!(err.to_string().starts_with("image archive unreadable:"));
            // Allow the first header and part of the payload, then fail inside read_to_end.
            let limits = ArchiveLimits {
                total: 32,
                tar_overhead: 512 - 32 + 4,
                ..ARCHIVE_LIMITS
            };
            assert_eq!(
                extract_with(data, limits).unwrap_err().to_string(),
                "image archive unreadable: tar entry read failed"
            );
        }
        for data in [b"bad tar".as_slice(), b"\x1f\x8bbad gzip"] {
            assert!(extract(data)
                .unwrap_err()
                .to_string()
                .starts_with("image archive unreadable:"));
        }
    }

    #[test]
    fn tar_counts_skipped_data_and_bounds_the_decoded_stream() {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, kind) in [
            ("other", EntryType::Symlink),
            ("one.gif", EntryType::Regular),
            ("two.gif", EntryType::Regular),
        ] {
            tar.append(&header(name, kind, 6), b"GIF89a".as_slice())
                .unwrap();
        }
        let tar = tar.into_inner().unwrap();
        for body in [&tar, &gzip(&tar)] {
            let limits = ArchiveLimits {
                entry: 6,
                total: 12,
                ..ARCHIVE_LIMITS
            };
            let (mapped, dropped) = extract_with(body, limits).unwrap();
            assert_eq!(mapped["one.gif"], "../images/77-one.gif");
            assert_eq!(mapped["two.gif"], "");
            assert_eq!(dropped, ["oversize two.gif"]);
            let tight = ArchiveLimits {
                tar_overhead: 500,
                ..limits
            };
            let err = extract_with(body, tight).unwrap_err();
            assert!(
                err.to_string()
                    .contains("archive decompression exceeds limit"),
                "{err}"
            );
        }
    }

    #[test]
    fn zip_skips_oversize_and_damaged_entries_and_keeps_later_images() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in [
            ("big.gif", "GIF89a-long"),
            ("broken.gif", "GIF89a-bad"),
            ("good.gif", "GIF89a-img"),
            ("over-total.gif", "GIF89a-end"),
            ("small.gif", "GIF87a"),
            ("excess.gif", "GIF89a"),
        ] {
            zip.start_file(name, stored).unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        let mut data = zip.finish().unwrap().into_inner();
        let bad = data.windows(10).position(|v| v == b"GIF89a-bad").unwrap();
        data[bad + 9] ^= 1;
        let limits = ArchiveLimits {
            entry: 10,
            total: 16,
            entries: 5,
            ..ARCHIVE_LIMITS
        };
        let (mapped, dropped) = extract_with(&data, limits).unwrap();
        assert_eq!(mapped["big.gif"], "");
        assert!(!mapped.contains_key("broken.gif"));
        assert_eq!(mapped["good.gif"], "../images/77-good.gif");
        assert_eq!(mapped["over-total.gif"], "");
        assert_eq!(mapped["small.gif"], "../images/77-small.gif");
        assert!(!mapped.contains_key("excess.gif"));
        assert_eq!(
            dropped,
            [
                "oversize big.gif",
                "oversize over-total.gif",
                "archive-entry-limit"
            ]
        );
    }
}
