use super::*;

impl App {
    pub(super) fn login_button_label(&self) -> String {
        if self.creds_ok && self.auth_ok {
            let name = self.account_name.trim();
            if name.is_empty() {
                return "已登录".to_string();
            }
            let mut out: String = name.chars().take(8).collect();
            if name.chars().count() > 8 {
                out.push('…');
            }
            return out;
        }
        if self.creds_ok {
            if self.auth_text == "检查中…" {
                return "检查登录中…".to_string();
            }
            if self.auth_text == "尚未检查" || self.auth_text.is_empty() {
                return "账号 / 切换账号".to_string();
            }
            return "需重新登录".to_string();
        }
        "登录 / 切换账号".to_string()
    }

    fn account_controls(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.x = 0.0;
        if ui
            .add_enabled(
                !self.files_busy(),
                quiet_button(self.login_button_label(), 132.0, 32.0),
            )
            .on_hover_text("扫码登录或切换账号")
            .clicked()
        {
            self.open_login_modal(ctx);
        }
        ui.add_space(10.0);
        let (auth_color, auth_fill, auth_stroke) = if self.auth_text == "登录有效" {
            (ACCENT, ACCENT_TINT, ACCENT)
        } else if self.auth_text.contains("失败") || self.auth_text == "需要登录" {
            (RED, RED_TINT, RED)
        } else {
            (MUTED, SUNKEN, QUIET_BORDER)
        };
        if ui
            .add(
                egui::Button::new(RichText::new(&self.auth_text).color(auth_color).size(12.0))
                    .fill(auth_fill)
                    .stroke(Stroke::new(1.0, auth_stroke))
                    .min_size(Vec2::new(92.0, 32.0)),
            )
            .on_hover_text("点击重新检查登录状态")
            .clicked()
        {
            self.check_auth();
        }
    }

