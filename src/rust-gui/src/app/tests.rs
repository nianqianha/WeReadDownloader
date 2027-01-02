mod background;
mod geometry;

use super::*;

#[test]
fn omission_summary_formats_counts() {
    let v = serde_json::json!({
        "images_dropped": 2, "underline_ranges_dropped": 3,
        "chapters_with_dropped_images": 1, "chapters_with_unplaced_underlines": 2
    });
    let compact = describe_omissions(Some(&v), true);
    assert!(compact.contains("2 张插图无法取回"));
    assert!(compact.contains("3 条划线无法定位"));
    assert!(describe_omissions(Some(&serde_json::json!({})), true).is_empty());
}

#[test]
fn plain_run_line_maps_common_worker_lines() {
    assert!(plain_run_line("LOGIN_QR C:/x").is_empty());
    assert!(plain_run_line("FAILED Credential file not found").contains("操作未完成"));
    assert!(plain_run_line("[2/11] Fetching chapter UID 2").contains("2/11"));
}

#[test]
fn storage_size_distinguishes_empty_and_small_exports() {
    assert_eq!(format_storage(0.0), "0 B");
    assert_eq!(format_storage(std::iter::empty::<f64>().sum()), "0 B");
    assert_eq!(format_storage(1.0 / 1_048_576.0), "1 B");
    assert_eq!(format_storage(1.0 / 1024.0), "1.0 KiB");
    assert_eq!(format_storage(0.25), "256.0 KiB");
    assert_eq!(format_storage(1.0), "1.0 MiB");
    assert_eq!(format_storage(1536.0), "1.50 GiB");
}

#[test]
fn fmt_time_is_non_empty() {
    assert!(!fmt_time(SystemTime::now()).is_empty());
}

#[test]
fn auth_failure_does_not_say_need_login_for_network_errors() {
    assert_eq!(
        auth_failure_label("连接微信读书服务失败，请检查网络和登录状态后重试。"),
        "检查失败"
    );
    assert_eq!(
        auth_failure_label("缺少下载组件 WeReadWorker.exe"),
        "检查失败"
    );
    assert_eq!(
            auth_failure_label(
                "微信读书的登录会话已失效，请点右上角账号按钮重新扫码登录，然后点“开始下载 / 继续下载”重试。已下载的章节会保留。"
            ),
            "需要登录"
        );
    assert_eq!(
        auth_failure_label(
            "还没有配置微信读书基础凭证。请点顶栏「登录 / 切换账号」完成登录后重试。"
        ),
        "需要登录"
    );
}

#[test]
fn star_card_sits_at_sidebar_bottom_without_clipping() {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(216.0, 650.0),
        )),
        ..Default::default()
    };
    let mut card_bottom = 0.0f32;
    let mut full = ctx.run_ui(raw, |ui| {
        // 模拟侧栏：上方导航占掉约 370px，下面放 Star 卡片。
        ui.set_width(216.0);
        ui.add_space(370.0);
        place_star_card(ui);
        card_bottom = ui.min_rect().max.y;
    });
    // run_ui 产出的纹理增量必须由后端处理；这里只是布局测试，显式清空再 drop，
    // 否则 epaint 会按「未应用的增量」panic。
    full.textures_delta.clear();
    assert!(
        card_bottom <= 650.0,
        "star card clipped below sidebar bottom: {card_bottom}"
    );
    assert!(
        card_bottom >= 600.0,
        "star card should sit near the bottom: {card_bottom}"
    );
}

fn collect_shape_text(shape: &egui::Shape, out: &mut String) {
    match shape {
        egui::Shape::Text(t) => {
            out.push_str(t.galley.text());
            out.push('\n');
        }
        egui::Shape::Vec(v) => {
            for s in v {
                collect_shape_text(s, out);
            }
        }
        _ => {}
    }
}

