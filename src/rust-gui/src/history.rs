use crate::{core, exports::export_book_id, local_list::ReadRequest};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
#[cfg(test)]
use std::io::Write;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

const IMPORTED: &str = "history-imported.json";

#[cfg_attr(test, derive(Default))]
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct HistoryEntry {
    pub stamp: String,
    pub title: String,
    pub book_id: String,
    pub line: String,
    // Old logs can contain several identical DONE lines without a timestamp.
    occurrence: u64,
}

#[derive(Default, Debug, PartialEq)]
pub(crate) struct ImportSummary {
    pub added: usize,
    pub duplicate: usize,
    pub invalid: usize,
}

impl fmt::Display for ImportSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "下载记录新增 {} 条，重复 {} 条，无效 {} 条。",
            self.added, self.duplicate, self.invalid
        )
    }
}

pub(crate) fn default_history_path() -> PathBuf {
    core::private_dir().join("history-export.json")
}

pub(crate) fn read_history(cancel: &ReadRequest) -> Result<Vec<HistoryEntry>, String> {
    read(&core::private_dir(), cancel)
}

pub(crate) fn export_history_to(path: &Path) -> Result<Vec<HistoryEntry>, String> {
    export(&core::private_dir(), path)
}

pub(crate) fn import_history_from(path: &Path) -> Result<ImportSummary, String> {
    import(&core::private_dir(), path)
}

fn safe_text(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    static SENSITIVE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let sensitive = SENSITIVE.get_or_init(|| regex::Regex::new(
        r#"(?i)(?:cookie|password|passwd|secret|token|wr_\w+|api[_-]?key|authorization)["']?\s*[:=]|bearer\s+|[a-z]:[/\\]|\\|(?:^|[\s=:：])/(?:[^/\s]+/)+"#
    ).unwrap());
    !s.chars().any(char::is_control) && !sensitive.is_match(s) && core::redact_secrets(s) == s
}

fn parse_entry(item: &Value) -> Option<HistoryEntry> {
    let field = |key: &str, alias: &str| match item.get(key).or_else(|| item.get(alias)) {
        None | Some(Value::Null) => Some(String::new()),
        Some(Value::String(s)) => Some(s.trim().to_owned()),
        Some(Value::Number(n)) if n.is_u64() && key != "title" && key != "line" => {
            Some(n.to_string())
        }
        _ => None,
    };
    let mut stamp = field("time", "stamp")?;
    let mut title = field("title", "title")?;
    let mut book_id = field("bookId", "book_id")?;
    let mut line = field("line", "line")?;
    if !safe_text(&title) {
        title.clear();
    }
    if !safe_text(&line) {
        line.clear();
    }
    if !safe_text(&book_id)
        || !book_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        book_id.clear();
    }
    if stamp.is_empty() || !safe_text(&stamp) {
        stamp = "完成".into();
    }
    if title.is_empty() && book_id.is_empty() && line.is_empty() {
        return None;
    }
    if line.is_empty() {
        line = if title.is_empty() {
            format!("已下载 · ID {book_id}")
        } else if let Some(n) = item
            .get("chapters")
            .or_else(|| item.get("total"))
            .and_then(|n| n.as_u64().or_else(|| n.as_str()?.parse().ok()))
        {
            format!("{title} · {n} 章")
        } else {
            format!("{title} · EPUB")
        };
    }
    if title.is_empty() {
        title = line.clone();
    }
    let occurrence = match item.get("occurrence") {
        None => 1,
        Some(n) => n.as_u64().filter(|&n| n > 0)?,
    };
    Some(HistoryEntry {
        stamp,
        title,
        book_id,
        line,
        occurrence,
    })
}

fn parse_done(body: &str, log_id: &str) -> Option<HistoryEntry> {
    let body = body.trim();
    if body.starts_with('{') {
        let payload: Value = serde_json::from_str(body).ok()?;
        let mut row = parse_entry(&payload)?;
        if row.book_id.is_empty() {
            row.book_id = log_id.into();
        }
        return Some(row);
    }
    let path = body.trim_matches('"').replace('\\', "/");
    let mut parts = path.rsplit('/');
    let (stem, ext) = parts.next()?.rsplit_once('.')?;
    let artifact = match ext.to_ascii_lowercase().as_str() {
        "epub" => "EPUB",
        "zip" => "导入包",
        _ => return None,
    };
    let folder = parts.next().unwrap_or_default();
    let folder = folder.strip_suffix(".work").unwrap_or(folder);
    let folder = folder.strip_prefix("_stale-").unwrap_or(folder);
    // Never use an arbitrary parent directory (e.g. a user name) as a title.
    let name = if export_book_id(folder).is_empty() {
        stem
    } else {
        folder
    };
    let id = export_book_id(name);
    let title = name
        .strip_suffix(&format!("-{id}"))
        .filter(|_| !id.is_empty())
        .unwrap_or(name);
    if title.is_empty() || !safe_text(title) {
        return None;
    }
    Some(HistoryEntry {
        stamp: "完成".into(),
        title: title.into(),
        book_id: if id.is_empty() { log_id.into() } else { id },
        line: format!("{title} · {artifact}"),
        occurrence: 1,
    })
}

