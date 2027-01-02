use super::*;

impl App {
    pub(super) fn show_modals(&mut self, ctx: &egui::Context) {
        match std::mem::replace(&mut self.modal, Modal::None) {
            Modal::None => {}
            Modal::Login => self.login_dialog(ctx),
            Modal::Queue => self.queue_dialog(ctx, false),
            Modal::ConfirmClearQueue => self.queue_dialog(ctx, true),
            Modal::QueueFailed { message } => self.queue_failed_dialog(ctx, message),
            Modal::OutputDir => self.output_dir_dialog(ctx),
            Modal::History { export } => self.history_dialog(ctx, export),
            Modal::Notice { title, message } => self.notice_dialog(ctx, title, message),
            Modal::DeleteExports { rows } => self.delete_exports_dialog(ctx, rows),
            Modal::DeleteThoughts { row } => self.delete_thoughts_dialog(ctx, row),
            Modal::Logout => self.logout_dialog(ctx),
            Modal::Update { release } => self.update_dialog(ctx, release),
        }
    }

    fn output_dir_dialog(&mut self, ctx: &egui::Context) {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut save = false;
        let mut reset = false;
        egui::Window::new("下载目录")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(560.0)
            .frame(dialog_frame())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("新下载的 EPUB 会保存到这个目录。程序也会从这里读取成品和断点，不会移动已有文件。")
                        .color(MUTED)
                        .size(12.0),
                );
                ui.add_space(8.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.output_dir_input)
                        .hint_text(if cfg!(target_os = "macos") { "例如 /Users/Shared/WeReadExport" } else { "例如 D:\\WeReadExport" })
                        .desired_width(ui.available_width().min(520.0)),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    save = true;
                }
                if !self.output_dir_error.is_empty() {
                    ui.add_space(6.0);
                    ui.label(RichText::new(&self.output_dir_error).color(RED).size(12.0));
                }
                ui.add_space(14.0);
                hairline(ui, HAIRLINE_SOFT);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add(quiet_button("恢复默认", 96.0, 34.0)).clicked() {
                        reset = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if primary_button(ui, "保存", 84.0, 34.0, true).clicked() {
                            save = true;
                        }
                        ui.add_space(8.0);
                        if ui.add(quiet_button("取消", 80.0, 34.0)).clicked() {
                            close = true;
                        }
                    });
                });
            });
        if (save || reset) && self.files_busy() {
            self.output_dir_error = "请等下载或校验结束后再更改目录。".into();
            self.modal = Modal::OutputDir;
        } else if save {
            let result = core::normalize_output_dir_input(&self.output_dir_input)
                .and_then(|path| prepare_output_dir(&path).map(|_| path))
                .and_then(|path| {
                    self.update_pref(
                        "output_dir",
                        Some(Value::String(path.to_string_lossy().into_owned())),
                    )?;
                    Ok(path)
                });
            match result {
                Ok(path) => {
                    self.change_output_dir(path);
                    self.output_dir_error.clear();
                    self.set_status(format!("已切换下载目录至 {}", self.output_dir.display()));
                    self.modal = Modal::None;
                }
                Err(e) => {
                    self.output_dir_error = e;
                    self.modal = Modal::OutputDir;
                }
            }
        } else if reset {
            if let Err(message) = self.update_pref("output_dir", None) {
                self.output_dir_error = message;
                self.modal = Modal::OutputDir;
                return;
            }
            self.change_output_dir(core::default_output_dir());
            self.output_dir_input = self.output_dir.to_string_lossy().to_string();
            self.output_dir_error.clear();
            self.set_status(format!("下载目录已恢复默认：{}", self.output_dir.display()));
            self.modal = Modal::None;
        } else if close {
            self.modal = Modal::None;
        } else {
            self.modal = Modal::OutputDir;
        }
    }

    fn history_dialog(&mut self, ctx: &egui::Context, export: bool) {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut submit = false;
        let title = if export {
            "导出下载记录"
        } else {
            "导入下载记录"
        };
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(560.0)
            .frame(dialog_frame())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(if export {
                        "把当前下载记录导出为 JSON 文件，换机或重装后可再导入。"
                    } else {
                        "从 JSON 文件导入下载记录；导入的条目会合并进本机下载记录。"
                    })
                    .color(MUTED)
                    .size(12.0),
                );
                ui.add_space(8.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.history_path_input)
                        .hint_text(if cfg!(target_os = "macos") {
                            "例如 /Users/Shared/history-export.json"
                        } else {
                            "例如 D:\\history-export.json"
                        })
                        .desired_width(ui.available_width().min(520.0)),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                if !self.history_error.is_empty() {
                    ui.add_space(6.0);
                    ui.label(RichText::new(&self.history_error).color(RED).size(12.0));
                }
                ui.add_space(14.0);
                hairline(ui, HAIRLINE_SOFT);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if primary_button(
                            ui,
                            if export { "导出" } else { "导入" },
                            84.0,
                            34.0,
                            true,
                        )
                        .clicked()
                        {
                            submit = true;
                        }
                        ui.add_space(8.0);
                        if ui.add(quiet_button("取消", 80.0, 34.0)).clicked() {
                            close = true;
                        }
                    });
                });
            });
        if submit {
            let result = normalize_user_path(&self.history_path_input).and_then(|path| {
                if export {
                    export_history_to(&path).map(|rows| {
                        let n = rows.len();
                        self.history = LocalList::loaded(rows);
                        format!("已导出 {n} 条下载记录到：{}", path.display())
                    })
                } else {
                    import_history_from(&path).map(|n| n.to_string())
                }
            });
            match result {
                Ok(message) => {
                    self.history_error.clear();
                    if !export {
                        self.history.invalidate();
                        self.history_page = 0;
                    }
                    self.set_status(message.clone());
                    self.modal = Modal::Notice {
                        title: "下载记录".into(),
                        message,
                    };
                }
                Err(e) => {
                    self.history_error = e;
                    self.modal = Modal::History { export };
                }
            }
        } else if close {
            self.modal = Modal::None;
        } else {
            self.modal = Modal::History { export };
        }
    }

    fn notice_dialog(&mut self, ctx: &egui::Context, title: String, message: String) {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let (accent, tint, icon) = notice_theme(&title, &message);
        egui::Window::new(title.clone())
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
                        ui.label(RichText::new(&title).color(INK).size(18.0).strong());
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
                        if primary_button(ui, "确定", 96.0, 36.0, true).clicked() {
                            close = true;
                        }
                    },
                );
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter)) {
            close = true;
        }
        if !close {
            self.modal = Modal::Notice { title, message };
        }
    }

    fn delete_exports_dialog(&mut self, ctx: &egui::Context, rows: Vec<ExportRow>) {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut confirm = false;
        let finished = rows.iter().filter(|r| r.kind == ExportKind::Done).count();
        let others = rows.len() - finished;
        let size = format_storage(rows.iter().map(|r| r.size_mb).sum());
        let msg = match (finished, others) {
            (0, _) => format!(
                "清理 {others} 项断点，共约 {size}？\n\n\
                 已完成的书会保留。删除后无法从这些断点续传。"
            ),
            (_, 0) => format!(
                "删除以下 {finished} 本书及附带数据，共约 {size}？\n\n\
                 EPUB 将永久删除，无法恢复。"
            ),
            _ => format!(
                "将删除 {finished} 本成品和 {others} 项断点，共约 {size}。\n\n\
                 EPUB 将永久删除，无法恢复。"
            ),
        };
        egui::Window::new("确认删除")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(460.0)
            .frame(dialog_frame())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.label(RichText::new(msg).color(MUTED).size(13.0));
                egui::ScrollArea::vertical()
                    .max_height(140.0)
                    .show(ui, |ui| {
                        for row in &rows {
                            ui.label(RichText::new(&row.name).size(12.0).color(INK));
                        }
                    });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("删除").color(Color32::WHITE))
                                .fill(RED),
                        )
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                });
            });
        if confirm {
            let mut removed: Vec<String> = Vec::new();
            let mut failed = Vec::new();
            for row in &rows {
                if self.files_busy() {
                    failed.push(format!("{} 正在使用。", row.name));
                    continue;
                }
                match remove_export(&self.output_dir, row, false) {
                    Ok(_) => removed.push(row.name.clone()),
                    Err(e) => {
                        let problem = format!("{} · {}", row.name, e);
                        self.persist_line(0, &format!("[DELETE_FAILED] {problem}"));
                        failed.push(problem);
                    }
                }
            }
            if !removed.is_empty() {
                self.persist_line(
                    0,
                    &format!(
                        "[DELETE] removed {} export folder(s): {}",
                        removed.len(),
                        removed.join(", ")
                    ),
                );
            }
            self.exports.clear();
            if !failed.is_empty() {
                let summary = format!(
                    "已删除 {} 项，另有 {} 项清理未完成。",
                    removed.len(),
                    failed.len()
                );
                self.set_status(&summary);
                self.modal = Modal::Notice {
                    title: "清理未完成".into(),
                    message: format!(
                        "{summary}\n部分文件可能已经删除，请检查剩余文件。\n\n{}",
                        failed.into_iter().take(10).collect::<Vec<_>>().join("\n")
                    ),
                };
                return;
            } else {
                self.set_status(format!("已删除 {} 项，回收约 {size}。", removed.len()));
            }
            self.modal = Modal::None;
        } else if !close {
            self.modal = Modal::DeleteExports { rows };
        }
    }

    fn delete_thoughts_dialog(&mut self, ctx: &egui::Context, row: ExportRow) {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut confirm = false;
        let size = format_storage(row.thoughts_mb().unwrap_or_default());
        egui::Window::new("删除想法数据")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(460.0)
            .frame(dialog_frame())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!(
                        "删除《{}》的 reviews.jsonl（约 {size}）？\n\n\
                     仅删除想法和划线的原始数据。EPUB 和其他文件会保留。",
                        row.name
                    ))
                    .color(MUTED)
                    .size(13.0),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("删除").color(Color32::WHITE))
                                .fill(RED),
                        )
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                });
            });
        if confirm {
            if self.files_busy() {
                self.set_status("请等任务结束后再清理。");
            } else {
                match remove_export(&self.output_dir, &row, true) {
                    Ok(()) => self.set_status("已删除想法原始数据，EPUB 保留。"),
                    Err(e) => self.set_status(format!("无法删除想法数据：{e}")),
                }
            }
            self.exports.clear();
        } else if !close {
            self.modal = Modal::DeleteThoughts { row };
        }
    }

    fn update_dialog(&mut self, ctx: &egui::Context, release: updater::Release) {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        #[cfg(not(target_os = "macos"))]
        let mut download = false;
        #[cfg(target_os = "macos")]
        let mut open_release_page = false;
        let notes = release.notes.clone();
        egui::Window::new(format!("发现新版本 v{}", release.version))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(520.0)
            .frame(dialog_frame())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!(
                        "当前版本 v{}，最新版本 v{}。",
                        env!("CARGO_PKG_VERSION"),
                        release.version
                    ))
                    .color(MUTED)
                    .size(12.0),
                );
                if !notes.is_empty() {
                    egui::ScrollArea::vertical()
                        .max_height(160.0)
                        .show(ui, |ui| {
                            release_notes_ui(ui, &notes);
                        });
                }
                #[cfg(target_os = "macos")]
                {
                    ui.label(
                        RichText::new(
                            "macOS 版本不会下载或运行 Windows 安装程序，请前往 GitHub Releases 页面下载对应安装包。",
                        )
                        .color(MUTED)
                        .size(12.0),
                    );
                    ui.add_space(4.0);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    #[cfg(target_os = "macos")]
                    if primary_button(ui, "前往发布页", 110.0, 34.0, true).clicked() {
                        open_release_page = true;
                    }
                    #[cfg(not(target_os = "macos"))]
                    if primary_button(ui, "下载并更新", 110.0, 34.0, true).clicked() {
                        download = true;
                    }
                    if ui.add(quiet_button("稍后", 80.0, 34.0)).clicked() {
                        close = true;
                    }
                });
            });
        let mut handled = close;
        #[cfg(target_os = "macos")]
        if open_release_page {
            open_url(updater::releases_page_url());
            handled = true;
        }
        #[cfg(not(target_os = "macos"))]
        if download {
            handled = true;
            let busy = self.files_busy();
            if busy {
                self.modal = Modal::Notice {
                    title: "更新".into(),
                    message: "当前有下载任务在运行，请等队列结束或暂停后再更新。".into(),
                };
            } else if !updater::release_is_verified(&release) {
                self.modal = Modal::Notice {
                    title: "更新".into(),
                    message: "更新信息未通过校验（来源或 SHA-256 无效），已拒绝下载。".into(),
                };
            } else {
                self.update_downloading = true;
                self.backend.download_update(
                    release.setup_url.clone(),
                    release.version.clone(),
                    release.setup_sha256.clone(),
                );
                self.set_status(format!("正在下载 v{} 安装包…", release.version));
                self.modal = Modal::None;
            }
        }
        if !handled {
            self.modal = Modal::Update { release };
        }
    }
}