// 端到端检查：真的把更新弹窗画出来，断言屏幕上出现的文字不含 Markdown 标记。
// 之前只测了纯函数和三个页面截图，弹窗没人渲染过，才会漏出原始 `###`/`- `。
#[test]
fn update_dialog_renders_markdown_notes_not_raw() {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1120.0, 720.0),
        )),
        ..Default::default()
    };
    let mut app = App::demo_app(&ctx, Page::Workshop);
    app.modal = Modal::Update {
            release: updater::Release {
                version: "1.0.13".into(),
                raw_tag: "v1.0.13".into(),
                setup_url: "https://github.com/nianqianha/WeReadDownloader/releases/download/v1.0.13/WeReadDownloader-Setup.exe".into(),
                setup_sha256: "0".repeat(64),
                notes: "## Rust 重构版\n\n### 界面\n- 侧栏分组导航\n- **粗体**、`代码`、[链接](https://example.test)\n".into(),
                prerelease: false,
                draft: false,
                source: "api".into(),
            },
        };
    // egui 第一帧只做布局测量，Window 的内容第二帧才真正产出绘制形状。
    let mut first = ctx.run_ui(raw.clone(), |ui| app.paint(ui));
    first.textures_delta.clear();
    let mut full = ctx.run_ui(raw, |ui| app.paint(ui));
    full.textures_delta.clear();
    let mut text = String::new();
    for cs in &full.shapes {
        collect_shape_text(&cs.shape, &mut text);
    }
    assert!(
        text.contains("发现新版本 v1.0.13"),
        "dialog title missing: {text}"
    );
    assert!(text.contains("侧栏分组导航"), "bullet missing: {text}");
    assert!(
        text.contains("粗体") && text.contains("代码") && text.contains("链接"),
        "inline text missing: {text}"
    );
    for marker in ["## ", "### ", "**", "- 侧栏", "]("] {
        assert!(
            !text.contains(marker),
            "raw markdown {marker:?} leaked: {text}"
        );
    }
}

fn render_app_frames(app: &mut App, ctx: &egui::Context) -> String {
    app.tick(ctx);
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1120.0, 720.0),
        )),
        ..Default::default()
    };
    let mut first = ctx.run_ui(raw.clone(), |ui| app.paint(ui));
    first.textures_delta.clear();
    let mut full = ctx.run_ui(raw, |ui| app.paint(ui));
    full.textures_delta.clear();
    let mut text = String::new();
    for cs in &full.shapes {
        collect_shape_text(&cs.shape, &mut text);
    }
    text
}

fn press_key(app: &mut App, ctx: &egui::Context, key: egui::Key) {
    for pressed in [true, false] {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1120., 720.),
            )),
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        ctx.run_ui(raw, |ui| app.paint(ui)).textures_delta.clear();
        app.tick(ctx);
    }
}

#[test]
fn history_keeps_the_page_across_navigation_and_clamps_after_refresh() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Downloads);
    app.history = LocalList::loaded(vec![HistoryEntry::default(); 101]);
    app.history.rows[100].title = "末页记录".into();
    app.history_page = 2;
    app.switch_page(Page::Storage);
    app.switch_page(Page::Downloads);
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("第 3 / 3 页") && text.contains("末页记录"));
    press_key(&mut app, &ctx, egui::Key::F5);
    assert!(
        app.history.ready() && app.exports.ready(),
        "demo refresh must stay offline"
    );
    app.history.invalidate();
    assert!(render_app_frames(&mut app, &ctx).contains("末页记录"));
    assert_eq!(app.history_page, 2);
    app.history = LocalList::loaded(vec![HistoryEntry::default(); 100]);
    assert!(render_app_frames(&mut app, &ctx).contains("第 2 / 2 页"));
    app.history = LocalList::loaded(Vec::new());
    assert!(render_app_frames(&mut app, &ctx).contains("还没有下载记录"));
    assert_eq!(app.history_page, 0);
}