fn logs(root: &Path, cancel: &ReadRequest) -> io::Result<Vec<HistoryEntry>> {
    let entries = match fs::read_dir(root.join("logs")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files = Vec::new();
    for entry in entries {
        if cancel.cancelled() {
            return Ok(Vec::new());
        }
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("desktop-"))
            .and_then(|s| s.strip_suffix(".log"))
        else {
            continue;
        };
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if entry.file_type()?.is_file() {
            files.push((entry.metadata()?.modified()?, entry.path(), id.to_owned()));
        }
    }
    files.sort_unstable();
    let mut rows = Vec::new();
    let mut counts = HashMap::new();
    const MAX_LOG_LINE: usize = 1024 * 1024;
    for (_, path, id) in files {
        if cancel.cancelled() {
            return Ok(Vec::new());
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        let mut reader = BufReader::new(file);
        let mut raw = Vec::new();
        let mut lines = 0usize;
        loop {
            raw.clear();
            let read = match reader.read_until(b'\n', &mut raw) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            lines += 1;
            if lines.is_multiple_of(512) && cancel.cancelled() {
                return Ok(Vec::new());
            }
            if read > MAX_LOG_LINE {
                continue;
            }
            let line = String::from_utf8_lossy(&raw);
            if let Some(mut row) = line
                .trim_start_matches('\u{feff}')
                .trim_start()
                .strip_prefix("DONE ")
                .and_then(|s| parse_done(s, &id))
            {
                let count = counts.entry(row.clone()).or_insert(0);
                *count += 1;
                row.occurrence = *count;
                rows.push(row);
            }
        }
    }
    rows.reverse();
    Ok(rows)
}

fn check_path(path: &Path) -> Result<bool, String> {
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("json"))
        || path
            .file_name()
            .is_none_or(|s| s.to_string_lossy().contains(':'))
    {
        return Err("请指定完整的 .json 文件路径。".into());
    }
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err("请选择普通 JSON 文件，不能使用目录或链接。".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("无法检查历史文件：{e}")),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Incoming,
    Store,
    ExportTarget,
}

fn known_fields(item: &Value) -> bool {
    const FIELDS: &[&str] = &[
        "time",
        "stamp",
        "title",
        "line",
        "bookId",
        "book_id",
        "occurrence",
    ];
    item.as_object()
        .is_some_and(|obj| obj.keys().all(|k| FIELDS.contains(&k.as_str())))
}

fn read_json(path: &Path, source: Source) -> Result<(Vec<HistoryEntry>, usize), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("无法读取历史文件：{e}"))?;
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("历史 JSON 损坏：{e}"))?;
    if value.get("version").is_some_and(|v| v.as_u64() != Some(1)) {
        return Err("不支持该下载记录版本。".into());
    }
    let items = value
        .get("entries")
        .and_then(Value::as_array)
        .ok_or("缺少下载记录数组。")?;
    // An import source can be permissive. Never replace an unrelated JSON
    // document, a future schema or a partially damaged local history.
    if source == Source::ExportTarget
        && (value.get("version").is_none()
            || items.iter().any(|item| {
                ["time", "bookId", "title", "line"]
                    .iter()
                    .any(|key| !item[*key].is_string())
            }))
    {
        return Err("目标不是本程序导出的下载记录，请另选文件。".into());
    }
    if source != Source::Incoming
        && (value
            .as_object()
            .unwrap()
            .keys()
            .any(|k| !matches!(k.as_str(), "entries" | "version"))
            || !items.iter().all(known_fields))
    {
        return Err("目标包含无法识别的内容，已保留原文件。".into());
    }
    let rows: Vec<_> = items.iter().filter_map(parse_entry).collect();
    let invalid = items.len() - rows.len();
    if source != Source::Incoming && invalid != 0 {
        return Err("历史文件含无效记录，已保留原文件。".into());
    }
    Ok((rows, invalid))
}

fn imported(root: &Path) -> Result<Vec<HistoryEntry>, String> {
    let path = root.join(IMPORTED);
    if check_path(&path)? {
        Ok(read_json(&path, Source::Store)?.0)
    } else {
        Ok(Vec::new())
    }
}

fn load(root: &Path) -> Result<Vec<HistoryEntry>, String> {
    read(root, &ReadRequest::default())
}

