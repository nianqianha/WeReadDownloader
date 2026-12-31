//! Identify exports by Worker metadata. A displayable book is not necessarily
//! safe to remove. Never recursively remove an arbitrary output subdirectory.
use crate::core;
use crate::local_list::ReadRequest;
use layout::{metadata_json, plain, single_link};
use serde_json::Value;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use weread_export_layout as layout;

const GUARD: &str = ".export-lock-guard";
const MAX_FILES: usize = 50_000;
const MB: f64 = 1_048_576.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExportKind {
    Done,
    Partial,
    Stale,
    Incomplete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    relative: PathBuf,
    dir: bool,
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Inventory(Option<Arc<[Entry]>>);

#[derive(Clone, Debug)]
pub(crate) struct ExportRow {
    pub name: String,
    pub book_id: String,
    pub kind: ExportKind,
    pub path: PathBuf,
    pub size_mb: f64,
    pub verifiable: bool,
    pub mtime: SystemTime,
    pub inventory: Inventory,
}

impl ExportRow {
    pub fn removable(&self) -> bool {
        self.inventory.0.is_some()
    }

    pub fn reclaimable(&self) -> bool {
        self.removable() && matches!(self.kind, ExportKind::Partial | ExportKind::Stale)
    }

    pub fn thoughts_mb(&self) -> Option<f64> {
        if self.kind != ExportKind::Done {
            return None;
        }
        self.inventory
            .0
            .as_ref()?
            .iter()
            .find(|e| e.relative == Path::new("reviews.jsonl"))
            .map(|e| e.len as f64 / MB)
    }
}

// Only for legacy paths in download logs. A numeric suffix does not grant
// ownership and cannot override a book_id from the manifest.
pub(crate) fn export_book_id(name: &str) -> String {
    let base = name.strip_suffix(".work").unwrap_or(name);
    base.rsplit_once('-')
        .map(|(_, id)| id)
        .filter(|id| id.bytes().all(|c| c.is_ascii_digit()))
        .unwrap_or_default()
        .to_owned()
}

fn plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| plain(&m) && m.is_dir())
}

fn plain_root(path: &Path) -> bool {
    std::path::absolute(path).is_ok_and(|absolute| absolute.ancestors().all(plain_dir))
}

pub(crate) fn contained_export_path(path: &Path, root: &Path) -> Option<PathBuf> {
    if !plain_root(root) || path == root {
        return None;
    }
    let mut cur = root.to_path_buf();
    for component in path.strip_prefix(root).ok()?.components() {
        let Component::Normal(part) = component else {
            return None;
        };
        cur.push(part);
        if !plain(&fs::symlink_metadata(&cur).ok()?) {
            return None;
        }
    }
    let real = fs::canonicalize(&cur).ok()?;
    let base = fs::canonicalize(root).ok()?;
    (real != base && real.starts_with(base)).then_some(cur)
}

fn marker_id(marker: &Value) -> Option<&str> {
    marker
        .get("book_id")?
        .as_str()
        .filter(|id| core::is_valid_book_id(id))
}

fn epub_name(name: &str) -> bool {
    !name.contains(['\\', '/', ':']) && name.to_ascii_lowercase().ends_with(".epub")
}

// DONE comes from a child process. Only trust a matching, materialized Worker
// artifact, including for resumed exports in a nested directory.
pub(crate) fn completed_epub(path: &Path, root: &Path, book_id: &str) -> Option<PathBuf> {
    let path = contained_export_path(path, root)?;
    let dir = path.parent()?;
    let name = path.file_name()?.to_str()?;
    if dir == root || !epub_name(name) {
        return None;
    }
    let manifest = metadata_json(&dir.join("manifest.json"))?;
    if marker_id(&manifest)? != book_id || !single_link(&dir.join("manifest.json")).ok()? {
        return None;
    }
    (layout::matches_epub(&path, &manifest) && layout::digest_matches(&path, &manifest).ok()?)
        .then_some(path)
}

// A refresh can be interrupted even inside a large checkpoint. Cleanup
// always re-reads contents under the guard and cannot be interrupted here.
#[derive(Clone, Copy)]
enum Inspection<'a> {
    Scan(&'a ReadRequest),
    Cleanup,
}