#[test]
fn workshop_shelf_and_storage_share_a_lazy_scan_until_refresh() {
    let ctx = egui::Context::default();
    let mut app = App::demo_with_current_fonts(&ctx, Page::Workshop);
    (app.backend, app.rx) = service::create_backend(Arc::new(|| {}));
    app.creds_ok = false;
    let selected = std::mem::take(&mut app.selection);
    let dir = std::env::temp_dir().join(format!("weread-views-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    app.change_output_dir(dir.clone());
    app.start_local_reads(&ctx);
    assert!(
        !app.exports.reading(),
        "an empty workshop has no need to scan"
    );
    app.selection = selected;
    app.start_local_reads(&ctx);
    assert!(app.exports.reading());
    app.exports.wait_for_read();
    fs::remove_dir(&dir).unwrap();

    // The missing directory must only become visible after an explicit refresh.
    for page in [Page::Shelf, Page::Storage] {
        app.switch_page(page);
        app.start_local_reads(&ctx);
        assert!(app.exports.ready() && !app.exports.reading());
    }
    app.current_export_job = Some(1);
    press_key(&mut app, &ctx, egui::Key::F5);
    assert!(app.exports.pending() && !app.exports.reading());
    assert!(app.history.pending() && !app.history.reading());
    app.current_export_job = None;
    render_app_frames(&mut app, &ctx);
    app.exports.wait_for_read();
    assert!(app.exports.error.is_some());
    assert!(app.jobs.is_empty());
}

#[test]
fn changing_directories_discards_an_old_scan_and_distinguishes_failure_from_empty() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Shelf);
    let old = app.exports.rows.clone();
    app.exports.invalidate();
    app.exports.start(&ctx, move |_| Ok(old));
    app.change_output_dir("new".into());
    app.change_output_dir("newer".into());
    app.exports.wait_for_read();
    assert!(app.exports.rows.is_empty());
    assert_eq!(app.book_state("12000001"), BookState::Checking);
    app.exports.start(&ctx, |_| Err("无法访问下载目录".into()));
    app.exports.wait_for_read();
    assert_eq!(app.book_state("12000001"), BookState::Unknown);
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("重试") && !text.contains("当前下载目录没有"));
    app.switch_page(Page::Storage);
    assert!(!render_app_frames(&mut app, &ctx).contains("已完成的书"));
    app.exports.invalidate();
    app.exports.start(&ctx, |_| Ok(Vec::new()));
    app.exports.wait_for_read();
    assert_eq!(app.book_state("12000001"), BookState::Missing);
    app.switch_page(Page::Shelf);
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("刷新本机") && text.contains("当前下载目录没有"));
}

#[test]
fn a_queue_can_pause_before_the_scan_has_released_the_checkpoint_lock() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    let (locked, acquired) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    app.exports.invalidate();
    app.exports.start(&ctx, move |request| {
        let _guard = request.enter_guard().unwrap();
        locked.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        Ok(Vec::new())
    });
    acquired.recv_timeout(Duration::from_secs(5)).unwrap();
    app.start_queue(&ctx);
    app.try_start_export(&ctx);
    assert!(app.pending_export.is_some());
    assert!(app.status.contains("等待本机文件检查"));
    app.pause_or_stop(&ctx);
    assert!(app.queue.paused() && app.current_export_job.is_none());
    assert!(app.pending_export.is_none());
    app.start_queue(&ctx);
    assert!(app.pending_export.is_some());
    release.send(()).unwrap();
    app.exports.wait_for_read();
    app.try_start_export(&ctx);
    assert!(app.pending_export.is_none());
    assert!(app.current_export_job.is_some() && app.exports.pending());
    assert!(app.status.contains("正在下载"));
    assert_eq!(app.book_state("12000001"), BookState::Deferred);
}

#[test]
fn a_slow_read_outside_the_checkpoint_lock_does_not_delay_the_queue() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    let (release, wait) = std::sync::mpsc::channel();
    let (report, denied) = std::sync::mpsc::channel();
    app.exports.invalidate();
    app.exports.start(&ctx, move |request| {
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        report.send(request.enter_guard().is_none()).unwrap();
        Ok(Vec::new())
    });
    app.start_queue(&ctx);
    assert!(app.current_export_job.is_some() && app.pending_export.is_none());
    release.send(()).unwrap();
    assert!(denied.recv_timeout(Duration::from_secs(5)).unwrap());
    app.exports.wait_for_read();
    assert!(app.exports.pending());
}

#[test]
fn login_replaces_expired_codes_and_validates_the_otp_on_enter() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    app.modal = Modal::Login;
    for event in [
        LoginEvent::Qr(PathBuf::new()),
        LoginEvent::Failed("扫码已过期".into()),
        LoginEvent::Otp("手机验证码".into()),
    ] {
        app.login_qr = Some(ctx.load_texture(
            "test",
            egui::ColorImage::filled([2, 2], CARD),
            Default::default(),
        ));
        app.login_otp = "1234".into();
        app.handle_login_event(event, &ctx);
        assert!(app.login_qr.is_none() && app.login_otp.is_empty());
        assert_eq!(
            render_app_frames(&mut app, &ctx)
                .matches(&app.login_status)
                .count(),
            1
        );
    }
    app.login_otp = "1".into();
    press_key(&mut app, &ctx, egui::Key::Enter);
    assert!(app.login_status.contains("4 位验证码"));
    press_key(&mut app, &ctx, egui::Key::Escape);
    assert!(app.login_otp.is_empty() && matches!(app.modal, Modal::None));
}

