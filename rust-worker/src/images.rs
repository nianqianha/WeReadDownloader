// Image pipeline: archive extraction (zip/tar), remote images, content-hash
// dedupe, dead-URL cache, and src rewriting. Mirrors weread_desktop.py.
use crate::appendix::{image_extension, sha256_hex};
use crate::error::{EResult, EngErr};
use crate::http_client::HttpClient;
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
    let uid = crate::util::clean_field(chapter.get("chapterUid"));
    let incoming = state.root.join("incoming");
    let _ = fs::create_dir_all(&incoming);
    let resp = http.get(
        &tar_url,
        &[("Referer".into(), referer.to_string())],
        90,
        true,
    )?;
    if (400..500).contains(&resp.status) {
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
        return Err(EngErr::Msg("chapter image archive exceeds 128 MiB".into()));
    }
    let body = resp.body;
    let mut mapped: HashMap<String, String> = HashMap::new();
    let mut dropped: Vec<String> = Vec::new();

    let handle_entry = |entry_name: String,
                        data: &[u8],
                        state: &mut ImageState,
                        mapped: &mut HashMap<String, String>,
                        dropped: &mut Vec<String>| {
        if data.len() > ARCHIVE_ENTRY_LIMIT {
            dropped.push(format!("oversize {entry_name}"));
            mapped.insert(entry_name, String::new());
            return;
        }
        if ext_with_dot(data).is_none() {
            return;
        }
        match save_image_data(data, state, &entry_name, &uid) {
            Err(_len) => {
                dropped.push(format!("oversize {entry_name} (66.0 MiB)"));
                mapped.insert(entry_name, String::new());
            }
            Ok(Some(target)) => {
                mapped.insert(entry_name.clone(), format!("../images/{target}"));
                mapped.insert(target.clone(), format!("../images/{target}"));
            }
            Ok(None) => {}
        }
    };

    let mut zip_ok = false;
    if let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(&body[..])) {
        zip_ok = true;
        for i in 0..archive.len() {
            let size;
            let entry_name;
            let mut data = Vec::new();
            {
                let mut entry = match archive.by_index(i) {
                    Ok(e) => e,
                    Err(_) => continue,
                };
                if entry.is_dir() {
                    continue;
                }
                entry_name = basename(entry.name());
                size = entry.size();
                if size as usize > ARCHIVE_ENTRY_LIMIT {
                    dropped.push(format!("oversize {entry_name}"));
                    mapped.insert(entry_name, String::new());
                    continue;
                }
                let mut limited = (&mut entry).take((ARCHIVE_ENTRY_LIMIT as u64) + 1);
                if limited.read_to_end(&mut data).is_err() {
                    continue;
                }
            }
            if data.len() > ARCHIVE_ENTRY_LIMIT {
                dropped.push(format!("oversize {entry_name}"));
                mapped.insert(entry_name, String::new());
                continue;
            }
            handle_entry(entry_name, &data, state, &mut mapped, &mut dropped);
        }
    }
    if !zip_ok {
        let gz = body.len() >= 2 && body[0] == 0x1f && body[1] == 0x8b;
        let mut tar_err: Option<String> = None;
        if gz {
            let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(&body[..]));
            let mut archive = tar::Archive::new(decoder);
            if let Ok(entries) = archive.entries() {
                for entry in entries.flatten() {
                    let path = entry
                        .path()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if !entry.header().entry_type().is_file() {
                        continue;
                    }
                    let entry_name = basename(&path);
                    let size = entry.size();
                    let mut data = Vec::new();
                    let mut entry = entry;
                    if size as usize > ARCHIVE_ENTRY_LIMIT {
                        dropped.push(format!("oversize {entry_name}"));
                        mapped.insert(entry_name, String::new());
                        continue;
                    }
                    let mut limited = (&mut entry).take((ARCHIVE_ENTRY_LIMIT as u64) + 1);
                    if limited.read_to_end(&mut data).is_err() {
                        continue;
                    }
                    if data.len() > ARCHIVE_ENTRY_LIMIT {
                        dropped.push(format!("oversize {entry_name}"));
                        mapped.insert(entry_name, String::new());
                        continue;
                    }
                    handle_entry(entry_name, &data, state, &mut mapped, &mut dropped);
                }
            }
        } else {
            let mut archive = tar::Archive::new(std::io::Cursor::new(&body[..]));
            match archive.entries() {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let path = entry
                            .path()
                            .map(|p| p.to_string_lossy().to_string())
                            .unwrap_or_default();
                        if !entry.header().entry_type().is_file() {
                            continue;
                        }
                        let entry_name = basename(&path);
                        let size = entry.size();
                        let mut data = Vec::new();
                        let mut entry = entry;
                        if size as usize > ARCHIVE_ENTRY_LIMIT {
                            dropped.push(format!("oversize {entry_name}"));
                            mapped.insert(entry_name, String::new());
                            continue;
                        }
                        let mut limited = (&mut entry).take((ARCHIVE_ENTRY_LIMIT as u64) + 1);
                        if limited.read_to_end(&mut data).is_err() {
                            continue;
                        }
                        if data.len() > ARCHIVE_ENTRY_LIMIT {
                            dropped.push(format!("oversize {entry_name}"));
                            mapped.insert(entry_name, String::new());
                            continue;
                        }
                        handle_entry(entry_name, &data, state, &mut mapped, &mut dropped);
                    }
                }
                Err(e) => tar_err = Some(e.to_string()),
            }
        }
        if let Some(e) = tar_err {
            return Err(EngErr::Msg(format!("image archive unreadable: {e}")));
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
    let blank_re = Regex::new(r#"(?is)\bsrc\s*=\s*(?:""|'')"#).unwrap();
    let mut out = String::with_capacity(xhtml.len());
    let mut last = 0usize;
    for m in tag_re.find_iter(xhtml) {
        out.push_str(&xhtml[last..m.start()]);
        last = m.end();
        let tag = m.as_str();
        let lower = tag.to_ascii_lowercase();
        if !lower.contains("qqreader-footnote") && blank_re.is_match(tag) {
            continue;
        }
        out.push_str(tag);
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
        let resp = match http.get(&url, &[("Referer".into(), referer.to_string())], 45, true) {
            Ok(r) => r,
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
            mapping.insert(url_basename(&url), href.clone());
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
        mapping.insert(url_basename(&url), href.clone());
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

fn encode_attr_value(value: &str) -> String {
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
    let s = fragment.trim_start_matches(|c: char| c.is_whitespace());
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
                if !aname.is_empty() {
                    attrs.push((aname, aval));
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

pub fn drop_unresolved_images(xhtml: &str, mapping: &HashMap<String, String>) -> (String, usize) {
    let tag_re = Regex::new(r"(?i)<img\b[^>]*>").unwrap();
    let src_re = Regex::new(r#"(?i)\bsrc\s*=\s*["']([^"']*)["']"#).unwrap();
    let mut out = String::with_capacity(xhtml.len());
    let mut last = 0usize;
    let mut removed = 0usize;
    for m in tag_re.find_iter(xhtml) {
        out.push_str(&xhtml[last..m.start()]);
        last = m.end();
        let tag = m.as_str();
        let src = src_re
            .captures(tag)
            .map(|c| c.get(1).unwrap().as_str().to_string())
            .unwrap_or_default();
        if src.is_empty() || src.starts_with("http://") || src.starts_with("https://") {
            out.push_str(tag);
            continue;
        }
        let base = url_basename(&src);
        if mapping.contains_key(&base) {
            out.push_str(tag);
            continue;
        }
        removed += 1;
        // drop tag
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
    fn basename_strips_traversal() {
        assert_eq!(basename("../../evil.png"), "evil.png");
        assert_eq!(basename("..\\..\\evil.png"), "evil.png");
        assert_eq!(basename("/abs/path/img.jpg"), "img.jpg");
        assert_eq!(basename("folder/sub/img.png"), "img.png");
    }
}
