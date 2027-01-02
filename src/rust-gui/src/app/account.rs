use super::*;

const API_INPUT: &str = "login-api";
const SKEY_INPUT: &str = "login-skey";
const OTP_INPUT: &str = "login-otp";

fn focus_input(ctx: &egui::Context, field: &str) {
    ctx.memory_mut(|memory| memory.request_focus(egui::Id::unique(field)));
}

impl App {
    pub(super) fn handle_login_event(&mut self, ev: LoginEvent, ctx: &egui::Context) {
        if !matches!(self.modal, Modal::Login) || self.login_manual {
            return;
        }
        // Every new login step supersedes the previous code, even if a
        // replacement image cannot be decoded.
        self.login_qr = None;
        self.login_otp.clear();
        self.login_otp_needed = false;
        match ev {
            LoginEvent::Qr(path) => {
                let image_bytes = contained_qr_path(&path).and_then(|p| {
                    let bytes = fs::read(&p).ok();
                    let _ = fs::remove_file(&p);
                    bytes
                });
                match image_bytes.and_then(|b| decode_image_limited(&b, 1024, 16 * 1024 * 1024)) {
                    Some(img) => {
                        let rgba = img.to_rgba8();
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [rgba.width() as usize, rgba.height() as usize],
                            rgba.as_raw(),
                        );
                        self.login_qr =
                            Some(ctx.load_texture("login-qr", color, egui::TextureOptions::LINEAR));
                        self.login_status = "请用手机微信读书「扫一扫」扫描上方二维码。".into();
                    }
                    None => {
                        self.login_status = "二维码图片读取失败。".into();
                    }
                }
            }
            LoginEvent::Otp(msg) => {
                self.login_status = clean_worker_text(&msg, 500);
                self.login_otp_needed = true;
                self.focus_login_input = true;
            }
            LoginEvent::Ok(account) => {
                self.login_handle = None;
                // macOS 钥匙串模式下登录子进程已保存完整凭据，GUI 不再直接读取钥匙串；
                // 其他平台由 GUI 把 api_key 写入基础设置文件。
                let saved = if settings::uses_keychain_bridge() {
                    true
                } else {
                    let session = settings::load_saved_session();
                    let api_key = session
                        .get("api_key")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    !api_key.is_empty()
                        && settings::write_settings(&settings::settings_path(), &api_key).is_ok()
                };
                self.refresh_credentials();
                if !saved || !self.creds_ok {
                    self.creds_ok = false;
                    self.login_status =
                        "本机未能保存或读取完整凭证。请检查系统钥匙串或文件权限后重试。".into();
                    return;
                }
                self.creds_api_input.clear();
                self.creds_skey_input.clear();
                self.modal = Modal::None;
                let account = clean_worker_text(&account, 120);
                let who = if account.is_empty() {
                    String::new()
                } else {
                    format!("（{account}）")
                };
                self.auth_text = "登录有效".into();
                self.auth_ok = true;
                self.auth_recheck_at = Instant::now() + AUTH_RECHECK_INTERVAL;
                self.set_status(format!("登录成功{who}。现在可以搜索书籍了。"));
            }
            LoginEvent::Failed(msg) => {
                self.login_status = clean_worker_text(&msg, 500);
                self.login_handle = None;
            }
        }
    }

    pub(super) fn open_manual_login(&mut self) {
        self.login_handle = None;
        self.login_qr = None;
        self.login_otp.clear();
        self.login_otp_needed = false;
        self.login_manual = true;
        self.login_manual_status.clear();
        self.modal = Modal::Login;
        self.focus_login_input = true;
    }

    pub(super) fn open_login_modal(&mut self, ctx: &egui::Context) {
        self.modal = Modal::Login;
        self.login_manual = false;
        self.login_manual_status.clear();
        self.start_qr_login(ctx);
    }

    fn start_qr_login(&mut self, ctx: &egui::Context) {
        if let Some(old) = self.login_handle.take() {
            old.cancel();
        }
        self.login_qr = None;
        self.login_otp_needed = false;
        self.login_otp.clear();
        self.login_status = "正在获取二维码…".into();
        let args = vec!["--login".to_string()];
        let Some(command) = self.job_command(&args) else {
            self.login_status = format!("缺少下载组件 {}，无法登录。", crate::core::WORKER_NAME);
            return;
        };
        match self.backend.start_login(&command) {
            Some(handle) => self.login_handle = Some(handle),
            None => self.login_status = "无法启动登录组件，请稍后重试。".into(),
        }
        ctx.request_repaint();
    }

    pub(super) fn login_dialog(&mut self, ctx: &egui::Context) {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut restart = false;
        let mut submit_otp = false;
        let mut save_manual = false;
        egui::Window::new("登录微信读书")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(600.0)
            .frame(dialog_frame())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.label(RichText::new("登录微信读书").color(INK).size(22.0).strong());
                ui.add_space(2.0);
                ui.label(
                    RichText::new("凭证只保存在本机，不进入日志或安装包。")
                        .color(MUTED)
                        .size(12.0),
                );
                ui.add_space(14.0);
                hairline(ui, HAIRLINE);
                ui.add_space(12.0);
                let was_manual = self.login_manual;
                ui.horizontal(|ui| {
                    ui.radio_value(
                        &mut self.login_manual,
                        false,
                        RichText::new("扫码登录").color(INK).size(13.0),
                    );
                    ui.add_space(20.0);
                    ui.radio_value(
                        &mut self.login_manual,
                        true,
                        RichText::new("手动输入凭证").color(INK).size(13.0),
                    );
                });
                ui.add_space(8.0);
                if self.login_manual != was_manual {
                    if self.login_manual {
                        self.open_manual_login();
                    } else {
                        self.creds_api_input.clear();
                        self.creds_skey_input.clear();
                        restart = true;
                    }
                }
                if !self.login_manual {
                    if let Some(tex) = &self.login_qr {
                        ui.vertical_centered(|ui| {
                            egui::Frame::NONE
                                .fill(CARD)
                                .stroke(Stroke::new(1.0, HAIRLINE))
                                .corner_radius(egui::CornerRadius::same(8))
                                .inner_margin(egui::Margin::same(8))
                                .show(ui, |ui| {
                                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                                        tex.id(),
                                        Vec2::splat(248.0),
                                    )));
                                });
                            ui.add_space(4.0);
                        });
                    }
                    let status = match self.login_status.as_str() {
                        "" if self.login_otp_needed => "请输入手机上的 4 位验证码。",
                        "" => "请稍候…",
                        text => text,
                    };
                    egui::ScrollArea::vertical()
                        .id_salt("login-status")
                        .max_height(132.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.label(RichText::new(status).color(MUTED).size(13.0));
                            });
                        });
                    if self.login_otp_needed {
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.add_space(((ui.available_width() - 274.0) / 2.0).max(0.0));
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.login_otp)
                                    .id(egui::Id::unique(OTP_INPUT))
                                    .hint_text("4 位验证码")
                                    .desired_width(140.0)
                                    .char_limit(4),
                            );
                            self.focus_first_input(&resp);
                            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                submit_otp = true;
                            }
                            ui.add_space(8.0);
                            if primary_button(ui, "提交验证码", 110.0, 34.0, true).clicked() {
                                submit_otp = true;
                            }
                        });
                    }
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(quiet_button("重新获取二维码", 150.0, 34.0))
                            .clicked()
                        {
                            restart = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(quiet_button("关闭", 90.0, 34.0)).clicked() {
                                close = true;
                            }
                        });
                    });
                } else {
                    self.manual_form(ui, &mut save_manual, &mut close);
                }
            });
        if submit_otp && !close {
            let code = self.login_otp.trim().to_string();
            if code.len() != 4 || !code.bytes().all(|b| b.is_ascii_digit()) {
                self.login_status = "请先输入手机上的 4 位验证码。".into();
                focus_input(ctx, OTP_INPUT);
            } else if let Some(handle) = &self.login_handle {
                handle.send_otp(&code);
                self.login_otp.clear();
                self.login_otp_needed = false;
                self.login_status = "正在校验验证码…".into();
            }
        }
        if save_manual && !close {
            let api_key = self.creds_api_input.trim().to_string();
            let skey = self.creds_skey_input.trim().to_string();
            if api_key.is_empty() {
                self.login_manual_status = "请填写 API Key。".into();
                focus_input(ctx, API_INPUT);
            } else if skey.is_empty() {
                self.login_manual_status = "请填写 wr_skey。缺少它无法下载章节正文。".into();
                focus_input(ctx, SKEY_INPUT);
            } else {
                let problem = settings::validate_creds(&api_key, &skey);
                if !problem.is_empty() {
                    self.login_manual_status = problem;
                    focus_input(ctx, API_INPUT);
                } else {
                    match settings::write_manual_credentials(&api_key, &skey) {
                        Ok(()) => {
                            self.refresh_credentials();
                            self.set_status("凭证已保存。请点“检查登录状态”确认。");
                            self.creds_api_input.clear();
                            self.creds_skey_input.clear();
                            self.login_manual_status.clear();
                            close = true;
                        }
                        Err(e) => {
                            self.login_manual_status = format!("保存失败：{e}");
                        }
                    }
                }
            }
        }
        if restart && !close {
            self.start_qr_login(ctx);
        }
        if close {
            if let Some(handle) = self.login_handle.take() {
                handle.cancel();
            }
            self.login_qr = None;
            self.login_otp.clear();
            self.creds_api_input.clear();
            self.creds_skey_input.clear();
            self.login_otp_needed = false;
            self.modal = Modal::None;
        } else {
            self.modal = Modal::Login;
        }
    }

    fn focus_first_input(&mut self, input: &egui::Response) {
        // Window sizing can create a disabled input before the first usable frame.
        if self.focus_login_input && input.enabled() {
            input.request_focus();
            self.focus_login_input = false;
        }
    }

    fn manual_form(&mut self, ui: &mut egui::Ui, save_manual: &mut bool, close: &mut bool) {
        egui::Frame::NONE
            .fill(CARD)
            .stroke(Stroke::new(1.0, HAIRLINE))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(20, 18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("API Key（必填）")
                        .color(INK)
                        .size(14.0)
                        .strong(),
                );
                ui.label(
                    RichText::new(
                        "在 weread.qq.com/r/weread-skills 登录后复制，格式为 wrk- 开头。",
                    )
                    .color(MUTED)
                    .size(11.0),
                );
                ui.add_space(6.0);
                let api = ui.add(
                    egui::TextEdit::singleline(&mut self.creds_api_input)
                        .id(egui::Id::unique(API_INPUT))
                        .hint_text("粘贴 API Key")
                        .password(true)
                        .desired_width(ui.available_width()),
                );
                self.focus_first_input(&api);
                ui.add_space(10.0);
                ui.label(
                    RichText::new("wr_skey（必填）")
                        .color(INK)
                        .size(14.0)
                        .strong(),
                );
                ui.label(
                    RichText::new("微信读书网页版的会话 Cookie，下载章节正文需要它。")
                        .color(MUTED)
                        .size(11.0),
                );
                ui.add_space(6.0);
                let skey = ui.add(
                    egui::TextEdit::singleline(&mut self.creds_skey_input)
                        .id(egui::Id::unique(SKEY_INPUT))
                        .hint_text("wr_skey 的值")
                        .password(true)
                        .desired_width(ui.available_width()),
                );
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    if api.lost_focus() {
                        skey.request_focus();
                    } else if skey.lost_focus() {
                        *save_manual = true;
                    }
                }
                if !self.login_manual_status.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&self.login_manual_status)
                            .color(RED)
                            .size(12.0),
                    );
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if primary_button(ui, "保存并使用", 130.0, 34.0, true).clicked() {
                        *save_manual = true;
                    }
                    ui.add_space(8.0);
                    if ui.add(quiet_button("取消", 90.0, 34.0)).clicked() {
                        *close = true;
                    }
                });
            });
    }

    pub(super) fn logout_dialog(&mut self, ctx: &egui::Context) {
        let mut choice: Option<&str> = None;
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        egui::Window::new("退出登录")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(480.0)
            .frame(dialog_frame())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.label(RichText::new(
                    "仅退出会话会删除本机登录会话并保留 API Key。下载前需要重新登录。\n\n彻底清除还会删除 API Key。以后可重新扫码或手动填写凭证。",
                ).color(MUTED).size(13.0));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("仅退出会话").clicked() {
                        choice = Some("session");
                    }
                    if ui.button("彻底清除").clicked() {
                        choice = Some("all");
                    }
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                });
            });
        if let Some(scope) = choice {
            let removed = if scope == "all" {
                settings::clear_all_credentials()
            } else {
                settings::clear_session()
            };
            self.refresh_credentials();
            if removed {
                if scope == "all" {
                    self.set_status("已清除本机凭证。可重新扫码或手动填写凭证。");
                    if settings::uses_keychain_bridge() {
                        self.persist_line(0, "[LOGOUT] macOS Keychain credentials and legacy files removed by the user");
                    } else {
                        self.persist_line(0, "[LOGOUT] session-cookies.json and weread-live-settings.lua removed by the user");
                    }
                } else {
                    self.set_status("已退出登录，保留了 API Key。下载前请重新登录。");
                    if settings::uses_keychain_bridge() {
                        self.persist_line(
                            0,
                            "[LOGOUT] macOS Keychain session cleared; api_key kept",
                        );
                    } else {
                        self.persist_line(0, "[LOGOUT] session-cookies.json removed; api_key kept");
                    }
                }
            } else if scope == "session" {
                self.set_status(
                    "没有可清除的登录会话，或清除失败；请检查系统钥匙串或文件权限后重试。",
                );
            } else {
                self.set_status("没有可清除的本地凭证，或清除失败；请检查系统钥匙串或文件权限。");
            }
            self.modal = Modal::None;
        } else if !close {
            self.modal = Modal::Logout;
        }
    }
}