#[test]
fn manual_login_moves_focus_on_enter_and_clears_inputs_on_escape() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    app.open_manual_login();
    render_app_frames(&mut app, &ctx);
    let focus = || ctx.memory(|m| m.focused());
    let first = focus().expect("API Key should receive focus");
    app.creds_api_input = "invalid".into();
    press_key(&mut app, &ctx, egui::Key::Enter);
    assert!(focus().is_some_and(|id| id != first));
    assert!(app.login_manual_status.is_empty());
    press_key(&mut app, &ctx, egui::Key::Enter);
    assert!(app.login_manual_status.contains("wr_skey"));
    app.creds_skey_input = "invalid".into();
    press_key(&mut app, &ctx, egui::Key::Enter);
    assert!(app.login_manual_status.contains("API Key"));
    assert_eq!(focus(), Some(first));
    press_key(&mut app, &ctx, egui::Key::F5);
    assert!(app.history.ready() && app.exports.ready());
    press_key(&mut app, &ctx, egui::Key::Escape);
    assert!(matches!(app.modal, Modal::None));
    assert!(app.creds_api_input.is_empty() && app.creds_skey_input.is_empty());
}

#[test]
fn queue_failed_dialog_renders_retry_and_close() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    app.modal = Modal::QueueFailed {
            message: "成功 1 本，未完成 1 本。\n\n长夜行记：网络超时\n\n未完成的书已放回队列，点「重试失败项」会复用已有章节继续。".into(),
        };
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("队列结束（部分未完成）"), "{text}");
    assert!(text.contains("重试失败项"), "{text}");
    assert!(text.contains("关闭"), "{text}");
    assert!(
        text.contains("长夜行记") && text.contains("网络超时"),
        "{text}"
    );
}

#[test]
fn output_dir_dialog_renders_path_actions() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Settings);
    app.output_dir_input = r"D:\WeReadExport".into();
    app.modal = Modal::OutputDir;
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("新下载的 EPUB 会保存到这个目录"), "{text}");
    assert!(text.contains("读取成品和断点，不会移动已有文件"), "{text}");
    assert!(text.contains("恢复默认"), "{text}");
    assert!(text.contains("保存") && text.contains("取消"), "{text}");
}

#[test]
fn periodic_auth_check_runs_silently_only_when_idle() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    let status_before = app.status.clone();
    app.auth_recheck_at = Instant::now() - Duration::from_secs(1);
    app.maybe_periodic_auth_check(&ctx);
    assert!(app.silent_auth_pending);
    assert_eq!(app.auth_text, "检查中…");
    assert_eq!(app.status, status_before);
    assert!(app.jobs.values().any(|j| j.action == JobAction::Auth));
    assert!(app.auth_recheck_at > Instant::now());

    let mut busy = App::demo_app(&ctx, Page::Workshop);
    assert!(busy.queue.start());
    busy.auth_recheck_at = Instant::now() - Duration::from_secs(1);
    busy.maybe_periodic_auth_check(&ctx);
    assert!(!busy.jobs.values().any(|j| j.action == JobAction::Auth));
    assert!(busy.auth_recheck_at > Instant::now());
}

#[test]
fn settings_page_offers_output_dir_change() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Settings);
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("下载目录"), "{text}");
    assert!(text.contains("更改目录"), "{text}");
    assert!(text.contains("从新目录读取成品和断点"), "{text}");
    assert!(text.contains("已有文件留在原处"), "{text}");
}

