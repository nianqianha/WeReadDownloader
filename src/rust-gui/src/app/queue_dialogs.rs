use super::*;

// Failed books are retained until the run ends; only pending books are removable.
fn queue_row(ui: &mut egui::Ui, book: &BookRow, index: Option<usize>, enabled: bool) -> bool {
    ui.horizontal(|ui| {
        let title = if book.title.trim().is_empty() {
            &book.book_id
        } else {
            &book.title
        };
        let label = match index {
            Some(idx) => format!("{}. {title}", idx + 1),
            None => title.clone(),
        };
        let width = (ui.available_width() - 76.0).max(80.0);
        ui.allocate_ui_with_layout(Vec2::new(width, 34.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(egui::Label::new(RichText::new(label).color(INK).size(13.0)).truncate());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("ID {}", book.book_id))
                        .color(FAINT)
                        .size(12.0),
                );
                let author = book.author.trim();
                if !author.is_empty() {
                    ui.add(
                        egui::Label::new(RichText::new(author).size(12.0).color(FAINT)).truncate(),
                    );
                }
            });
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if index.is_some() {
                ui.add_enabled(enabled, quiet_button("移除", 56.0, 34.0))
                    .clicked()
            } else {
                ui.label(RichText::new("未完成").color(AMBER).size(12.0));
                false
            }
        })
        .inner
    })
    .inner
}

impl App {
    pub(super) fn open_queue_modal(&mut self) {
        if self.queue.pending.is_empty() && !self.queue.running() {
            self.modal = Modal::Notice {
                title: "队列是空的".into(),
                message: "先勾选左侧的书，再点「加入队列」。".into(),
            };
        } else {
            self.modal = Modal::Queue;
        }
    }

    pub(super) fn queue_dialog(&mut self, ctx: &egui::Context, confirming: bool) {
        // The last book may have finished while this dialog was open.
        let count = self.queue.remaining();
        if count == 0 {
            self.modal = Modal::None;
            return;
        }
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut confirm = confirming && !self.queue.running();
        let mut clear = false;
        let mut start = false;
        let mut remove_idx: Option<usize> = None;
        egui::Window::new(format!("下载队列（{count} 本）"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(460.0)
            .frame(dialog_frame())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                if let Some(book) = self.queue.current() {
                    bounded_label(
                        ui,
                        &format!("正在下载《{}》", book.title),
                        ui.available_width(),
                        ACCENT,
                    );
                }
                if self.queue.paused() || self.queue.failed() > 0 {
                    ui.label(format!(
                        "{} · 已失败 {} 本",
                        if self.queue.paused() {
                            "已暂停"
                        } else {
                            "运行中"
                        },
                        self.queue.failed()
                    ));
                }
                egui::ScrollArea::vertical()
                    .id_salt("queue-modal-scroll")
                    .max_height(260.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (idx, book) in self.queue.pending.iter().enumerate() {
                            if queue_row(ui, book, Some(idx), !self.queue.running() && !confirm) {
                                remove_idx = Some(idx);
                            }
                        }
                        for book in self.queue.failed_books() {
                            queue_row(ui, book, None, false);
                        }
                    });
                ui.add_space(6.0);
                if confirm {
                    ui.label(
                        RichText::new(format!(
                            "从队列移除全部 {count} 本书？已下载的文件和断点都会保留。"
                        ))
                        .color(INK),
                    );
                    ui.horizontal(|ui| {
                        if ui.add(quiet_button("取消", 80.0, 34.0)).clicked() || close {
                            confirm = false;
                            close = false;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            clear = ui
                                .add(
                                    egui::Button::new(RichText::new("确认清空").color(RED))
                                        .min_size(Vec2::new(96.0, 34.0)),
                                )
                                .clicked();
                        });
                    });
                    return;
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!self.queue.running(), quiet_button("清空队列", 96.0, 34.0))
                        .clicked()
                    {
                        confirm = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(quiet_button("关闭", 80.0, 34.0)).clicked() {
                            close = true;
                        }
                        ui.add_space(8.0);
                        let (text, enabled) = if self.queue.running() {
                            ("下载中…", false)
                        } else if self.queue.paused() {
                            ("继续队列", true)
                        } else {
                            ("开始队列下载", true)
                        };
                        if primary_button(ui, text, 124.0, 34.0, enabled && !self.files_busy())
                            .clicked()
                        {
                            start = true;
                        }
                    });
                });
            });
        if clear && confirm && !self.queue.running() {
            self.queue = DownloadQueue::default();
            self.set_status("队列已清空。");
            self.modal = Modal::None;
        } else if confirm {
            self.modal = Modal::ConfirmClearQueue;
        } else if let Some(idx) = remove_idx {
            if self.queue.running() {
                self.set_status("队列正在运行，先暂停再移除。");
                self.modal = Modal::Queue;
            } else if idx < self.queue.pending.len() {
                let b = self.queue.remove(idx);
                let label = if b.title.is_empty() {
                    b.book_id.clone()
                } else {
                    b.title.clone()
                };
                self.set_status(format!(
                    "已从队列移除《{}》，队列还剩 {} 本。",
                    label,
                    self.queue.remaining()
                ));
            }
            if self.queue.pending.is_empty() {
                self.modal = Modal::Notice {
                    title: "队列是空的".into(),
                    message: "先勾选左侧的书，再点「加入队列」。".into(),
                };
            } else {
                self.modal = Modal::Queue;
            }
        } else if start {
            self.start_queue(ctx);
            self.modal = Modal::None;
        } else if close {
            self.modal = Modal::None;
        } else {
            self.modal = Modal::Queue;
        }
    }

    pub(super) fn queue_failed_dialog(&mut self, ctx: &egui::Context, message: String) {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut retry = false;
        let title = "队列结束（部分未完成）";
        let (accent, tint, icon) = notice_theme(title, &message);
        egui::Window::new(title)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(520.0)
            .frame(dialog_frame())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_max_width(480.0);
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(42.0, 42.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 20.0, tint);
                    ui.painter()
                        .circle_stroke(rect.center(), 20.0, Stroke::new(1.0, accent));
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        icon,
                        FontId::proportional(20.0),
                        accent,
                    );
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.add_space(3.0);
                        ui.label(RichText::new(title).color(INK).size(18.0).strong());
                    });
                });
                ui.add_space(12.0);
                egui::ScrollArea::vertical()
                    .id_salt("notice-message")
                    .max_height(290.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.label(RichText::new(&message).color(MUTED).size(13.0));
                    });
                ui.add_space(14.0);
                hairline(ui, HAIRLINE_SOFT);
                ui.add_space(10.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 36.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if primary_button(
                            ui,
                            "重试失败项",
                            124.0,
                            36.0,
                            !self.queue.pending.is_empty(),
                        )
                        .clicked()
                        {
                            retry = true;
                        }
                        ui.add_space(8.0);
                        if ui.add(quiet_button("关闭", 80.0, 34.0)).clicked() {
                            close = true;
                        }
                    },
                );
            });
        if retry {
            if self.queue.pending.is_empty() {
                self.set_status("队列是空的，没有可以重试的书。");
                self.modal = Modal::None;
            } else if self.jobs.values().any(|j| j.action == JobAction::Export) {
                self.set_status("当前有下载任务正在运行，请稍后再试。");
                self.modal = Modal::QueueFailed { message };
            } else {
                self.start_queue(ctx);
                self.modal = Modal::None;
            }
        } else if !close {
            self.modal = Modal::QueueFailed { message };
        }
    }
}
