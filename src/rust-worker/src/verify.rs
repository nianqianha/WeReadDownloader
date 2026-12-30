//! Offline checks for EPUBs produced by the Worker.
mod publication;
#[cfg(test)]
mod tests;

use image::{ImageFormat, ImageReader, Limits};
use publication::Publication;
use std::fs;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use weread_export_layout as layout;

#[derive(Default)]
pub struct VerifySummary {
    pub ok: usize,
    pub failed: Vec<(String, String)>,
}

fn read_dir(dir: &Path, summary: &mut VerifySummary) -> Option<fs::ReadDir> {
    fs::read_dir(dir)
        .map_err(|e| {
            summary
                .failed
                .push((dir.display().to_string(), format!("无法读取导出目录：{e}")))
        })
        .ok()
}

fn marked_epub(dir: &Path) -> Option<PathBuf> {
    let manifest = layout::metadata_json(&dir.join("manifest.json"))?;
    let id = manifest["book_id"].as_str()?;
    if id.is_empty()
        || id.starts_with('-')
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        || !layout::valid_manifest(dir, &manifest)
    {
        return None;
    }
    let path = dir.join(manifest["epub"].as_str()?);
    let meta = fs::symlink_metadata(&path).ok()?;
    (layout::plain(&meta) && meta.is_file()).then_some(path)
}

fn collect_books(dir: &Path, summary: &mut VerifySummary, books: &mut Vec<PathBuf>) {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let checkpoint_name = name.ends_with(".work") || name.starts_with("_stale-");
    let Some(entries) = read_dir(dir, summary) else {
        return;
    };
    let mut group = true;
    let mut children = Vec::new();
    let mut epubs = Vec::new();
    let mut state = false;
    for entry in entries {
        let (path, meta) = match entry.and_then(|e| Ok((e.path(), e.metadata()?))) {
            Ok(pair) => pair,
            Err(e) => {
                summary
                    .failed
                    .push((dir.display().to_string(), format!("无法读取目录项：{e}")));
                group = false;
                continue;
            }
        };
        let name = path.file_name().unwrap_or_default();
        let epub = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("epub"));
        state |= name.eq_ignore_ascii_case("state.json");
        group &= !state && !epub && !name.eq_ignore_ascii_case("manifest.json");
        if !layout::plain(&meta) {
            continue;
        }
        if meta.is_dir() {
            children.push(path);
        } else if epub {
            epubs.push(path);
        }
    }
    if group {
        // Only inspect a named manifest and its declared file at depth two.
        books.extend(children.iter().filter_map(|child| marked_epub(child)));
    } else if state || checkpoint_name {
        books.extend(marked_epub(dir));
    } else {
        // First-level legacy exports may have no manifest or a renamed EPUB.
        books.extend(epubs);
    }
}

fn plain_directory(root: &Path) -> bool {
    std::path::absolute(root).is_ok_and(|path| {
        let ancestors: Vec<_> = path.ancestors().collect();
        ancestors
            .into_iter()
            .rev()
            .all(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && layout::plain(&m)))
    })
}

pub fn verify_export_tree(root: &Path) -> VerifySummary {
    let mut summary = VerifySummary::default();
    if !plain_directory(root) {
        summary.failed.push((
            root.display().to_string(),
            "无法读取导出目录或路径包含重解析点".into(),
        ));
        return summary;
    }
    let Some(entries) = read_dir(root, &mut summary) else {
        return summary;
    };
    let mut books = Vec::new();
    for entry in entries {
        match entry.and_then(|e| Ok((e.path(), e.metadata()?))) {
            Ok((dir, meta)) if meta.is_dir() && layout::plain(&meta) => {
                collect_books(&dir, &mut summary, &mut books)
            }
            Err(e) => summary
                .failed
                .push((root.display().to_string(), format!("无法读取目录项：{e}"))),
            _ => (),
        }
    }
    books.sort();
    for epub in books {
        match verify_epub(&epub).and_then(|_| verify_export_digest(&epub)) {
            Ok(()) => summary.ok += 1,
            Err(reason) => {
                let label = epub
                    .strip_prefix(root)
                    .unwrap_or(&epub)
                    .to_string_lossy()
                    .replace('\\', "/");
                summary.failed.push((label, reason));
            }
        }
    }
    summary
}

// A replacement can itself be a valid EPUB. Only compare a digest when
// the adjacent manifest explicitly names this file. Legacy books and
// individually renamed EPUBs can still be checked for structural integrity.
fn verify_export_digest(epub: &Path) -> Result<(), String> {
    let Some(manifest) = layout::metadata_json(&epub.with_file_name("manifest.json")) else {
        return Ok(());
    };
    if manifest["epub"].as_str() == epub.file_name().and_then(|n| n.to_str())
        && !layout::digest_matches(epub, &manifest).map_err(|e| e.to_string())?
    {
        return Err("成品与导出清单的 SHA-256 不符，请检查文件是否被替换。".into());
    }
    Ok(())
}

