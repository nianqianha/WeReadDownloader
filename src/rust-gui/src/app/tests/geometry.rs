use super::*;

struct Label {
    text: String,
    bounds: egui::Rect,
    clip: egui::Rect,
    elided: bool,
}

fn collect(shape: &egui::Shape, clip: egui::Rect, labels: &mut Vec<Label>) {
    match shape {
        egui::Shape::Vec(children) => {
            for child in children {
                collect(child, clip, labels);
            }
        }
        egui::Shape::Text(t) => labels.push(Label {
            text: t.galley.text().to_owned(),
            bounds: t.galley.rect.translate(t.pos.to_vec2()),
            clip,
            elided: t.galley.elided,
        }),
        _ => {}
    }
}

fn resumable_book() -> ExportRow {
    let root = std::env::temp_dir().join(format!(
        "weread-shelf-{}-{}",
        std::process::id(),
        Local::now().timestamp_micros()
    ));
    fs::create_dir(&root).unwrap();
    let work = root.join("断点-77.work");
    fs::create_dir(&work).unwrap();
    let state = serde_json::json!({"version":1,"book_id":"77","title":"断点","completed":0,"total":1,"chapter_uids":["42"]});
    fs::write(work.join("state.json"), state.to_string()).unwrap();
    let rows = scan_exports(&root, &Default::default());
    fs::remove_dir_all(root).unwrap();
    let row = rows.unwrap().pop().unwrap();
    assert!(row.reclaimable());
    row
}

