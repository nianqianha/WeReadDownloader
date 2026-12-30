// Stage 2 spike: repackage an existing .work checkpoint into an EPUB from Rust.
// Mirrors weread_desktop.write_epub + unified_appendix.build_appendix (lxml load).
//
// Usage: repack <work_dir> <export_dir> <out_dir>
// Writes out_dir/appendix/*.xhtml, out_dir/bodies/chapter-<uid>.body,
//        out_dir/manifest_extra.json, out_dir/repack.epub

use regex::{bytes::Regex as BytesRegex, Regex};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const APPENDIX_TITLE: &str = "注释和想法";
pub const MAX_NOTES_PER_PART: usize = 3000;

// ---------------------------------------------------------------------------
// small helpers
// ---------------------------------------------------------------------------

pub fn xml_escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if !xml_safe_char(ch) {
            continue;
        }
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

pub fn xml_escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if !xml_safe_char(ch) {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push_str("&#9;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

pub fn epub_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if xml_safe_char(c) => out.push(c),
            _ => {}
        }
    }
    out
}

/// Normalize upstream book metadata (length + XML-invalid controls) before serialization.
fn clean_metadata_text(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| xml_safe_char(*c))
        .take(max_chars)
        .collect();
    if cleaned.trim().is_empty() {
        "Unknown".to_string()
    } else {
        cleaned
    }
}

/// Python html.unescape subset: numeric references + the common named refs.
fn xml_safe_char(c: char) -> bool {
    c == '\t' || c == '\n' || c == '\r' || (c >= ' ' && c != '\u{7f}')
}

pub fn html_unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            // Look ahead at most 32 bytes for ';': scanning the whole remaining
            // tail for every '&' made unterminated runs quadratic.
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

fn safe_id_fragment(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if cleaned.is_empty() {
        "x".to_string()
    } else {
        cleaned
    }
}

fn valid_epub_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

pub fn str_of(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// Python Path.read_text() 的通用换行：\r\n 与裸 \r 都归一成 \n。
pub fn read_text_py(path: &Path) -> std::io::Result<String> {
    fs::read_to_string(path).map(|s| s.replace("\r\n", "\n").replace('\r', "\n"))
}

/// Python Path.write_text() 在新文本上的行为：Windows 写盘把 \n 翻成 \r\n
/// （生产 atomic_text 同此语义；Linux 下保持 \n）。
pub fn write_text_py(path: &Path, text: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    let text = text.replace('\n', "\r\n");
    fs::write(path, text)
}

pub fn field<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.get(key).unwrap_or(&Value::Null)
}

// ---------------------------------------------------------------------------
// reviews.jsonl model (mirrors unified_appendix.load_reviews)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ThoughtItem {
    pub author: String,
    pub content: String,
    pub likes: i64,
}

#[derive(Clone, Debug)]
pub struct ThoughtEntry {
    pub chapter_uid: String,
    pub range_key: String,
    pub quote: String,
    pub items: Vec<ThoughtItem>,
}

pub type ReviewMap = HashMap<String, Vec<ThoughtEntry>>;

pub fn parse_likes(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

pub fn load_reviews(path: &Path) -> Result<ReviewMap, Box<dyn std::error::Error>> {
    let text = fs::read_to_string(path)?;
    let mut rows: ReviewMap = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row: Value = serde_json::from_str(line)?;
        let uid = {
            let a = str_of(field(&row, "chapter_uid"));
            if !a.is_empty() {
                a
            } else {
                str_of(field(&row, "chapterUid"))
            }
        };
        if uid.is_empty() {
            continue;
        }
        let bucket = rows.entry(uid.clone()).or_default();
        if let Some(reviews) = row.get("reviews").and_then(|r| r.as_array()) {
            for rv in reviews {
                let range_key = str_of(field(rv, "range"));
                if range_key.is_empty() {
                    continue;
                }
                let mut items: Vec<ThoughtItem> = Vec::new();
                if let Some(pages) = rv.get("pageReviews").and_then(|p| p.as_array()) {
                    for pr in pages {
                        let review = field(pr, "review");
                        let author_v = field(review, "author");
                        let author = {
                            let nick = str_of(field(author_v, "nick"));
                            if !nick.is_empty() {
                                nick
                            } else {
                                let name = str_of(field(author_v, "name"));
                                if !name.is_empty() {
                                    name
                                } else {
                                    "匿名".to_string()
                                }
                            }
                        };
                        let content = str_of(field(review, "content")).trim().to_string();
                        if content.is_empty() {
                            continue;
                        }
                        items.push(ThoughtItem {
                            author,
                            content,
                            likes: parse_likes(field(pr, "likesCount")),
                        });
                    }
                }
                if items.is_empty() {
                    continue;
                }
                let raw_quote = {
                    let a = str_of(field(rv, "abstract"));
                    if !a.is_empty() {
                        a
                    } else {
                        str_of(field(rv, "contextAbstract"))
                    }
                };
                let mut quote = raw_quote.trim().to_string();
                if quote.is_empty() {
                    if let Some(pages) = rv.get("pageReviews").and_then(|p| p.as_array()) {
                        for page in pages {
                            let rb = field(page, "review");
                            let a = str_of(field(rb, "abstract"));
                            let raw = if !a.is_empty() {
                                a
                            } else {
                                str_of(field(rb, "markText"))
                            };
                            let q = raw.trim().to_string();
                            if !q.is_empty() {
                                quote = q;
                                break;
                            }
                        }
                    }
                }
                if let Some(existing) = bucket.iter_mut().find(|e| e.range_key == range_key) {
                    existing.items.extend(items);
                    if !quote.is_empty() && existing.quote.is_empty() {
                        existing.quote = quote;
                    }
                    existing.items.sort_by_key(|e| std::cmp::Reverse(e.likes));
                } else {
                    let mut entry = ThoughtEntry {
                        chapter_uid: uid.clone(),
                        range_key: range_key.clone(),
                        quote,
                        items,
                    };
                    entry.items.sort_by_key(|e| std::cmp::Reverse(e.likes));
                    bucket.push(entry);
                }
            }
        }
    }
    Ok(rows)
}

// ---------------------------------------------------------------------------
// body rewrites (mirror unified_appendix.rewrite_notes / rewrite_badges)
// ---------------------------------------------------------------------------

