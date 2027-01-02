use crate::appendix::{embedded_subheadings, epub_escape, html_unescape};
use crate::images::{drop_unresolved_images, normalize_like_lxml, rewrite_images};
use crate::util::{body_fragment, safe_name};
use std::collections::HashMap;

mod export_safety {
    use crate::engine::{
        checkpoint_compatible, discover_checkpoint_files, resolve_export_workspace,
    };
    use crate::export::paths::{package_manifest, workspace_state};
    use serde_json::json;
    use std::fs;
    use std::path::Path;

    fn prepare_workspace(
        work: &Path,
        package: &Path,
        id: &str,
    ) -> crate::error::EResult<(crate::export::paths::Checkpoint, crate::engine::ExportLock)> {
        crate::export::paths::prepare_workspace(
            work,
            package,
            id,
            &json!({"version":1,"book_id":id,"chapter_uids":["61"],"total":1,"completed":0}),
        )
    }
    fn fixture(test: impl FnOnce(&Path)) {
        let root = std::env::temp_dir().join(format!(
            "worker-paths-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        test(&root);
        fs::remove_dir_all(root).unwrap();
    }

    const STATE: &str = r#"{"book_id":"42","want_thoughts":true,"want_underlines":false}"#;
    const MANIFEST: &str = r#"{"version":1,"book_id":"42","chapters":[],"review_file":"reviews.jsonl","epub":"book.epub"}"#;

    #[test]
    fn first_workspace_and_interrupted_atomic_writes_are_retryable() {
        fixture(|root| {
            let work = root.join("Title-42.work");
            let package = root.join("Title-42");
            drop(prepare_workspace(&work, &package, "42").unwrap());
            let state = workspace_state(&work, "42").unwrap().unwrap().state;
            assert_eq!(state["completed"], 0);
            fs::create_dir(work.join("appendix-bodies")).unwrap();
            for name in [
                ".export.lock.tmp-12-34-0",
                "appendix-bodies/.chapter-61.body.tmp-12-34-1",
            ] {
                fs::write(work.join(name), "partial").unwrap();
            }
            drop(prepare_workspace(&work, &package, "42").unwrap());
            for name in [
                "appendix-bodies/.chapter-62.body.tmp-12-34-1",
                "appendix-bodies/.chapter-61.body.tmp-1-a-2",
                ".export.lock.tmp-12-3",
                "export.lock",
            ] {
                let path = work.join(name);
                fs::write(&path, "partial").unwrap();
                assert!(prepare_workspace(&work, &package, "42").is_err());
                assert_eq!(fs::read_to_string(&path).unwrap(), "partial");
                fs::remove_file(path).unwrap();
            }
            let existing = work.join("export.lock");
            fs::write(&existing, "other").unwrap();
            let temp = work.join(".export.lock.tmp-1-2-3");
            fs::write(&temp, "ours").unwrap();
            assert!(crate::util::publish_new(&temp, &existing).is_err());
            assert_eq!(fs::read_to_string(existing).unwrap(), "other");
        });
    }

    #[test]
    fn retry_checks_epub_content_and_pending_replacement() {
        fixture(|root| {
            use crate::export::paths::{file_digest, stage_replacement};
            let book = root.join("Book");
            fs::create_dir(&book).unwrap();
            let path = book.join("book.epub");
            let mut m: serde_json::Value = serde_json::from_str(MANIFEST).unwrap();
            m["epub_size"] = json!(24);
            fs::write(book.join("manifest.json"), m.to_string()).unwrap();
            for bad in [
                &b"personal document 123456"[..],
                b"PK\x03\x041234567890123456789",
            ] {
                fs::write(&path, bad).unwrap();
                assert!(package_manifest(&book, "42").is_err());
                assert_eq!(fs::read(&path).unwrap(), bad);
            }
            fs::write(&path, b"PK\x03\x0412345678901234567890").unwrap();
            let old = package_manifest(&book, "42").unwrap().unwrap();
            let temp = root.join("new");
            fs::write(&temp, b"PK\x03\x0412345678901234567890extra").unwrap();
            let mut next = old.clone();
            next["epub_size"] = json!(29);
            next["epub_sha256"] = json!(file_digest(&temp).unwrap());
            stage_replacement(&book, &old, &next).unwrap();
            assert!(package_manifest(&book, "42").is_ok());
            fs::rename(temp, &path).unwrap();
            let interrupted = package_manifest(&book, "42").unwrap().unwrap();
            stage_replacement(&book, &interrupted, &next).unwrap();
            assert!(package_manifest(&book, "42").is_ok());
            fs::write(&path, b"PK\x03\x0412345678901234567890other").unwrap();
            assert!(package_manifest(&book, "42").is_err());
        });
    }

    #[test]
    fn downloaded_images_are_published_after_identity_and_never_overwrite() {
        use crate::export::assets::{save_downloads, Downloads};
        fixture(|root| {
            let work = root.join("first.work");
            drop(prepare_workspace(&work, &root.join("first"), "42").unwrap());
            fs::create_dir(work.join("images")).unwrap();
            let state_path = work.join("state.json");
            let mut state = workspace_state(&work, "42").unwrap().unwrap().state;
            let mut imgs = crate::images::ImageState::new(&work, &work.join("dead-images.json"));
            let stage = Downloads::begin(&work, &mut imgs).unwrap();
            let name = "61-book.png";
            let data = b"\x89PNG\r\n\x1a\nbook";
            let private = imgs.root.join("images").join(name);
            fs::write(&private, data).unwrap();
            assert!(workspace_state(&work, "42").is_ok());
            imgs.digests
                .insert(crate::appendix::sha256_hex(data), name.into());
            save_downloads(&imgs, &mut state, &state_path).unwrap();
            assert!(!private.exists());
            assert_eq!(workspace_state(&work, "42").unwrap().unwrap().state, state);
            fs::write(&private, data).unwrap();
            let dest = work.join("images").join(name);
            fs::write(&dest, "personal").unwrap();
            assert!(save_downloads(&imgs, &mut state, &state_path).is_err());
            assert!(workspace_state(&work, "42").is_err());
            drop(stage);
            assert_eq!(fs::read(&private).unwrap(), data);
            assert_eq!(fs::read(&dest).unwrap(), b"personal");
        });
    }

    #[test]
    fn legacy_images_require_actual_references_and_packaging_is_isolated() {
        use crate::export::{assets::Assets, layout};
        fixture(|root| {
            let work = root.join("old.work");
            let images = work.join("images");
            fs::create_dir_all(&images).unwrap();
            fs::write(work.join("state.json"), STATE).unwrap();
            fs::write(work.join("chapter-00001.json"), r#"{"chapter_uid":"61"}"#).unwrap();
            let body = work.join("chapter-00001.body");
            fs::write(&body,r#"<img alt="illustration" src='../images/61-book.png'/>../images/61-photo.png<img data-src="../images/61-photo.png"/>"#).unwrap();
            fs::write(images.join("61-book.png"), b"\x89PNG\r\n\x1a\nbook").unwrap();
            let state = workspace_state(&work, "42").unwrap().unwrap().state;
            fs::write(work.join("state.json"), state.to_string()).unwrap();
            assert!(workspace_state(&work, "42").is_ok());
            let unknown = images.join("61-photo.png");
            fs::write(&unknown, b"\x89PNG\r\n\x1a\npersonal").unwrap();
            let badge = images.join("note-badge.png");
            fs::write(&badge, b"personal").unwrap();
            for data in [serde_json::from_str(STATE).unwrap(), state.clone()] {
                let rules = layout::Workspace::read(&work, &data).unwrap();
                assert!(rules.allows(&work, "images", "61-book.png"));
                assert!(!rules.allows(&work, "images", "61-photo.png"));
                assert!(!rules.allows(&work, "images", "note-badge.png"));
            }
            assert!(prepare_workspace(&work, &root.join("old"), "42").is_err());
            let assets =
                Assets::prepare(&images, std::slice::from_ref(&body), &state, false).unwrap();
            let output = root.join("test.epub");
            crate::appendix::write_repacked_epub(
                &output,
                &json!({"bookId":"42","title":"Test"}),
                &[json!({"chapterUid":"61","title":"Example"})],
                std::slice::from_ref(&body),
                "",
                &assets.dir,
                None,
                None,
                "off",
            )
            .unwrap();
            let archive = zip::ZipArchive::new(fs::File::open(output).unwrap()).unwrap();
            assert_eq!(
                archive
                    .file_names()
                    .filter(|n| n.starts_with("OEBPS/images/"))
                    .collect::<Vec<_>>(),
                ["OEBPS/images/61-book.png"]
            );
            let stage = assets.dir.clone();
            drop(assets);
            assert!(!stage.exists());
            assert_eq!(fs::read(&unknown).unwrap(), b"\x89PNG\r\n\x1a\npersonal");
            assert_eq!(fs::read(&badge).unwrap(), b"personal");
            fs::write(images.join("61-book.png"), b"\x89PNG\r\n\x1a\nswap").unwrap();
            assert!(Assets::prepare(&images, &[body], &state, true).is_err());
        });
    }
    #[test]
    fn long_titles_round_trip_and_legacy_names_require_matching_title() {
        use crate::export::layout::{safe_name, valid_manifest};
        let title = "字".repeat(119);
        for value in [
            format!("{title} - full"),
            format!("{title}.end"),
            format!("NUL.{} .x", "a".repeat(114)),
        ] {
            let name = safe_name(&value);
            assert_eq!(safe_name(&name), name);
            assert!(!name.ends_with(['.', ' ']));
        }
        let mut manifest: serde_json::Value = serde_json::from_str(MANIFEST).unwrap();
        manifest["epub"] = json!(format!("{title} .epub"));
        manifest["title"] = json!(title);
        assert!(valid_manifest(Path::new("."), &manifest));
        manifest["title"] = json!("other");
        assert!(!valid_manifest(Path::new("."), &manifest));
    }

    #[test]
    fn legacy_nested_checkpoint_is_reusable() {
        fixture(|root| {
            let dir = root.join("old/Title-42.work");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("state.json"), STATE).unwrap();
            fs::write(dir.join("chapter-00001.json"), r#"{"chapter_uid":"61"}"#).unwrap();
            fs::write(dir.join("chapter-00001.body"), "saved").unwrap();
            fs::write(dir.join("chapter-00001.css"), "").unwrap();
            assert_eq!(
                resolve_export_workspace(root, "42", "Other-42").unwrap(),
                dir
            );
            let old = workspace_state(&dir, "42").unwrap().unwrap();
            assert!(checkpoint_compatible(
                &old.state,
                &json!({"book_id":"42","want_thoughts":true,"want_underlines":false,"underline_marks":true})
            ));
            let found = discover_checkpoint_files(&dir, &[json!({"chapterUid":61})]);
            assert_eq!(found["61"].0, dir.join("chapter-00001.body"));
        });
    }

    #[test]
    fn late_unowned_files_survive_publication_and_unlock() {
        fixture(|root| {
            let work = root.join("Book-42.work");
            let package = root.join("Book-42");
            let (_, guard) = prepare_workspace(&work, &package, "42").unwrap();
            fs::create_dir(work.join("publish")).unwrap();
            let note = work.join("publish/personal.txt");
            fs::write(&note, "keep").unwrap();
            assert!(crate::export::paths::publish_manifest(&work, &package, MANIFEST).is_err());
            assert!(!package.exists());
            assert_eq!(fs::read_to_string(note).unwrap(), "keep");
            fs::write(work.join("export.lock"), "replacement").unwrap();
            drop(guard);
            assert_eq!(
                fs::read_to_string(work.join("export.lock")).unwrap(),
                "replacement"
            );
        });
    }

    #[test]
    fn publish_interruption_preserves_identity_and_allows_repeat_export() {
        fixture(|root| {
            let work = root.join("Renamed.work");
            let package = root.join("Renamed");
            fs::create_dir_all(work.join("publish")).unwrap();
            fs::write(
                work.join("state.json"),
                r#"{"version":1,"book_id":"42","chapter_uids":["61"],"total":1,"completed":1}"#,
            )
            .unwrap();
            fs::write(work.join("publish/manifest.json"), MANIFEST).unwrap();
            fs::write(work.join("reviews.jsonl.part"), "").unwrap();
            fs::write(
                work.join("book.epub.part"),
                b"PK\x03\x0412345678901234567890",
            )
            .unwrap();
            assert_eq!(
                resolve_export_workspace(root, "42", "Title-42").unwrap(),
                work
            );
            let (_, guard) = prepare_workspace(&work, &package, "42").unwrap();
            crate::export::paths::publish_manifest(&work, &package, MANIFEST).unwrap();
            drop(guard);
            // Simulate a stop immediately after the directory became visible.
            let (_, guard) = prepare_workspace(&work, &package, "42").unwrap();
            fs::rename(work.join("book.epub.part"), package.join("book.epub")).unwrap();
            fs::rename(
                work.join("reviews.jsonl.part"),
                package.join("reviews.jsonl"),
            )
            .unwrap();
            drop(guard);
            let (_, guard) = prepare_workspace(&work, &package, "42").unwrap();
            assert!(package.join("book.epub").is_file());
            drop(guard);
            fs::write(package.join("bundle.json"), r#"{"reviews":"personal"}"#).unwrap();
            assert!(prepare_workspace(&work, &package, "42").is_err());
        });
    }

    #[cfg(windows)]
    #[test]
    fn interrupted_process_releases_guard_and_leaves_recoverable_lock() {
        use std::os::windows::process::CommandExt;
        use std::time::Duration;
        const CHILD: &str = "WEREAD_TEST_GUARD_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let dir = std::env::current_dir().unwrap();
            let _guard = crate::engine::acquire_export_lock(&dir, "42").unwrap();
            println!("worker-lock-ready");
            std::thread::sleep(Duration::from_secs(20));
            return;
        }
        fixture(|root| {
            let work = root.join("Pause-42.work");
            fs::create_dir(&work).unwrap();
            fs::write(
                work.join("state.json"),
                r#"{"version":1,"book_id":"42","chapter_uids":["61"],"total":1,"completed":0}"#,
            )
            .unwrap();
            let mut child=std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact","tests::export_safety::interrupted_process_releases_guard_and_leaves_recoverable_lock","--nocapture"])
                .creation_flags(0x08000000).current_dir(&work).env(CHILD,"1")
                .stdout(std::process::Stdio::piped()).spawn().unwrap();
            use std::io::BufRead;
            let ready = std::io::BufReader::new(child.stdout.take().unwrap())
                .lines()
                .map_while(Result::ok)
                .any(|s| s.contains("worker-lock-ready"));
            let busy = prepare_workspace(&work, &root.join("Pause-42"), "42").is_err();
            let _ = child.kill();
            child.wait().unwrap();
            assert!(ready && busy && work.join("export.lock").is_file());
            let (_, guard) = prepare_workspace(&work, &root.join("Pause-42"), "42").unwrap();
            drop(guard);
            assert!(!work.join("export.lock").exists());
        });
    }

    #[test]
    fn interrupted_checkpoint_only_marks_known_chapters_for_refresh() {
        fixture(|root| {
            let work = root.join("Title-42.work");
            fs::create_dir(&work).unwrap();
            fs::write(
                work.join("state.json"),
                r#"{"version":1,"book_id":"42","chapter_uids":["61"],"total":1,"completed":0}"#,
            )
            .unwrap();
            for dir in ["images", "incoming", "appendix-bodies"] {
                fs::create_dir(work.join(dir)).unwrap();
            }
            for name in [
                "chapter-uid-61.body",
                "chapter-uid-61.css.part",
                "images/61-photo.jpg",
                "images/note-badge.png",
                "incoming/61.archive.part",
                "appendix-bodies/chapter-61.body",
                "book.epub.part",
                "reviews.jsonl.part",
                ".export-lock-guard",
            ] {
                fs::write(work.join(name), "").unwrap();
            }
            fs::write(
                work.join("chapter-uid-61.body"),
                r#"<img src="../images/61-photo.jpg"/>"#,
            )
            .unwrap();
            fs::write(
                work.join("images/note-badge.png"),
                crate::export::layout::note_badge(),
            )
            .unwrap();
            let checkpoint = workspace_state(&work, "42").unwrap().unwrap();
            assert_eq!(checkpoint.chapters, [work.join("chapter-uid-61.body")]);
        });
    }

    #[test]
    fn reject_unowned_or_mixed_siblings_before_writing() {
        fixture(|root| {
            let work = root.join("Title-42.work");
            let package = root.join("Title-42");
            fs::create_dir(&package).unwrap();
            let refused = || assert!(prepare_workspace(&work, &package, "42").is_err());
            refused();
            fs::write(package.join("manifest.json"), MANIFEST.replace("42", "43")).unwrap();
            refused();
            fs::write(
                package.join("manifest.json"),
                MANIFEST.replace("book.epub", "../book.epub"),
            )
            .unwrap();
            refused();
            fs::write(package.join("manifest.json"), MANIFEST).unwrap();
            fs::write(package.join("other.epub"), "user").unwrap();
            refused();
            assert!(!work.exists());
            assert_eq!(
                fs::read_to_string(package.join("other.epub")).unwrap(),
                "user"
            );
            fs::remove_file(package.join("other.epub")).unwrap();
            assert!(package_manifest(&package, "42").unwrap().is_some());
            fs::write(&work, "user").unwrap();
            assert!(resolve_export_workspace(root, "42", "Title-42").is_err());
            fs::remove_file(&work).unwrap();
            fs::create_dir(&work).unwrap();
            for state in ["", "{}", r#"{"book_id":"42"}"#, &STATE.replace("42", "43")] {
                fs::write(work.join("state.json"), state).unwrap();
                refused();
            }
            fs::write(work.join("state.json"), STATE).unwrap();
            fs::create_dir(work.join("images")).unwrap();
            for name in [
                "chapter-personal.body",
                "chapter-00099.body",
                "chapter-uid-99.json",
                "notes.txt",
                "images/family.jpg",
                "export.lock",
            ] {
                let path = work.join(name);
                fs::write(&path, "user").unwrap();
                refused();
                assert_eq!(fs::read_to_string(&path).unwrap(), "user");
                fs::remove_file(path).unwrap();
            }
            fs::write(root.join("outside"), "user").unwrap();
            fs::hard_link(root.join("outside"), work.join("cover.image")).unwrap();
            refused();
            assert!(!work.join(".export-lock-guard").exists());
        });
    }

    #[cfg(windows)]
    fn powershell(root: &Path, script: &str) -> String {
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new("pwsh.exe")
            .creation_flags(0x08000000)
            .current_dir(root)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_never_export_targets() {
        fixture(|root| {
            let work = root.join("Title-42.work");
            let package = root.join("Title-42");
            fs::create_dir(root.join("outside")).unwrap();
            fs::write(root.join("outside/state.json"), STATE).unwrap();
            fs::write(root.join("outside/manifest.json"), MANIFEST).unwrap();
            powershell(root, "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path Title-42.work -Target (Resolve-Path outside) | Out-Null");
            assert!(resolve_export_workspace(root, "42", "Title-42").is_err());
            assert!(crate::util::prepare_output(&work).is_err());
            assert!(crate::util::prepare_output(&work.join("nested")).is_err());
            assert!(!root.join("outside/nested").exists());
            fs::remove_dir(&work).unwrap();
            fs::create_dir(&work).unwrap();
            fs::write(work.join("state.json"), STATE).unwrap();
            powershell(root, "$ErrorActionPreference='Stop'; foreach ($p in 'Title-42','Title-42.work/images') { New-Item -ItemType Junction -Path $p -Target (Resolve-Path outside) | Out-Null }");
            assert!(workspace_state(&work, "42").is_err());
            assert!(package_manifest(&package, "42").is_err());
            fs::remove_dir(work.join("images")).unwrap();
            fs::remove_dir(package).unwrap();
            assert_eq!(
                fs::read_to_string(root.join("outside/state.json")).unwrap(),
                STATE
            );
        });
    }

    #[cfg(windows)]
    #[test]
    fn preserve_shared_acl_and_protect_new_exports() {
        fixture(|root| {
            let output = root.join("shared");
            fs::create_dir(&output).unwrap();
            fs::write(output.join("keep.txt"), "user").unwrap();
            let acl = "(Get-Acl shared).Sddl; (Get-Acl shared/keep.txt).Sddl";
            let before = powershell(
                root,
                &format!(
                    r#"
                $ErrorActionPreference='Stop'
                icacls shared /grant '*S-1-1-0:(OI)(CI)R' | Out-Null
                if ($LASTEXITCODE) {{exit 1}}
                {acl}
            "#
                ),
            );
            assert!(before.contains(";;;WD)"));
            crate::util::prepare_output(&output).unwrap();
            let work = output.join("Title-42.work");
            let package = output.join("Title-42");
            prepare_workspace(&work, &package, "42").unwrap();
            crate::util::atomic_text(&work.join("state.json"), STATE).unwrap();
            fs::create_dir(&package).unwrap();
            powershell(
                root,
                r#"
                icacls shared/Title-42 /grant '*S-1-1-0:(OI)(CI)R' | Out-Null
                if ($LASTEXITCODE -or !(Get-Acl shared/Title-42).Sddl.Contains(';;;WD)')) {exit 1}
            "#,
            );
            crate::util::secure_dir(&package).unwrap();
            crate::util::atomic_text(&package.join("manifest.json"), MANIFEST).unwrap();
            let session = output.join("synthetic.json");
            crate::creds::save_session_payload(&json!({"cookies": {}}), Some(&session)).unwrap();
            crate::util::prepare_output(&root.join("new")).unwrap();
            assert_eq!(before, powershell(root, acl));
            powershell(
                root,
                r#"
                $ErrorActionPreference='Stop'
                $private = 'new','shared/Title-42.work','shared/Title-42','shared/synthetic.json'
                foreach ($p in $private + @('shared/Title-42.work/state.json','shared/Title-42/manifest.json')) {
                    $a = Get-Acl $p
                    if ($a.Sddl.Contains(';;;WD)') -or ($p -in $private -and !$a.AreAccessRulesProtected)) {
                        throw $p
                    }
                }
            "#,
            );
        });
    }
}

#[test]
fn safe_name_matches_python_rules() {
    assert_eq!(safe_name("a/b:c*?\"<>|d"), "a_b_c_d");
    assert_eq!(safe_name("  ..hidden.. "), "hidden");
    assert_eq!(safe_name(""), "WeRead");
    assert_eq!(safe_name(&"字".repeat(200)).chars().count(), 120);
}

#[test]
fn body_fragment_extracts_between_body_tags() {
    assert_eq!(
        body_fragment("<html><body>lead<p>x</p>tail</body></html>"),
        "lead<p>x</p>tail"
    );
    assert_eq!(
        body_fragment("<HTML><BODY class=\"x\">lead</BODY ></HTML>"),
        "lead"
    );
    assert_eq!(body_fragment("plain"), "plain");
    assert_eq!(body_fragment("<?xml version=\"1.0\"?><p>x</p>"), "<p>x</p>");
}

#[test]
fn lxml_normalization_matches_observed_python_output() {
    assert_eq!(
        normalize_like_lxml("<p title=\"中文 &amp; &lt; &gt; &quot;\">x</p>"),
        "<p title=\"&#x4E2D;&#x6587; &amp; &lt; &gt; &quot;\">x</p>"
    );
    assert_eq!(
        normalize_like_lxml("<img src=\"a.png\" alt=\"中文\"/>"),
        "<img src=\"a.png\" alt=\"&#x4E2D;&#x6587;\"/>"
    );
    assert_eq!(normalize_like_lxml("<p>a > b</p>"), "<p>a &gt; b</p>");
    assert_eq!(
        normalize_like_lxml("<p hidden>x</p>"),
        "<p hidden=\"\">x</p>"
    );
    assert_eq!(normalize_like_lxml("<br><hr>"), "<br/><hr/>");
    assert_eq!(
        normalize_like_lxml("<DIV CLASS=\"X\">a</DIV>"),
        "<div class=\"X\">a</div>"
    );
    assert_eq!(normalize_like_lxml("\n<p>x</p>\n"), "<p>x</p>\n");
    assert_eq!(
        normalize_like_lxml("<h1 class=\"hidden\"></h1>"),
        "<h1 class=\"hidden\"/>"
    );
    assert_eq!(normalize_like_lxml("<p>a\r\nb</p>"), "<p>a&#13;\nb</p>");
    assert_eq!(normalize_like_lxml("<div> </div>"), "<div> </div>");
    assert_eq!(
        normalize_like_lxml(
            "<img src=\"a.png\" data-w=\"720px\" data-ratio=\"0.606\" data-w-new=\"436px\" data-w=\"720px\" data-ratio=\"0.606\" data-w-new=\"436px\"/>"
        ),
        "<img src=\"a.png\" data-w=\"720px\" data-ratio=\"0.606\" data-w-new=\"436px\"/>"
    );
    assert_eq!(
        normalize_like_lxml("<p>a\u{0002}b\u{000c}c</p>"),
        "<p>abc</p>"
    );
}

#[test]
fn embedded_subheadings_extracts_anchored_titles_only() {
    let path = std::env::temp_dir().join("weread-embedded-subheadings-test.xhtml");
    std::fs::write(
        &path,
        "<h2 class=\"secondTitle\">第一部 汉中十一天</h2>\
         <h3 id=\"bw1\" class=\"thirdTitle\">第一章 潜伏与忠诚</h3>\
         <h3 data-id=\"bw0\" class=\"thirdTitle\">data-id 不应误命中</h3>\
         <h3 id=\"bw2\" class=\"thirdTitle\">第二章 &#8217; 尾声 &amp; 后记</h3>\
         <h3 class=\"thirdTitle\">重复标题不应入目录</h3>",
    )
    .unwrap();
    let got = embedded_subheadings(&path);
    let _ = std::fs::remove_file(&path);
    assert_eq!(
        got,
        vec![
            ("bw1".into(), "第一章 潜伏与忠诚".into()),
            ("bw2".into(), "第二章 ’ 尾声 & 后记".into()),
        ]
    );
}

#[test]
fn rewrite_images_maps_src_and_drops_unresolved() {
    let mut mapping = HashMap::new();
    mapping.insert("a.png".to_string(), "../images/x.png".to_string());
    let out = rewrite_images("<p><img src=\"a.png\" alt=\"中文\"/></p>", &mapping);
    assert_eq!(
        out,
        "<p><img src=\"../images/x.png\" alt=\"&#x4E2D;&#x6587;\"/></p>"
    );
    let (dropped, n) = drop_unresolved_images(
        "<p><img src=\"b.png\"/><img src=\"https://cdn.weread.qq.com/y.png\"/><img src=\"http://x/y.png\"/></p>",
        &mapping,
    );
    assert_eq!(n, 2);
    assert_eq!(
        dropped,
        "<p><img src=\"https://cdn.weread.qq.com/y.png\"/></p>"
    );
}

#[test]
fn drop_unresolved_images_respects_gt_inside_quoted_attr() {
    let mut mapping = HashMap::new();
    mapping.insert("a.png".to_string(), "x.png".to_string());
    let html = "<p><img alt=\"a > b\" src=\"https://evil.example/x.png\"/><img src=\"https://evil.example/y.png\" alt=\"a > b\"/><img alt=\"z\" src=\"a.png\"/></p>";
    let (out, removed) = drop_unresolved_images(html, &mapping);
    assert_eq!(removed, 2);
    assert!(!out.contains("evil.example"));
    assert!(out.contains("src=\"a.png\""));
}

#[test]
fn escaping_helpers_cover_entities() {
    assert_eq!(html_unescape("&#x6CE8;&#25991; &amp;"), "注文 &");
    assert_eq!(epub_escape("a&b<c>\"d\""), "a&amp;b&lt;c&gt;&quot;d&quot;");
}

#[test]
fn translation_modes_match_python_behavior() {
    use crate::appendix::{apply_translation_mode, translate_body_bytes};
    let body = "<p>Orig one.</p>\n<p class=\"wr-translation\">译文一。</p>\n<h1 class=\"wr-translation\">标题</h1>\n<p>Orig two.</p>";
    let (b, n) = apply_translation_mode(body, "bilingual");
    assert_eq!((b.as_str(), n), (body, 2));
    let (tr, n) = apply_translation_mode(body, "translation");
    assert_eq!(n, 2);
    assert!(!tr.contains("Orig one"));
    assert!(tr.contains("译文一"));
    assert!(tr.contains("标题"));
    assert!(tr.contains("Orig two"));
    let (orig, n) = apply_translation_mode(body, "original");
    assert_eq!(n, 2);
    assert!(!orig.contains("译文一") && !orig.contains("标题"));
    assert!(orig.contains("Orig one") && orig.contains("Orig two"));
    // bilingual returns the original bytes without re-encoding
    let raw = body.as_bytes().to_vec();
    let (cnt, out) = translate_body_bytes(&raw, "bilingual");
    assert_eq!(cnt, 2);
    assert_eq!(out, raw);
}

#[test]
fn build_appendix_emits_notes_and_thoughts_files() {
    use crate::appendix::build_appendix;
    use std::fs;
    let root = std::env::temp_dir().join(format!("weread-worker-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let body1 = root.join("c1.body");
    fs::write(&body1,
        "<p>注一<img class=\"qqreader-footnote\" alt=\"解释\"/><a id=\"wrthought-1-1-10-12\" class=\"wr-thought-link\" href=\"#wrthought-1-1-10-12\"><span class=\"wr-underline\">重点</span></a></p>")
        .unwrap();
    let reviews = root.join("reviews.jsonl");
    fs::write(&reviews,
        "{\"chapter_uid\":\"1\",\"reviews\":[{\"range\":\"10-12\",\"pageReviews\":[{\"review\":{\"abstract\":\"重点\",\"content\":\"想法\",\"author\":{\"nick\":\"甲\"}},\"likesCount\":2}]}]}\n")
        .unwrap();
    let chapters = vec![("1".to_string(), "第一章".to_string(), body1.clone())];
    let (files, rewritten, mex) = build_appendix(&chapters, &reviews, true, true).unwrap();
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        vec!["appendix-notes-01.xhtml", "appendix-thoughts.xhtml"]
    );
    assert!(rewritten[0].1.contains("wrbadge-1-10-12"));
    assert!(rewritten[0].1.contains("[1]"));
    assert_eq!(mex["appendix"]["notes"], 1);
    assert_eq!(mex["appendix"]["thoughts"], 1);
    assert_eq!(mex["appendix"]["thought_badges"], 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn build_appendix_accepts_non_numeric_book_ids_in_thought_anchors() {
    use crate::appendix::build_appendix;
    use std::fs;
    let root = std::env::temp_dir().join(format!(
        "weread-worker-nonnum-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let body1 = root.join("c1.body");
    fs::write(
        &body1,
        "<p>正文<a id=\"wrthought-CB_9WJ8WN8Tj9Vk77675X4XM1FS-89-383-415\" class=\"wr-thought-link\" href=\"#wrthought-CB_9WJ8WN8Tj9Vk77675X4XM1FS-89-383-415\"><span class=\"wr-underline\">重点</span></a></p>",
    )
    .unwrap();
    let reviews = root.join("reviews.jsonl");
    fs::write(
        &reviews,
        "{\"chapter_uid\":\"89\",\"reviews\":[{\"range\":\"383-415\",\"pageReviews\":[{\"review\":{\"abstract\":\"重点\",\"content\":\"想法\",\"author\":{\"nick\":\"甲\"}}}]}]}\n",
    )
    .unwrap();
    let chapters = vec![("89".to_string(), "第一章".to_string(), body1.clone())];
    let (files, rewritten, mex) = build_appendix(&chapters, &reviews, false, true).unwrap();
    assert!(!files.is_empty());
    assert!(rewritten[0].1.contains("wrbadge-89-383-415"));
    assert!(rewritten[0]
        .1
        .contains("href=\"appendix-thoughts.xhtml#wrfn-89-383-415\""));
    assert_eq!(mex["appendix"]["thought_badges"], 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_retired_checkpoint_files_removes_old_uids_only() {
    use std::fs;
    let root = std::env::temp_dir().join(format!(
        "weread-worker-retired-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("appendix-bodies")).unwrap();
    let old_body = root.join("chapter-uid-1.body");
    let old_json = root.join("chapter-uid-1.json");
    let old_css = root.join("chapter-uid-1.css");
    let keep_body = root.join("chapter-uid-2.body");
    let old_appendix = root.join("appendix-bodies/chapter-1.body");
    let keep_appendix = root.join("appendix-bodies/chapter-2.body");
    for p in [
        &old_body,
        &old_json,
        &old_css,
        &keep_body,
        &old_appendix,
        &keep_appendix,
    ] {
        fs::write(p, "x").unwrap();
    }
    let stale = vec![
        old_body.clone(),
        old_json.clone(),
        old_css.clone(),
        keep_body.clone(),
    ];
    let chapters = vec![serde_json::json!({"chapterUid": "2"})];
    crate::export::cleanup_retired_checkpoint_files(&root, &stale, &chapters).unwrap();
    assert!(!old_body.exists() && !old_json.exists() && !old_css.exists());
    assert!(keep_body.exists());
    assert!(!old_appendix.exists());
    assert!(keep_appendix.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn base64_decode_roundtrip() {
    use crate::util::base64_decode;
    assert_eq!(base64_decode("aGVsbG8gd29ybGQ="), b"hello world");
    assert_eq!(base64_decode("5Lit5paH"), "中文".as_bytes());
    let png = base64_decode(include_str!("../data/note_badge.b64"));
    assert!(
        png.len() > 8000 && png[0] == 0x89 && png[1] == b'P' && png[2] == b'N' && png[3] == b'G'
    );
}

#[test]
fn export_lock_guards_and_cleans_stale_pid() {
    use crate::engine::acquire_export_lock;
    use std::fs;
    let root = std::env::temp_dir().join(format!("weread-worker-lock-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let lock = acquire_export_lock(&root, "1").unwrap();
    assert!(root.join(".export-lock-guard").is_file());
    let payload: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("export.lock")).unwrap()).unwrap();
    assert_eq!(payload["pid"], std::process::id());
    assert!(payload["process_started"].is_number());
    assert!(acquire_export_lock(&root, "1").is_err());
    drop(lock);
    assert!(!root.join("export.lock").exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stale_export_lock_is_replaced() {
    use crate::engine::acquire_export_lock;
    use std::fs;
    let root = std::env::temp_dir().join(format!(
        "weread-worker-stale-lock-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("export.lock"),
        r#"{"pid": 99999999, "book_id": "1", "started": 1, "process_started": 1.0}"#,
    )
    .unwrap();
    let lock = acquire_export_lock(&root, "1").unwrap();
    assert!(root.join("export.lock").is_file());
    drop(lock);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn plugin_dir_finds_macos_bundle_and_windows_layouts() {
    use crate::engine::plugin_dir_from;
    use std::fs;
    use std::path::Path;
    let root =
        std::env::temp_dir().join(format!("weread-worker-plugin-dir-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let suffix = Path::new("03_插件源码与解压文件").join("weread.koplugin");

    let mac_exec = root.join("mac/WeReadDesktop.app/Contents/MacOS/WeReadWorker");
    let mac_plugin = root
        .join("mac/WeReadDesktop.app/Contents/Resources/kindle_data")
        .join(&suffix);
    fs::create_dir_all(&mac_plugin).unwrap();
    assert_eq!(
        plugin_dir_from(Some(&mac_exec), None),
        Some(mac_plugin.clone())
    );

    let win_exe = root.join("win/WeReadWorker/WeReadWorker.exe");
    let win_plugin = root.join("win/WeReadWorker/kindle_data").join(&suffix);
    fs::create_dir_all(&win_plugin).unwrap();
    assert_eq!(
        plugin_dir_from(Some(&win_exe), None),
        Some(win_plugin.clone())
    );

    let kindle_root = root.join("kindle");
    let kindle_plugin = kindle_root.join(&suffix);
    fs::create_dir_all(&kindle_plugin).unwrap();
    assert_eq!(
        plugin_dir_from(
            Some(&root.join("missing/Contents/MacOS/WeReadWorker")),
            Some(&kindle_root)
        ),
        Some(kindle_plugin)
    );
    let _ = fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn live_pid_with_different_start_time_is_stale() {
    use crate::engine::acquire_export_lock;
    use std::fs;
    use std::process::{Command, Stdio};
    let root = std::env::temp_dir().join(format!(
        "weread-worker-reused-pid-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let mut child = Command::new("ping")
        .args(["-n", "10", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    fs::write(
        root.join("export.lock"),
        format!(
            r#"{{"pid": {}, "book_id": "1", "started": 1, "process_started": 1.0}}"#,
            child.id()
        ),
    )
    .unwrap();
    let lock = acquire_export_lock(&root, "1").unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("export.lock")).unwrap()).unwrap();
    assert_eq!(payload["pid"], std::process::id());
    drop(lock);
    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn json_dumps_py_uses_python_spacing() {
    use crate::util::json_dumps_py;
    let v = serde_json::json!({"chapter_uid": "2", "reviews": [{"range": "0-1"}], "n": 0.0});
    assert_eq!(
        json_dumps_py(&v),
        "{\"chapter_uid\": \"2\", \"reviews\": [{\"range\": \"0-1\"}], \"n\": 0.0}"
    );
}

#[test]
fn http_client_sends_browser_headers() {
    use crate::http_client::HttpClient;
    use reqwest::Method;
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let n = sock.read(&mut buf).unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let _ =
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        req
    });
    let mut client = HttpClient::new(
        &format!("http://127.0.0.1:{}", addr.port()),
        BTreeMap::new(),
    )
    .unwrap();
    let resp = client
        .request(
            Method::GET,
            &format!("http://127.0.0.1:{}/x", addr.port()),
            &[],
            None,
            Duration::from_secs(5),
            false,
        )
        .unwrap();
    assert_eq!(resp.status, 200);
    let req = server.join().unwrap();
    let lower = req.to_lowercase();
    assert!(lower.contains("user-agent: mozilla/5.0"), "request: {req}");
    assert!(
        lower.contains("accept: application/json, text/plain, */*"),
        "request: {req}"
    );
}

#[test]
fn concurrent_session_writes_stay_valid() {
    use std::fs;
    let root = std::env::temp_dir().join(format!(
        "weread-worker-session-concurrency-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let path = root.join("session-cookies.json");
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let p = path.clone();
            std::thread::spawn(move || {
                for n in 0..10 {
                    let payload = serde_json::json!({
                        "cookies": {"wr_skey": format!("testkey-{i}-{n}")},
                        "api_key": format!("wrk-testkey{i}{n}123456"),
                        "wr_ticket": "",
                        "wr_wrpa": "",
                        "account": {"name": format!("test-{i}")}
                    });
                    crate::creds::save_session_payload(&payload, Some(&p)).unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let loaded = crate::creds::load_session_payload(Some(&path));
    assert!(loaded
        .get("cookies")
        .and_then(|c| c.get("wr_skey"))
        .is_some());
    assert_eq!(
        loaded
            .get("cookies")
            .and_then(|c| c.as_object())
            .unwrap()
            .len(),
        1
    );
    let _ = fs::remove_dir_all(&root);
}