fn read(root: &Path, cancel: &ReadRequest) -> Result<Vec<HistoryEntry>, String> {
    let mut rows = logs(root, cancel).map_err(|e| format!("无法读取下载日志：{e}"))?;
    if cancel.cancelled() {
        return Ok(Vec::new());
    }
    rows.extend(imported(root)?);
    let mut seen = HashSet::new();
    rows.retain(|row| seen.insert(row.clone()));
    Ok(rows)
}

fn save(path: &Path, rows: &[HistoryEntry]) -> Result<(), String> {
    let items: Vec<_> = rows
        .iter()
        .map(|r| {
            let mut item = json!({"time":r.stamp,"title":r.title,"bookId":r.book_id,"line":r.line});
            if r.occurrence > 1 {
                item["occurrence"] = json!(r.occurrence);
            }
            item
        })
        .collect();
    let data = serde_json::to_vec_pretty(&json!({"version":1,"entries":items}))
        .map_err(|e| e.to_string())?;
    core::write_private_atomic(path, &data).map_err(|e| format!("无法保存下载记录：{e}"))
}

fn export(root: &Path, path: &Path) -> Result<Vec<HistoryEntry>, String> {
    if path
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(IMPORTED))
    {
        return Err("不能覆盖内部下载记录，请选择其他文件名。".into());
    }
    let exists = check_path(path)?;
    if exists {
        read_json(path, Source::ExportTarget)?;
    }
    let rows = load(root)?;
    if exists && rows.is_empty() {
        return Err("没有可导出的记录，已保留原文件。".into());
    }
    save(path, &rows)?;
    Ok(rows)
}