impl Inspection<'_> {
    fn cancelled(self) -> bool {
        matches!(self, Self::Scan(request) if request.cancelled())
    }
}

fn snapshot(
    dir: &Path,
    kind: ExportKind,
    marker: &Value,
    mode: Inspection<'_>,
) -> Option<Arc<[Entry]>> {
    let verify_digests = matches!(mode, Inspection::Cleanup);
    let workspace = if kind == ExportKind::Done {
        if !layout::valid_manifest(dir, marker) {
            return None;
        }
        None
    } else {
        Some(layout::Workspace::read(dir, marker)?)
    };
    let mut entries = Vec::new();
    let mut pending = vec![String::new()];
    while let Some(parent) = pending.pop() {
        for entry in fs::read_dir(dir.join(&parent)).ok()? {
            if mode.cancelled() {
                return None;
            }
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            // FindFirstFile can cache the creation timestamp for a recently
            // populated NTFS directory. Query the path for a fresh snapshot.
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            if entries.len() >= MAX_FILES
                || !plain(&meta)
                || meta.is_file()
                    && (meta.permissions().readonly() || !single_link(&entry.path()).ok()?)
            {
                return None;
            }
            if let Some(work) = &workspace {
                if meta.is_dir() {
                    if !parent.is_empty() || !layout::work_subdir(&name) {
                        return None;
                    }
                    pending.push(name.clone());
                } else if !work.allows(dir, &parent, &name) {
                    return None;
                } else if verify_digests && parent == "images" {
                    if let Some(record) = marker["image_files"].get(&name) {
                        if record["sha256"] != layout::file_digest(&entry.path()).ok()? {
                            return None;
                        }
                    }
                }
            } else {
                if meta.is_dir() || !layout::package_file(dir, &name, marker) {
                    return None;
                }
                if marker["epub"] == name
                    && (!layout::matches_epub(&entry.path(), marker)
                        || verify_digests && !layout::digest_matches(&entry.path(), marker).ok()?)
                {
                    return None;
                }
            }
            entries.push(Entry {
                relative: Path::new(&parent).join(name),
                dir: meta.is_dir(),
                len: meta.len(),
                modified: meta.modified().ok()?,
                created: meta.created().ok(),
            });
        }
    }
    entries.sort_unstable_by(|a, b| a.relative.cmp(&b.relative));
    Some(entries.into())
}

fn work_sibling(path: &Path) -> PathBuf {
    let mut work = path.as_os_str().to_owned();
    work.push(".work");
    PathBuf::from(work)
}

fn inspect_inner(path: &Path, mode: Inspection<'_>) -> Option<ExportRow> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !plain(&meta) || !meta.is_dir() {
        return None;
    }
    let name = path.file_name()?.to_str()?.to_string();
    let manifest = metadata_json(&path.join("manifest.json"));
    let work = manifest.is_none() && (name.ends_with(".work") || name.starts_with("_stale-"));
    let marker = if work {
        metadata_json(&path.join("state.json"))
    } else {
        manifest
    };
    let id = marker.as_ref().and_then(marker_id);
    let mut size = 0;
    let mut has_epub = false;
    let mut matching = false;
    for item in fs::read_dir(path).ok()?.take(MAX_FILES) {
        if mode.cancelled() {
            return None;
        }
        let file = item.ok()?;
        let m = fs::symlink_metadata(file.path()).ok()?;
        if plain(&m) && m.is_file() {
            size += m.len();
            if let Some(n) = file.file_name().to_str().filter(|n| epub_name(n)) {
                has_epub = true;
                matching |= marker.as_ref().is_some_and(|v| v["epub"] == n) && m.len() > 0;
            }
        }
    }
    let kind = if work {
        id?;
        if name.starts_with("_stale-") {
            ExportKind::Stale
        } else {
            ExportKind::Partial
        }
    } else if matching || (has_epub && id.is_none()) {
        ExportKind::Done
    } else if id.is_some() {
        ExportKind::Incomplete
    } else {
        return None;
    };
    let lock_dir = if work {
        path.to_path_buf()
    } else {
        work_sibling(path)
    };
    let files = id.and_then(|id| {
        if kind == ExportKind::Incomplete {
            return None;
        }
        let _guard = match mode {
            Inspection::Cleanup => None,
            Inspection::Scan(request) => {
                let permit = request.enter_guard()?;
                lock_if_present(&lock_dir, id)
                    .ok()?
                    .map(|file| (file, permit))
            }
        };
        snapshot(path, kind, marker.as_ref()?, mode)
    });
    if let Some(entries) = &files {
        size = entries.iter().map(|e| e.len).sum();
    }
    Some(ExportRow {
        name,
        kind,
        book_id: id.unwrap_or_default().to_owned(),
        size_mb: size as f64 / MB,
        verifiable: !work && has_epub,
        path: path.to_path_buf(),
        mtime: meta.modified().ok()?,
        inventory: Inventory(files),
    })
}

