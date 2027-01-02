use super::*;

pub(super) fn paint_side_gradient(ui: &egui::Ui) {
    let rect = ui.max_rect();
    let top = Color32::from_rgb(0x2A, 0x36, 0x44);
    let mid = Color32::from_rgb(0x27, 0x32, 0x3F);
    let bot = Color32::from_rgb(0x24, 0x30, 0x3C);
    let steps = 48;
    for i in 0..steps {
        let t = (i as f32 + 0.5) / steps as f32;
        let c = if t < 0.55 {
            lerp_color(top, mid, t / 0.55)
        } else {
            lerp_color(mid, bot, (t - 0.55) / 0.45)
        };
        let y0 = rect.top() + rect.height() * i as f32 / steps as f32;
        let y1 = rect.top() + rect.height() * (i + 1) as f32 / steps as f32;
        ui.painter().rect_filled(
            egui::Rect::from_min_max(egui::pos2(rect.left(), y0), egui::pos2(rect.right(), y1)),
            0.0,
            c,
        );
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgb(
        (a.r() as f32 + (b.r() as f32 - a.r() as f32) * t).round() as u8,
        (a.g() as f32 + (b.g() as f32 - a.g() as f32) * t).round() as u8,
        (a.b() as f32 + (b.b() as f32 - a.b() as f32) * t).round() as u8,
    )
}

// 侧栏线性图标：用 painter 画统一 1.6px 线条，避免字体字符大小/风格不一。
pub(super) fn draw_nav_icon(ui: &mut egui::Ui, page: Page, active: bool) {
    let size = 18.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(size, size), egui::Sense::hover());
    let color = if active { SIDE_ICON_ON } else { SIDE_TXT };
    let stroke = Stroke::new(1.6, color);
    let c = rect.center();
    let h = size * 0.5;
    match page {
        Page::Workshop => {
            // 四宫格
            for (ox, oy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let r = egui::Rect::from_center_size(
                    c + Vec2::new(ox * 4.5, oy * 4.5),
                    Vec2::new(6.0, 6.0),
                );
                ui.painter()
                    .rect_stroke(r, 1.5, stroke, egui::StrokeKind::Middle);
            }
        }
        Page::Shelf => {
            // 书本：两页 + 书脊
            let r = egui::Rect::from_center_size(c, Vec2::new(h * 1.5, h * 1.7));
            ui.painter()
                .rect_stroke(r, 1.5, stroke, egui::StrokeKind::Middle);
            ui.painter().line_segment(
                [
                    c + Vec2::new(-r.width() * 0.28, -r.height() * 0.5),
                    c + Vec2::new(-r.width() * 0.28, r.height() * 0.5),
                ],
                stroke,
            );
        }
        Page::Downloads => {
            // 向下箭头落入托盘
            ui.painter().line_segment(
                [c + Vec2::new(0.0, -h * 0.85), c + Vec2::new(0.0, h * 0.3)],
                stroke,
            );
            ui.painter().line_segment(
                [c + Vec2::new(-4.0, h * 0.05), c + Vec2::new(0.0, h * 0.4)],
                stroke,
            );
            ui.painter().line_segment(
                [c + Vec2::new(4.0, h * 0.05), c + Vec2::new(0.0, h * 0.4)],
                stroke,
            );
            ui.painter().line_segment(
                [c + Vec2::new(-6.0, h * 0.75), c + Vec2::new(6.0, h * 0.75)],
                stroke,
            );
        }
        Page::RunLog => {
            // 列表三行
            for oy in [-5.0, 0.0, 5.0] {
                ui.painter()
                    .line_segment([c + Vec2::new(-6.0, oy), c + Vec2::new(6.0, oy)], stroke);
            }
        }
        Page::Storage => {
            // 两个磁盘条
            for oy in [-4.0, 4.0] {
                let r = egui::Rect::from_center_size(c + Vec2::new(0.0, oy), Vec2::new(13.0, 6.0));
                ui.painter()
                    .rect_stroke(r, 1.5, stroke, egui::StrokeKind::Middle);
            }
        }
        Page::Settings => {
            // 齿轮：外圈 + 中心圆 + 四根齿
            ui.painter().circle_stroke(c, h * 0.5, stroke);
            ui.painter().circle_stroke(c, h * 0.18, stroke);
            for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                ui.painter().line_segment(
                    [
                        c + Vec2::new(dx * h * 0.55, dy * h * 0.55),
                        c + Vec2::new(dx * h * 0.9, dy * h * 0.9),
                    ],
                    stroke,
                );
            }
        }
    }
}

