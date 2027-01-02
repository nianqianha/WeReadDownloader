//! Windows 通知区域（系统托盘）图标。
//!
//! 菜单映射与窗口显示/隐藏状态机不依赖平台 API，可在任意平台做单测；
//! 托盘图标本体仅在 Windows 下编译，非 Windows 构建不会引入 tray-icon 依赖。

#![cfg_attr(not(windows), allow(dead_code))]

use std::time::{Duration, Instant};

pub(crate) const TOOLTIP: &str = "WeReadDownloader - 左键切换窗口，右键打开菜单";

pub(crate) const MENU_ID_TOGGLE: &str = "weread-tray-toggle";
pub(crate) const MENU_ID_OPEN_DOWNLOADS: &str = "weread-tray-open-downloads";
pub(crate) const MENU_ID_QUIT: &str = "weread-tray-quit";

/// 读取系统双击时间间隔并留出余量，避免慢速双击先隐藏再显示。非 Windows 或读取失败时用默认值。
pub(crate) fn left_click_debounce() -> Duration {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn GetDoubleClickTime() -> u32;
        }
        let ms = unsafe { GetDoubleClickTime() };
        if ms > 0 {
            return Duration::from_millis(u64::from(ms) + 100);
        }
    }
    Duration::from_millis(600)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrayAction {
    ToggleWindow,
    OpenDownloads,
    Quit,
}

/// 托盘线程送到界面线程的事件。`LeftClick` 携带到达时间，用于双击去重。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrayEvent {
    LeftClick(Instant),
    Menu(TrayAction),
}

/// 界面线程需要执行的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrayIntent {
    ShowWindow,
    HideWindow,
    OpenDownloads,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloseIntent {
    HideToTray,
    Exit,
}

pub(crate) fn toggle_label(show_window: bool) -> &'static str {
    if show_window {
        "显示主窗口"
    } else {
        "隐藏主窗口"
    }
}

/// 窗口隐藏到托盘或最小化到任务栏时，托盘菜单都应提供“显示主窗口”。
pub(crate) fn toggle_label_for(hidden: bool, minimized: bool) -> &'static str {
    toggle_label(hidden || minimized)
}

pub(crate) fn menu_action(id: &str) -> Option<TrayAction> {
    match id {
        MENU_ID_TOGGLE => Some(TrayAction::ToggleWindow),
        MENU_ID_OPEN_DOWNLOADS => Some(TrayAction::OpenDownloads),
        MENU_ID_QUIT => Some(TrayAction::Quit),
        _ => None,
    }
}

/// 主窗口的隐藏/退出状态。只有隐藏到托盘时才置 `hidden`；任务栏最小化不算隐藏。
#[derive(Debug)]
pub(crate) struct TrayState {
    hidden: bool,
    quitting: bool,
    last_left_toggle: Option<Instant>,
    debounce: Duration,
}

impl Default for TrayState {
    fn default() -> Self {
        Self::new()
    }
}

impl TrayState {
    pub(crate) fn new() -> Self {
        Self {
            hidden: false,
            quitting: false,
            last_left_toggle: None,
            debounce: left_click_debounce(),
        }
    }

    pub(crate) fn is_hidden(&self) -> bool {
        self.hidden
    }

    pub(crate) fn request_exit(&mut self) {
        self.quitting = true;
    }

    pub(crate) fn is_quitting(&self) -> bool {
        self.quitting
    }

    /// 外部把窗口恢复可见（例如再次启动程序时单实例逻辑调用 ShowWindow）后同步状态，
    /// 避免下一次托盘左键先执行一次无意义的“显示”。
    pub(crate) fn note_window_shown(&mut self) {
        self.hidden = false;
    }

    /// 标题栏关闭按钮：退出流程或用户选择直接关闭时放行，否则隐藏到托盘。
    pub(crate) fn on_close_request(&mut self, close_to_tray: bool) -> CloseIntent {
        if self.quitting || !close_to_tray {
            self.request_exit();
            CloseIntent::Exit
        } else {
            self.hidden = true;
            CloseIntent::HideToTray
        }
    }

