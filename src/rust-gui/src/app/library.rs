use super::*;

impl App {
    pub(super) fn shelf_page(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        page_header(ui, "我的书架");
        self.ensure_exports_loaded();
        egui::ScrollArea::vertical()
            .id_salt("shelf-page-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.online_shelf(ui, ctx);
                    if !self.exports.is_empty() {
                        self.local_exports(ui, ctx);
                    }
                });
            });
    }

    fn online_shelf(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("微信书架").color(INK).size(13.0).strong());
            ui.add_space(10.0);
            ui.label(
                RichText::new("点书名查看详情，点右侧按钮下载")
                    .color(FAINT)
                    .size(11.0),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(
                        self.creds_ok && !self.shelf_loading,
                        quiet_button("刷新书架", 84.0, 34.0),
                    )
                    .clicked()
                {
                    self.start_shelf();
                }
            });
        });
        ui.add_space(10.0);

        egui::Frame::NONE
            .fill(SUNKEN)
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.shelf_rows.is_empty() {
                    let msg = if !self.creds_ok {
                        "登录后可同步微信书架。本机导出可直接查看。"
                    } else if self.shelf_loading {
                        "正在读取微信书架…"
                    } else if self.shelf_loaded {
                        "微信书架暂无书籍。"
                    } else {
                        "书架读取失败。请检查登录状态，再点「刷新书架」重试。"
                    };
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), 68.0),
                        Layout::centered_and_justified(egui::Direction::TopDown),
                        |ui| {
                            ui.label(RichText::new(msg).color(FAINT).size(12.0));
                        },
                    );

                    return;
                }
                if !self.shelf_loaded && !self.shelf_loading {
                    ui.label(
                        RichText::new("刷新失败，当前显示上次加载的书架。")
                            .color(RED)
                            .size(12.0),
                    );
                }
                ui.spacing_mut().item_spacing.y = 4.0;
                egui::ScrollArea::vertical()
                    .id_salt("shelf-list-scroll")
                    .max_height(202.0)
                    .auto_shrink([false, false])
                    .show_rows(ui, 58.0, self.shelf_rows.len(), |ui, range| {
                        for index in range {
                            let row = &self.shelf_rows[index];
                            let (selected, download) = self.shelf_row(ui, row);
                            if selected || download {
                                let book = row.clone();
                                self.select_book(book.clone());
                                self.page = Page::Workshop;
                                if download {
                                    self.start_download_for(&book, ctx);
                                }
                            }
                        }
                    });
            });
    }

    fn shelf_row(&self, ui: &mut egui::Ui, row: &BookRow) -> (bool, bool) {
        let width = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 58.0), egui::Sense::click());
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 4.0, CARD);
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(1.0, HAIRLINE),
            egui::StrokeKind::Inside,
        );
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let inner = rect.shrink2(Vec2::new(10.0, 5.0));
        let cover = self.covers.get(&row.book_id);
        let mut download_clicked = false;
        let title = if row.title.trim().is_empty() {
            row.book_id.as_str()
        } else {
            row.title.as_str()
        };
        let author = if row.author.trim().is_empty() {
            "作者未知".to_string()
        } else {
            row.author.trim().to_string()
        };
        let cat = row.category.trim();
        let state = self.book_state(&row.book_id);
        let mut meta = if cat.is_empty() {
            author
        } else {
            format!("{} · {}", author, cat)
        };
        if state != BookState::Missing {
            meta.push_str(&format!(" · {}", state.detail_label()));
        }
        {
            let mut inner_ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
            inner_ui.set_clip_rect(ui.clip_rect().intersect(rect));
            inner_ui.horizontal_centered(|ui| {
                cover_box(ui, cover, Vec2::new(36.0, 46.0));
                let width = (ui.available_width() - 96.0).max(80.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(width, 46.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(width);
                        ui.add(
                            egui::Label::new(RichText::new(title).color(INK).size(14.0).strong())
                                .truncate()
                                .selectable(false),
                        )
                        .on_hover_text(title);
                        ui.add(
                            egui::Label::new(RichText::new(&meta).color(MUTED).size(12.0))
                                .truncate()
                                .selectable(false),
                        )
                        .on_hover_text(&meta);
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    download_clicked = primary_button(
                        ui,
                        state.short_download_label(),
                        76.0,
                        30.0,
                        self.creds_ok && !self.files_busy(),
                    )
                    .clicked();
                });
            });
        }

        (resp.clicked(), download_clicked)
    }

    fn local_exports(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(14.0);
        hairline(ui, HAIRLINE);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("本机已导出").color(INK).size(13.0).strong());
            ui.add_space(10.0);
            ui.label(
                RichText::new("仅清理已确认归属的文件，删除后无法恢复")
                    .color(FAINT)
                    .size(11.0),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(!self.files_busy(), quiet_button("校验 EPUB", 100.0, 30.0))
                    .on_hover_text("逐个检查 EPUB 的结构、目录、图片和附录链接，包含改名文件")
                    .clicked()
                {
                    self.start_verify_exports(ctx);
                }
            });
        });

        let busy = self.files_busy();
        let reclaimable = self.exports.iter().filter(|row| row.reclaimable());
        let count = reclaimable.clone().count();
        if count > 0 {
            let reclaim_mb: f64 = reclaimable.map(|r| r.size_mb).sum();
            ui.add_space(10.0);
            egui::Frame::NONE
                .fill(AMBER_TINT)
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{count} 个断点可清理，约 {}。已完成的书会保留。",
                                format_storage(reclaim_mb)
                            ))
                            .color(AMBER)
                            .size(12.0),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(!busy, quiet_button("清理断点", 96.0, 34.0))
                                .clicked()
                            {
                                self.modal = Modal::DeleteExports {
                                    rows: self
                                        .exports
                                        .iter()
                                        .filter(|r| r.reclaimable())
                                        .cloned()
                                        .collect(),
                                };
                            }
                        });
                    });
                });
        }
        ui.add_space(8.0);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            egui::ScrollArea::vertical()
                .id_salt("local-exports-scroll")
                .max_height(220.0)
                .auto_shrink([false, false])
                .show_rows(ui, 44.0, self.exports.len(), |ui, range| {
                    for row in &self.exports[range] {
                        Self::local_row(ui, row, busy, &mut self.modal);
                    }
                });
        });
    }

    fn local_row(ui: &mut egui::Ui, row: &ExportRow, busy: bool, modal: &mut Modal) {
        let (glyph, tint, suffix) = match row.kind {
            ExportKind::Done => ("▤", ACCENT, ""),
            ExportKind::Incomplete if row.verifiable => ("⚠", RED, "（清单不符，可校验）"),
            ExportKind::Incomplete => ("⚠", RED, "（缺少成品）"),
            ExportKind::Partial => ("◔", AMBER, "（断点）"),
            ExportKind::Stale => ("⌫", FAINT, "（旧断点）"),
        };
        let thoughts = row.thoughts_mb();
        let thoughts_mb = thoughts.unwrap_or_default();
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 44.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(RichText::new(glyph).color(tint).size(13.0));
                ui.add_space(8.0);
                let name = format!("{}{}", row.name, suffix);
                let reserve = if thoughts_mb >= 1.0 {
                    405.0
                } else if thoughts.is_some() {
                    315.0
                } else {
                    237.0
                };
                bounded_label(ui, &name, ui.available_width() - reserve, INK);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if thoughts_mb >= 1.0 {
                        ui.label(
                            RichText::new(format!("想法 {}", format_storage(thoughts_mb)))
                                .color(AMBER)
                                .size(11.0),
                        );
                        ui.add_space(8.0);
                    }
                    ui.label(
                        RichText::new(format_storage(row.size_mb))
                            .color(FAINT)
                            .size(11.0),
                    );
                    ui.add_space(8.0);
                    if ui
                        .add_enabled(!busy && row.removable(), quiet_button("删除", 48.0, 26.0))
                        .on_disabled_hover_text(
                            "任务进行中、文件混放或无法确认归属。请先检查目录。",
                        )
                        .clicked()
                    {
                        *modal = Modal::DeleteExports {
                            rows: vec![row.clone()],
                        };
                    }
                    ui.add_space(4.0);
                    if thoughts.is_some()
                        && ui
                            .add_enabled(!busy, quiet_button("删想法", 60.0, 26.0))
                            .clicked()
                    {
                        *modal = Modal::DeleteThoughts { row: row.clone() };
                    }
                    ui.add_space(4.0);
                    if ui.add(quiet_button("打开", 48.0, 26.0)).clicked() {
                        reveal_dir(&row.path);
                    }
                });
            },
        );
    }

    pub(super) fn downloads_page(&mut self, ui: &mut egui::Ui) {
        page_header(ui, "下载记录");
        egui::ScrollArea::vertical()
            .id_salt("downloads-page-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let history = self.history.get_or_insert_with(|| {
                    if self.backend.is_dry() {
                        Ok(Vec::new())
                    } else {
                        read_history()
                    }
                });
                let rows = match history {
                    Ok(rows) => rows,
                    Err(reason) => {
                        ui.label(RichText::new(format!("读取下载记录失败：{reason}")).color(RED));
                        if ui.button("重试").clicked() {
                            self.history = None;
                        }
                        return;
                    }
                };
                let count = rows.len();
                let pages = count.div_ceil(50).max(1);
                self.history_page = self.history_page.min(pages - 1);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "共 {count} 条下载记录 · 导出包含全部页面，记录不代表文件仍在本机"
                            ))
                            .color(FAINT)
                            .size(11.0),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(quiet_button("导入记录", 84.0, 30.0)).clicked() {
                                self.history_path_input =
                                    default_history_path().to_string_lossy().to_string();
                                self.history_error.clear();
                                self.modal = Modal::History { export: false };
                            }
                            ui.add_space(6.0);
                            if ui.add(quiet_button("导出记录", 84.0, 30.0)).clicked() {
                                self.history_path_input =
                                    default_history_path().to_string_lossy().to_string();
                                self.history_error.clear();
                                self.modal = Modal::History { export: true };
                            }
                        });
                    });
                    ui.add_space(8.0);
                    if rows.is_empty() {
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), 220.0),
                            Layout::centered_and_justified(egui::Direction::TopDown),
                            |ui| {
                                ui.label(
                                    RichText::new(
                                        "还没有下载记录。\n\n每次完成的下载会在这里留一条。",
                                    )
                                    .color(FAINT)
                                    .size(13.0),
                                );
                            },
                        );
                    } else {
                        if pages > 1 {
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        self.history_page > 0,
                                        quiet_button("上一页", 74.0, 28.0),
                                    )
                                    .clicked()
                                {
                                    self.history_page -= 1;
                                }
                                ui.label(format!("第 {} / {} 页", self.history_page + 1, pages));
                                if ui
                                    .add_enabled(
                                        self.history_page + 1 < pages,
                                        quiet_button("下一页", 74.0, 28.0),
                                    )
                                    .clicked()
                                {
                                    self.history_page += 1;
                                }
                            });
                            ui.add_space(8.0);
                        }
                        for entry in rows.iter().skip(self.history_page * 50).take(50) {
                            ui.horizontal(|ui| {
                                let stamp = chrono::DateTime::parse_from_rfc3339(&entry.stamp)
                                    .map(|t| {
                                        t.with_timezone(&Local)
                                            .format("%Y-%m-%d %H:%M:%S")
                                            .to_string()
                                    })
                                    .unwrap_or_else(|_| entry.stamp.clone());
                                bounded_label(ui, &stamp, 190.0, ACCENT);
                                let title = if entry.title.is_empty() {
                                    &entry.line
                                } else {
                                    &entry.title
                                };
                                bounded_label(ui, title, ui.available_width() - 205.0, INK);
                                if !entry.book_id.is_empty() {
                                    bounded_label(
                                        ui,
                                        &format!("ID {}", entry.book_id),
                                        186.0,
                                        MUTED,
                                    );
                                }
                            });
                        }
                    }
                });
            });
    }

    pub(super) fn runlog_page(&mut self, ui: &mut egui::Ui) {
        page_header(ui, "运行记录");
        let box_h = (ui.available_height() - 70.0).max(200.0);
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Frame::NONE
                .fill(SUNKEN)
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("runlog-scroll")
                        .max_height(box_h)
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.run_log.is_empty() {
                                ui.label(
                                    RichText::new(
                                        "还没有运行记录。开始一次下载后，这里会实时显示进度。",
                                    )
                                    .color(FAINT)
                                    .size(12.0),
                                );
                            } else {
                                for line in &self.run_log {
                                    ui.label(RichText::new(line).color(INK).size(12.0).monospace());
                                }
                            }
                        });
                });
            ui.add_space(4.0);
            ui.label(
                RichText::new("此处显示本次运行的进度。排查问题可在下载工坊点「查看技术日志」。")
                    .color(FAINT)
                    .size(11.0),
            );
        });
    }

    pub(super) fn storage_page(&mut self, ui: &mut egui::Ui) {
        self.ensure_exports_loaded();
        page_header(ui, "存储占用");
        egui::ScrollArea::vertical()
            .id_salt("storage-page-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let mut count = 0;
                    let mut newest = None;
                    let mut total_mb = 0.0;
                    let mut reclaim_mb = 0.0;
                    let mut thoughts_mb = 0.0;
                    for row in &self.exports {
                        total_mb += row.size_mb;
                        if row.kind == ExportKind::Done {
                            count += 1;
                            newest = newest.max(Some(row.mtime));
                            thoughts_mb += row.thoughts_mb().unwrap_or_default();
                        } else if row.reclaimable() {
                            reclaim_mb += row.size_mb;
                        }
                    }

                    let items = [
                        ("已完成的书", count.to_string(), ACCENT),
                        ("想法数据", format_storage(thoughts_mb), AMBER),
                        ("占用总计", format_storage(total_mb), AMBER),
                        (
                            "可回收",
                            format_storage(reclaim_mb),
                            if reclaim_mb > 200.0 { RED } else { ACCENT },
                        ),
                    ];
                    ui.add_space(2.0);
                    ui.columns(items.len(), |columns| {
                        for (col, (label, value, tint)) in columns.iter_mut().zip(items) {
                            stat_box(col, label, &value, tint);
                        }
                    });
                    if let Some(t) = newest {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("最近完成：{}", fmt_time(t)))
                                .color(FAINT)
                                .size(12.0),
                        );
                    }
                    let mut note = "仅统计可识别的导出与断点，混放文件的目录不计入可回收空间。".to_string();
                    if reclaim_mb > 200.0 {
                        note.push_str(&format!(
                            "\n\n在「我的书架」清理断点可回收约 {}。",
                            format_storage(reclaim_mb)
                        ));
                    }
                    if thoughts_mb > 100.0 {
                        note.push_str(&format!(
                            "\n\n想法和划线的原始数据占 {}。在「我的书架」点「删想法」可删除对应的 reviews.jsonl，保留 EPUB。",
                            format_storage(thoughts_mb)
                        ));
                    }
                    ui.add_space(8.0);
                    ui.label(RichText::new(note).color(FAINT).size(12.0));
                });
            });
    }
}