// 登录检查失败时给状态牌用哪个词：只有明确的凭证/会话问题才显示「需要登录」，
// 网络/连接失败和缺组件都显示「检查失败」，避免误导用户去重扫。
// 侧栏底部 Star 卡片（样式 1）：可在设置里关闭。
fn star_card(ui: &mut egui::Ui) {
    egui::Frame::NONE
        .fill(Color32::from_rgb(0x2F, 0x3D, 0x4B))
        .stroke(Stroke::new(1.0, SIDE_SEP))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("用得顺手的话，\n留颗小星星给我 ⭐")
                        .color(SIDE_TXT)
                        .size(11.0)
                        .line_height(Some(16.0)),
                );
                ui.add_space(6.0);
            });
            let w = ui.available_width();
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("GitHub Star")
                            .color(Color32::WHITE)
                            .size(11.0),
                    )
                    .fill(ACCENT)
                    .stroke(Stroke::NONE)
                    .min_size(Vec2::new(w, 26.0)),
                )
                .clicked()
            {
                open_url("https://github.com/nianqianha/WeReadDownloader");
            }
        });
}

// Star 卡片块高度（Frame 内边距 20 + 两行文字 32 + 间距 6 + 按钮 26 + 间距与描边余量）。
pub(super) const STAR_CARD_BLOCK_H: f32 = 100.0;

// 把 Star 卡片推到侧栏底部，离底部留约 10px；小窗口时退回 6px 间距，避免卡片被裁。
pub(super) fn place_star_card(ui: &mut egui::Ui) {
    let avail = ui.available_height();
    if avail > STAR_CARD_BLOCK_H + 10.0 {
        ui.add_space(avail - STAR_CARD_BLOCK_H - 10.0);
    } else {
        ui.add_space(6.0);
    }
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() - 14.0).max(1.0));
            star_card(ui);
        });
    });
}

pub(super) fn card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, HAIRLINE))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::same(16))
}

pub(super) fn dialog_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, SKY_SOFT))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(egui::Margin::same(20))
        .shadow(egui::epaint::Shadow {
            offset: [0, 8],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(45),
        })
}

// GitHub Release 的正文是 Markdown。直接把它塞进一个 Label 会把 `###`、`-`、`**`
// 原样显示；这里渲染发布说明常用的子集：标题、列表、**粗体**、`代码`、[文字](链接)。
pub(super) fn release_notes_ui(ui: &mut egui::Ui, notes: &str) {
    let mut first = true;
    for raw in notes.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !first {
            ui.add_space(2.0);
        }
        first = false;
        if let Some(heading) = md_heading(trimmed) {
            let mut job = egui::text::LayoutJob::default();
            append_inline_md(&mut job, heading, 13.0, INK);
            ui.add(egui::Label::new(job));
            ui.add_space(2.0);
            continue;
        }
        let mut job = egui::text::LayoutJob::default();
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            job.append(
                "• ",
                0.0,
                egui::TextFormat {
                    font_id: FontId::proportional(12.0),
                    color: MUTED,
                    ..Default::default()
                },
            );
            append_inline_md(&mut job, rest, 12.0, MUTED);
        } else {
            append_inline_md(&mut job, trimmed, 12.0, MUTED);
        }
        ui.add(egui::Label::new(job));
    }
}

// `### 标题` → `标题`；不是标题行返回 None。
fn md_heading(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if hashes > 0 && line.chars().nth(hashes) == Some(' ') {
        Some(line[hashes..].trim_start())
    } else {
        None
    }
}

