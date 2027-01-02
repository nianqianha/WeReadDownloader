use super::*;

fn local_header<T>(
    ui: &mut egui::Ui,
    title: &str,
    refresh: &str,
    list: &LocalList<T>,
    deferred: bool,
) -> bool {
    let refresh_clicked = ui
        .horizontal(|ui| {
            ui.label(RichText::new(title).color(INK).size(18.0).strong());
            ui.add_space(8.0);
            if let Some(reason) = &list.error {
                let message = if list.rows.is_empty() {
                    reason.clone()
                } else {
                    format!("刷新失败，仍显示上次结果。{reason}")
                };
                bounded_label(ui, &message, ui.available_width() - 110.0, RED);
            } else if deferred {
                ui.label(
                    RichText::new("下载结束后将更新本机文件列表")
                        .size(12.0)
                        .color(MUTED),
                );
            } else if list.pending() {
                let message = if list.rows.is_empty() {
                    "正在读取…"
                } else {
                    "正在刷新，当前显示上次结果…"
                };
                ui.label(RichText::new(message).size(12.0).color(MUTED));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if list.error.is_some() {
                    "重试"
                } else {
                    refresh
                };
                ui.add_enabled(
                    !deferred && !list.pending(),
                    quiet_button(label, 88.0, 30.0),
                )
                .clicked()
            })
            .inner
        })
        .inner;
    ui.add_space(8.0);
    hairline(ui, HAIRLINE);
    ui.add_space(10.0);
    refresh_clicked
}