pub fn footnote_img_re() -> Regex {
    Regex::new(r#"(?i)<img\b[^>]*>"#).unwrap()
}
pub fn footnote_class_re() -> Regex {
    Regex::new(r#"(?i)\bclass="[^"]*\bqqreader-footnote\b[^"]*""#).unwrap()
}
pub fn alt_re() -> Regex {
    Regex::new(r#"(?i)\balt="([^"]*)""#).unwrap()
}
pub fn title_re() -> Regex {
    Regex::new(r#"(?i)\btitle="([^"]*)""#).unwrap()
}
pub fn thought_count_re() -> Regex {
    Regex::new(r#"<span class="wr-thought-count">[^<]*</span>"#).unwrap()
}
pub fn anchor_re() -> Regex {
    Regex::new(r#"(?s)<a\b[^>]*>.*?</a>"#).unwrap()
}
pub fn thought_link_class_re() -> Regex {
    Regex::new(r#"\bclass="[^"]*\bwr-thought-link\b[^"]*""#).unwrap()
}
pub fn thought_href_re() -> Regex {
    Regex::new(r##"\bhref="#wrthought-\d+-(\d+)-(\d+-\d+)""##).unwrap()
}
pub fn underline_span_re() -> Regex {
    Regex::new(r#"(?s)<span class="wr-underline">(.*?)</span>"#).unwrap()
}
pub fn tag_re() -> Regex {
    Regex::new(r#"<[^>]+>"#).unwrap()
}

pub fn rewrite_notes(
    xhtml: &str,
    chapter_uid: &str,
    notes_file: &str,
) -> (String, Vec<(String, String, String)>) {
    let chapter_uid = safe_id_fragment(chapter_uid);
    let notes_file = xml_escape_attr(notes_file);
    let img_re = footnote_img_re();
    let class_re = footnote_class_re();
    let alt = alt_re();
    let title = title_re();
    let mut notes: Vec<(String, String, String)> = Vec::new();
    let mut out = String::with_capacity(xhtml.len());
    let mut last = 0usize;
    for m in img_re.find_iter(xhtml) {
        let tag = m.as_str();
        if !class_re.is_match(tag) {
            continue;
        }
        out.push_str(&xhtml[last..m.start()]);
        let raw = alt
            .captures(tag)
            .map(|c| c[1].to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| title.captures(tag).map(|c| c[1].to_string()))
            .unwrap_or_default();
        let text = html_unescape(&raw)
            .replace(['\r', '\n'], " ")
            .trim()
            .to_string();
        if text.is_empty() {
            // 空角标：整段删掉，不留死图
            last = m.end();
            continue;
        }
        let n = notes.len() + 1;
        let target = format!("note-{}-{}", chapter_uid, n);
        let badge = format!("notebadge-{}-{}", chapter_uid, n);
        notes.push((target.clone(), badge.clone(), text));
        out.push_str(&format!(
            "<a class=\"wr-fn-mark\" epub:type=\"noteref\" role=\"doc-noteref\" href=\"{}#{}\" id=\"{}\"><img src=\"../images/note-badge.png\" alt=\"注\"/></a>",
            notes_file, target, badge));
        last = m.end();
    }
    out.push_str(&xhtml[last..]);
    (out, notes)
}

#[allow(clippy::ptr_arg)]
pub fn rewrite_badges(
    xhtml: &str,
    chapter_uid: &str,
    known: &mut Vec<ThoughtEntry>,
    thoughts_file: &str,
) -> (String, HashSet<String>, Vec<String>) {
    let anchor = anchor_re();
    let class_re = thought_link_class_re();
    let href_re = thought_href_re();
    let count_re = thought_count_re();
    let ul_re = underline_span_re();
    let tag = tag_re();
    let expected_uid = safe_id_fragment(chapter_uid);
    let thoughts_file = xml_escape_attr(thoughts_file);
    let mut placed: HashSet<String> = HashSet::new();
    let source_id = Regex::new(r#"\s+id="(wrthought-[^"]+)""#).unwrap();
    let mut seen_ids = HashSet::new();
    let mut missing: Vec<String> = Vec::new();
    let mut out = String::with_capacity(xhtml.len());
    let mut last = 0usize;
    for m in anchor.find_iter(xhtml) {
        let full = m.as_str();
        let gt = match full.find('>') {
            Some(i) => i,
            None => continue,
        };
        let start_tag = &full[..gt];
        if !class_re.is_match(start_tag) {
            continue;
        }
        let caps = match href_re.captures(start_tag) {
            Some(c) => c,
            None => continue,
        };
        let uid = caps[1].to_string();
        let range_key = caps[2].to_string();
        out.push_str(&xhtml[last..m.start()]);
        last = m.end();
        let safe_uid = safe_id_fragment(&uid);
        if safe_uid != expected_uid {
            out.push_str(full);
            continue;
        }
        let idx = known.iter().position(|e| e.range_key == range_key);
        let idx = match idx {
            Some(i) => i,
            None => {
                missing.push(range_key.clone());
                out.push_str(full);
                continue;
            }
        };
        let mut anchor_clean = count_re.replace_all(full, "").into_owned();
        // One underline may span multiple fragments. Preserve their text and
        // distinct source anchors, but give each range just one return target.
        if let Some(caps) = source_id.captures(start_tag) {
            if !seen_ids.insert(caps[1].to_owned()) {
                anchor_clean.replace_range(caps.get(0).unwrap().range(), "");
            }
        }
        if known[idx].quote.is_empty() {
            if let Some(uc) = ul_re.captures(&anchor_clean) {
                let stripped = tag.replace_all(&uc[1], "").trim().to_string();
                known[idx].quote = stripped;
            }
        }
        out.push_str(&anchor_clean);
        if !placed.insert(range_key.clone()) {
            continue;
        }
        let n = known[idx].items.len().max(1);
        let badge = format!(
            "<span class=\"wr-fn-ref\"><a epub:type=\"noteref\" role=\"doc-noteref\" href=\"{}#wrfn-{}-{}\" id=\"wrbadge-{}-{}\">[{}]</a></span>",
            thoughts_file, safe_uid, range_key, safe_uid, range_key, n);
        out.push_str(&badge);
    }
    out.push_str(&xhtml[last..]);
    let rewritten = count_re.replace_all(&out, "").into_owned();
    (rewritten, placed, missing)
}

// ---------------------------------------------------------------------------
// appendix assembly (mirrors unified_appendix.build_appendix / builders)
// ---------------------------------------------------------------------------

pub struct Section {
    title: String,
    ch_file: String,
    notes: Vec<(String, String, String)>,
    entries: Vec<ThoughtEntry>,
}

pub fn shell(title: &str, heading: &str, intro: Option<&str>, elems: &[String]) -> Vec<u8> {
    let mut s = String::new();
    s.push_str("<?xml version='1.0' encoding='utf-8'?>\n");
    s.push_str("<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><head><title>");
    s.push_str(&xml_escape_text(title));
    s.push_str("</title><link rel=\"stylesheet\" href=\"../style.css\" type=\"text/css\"/></head><body><h1 class=\"wr-ap-h1\">");
    s.push_str(&xml_escape_text(heading));
    s.push_str("</h1>");
    if let Some(i) = intro {
        s.push_str("<p>");
        s.push_str(&xml_escape_text(i));
        s.push_str("</p>");
    }
    for e in elems {
        s.push_str(e);
    }
    s.push_str("</body></html>");
    s.into_bytes()
}

pub fn note_aside(target: &str, badge: &str, text: &str, chapter_file: &str) -> String {
    format!(
        "<aside epub:type=\"footnote\" id=\"{}\" class=\"wr-book-footnote\"><p class=\"wr-ap-item\"><a href=\"{}#{}\" class=\"wr-ap-back\">注</a><span class=\"wr-ap-note\"> {}</span></p></aside>",
        xml_escape_attr(target), xml_escape_attr(chapter_file), xml_escape_attr(badge),
        xml_escape_text(text))
}

pub fn thought_aside(
    entry: &ThoughtEntry,
    is_orphan: bool,
    chapter_file: &str,
    chapter_title: Option<&str>,
) -> String {
    let chapter_uid = safe_id_fragment(&entry.chapter_uid);
    let target = format!("wrfn-{}-{}", chapter_uid, entry.range_key);
    let ref_id = format!("wrbadge-{}-{}", chapter_uid, entry.range_key);
    let mut s = format!(
        "<aside epub:type=\"footnote\" id=\"{}\" class=\"wr-book-footnote\"><p class=\"wr-ap-item\">",
        xml_escape_attr(&target));
    let n = entry.items.len();
    if is_orphan {
        s.push_str(&format!("<span class=\"wr-ap-back\">[{}]</span>", n));
        if let Some(t) = chapter_title {
            if !t.is_empty() {
                s.push_str(&format!(
                    "<span class=\"wr-ap-origin\"> {}</span>",
                    xml_escape_text(t)
                ));
            }
        }
    } else {
        s.push_str(&format!(
            "<a href=\"{}#{}\" class=\"wr-ap-back\">[{}]</a>",
            xml_escape_attr(chapter_file),
            xml_escape_attr(&ref_id),
            n
        ));
    }
    if !entry.quote.is_empty() {
        s.push_str(&format!(
            "<span class=\"wr-ap-quote\"> 「{}」</span>",
            xml_escape_text(&entry.quote)
        ));
    }
    s.push_str("</p>");
    for item in &entry.items {
        s.push_str(&format!(
            "<p class=\"wr-ap-item\"><b class=\"wr-ap-author\">{}</b><span class=\"wr-ap-text\"> {}</span>",
            xml_escape_text(&item.author), xml_escape_text(&item.content)));
        if item.likes != 0 {
            s.push_str(&format!(
                "<span class=\"wr-ap-likes\"> （{}赞）</span>",
                item.likes
            ));
        }
        s.push_str("</p>");
    }
    s.push_str("</aside>");
    s
}

pub fn build_notes_part(
    chapters: &[(String, String, Vec<(String, String, String)>)],
    part_no: usize,
    total_parts: usize,
) -> Vec<u8> {
    let suffix = if total_parts <= 1 {
        String::new()
    } else {
        format!("（{}/{}）", part_no, total_parts)
    };
    let heading = format!("{} · 注释{}", APPENDIX_TITLE, suffix);
    let intro = if part_no == 1 {
        Some("正文中 [注n] 角标对应此处条目，点编号可跳回原文。")
    } else {
        None
    };
    let mut elems: Vec<String> = Vec::new();
    for (title, ch_file, notes) in chapters {
        elems.push(format!(
            "<h2 class=\"wr-ap-sec\">{}</h2>",
            xml_escape_text(title)
        ));
        for (target, badge, text) in notes {
            elems.push(note_aside(target, badge, text, ch_file));
        }
    }
    shell(&heading, &heading, intro, &elems)
}

pub fn build_thoughts_part(sections: &[Section], orphan_keys: &HashSet<String>) -> Vec<u8> {
    let heading = format!("{} · 想法", APPENDIX_TITLE);
    let intro = Some("正文中 [N] 角标对应此处条目，点编号可跳回原文。");
    let mut elems: Vec<String> = Vec::new();
    let mut orphaned: Vec<(String, String, ThoughtEntry)> = Vec::new();
    for sec in sections {
        let placed: Vec<&ThoughtEntry> = sec
            .entries
            .iter()
            .filter(|e| !orphan_keys.contains(&format!("{}:{}", e.chapter_uid, e.range_key)))
            .collect();
        for e in &sec.entries {
            if orphan_keys.contains(&format!("{}:{}", e.chapter_uid, e.range_key)) {
                orphaned.push((sec.title.clone(), sec.ch_file.clone(), e.clone()));
            }
        }
        if placed.is_empty() {
            continue;
        }
        elems.push(format!(
            "<h2 class=\"wr-ap-sec\">{}</h2>",
            xml_escape_text(&sec.title)
        ));
        for e in placed {
            elems.push(thought_aside(e, false, &sec.ch_file, None));
        }
    }
    if !orphaned.is_empty() {
        elems.push(format!(
            "<h2 class=\"wr-ap-sec\">未能在原文定位的想法（{} 条）</h2>",
            orphaned.len()
        ));
        for (title, ch_file, entry) in &orphaned {
            elems.push(thought_aside(entry, true, ch_file, Some(title)));
        }
    }
    shell(&heading, &heading, intro, &elems)
}

pub fn build_appendix(
    chapters: &[(String, String, PathBuf)], // (uid, title, body path)
    reviews_path: &Path,
    include_notes: bool,
    include_thoughts: bool,
) -> Result<(Vec<(String, Vec<u8>)>, Vec<(String, String)>, Value), Box<dyn std::error::Error>> {
    let mut reviews = load_reviews(reviews_path)?;
    let img_re = footnote_img_re();
    let fn_class_re = footnote_class_re();

    // 第一遍：读正文、数每章注数
    let mut bodies: Vec<(String, String, PathBuf, String, usize)> = Vec::new();
    for (uid, title, path) in chapters {
        let xhtml = read_text_py(path)?;
        let nc = img_re
            .find_iter(&xhtml)
            .filter(|m| fn_class_re.is_match(m.as_str()))
            .count();
        bodies.push((uid.clone(), title.clone(), path.clone(), xhtml, nc));
    }

    let mut part_of: HashMap<String, usize> = HashMap::new();
    let mut part_no = 1usize;
    let mut acc = 0usize;
    for (uid, _t, _p, _x, nc) in &bodies {
        if acc >= MAX_NOTES_PER_PART {
            part_no += 1;
            acc = 0;
        }
        part_of.insert(uid.clone(), part_no);
        acc += nc;
    }
    let total_parts = if bodies.iter().any(|b| b.4 > 0) {
        part_no
    } else {
        0
    };
    let notes_file_of: HashMap<String, String> = part_of
        .iter()
        .map(|(uid, p)| (uid.clone(), format!("appendix-notes-{:02}.xhtml", p)))
        .collect();

    let mut sections: Vec<Section> = Vec::new();
    let mut rewritten_bodies: Vec<(String, String)> = Vec::new();
    let mut badge_total = 0usize;
    let mut note_total = 0usize;
    let mut unresolved: Vec<String> = Vec::new();
    let mut orphans: Vec<String> = Vec::new();

    for (ch_idx, (uid, title, _p, xhtml, _nc)) in bodies.iter().enumerate() {
        let mut empty: Vec<ThoughtEntry> = Vec::new();
        let known: &mut Vec<ThoughtEntry> = match reviews.get_mut(uid) {
            Some(v) => v,
            None => &mut empty,
        };
        let mut rewritten = xhtml.clone();
        let mut notes: Vec<(String, String, String)> = Vec::new();
        if include_notes {
            let nf = notes_file_of.get(uid).cloned().unwrap_or_default();
            let (r, n) = rewrite_notes(&rewritten, uid, &nf);
            rewritten = r;
            notes = n;
        }
        note_total += notes.len();
        let mut placed: HashSet<String> = HashSet::new();
        let mut missing: Vec<String> = Vec::new();
        if include_thoughts {
            let (r, p, m) = rewrite_badges(&rewritten, uid, known, "appendix-thoughts.xhtml");
            rewritten = r;
            placed = p;
            missing = m;
        }
        let rewritten_uid = rewritten.clone();
        let entries: Vec<ThoughtEntry> = if include_thoughts {
            known.clone()
        } else {
            Vec::new()
        };
        rewritten_bodies.push((uid.clone(), rewritten_uid));
        badge_total += placed.len();
        for m in &missing {
            unresolved.push(format!("{}:{}", uid, m));
        }
        for e in known.iter() {
            if !placed.contains(&e.range_key) {
                orphans.push(format!("{}:{}", uid, e.range_key));
            }
        }
        let _ = known;
        sections.push(Section {
            title: title.clone(),
            ch_file: format!("chapter-{:04}.xhtml", ch_idx + 1),
            notes: notes.clone(),
            entries,
        });
        let _ = notes;
    }
    let entry_total: usize = sections.iter().map(|s| s.entries.len()).sum();

    // 组装分册
    let mut chunks: BTreeMap<usize, Vec<(String, String, Vec<(String, String, String)>)>> =
        BTreeMap::new();
    if include_notes {
        for (sec, (uid, _t, _p, _x, _nc)) in sections.iter().zip(bodies.iter()) {
            let pno = *part_of.get(uid).unwrap_or(&1);
            chunks.entry(pno).or_default().push((
                sec.title.clone(),
                sec.ch_file.clone(),
                sec.notes.clone(),
            ));
        }
    }
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for (pno, chs) in chunks.iter() {
        if !chs.iter().any(|(_, _, n)| !n.is_empty()) {
            continue;
        }
        files.push((
            format!("appendix-notes-{:02}.xhtml", pno),
            build_notes_part(chs, *pno, total_parts),
        ));
    }
    if include_thoughts && sections.iter().any(|s| !s.entries.is_empty()) {
        let orphan_set: HashSet<String> = orphans.iter().cloned().collect();
        files.push((
            "appendix-thoughts.xhtml".to_string(),
            build_thoughts_part(&sections, &orphan_set),
        ));
    }

    // 一致性校验
    let aside_id_re = Regex::new(r#"<aside[^>]*id="([^"]+)""#).unwrap();
    let href_re = Regex::new(r#"href="([^"]+\.xhtml)#([^"]+)""#).unwrap();
    let mut file_ids: HashMap<String, HashSet<String>> = HashMap::new();
    for (name, data) in &files {
        let text = String::from_utf8_lossy(data);
        let ids: HashSet<String> = aside_id_re
            .captures_iter(&text)
            .map(|c| c[1].to_string())
            .collect();
        file_ids.insert(name.clone(), ids);
    }
    let mut broken: Vec<String> = Vec::new();
    for (uid, body) in &rewritten_bodies {
        for cap in href_re.captures_iter(body) {
            let target = &cap[1];
            if !target.starts_with("appendix-") {
                continue;
            }
            let anchor = &cap[2];
            let ok = file_ids
                .get(target)
                .map(|s| s.contains(anchor))
                .unwrap_or(false);
            if !ok {
                broken.push(format!("{} -> {}#{}", uid, target, anchor));
            }
        }
    }
    let note_ids: usize = file_ids
        .iter()
        .filter(|(n, _)| n.contains("notes"))
        .map(|(_, ids)| ids.iter().filter(|i| i.starts_with("note-")).count())
        .sum();
    let thought_ids: usize = file_ids
        .iter()
        .filter(|(n, _)| n.contains("thoughts"))
        .map(|(_, ids)| ids.iter().filter(|i| i.starts_with("wrfn-")).count())
        .sum();
    if include_notes && note_ids != note_total {
        broken.push(format!(
            "注条目数不一致：正文 {}，附录 {}",
            note_total, note_ids
        ));
    }
    if include_thoughts && thought_ids != entry_total {
        broken.push(format!(
            "想法条目数不一致：目录 {}，附录 {}",
            entry_total, thought_ids
        ));
    }
    if !broken.is_empty() {
        return Err(format!(
            "附录校验失败（{} 处）：{}",
            broken.len(),
            broken
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("；")
        )
        .into());
    }

    let mut appendix = Map::new();
    appendix.insert(
        "files".into(),
        json!(files
            .iter()
            .map(|(n, _)| format!("text/{}", n))
            .collect::<Vec<_>>()),
    );
    appendix.insert("title".into(), json!(APPENDIX_TITLE));
    appendix.insert("notes".into(), json!(note_total));
    appendix.insert("thoughts".into(), json!(entry_total));
    appendix.insert("thought_badges".into(), json!(badge_total));
    appendix.insert("chapters".into(), json!(sections.len()));
    appendix.insert(
        "notes_parts".into(),
        json!(files.iter().filter(|(n, _)| n.contains("notes")).count()),
    );
    appendix.insert("notes_in_appendix".into(), json!(include_notes));
    appendix.insert("thoughts_in_appendix".into(), json!(include_thoughts));
    if !unresolved.is_empty() {
        appendix.insert("unlinked_underlines".into(), json!(unresolved));
    }
    if !orphans.is_empty() {
        appendix.insert("orphan_entries".into(), json!(orphans));
    }
    let mut mex = Map::new();
    mex.insert("appendix".into(), Value::Object(appendix));
    Ok((files, rewritten_bodies, Value::Object(mex)))
}

// ---------------------------------------------------------------------------
// EPUB packaging (mirrors weread_desktop.write_epub, bilingual path)
// ---------------------------------------------------------------------------

pub fn image_extension(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\xff\xd8\xff") {
        return Some(".jpg");
    }
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(".png");
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return Some(".gif");
    }
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some(".webp");
    }
    None
}

pub fn mime_of_ext(ext: &str) -> Option<&'static str> {
    match ext {
        ".jpg" | ".jpeg" => Some("image/jpeg"),
        ".png" => Some("image/png"),
        ".gif" => Some("image/gif"),
        ".webp" => Some("image/webp"),
        _ => None,
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn reveal_translation_style(css: &str) -> String {
    if !css.contains("wr-translation") {
        return css.to_string();
    }
    let re = Regex::new(r"([^{}]*\.wr-translation[^{}]*)\{([^{}]*)\}").unwrap();
    let disp = Regex::new(r"(?i)display\s*:\s*none\s*(?:!\s*important\s*)?;?").unwrap();
    re.replace_all(css, |caps: &regex::Captures| {
        let selector = &caps[1];
        let declarations = &caps[2];
        if !selector.contains(".wr-translation") {
            return caps[0].to_string();
        }
        format!("{}{{{}}}", selector, disp.replace_all(declarations, ""))
    })
    .into_owned()
}

pub fn utc_now_iso() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // civil_from_days (Howard Hinnant)
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if mth <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, mth, d, h, m, s
    )
}

/// 按译文模式取舍段落（mirror weread_desktop.apply_translation_mode）。
/// Rust regex 不支持反向引用，这里手写扫描 `<p|h1..h6>...</tag>` 区块。
pub fn apply_translation_mode(body: &str, mode: &str) -> (String, usize) {
    if !matches!(mode, "bilingual" | "translation" | "original") {
        return (body.to_string(), 0);
    }
    let open_re = Regex::new(r"(?i)<(p|h[1-6])\b[^>]*>").unwrap();
    let mark_re = Regex::new(r#"(?i)\bclass\s*=\s*"[^"]*\bwr-translation\b"#).unwrap();
    let lower = body.to_ascii_lowercase();
    // blocks: (start, end, is_translation)
    let mut blocks: Vec<(usize, usize, bool)> = Vec::new();
    let mut search_from = 0usize;
    while search_from < body.len() {
        let m = match open_re.find_at(body, search_from) {
            Some(m) => m,
            None => break,
        };
        if !body.is_char_boundary(m.start())
            || !body.is_char_boundary(m.end())
            || lower.len() != body.len()
        {
            search_from = m.end().max(search_from + 1);
            continue;
        }
        let matched = m.as_str();
        let tag: String = matched[1..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        let after = m.end();
        let close_needle = format!("</{}", tag);
        let close_rel = match lower[after.min(lower.len())..].find(&close_needle) {
            Some(i) => i,
            None => break,
        };
        let close_start = after + close_rel;
        let mut end = close_start + close_needle.len();
        if !body.is_char_boundary(close_start) || !body.is_char_boundary(end) {
            break;
        }
        // 跳过 `</p >` 之类的空白与结尾 `>`
        let bytes = body.as_bytes();
        while end < bytes.len()
            && (bytes[end] == b' '
                || bytes[end] == b'\t'
                || bytes[end] == b'\n'
                || bytes[end] == b'\r')
        {
            end += 1;
        }
        if end < bytes.len() && bytes[end] == b'>' {
            end += 1;
        }
        if !body.is_char_boundary(end) {
            break;
        }
        let text = &body[m.start()..end];
        blocks.push((m.start(), end, mark_re.is_match(text)));
        search_from = end;
    }
    if blocks.is_empty() {
        return (body.to_string(), 0);
    }
    let translated = blocks.iter().filter(|b| b.2).count();
    if mode == "bilingual" || translated == 0 {
        return (body.to_string(), translated);
    }
    let mut drop_idx = Vec::new();
    for i in 0..blocks.len() {
        if mode == "original" {
            if blocks[i].2 {
                drop_idx.push(i);
            }
        } else if !blocks[i].2 && i + 1 < blocks.len() && blocks[i + 1].2 {
            drop_idx.push(i);
        }
    }
    if drop_idx.is_empty() {
        return (body.to_string(), translated);
    }
    // The TOC and appendix already refer to these IDs. Keep destinations and
    // generated badges at the original position when filtering out their text.
    let anchors = Regex::new(
        r#"(?s)<a class="wr-fn-mark"[^>]*>.*?</a>|<span class="wr-fn-ref">.*?</span>|<[^>]*?\s(id\s*=\s*(?:"[^"]*"|'[^']*'))[^>]*>"#,
    ).unwrap();
    let mut out = String::with_capacity(body.len());
    let mut cursor = 0usize;
    for i in drop_idx {
        let (start, end, _) = blocks[i];
        out.push_str(&body[cursor..start]);
        for anchor in anchors.captures_iter(&body[start..end]) {
            if let Some(id) = anchor.get(1) {
                out.push_str("<span ");
                out.push_str(id.as_str());
                out.push_str("></span>");
            } else {
                out.push_str(&anchor[0]);
            }
        }
        cursor = end;
    }
    out.push_str(&body[cursor..]);
    (out, translated)
}

pub fn translate_body_bytes(data: &[u8], mode: &str) -> (usize, Vec<u8>) {
    match std::str::from_utf8(data) {
        Err(_) => (0, data.to_vec()),
        Ok(text) => {
            let (filtered, translated) = apply_translation_mode(text, mode);
            if mode == "bilingual" {
                (translated, data.to_vec())
            } else {
                (translated, filtered.into_bytes())
            }
        }
    }
}

/// 提取章节正文中带 id 的 <h3> 子标题（如「第一部」内嵌的「第一章 潜伏与忠诚」），
/// 供目录生成锚点条目，与微信读书 App 的分层目录保持一致。
pub(crate) fn embedded_subheadings(path: &Path) -> Vec<(String, String)> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(s) = std::str::from_utf8(&bytes) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cursor = 0usize;
    let id_attr = Regex::new(r"\sid\s*=").ok();
    while let Some(rel) = s[cursor..].find("<h3") {
        let start = cursor + rel;
        let after = start + 3;
        if !s[after..].starts_with(|c: char| c.is_ascii_whitespace() || c == '>') {
            cursor = after;
            continue;
        }
        let Some(gt_rel) = s[after..].find('>') else {
            break;
        };
        let open_tag = &s[after..after + gt_rel];
        let body_start = after + gt_rel + 1;
        let Some(end_rel) = s[body_start..].find("</h3>") else {
            break;
        };
        cursor = body_start + end_rel + 5;
        // 只取带独立 id 属性的标题（避免误命中 data-id=），避免把普通章节自身的重复标题再加入目录
        let Some(id_attr) = id_attr.as_ref().and_then(|re| re.find(open_tag)) else {
            continue;
        };
        let val = open_tag[id_attr.end()..].trim_start();
        let quote = val.chars().next();
        let id = match quote {
            Some(q @ ('"' | '\'')) => {
                let rest = &val[1..];
                match rest.find(q) {
                    Some(end) => rest[..end].to_string(),
                    None => continue,
                }
            }
            _ => val.split_whitespace().next().unwrap_or("").to_string(),
        };
        if id.is_empty() {
            continue;
        }
        let raw = &s[body_start..body_start + end_rel];
        let mut plain = String::new();
        let mut in_tag = false;
        for ch in raw.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => plain.push(ch),
                _ => {}
            }
        }
        let plain = html_unescape(&plain)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !plain.is_empty() {
            out.push((html_unescape(&id), plain));
        }
    }
    out
}

struct NavNode {
    href: String,
    label: String,
    children: Vec<NavNode>,
}

fn build_nav_tree(items: &[(String, String, i64)]) -> Vec<NavNode> {
    let mut roots: Vec<NavNode> = Vec::new();
    let mut path: Vec<usize> = Vec::new();
    for (href, label, level) in items {
        let mut lv = (*level).clamp(1, 6);
        if lv > path.len() as i64 + 1 {
            lv = path.len() as i64 + 1;
        }
        path.truncate((lv - 1) as usize);
        let node = NavNode {
            href: href.clone(),
            label: label.clone(),
            children: Vec::new(),
        };
        let mut cursor = &mut roots;
        for &idx in &path {
            cursor = &mut cursor[idx].children;
        }
        cursor.push(node);
        path.push(cursor.len() - 1);
    }
    roots
}

fn render_nav_html(nodes: &[NavNode]) -> String {
    fn inner(nodes: &[NavNode], out: &mut String) {
        out.push_str("<ol>");
        for n in nodes {
            out.push_str(&format!(
                "<li><a href=\"{}\">{}</a>",
                xml_escape_attr(&n.href),
                xml_escape_text(&n.label)
            ));
            if !n.children.is_empty() {
                inner(&n.children, out);
            }
            out.push_str("</li>");
        }
        out.push_str("</ol>");
    }
    let mut s = String::new();
    inner(nodes, &mut s);
    s
}

fn nav_depth(nodes: &[NavNode]) -> i64 {
    nodes
        .iter()
        .map(|n| 1 + nav_depth(&n.children))
        .max()
        .unwrap_or(0)
}

fn render_ncx(nodes: &[NavNode], book_id: &str, title: &str) -> String {
    fn inner(nodes: &[NavNode], order: &mut usize, out: &mut String) {
        for n in nodes {
            *order += 1;
            out.push_str(&format!(
                "<navPoint id=\"navPoint-{order}\" playOrder=\"{order}\"><navLabel><text>{}</text></navLabel><content src=\"{}\"/>",
                xml_escape_text(&n.label),
                xml_escape_attr(&n.href)
            ));
            inner(&n.children, order, out);
            out.push_str("</navPoint>");
        }
    }
    let mut nav_map = String::new();
    let mut order = 0usize;
    inner(nodes, &mut order, &mut nav_map);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\"><head><meta name=\"dtb:uid\" content=\"{}\"/><meta name=\"dtb:depth\" content=\"{}\"/><meta name=\"dtb:totalPageCount\" content=\"0\"/><meta name=\"dtb:maxPageNumber\" content=\"0\"/></head><docTitle><text>{}</text></docTitle><navMap>{}</navMap></ncx>",
        xml_escape_attr(&format!("weread-{book_id}")),
        nav_depth(nodes),
        xml_escape_text(title),
        nav_map
    )
}

fn metadata_text(book: &Value, keys: &[&str], max_chars: usize) -> Option<String> {
    for key in keys {
        let raw = str_of(field(book, key));
        let cleaned: String = raw
            .chars()
            .filter(|c| xml_safe_char(*c))
            .take(max_chars)
            .collect();
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn normalize_publish_date(raw: &str) -> Option<String> {
    let re = Regex::new(r"^(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})").ok()?;
    let caps = re.captures(raw.trim())?;
    let year = caps.get(1)?.as_str();
    let month: u32 = caps.get(2)?.as_str().parse().ok()?;
    let day: u32 = caps.get(3)?.as_str().parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // WeRead 用 1970-01-01 表示未知出版时间，不写进 OPF。
    if year == "1970" && month == 1 && day == 1 {
        return None;
    }
    Some(format!("{year}-{month:02}-{day:02}T00:00:00Z"))
}

fn build_metadata_xml(
    book: &Value,
    book_id: &str,
    title: &str,
    author: &str,
    modified: &str,
    cover_meta: &str,
) -> String {
    let safe_book_id = clean_metadata_text(book_id, 128);
    let safe_title = clean_metadata_text(title, 512);
    let safe_author = clean_metadata_text(author, 256);
    let title_esc = epub_escape(&safe_title);
    let author_esc = epub_escape(&safe_author);
    let mut out = String::new();
    out.push_str(&format!(
        "<dc:identifier id=\"bookid\" opf:scheme=\"weread\">weread-{}</dc:identifier>",
        epub_escape(&safe_book_id)
    ));
    if let Some(isbn) = metadata_text(book, &["isbn"], 64) {
        out.push_str(&format!(
            "<dc:identifier id=\"isbn\" opf:scheme=\"ISBN\">{}</dc:identifier>",
            epub_escape(&isbn)
        ));
    }
    out.push_str(&format!(
        "<dc:title id=\"title\">{title_esc}</dc:title><meta refines=\"#title\" property=\"file-as\">{title_esc}</meta>"
    ));
    out.push_str(&format!(
        "<dc:creator id=\"creator\">{author_esc}</dc:creator><meta refines=\"#creator\" property=\"file-as\">{author_esc}</meta>"
    ));
    out.push_str("<dc:language>zh-CN</dc:language>");
    let publishers: Vec<String> = ["publisher", "producer"]
        .iter()
        .filter_map(|key| metadata_text(book, &[key], 256))
        .fold(Vec::new(), |mut acc, value| {
            if !acc.contains(&value) {
                acc.push(value);
            }
            acc
        });
    if !publishers.is_empty() {
        out.push_str(&format!(
            "<dc:publisher>{}</dc:publisher>",
            epub_escape(&publishers.join(" / "))
        ));
    }
    if let Some(category) = metadata_text(book, &["category"], 256) {
        out.push_str(&format!(
            "<dc:subject>{}</dc:subject>",
            epub_escape(&category)
        ));
    }
    if let Some(intro) = metadata_text(book, &["intro"], 20000) {
        out.push_str(&format!(
            "<dc:description>{}</dc:description>",
            epub_escape(&intro)
        ));
    }
    if let Some(date) =
        metadata_text(book, &["publishTime"], 64).and_then(|raw| normalize_publish_date(&raw))
    {
        out.push_str(&format!("<dc:date>{date}</dc:date>"));
    }
    out.push_str(&format!(
        "<meta property=\"dcterms:modified\">{modified}</meta>"
    ));
    out.push_str(cover_meta);
    out
}

pub fn write_repacked_epub(
    out_path: &Path,
    book: &Value,
    chapters: &[Value],
    chapter_paths: &[PathBuf],
    css: &str,
    assets_dir: &Path,
    cover_path: Option<&Path>,
    appendix: Option<&(Vec<(String, Vec<u8>)>, HashMap<String, PathBuf>)>,
    translation: &str,
) -> Result<(usize, usize), Box<dyn std::error::Error>> {
    let book_id = str_of(field(book, "bookId"));
    let title = str_of(field(book, "title"));
    let author = str_of(field(book, "author"));

    let mut manifest_items: Vec<String> = vec![
        "<item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>".to_string(),
        "<item id=\"ncx\" href=\"toc.ncx\" media-type=\"application/x-dtbncx+xml\"/>".to_string(),
        "<item id=\"style\" href=\"style.css\" media-type=\"text/css\"/>".to_string(),
    ];
    let mut spine: Vec<String> = Vec::new();
    let container = "<?xml version=\"1.0\"?><container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\"><rootfiles><rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/></rootfiles></container>".to_string();
    let mut metadata_entries: Vec<(String, Vec<u8>)> =
        vec![("META-INF/container.xml".into(), container.into_bytes())];

    for (index, _ch) in chapters.iter().enumerate() {
        let filename = format!("text/chapter-{:04}.xhtml", index + 1);
        manifest_items.push(format!(
            "<item id=\"ch{}\" href=\"{}\" media-type=\"application/xhtml+xml\"/>",
            index + 1,
            filename
        ));
        spine.push(format!("<itemref idref=\"ch{}\"/>", index + 1));
    }
    if let Some((files, _)) = appendix {
        for (idx, (fname, _data)) in files.iter().enumerate() {
            if !valid_epub_filename(fname) {
                return Err(format!("invalid appendix filename: {fname}").into());
            }
            manifest_items.push(format!(
                "<item id=\"appendix{}\" href=\"text/{}\" media-type=\"application/xhtml+xml\"/>",
                idx + 1,
                xml_escape_attr(fname)
            ));
            spine.push(format!("<itemref idref=\"appendix{}\"/>", idx + 1));
        }
    }

    // cover
    let mut cover_info: Option<(String, String)> = None;
    let mut cover_meta = String::new();
    if let Some(cp) = cover_path {
        if cp.is_file() {
            let head = fs::read(cp)
                .ok()
                .map(|b| {
                    let n = b.len().min(12);
                    b[..n].to_vec()
                })
                .unwrap_or_default();
            if let Some(ext) = image_extension(&head) {
                let mime = mime_of_ext(ext)
                    .unwrap_or("application/octet-stream")
                    .to_string();
                cover_info = Some((ext.to_string(), mime.clone()));
                cover_meta = "<meta name=\"cover\" content=\"cover-image\"/>".to_string();
            }
        }
    }
    if let Some((ext, mime)) = &cover_info {
        manifest_items.push(format!(
            "<item id=\"cover-image\" href=\"images/cover{}\" media-type=\"{}\" properties=\"cover-image\"/>", ext, mime));
        manifest_items.push("<item id=\"cover-page\" href=\"text/cover.xhtml\" media-type=\"application/xhtml+xml\"/>".into());
        spine.insert(0, "<itemref idref=\"cover-page\"/>".to_string());
        metadata_entries.push(("OEBPS/text/cover.xhtml".into(), format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>Cover</title><link rel=\"stylesheet\" href=\"../style.css\"/></head><body><img src=\"../images/cover{}\" alt=\"Cover\"/></body></html>", ext).into_bytes()));
    }

    // assets: sorted file names
    let mut asset_paths: Vec<PathBuf> = Vec::new();
    if assets_dir.is_dir() {
        for entry in fs::read_dir(assets_dir)? {
            let p = entry?.path();
            if p.is_file() {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if !valid_epub_filename(name) {
                    continue;
                }
                asset_paths.push(p);
            }
        }
    }
    asset_paths.sort_by(|a, b| {
        a.file_name()
            .unwrap()
            .to_string_lossy()
            .cmp(&b.file_name().unwrap().to_string_lossy())
    });
    let is_image = |p: &Path| -> bool {
        matches!(
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .as_deref(),
            Some("jpg") | Some("jpeg") | Some("png") | Some("gif") | Some("webp")
        )
    };
    let image_paths: Vec<&PathBuf> = asset_paths.iter().filter(|p| is_image(p)).collect();
    let mut canonical: HashMap<String, String> = HashMap::new();
    if image_paths.len() > 1 {
        let mut owner_by_digest: HashMap<String, String> = HashMap::new();
        for p in &image_paths {
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            let digest = sha256_hex(&fs::read(p)?);
            match owner_by_digest.get(&digest) {
                None => {
                    owner_by_digest.insert(digest, name);
                }
                Some(owner) if owner != &name => {
                    canonical.insert(name.clone(), owner.clone());
                }
                _ => {}
            }
        }
    }
    for (index, asset) in asset_paths.iter().enumerate() {
        let name = asset.file_name().unwrap().to_string_lossy().to_string();
        let ext = format!(
            ".{}",
            asset
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default()
        );
        if let Some(mime) = mime_of_ext(&ext) {
            if !canonical.contains_key(&name) {
                manifest_items.push(format!(
                    "<item id=\"asset{}\" href=\"images/{}\" media-type=\"{}\"/>",
                    index + 1,
                    epub_escape(&name),
                    mime
                ));
            }
        }
    }

    // Keep unescaped titles here: render_nav_html / render_ncx apply xml_escape_text
    // uniformly (otherwise "&" would become "&amp;amp;").
    let mut nav_items: Vec<(String, String, i64)> = Vec::new();
    for (index, ch) in chapters.iter().enumerate() {
        let t = field(ch, "title");
        let label = match t.as_str() {
            Some(s) if !s.trim().is_empty() => clean_metadata_text(s, 512),
            _ => (index + 1).to_string(),
        };
        let level = field(ch, "level").as_i64().unwrap_or(1);
        let href = format!("text/chapter-{:04}.xhtml", index + 1);
        nav_items.push((href.clone(), label.clone(), level));
        if let Some(path) = chapter_paths.get(index) {
            for (anchor, sub_title) in embedded_subheadings(path) {
                // 与本章目录标题相同的 <h3 id> 只是重复标题，不重复入目录
                if sub_title != label {
                    nav_items.push((
                        format!(
                            "{}#{}",
                            href,
                            anchor.replace('%', "%25").replace('#', "%23")
                        ),
                        sub_title,
                        level.saturating_add(1).min(6),
                    ));
                }
            }
        }
    }
    if let Some((files, _)) = appendix {
        for (fname, _) in files {
            let mut label = APPENDIX_TITLE.to_string();
            if fname.contains("notes") {
                label.push_str(" · 注释");
                if fname != "appendix-notes-01.xhtml" {
                    label.push_str("（续）");
                }
            } else if fname.contains("thoughts") {
                label.push_str(" · 想法");
            }
            nav_items.push((format!("text/{}", fname), label, 1));
        }
    }
    let tree = build_nav_tree(&nav_items);
    let nav = format!(
        "<html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>Contents</title></head><body><nav epub:type=\"toc\" xmlns:epub=\"http://www.idpf.org/2007/ops\">{}</nav></body></html>",
        render_nav_html(&tree));
    metadata_entries.push(("OEBPS/nav.xhtml".into(), nav.into_bytes()));
    metadata_entries.push((
        "OEBPS/toc.ncx".into(),
        render_ncx(&tree, &book_id, &title).into_bytes(),
    ));
    let style_css = if translation == "original" {
        css.to_string()
    } else {
        reveal_translation_style(css)
    };
    metadata_entries.push(("OEBPS/style.css".into(), style_css.into_bytes()));

    let modified = utc_now_iso();
    let metadata = build_metadata_xml(book, &book_id, &title, &author, &modified, &cover_meta);
    let opf = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><package xmlns=\"http://www.idpf.org/2007/opf\" xmlns:opf=\"http://www.idpf.org/2007/opf\" unique-identifier=\"bookid\" version=\"3.0\"><metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">{}</metadata><manifest>{}</manifest><spine toc=\"ncx\">{}</spine></package>",
        metadata, manifest_items.join(""), spine.join(""));
    metadata_entries.push(("OEBPS/content.opf".into(), opf.into_bytes()));

    // --- zip ---
    let file = fs::File::create(out_path)?;
    let mut zw = zip::ZipWriter::new(file);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zw.start_file("mimetype", stored)?;
    zw.write_all(b"application/epub+zip")?;
    for (name, data) in &metadata_entries {
        zw.start_file(name.clone(), deflated)?;
        zw.write_all(data)?;
    }

    let canonical_bytes: HashMap<Vec<u8>, Vec<u8>> = canonical
        .iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
        .collect();
    let dedupe_re = BytesRegex::new(r#"\.\./images/([^"' >]+)"#)?;
    let appendix_bodies = appendix.map(|(_, m)| m);
    let mut translated_paragraphs = 0usize;
    let mut chapters_with_translation = 0usize;
    for (index, ch) in chapters.iter().enumerate() {
        let uid = str_of(field(ch, "chapterUid"));
        let t = field(ch, "title");
        let title_str = match t.as_str() {
            Some(s) if !s.trim().is_empty() => clean_metadata_text(s, 512),
            _ => format!("Chapter {}", index + 1),
        };
        let body_path = appendix_bodies
            .and_then(|m| m.get(&uid))
            .cloned()
            .unwrap_or_else(|| chapter_paths[index].clone());
        let raw = fs::read(&body_path)?;
        let (translated, body_after_translation) = translate_body_bytes(&raw, translation);
        translated_paragraphs += translated;
        if translated > 0 {
            chapters_with_translation += 1;
        }
        let body_data = if canonical_bytes.is_empty() {
            body_after_translation
        } else {
            dedupe_re
                .replace_all(&body_after_translation, |caps: &regex::bytes::Captures| {
                    let name = caps[1].to_vec();
                    match canonical_bytes.get(&name) {
                        Some(owner) => {
                            let mut r = b"../images/".to_vec();
                            r.extend_from_slice(owner);
                            r
                        }
                        None => caps[0].to_vec(),
                    }
                })
                .into_owned()
        };
        zw.start_file(
            format!("OEBPS/text/chapter-{:04}.xhtml", index + 1),
            deflated,
        )?;
        zw.write_all(format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><head><title>{}</title><link rel=\"stylesheet\" href=\"../style.css\" type=\"text/css\"/></head><body>",
            epub_escape(&title_str)).as_bytes())?;
        zw.write_all(&body_data)?;
        zw.write_all(b"</body></html>")?;
    }
    if let Some((files, _)) = appendix {
        for (fname, data) in files {
            if !valid_epub_filename(fname) || fname.contains("..") {
                return Err(format!("invalid appendix filename: {fname}").into());
            }
            zw.start_file(format!("OEBPS/text/{}", fname), deflated)?;
            zw.write_all(data)?;
        }
    }
    for asset in &asset_paths {
        let name = asset.file_name().unwrap().to_string_lossy().to_string();
        let ext = format!(
            ".{}",
            asset
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default()
        );
        if mime_of_ext(&ext).is_some() && !canonical.contains_key(&name) {
            zw.start_file(format!("OEBPS/images/{}", name), stored)?;
            zw.write_all(&fs::read(asset)?)?;
        }
    }
    if let (Some((ext, _)), Some(cp)) = (&cover_info, cover_path) {
        zw.start_file(format!("OEBPS/images/cover{}", ext), stored)?;
        zw.write_all(&fs::read(cp)?)?;
    }
    zw.finish()?;
    Ok((translated_paragraphs, chapters_with_translation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_tree_preserves_chapter_levels_and_emits_ncx() {
        let items = vec![
            ("text/chapter-0001.xhtml".into(), "封面".into(), 1),
            (
                "text/chapter-0002.xhtml".into(),
                "大医·破晓篇：全两册".into(),
                1,
            ),
            ("text/chapter-0003.xhtml".into(), "上册".into(), 2),
            ("text/chapter-0004.xhtml".into(), "第一章".into(), 3),
            ("text/chapter-0005.xhtml".into(), "下册".into(), 2),
            ("text/chapter-0006.xhtml".into(), "第二章".into(), 3),
            (
                "text/appendix-notes-01.xhtml".into(),
                "注释和想法 · 注释".into(),
                1,
            ),
        ];
        let tree = build_nav_tree(&items);
        let nav = render_nav_html(&tree);
        assert!(nav.contains("<li><a href=\"text/chapter-0001.xhtml\">封面</a></li><li><a href=\"text/chapter-0002.xhtml\">大医·破晓篇：全两册</a><ol><li><a href=\"text/chapter-0003.xhtml\">上册</a><ol><li><a href=\"text/chapter-0004.xhtml\">第一章</a></li></ol></li>"));
        assert!(nav.contains("<a href=\"text/appendix-notes-01.xhtml\">注释和想法 · 注释</a>"));
        assert_eq!(nav.matches("<ol>").count(), nav.matches("</ol>").count());
        assert_eq!(nav.matches("<li>").count(), nav.matches("</li>").count());
        let ncx = render_ncx(&tree, "42", "示例书");
        assert!(ncx.contains("name=\"dtb:depth\" content=\"3\""));
        assert_eq!(ncx.matches("<navPoint ").count(), 7);
        assert_eq!(ncx.matches("</navPoint>").count(), 7);
        assert!(ncx.contains("<content src=\"text/chapter-0004.xhtml\"/>"));
    }

    #[test]
    fn opf_metadata_includes_sort_keys_identifiers_and_optional_fields() {
        let book = serde_json::json!({
            "title": "书 & 名",
            "author": "作者",
            "publisher": "某出版社",
            "producer": "某出品方",
            "isbn": "9787000000000",
            "publishTime": "2018-04-01 00:00:00",
            "category": "文学-当代小说",
            "intro": "第一行\n第二行 & <tag>"
        });
        let xml = build_metadata_xml(&book, "123", "书 & 名", "作者", "2026-01-01T00:00:00Z", "");
        assert!(xml.contains(
            "<dc:identifier id=\"bookid\" opf:scheme=\"weread\">weread-123</dc:identifier>"
        ));
        assert!(xml.contains(
            "<dc:identifier id=\"isbn\" opf:scheme=\"ISBN\">9787000000000</dc:identifier>"
        ));
        assert!(xml.contains(
            "<dc:title id=\"title\">书 &amp; 名</dc:title><meta refines=\"#title\" property=\"file-as\">书 &amp; 名</meta>"
        ));
        assert!(xml.contains(
            "<dc:creator id=\"creator\">作者</dc:creator><meta refines=\"#creator\" property=\"file-as\">作者</meta>"
        ));
        assert!(xml.contains("<dc:publisher>某出版社 / 某出品方</dc:publisher>"));
        assert!(xml.contains("<dc:subject>文学-当代小说</dc:subject>"));
        assert!(xml.contains("<dc:description>第一行\n第二行 &amp; &lt;tag&gt;</dc:description>"));
        assert!(xml.contains("<dc:date>2018-04-01T00:00:00Z</dc:date>"));
    }

    #[test]
    fn opf_metadata_omits_missing_optional_fields() {
        let book = serde_json::json!({});
        let xml = build_metadata_xml(&book, "123", "书名", "作者", "2026-01-01T00:00:00Z", "");
        assert!(!xml.contains("dc:publisher"));
        assert!(!xml.contains("dc:subject"));
        assert!(!xml.contains("dc:description"));
        assert!(!xml.contains("dc:date"));
        assert!(!xml.contains("opf:scheme=\"ISBN\""));
        assert_eq!(normalize_publish_date("1970-01-01 00:00:00"), None);
        assert_eq!(normalize_publish_date("not a date"), None);
    }
}