// 行内 Markdown：**粗体**、`代码`、[文字](链接) 转成 egui 的 LayoutJob 片段；
// 其它字符原样保留。只做发布说明用得到的子集。
fn append_inline_md(job: &mut egui::text::LayoutJob, text: &str, size: f32, color: Color32) {
    let plain = |job: &mut egui::text::LayoutJob, s: &str| {
        job.append(
            s,
            0.0,
            egui::TextFormat {
                font_id: FontId::proportional(size),
                color,
                ..Default::default()
            },
        );
    };
    let mut rest = text;
    while !rest.is_empty() {
        let next = [rest.find("**"), rest.find('`'), rest.find('[')]
            .into_iter()
            .flatten()
            .min();
        let Some(pos) = next else {
            plain(job, rest);
            break;
        };
        if pos > 0 {
            plain(job, &rest[..pos]);
        }
        let tail = &rest[pos..];
        if let Some(after) = tail.strip_prefix("**") {
            if let Some(end) = after.find("**") {
                job.append(
                    &after[..end],
                    0.0,
                    egui::TextFormat {
                        font_id: FontId::proportional(size),
                        color: INK,
                        ..Default::default()
                    },
                );
                rest = &after[end + 2..];
                continue;
            }
        } else if let Some(after) = tail.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                job.append(
                    &after[..end],
                    0.0,
                    egui::TextFormat {
                        font_id: FontId::monospace(size - 1.0),
                        color: INK,
                        background: SUNKEN,
                        ..Default::default()
                    },
                );
                rest = &after[end + 1..];
                continue;
            }
        } else if let Some(after) = tail.strip_prefix('[') {
            if let Some(mid) = after.find("](") {
                let after_url = &after[mid + 2..];
                if let Some(end) = after_url.find(')') {
                    job.append(
                        &after[..mid],
                        0.0,
                        egui::TextFormat {
                            font_id: FontId::proportional(size),
                            color: SKY,
                            underline: Stroke::new(1.0, SKY),
                            ..Default::default()
                        },
                    );
                    rest = &after_url[end + 1..];
                    continue;
                }
            }
        }
        // 不完整的标记按普通字符处理，保证循环前进。
        let ch_len = tail.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        plain(job, &tail[..ch_len]);
        rest = &tail[ch_len..];
    }
}

pub(super) fn notice_theme(title: &str, message: &str) -> (Color32, Color32, &'static str) {
    // A successful report explicitly includes “失败 0 本”.
    if title == "EPUB 校验通过" {
        return (ACCENT, ACCENT_TINT, "✓");
    }
    if title == "EPUB 校验发现问题" {
        return (RED, RED_TINT, "!");
    }
    let title_bad = ["失败", "错误", "未完成", "未保存", "无法", "拒绝", "缺失"]
        .iter()
        .any(|word| title.contains(word));
    let title_good = ["成功", "完成", "通过", "正常", "最新", "就绪"]
        .iter()
        .any(|word| title.contains(word));
    let message_bad = ["失败", "错误", "未完成", "无法", "不能", "拒绝"]
        .iter()
        .any(|word| message.contains(word));
    let message_good = ["成功", "完成", "最新", "就绪"]
        .iter()
        .any(|word| message.contains(word));
    if title_bad || (!title_good && message_bad) {
        (RED, RED_TINT, "!")
    } else if title_good || message_good {
        (ACCENT, ACCENT_TINT, "✓")
    } else {
        (SKY, SKY_TINT, "i")
    }
}

pub(super) fn hairline(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, color);
}

pub(super) fn page_header(ui: &mut egui::Ui, title: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).color(INK).size(18.0).strong());
    });
    ui.add_space(8.0);
    hairline(ui, HAIRLINE);
    ui.add_space(14.0);
}

pub(super) fn bounded_label(ui: &mut egui::Ui, text: &str, width: f32, color: Color32) {
    let width = width.max(40.0);
    ui.allocate_ui_with_layout(
        Vec2::new(width, 24.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(width);
            ui.add(egui::Label::new(RichText::new(text).size(13.0).color(color)).truncate())
                .on_hover_text(text);
        },
    );
}

pub(super) fn quiet_button(
    text: impl Into<String>,
    width: f32,
    height: f32,
) -> egui::Button<'static> {
    // 不覆盖 fill/stroke：让全局 hover/active 配色生效，界面才有反馈。
    egui::Button::new(RichText::new(text.into()).color(MUTED).size(13.0))
        .min_size(Vec2::new(width, height))
}

pub(super) fn primary_button(
    ui: &mut egui::Ui,
    text: impl Into<String>,
    width: f32,
    height: f32,
    enabled: bool,
) -> egui::Response {
    let text = text.into();
    ui.scope(|ui| {
        let widgets = &mut ui.style_mut().visuals.widgets;
        widgets.inactive.weak_bg_fill = ACCENT;
        widgets.inactive.bg_fill = ACCENT;
        widgets.inactive.bg_stroke = Stroke::NONE;
        widgets.hovered.weak_bg_fill = ACCENT_HOVER;
        widgets.hovered.bg_fill = ACCENT_HOVER;
        widgets.hovered.bg_stroke = Stroke::NONE;
        widgets.active.weak_bg_fill = ACCENT_HOVER;
        widgets.active.bg_fill = ACCENT_HOVER;
        widgets.active.bg_stroke = Stroke::NONE;
        ui.add_enabled(
            enabled,
            egui::Button::new(RichText::new(text).color(Color32::WHITE).size(13.0))
                .min_size(Vec2::new(width, height)),
        )
    })
    .inner
}

