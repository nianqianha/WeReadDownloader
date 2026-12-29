// Lightweight offline EPUB checks used by the GUI's "校验 EPUB" entry.
use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub struct VerifySummary {
    pub ok: usize,
    pub failed: Vec<(String, String)>,
}

pub fn verify_export_tree(root: &Path) -> VerifySummary {
    let mut summary = VerifySummary {
        ok: 0,
        failed: Vec::new(),
    };
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(e) => {
            summary
                .failed
                .push((root.display().to_string(), format!("无法读取导出目录：{e}")));
            return summary;
        }
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let kind = entry.file_type().ok()?;
            if kind.is_dir() && !kind.is_symlink() {
                Some(entry.path())
            } else {
                None
            }
        })
        .collect();
    dirs.sort();
    for dir in dirs {
        let name = dir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if name.ends_with(".work") || name.starts_with("_stale-") {
            continue;
        }
        let Ok(children) = fs::read_dir(&dir) else {
            continue;
        };
        let epubs: Vec<PathBuf> = children
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("epub"))
                    .unwrap_or(false)
            })
            .collect();
        for epub in epubs {
            let label = format!(
                "{}/{}",
                name,
                epub.file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default()
            );
            match verify_epub(&epub) {
                Ok(()) => summary.ok += 1,
                Err(reason) => summary.failed.push((label, reason)),
            }
        }
    }
    summary
}

fn is_text_entry(name: &str) -> bool {
    name == "mimetype"
        || name.ends_with(".xhtml")
        || name.ends_with(".html")
        || name.ends_with(".opf")
        || name.ends_with(".ncx")
        || name.ends_with(".xml")
        || name.ends_with(".css")
}

pub fn verify_epub(path: &Path) -> Result<(), String> {
    let file = fs::File::open(path).map_err(|e| format!("无法打开：{e}"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("ZIP 结构损坏：{e}"))?;
    let mut names: HashSet<String> = HashSet::new();
    let mut texts: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("ZIP 条目损坏：{e}"))?;
        let name = entry.name().to_string();
        if name.contains("..") {
            return Err(format!("ZIP 条目路径异常：{name}"));
        }
        if is_text_entry(&name) {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| format!("{name} 解压失败：{e}"))?;
            texts.push((name.clone(), buf));
        }
        names.insert(name);
    }
    if !names.contains("META-INF/container.xml") {
        return Err("缺少 META-INF/container.xml".into());
    }
    if !names.contains("OEBPS/content.opf") {
        return Err("缺少 OEBPS/content.opf".into());
    }
    if !names.contains("OEBPS/nav.xhtml") {
        return Err("缺少 OEBPS/nav.xhtml".into());
    }
    let mut opf_text = String::new();
    let mut nav_text = String::new();
    let img_re = Regex::new(r#"\.\./images/([^"' )>]+)"#).unwrap();
    for (name, buf) in &texts {
        let text = std::str::from_utf8(buf).map_err(|_| format!("{name} 不是有效 UTF-8"))?;
        if text.contains('\0') {
            return Err(format!("{name} 含有 NUL 字符"));
        }
        if name == "mimetype" && text != "application/epub+zip" {
            return Err("mimetype 内容不是 application/epub+zip".into());
        }
        if name.ends_with(".xhtml") || name.ends_with(".html") {
            if !text.contains("<html") || !text.contains("</html>") {
                return Err(format!("{name} 缺少完整 html 结构"));
            }
            for cap in img_re.captures_iter(text) {
                let target = cap.get(1).map(|m| m.as_str()).unwrap_or("");
                let target = target.split(['#', '?']).next().unwrap_or(target);
                if !target.is_empty() && !names.contains(&format!("OEBPS/images/{target}")) {
                    return Err(format!("{name} 引用的图片缺失：{target}"));
                }
            }
        } else if name.ends_with(".opf") {
            if !text.contains("<package") || !text.contains("</package>") {
                return Err("content.opf 缺少完整 package 结构".into());
            }
            if name == "OEBPS/content.opf" {
                opf_text = text.to_string();
            }
        } else if name.ends_with(".ncx") && (!text.contains("<ncx") || !text.contains("</ncx>")) {
            return Err(format!("{name} 缺少完整 ncx 结构"));
        }
    }
    if let Some((_, buf)) = texts.iter().find(|(name, _)| name == "OEBPS/nav.xhtml") {
        nav_text = std::str::from_utf8(buf)
            .map_err(|_| "OEBPS/nav.xhtml 不是有效 UTF-8".to_string())?
            .to_string();
    }
    if nav_text.is_empty() || !nav_text.contains("<html") || !nav_text.contains("</html>") {
        return Err("nav.xhtml 缺少完整 html 结构".into());
    }
    let href_re = Regex::new(r#"href="([^"]+)""#).unwrap();
    for cap in href_re.captures_iter(&opf_text) {
        let href = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let href = href.split('#').next().unwrap_or(href);
        if href.is_empty() || href.starts_with("http://") || href.starts_with("https://") {
            continue;
        }
        let path = format!("OEBPS/{}", href.trim_start_matches('/'));
        if !names.contains(&path) {
            return Err(format!("manifest 引用的文件缺失：{href}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn build_epub(path: &Path, broken: bool) {
        let file = fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(file);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        z.start_file("mimetype", stored).unwrap();
        z.write_all(b"application/epub+zip").unwrap();
        z.start_file("META-INF/container.xml", deflated).unwrap();
        z.write_all(b"<container/>").unwrap();
        z.start_file("OEBPS/content.opf", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf"><manifest><item id="nav" href="nav.xhtml"/><item id="ch1" href="text/chapter-0001.xhtml"/><item id="img1" href="images/a.png"/></manifest></package>"#).unwrap();
        z.start_file("OEBPS/nav.xhtml", deflated).unwrap();
        z.write_all(br#"<html><body><nav><ol><li><a href="text/chapter-0001.xhtml">1</a></li></ol></nav></body></html>"#).unwrap();
        z.start_file("OEBPS/text/chapter-0001.xhtml", deflated)
            .unwrap();
        z.write_all(br#"<html><body><p>hi</p><img src="../images/a.png"/></body></html>"#)
            .unwrap();
        if !broken {
            z.start_file("OEBPS/images/a.png", deflated).unwrap();
            z.write_all(b"not-a-real-png").unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn valid_epub_passes_and_missing_image_fails() {
        let root = std::env::temp_dir().join(format!("weread-verify-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let book = root.join("示例书-42");
        fs::create_dir_all(&book).unwrap();
        build_epub(&book.join("示例书 - full.epub"), false);
        assert!(verify_epub(&book.join("示例书 - full.epub")).is_ok());
        let summary = verify_export_tree(&root);
        assert_eq!(summary.ok, 1, "{:?}", summary.failed);
        assert!(summary.failed.is_empty());

        let bad = root.join("坏书-43");
        fs::create_dir_all(&bad).unwrap();
        build_epub(&bad.join("坏书 - full.epub"), true);
        let err = verify_epub(&bad.join("坏书 - full.epub")).unwrap_err();
        assert!(err.contains("图片缺失"), "{err}");
        let _ = fs::remove_dir_all(&root);
    }
}