fn import(root: &Path, path: &Path) -> Result<ImportSummary, String> {
    if !check_path(path)? {
        return Err("下载记录文件不存在。".into());
    }
    let (incoming, invalid) = read_json(path, Source::Incoming)?;
    let mut merged = imported(root)?;
    let mut seen: HashSet<_> = logs(root, &ReadRequest::default())
        .map_err(|e| format!("无法读取下载日志：{e}"))?
        .into_iter()
        .collect();
    seen.extend(merged.iter().cloned());
    let mut summary = ImportSummary {
        invalid,
        ..Default::default()
    };
    for row in incoming {
        if seen.insert(row.clone()) {
            merged.push(row);
            summary.added += 1;
        } else {
            summary.duplicate += 1;
        }
    }
    if summary.added > 0 {
        save(&root.join(IMPORTED), &merged)?;
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox(PathBuf);
    impl Sandbox {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "weread-history-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn no_logs_roundtrip_preserves_all_events() {
        let sandbox = Sandbox::new();
        let root = &sandbox.0;
        let input = root.join("old.json");
        let output = root.join("copy.json");
        for count in [205, 1200] {
            let mut items: Vec<_> = (0..count)
                .map(|n| json!({"stamp":n.to_string(),"book_id":"12000001","title":"同一本"}))
                .collect();
            items.extend([items[0].clone(), json!({}), json!(null), json!({"line":[]})]);
            fs::write(&input, json!({"entries":items}).to_string()).unwrap();
            let previous = load(root).unwrap().len();
            assert_eq!(
                import(root, &input).unwrap(),
                ImportSummary {
                    added: count - previous,
                    duplicate: previous + 1,
                    invalid: 3
                }
            );
            assert_eq!(load(root).unwrap().len(), count);
            assert_eq!(export(root, &output).unwrap().len(), count);
            assert_eq!(
                import(root, &output).unwrap(),
                ImportSummary {
                    added: 0,
                    duplicate: count,
                    invalid: 0
                }
            );
            assert!(!root.join("logs").exists());
        }
    }

    #[test]
    fn legacy_paths_and_json_are_stable_across_migration() {
        let sandbox = Sandbox::new();
        let root = &sandbox.0;
        let logs = root.join("logs");
        fs::create_dir(&logs).unwrap();
        let path = logs.join("desktop-12000001.log");
        let line = "DONE D:\\private\\书名-12000001.work\\book.EPUB\n";
        fs::write(&path,format!("{line}{line}DONE \"D:/private/书名-12000001/b.zip\"\nDONE {{broken\nDONE {{\"title\":\"书名\",\"total\":3}}\n")).unwrap();
        let rows = load(root).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].line, "书名 · 3 章");
        assert_eq!(rows[1].line, "书名 · 导入包");
        assert!(rows.iter().all(|r| r.book_id == "12000001"));
        let copy = root.join("out.json");
        assert_eq!(export(root, &copy).unwrap().len(), 4);
        assert_eq!(import(root, &copy).unwrap().duplicate, 4);
        let other = root.join("other");
        assert_eq!(import(&other, &copy).unwrap().added, 4);
        assert_eq!(load(&other).unwrap(), rows);
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(line.as_bytes())
            .unwrap();
        assert_eq!(load(root).unwrap().len(), 5);
    }

    #[test]
    fn private_values_are_never_persisted() {
        let sandbox = Sandbox::new();
        let root = &sandbox.0;
        let input = root.join("old.json");
        fs::write(&input,json!({"entries":[
            {"title":"安全","bookId":"token=hidden","time":"Cookie: hidden","line":"D:\\hidden\\book.epub","extra":"hidden"},
            {"title":"Bearer hidden","bookId":123,"line":"/home/hidden"},
            {"title":"wr_skey=hidden"}
        ]}).to_string()).unwrap();
        assert_eq!(import(root, &input).unwrap().invalid, 1);
        let output = root.join("copy.json");
        assert_eq!(export(root, &output).unwrap().len(), 2);
        for path in [output, root.join(IMPORTED)] {
            assert!(!fs::read_to_string(path).unwrap().contains("hidden"));
        }
    }

    #[test]
    fn protects_unrelated_files_and_damaged_store() {
        let sandbox = Sandbox::new();
        let root = &sandbox.0;
        let input = root.join("input.json");
        fs::write(&input, r#"{"entries":[{"title":"示例"}]}"#).unwrap();
        let store = root.join(IMPORTED);
        let output = root.join("other.json");
        fs::create_dir(&output).unwrap();
        assert!(export(root, &output).is_err());
        assert!(import(root, &output).is_err());
        for bad in [
            "{",
            r#"{"entries":[null]}"#,
            r#"{"entries":[{"title":"unrelated","other":true}]}"#,
            r#"{"version":2,"entries":[]}"#,
        ] {
            fs::write(&store, bad).unwrap();
            assert!(import(root, &input).is_err());
            assert!(load(root).is_err());
            assert_eq!(fs::read_to_string(&store).unwrap(), bad);
            fs::remove_file(&store).unwrap();
            import(root, &input).unwrap();
            let target = root.join("existing.json");
            fs::write(&target, bad).unwrap();
            assert!(export(root, &target).is_err());
            assert_eq!(fs::read_to_string(target).unwrap(), bad);
        }
        assert!(export(root, &store).is_err());
    }

    #[test]
    #[cfg(windows)]
    fn unreadable_log_does_not_hide_other_downloads() {
        use std::os::windows::fs::OpenOptionsExt;
        let sandbox = Sandbox::new();
        let logs = sandbox.0.join("logs");
        fs::create_dir(&logs).unwrap();
        let path = logs.join("desktop-101.log");
        fs::write(&path, r#"DONE {"title":"甲"}"#).unwrap();
        fs::write(logs.join("desktop-102.log"), r#"DONE {"title":"乙"}"#).unwrap();

        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(fs::read(&path).is_err());
        let rows = load(&sandbox.0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].book_id, "102");

        drop(lock);
        let rows = load(&sandbox.0).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.book_id == "101"));
    }

    #[test]
    #[cfg(windows)]
    fn locked_destination_survives_failed_rename() {
        use std::os::windows::fs::OpenOptionsExt;
        let sandbox = Sandbox::new();
        let path = sandbox.0.join("locked.json");
        fs::write(&path, "original").unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        assert!(core::write_private_atomic(&path, b"replacement").is_err());
        drop(lock);
        assert_eq!(fs::read_to_string(&path).unwrap(), "original");
        assert_eq!(fs::read_dir(&sandbox.0).unwrap().count(), 1);
    }

    #[test]
    fn failed_write_keeps_original_and_foreign_temp_file() {
        let sandbox = Sandbox::new();
        let root = &sandbox.0;
        let input = root.join("old.json");
        fs::write(&input, r#"{"entries":[{"title":"示例"}]}"#).unwrap();
        let store = root.join(IMPORTED);
        let original = r#"{"version":1,"entries":[]}"#;
        fs::write(&store, original).unwrap();
        let tmp = store.with_extension(format!("json.{}.tmp", std::process::id()));
        fs::write(&tmp, "other").unwrap();
        assert!(import(root, &input).is_err());
        assert_eq!(fs::read_to_string(store).unwrap(), original);
        assert_eq!(fs::read_to_string(tmp).unwrap(), "other");
    }

    #[test]
    fn safe_text_allows_slash_book_titles_but_rejects_paths_and_secrets() {
        assert!(safe_text("TCP/IP/TLS 详解"));
        assert!(safe_text("A/B/C"));
        assert!(!safe_text("C:/Users/private/book.epub"));
        assert!(!safe_text("见 /etc/passwd"));
        assert!(!safe_text("wr_skey=abcdef"));
    }
}