// A user may group finished exports or resumable downloads one level down.
// Only descend into ordinary containers. Never treat their contents as ours
// unless the inner directory has Worker metadata.
fn container(path: &Path, mode: Inspection<'_>) -> bool {
    if mode.cancelled() || !plain_dir(path) {
        return false;
    }
    let Ok(items) = fs::read_dir(path) else {
        return false;
    };
    for item in items {
        if mode.cancelled() {
            return false;
        }
        let Ok(item) = item else {
            return false;
        };
        let name = item.file_name();
        if name == "manifest.json" || name == "state.json" || name.to_str().is_some_and(epub_name) {
            return false;
        }
    }
    true
}

fn nested_book(path: &Path) -> bool {
    if !plain_dir(path) {
        return false;
    }
    if let Some(m) = metadata_json(&path.join("manifest.json")) {
        return marker_id(&m).is_some() && layout::valid_manifest(path, &m);
    }
    metadata_json(&path.join("state.json")).is_some_and(|m| marker_id(&m).is_some())
}

pub(crate) fn scan_exports(root: &Path, cancel: &ReadRequest) -> Result<Vec<ExportRow>, String> {
    let mode = Inspection::Scan(cancel);
    let mut rows = Vec::new();
    if !plain_root(root) {
        // The default directory is created on the first download.
        if root == core::default_output_dir()
            && fs::symlink_metadata(root).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return Ok(rows);
        }
        return Err("无法访问下载目录，请在设置中检查路径及目录权限。".into());
    }
    let failed = |e: io::Error| format!("无法读取下载目录：{e}");
    for entry in fs::read_dir(root).map_err(failed)? {
        if mode.cancelled() {
            return Ok(Vec::new());
        }
        let entry = entry.map_err(failed)?;
        let path = entry.path();
        if let Some(row) = inspect_inner(&path, mode) {
            rows.push(row);
        } else if container(&path, mode) {
            for item in fs::read_dir(&path).into_iter().flatten().flatten() {
                if mode.cancelled() {
                    return Ok(Vec::new());
                }
                if !nested_book(&item.path()) {
                    continue;
                }
                if let Some(mut row) = inspect_inner(&item.path(), mode) {
                    row.name = format!("{}/{}", entry.file_name().to_string_lossy(), row.name);
                    rows.push(row);
                }
            }
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.mtime));
    Ok(rows)
}

fn lock_if_present(dir: &Path, id: &str) -> io::Result<Option<File>> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if plain(&m) && m.is_dir() => {}
        _ => return Err(io::Error::other("断点目录无效")),
    }
    let file = if layout::check_guard(dir)? {
        let file = File::options()
            .read(true)
            .write(true)
            .open(dir.join(GUARD))?;
        file.try_lock()
            .map_err(|_| io::Error::other("下载正在运行"))?;
        Some(file)
    } else {
        None
    };
    if layout::stale_lock(dir, id)? && file.is_none() {
        return Err(io::Error::other("无法确认断点锁的归属"));
    }
    Ok(file)
}