impl App {
    fn exports_header(&mut self, ui: &mut egui::Ui) {
        if local_header(
            ui,
            self.page.title(),
            "刷新本机",
            &self.exports,
            self.current_export_job.is_some(),
        ) && !self.backend.is_dry()
        {
            self.exports.invalidate();
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn shelf_page(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        self.exports_header(ui);
        // Keep the first two local actions visible at the minimum window height.
        let shelf_height = if !self.exports.rows.is_empty() {
            let notice = if self.exports.rows.iter().any(ExportRow::reclaimable) {
                72.0
            } else {
                0.0
            };
            let rows = self.exports.rows.len().min(2) as f32;
            (ui.available_height() - 176.0 - 46.0 * rows - notice).clamp(100.0, 202.0)
        } else {
            202.0
        };
        egui::ScrollArea::vertical()
            .id_salt("shelf-page-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.online_shelf(ui, ctx, shelf_height);
                    self.local_exports(ui, ctx);
                });
            });
    }

    fn online_shelf(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, height: f32) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("微信书架").color(INK).size(13.0).strong());
            ui.add_space(10.0);
            ui.label(
                RichText::new(if self.shelf_loading {
                    "正在同步微信书架…"
                } else if self.creds_ok {
                    "点书名查看详情，点右侧按钮下载"
                } else {
                    "未登录"
                })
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
                    .max_height(height)
                    .auto_shrink([false, false])
                    .show_rows(ui, 58.0, self.shelf_rows.len(), |ui, range| {
                        for index in range {
                            let row = self.shelf_rows[index].clone();
                            self.request_cover(&row);
                            let (selected, download) = self.shelf_row(ui, &row);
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
        if resp.has_focus() {
            painter.rect_stroke(
                rect,
                4.0,
                Stroke::new(1.5, ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, false, row.title.clone())
        });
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
        let busy = self.files_busy() || !self.exports.ready();
        ui.horizontal(|ui| {
            ui.label(RichText::new("本机已导出").color(INK).size(13.0).strong());
            ui.add_space(10.0);
            ui.label(
                RichText::new(if self.exports.rows.is_empty() {
                    String::new()
                } else {
                    format!(
                        "共 {} 项 · 仅清理已确认归属的文件，删除后无法恢复",
                        self.exports.rows.len()
                    )
                })
                .color(FAINT)
                .size(11.0),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !busy && self.exports.rows.iter().any(|r| r.verifiable),
                        quiet_button("校验 EPUB", 100.0, 30.0),
                    )
                    .on_hover_text("逐个检查 EPUB 的结构、目录、图片和附录链接，包含改名文件")
                    .clicked()
                {
                    self.start_verify_exports(ctx);
                }
            });
        });

        if self.exports.rows.is_empty() {
            let message = if self.current_export_job.is_some() {
                "下载任务进行中，可在下载工坊查看进度。"
            } else if self.exports.pending() {
                "正在扫描下载目录…"
            } else if self.exports.error.is_some() {
                "未能读取本机文件，请检查下载目录后重试。"
            } else {
                "当前下载目录没有可识别的成品或断点。"
            };
            ui.label(RichText::new(message).size(13.0).color(MUTED));
            return;
        }
        let reclaimable = self.exports.rows.iter().filter(|row| row.reclaimable());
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
                                        .rows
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
                .show_rows(ui, 44.0, self.exports.rows.len(), |ui, range| {
                    for row in &self.exports.rows[range] {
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
        const PAGE_SIZE: usize = 50;
        if local_header(ui, "下载记录", "刷新记录", &self.history, false) && !self.backend.is_dry()
        {
            self.history.invalidate();
            ui.ctx().request_repaint();
        }
        let count = self.history.rows.len();
        let pages = count.div_ceil(PAGE_SIZE).max(1);
        self.history_page = self.history_page.min(pages - 1);
        let ready = self.history.ready();
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let summary = if ready || count > 0 {
                    format!("共 {count} 条 · 导出包含全部页面，记录不代表文件仍在本机")
                } else {
                    "下载记录来自本机日志和导入的记录".to_string()
                };
                ui.label(RichText::new(summary).color(FAINT).size(12.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (export, label) in [(false, "导入记录"), (true, "导出记录")] {
                        if ui
                            .add_enabled(ready, quiet_button(label, 84.0, 30.0))
                            .clicked()
                        {
                            self.history_path_input =
                                default_history_path().to_string_lossy().into_owned();
                            self.history_error.clear();
                            self.modal = Modal::History { export };
                        }
                    }
                });
            });
            ui.add_space(8.0);
            if count == 0 {
                if ready {
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), 160.0),
                        Layout::centered_and_justified(egui::Direction::TopDown),
                        |ui| {
                            ui.label(
                                RichText::new(
                                    "还没有下载记录。下载完成后会自动记录，也可以导入以前的记录。",
                                )
                                .color(MUTED)
                                .size(13.0),
                            );
                        },
                    );
                }
                return;
            }

            // Keep paging controls visible while the rows scroll.
            if pages > 1 {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.history_page > 0, quiet_button("上一页", 74.0, 28.0))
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
                ui.add_space(6.0);
            }
            let columns = |ui: &mut egui::Ui, time: &str, title: &str, id: &str, heading: bool| {
                ui.horizontal(|ui| {
                    let color = if heading { MUTED } else { INK };
                    bounded_label(ui, time, 168.0, if heading { MUTED } else { ACCENT });
                    bounded_label(ui, title, ui.available_width() - 170.0, color);
                    bounded_label(ui, id, 148.0, MUTED);
                });
            };
            columns(ui, "完成时间", "书名", "书籍 ID", true);
            hairline(ui, HAIRLINE);
            let first = self.history_page * PAGE_SIZE;
            let entries = &self.history.rows[first..count.min(first + PAGE_SIZE)];
            egui::ScrollArea::vertical()
                .id_salt(("history-rows", self.history_page))
                .auto_shrink([false, true])
                .show_rows(ui, 24.0, entries.len(), |ui, range| {
                    for entry in &entries[range] {
                        let stamp = chrono::DateTime::parse_from_rfc3339(&entry.stamp)
                            .map(|t| {
                                t.with_timezone(&Local)
                                    .format("%Y-%m-%d %H:%M:%S")
                                    .to_string()
                            })
                            .unwrap_or_else(|_| entry.stamp.clone());
                        let title = if entry.title.is_empty() {
                            &entry.line
                        } else {
                            &entry.title
                        };
                        columns(ui, &stamp, title, &entry.book_id, false);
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
        self.exports_header(ui);
        if self.exports.rows.is_empty() && !self.exports.ready() {
            return;
        }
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
                    for row in &self.exports.rows {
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
                    if reclaim_mb > 0.0 {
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
                    ui.add_space(4.0);
                    bounded_label(ui, &format!("下载目录：{}", self.output_dir.display()), ui.available_width(), MUTED);
                });
            });
    }
}