#[test]
fn prepare_output_dir_creates_nested_and_rejects_file() {
    let root = std::env::temp_dir().join(format!("weread-output-dir-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let nested = root.join("nested").join("exports");
    prepare_output_dir(&nested).unwrap();
    assert!(nested.is_dir());
    let file = root.join("not-a-dir");
    fs::write(&file, b"x").unwrap();
    assert!(prepare_output_dir(&file).is_err());
    #[cfg(windows)]
    {
        let junction = root.join("link");
        let result = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&nested)
            .output()
            .unwrap();
        assert!(result.status.success());
        assert!(prepare_output_dir(&junction.join("new")).is_err());
        assert!(!nested.join("new").exists());
        fs::remove_dir(&junction).unwrap();
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn export_book_id_parses_directory_suffix() {
    use crate::exports::export_book_id;
    assert_eq!(export_book_id("山海旧闻-12000001"), "12000001");
    assert_eq!(export_book_id("山海旧闻-12000001.work"), "12000001");
    assert_eq!(export_book_id("_stale-山海旧闻-12000001"), "12000001");
    assert_eq!(export_book_id("没有编号的书"), "");
    assert_eq!(export_book_id("书-abc"), "");
}

#[test]
fn book_state_uses_book_id_and_renders_stateful_button() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    assert_eq!(app.book_state("12000001"), BookState::Done);
    assert_eq!(app.book_state("99999999"), BookState::Missing);
    app.exports.rows.push(ExportRow {
        name: "山海旧闻-12000003.work".into(),
        book_id: "12000003".into(),
        size_mb: 1.0,
        mtime: UNIX_EPOCH + std::time::Duration::from_secs(1),
        kind: ExportKind::Partial,
        verifiable: false,
        inventory: Default::default(),
        path: PathBuf::from("C:/Users/Public/WeReadDemo/exports/山海旧闻-12000003.work"),
    });
    assert_eq!(app.book_state("12000003"), BookState::Partial);
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("状态：已下载"), "{text}");
    assert!(text.contains("重新下载"), "{text}");

    app.selection.select(&BookRow {
        book_id: "99999999".into(),
        title: "新书".into(),
        ..Default::default()
    });
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("状态：未下载"), "{text}");
    assert!(text.contains("立即下载"), "{text}");
}

#[test]
fn download_runs_preflight_probe_before_export() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    let book = app.selection.book.clone().unwrap();
    app.start_download_for(&book, &ctx);
    assert!(app.jobs.values().any(|j| j.after_probe.is_some()));
    assert!(app.jobs.values().any(|j| j.action == JobAction::Probe));
    assert_eq!(app.status, format!("正在预检《{}》的第一章…", book.title));
}

#[test]
fn history_dialog_renders_export_actions() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Downloads);
    app.modal = Modal::History { export: true };
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("导出下载记录"), "{text}");
    assert!(text.contains("导出") && text.contains("取消"), "{text}");
    assert!(text.contains("JSON"), "{text}");
}

#[test]
fn import_path_requires_absolute_path() {
    assert!(normalize_user_path("relative.json").is_err());
}

fn job_id(app: &App, action: JobAction) -> u64 {
    let ids: Vec<u64> = app
        .jobs
        .iter()
        .filter_map(|(id, meta)| (meta.action == action).then_some(*id))
        .collect();
    assert_eq!(ids.len(), 1, "expected exactly one {action:?} job");
    ids[0]
}

fn end(app: &mut App, ctx: &egui::Context, job: u64, code: i32) {
    app.handle_event(Event::JobEnd { job, code }, ctx);
}

struct TestExport(PathBuf);