    pub(super) fn workshop_page(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("下载工坊").color(INK).size(18.0).strong());
            ui.add_space(16.0);
            let count = match &self.search_state {
                SearchState::Idle => "搜索结果会显示在这里".to_owned(),
                SearchState::Searching => "正在搜索微信读书…".to_owned(),
                SearchState::Failed(_) => "搜索未完成".to_owned(),
                SearchState::Finished if self.results.is_empty() => "没有找到匹配的书籍".to_owned(),
                SearchState::Finished => {
                    format!(
                        "找到 {} 本书 · 点书名查看详情，勾选后可加入队列",
                        self.results.len()
                    )
                }
            };
            ui.label(RichText::new(count).color(FAINT).size(12.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.account_controls(ctx, ui);
            });
        });
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search_query)
                    .hint_text("搜索书名、作者或关键词    Ctrl+F")
                    .desired_width(ui.available_width() - 84.0)
                    .margin(egui::Margin::symmetric(10, 7)),
            );
            if self.focus_search {
                resp.request_focus();
                self.focus_search = false;
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.start_search();
            }
            ui.add_space(8.0);
            if primary_button(
                ui,
                "搜索",
                60.0,
                34.0,
                !matches!(self.search_state, SearchState::Searching),
            )
            .clicked()
            {
                self.start_search();
            }
        });
        ui.add_space(10.0);
        if !self.creds_ok {
            self.credential_card(ui);
            ui.add_space(10.0);
        }
        let body_h = (ui.available_height() - 2.0).max(120.0);
        let total_w = ui.available_width();
        let left_w = (total_w * 0.41).clamp(302.0, 430.0);
        let right_w = (total_w - left_w - 24.0).max(312.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, body_h),
                Layout::top_down(Align::Min),
                |ui| {
                    let _ = card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height((body_h - 32.0).max(120.0));

                        ui.horizontal(|ui| {
                            ui.label(RichText::new("搜索结果").color(INK).size(15.0).strong());
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let count = self
                                    .results
                                    .iter()
                                    .filter(|r| self.checked.contains(&r.book_id))
                                    .count();
                                if ui
                                    .add_enabled(
                                        count > 0,
                                        quiet_button(
                                            if count == 0 {
                                                "加入队列".into()
                                            } else {
                                                format!("加入队列 ({count})")
                                            },
                                            108.0,
                                            28.0,
                                        ),
                                    )
                                    .on_disabled_hover_text(
                                        "先勾选要加入队列的书。点书名只会显示详情。",
                                    )
                                    .clicked()
                                {
                                    self.enqueue_checked();
                                }
                            });
                        });
                        ui.add_space(4.0);
                        let pages = self.results.len().div_ceil(RESULTS_PER_PAGE);
                        let pager_h = if pages > 1 { 54.0 } else { 0.0 };
                        let list_h = (body_h - 84.0 - pager_h).max(80.0);
                        egui::ScrollArea::vertical()
                            .id_salt(("results-scroll", self.page_index))
                            .max_height(list_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                self.results_list(ui);
                            });
                        if pages > 1 {
                            ui.add_space(4.0);
                            self.pager(ui);
                        }
                    });
                },
            );
            ui.add_space(8.0);
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, body_h),
                Layout::top_down(Align::Min),
                |ui| {
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height((body_h - 32.0).max(120.0));
                        egui::ScrollArea::vertical()
                            .id_salt((
                                "detail-scroll",
                                self.selection.book.as_ref().map(|b| &b.book_id),
                            ))
                            .max_height((body_h - 32.0).max(120.0))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                self.detail_card(ui, ctx);
                            });
                    });
                },
            );
        });
    }

    fn results_list(&mut self, ui: &mut egui::Ui) {
        if let SearchState::Failed(reason) = &self.search_state {
            ui.label(RichText::new(reason).color(RED).size(12.0));
            if ui.add(quiet_button("重新搜索", 96.0, 30.0)).clicked() {
                self.start_search();
            }
        }
        if self.results.is_empty() {
            let hint = match self.search_state {
                SearchState::Idle => "输入书名或作者后按 Enter 搜索。",
                SearchState::Searching => "正在搜索…",
                SearchState::Failed(_) => return,
                SearchState::Finished => "没有找到匹配的书籍，换个关键词试试。",
            };
            ui.add_space(10.0);
            ui.label(RichText::new(hint).size(13.0).color(MUTED));
            return;
        }
        let total = self.results.len();
        let pages = total.div_ceil(RESULTS_PER_PAGE).max(1);
        if self.page_index >= pages {
            self.page_index = pages - 1;
        }
        let start = self.page_index * RESULTS_PER_PAGE;
        let end = (start + RESULTS_PER_PAGE).min(total);
        let rows: Vec<BookRow> = self.results[start..end].to_vec();
        ui.spacing_mut().item_spacing.y = 1.0;
        for row in rows {
            self.request_cover(&row);
            let selected = self
                .selection
                .book
                .as_ref()
                .map(|s| s.book_id == row.book_id)
                .unwrap_or(false);
            let mut checked = self.checked.contains(&row.book_id);
            let width = ui.available_width();
            let (rect, row_resp) =
                ui.allocate_exact_size(Vec2::new(width, 88.0), egui::Sense::click());
            let bg = if selected {
                ACCENT_TINT
            } else if row_resp.hovered() {
                SUNKEN
            } else {
                CARD
            };
            ui.painter().rect_filled(rect, 6.0, bg);
            if selected {
                let edge = egui::Rect::from_min_size(
                    rect.left_top() + Vec2::new(0.0, 6.0),
                    Vec2::new(3.0, rect.height() - 12.0),
                );
                ui.painter().rect_filled(edge, 2.0, ACCENT);
            }
            if row_resp.has_focus() {
                ui.painter().rect_stroke(
                    rect,
                    6.0,
                    Stroke::new(1.5, ACCENT),
                    egui::StrokeKind::Inside,
                );
            }

            let inner = rect.shrink2(Vec2::new(10.0, 10.0));
            let title = if row.title.trim().is_empty() {
                &row.book_id
            } else {
                &row.title
            };
            let author = if row.author.is_empty() {
                "作者未知"
            } else {
                &row.author
            };
            let desc = if row.category.is_empty() {
                author.to_string()
            } else {
                format!("{} · {}", author, row.category)
            };
            let rating = core::card_rating_text(Some(&row.new_rating), Some(&row.new_rating_count));
            let cover = self.covers.get(&row.book_id).cloned();
            let mut toggled = false;
            {
                let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(inner));
                ui.set_clip_rect(ui.clip_rect().intersect(rect));
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 4.0);
                ui.horizontal_top(|ui| {
                    cover_box(ui, cover.as_ref(), Vec2::new(44.0, 62.0));
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(RichText::new(title).color(INK).size(14.0).strong())
                                .truncate()
                                .selectable(false),
                        )
                        .on_hover_text(title);
                        ui.add(
                            egui::Label::new(RichText::new(&desc).color(MUTED).size(12.0))
                                .truncate()
                                .selectable(false),
                        )
                        .on_hover_text(&desc);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            let w = (ui.available_width() - 62.0).max(20.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(w, 20.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&rating)
                                                .color(if row.new_rating.is_empty() {
                                                    FAINT
                                                } else {
                                                    AMBER
                                                })
                                                .size(11.0),
                                        )
                                        .truncate()
                                        .selectable(false),
                                    )
                                    .on_hover_text(&rating);
                                },
                            );
                            toggled = ui
                                .checkbox(
                                    &mut checked,
                                    RichText::new("多选").color(MUTED).size(12.0),
                                )
                                .on_hover_text("勾选一本或多本书，再点「加入队列」")
                                .changed();
                        });
                    });
                });
            }
            if toggled {
                let label = if row.title.trim().is_empty() {
                    row.book_id.clone()
                } else {
                    row.title.clone()
                };
                if checked {
                    self.checked.insert(row.book_id.clone());
                    self.set_status(format!("已勾选《{}》，点「加入队列」开始排队。", label));
                } else {
                    self.checked.remove(&row.book_id);
                    self.set_status(format!("已取消勾选《{}》。", label));
                }
            } else if row_resp.clicked() {
                self.select_book(row.clone());
            }
        }
    }

    fn pager(&mut self, ui: &mut egui::Ui) {
        let total = self.results.len();
        let pages = total.div_ceil(RESULTS_PER_PAGE).max(1);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.page_index > 0, quiet_button("上一页", 70.0, 30.0))
                .clicked()
            {
                self.page_index -= 1;
            }
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!("第 {} / {} 页", self.page_index + 1, pages))
                    .color(MUTED)
                    .size(12.0),
            );
            ui.add_space(12.0);
            if ui
                .add_enabled(
                    self.page_index + 1 < pages,
                    quiet_button("下一页", 70.0, 30.0),
                )
                .clicked()
            {
                self.page_index += 1;
            }
        });
    }

    fn detail_card(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        let mut cover = None;
        let mut title = "选择一本书查看详情".to_string();
        let mut author = String::new();
        let mut category = String::new();
        let mut rating = String::new();
        let mut rating_amber = false;
        let mut id = String::new();
        let mut intro = "选书后可先检查第一章，也可以直接下载。".to_string();
        if let Some(sel) = self.selection.book.clone() {
            self.request_cover(&sel);
            cover = self.covers.get(&sel.book_id).cloned();
            if let Some(info) = &self.selection.details {
                title = info
                    .get("title")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&sel.title)
                    .trim()
                    .to_string();
                if title.is_empty() {
                    title = "暂无书名".to_string();
                }
                let author_raw = info
                    .get("author")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&sel.author)
                    .trim()
                    .to_string();
                author = format!(
                    "作者：{}",
                    if author_raw.is_empty() {
                        "暂无信息"
                    } else {
                        &author_raw
                    }
                );
                category = core::book_detail_lines(info).join("    ·    ");
                let r = core::rating_text(
                    info.get("newRating").and_then(value_as_str).as_deref(),
                    info.get("newRatingCount").and_then(value_as_str).as_deref(),
                );
                let raw_rating = info
                    .get("newRating")
                    .and_then(value_as_str)
                    .unwrap_or_default();
                rating_amber = !raw_rating.is_empty() && raw_rating != "0";
                rating = if r.is_empty() {
                    "评分：暂无信息".to_string()
                } else {
                    r
                };
                let bid = info
                    .get("bookId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&sel.book_id);
                id = format!(
                    "书籍 ID：{}",
                    if bid.trim().is_empty() {
                        "暂无信息"
                    } else {
                        bid
                    }
                );
                let intro_raw = info
                    .get("intro")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                intro = if intro_raw.is_empty() {
                    "暂无简介。".to_string()
                } else {
                    intro_raw
                };
            } else {
                title = if sel.title.trim().is_empty() {
                    "暂无书名".to_string()
                } else {
                    sel.title.trim().to_string()
                };
                author = format!(
                    "作者：{}",
                    if sel.author.trim().is_empty() {
                        "暂无信息"
                    } else {
                        sel.author.trim()
                    }
                );
                category = if self.selection.request.is_some() {
                    "正在读取详情…"
                } else {
                    "未能读取详情"
                }
                .to_string();
                id = format!(
                    "书籍 ID：{}",
                    if sel.book_id.trim().is_empty() {
                        "暂无信息"
                    } else {
                        &sel.book_id
                    }
                );
                intro = if self.selection.request.is_some() {
                    "正在读取简介…"
                } else {
                    "暂无简介。"
                }
                .to_string();
            }
        }
        let state = self
            .selection
            .book
            .as_ref()
            .map(|s| self.book_state(&s.book_id))
            .unwrap_or(BookState::Missing);
        let state_tint = match state {
            BookState::Done => ACCENT,
            BookState::Partial => AMBER,
            BookState::Unknown => RED,
            BookState::Missing | BookState::Checking | BookState::Deferred => FAINT,
        };
        ui.horizontal_top(|ui| {
            cover_box(ui, cover.as_ref(), Vec2::new(72.0, 88.0));
            ui.add_space(16.0);
            ui.vertical(|ui| {
                if self.selection.book.is_some() {
                    // Keep the book ID and introduction in view. egui shows
                    // the full text on hover when a label is truncated.
                    let text = egui::WidgetText::from(
                        RichText::new(&title).color(INK).size(18.0).strong(),
                    );
                    let mut job = Arc::unwrap_or_clone(text.into_layout_job(
                        ui.style(),
                        egui::FontSelection::Default,
                        ui.text_valign(),
                    ));
                    job.wrap.max_rows = 2;
                    ui.add(egui::Label::new(job).wrap());
                } else {
                    ui.label(
                        RichText::new(&title)
                            .color(Color32::from_rgb(0x6B, 0x74, 0x80))
                            .size(14.0),
                    );
                }
                ui.add_space(4.0);
                if !author.is_empty() {
                    ui.add(
                        egui::Label::new(RichText::new(&author).color(MUTED).size(12.0)).truncate(),
                    );
                    ui.add_space(2.0);
                }
                if !category.is_empty() {
                    ui.add(
                        egui::Label::new(RichText::new(&category).color(MUTED).size(12.0))
                            .truncate(),
                    );
                    ui.add_space(2.0);
                }
                if !rating.is_empty() {
                    ui.label(
                        RichText::new(&rating)
                            .color(if rating_amber { AMBER } else { FAINT })
                            .size(12.0),
                    );
                    ui.add_space(2.0);
                }
                if !id.is_empty() {
                    ui.label(RichText::new(&id).color(FAINT).size(11.0).monospace());
                }
                if self.selection.book.is_some() {
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!("状态：{}（按书籍 ID 识别）", state.detail_label()))
                            .color(state_tint)
                            .size(12.0),
                    );
                }
            });
        });
        ui.add_space(9.0);
        hairline(ui, HAIRLINE_SOFT);
        ui.add_space(6.0);
        ui.label(RichText::new("简介").color(FAINT).size(12.0));
        ui.add_space(2.0);
        egui::Frame::NONE
            .fill(SUNKEN)
            .stroke(Stroke::new(1.0, HAIRLINE))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(70.0);
                // 不再套内层 ScrollArea：外层 detail-scroll 统一滚动，避免嵌套滚动抢滚轮。
                ui.label(RichText::new(&intro).color(MUTED).size(13.0));
            });
    }

    pub(super) fn export_options(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("标注").color(MUTED).size(13.0));
        let mut mode = self.annotation_mode.clone();
        egui::ComboBox::from_id_salt("annotation-mode")
            .selected_text(mode.clone())
            .width(114.0)
            .show_ui(ui, |ui| {
                for label in ["注释和想法", "注释", "想法", "纯正文"] {
                    ui.selectable_value(&mut mode, label.to_owned(), label);
                }
            })
            .response
            .on_hover_text("注释与想法收在书末附录。纯正文不包含标注。");
        if mode != self.annotation_mode
            && self.save_pref("annotation_mode", Value::String(mode.clone()))
        {
            self.annotation_mode = mode;
        }
        ui.add_space(4.0);
        ui.label(RichText::new("译文").color(MUTED).size(13.0));
        let mut tr = self.translation_mode.clone();
        egui::ComboBox::from_id_salt("translation-mode")
            .selected_text(tr.clone())
            .width(88.0)
            .show_ui(ui, |ui| {
                for label in ["双语", "仅译文", "仅原文"] {
                    ui.selectable_value(&mut tr, label.to_owned(), label);
                }
            })
            .response
            .on_hover_text("只影响带译文的书籍。");
        if tr != self.translation_mode
            && self.save_pref("translation_mode", Value::String(tr.clone()))
        {
            self.translation_mode = tr;
        }
        let pure_text = self.annotation_mode == "纯正文";
        let mut underline = self.underline_marks && !pure_text;
        if ui
            .add_enabled(!pure_text, egui::Checkbox::new(&mut underline, "划线"))
            .on_hover_text(if pure_text {
                "纯正文不含注释、想法与划线"
            } else {
                "取消后正文不再画划线，注释和想法仍会收集"
            })
            .changed()
            && self.save_pref("underline_marks", Value::Bool(underline))
        {
            self.underline_marks = underline;
        }
    }

    pub(super) fn export_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let busy = self.files_busy();
        let active = self
            .current_export_job
            .and_then(|job| self.jobs.get(&job))
            .map(|job| job.title.clone());
        let can_resume = self.queue.paused() && !busy;
        let can_start = !busy && self.selection.book.is_some();
        let queue_len = self.queue.remaining();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_enabled_ui(!busy, |ui| self.export_options(ui));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if active.is_some() {
                    if ui
                        .add(quiet_button(
                            if self.queue.running() {
                                "暂停队列"
                            } else {
                                "暂停下载"
                            },
                            112.0,
                            34.0,
                        ))
                        .clicked()
                    {
                        self.pause_or_stop(ctx);
                    }
                } else if can_resume {
                    if primary_button(ui, "继续队列", 112.0, 34.0, true).clicked() {
                        self.start_queue(ctx);
                    }
                } else {
                    let state = self
                        .selection
                        .book
                        .as_ref()
                        .map(|b| self.book_state(&b.book_id))
                        .unwrap_or(BookState::Missing);
                    if primary_button(ui, state.download_label(), 112.0, 34.0, can_start)
                        .on_hover_text("先检查首章，通过后开始下载")
                        .clicked()
                    {
                        self.start_download_selected(ctx);
                    }
                }
                if ui
                    .add(quiet_button(format!("队列 {queue_len}"), 78.0, 34.0))
                    .on_hover_text("查看队列  Ctrl+J")
                    .clicked()
                {
                    self.open_queue_modal();
                }
                if can_resume {
                    if ui
                        .add_enabled(can_start, quiet_button("下载单书", 104.0, 34.0))
                        .clicked()
                    {
                        self.start_download_selected(ctx);
                    }
                } else if ui
                    .add_enabled(can_start, quiet_button("先检查第一章", 104.0, 34.0))
                    .on_hover_text("仅测试第一章，不启动下载")
                    .clicked()
                {
                    self.start_probe();
                }
            });
        });
        if active.is_some() {
            ui.add(
                egui::ProgressBar::new(self.progress)
                    .desired_height(4.0)
                    .fill(ACCENT),
            );
        }
        ui.horizontal(|ui| {
            let show_retry = !busy
                && self
                    .retry_book
                    .as_ref()
                    .is_some_and(|b| self.selection.matches(&b.book_id));
            let status_w =
                (ui.available_width() - if show_retry { 300.0 } else { 230.0 }).max(60.0);
            ui.allocate_ui_with_layout(
                Vec2::new(status_w, 27.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    let text = match active.as_ref() {
                        Some(t) if !self.status.contains(t) => {
                            format!("正在下载《{t}》 · {}", self.status)
                        }
                        _ => self.status.clone(),
                    };
                    let color = if show_retry { RED } else { MUTED };
                    let response = ui.add(
                        egui::Label::new(RichText::new(&text).size(12.0).color(color))
                            .truncate()
                            .sense(egui::Sense::click()),
                    );
                    if response.on_hover_text(&text).clicked() {
                        self.modal = Modal::Notice {
                            title: "任务状态".into(),
                            message: text,
                        };
                    }
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(quiet_button("打开下载目录", 108.0, 28.0)).clicked() {
                    reveal_in_explorer(None, &self.output_dir);
                }
                if ui.add(quiet_button("查看技术日志", 104.0, 28.0)).clicked() {
                    self.open_logs();
                }
                if show_retry && ui.add(quiet_button("重试", 56.0, 28.0)).clicked() {
                    self.start_download_selected(ctx);
                }
            });
        });
    }

    fn open_logs(&self) {
        let dir = core::log_dir();
        if weread_export_layout::access::prepare_output(&dir).is_ok() {
            reveal_dir(&dir);
        }
    }

    fn credential_card(&mut self, ui: &mut egui::Ui) {
        let hint = if self.has_api_key {
            "API Key 已就绪。扫码登录后即可下载。"
        } else if self.has_session {
            "登录会话已就绪，请补充 API Key。"
        } else {
            "首次使用请先登录，凭证仅保存在本机。"
        };
        egui::Frame::NONE
            .fill(ACCENT_TINT)
            .corner_radius(8)
            .inner_margin(egui::Margin::symmetric(12, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(hint).color(ACCENT).size(13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if primary_button(ui, "扫码登录", 96.0, 30.0, true).clicked() {
                            self.open_login_modal(ui.ctx());
                        }
                        if ui.add(quiet_button("填写凭证", 92.0, 30.0)).clicked() {
                            self.open_manual_login();
                        }
                        if !self.has_api_key && ui.link("获取 API Key").clicked() {
                            open_url(core::SKILLS_URL);
                        }
                    });
                });
            });
    }
}