const MIB: u64 = 1 << 20;
const TEXT_LIMIT: u64 = 16 * MIB;
const ENTRY_LIMIT: u64 = 64 * MIB;
const TOTAL_LIMIT: u64 = 1024 * MIB;
const DIRECTORY_LIMIT: u64 = 32 * MIB;

// ZipArchive builds an in-memory index before len() is available. Worker files
// fit in classic ZIP; check its fixed-size end record plus optional comment first.
fn directory_count(file: &mut fs::File) -> Result<usize, String> {
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    if len > TOTAL_LIMIT + 2 * DIRECTORY_LIMIT {
        return Err("ZIP 文件超过大小限制".into());
    }
    let mut tail = vec![0; len.min(22 + u16::MAX as u64) as usize];
    file.seek(SeekFrom::End(-(tail.len() as i64)))
        .and_then(|_| file.read_exact(&mut tail))
        .map_err(|e| format!("ZIP 目录读取失败：{e}"))?;
    let offset = tail
        .windows(22)
        .rposition(|w| w.starts_with(b"PK\x05\x06"))
        .ok_or("ZIP 缺少目录结束记录")?;
    let end = &tail[offset..];
    let count = u16::from_le_bytes([end[10], end[11]]) as usize;
    let size = u32::from_le_bytes(end[12..16].try_into().unwrap()) as u64;
    let start = u32::from_le_bytes(end[16..20].try_into().unwrap()) as u64;
    let comment = u16::from_le_bytes([end[20], end[21]]) as usize;
    if count > 50_000
        || (offset >= 20 && tail[offset - 20..offset].starts_with(b"PK\x06\x07"))
        || size > DIRECTORY_LIMIT
        || end.len() != 22 + comment
        || start + size + end.len() as u64 != len
    {
        return Err("ZIP 目录异常或超过限制".into());
    }
    Ok(count)
}

fn check_image(bytes: &[u8], format: ImageFormat) -> Result<(), String> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    limits.max_alloc = Some(256 * MIB);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|e| format!("图片损坏或超过解码限制：{e}"))?;
    Ok(())
}

fn read_entry(reader: impl Read, size: u64, limit: u64) -> Result<Vec<u8>, String> {
    if size > limit {
        return Err("超过解压大小限制".into());
    }
    let mut data = Vec::new();
    reader
        .take(size + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("解压失败：{e}"))?;
    if data.len() as u64 != size {
        return Err("实际解压大小与声明不符".into());
    }
    Ok(data)
}

pub fn verify_epub(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !plain_directory(parent)
        || !fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && layout::plain(&m))
    {
        return Err("无法打开 EPUB 或路径包含重解析点".into());
    }
    let mut file = fs::File::open(path).map_err(|e| format!("无法打开：{e}"))?;
    let count = directory_count(&mut file)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("ZIP 结构损坏：{e}"))?;
    if zip.len() != count {
        return Err("ZIP 条目重复或数量不符".into());
    }
    let mut budget = TOTAL_LIMIT;
    let mut book = Publication::default();
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|e| format!("ZIP 条目损坏：{e}"))?;
        let name = entry.name().to_owned();
        if i == 0
            && (name != "mimetype"
                || entry.header_start() != 0
                || entry.compression() != zip::CompressionMethod::Stored)
        {
            return Err("首个 ZIP 条目必须是未压缩的 mimetype".into());
        }
        if name.len() > 1024
            || name.contains(['\\', ':', '\0'])
            || name
                .trim_end_matches('/')
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            || entry.is_symlink()
        {
            return Err(format!("ZIP 条目路径异常：{name}"));
        }
        if entry.is_dir() {
            continue;
        }
        let size = entry.size();
        budget = budget.checked_sub(size).ok_or("超过 EPUB 总解压大小限制")?;
        let ext = name
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let text = matches!(
            ext.as_str(),
            "html" | "xhtml" | "opf" | "ncx" | "xml" | "css" | "svg"
        ) || name == "mimetype";
        let bytes = read_entry(entry, size, if text { TEXT_LIMIT } else { ENTRY_LIMIT })
            .map_err(|e| format!("{name}：{e}"))?;
        if text {
            let content =
                std::str::from_utf8(&bytes).map_err(|_| format!("{name} 不是有效 UTF-8"))?;
            if content.contains('\0') {
                return Err(format!("{name} 含有 NUL 字符"));
            }
            if name == "mimetype" {
                if content != "application/epub+zip" {
                    return Err("mimetype 内容错误".into());
                }
            } else if ext != "css" {
                book.parse(&name, &ext, content)
                    .map_err(|e| format!("{name}：{e}"))?;
            }
        } else if let Some(format) = ImageFormat::from_extension(&ext).filter(|f| {
            matches!(
                f,
                ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
            )
        }) {
            check_image(&bytes, format).map_err(|e| format!("{name}：{e}"))?;
            book.images.insert(name.clone(), format.to_mime_type());
        }
        book.files.insert(name);
    }
    book.validate()
}