impl TestExport {
    fn new(app: &mut App, book_id: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "weread-test-queue-{}-{}-{}",
            std::process::id(),
            Local::now().timestamp_micros(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let sample = Self(root);
        app.output_dir = sample.0.clone();
        let dir = sample.0.join("书籍目录已改名");
        fs::create_dir(&dir).unwrap();
        let data = b"PK\x03\x0412345678901234567890";
        fs::write(dir.join("B.epub"), data).unwrap();
        let manifest = serde_json::json!({
            "version": 1, "title": "B", "book_id": book_id, "epub": "B.epub",
            "epub_size": data.len(), "chapters": []
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        sample
    }

    fn done_line(&self) -> String {
        format!("DONE {}", self.0.join("书籍目录已改名/B.epub").display())
    }
}

impl Drop for TestExport {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn queue_preserves_selection_and_failed_book_across_a_pause_and_a_single_download() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    let (a, b, c) = (
        app.results[0].clone(),
        app.results[1].clone(),
        app.results[2].clone(),
    );
    app.queue = DownloadQueue::default();
    app.select_book(c.clone());
    let info = job_id(&app, JobAction::BookInfo);
    app.handle_line(
        info,
        &format!(
            "BOOK_INFO\t{{\"bookId\":\"{}\",\"title\":\"C\"}}",
            c.book_id
        ),
    );
    end(&mut app, &ctx, info, 0);
    app.checked.extend([a.book_id.clone(), b.book_id.clone()]);
    app.enqueue_checked();
    app.start_queue(&ctx);
    let first = job_id(&app, JobAction::Export);
    assert_eq!(app.jobs[&first].book_id, a.book_id);
    assert_eq!(app.jobs.len(), 1, "queue must skip single-book preflight");
    end(&mut app, &ctx, first, 23);
    let second = job_id(&app, JobAction::Export);
    assert_eq!(app.jobs[&second].book_id, b.book_id);
    assert_eq!(app.queue.failed(), 1);
    app.handle_line(second, "[2/8] Fetching chapter UID 37");
    assert_eq!(app.progress, 0.25);
    app.pause_or_stop(&ctx);
    end(&mut app, &ctx, second, -1);
    assert!(app.queue.paused());
    assert_eq!(app.queue.pending[0].book_id, b.book_id);
    app.start_download_selected(&ctx);
    let probe = job_id(&app, JobAction::Probe);
    assert_eq!(app.jobs[&probe].book_id, c.book_id);
    app.handle_line(probe, "PROBE_OK; chapter_uid: 1");
    end(&mut app, &ctx, probe, 0);
    let single = job_id(&app, JobAction::Export);
    assert_eq!(app.jobs[&single].book_id, c.book_id);
    app.start_queue(&ctx);
    assert!(app.queue.paused());
    end(&mut app, &ctx, single, 0);
    assert!(app.status.contains("完成标记"));
    assert_eq!(app.retry_book.as_ref().unwrap().book_id, c.book_id);
    app.start_queue(&ctx);
    let resumed = job_id(&app, JobAction::Export);
    assert_eq!(app.jobs[&resumed].book_id, b.book_id);
    assert_eq!(app.progress, 0.0);
    app.handle_line(second, "[8/8] Fetching chapter UID 50");
    assert_eq!(app.progress, 0.0, "ignore events from the paused job");
    app.handle_line(resumed, "[3/8] Fetching chapter UID 38");
    assert_eq!(app.progress, 0.375);
    assert_eq!(app.queue.failed(), 1);
    let export = TestExport::new(&mut app, &b.book_id);
    app.handle_line(resumed, &export.done_line());
    end(&mut app, &ctx, resumed, 0);
    assert!(matches!(app.modal, Modal::QueueFailed { .. }));
    assert_eq!(app.queue.pending.len(), 1);
    assert_eq!(app.queue.pending[0].book_id, a.book_id);
    assert!(app.status.contains("1 本成功"));
    assert_eq!(
        app.run_log
            .iter()
            .filter(|s| s.contains("下载完成"))
            .count(),
        1
    );
    assert!(app.selection.matches(&c.book_id));
    assert_eq!(app.selection.details.as_ref().unwrap()["title"], "C");
    assert!(app.run_log.last().unwrap().contains(&b.title));
    assert!(!app.run_log.last().unwrap().contains("bookId"));
}

#[test]
fn manual_probe_and_failed_automatic_probe_do_not_export() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    app.start_probe();
    let manual = job_id(&app, JobAction::Probe);
    app.handle_line(manual, "PROBE_OK; chapter_uid: 3");
    end(&mut app, &ctx, manual, 0);
    assert!(app.jobs.is_empty());
    assert!(app.status.contains("检查通过"));
    for (line, code) in [
        ("", 0),
        ("FAILED missing chapter", 0),
        ("PROBE_OK; chapter_uid: 1", 2),
    ] {
        app.start_download_selected(&ctx);
        let job = job_id(&app, JobAction::Probe);
        app.handle_line(job, line);
        end(&mut app, &ctx, job, code);
        assert!(app.jobs.is_empty());
        assert!(app.retry_book.is_some());
        assert!(app.status.contains("未开始下载"));
    }
}

#[test]
fn search_invalidates_old_detail_and_distinguishes_failure_from_empty() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    app.select_book(app.results[1].clone());
    let old = job_id(&app, JobAction::BookInfo);
    app.start_search();
    let search = job_id(&app, JobAction::Search);
    app.handle_line(
        old,
        "BOOK_INFO\t{\"bookId\":\"12000002\",\"title\":\"过期详情\"}",
    );
    end(&mut app, &ctx, old, 0);
    assert!(app.selection.book.is_none() && app.selection.details.is_none());
    end(&mut app, &ctx, search, 2);
    assert!(matches!(app.search_state, SearchState::Failed(_)));
    assert!(render_app_frames(&mut app, &ctx).contains("重新搜索"));
    app.start_search();
    let next = job_id(&app, JobAction::Search);
    app.handle_line(search, "123\t误入结果\t作者\t\t800\t100");
    end(&mut app, &ctx, search, 0);
    assert!(matches!(app.search_state, SearchState::Searching));
    end(&mut app, &ctx, next, 0);
    assert!(matches!(app.search_state, SearchState::Finished));
    assert!(app.results.is_empty());
    assert!(render_app_frames(&mut app, &ctx).contains("没有找到匹配的书籍"));
}

#[test]
fn verification_count_and_icon_match_the_worker_result() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Shelf);
    for failed in [false, true] {
        app.start_verify_exports(&ctx);
        let job = job_id(&app, JobAction::Verify);
        if failed {
            app.handle_line(job, "VERIFY_FAIL 示例: 缺少章节");
        }
        app.handle_line(
            job,
            if failed {
                "VERIFY_SUMMARY ok=3 fail=1"
            } else {
                "VERIFY_SUMMARY ok=3 fail=0"
            },
        );
        end(&mut app, &ctx, job, i32::from(failed));
        let Modal::Notice { title, message } = &app.modal else {
            panic!("missing notice")
        };
        let text = format!("通过 3 本，失败 {} 项。", usize::from(failed));
        assert!(message.contains(&text) && app.status.contains(&text));
        assert_eq!(
            notice_theme(title, message).0,
            if failed { RED } else { ACCENT }
        );
        app.modal = Modal::None;
        app.switch_page(Page::Workshop);
        assert!(render_app_frames(&mut app, &ctx).contains(&text));
    }
}

