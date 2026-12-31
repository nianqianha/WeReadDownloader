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

#[test]
fn core_actions_stay_visible() {
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
        for (page, scenario, required) in [
            (
                Page::Workshop,
                "",
                &[
                    "搜索",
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
                &["开始队列下载", "清空队列", "关闭"],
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