#[test]
fn core_actions_stay_visible() {
    let partial = resumable_book();
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
        for (page, scenario, required) in [
            (
                Page::Workshop,
                "",
                &[
                    "搜索",
                    "多选",
                    "加入队列",
                    "先检查第一章",
                    "重新下载",
                    "队列 1",
                    "打开下载目录",
                    "查看技术日志",
                    "划线",
                ][..],
            ),
            (
                Page::Shelf,
                "",
                &["刷新书架", "刷新本机", "本机已导出", "校验 EPUB", "打开"],
            ),
            (Page::Downloads, "", &["刷新记录", "导入记录", "导出记录"]),
            (Page::Shelf, "partial", &["清理断点", "打开", "删除"]),
            (Page::Shelf, "mixed", &["清理断点", "打开", "删除"]),
            (
                Page::Downloads,
                "history-pages",
                &[
                    "上一页",
                    "下一页",
                    "第 2 / 3 页",
                    "完成时间",
                    "书名",
                    "书籍 ID",
                    "导入记录",
                    "导出记录",
                ],
            ),
            (
                Page::Downloads,
                "history-error",
                &["重试", "上一页", "下一页", "第 2 / 3 页"],
            ),
            (Page::RunLog, "", &["demo progress"]),
            (Page::Storage, "", &["已完成的书", "可回收", "刷新本机"]),
            (
                Page::Shelf,
                "refreshing",
                &["正在刷新，当前显示上次结果…", "刷新本机", "打开"],
            ),
            (
                Page::Settings,
                "",
                &["更改目录", "扫码登录", "检查登录状态"],
            ),
            (
                Page::Workshop,
                "queue",
                &[
                    "ID 12000002",
                    "示例作者乙",
                    "ID 12000003",
                    "示例作者丙",
                    "开始队列下载",
                    "清空队列",
                    "关闭",
                ],
            ),
            (Page::Workshop, "clear-queue", &["取消", "确认清空"]),
            (
                Page::Workshop,
                "same-title",
                &["ID 12000002", "ID 12000003", "清空队列"],
            ),
            (
                Page::Workshop,
                "long",
                &[
                    "下一页",
                    "重新下载",
                    "先检查第一章",
                    "打开下载目录",
                    "书籍 ID：12000001",
                    "暂无简介。",
                ],
            ),
            (Page::Workshop, "search-error", &["重新搜索", "搜索"]),
            (
                Page::Workshop,
                "signed-out",
                &["扫码登录", "填写凭证", "登录 / 切换账号", "搜索"],
            ),
            (
                Page::Workshop,
                "login-dialog",
                &["登录微信读书", "重新获取二维码", "手动输入凭证", "关闭"],
            ),
            (
                Page::Workshop,
                "otp-dialog",
                &[
                    "登录微信读书",
                    "重新获取二维码",
                    "4 位验证码",
                    "提交验证码",
                    "关闭",
                ],
            ),
            (
                Page::Workshop,
                "manual-dialog",
                &["登录微信读书", "保存并使用", "取消"],
            ),
        ] {
            // 各场景独立，使用 egui 内置字体检查排版边界。
            let ctx = egui::Context::default();
            let mut app = App::demo_with_current_fonts(&ctx, page);
            let mut time = 0.0;
            app.run_log.push("demo progress".into());
            match scenario {
                // 仅绘制弹窗，不能调用会启动扫码服务的 open_login_modal。
                "login-dialog" => {
                    app.modal = Modal::Login;
                    app.login_qr = Some(ctx.load_texture(
                        "test",
                        egui::ColorImage::filled([2, 2], CARD),
                        Default::default(),
                    ));
                    app.login_status = "请用手机微信读书「扫一扫」扫描上方二维码。".into();
                }
                "otp-dialog" => {
                    app.modal = Modal::Login;
                    app.handle_login_event(
                        LoginEvent::Otp("请检查手机上的验证码".repeat(50)),
                        &ctx,
                    );
                }
                "manual-dialog" => app.open_manual_login(),
                "history-pages" | "history-error" => {
                    app.history = LocalList::loaded(vec![HistoryEntry::default(); 120]);
                    app.history_page = 1;
                    if scenario == "history-error" {
                        app.history.invalidate();
                        app.history.error = Some("读取记录失败，请检查目录权限。".repeat(12));
                    }
                }
                "refreshing" => app.exports.invalidate(),
                "partial" => app.exports = LocalList::loaded(vec![partial.clone()]),
                "mixed" => app.exports.rows[0] = partial.clone(),
                "same-title" => {
                    app.demo_scenario("queue");
                    for book in &mut app.queue.pending {
                        book.title = "同名书".repeat(40);
                    }
                    app.queue.pending[0].author = "长作者名".repeat(40);
                    app.queue.pending[1].author.clear();
                }
                "clear-queue" => {
                    app.demo_scenario("queue");
                    app.modal = Modal::ConfirmClearQueue;
                }
                _ => app.demo_scenario(scenario),
            }
            for (w, h) in [(1120., 680.), (980., 580.)] {
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
                let mut labels = Vec::new();
                // 与截图工具一致，等待弹窗定位和滚动区布局稳定。
                for frame in 0..4 {
                    time += 0.25;
                    let mut raw = egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(time),
                        ..Default::default()
                    };
                    raw.viewports
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(scale);
                    let mut output = ctx.run_ui(raw, |ui| app.paint(ui));
                    output.textures_delta.clear();
                    if frame == 3 {
                        assert_eq!(output.pixels_per_point, scale);
                        if page == Page::Storage {
                            // Text can fit even when the last tile overflows the page.
                            let tiles: Vec<_> = output
                                .shapes
                                .iter()
                                .filter_map(|cs| {
                                    if let egui::Shape::Rect(r) = &cs.shape {
                                        if r.fill == SUNKEN && r.rect.height() > 48.0 {
                                            return Some(r.rect);
                                        }
                                    }
                                    None
                                })
                                .collect();
                            assert_eq!(tiles.len(), 4, "{w}x{h} @{scale}: {tiles:?}");
                            for tile in &tiles {
                                assert!(
                                    tile.right() <= screen.right() - 28.0,
                                    "{w}x{h} @{scale}: 存储统计越过页边距 {tile:?}"
                                );
                                assert!(
                                    (tile.top() - tiles[0].top()).abs() <= 1.0,
                                    "{w}x{h} @{scale}: 存储统计未对齐 {tile:?}"
                                );
                            }
                        }
                        for cs in output.shapes {
                            collect(&cs.shape, screen.intersect(cs.clip_rect), &mut labels);
                        }
                    }
                }
                let case = format!("{} {scenario} {w}x{h} @{scale}", page.title());
                let visible = |text: &str| {
                    labels
                        .iter()
                        .filter(|l| {
                            l.text == text
                                && !l.elided
                                && l.bounds.is_positive()
                                && l.clip.expand(1.0 / scale).contains_rect(l.bounds)
                        })
                        .map(|l| l.bounds)
                        .collect::<Vec<_>>()
                };
                for &text in required {
                    assert!(
                        !visible(text).is_empty(),
                        "{case}: {text:?} 不可见，文字边界、裁剪区、是否截断 {:?}",
                        labels
                            .iter()
                            .filter(|l| l.text == text)
                            .map(|l| (l.bounds, l.clip, l.elided))
                            .collect::<Vec<_>>()
                    );
                }
                if page == Page::Shelf && matches!(scenario, "" | "mixed") {
                    for action in ["打开", "删除"] {
                        assert_eq!(visible(action).len(), 2, "{case}: 两行本机记录应能完整操作");
                    }
                }
                if page == Page::Workshop && scenario.is_empty() {
                    let title = &app.selection.book.as_ref().unwrap().title;
                    let titles = visible(title);
                    assert!(
                        titles
                            .iter()
                            .any(|a| titles.iter().any(|b| a.right() < b.left())),
                        "{case}: 列表和详情应同时显示选中书 {title}: {titles:?}"
                    );
                }
            }
        }
    }
}