    /// 处理一个托盘事件，返回界面线程要执行的窗口动作。
    /// `window_minimized` 表示任务栏最小化（不一定是隐藏到托盘）：此时单击应恢复窗口。
    pub(crate) fn resolve_event(
        &mut self,
        event: TrayEvent,
        window_minimized: bool,
    ) -> Option<TrayIntent> {
        match event {
            TrayEvent::LeftClick(at) => {
                if self
                    .last_left_toggle
                    .is_some_and(|last| at.saturating_duration_since(last) < self.debounce)
                {
                    return None;
                }
                self.last_left_toggle = Some(at);
                Some(self.toggle_intent(window_minimized))
            }
            TrayEvent::Menu(TrayAction::ToggleWindow) => Some(self.toggle_intent(window_minimized)),
            TrayEvent::Menu(TrayAction::OpenDownloads) => Some(TrayIntent::OpenDownloads),
            TrayEvent::Menu(TrayAction::Quit) => {
                self.request_exit();
                Some(TrayIntent::Quit)
            }
        }
    }

    fn toggle_intent(&mut self, window_minimized: bool) -> TrayIntent {
        if window_minimized && !self.hidden {
            // 任务栏最小化不等于隐藏；托盘单击应恢复/聚焦窗口而不是把它藏掉。
            self.hidden = false;
            return TrayIntent::ShowWindow;
        }
        self.hidden = !self.hidden;
        if self.hidden {
            TrayIntent::HideWindow
        } else {
            TrayIntent::ShowWindow
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::Arc;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    /// 固定 GUID 让 Windows 在升级后保留用户对该托盘图标的显示/隐藏偏好。
    const TRAY_ICON_GUID: u128 = 0x5765_5265_6164_446f_776e_6c6f_6164_6572;

    /// 提权进程默认会被 UIPI 拦截来自 explorer 的托盘回调消息；放行 tray-icon 使用的回调。
    fn allow_tray_callback_messages() {
        #[link(name = "user32")]
        extern "system" {
            fn ChangeWindowMessageFilter(message: u32, flag: u32) -> i32;
        }
        const WM_USER_TRAYICON: u32 = 6002;
        const MSGFLT_ALLOW: u32 = 1;
        // 失败（例如旧系统或安全策略）时保持系统默认行为，不影响其他功能。
        let _ = unsafe { ChangeWindowMessageFilter(WM_USER_TRAYICON, MSGFLT_ALLOW) };
    }

    /// 持有托盘图标本体；最后一个句柄 drop 时 tray-icon 会移除图标并销毁其隐藏窗口。
    pub(crate) struct WindowsTray {
        _icon: TrayIcon,
        rx: Receiver<TrayEvent>,
        toggle: MenuItem,
        menu_label: std::cell::Cell<&'static str>,
    }

    impl WindowsTray {
        /// 创建通知区域图标。必须在主线程、winit 事件循环启动之后调用。
        pub(crate) fn new(ctx: &eframe::egui::Context) -> Option<Self> {
            allow_tray_callback_messages();
            let icon = load_icon()?;
            let toggle = MenuItem::with_id(MENU_ID_TOGGLE, toggle_label(false), true, None);
            let open_downloads =
                MenuItem::with_id(MENU_ID_OPEN_DOWNLOADS, "打开下载目录", true, None);
            let separator = PredefinedMenuItem::separator();
            let quit = MenuItem::with_id(MENU_ID_QUIT, "退出 WeReadDownloader", true, None);
            let menu = Menu::with_items(&[&toggle, &open_downloads, &separator, &quit]).ok()?;
            let tray = TrayIconBuilder::new()
                .with_guid(TRAY_ICON_GUID)
                .with_tooltip(TOOLTIP)
                .with_icon(icon)
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_menu_on_right_click(true)
                .build()
                .ok()?;

            let (tx, rx) = mpsc::channel();
            install_event_handlers(ctx.clone(), tx);
            Some(Self {
                _icon: tray,
                rx,
                toggle,
                menu_label: std::cell::Cell::new(toggle_label(false)),
            })
        }

        /// 取走自上次轮询以来到达的事件，不阻塞界面线程。
        pub(crate) fn drain(&self) -> Vec<TrayEvent> {
            self.rx.try_iter().collect()
        }

        /// 按窗口状态更新菜单项文字（仅状态变化时调用系统 API）。
        pub(crate) fn set_window_state(&self, hidden: bool, minimized: bool) {
            let label = toggle_label_for(hidden, minimized);
            if self.menu_label.replace(label) != label {
                self.toggle.set_text(label);
            }
        }
    }

    fn install_event_handlers(ctx: eframe::egui::Context, tx: Sender<TrayEvent>) {
        // tray-icon 0.29 的事件处理器是进程级 OnceLock；只在创建图标时安装一次。
        let icon_ctx = ctx.clone();
        let icon_tx = tx.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            let Some(mapped) = map_tray_icon_event(event) else {
                return;
            };
            if icon_tx.send(mapped).is_ok() {
                // 窗口隐藏时 eframe 不收到 RedrawRequested，需要唤醒事件循环处理事件。
                icon_ctx.request_repaint();
            }
        }));
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let id: &str = event.id.as_ref();
            let Some(action) = menu_action(id) else {
                return;
            };
            if tx.send(TrayEvent::Menu(action)).is_ok() {
                ctx.request_repaint();
            }
        })));
    }

    fn map_tray_icon_event(event: TrayIconEvent) -> Option<TrayEvent> {
        match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => Some(TrayEvent::LeftClick(Instant::now())),
            _ => None,
        }
    }

    /// 默认画布对应 200% 缩放；运行时优先按系统小图标尺寸重采样，避免 100%-150% 下二次缩放发虚。
    const TRAY_ICON_SIZE: u32 = 32;

    fn system_tray_icon_size() -> u32 {
        #[link(name = "user32")]
        extern "system" {
            fn GetSystemMetrics(index: i32) -> i32;
        }
        const SM_CXSMICON: i32 = 49;
        match unsafe { GetSystemMetrics(SM_CXSMICON) } {
            size if (16..=64).contains(&size) => size as u32,
            _ => TRAY_ICON_SIZE,
        }
    }

    fn tray_icon_rgba(bytes: &[u8], target: u32) -> Option<(Vec<u8>, u32, u32)> {
        let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
        let resized =
            image::imageops::resize(&rgba, target, target, image::imageops::FilterType::Lanczos3);
        Some((resized.into_raw(), target, target))
    }

    fn load_icon() -> Option<Icon> {
        let size = system_tray_icon_size();
        let (rgba, width, height) = tray_icon_rgba(include_bytes!("../assets/icon.png"), size)?;
        Icon::from_rgba(rgba, width, height).ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use tray_icon::dpi::PhysicalPosition;
        use tray_icon::{Rect, TrayIconId};

        fn click(button: MouseButton, button_state: MouseButtonState) -> TrayIconEvent {
            TrayIconEvent::Click {
                id: TrayIconId::new("test"),
                position: PhysicalPosition::new(0.0, 0.0),
                rect: Rect::default(),
                button,
                button_state,
                activation_token: None,
            }
        }

        #[test]
        fn resizes_tray_icon_to_notification_area_canvas() {
            for size in [16, 24, 32] {
                let (rgba, width, height) =
                    tray_icon_rgba(include_bytes!("../assets/icon.png"), size).unwrap();
                assert_eq!((width, height), (size, size));
                assert_eq!(rgba.len() as u32, size * size * 4);
            }
            assert!((16..=64).contains(&system_tray_icon_size()));
        }

        #[test]
        fn maps_only_left_click_release_and_double_click() {
            assert!(matches!(
                map_tray_icon_event(click(MouseButton::Left, MouseButtonState::Up)),
                Some(TrayEvent::LeftClick(_))
            ));
            assert!(
                map_tray_icon_event(click(MouseButton::Left, MouseButtonState::Down)).is_none()
            );
            assert!(map_tray_icon_event(click(MouseButton::Right, MouseButtonState::Up)).is_none());
            let double = TrayIconEvent::DoubleClick {
                id: TrayIconId::new("test"),
                position: PhysicalPosition::new(0.0, 0.0),
                rect: Rect::default(),
                button: MouseButton::Left,
            };
            assert!(matches!(
                map_tray_icon_event(double),
                Some(TrayEvent::LeftClick(_))
            ));
        }
    }
}