#[test]
fn switching_login_sessions_discards_already_queued_events() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    app.modal = Modal::Login;
    app.login_handle = Some(service::LoginHandle::for_test(7));
    app.login_status = "等待扫码".into();
    for event in [
        LoginEvent::Ok("旧用户".into()),
        LoginEvent::Failed("旧会话已取消".into()),
        LoginEvent::Otp("旧验证码".into()),
    ] {
        app.handle_event(Event::Login { session: 6, event }, &ctx);
    }
    assert!(matches!(app.modal, Modal::Login));
    assert_eq!(app.login_status, "等待扫码");
    assert!(!app.login_otp_needed);
    app.handle_event(
        Event::Login {
            session: 7,
            event: LoginEvent::Otp("新验证码".into()),
        },
        &ctx,
    );
    assert!(app.login_otp_needed);
    assert_eq!(app.login_status, "新验证码");
    app.login_handle = None;
    app.handle_event(
        Event::Login {
            session: 7,
            event: LoginEvent::Failed("已取消".into()),
        },
        &ctx,
    );
    assert_eq!(app.login_status, "新验证码");
}

#[test]
fn shelf_is_committed_only_on_success_and_late_account_events_are_ignored() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Shelf);
    let initial = app.shelf_rows.len();
    app.start_shelf();
    let first = job_id(&app, JobAction::Shelf);
    app.handle_line(first, "SHELF	[]");
    assert_eq!(app.shelf_rows.len(), initial);
    end(&mut app, &ctx, first, 2);
    assert!(!app.shelf_loaded);
    assert_eq!(app.shelf_rows.len(), initial);
    assert!(render_app_frames(&mut app, &ctx).contains("刷新失败"));
    app.start_shelf();
    let next = job_id(&app, JobAction::Shelf);
    app.handle_line(next, "SHELF	[]");
    end(&mut app, &ctx, next, 0);
    assert!(app.shelf_loaded && app.shelf_rows.is_empty());
    assert!(render_app_frames(&mut app, &ctx).contains("暂无书籍"));
    app.start_shelf();
    let late = job_id(&app, JobAction::Shelf);
    app.check_auth();
    let auth = job_id(&app, JobAction::Auth);
    app.invalidate_account_view();
    app.handle_line(late, "SHELF\t[{\"bookId\":\"123\",\"title\":\"旧书架\"}]");
    end(&mut app, &ctx, late, 0);
    end(&mut app, &ctx, auth, 0);
    assert!(!app.shelf_loaded && !app.shelf_loading && app.shelf_rows.is_empty());
    assert!(!app.auth_ok && app.results.is_empty() && app.selection.book.is_none());
}