pub(super) fn stat_box(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    egui::Frame::NONE
        .fill(SUNKEN)
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                ui.label(RichText::new(label).color(FAINT).size(11.0));
                ui.add_space(2.0);
                ui.label(RichText::new(value).color(color).size(17.0).strong());
            });
        });
}

pub(super) fn cover_box(ui: &mut egui::Ui, tex: Option<&egui::TextureHandle>, size: Vec2) {
    if let Some(tex) = tex {
        ui.add(egui::Image::new(egui::load::SizedTexture::new(
            tex.id(),
            size,
        )));
    } else {
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        ui.painter().rect_filled(rect, 8.0, SUNKEN);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            "封面",
            FontId::proportional(11.0),
            FAINT,
        );
    }
}

pub(super) fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\Deng.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = fs::read(path) {
            if bytes.is_empty() {
                continue;
            }
            fonts.font_data.insert(
                "cjk".to_string(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                list.insert(0, "cjk".to_string());
            }
            if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                list.push("cjk".to_string());
            }
            break;
        }
    }
    // 微软雅黑缺 ⭐/▤/⚠/◔/⌫/✓ 这类符号；补 Segoe UI Symbol 做后备字体，
    // 只在前面字体缺字时使用，避免界面里出现豆腐块。
    if let Ok(bytes) = fs::read(r"C:\Windows\Fonts\seguisym.ttf") {
        if !bytes.is_empty() {
            fonts.font_data.insert(
                "symbols".to_string(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                if let Some(list) = fonts.families.get_mut(&family) {
                    list.push("symbols".to_string());
                }
            }
        }
    }
    ctx.set_fonts(fonts);
}

pub(super) fn setup_visuals(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Light);
    ctx.all_styles_mut(|style| {
        style.visuals = egui::Visuals::light();
        style.visuals.panel_fill = BG;
        style.visuals.window_fill = CARD;
        style.visuals.window_stroke = Stroke::new(1.0, HAIRLINE);
        style.visuals.faint_bg_color = SUNKEN;
        style.visuals.extreme_bg_color = SUNKEN;
        style.visuals.hyperlink_color = SKY;
        style.visuals.selection.bg_fill = SKY_TINT;
        style.visuals.selection.stroke = Stroke::new(1.0, SKY);
        let radius = egui::CornerRadius::same(8);
        let w = &mut style.visuals.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1.0, HAIRLINE);
        w.inactive.bg_fill = CARD;
        w.inactive.weak_bg_fill = CARD;
        w.inactive.bg_stroke = Stroke::new(1.0, QUIET_BORDER);
        w.inactive.fg_stroke = Stroke::new(1.0, INK);
        w.inactive.corner_radius = radius;
        w.hovered.bg_fill = ACCENT_TINT;
        w.hovered.weak_bg_fill = ACCENT_TINT;
        w.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
        w.hovered.fg_stroke = Stroke::new(1.5, INK);
        w.hovered.corner_radius = radius;
        w.active.bg_fill = SKY_TINT;
        w.active.weak_bg_fill = SKY_TINT;
        w.active.bg_stroke = Stroke::new(1.0, SKY);
        w.active.fg_stroke = Stroke::new(1.5, INK);
        w.active.corner_radius = radius;
        w.open.bg_fill = SKY_TINT;
        w.open.weak_bg_fill = SKY_TINT;
        w.open.bg_stroke = Stroke::new(1.0, SKY);
        w.open.corner_radius = radius;
        style.visuals.override_text_color = Some(INK);
        style.spacing.item_spacing = Vec2::new(8.0, 7.0);
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
    });
}

#[test]
fn release_notes_markdown_is_rendered() {
    assert_eq!(md_heading("### 界面"), Some("界面"));
    assert_eq!(md_heading("###"), None);
    assert_eq!(md_heading("- 普通行"), None);

    let mut job = egui::text::LayoutJob::default();
    append_inline_md(
        &mut job,
        "改 **星卡** 与 `代码`，见 [说明](https://example.test)",
        12.0,
        MUTED,
    );
    assert_eq!(job.text, "改 星卡 与 代码，见 说明");
    assert!(job
        .sections
        .iter()
        .any(|s| s.format.font_id.family == egui::FontFamily::Monospace));
    assert!(job
        .sections
        .iter()
        .any(|s| s.format.underline != Stroke::NONE));
}