#[cfg(windows)]
pub(crate) use platform::WindowsTray;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(menu_action(MENU_ID_TOGGLE), Some(TrayAction::ToggleWindow));
        assert_eq!(
            menu_action(MENU_ID_OPEN_DOWNLOADS),
            Some(TrayAction::OpenDownloads)
        );
        assert_eq!(menu_action(MENU_ID_QUIT), Some(TrayAction::Quit));
        assert_eq!(menu_action("other"), None);
        assert_eq!(menu_action(""), None);
    }

    #[test]
    fn toggle_switches_between_hide_and_show() {
        let mut state = TrayState::new();
        assert!(!state.is_hidden());
        assert_eq!(
            state.resolve_event(TrayEvent::Menu(TrayAction::ToggleWindow), false),
            Some(TrayIntent::HideWindow)
        );
        assert!(state.is_hidden());
        assert_eq!(
            state.resolve_event(TrayEvent::Menu(TrayAction::ToggleWindow), false),
            Some(TrayIntent::ShowWindow)
        );
        assert!(!state.is_hidden());
    }

    #[test]
    fn double_click_toggles_only_once() {
        let mut state = TrayState::new();
        let start = Instant::now();
        assert_eq!(
            state.resolve_event(TrayEvent::LeftClick(start), false),
            Some(TrayIntent::HideWindow)
        );
        let debounce = state.debounce;
        assert!(debounce > Duration::from_millis(200));
        // 双击产生的第二次 LeftClick / DoubleClick 落在去重窗口内。
        assert_eq!(
            state.resolve_event(
                TrayEvent::LeftClick(start + Duration::from_millis(120)),
                false
            ),
            None
        );
        assert_eq!(
            state.resolve_event(
                TrayEvent::LeftClick(start + Duration::from_millis(200)),
                false
            ),
            None
        );
        assert!(state.is_hidden());
        // 超过去重窗口后的单击恢复切换。
        assert_eq!(
            state.resolve_event(TrayEvent::LeftClick(start + debounce), false),
            Some(TrayIntent::ShowWindow)
        );
        assert!(!state.is_hidden());
    }

    #[test]
    fn close_hides_until_exit_is_requested() {
        let mut state = TrayState::new();
        assert_eq!(state.on_close_request(true), CloseIntent::HideToTray);
        assert!(state.is_hidden());

        assert_eq!(
            state.resolve_event(TrayEvent::Menu(TrayAction::OpenDownloads), false),
            Some(TrayIntent::OpenDownloads)
        );
        assert_eq!(
            state.resolve_event(TrayEvent::Menu(TrayAction::Quit), false),
            Some(TrayIntent::Quit)
        );
        assert!(state.quitting);
        assert_eq!(state.on_close_request(true), CloseIntent::Exit);
    }

    #[test]
    fn close_button_exits_when_minimize_to_tray_is_disabled() {
        let mut state = TrayState::new();
        assert_eq!(state.on_close_request(false), CloseIntent::Exit);
        assert!(!state.is_hidden());
        assert!(state.is_quitting());
        // 托盘菜单退出仍可退出，且不影响左键切换显示/隐藏。
        assert_eq!(
            state.resolve_event(TrayEvent::Menu(TrayAction::Quit), false),
            Some(TrayIntent::Quit)
        );
        assert!(state.quitting);
    }

    #[test]
    fn toggle_label_tracks_window_state() {
        assert_eq!(toggle_label(false), "隐藏主窗口");
        assert_eq!(toggle_label(true), "显示主窗口");
        // 最小化到任务栏时点击托盘应恢复窗口，菜单文案不能仍写“隐藏主窗口”。
        assert_eq!(toggle_label_for(false, true), "显示主窗口");
        assert_eq!(toggle_label_for(true, false), "显示主窗口");
        assert_eq!(toggle_label_for(false, false), "隐藏主窗口");
    }

    #[test]
    fn minimized_window_is_restored_instead_of_hidden() {
        let mut state = TrayState::new();
        assert_eq!(
            state.resolve_event(TrayEvent::LeftClick(Instant::now()), true),
            Some(TrayIntent::ShowWindow)
        );
        assert!(!state.is_hidden());
        // 恢复后再点一次才是隐藏。
        assert_eq!(
            state.resolve_event(TrayEvent::LeftClick(Instant::now() + state.debounce), false),
            Some(TrayIntent::HideWindow)
        );
        assert!(state.is_hidden());
        // 隐藏状态下即使系统报告 minimized=true 也应执行显示。
        assert_eq!(
            state.resolve_event(TrayEvent::Menu(TrayAction::ToggleWindow), true),
            Some(TrayIntent::ShowWindow)
        );
        assert!(!state.is_hidden());
    }

    #[test]
    fn note_window_shown_resyncs_hidden_state() {
        let mut state = TrayState::new();
        state.on_close_request(true);
        assert!(state.is_hidden());
        // 第二实例通过 ShowWindow 恢复窗口后，托盘左键应当直接隐藏而不是再次显示。
        state.note_window_shown();
        assert!(!state.is_hidden());
        assert_eq!(
            state.resolve_event(TrayEvent::LeftClick(Instant::now()), false),
            Some(TrayIntent::HideWindow)
        );
    }
}