// Drive the rendered buttons rather than assuming a fixed dialog position.
fn click_queue_button(app: &mut App, ctx: &egui::Context, text: &str) {
    click_with_escape(app, ctx, text, false);
}

fn click_with_escape(app: &mut App, ctx: &egui::Context, text: &str, escape: bool) {
    let mut frame = |events| {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(980., 580.),
            )),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(raw, |ui| app.paint(ui));
        output.textures_delta.clear();
        output.shapes
    };
    for _ in 0..3 {
        let _ = frame(Vec::new());
    }
    let mut labels = Vec::new();
    for cs in frame(Vec::new()) {
        collect(&cs.shape, cs.clip_rect, &mut labels);
    }
    let pos = labels
        .iter()
        .find(|l| l.text == text)
        .expect("queue button")
        .bounds
        .center();
    for pressed in [true, false] {
        let mut events = vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            },
        ];
        if escape && !pressed {
            for pressed in [true, false] {
                events.push(egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
        }
        let _ = frame(events);
    }
}

#[test]
fn queue_dialog_closes_when_the_last_book_finishes() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    assert_eq!(app.queue.remaining(), 1);
    assert!(app.queue.start());
    assert!(app.queue.next_book().is_some());
    app.open_queue_modal();
    assert!(matches!(app.modal, Modal::Queue));
    assert!(matches!(
        app.queue.finish(Ok(String::new())),
        Next::Complete { .. }
    ));
    let text = render_app_frames(&mut app, &ctx);
    assert!(matches!(app.modal, Modal::None));
    assert!(!text.contains("清空队列"));
}

#[test]
fn clearing_a_paused_queue_needs_confirmation_and_keeps_failures_on_cancel() {
    let ctx = egui::Context::default();
    let mut app = App::demo_app(&ctx, Page::Workshop);
    app.demo_scenario("queue");
    app.start_queue(&ctx);
    let first = job_id(&app, JobAction::Export);
    end(&mut app, &ctx, first, 23);
    let second = job_id(&app, JobAction::Export);
    app.pause_or_stop(&ctx);
    end(&mut app, &ctx, second, -1);
    assert!(app.status.contains("待下载 1 本，已失败 1 本"));
    app.open_queue_modal();
    let text = render_app_frames(&mut app, &ctx);
    for label in [
        "队列 2",
        "下载队列（2 本）",
        "未完成",
        "ID 12000002",
        "ID 12000003",
    ] {
        assert!(text.contains(label), "队列缺少 {label}");
    }
    for action in ["取消", "Esc", "同时确认和取消"] {
        click_queue_button(&mut app, &ctx, "清空队列");
        assert!(matches!(app.modal, Modal::ConfirmClearQueue));
        assert!(render_app_frames(&mut app, &ctx).contains("移除全部 2 本书"));
        match action {
            "Esc" => press_key(&mut app, &ctx, egui::Key::Escape),
            "取消" => click_queue_button(&mut app, &ctx, "取消"),
            _ => click_with_escape(&mut app, &ctx, "确认清空", true),
        }
        assert!(matches!(app.modal, Modal::Queue));
        assert!(app.queue.paused());
        assert_eq!(app.queue.failed(), 1);
        assert_eq!(app.queue.pending[0].book_id, "12000003");
    }
    click_queue_button(&mut app, &ctx, "清空队列");
    click_queue_button(&mut app, &ctx, "确认清空");
    assert!(matches!(app.modal, Modal::None));
    assert!(app.queue.pending.is_empty());
    assert_eq!(app.queue.failed(), 0);
    assert!(!app.queue.paused());
}