// Deny renames of the directories while removing individual files on Windows.
#[cfg(windows)]
fn pin_dir(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = File::options()
        .read(true)
        .share_mode(3)
        .custom_flags(0x0200_0000 | 0x0020_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
        .open(path)?;
    if !plain(&file.metadata()?) || !file.metadata()?.is_dir() {
        return Err(io::Error::other("目录已改变"));
    }
    Ok(file)
}

#[cfg(not(windows))]
fn pin_dir(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub(crate) fn remove_export(root: &Path, row: &ExportRow, thoughts_only: bool) -> io::Result<()> {
    let changed = || io::Error::other("文件已改变或归属不明确，请刷新后检查");
    if !plain_root(root)
        || contained_export_path(&row.path, root).is_none()
        || !row.removable()
        || (thoughts_only && row.thoughts_mb().is_none())
    {
        return Err(changed());
    }
    let _root = pin_dir(root)?;
    let parent = row.path.parent().ok_or_else(changed)?;
    let _group = if parent == root {
        None
    } else {
        if parent.parent() != Some(root) {
            return Err(changed());
        }
        let group = pin_dir(parent)?;
        if !container(parent, Inspection::Cleanup) || !nested_book(&row.path) {
            return Err(changed());
        }
        Some(group)
    };
    let pinned = pin_dir(&row.path)?;
    let workspace = if row.kind == ExportKind::Done {
        work_sibling(&row.path)
    } else {
        row.path.clone()
    };
    let guard = lock_if_present(&workspace, &row.book_id)?;
    let now = inspect_inner(&row.path, Inspection::Cleanup).ok_or_else(changed)?;
    if now.kind != row.kind
        || now.book_id != row.book_id
        || now.mtime != row.mtime
        || now.inventory != row.inventory
    {
        return Err(changed());
    }
    let files = now.inventory.0.ok_or_else(changed)?;
    let count = std::cell::Cell::new(0_usize);
    let failure = |path: &Path, error: io::Error| {
        let relative = path.strip_prefix(&row.path).unwrap_or(path);
        let file = if relative.as_os_str().is_empty() {
            row.name.clone()
        } else {
            relative.display().to_string()
        };
        io::Error::new(
            error.kind(),
            format!(
                "已移除 {} 个文件，无法移除 {}。{}",
                count.get(),
                file,
                error
            ),
        )
    };
    let remove = |item: &Entry| -> io::Result<()> {
        let path = row.path.join(&item.relative);
        let m = fs::symlink_metadata(&path).map_err(|e| failure(&path, e))?;
        if !plain(&m)
            || !m.is_file()
            || m.len() != item.len
            || m.modified().map_err(|e| failure(&path, e))? != item.modified
            || m.created().ok() != item.created
            || !single_link(&path).map_err(|e| failure(&path, e))?
        {
            return Err(failure(&path, changed()));
        }
        fs::remove_file(&path).map_err(|e| failure(&path, e))?;
        count.set(count.get() + 1);
        Ok(())
    };
    if thoughts_only {
        return remove(
            files
                .iter()
                .find(|e| e.relative == Path::new("reviews.jsonl"))
                .ok_or_else(changed)?,
        );
    }
    // Keep the marker and lock until the other managed files are gone.
    let marker = if row.kind == ExportKind::Done {
        "manifest.json"
    } else {
        "state.json"
    };
    let mut dirs = Vec::new();
    for entry in files.iter().filter(|e| e.dir) {
        let path = row.path.join(&entry.relative);
        dirs.push((pin_dir(&path)?, path));
    }
    // A file opened without FILE_SHARE_DELETE may appear later in the
    // inventory. Check the whole set before deleting the first payload.
    #[cfg(windows)]
    for item in files.iter().filter(|item| !item.dir) {
        use std::os::windows::fs::OpenOptionsExt;
        let path = row.path.join(&item.relative);
        let _permission = File::options()
            .access_mode(0x0001_0000) // DELETE
            .custom_flags(0x0020_0000) // OPEN_REPARSE_POINT
            .open(&path)
            .map_err(|e| failure(&path, e))?;
    }
    for item in files
        .iter()
        .filter(|e| !e.dir && e.relative != Path::new(marker) && e.relative != Path::new(GUARD))
    {
        remove(item)?;
    }
    for (handle, path) in dirs {
        drop(handle);
        fs::remove_dir(&path).map_err(|e| failure(&path, e))?;
    }
    remove(
        files
            .iter()
            .find(|e| e.relative == Path::new(marker))
            .ok_or_else(changed)?,
    )?;
    if row.kind != ExportKind::Done && guard.is_some() {
        remove(
            files
                .iter()
                .find(|e| e.relative == Path::new(GUARD))
                .ok_or_else(changed)?,
        )?;
    }
    drop(guard);
    drop(pinned);
    fs::remove_dir(&row.path).map_err(|e| failure(&row.path, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scan(root: &Path) -> Vec<ExportRow> {
        scan_exports(root, &ReadRequest::default()).unwrap()
    }

    fn inspect(path: &Path) -> Option<ExportRow> {
        inspect_inner(path, Inspection::Scan(&ReadRequest::default()))
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "weread-scan-{}-{}",
                std::process::id(),
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn work(&self) -> PathBuf {
            let dir = self.0.join("测试-77.work");
            fs::create_dir_all(dir.join("images")).unwrap();
            fs::write(dir.join("state.json"),json!({"version":1,"book_id":"77","title":"测试","completed":0,"total":1,"chapter_uids":["42"]}).to_string()).unwrap();
            for file in [
                GUARD,
                "images/42-test.png",
                "chapter-uid-42.body",
                "chapter-uid-42.json",
            ] {
                fs::write(dir.join(file), b"").unwrap();
            }
            fs::write(
                dir.join("chapter-uid-42.body"),
                r#"<img src="../images/42-test.png" />"#,
            )
            .unwrap();
            dir
        }
        fn done(&self) -> PathBuf {
            let dir = self.0.join("测试-77");
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("manifest.json"),json!({"version":1,"book_id":"77","title":"测试","review_file":"reviews.jsonl","chapters":[],"epub":"测试.epub","epub_size":24}).to_string()).unwrap();
            fs::write(dir.join("测试.epub"), b"PK\x03\x0412345678901234567890").unwrap();
            fs::write(dir.join("reviews.jsonl"), "{}\n").unwrap();
            dir
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    #[test]
    fn renamed_paused_export_and_legacy_files_are_cleanable() {
        let fx = Fixture::new();
        let work = fx.0.join("改名.work");
        fs::rename(fx.work(), &work).unwrap();
        for sub in ["incoming", "appendix-bodies", "publish"] {
            fs::create_dir(work.join(sub)).unwrap();
        }
        for file in [
            "reviews.jsonl.part",
            "book.epub.part",
            "chapter-uid-42.css.part",
            "chapter-00001.body",
            "chapter-00001.css",
            "incoming/42.archive.part",
            "incoming/42-remote-0123456789abcdef.part",
            "appendix-bodies/chapter-42.body",
            "appendix-bodies/.chapter-42.body.tmp-123-456-0",
            ".state.json.tmp-78-345-0",
            "publish/.manifest.json.tmp-1-2-3",
        ] {
            fs::write(work.join(file), "").unwrap();
        }
        fs::write(
            work.join("chapter-00001.json"),
            r#"{"chapter_uid":"42","reviews":[]}"#,
        )
        .unwrap();
        let row = inspect(&work).unwrap();
        assert!(row.reclaimable());
        for file in [
            "other.epub.part",
            "chapter-00002.body",
            "incoming/42-remote-personal.part",
            "incoming/43.archive.part",
            "images/43-holiday.jpg",
            "images/42-family.jpg",
            "publish/keep.txt",
        ] {
            let p = work.join(file);
            fs::write(&p, "keep").unwrap();
            assert!(!inspect(&work).unwrap().removable(), "{file}");
            assert!(remove_export(&fx.0, &row, false).is_err());
            assert_eq!(fs::read_to_string(&p).unwrap(), "keep");
            fs::remove_file(p).unwrap();
        }
        fs::write(
            work.join("state.json"),
            r#"{"book_id":"77","want_thoughts":true,"want_underlines":false}"#,
        )
        .unwrap();
        fs::remove_file(work.join("chapter-uid-42.json")).unwrap();
        let row = inspect(&work).unwrap();
        assert!(row.reclaimable());
        remove_export(&fx.0, &row, false).unwrap();
        assert!(!work.exists());
    }

    #[test]
    fn same_size_replacements_are_preserved_when_checksums_are_available() {
        let fx = Fixture::new();
        let done = fx.done();
        let epub = done.join("测试.epub");
        let manifest = done.join("manifest.json");
        let mut m = metadata_json(&manifest).unwrap();
        m["epub_sha256"] = json!(layout::file_digest(&epub).unwrap());
        fs::write(&manifest, m.to_string()).unwrap();
        assert!(completed_epub(&epub, &fx.0, "77").is_some());
        fs::write(&epub, b"PK\x03\x0492345678901234567890").unwrap();
        let row = inspect(&done).unwrap();
        assert!(row.removable());
        assert!(completed_epub(&epub, &fx.0, "77").is_none());
        assert!(remove_export(&fx.0, &row, false).is_err());
        assert!(epub.is_file() && done.join("reviews.jsonl").is_file());

        let work = fx.work();
        let image = work.join("images/42-test.png");
        let state = work.join("state.json");
        let mut marker = metadata_json(&state).unwrap();
        fs::write(&image, "old").unwrap();
        let digest = layout::file_digest(&image).unwrap();
        fs::write(&image, "new").unwrap();
        marker["image_files"] = json!({"42-test.png":{
            "stamp":layout::image_stamp(&image).unwrap(),"sha256":digest
        }});
        fs::write(&state, marker.to_string()).unwrap();
        let row = inspect(&work).unwrap();
        assert!(row.reclaimable());
        assert!(remove_export(&fx.0, &row, false).is_err());
        assert_eq!(fs::read_to_string(&image).unwrap(), "new");
        assert!(state.is_file() && work.join("chapter-uid-42.body").is_file());
    }

    #[test]
    fn stale_lock_needs_a_free_guard_and_a_matching_dead_owner() {
        let fx = Fixture::new();
        let work = fx.work();
        let done = fx.done();
        let lock = work.join("export.lock");
        let payload = |id: &str, pid: u32| json!({"book_id":id,"pid":pid,"started":1}).to_string();
        for data in [
            payload("77", std::process::id()),
            payload("88", 99999999),
            "{}".to_owned(),
        ] {
            fs::write(&lock, data).unwrap();
            assert!(scan(&fx.0).iter().all(|r| !r.removable()));
        }
        fs::write(&lock, payload("77", 99999999)).unwrap();
        let row = inspect(&work).unwrap();
        assert!(row.reclaimable() && inspect(&done).unwrap().removable());
        let guard = File::options()
            .read(true)
            .write(true)
            .open(work.join(GUARD))
            .unwrap();
        guard.try_lock().unwrap();
        assert!(scan(&fx.0).iter().all(|r| !r.removable()));
        assert!(remove_export(&fx.0, &row, false).is_err());
        drop(guard);
        remove_export(&fx.0, &row, false).unwrap();
        assert!(done.join("测试.epub").is_file());
    }

    #[test]
    fn hardlinks_and_invalid_bundle_prevent_cleanup() {
        let fx = Fixture::new();
        let done = fx.done();
        let row = inspect(&done).unwrap();
        fs::hard_link(done.join("reviews.jsonl"), fx.0.join("other")).unwrap();
        assert!(remove_export(&fx.0, &row, true).is_err());
        fs::remove_file(fx.0.join("other")).unwrap();
        fs::write(done.join("bundle.json"), r#"{"reviews":"notes.txt"}"#).unwrap();
        assert!(!inspect(&done).unwrap().removable());
        fs::write(
            done.join("bundle.json"),
            json!({"manifest":"manifest.json","reviews":"reviews.jsonl","epub":"测试.epub"})
                .to_string(),
        )
        .unwrap();
        fs::write(
            done.join("manifest.json"),
            json!({"book_id":"77","chapters":[],"epub":"测试.epub"}).to_string(),
        )
        .unwrap();
        assert!(inspect(&done).unwrap().removable());
    }

    #[test]
    fn grouped_books_can_be_cleaned_without_removing_the_container() {
        let fx = Fixture::new();
        let group = fx.0.join("分组");
        fs::create_dir(&group).unwrap();
        fs::write(group.join("笔记.txt"), "keep").unwrap();
        let book = group.join("成品.work");
        fs::rename(fx.done(), &book).unwrap();
        let pending = group.join("测试-77.work");
        fs::rename(fx.work(), &pending).unwrap();
        let other = group.join("个人藏书");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("个人.epub"), "keep").unwrap();
        let rows = scan(&fx.0);
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row.book_id, "77");
            assert!(row.name.starts_with("分组/"));
            assert_eq!(row.verifiable, row.kind == ExportKind::Done);
            remove_export(&fx.0, &row, false).unwrap();
        }
        assert!(group.join("笔记.txt").is_file() && other.join("个人.epub").is_file());
        assert!(!pending.exists() && !book.exists());
    }

    #[test]
    fn changed_epub_name_allows_verification_but_never_removal() {
        let fx = Fixture::new();
        let book = fx.done();
        fs::rename(book.join("测试.epub"), book.join("重命名.EPUB")).unwrap();
        let row = inspect(&book).unwrap();
        assert!(row.verifiable && !row.removable());
        assert_eq!(row.kind, ExportKind::Incomplete);
    }

    #[cfg(windows)]
    #[test]
    fn locked_last_file_prevents_a_partial_cleanup() {
        use std::os::windows::fs::OpenOptionsExt;
        let fx = Fixture::new();
        let book = fx.done();
        let row = inspect(&book).unwrap();
        let locked = File::options()
            .read(true)
            .share_mode(1)
            .open(book.join("测试.epub"))
            .unwrap();
        let err = remove_export(&fx.0, &row, false).unwrap_err();
        assert!(err.to_string().contains("测试.epub"));
        assert!(book.join("manifest.json").exists() && book.join("reviews.jsonl").exists());
        drop(locked);
        remove_export(&fx.0, &row, false).unwrap();
    }

    #[test]
    fn clean_only_owned_checkpoints() {
        let fx = Fixture::new();
        let root = &fx.0;
        for name in [
            "个人资料",
            "_stale-普通-12",
            "假断点-34.work",
            "缺数据-77.work",
        ] {
            let p = root.join(name);
            fs::create_dir(&p).unwrap();
            fs::write(p.join("keep.txt"), "私有").unwrap();
        }
        fs::write(
            root.join("缺数据-77.work/state.json"),
            r#"{"book_id":"77"}"#,
        )
        .unwrap();
        fs::write(root.join("a.txt"), "root").unwrap();
        let work = fx.work();
        let done = fx.done();
        let rows = scan(root);
        let reclaimable: Vec<_> = rows.iter().filter(|r| r.reclaimable()).collect();
        assert_eq!(reclaimable.len(), 1);
        remove_export(root, reclaimable[0], false).unwrap();
        assert!(!work.exists());
        assert!(root.join("a.txt").is_file() && done.join("测试.epub").is_file());
        for name in [
            "个人资料",
            "_stale-普通-12",
            "假断点-34.work",
            "缺数据-77.work",
        ] {
            assert!(root.join(name).join("keep.txt").is_file());
        }
    }
    #[test]
    fn recheck_inventory_and_do_not_touch_new_or_unrecognized_files() {
        let fx = Fixture::new();
        let work = fx.work();
        let row = inspect(&work).unwrap();
        fs::write(work.join("images/private.jpg"), "keep").unwrap();
        assert!(remove_export(&fx.0, &row, false).is_err());
        assert!(!inspect(&work).unwrap().removable());
        assert!(work.join("state.json").is_file());
        fs::remove_file(work.join("images/private.jpg")).unwrap();
        let row = inspect(&work).unwrap();
        fs::write(work.join("chapter-uid-42.body"), "new").unwrap();
        assert!(remove_export(&fx.0, &row, false).is_err());
        let dir = fx.done();
        let book = inspect(&dir).unwrap();
        fs::write(dir.join("personal.weread.zip"), "keep").unwrap();
        for thoughts in [true, false] {
            assert!(remove_export(&fx.0, &book, thoughts).is_err());
        }
        assert!(dir.join("reviews.jsonl").is_file());
        assert!(dir.join("personal.weread.zip").is_file());
    }
    #[test]
    fn respects_worker_guard_and_lock_for_both_directories() {
        let fx = Fixture::new();
        let work = fx.work();
        let done = fx.done();
        let rows = scan(&fx.0);
        assert_eq!(rows.len(), 2);
        let guard = File::options()
            .write(true)
            .read(true)
            .open(work.join(GUARD))
            .unwrap();
        guard.try_lock().unwrap();
        for row in &rows {
            assert!(remove_export(&fx.0, row, false).is_err());
        }
        drop(guard);
        fs::write(work.join("export.lock"), "{}").unwrap();
        for row in scan(&fx.0) {
            assert!(!row.removable());
        }
        assert!(done.join("测试.epub").is_file());
    }
    #[test]
    fn manifest_survives_rename_and_thoughts_are_separate() {
        let fx = Fixture::new();
        let done = fx.done();
        let dir = fx.0.join("新标题");
        fs::rename(done, &dir).unwrap();
        let row = inspect(&dir).unwrap();
        assert_eq!(row.book_id, "77");
        assert_eq!(row.kind, ExportKind::Done);
        let epub = dir.join("测试.epub");
        assert!(completed_epub(&epub, &fx.0, "77").is_some());
        assert!(completed_epub(&epub, &fx.0, "78").is_none());
        assert!(completed_epub(&dir.join("reviews.jsonl"), &fx.0, "77").is_none());
        assert!(!row.reclaimable());
        assert!(remove_export(&dir, &row, true).is_err());
        remove_export(&fx.0, &row, true).unwrap();
        assert!(!dir.join("reviews.jsonl").exists());
        assert!(epub.is_file());
        let fresh = inspect(&dir).unwrap();
        assert!(fresh.thoughts_mb().is_none());
        remove_export(&fx.0, &fresh, false).unwrap();
        assert!(!dir.exists());
    }
    #[test]
    fn unidentified_epub_can_be_verified_but_not_deleted() {
        let fx = Fixture::new();
        let done = fx.done();
        fs::write(done.join("manifest.json"), "[bad").unwrap();
        let row = inspect(&done).unwrap();
        assert_eq!(row.kind, ExportKind::Done);
        assert!(row.book_id.is_empty());
        assert!(remove_export(&fx.0, &row, false).is_err());
        assert!(remove_export(&fx.0, &row, true).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn recheck_ancestors_before_cleanup() {
        use std::os::windows::process::CommandExt;
        let fx = Fixture::new();
        let real = fx.0.join("real");
        let root = fx.0.join("parent/output");
        fs::create_dir_all(&root).unwrap();
        let dir = root.join("Title-77.work");
        fs::rename(fx.work(), &dir).unwrap();
        let row = inspect(&dir).unwrap();
        assert!(row.reclaimable());
        fs::rename(fx.0.join("parent"), &real).unwrap();
        let result = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(fx.0.join("parent"))
            .arg(&real)
            .creation_flags(0x08000000)
            .output()
            .unwrap();
        assert!(result.status.success());
        assert!(scan_exports(&root, &ReadRequest::default()).is_err());
        assert!(contained_export_path(&dir, &root).is_none());
        assert!(remove_export(&root, &row, false).is_err());
        assert!(real.join("output/Title-77.work/state.json").is_file());
        fs::remove_dir(fx.0.join("parent")).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn reject_junctions_even_within_the_output_dir() {
        use std::os::windows::process::CommandExt;
        let fx = Fixture::new();
        let work = fx.work();
        let done = fx.done();
        for target in [fx.0.join("alias"), work.join("incoming")] {
            // Create a real directory junction on NTFS, without developer mode.
            let status = std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(&target)
                .arg(&done)
                .creation_flags(0x08000000)
                .output()
                .unwrap();
            assert!(status.status.success());
            assert!(inspect(&target).is_none());
            assert!(contained_export_path(&target.join("测试.epub"), &fx.0).is_none());
        }
        assert!(!inspect(&work).unwrap().removable());
        assert!(done.join("测试.epub").is_file());
    }
}
