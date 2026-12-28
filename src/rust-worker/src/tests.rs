use crate::appendix::{embedded_subheadings, epub_escape, html_unescape};
use crate::images::{drop_unresolved_images, normalize_like_lxml, rewrite_images};
use crate::util::{body_fragment, safe_name};
use std::collections::HashMap;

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