#[test]
fn unfinished_search_keeps_partial_results_and_retry() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    app.start_search();
    let id = job_id(&app, JobAction::Search);
    app.handle_line(id, "123\t前一条有效结果\t作者\t\t800\t100");
    app.handle_line(id, "FAILED 查询未完成");
    end(&mut app, &ctx, id, 1);
    assert_eq!(app.results.len(), 1);
    let text = render_app_frames(&mut app, &ctx);
    assert!(text.contains("前一条有效结果") && text.contains("重新搜索"));
}

// 窗口隐藏到托盘或菜单栏后 eframe 不再调用 paint/ui，只能靠 App::logic 里的 tick 推进事件。
#[test]
fn background_tick_processes_worker_events_without_any_ui_frame() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    let (tx, rx) = std::sync::mpsc::channel();
    app.rx = rx;
    app.update_downloading = true;
    tx.send(Event::SetupDownloaded {
        path: None,
        version: "1.0.14".into(),
        sha256: String::new(),
    })
    .unwrap();
    app.tick(&ctx);
    assert!(!app.update_downloading);
    assert!(matches!(app.modal, Modal::Notice { .. }));
}

#[test]
fn cover_cache_eviction_releases_requested_marker() {
    let mut covers: HashMap<String, ()> = HashMap::new();
    let mut requested: HashSet<String> = HashSet::new();
    let mut order: VecDeque<String> = VecDeque::new();
    for i in 0..MAX_COVER_CACHE + 2 {
        let id = format!("book-{i}");
        requested.insert(id.clone());
        order.push_back(id.clone());
        covers.insert(id, ());
        evict_cover_entries(
            &mut covers,
            &mut requested,
            &mut order,
            MAX_COVER_CACHE,
            &format!("book-{i}"),
        );
    }
    assert_eq!(covers.len(), MAX_COVER_CACHE);
    assert!(!covers.contains_key("book-0"));
    assert!(!requested.contains("book-0"));
    assert!(!requested.contains("book-1"));
    assert!(requested.contains("book-2"));
    assert!(requested.contains(&format!("book-{}", MAX_COVER_CACHE + 1)));
}

#[test]
fn bulk_protocol_lines_are_not_logged_or_added_to_run_log() {
    assert!(is_bulk_protocol_line(JobAction::Shelf, "SHELF\t[]"));
    assert!(is_bulk_protocol_line(JobAction::Search, "123\t书名\t作者"));
    assert!(is_bulk_protocol_line(JobAction::BookInfo, "BOOK_INFO\t{}"));
    assert!(!is_bulk_protocol_line(JobAction::Shelf, "FAILED x"));
    assert!(plain_run_line("123\t书名\t作者").is_empty());
}

#[test]
fn notice_theme_keeps_success_with_omissions_positive_and_errors_red() {
    let omissions = "插图 1 张未能取回（无法取回）";
    assert_eq!(notice_theme("下载成功（附说明）", omissions).0, ACCENT);
    assert_eq!(notice_theme("队列下载完成（附说明）", omissions).0, ACCENT);
    assert_eq!(
        notice_theme("设置未保存", "设置未保存，已保留原值。x").0,
        RED
    );
    assert_eq!(notice_theme("清理未完成", "x").0, RED);
}

#[test]
fn login_button_label_follows_auth_status_not_only_saved_credentials() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    assert_eq!(app.login_button_label(), "示例账号");
    app.auth_ok = false;
    app.auth_text = "需要登录".into();
    assert_eq!(app.login_button_label(), "需重新登录");
    app.auth_text = "检查中…".into();
    assert_eq!(app.login_button_label(), "检查登录中…");
    app.creds_ok = false;
    assert_eq!(app.login_button_label(), "登录 / 切换账号");
}

#[test]
fn account_invalidation_clears_queue_and_cover_cache() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    assert!(!app.queue.pending.is_empty());
    app.cover_requested.insert("x".into());
    app.invalidate_account_view();
    assert!(app.queue.pending.is_empty());
    assert!(app.cover_requested.is_empty());
}
