use super::*;
use crate::appendix::{build_appendix, write_repacked_epub};
use serde_json::json;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

const CH: &str = "OEBPS/text/chapter-0001.xhtml";
const NOTES: &str = "OEBPS/text/appendix-notes-01.xhtml";
const THOUGHTS: &str = "OEBPS/text/appendix-thoughts.xhtml";
const OPF: &str = "OEBPS/content.opf";
const NAV: &str = "OEBPS/nav.xhtml";
const NCX: &str = "OEBPS/toc.ncx";
const IMAGE: &str = "OEBPS/images/art.png";

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
impl Fixture {
    fn new() -> Self {
        static SERIAL: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "epub-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn generate(&self, mode: &str) -> PathBuf {
        let root = self.0.join(mode);
        let assets = root.join("images");
        fs::create_dir_all(&assets).unwrap();
        let art = assets.join("art.png");
        image::RgbImage::from_pixel(3, 2, image::Rgb([15, 60, 125]))
            .save(&art)
            .unwrap();
        fs::copy(&art, assets.join("duplicate.png")).unwrap();
        fs::write(
            assets.join("note-badge.png"),
            crate::util::base64_decode(include_str!("../../data/note_badge.b64")),
        )
        .unwrap();
        let body = root.join("body");
        fs::write(&body,r##"<h3 id="section">分节</h3><h3 class="wr-translation">译标题</h3>
<p>Original<img class="qqreader-footnote" alt="解释"/><a id="wrthought-1-1-10-12" class="wr-thought-link" href="#wrthought-1-1-10-12"><span class="wr-underline">重点</span></a></p>
<p class="wr-translation">译文</p>
<p><img src="../images/duplicate.png"/><a href="https://example.invalid/">外链</a></p>"##).unwrap();
        let reviews = root.join("reviews.jsonl");
        fs::write(&reviews,r#"{"chapter_uid":"1","reviews":[{"range":"10-12","pageReviews":[{"review":{"abstract":"重点","content":"想法","author":{"nick":"甲"}}}]}]}"#).unwrap();
        let (files, rewritten, _) = build_appendix(
            &[("1".into(), "章".into(), body.clone())],
            &reviews,
            true,
            true,
        )
        .unwrap();
        let copy = root.join("rewritten");
        fs::write(&copy, &rewritten[0].1).unwrap();
        let out = root.join("示例.EPUB");
        let counts = write_repacked_epub(
            &out,
            &json!({"bookId":"42","title":"A & B","author":"甲"}),
            &[json!({"chapterUid":1,"title":"章"})],
            &[body],
            "p {}",
            &assets,
            Some(&art),
            Some(&(files, [("1".into(), copy)].into())),
            mode,
        )
        .unwrap();
        assert_eq!(counts, (2, 1));
        out
    }
}

fn member(path: &Path, name: &str) -> String {
    let mut zip = ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut text = String::new();
    zip.by_name(name)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn generated_modes_keep_badges_and_links() {
    let dir = Fixture::new();
    for mode in ["bilingual", "original", "translation"] {
        let path = dir.generate(mode);
        let body = member(&path, CH);
        assert_eq!(body.contains("Original"), mode != "translation");
        assert_eq!(body.contains("译文"), mode != "original");
        assert!(body.contains("../images/art.png"));
        assert!(body.contains("../images/note-badge.png"));
        assert!(body.contains("appendix-notes-01.xhtml#note-1-1"));
        assert!(body.contains("appendix-thoughts.xhtml#wrfn-1-10-12"));
        assert!(member(&path, NOTES).contains("chapter-0001.xhtml#notebadge-1-1"));
        assert!(member(&path, THOUGHTS).contains("chapter-0001.xhtml#wrbadge-1-10-12"));
        verify_epub(&path).unwrap_or_else(|e| panic!("{mode}: {e}"));
    }
    let result = verify_export_tree(&dir.0);
    assert_eq!(result.ok, 3, "{:?}", result.failed);
    assert!(result.failed.is_empty());
    fs::write(dir.0.join("original/broken.epub"), b"broken").unwrap();
    let mixed = verify_export_tree(&dir.0);
    assert_eq!((mixed.ok, mixed.failed.len()), (3, 1));
    assert_eq!(mixed.failed[0].0, "original/broken.epub");
}

#[test]
fn plain_export_with_inline_annotations_and_raster_formats() {
    let dir = Fixture::new();
    let assets = dir.0.join("assets");
    fs::create_dir(&assets).unwrap();
    let mut text = String::from(
        r##"<p><img class="qqreader-footnote" alt="注"/><a class="wr-thought-link" href="#wrthought-1-1-10-12">划线</a></p>"##,
    );
    for ext in ["png", "jpg", "gif", "webp"] {
        let name = format!("sample.{ext}");
        image::RgbImage::from_pixel(4, 4, image::Rgb([12, 23, 34]))
            .save(assets.join(&name))
            .unwrap();
        text.push_str(&format!("<img src='../images/{name}'/>"));
    }
    let body = dir.0.join("body");
    fs::write(&body, text).unwrap();
    let path = dir.0.join("plain.epub");
    write_repacked_epub(
        &path,
        &json!({"bookId":"43","title":"例"}),
        &[json!({"chapterUid":1})],
        &[body],
        "",
        &assets,
        None,
        None,
        "original",
    )
    .unwrap();
    verify_epub(&path).unwrap();
    for ext in ["png", "jpg", "gif", "webp"] {
        let dest = dir.0.join("bad.epub");
        mutate(
            &path,
            &dest,
            &format!("OEBPS/images/sample.{ext}"),
            "truncate",
            "",
        );
        assert!(verify_epub(&dest).unwrap_err().contains("图片"), "{ext}");
    }
}

fn mutate(src: &Path, dest: &Path, target: &str, old: &str, new: &str) {
    let mut zip = ZipArchive::new(fs::File::open(src).unwrap()).unwrap();
    let mut output = ZipWriter::new(fs::File::create(dest).unwrap());
    let mut changed = false;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).unwrap();
        if entry.name() != target {
            output.raw_copy_file(entry).unwrap();
            continue;
        }
        changed = true;
        let mut name = target;
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        let mut method = entry.compression();
        match old {
            "delete" => continue,
            "compress" => method = CompressionMethod::Deflated,
            "rename" => name = new,
            "truncate" => data.truncate(20),
            "binary" => data.push(255),
            _ => {
                let text = String::from_utf8(data).unwrap();
                assert!(text.contains(old), "{target}: {old}");
                data = text.replacen(old, new, 1).into_bytes();
            }
        }
        output
            .start_file(
                name,
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
        output.write_all(&data).unwrap();
    }
    assert!(changed);
    output.finish().unwrap();
}

#[test]
fn corruptions_are_detected() {
    let dir = Fixture::new();
    let src = dir.generate("bilingual");
    verify_epub(&src).unwrap();
    let dest = dir.0.join("modified.epub");
    for (target, old, new, reason) in [
        ("mimetype", "delete", "", "mimetype"),
        ("mimetype", "compress", "", "mimetype"),
        ("mimetype", "epub", "oops", "mimetype"),
        ("META-INF/container.xml", "delete", "", "container.xml"),
        (
            "META-INF/container.xml",
            "content.opf",
            "other.opf",
            "container.xml",
        ),
        (OPF, "delete", "", "OPF"),
        (NAV, "delete", "", "缺失"),
        (NCX, "delete", "", "缺失"),
        (CH, "</p>", "</div>", "XML"),
        (OPF, "</manifest>", "</items>", "XML"),
        (NCX, "</navMap>", "</map>", "XML"),
        (CH, "binary", "", "UTF-8"),
        ("OEBPS/style.css", "p", "\0", "NUL"),
        (OPF, "idref=\"ch1\"", "idref=\"style\"", "spine"),
        (OPF, "idref=\"ch1\"", "idref=\"missing\"", "spine"),
        (OPF, "images/art.png", "images/lost.png", "缺失"),
        (IMAGE, "delete", "", "缺失"),
        (IMAGE, "truncate", "", "图片"),
        (CH, "../images/art.png", "../images/missing.png", "缺失"),
        (NAV, "#section", "#absent", "锚点"),
        (NAV, "epub:type=\"toc\"", "epub:type=\"landmarks\"", "NAV"),
        (NCX, "navMap>", "wrongMap>", "XML"),
        (OPF, "toc=\"ncx\"", "toc=\"ch1\"", "NCX"),
        (CH, "id=\"section\"", "id=\"notebadge-1-1\"", "重复"),
        (NCX, "#section", "#absent", "锚点"),
        (NAV, "chapter-0001", "chapter-9999", "缺失"),
        (NCX, "chapter-0001", "chapter-9999", "缺失"),
        (CH, "#note-1-1", "#wrong", "锚点"),
        (NOTES, "#notebadge-1-1", "#wrong", "锚点"),
        (CH, "#wrfn-1-10-12", "#wrong", "锚点"),
        (THOUGHTS, "#wrbadge-1-10-12", "#wrong", "锚点"),
        (NOTES, "#notebadge-1-1", "#section", "双向"),
        (IMAGE, "rename", "../outside.png", "路径"),
        (CH, "../images/art.png", "../../../art.png", "路径"),
    ] {
        mutate(&src, &dest, target, old, new);
        let err = verify_epub(&dest).expect_err(old);
        assert!(err.contains(reason), "{target} {old}: {err}");
    }
}

#[test]
fn legal_paths_and_read_limits() {
    let dir = Fixture::new();
    let src = dir.generate("bilingual");
    let dest = dir.0.join("modified.epub");
    mutate(
        &src,
        &dest,
        CH,
        "../images/art.png",
        "./../images/%61rt.png?v=1",
    );
    verify_epub(&dest).unwrap();
    let renamed = dir.0.join("renamed.epub");
    mutate(&src, &renamed, IMAGE, "rename", "OEBPS/images/a..b.png");
    let declared = dir.0.join("declared.epub");
    mutate(
        &renamed,
        &declared,
        OPF,
        "images/art.png",
        "images/a..b.png",
    );
    mutate(
        &declared,
        &dest,
        CH,
        "../images/art.png",
        "../images/a..b.png",
    );
    verify_epub(&dest).unwrap();
    assert!(read_entry(&b"abc"[..], 3, 2).is_err());
    assert!(read_entry(&b"abc"[..], 2, 2).is_err());
    assert!(read_entry(&b"a"[..], 2, 2).is_err());
    assert_eq!(read_entry(&b"ab"[..], 2, 2).unwrap(), b"ab");
    let mut zip = fs::read(&src).unwrap();
    let count = zip.len() - 12;
    zip[count..count + 2].copy_from_slice(&50_001u16.to_le_bytes());
    fs::write(&dest, &zip).unwrap();
    assert!(verify_epub(&dest).unwrap_err().contains("ZIP 目录"));
    let mut book = Publication::default();
    let deep = format!(
        "<html><body>{}{}</body></html>",
        "<div>".repeat(256),
        "</div>".repeat(256)
    );
    assert!(book.parse(CH, "xhtml", &deep).unwrap_err().contains("嵌套"));
}

#[test]
fn empty_unreadable_and_ignored() {
    let dir = Fixture::new();
    let root = &dir.0;
    let empty = verify_export_tree(root);
    assert_eq!((empty.ok, empty.failed.len()), (0, 0));
    assert_eq!(verify_export_tree(&root.join("absent")).failed.len(), 1);
    for sub in ["book", "book.work", "_stale-book"] {
        fs::create_dir(root.join(sub)).unwrap();
        fs::write(root.join(sub).join("bad.epub"), []).unwrap();
    }
    let result = verify_export_tree(root);
    assert_eq!((result.ok, result.failed.len()), (0, 1));
    assert!(result.failed[0].1.contains("ZIP"));
    assert!(verify_epub(&root.join("missing.epub")).is_err());
}

fn package_story(root: &Path, output: &Path, mode: &str, title: &str, number: u32) {
    let assets = root.join("images");
    fs::create_dir(&assets).unwrap();
    let picture = assets.join("sample.png");
    image::RgbImage::from_fn(96, 64, |x, y| {
        image::Rgb([(x * 2) as u8, (y * 3) as u8, (number % 255) as u8])
    })
    .save(&picture)
    .unwrap();
    let chapters = [
        json!({"chapterUid":1,"title":"第一节","level":1}),
        json!({"chapterUid":2,"title":"第二节","level":2}),
    ];
    let paths = [root.join("one.body"), root.join("two.body")];
    let (original, translated) = match mode {
        "original" => (
            "A paper boat drifted across the pond.",
            "一只纸船漂过池塘。",
        ),
        "translation" => (
            "A lamp lit the empty station.",
            "一盏灯照亮了空荡荡的车站。",
        ),
        _ => ("Rain tapped on the glass.", "雨点敲着玻璃。"),
    };
    let first = format!(
        r##"<h3 id="s&amp;&#x4E00;%20">小节 &amp; 插图</h3>
<p>{original}<img class="qqreader-footnote" alt="合成注释"/></p>
<p class="wr-translation">{translated}</p>
<img src="../images/sample.png" alt="色块"/>
<nav><a href="#local">本章注释</a></nav>
<p><a epub:type="noteref" href="#local">注</a></p><aside id="local">章内注释。</aside>"##
    );
    fs::write(&paths[0], crate::images::normalize_like_lxml(&first)).unwrap();
    fs::write(
        &paths[1],
        r##"<p><a id="wrthought-1-2-10-12" class="wr-thought-link" href="#wrthought-1-2-10-12"><span class="wr-underline">尾声</span></a></p>
        <p><a id="wrthought-1-2-10-12" class="wr-thought-link" href="#wrthought-1-2-10-12"><span class="wr-underline">续段</span></a></p>"##,
    ).unwrap();
    let reviews = root.join("reviews.jsonl");
    fs::write(&reviews,r#"{"chapter_uid":"2","reviews":[{"range":"10-12","pageReviews":[{"review":{"abstract":"尾声","content":"合成想法","author":{"nick":"示例"}}}]}]}"#).unwrap();
    let entries = vec![
        ("1".into(), "第一节".into(), paths[0].clone()),
        ("2".into(), "第二节".into(), paths[1].clone()),
    ];
    let (files, bodies, _) = build_appendix(&entries, &reviews, true, true).unwrap();
    let mut rewritten = std::collections::HashMap::new();
    for (uid, body) in bodies {
        let path = root.join(format!("rewritten-{uid}"));
        fs::write(&path, body).unwrap();
        rewritten.insert(uid, path);
    }
    fs::write(
        assets.join("note-badge.png"),
        crate::util::base64_decode(include_str!("../../data/note_badge.b64")),
    )
    .unwrap();
    let book = json!({"bookId":number.to_string(),"title":title,"author":"合成示例"});
    write_repacked_epub(
        output,
        &book,
        &chapters,
        &paths,
        "body {line-height: 1.5}",
        &assets,
        Some(&picture),
        Some(&(files, rewritten)),
        mode,
    )
    .unwrap();
}

#[test]
fn generated_nested_toc_and_local_notes() {
    for (mode, title, number) in [
        ("bilingual", "窗前雨声", 940001),
        ("original", "池塘纸船", 940002),
        ("translation", "车站灯光", 940003),
    ] {
        let dir = Fixture::new();
        let output = dir.0.join("nested.epub");
        package_story(&dir.0, &output, mode, title, number);
        verify_epub(&output).unwrap_or_else(|e| panic!("{mode}: {e}"));
        assert!(member(&output, NAV).contains("#s&amp;一%2520"));
        assert!(member(&output, NCX).contains("#s&amp;一%2520"));
        assert!(member(&output, THOUGHTS).contains("chapter-0002.xhtml#wrbadge-2-10-12"));
        let second = member(&output, "OEBPS/text/chapter-0002.xhtml");
        assert!(second.contains("尾声") && second.contains("续段"));
        assert_eq!(second.matches("id=\"wrthought-1-2-10-12\"").count(), 1);
        assert_eq!(second.matches("id=\"wrbadge-2-10-12\"").count(), 1);
        assert_eq!(second.matches("#wrfn-2-10-12").count(), 1);
        assert!(member(&output, CH).contains("../images/note-badge.png"));
    }
}

#[test]
fn worker_spine_and_legacy_nav_only() {
    let dir = Fixture::new();
    let src = dir.0.join("source.epub");
    package_story(&dir.0, &src, "original", "顺序", 77);
    let dest = dir.0.join("broken.epub");
    for (old, new) in [
        (
            r#"<itemref idref="ch1"/><itemref idref="ch2"/>"#,
            r#"<itemref idref="ch2"/><itemref idref="ch1"/>"#,
        ),
        (r#"<itemref idref="cover-page"/>"#, ""),
        (r#"<itemref idref="appendix2"/>"#, ""),
    ] {
        mutate(&src, &dest, OPF, old, new);
        assert!(verify_epub(&dest).unwrap_err().contains("spine"));
    }
    let a = dir.0.join("a.epub");
    let b = dir.0.join("b.epub");
    let legacy = dir.0.join("legacy.epub");
    mutate(&src, &a, NCX, "delete", "");
    mutate(
        &a,
        &b,
        OPF,
        r#"<item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>"#,
        "",
    );
    mutate(&b, &legacy, OPF, r#"<spine toc="ncx">"#, "<spine>");
    verify_epub(&legacy).unwrap();
    mutate(
        &legacy,
        &dest,
        NAV,
        r#"<a href="text/chapter-0002.xhtml">第二节</a>"#,
        "",
    );
    assert!(verify_epub(&dest).unwrap_err().contains("覆盖"));
}

fn marked_book(path: &Path, source: &Path, id: &str) {
    fs::create_dir_all(path).unwrap();
    fs::copy(source, path.join("书.epub")).unwrap();
    let manifest = json!({"book_id":id,"version":1,"chapters":[],"review_file":"reviews.jsonl","epub":"书.epub","epub_size":fs::metadata(source).unwrap().len()});
    fs::write(path.join("manifest.json"), manifest.to_string()).unwrap();
}

#[cfg(windows)]
#[test]
fn junctions_are_not_scanned_at_any_depth() {
    use std::os::windows::process::CommandExt;
    let dir = Fixture::new();
    let source = dir.generate("original");
    let target = dir.0.join("outside");
    marked_book(&target, &source, "77");
    let root = dir.0.join("exports");
    fs::create_dir_all(root.join("group")).unwrap();
    for link in [root.join("direct"), root.join("group").join("nested")] {
        let output = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .creation_flags(0x08000000)
            .output()
            .unwrap();
        assert!(output.status.success(), "{link:?}: {output:?}");
        let summary = verify_export_tree(&root);
        assert_eq!((summary.ok, summary.failed.len()), (0, 0));
        assert_eq!(verify_export_tree(&link).failed.len(), 1);
        assert!(verify_epub(&link.join("书.epub")).is_err());
        fs::remove_dir(&link).unwrap();
    }
    verify_epub(&target.join("书.epub")).unwrap();
}

#[test]
fn renamed_books_and_group_boundaries() {
    let dir = Fixture::new();
    let source = dir.generate("original");
    let root = dir.0.join("exports");
    for name in [
        "改名.work",
        "_stale-成品",
        "分组/无编号",
        "分组/_stale-改名",
    ] {
        marked_book(&root.join(name), &source, "A_1-2");
    }
    let old = root.join("历史");
    fs::create_dir(&old).unwrap();
    fs::copy(&source, old.join("改名.EPUB")).unwrap();
    for name in ["断点.work", "_stale-旧断点", "断点改名"] {
        let work = root.join(name);
        fs::create_dir(&work).unwrap();
        fs::write(work.join("state.json"), r#"{"book_id":"77"}"#).unwrap();
        fs::write(work.join("bad.epub"), []).unwrap();
    }
    for (name, id) in [
        ("分组/空", ""),
        ("分组/非法", "-42"),
        ("分组/非法路径", "../42"),
        ("分组/子分组/三级", "77"),
        ("历史/子目录", "77"),
        ("断点改名/子目录", "77"),
        ("无效清单/子目录", "77"),
    ] {
        marked_book(&root.join(name), &source, id);
    }
    fs::write(root.join("无效清单/manifest.json"), "{").unwrap();
    for name in ["分组/伪成品", "_stale-无效清单"] {
        let path = root.join(name);
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join("manifest.json"),
            r#"{"book_id":"77","epub":"bad.epub"}"#,
        )
        .unwrap();
        fs::write(path.join("bad.epub"), []).unwrap();
    }
    marked_book(&root.join("断点.work/publish"), &source, "77");
    marked_book(&root.join("_stale-旧断点/publish"), &source, "77");
    fs::write(root.join("分组/普通资料.txt"), "保留").unwrap();
    fs::create_dir(root.join("分组/无清单")).unwrap();
    fs::write(root.join("分组/无清单/ignore.epub"), []).unwrap();
    fs::write(root.join("分组/无编号/ignore.epub"), []).unwrap();
    let result = verify_export_tree(&root);
    assert_eq!(result.ok, 5, "{:?}", result.failed);
    assert!(result.failed.is_empty(), "{:?}", result.failed);
    fs::write(root.join("分组/无编号/书.epub"), []).unwrap();
    let result = verify_export_tree(&root);
    assert_eq!((result.ok, result.failed.len()), (4, 1));
    assert_eq!(result.failed[0].0, "分组/无编号/书.epub");
}

#[test]
fn compare_only_declared_exports_to_recorded_digests() {
    let fixture = Fixture::new();
    let original = fixture.generate("original");
    let replacement = fixture.generate("translation");
    let root = fixture.0.join("exports");
    let book = root.join("合成样本");
    marked_book(&book, &original, "77");
    let path = book.join("manifest.json");
    let mut manifest = layout::metadata_json(&path).unwrap();
    manifest["epub_sha256"] = json!(layout::file_digest(&original).unwrap());
    fs::write(&path, manifest.to_string()).unwrap();
    assert_eq!(verify_export_tree(&root).ok, 1);
    fs::copy(&replacement, book.join("书.epub")).unwrap();
    let result = verify_export_tree(&root);
    assert_eq!((result.ok, result.failed.len()), (0, 1));
    assert!(result.failed[0].1.contains("SHA-256"));
    fs::rename(book.join("书.epub"), book.join("重命名.epub")).unwrap();
    assert_eq!(verify_export_tree(&root).ok, 1);
}

#[test]
fn deduplicated_non_ascii_image_references_are_rewritten() {
    let root = std::env::temp_dir().join(format!(
        "weread-epub-dedupe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let assets = root.join("images");
    fs::create_dir_all(&assets).unwrap();
    let art = assets.join("art.png");
    image::RgbImage::from_pixel(3, 2, image::Rgb([15, 60, 125]))
        .save(&art)
        .unwrap();
    let chinese = assets.join("插图.png");
    fs::copy(&art, &chinese).unwrap();
    assert_eq!(
        crate::images::encode_attr_value("插图.png"),
        "&#x63D2;&#x56FE;.png"
    );
    let body = root.join("body");
    fs::write(
        &body,
        "<p><img src=\"../images/&#x63D2;&#x56FE;.png\" alt=\"插图\"/></p>",
    )
    .unwrap();
    let out = root.join("dedupe.epub");
    write_repacked_epub(
        &out,
        &json!({"bookId": "42", "title": "同名图", "author": "甲"}),
        &[json!({"chapterUid": 1, "title": "章"})],
        &[body],
        "p {}",
        &assets,
        None,
        None,
        "bilingual",
    )
    .unwrap();
    verify_epub(&out).unwrap();
    let chapter = member(&out, CH);
    assert!(chapter.contains("../images/art.png"), "{chapter}");
    assert!(!chapter.contains("&#x63D2;&#x56FE;.png"), "{chapter}");
    let mut zip = ZipArchive::new(std::fs::File::open(&out).unwrap()).unwrap();
    assert!(zip.by_name("OEBPS/images/art.png").is_ok());
    assert!(zip.by_name("OEBPS/images/插图.png").is_err());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn external_image_reference_is_rejected_by_offline_verification() {
    let root = std::env::temp_dir().join(format!(
        "weread-epub-external-img-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let assets = root.join("images");
    fs::create_dir_all(&assets).unwrap();
    let body = root.join("body");
    fs::write(
        &body,
        "<p><img src=\"https://evil.example/x.png\" alt=\"外部\"/></p>",
    )
    .unwrap();
    let out = root.join("external.epub");
    write_repacked_epub(
        &out,
        &json!({"bookId": "42", "title": "外链图", "author": "甲"}),
        &[json!({"chapterUid": 1, "title": "章"})],
        &[body],
        "p {}",
        &assets,
        None,
        None,
        "bilingual",
    )
    .unwrap();
    let err = verify_epub(&out).unwrap_err();
    assert!(err.contains("图片必须引用包内资源"), "{err}");
    let _ = fs::remove_dir_all(&root);
}
