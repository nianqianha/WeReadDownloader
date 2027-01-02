use super::*;

impl App {
    pub(super) fn settings_page(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        page_header(ui, "设置");
        egui::ScrollArea::vertical()
            .id_salt("settings-page-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 4.0;
                    let logs = if self.backend.is_dry() {
                        self.output_dir.with_file_name("logs")
                    } else {
                        core::log_dir()
                    };
                    for (label, path, changeable) in [
                        ("下载目录", self.output_dir.clone(), true),
                        ("技术日志", logs, false),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(label).color(INK).size(14.0).strong());
                            bounded_label(
                                ui,
                                &path.to_string_lossy(),
                                ui.available_width() - 220.0,
                                MUTED,
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if changeable
                                    && ui
                                        .add_enabled(
                                            !self.files_busy(),
                                            quiet_button("更改目录", 94.0, 30.0),
                                        )
                                        .on_hover_text("选择用于下载、续传和校验的目录。")
                                        .clicked()
                                {
                                    self.output_dir_input = path.to_string_lossy().into_owned();
                                    self.output_dir_error.clear();
                                    self.modal = Modal::OutputDir;
                                }
                                if ui.add(quiet_button("打开文件夹", 100.0, 30.0)).clicked() {
                                    reveal_dir(&path);
                                }
                            });
                        });
                    }
                    ui.label(
                        RichText::new("切换后从新目录读取成品和断点，已有文件留在原处。")
                            .color(MUTED)
                            .size(12.0),
                    );
                    ui.add_space(4.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(4.0);
                    ui.label(RichText::new("账号与登录").color(INK).size(14.0).strong());
                    ui.label(
                        RichText::new(
                            "凭证仅保存在本机。退出时可选择保留 API Key 或清除全部凭证。",
                        )
                        .color(MUTED)
                        .size(12.0),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!self.files_busy(), quiet_button("扫码登录", 108.0, 32.0))
                            .clicked()
                        {
                            self.open_login_modal(ctx);
                        }
                        if ui.add(quiet_button("检查登录状态", 112.0, 32.0)).clicked() {
                            self.check_auth();
                        }
                        if ui
                            .add_enabled(!self.files_busy(), quiet_button("填写凭证", 98.0, 32.0))
                            .clicked()
                        {
                            self.open_manual_login();
                        }
                        if ui
                            .add_enabled(
                                !self.files_busy() && (self.has_session || self.has_api_key),
                                quiet_button("退出登录", 98.0, 32.0),
                            )
                            .clicked()
                        {
                            self.modal = Modal::Logout;
                        }
                    });
                    ui.add_space(8.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(8.0);
                    ui.label(RichText::new("导出选项").color(INK).size(14.0).strong());
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!self.files_busy(), |ui| self.export_options(ui));
                    });
                    ui.label(
                        RichText::new("注释和想法可收进书末附录。译文选项仅影响含译文的书籍。")
                            .color(MUTED)
                            .size(12.0),
                    );
                    ui.add_space(8.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        let mut open_done = self.open_when_done;
                        if ui
                            .checkbox(
                                &mut open_done,
                                if cfg!(target_os = "macos") {
                                    "下载完成后在访达中定位 EPUB"
                                } else {
                                    "下载完成后在资源管理器中定位 EPUB"
                                },
                            )
                            .on_hover_text("队列全部结束后只定位一次")
                            .changed()
                            && self.save_pref("open_output_when_done", Value::Bool(open_done))
                        {
                            self.open_when_done = open_done;
                        }
                        ui.add_space(14.0);
                        let mut star = self.show_star_card;
                        if ui.checkbox(&mut star, "显示侧栏 Star 提示").changed()
                            && self.save_pref("show_star_card", Value::Bool(star))
                        {
                            self.show_star_card = star;
                        }
                        #[cfg(windows)]
                        {
                            ui.add_space(14.0);
                            let mut close_to_tray = self.close_to_tray;
                            if ui
                                .checkbox(&mut close_to_tray, "关闭窗口时最小化到托盘")
                                .on_hover_text("勾选时窗口隐藏到托盘，下载队列在后台继续运行；取消勾选后，关闭窗口会直接退出程序")
                                .changed()
                                && self.save_pref("close_to_tray", Value::Bool(close_to_tray))
                            {
                                self.close_to_tray = close_to_tray;
                            }
                        }
                    });
                    ui.add_space(8.0);
                    hairline(ui, HAIRLINE);
                    ui.add_space(8.0);
                    ui.label(RichText::new("版本与更新").color(INK).size(14.0).strong());
                    ui.label(
                        RichText::new(format!(
                            "当前版本 v{}。检查更新需要联网；覆盖安装会保留导出与登录信息。",
                            env!("CARGO_PKG_VERSION")
                        ))
                        .color(FAINT)
                        .size(12.0),
                    );
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !self.update_checking
                                    && !self.update_downloading
                                    && !self.files_busy(),
                                quiet_button("检查更新", 110.0, 34.0),
                            )
                            .clicked()
                        {
                            self.update_checking = true;
                            self.backend.check_update(false);
                            self.set_status("正在检查更新…");
                        }
                        if self.update_checking {
                            ui.spinner();
                            ui.label(RichText::new("正在检查…").color(FAINT).size(12.0));
                        }
                        if self.update_downloading {
                            ui.spinner();
                            ui.label(RichText::new("正在下载安装包…").color(FAINT).size(12.0));
                        }
                    });
                    if let Some(rel) = self.update_latest.clone() {
                        ui.label(
                            RichText::new(format!("最新版本：v{}", rel.version))
                                .color(MUTED)
                                .size(12.0),
                        );
                    }
                });
            });
    }
}
