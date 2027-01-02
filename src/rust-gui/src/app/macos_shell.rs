//! macOS 桌面外壳：菜单栏常驻图标、关闭主窗口隐藏到菜单栏、Dock 图标随明暗切换。
//!
//! 顶部是不依赖 AppKit 的状态机与路径/命令映射，Windows 与测试都能编译和验证；
//! 平台交互集中在 `platform` 模块，全部以 `#[cfg(target_os = "macos")]` 隔离。

use std::path::{Path, PathBuf};

pub const MENU_ID_TOGGLE: &str = "weread.menu.toggle";
pub const MENU_ID_OPEN_DIR: &str = "weread.menu.open_dir";
pub const MENU_ID_OPEN_RELEASES: &str = "weread.menu.open_releases";
pub const MENU_ID_QUIT: &str = "weread.menu.quit";

pub const MENU_LABEL_TOGGLE: &str = "显示/隐藏主窗口";
pub const MENU_LABEL_OPEN_DIR: &str = "打开下载目录";
pub const MENU_LABEL_OPEN_RELEASES: &str = "检查更新 / 打开发布页";
pub const MENU_LABEL_QUIT: &str = "退出 WeReadDownloader";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellCommand {
    ToggleWindow,
    ShowWindow,
    HideWindow,
    OpenDownloadDir,
    OpenReleases,
    Quit,
}

pub fn menu_command(id: &str) -> Option<ShellCommand> {
    match id {
        MENU_ID_TOGGLE => Some(ShellCommand::ToggleWindow),
        MENU_ID_OPEN_DIR => Some(ShellCommand::OpenDownloadDir),
        MENU_ID_OPEN_RELEASES => Some(ShellCommand::OpenReleases),
        MENU_ID_QUIT => Some(ShellCommand::Quit),
        _ => None,
    }
}

/// 窗口已最小化到 Dock（没有隐藏）时，点菜单栏图标应当恢复窗口而不是先隐藏。
pub fn resolve_command(command: ShellCommand, hidden: bool, minimized: bool) -> ShellCommand {
    if matches!(command, ShellCommand::ToggleWindow) && minimized && !hidden {
        ShellCommand::ShowWindow
    } else {
        command
    }
}

/// 主窗口可见性与退出流程的唯一状态机。
///
/// 关闭按钮只把窗口隐藏到菜单栏；只有菜单里的“退出”才设置退出标记并真正关闭。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellState {
    hidden: bool,
    quit_requested: bool,
    close_command_sent: bool,
    applied_visible: Option<bool>,
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            hidden: false,
            quit_requested: false,
            close_command_sent: false,
            applied_visible: Some(true),
        }
    }
}

impl ShellState {
    pub fn hidden(&self) -> bool {
        self.hidden
    }

    pub fn quit_requested(&self) -> bool {
        self.quit_requested
    }

    /// 把队列中的外壳命令落到状态机；打开目录/发布页由调用方直接执行。
    pub fn apply(&mut self, command: ShellCommand) {
        match command {
            ShellCommand::ToggleWindow => self.hidden = !self.hidden,
            ShellCommand::ShowWindow => self.hidden = false,
            ShellCommand::HideWindow => self.hidden = true,
            ShellCommand::Quit => self.quit_requested = true,
            ShellCommand::OpenDownloadDir | ShellCommand::OpenReleases => {}
        }
    }

    /// 收到窗口关闭请求。返回 `true` 表示应当发送 CancelClose 并留在后台。
    pub fn on_close_requested(&mut self) -> bool {
        if self.quit_requested {
            return false;
        }
        self.hidden = true;
        true
    }

    /// 与上次已发送值不同的可见性命令；没有变化时返回 `None`。
    pub fn take_visibility_command(&mut self) -> Option<bool> {
        let target_visible = !self.hidden;
        if self.applied_visible == Some(target_visible) {
            return None;
        }
        self.applied_visible = Some(target_visible);
        Some(target_visible)
    }

    /// 退出流程只发送一次 Close 命令。
    pub fn take_close_command(&mut self) -> bool {
        if !self.quit_requested || self.close_command_sent {
            return false;
        }
        self.close_command_sent = true;
        true
    }
}

/// 给定可执行文件路径和包内资源文件名，生成 `Contents/Resources/<name>` 候选路径。
///
/// 可执行文件位于 `Foo.app/Contents/MacOS/Foo`；开发态的 `target/debug/Foo` 同样会
/// 得到不存在的候选路径，调用方检查文件存在后再回退到内嵌字节。
pub fn bundle_resource_candidates(executable: &Path, names: &[&str]) -> Vec<PathBuf> {
    let Some(contents) = executable.parent().and_then(Path::parent) else {
        return Vec::new();
    };
    let resources = contents.join("Resources");
    names.iter().map(|name| resources.join(name)).collect()
}

#[cfg(target_os = "macos")]
pub use platform::MacShell;

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use eframe::egui;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
    use objc2::{ffi, sel, AllocAnyThread, MainThreadMarker};

    // Apple 的 BOOL 在 arm64 上是 C99 bool（编码 B），在 x86_64 上是 signed char（编码 c）。
    #[cfg(target_arch = "aarch64")]
    const REOPEN_TYPE_ENCODING: &std::ffi::CStr = c"B@:@B";
    #[cfg(target_arch = "x86_64")]
    const REOPEN_TYPE_ENCODING: &std::ffi::CStr = c"c@:@c";
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{ns_string, NSArray, NSData, NSString};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use tray_icon::menu::{Menu, MenuEvent, MenuEventHandler, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    const APPEARANCE_CHECK_INTERVAL: Duration = Duration::from_millis(800);
    const TRAY_AUTOSAVE_NAME: &str = "WeReadDownloaderMainTray";
    const TRAY_TOOLTIP: &str = "WeReadDownloader";
    const LIGHT_ICON_BUNDLE_NAMES: &[&str] = &["icon-light.png", "icon.png"];
    const DARK_ICON_BUNDLE_NAMES: &[&str] = &["icon-dark.png"];
    const LIGHT_ICON_EMBEDDED: &[u8] = include_bytes!("../../assets/icon.png");
    const DARK_ICON_EMBEDDED: &[u8] = include_bytes!("../../assets/icon-dark.png");
    const TRAY_ICON_EMBEDDED: &[u8] = include_bytes!("../../assets/tray-template.png");

    #[derive(Clone)]
    struct Signal {
        queue: Arc<Mutex<Vec<ShellCommand>>>,
        ctx: egui::Context,
    }

    impl Signal {
        fn new(ctx: egui::Context) -> Self {
            Self {
                queue: Arc::new(Mutex::new(Vec::new())),
                ctx,
            }
        }

        fn push(&self, command: ShellCommand) {
            {
                let mut queue = self
                    .queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.push(command);
            }
            // 窗口隐藏时 eframe 不跑 UI，但 request_repaint 仍会触发 logic。
            self.ctx.request_repaint();
        }

        fn drain(&self) -> Vec<ShellCommand> {
            let mut queue = self
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.drain(..).collect()
        }
    }

    static REOPEN_SIGNAL: OnceLock<Signal> = OnceLock::new();

    pub struct MacShell {
        _tray: TrayIcon,
        signal: Signal,
        state: ShellState,
        light_icon: Option<Retained<NSImage>>,
        dark_icon: Option<Retained<NSImage>>,
        applied_dark: Option<bool>,
        last_appearance_check: Option<Instant>,
        reopen_installed: bool,
    }

    impl MacShell {
        /// 在主线程创建 NSStatusItem 并挂上菜单事件与 Dock 重开回调。
        pub fn new(ctx: egui::Context) -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            let signal = Signal::new(ctx);
            let _ = REOPEN_SIGNAL.set(signal.clone());

            let tray = match create_tray(&signal) {
                Ok(tray) => tray,
                Err(err) => {
                    eprintln!("WeReadDesktop: 无法创建 macOS 菜单栏图标：{err}");
                    return None;
                }
            };
            let app = NSApplication::sharedApplication(mtm);
            let light_icon = load_nsimage(LIGHT_ICON_BUNDLE_NAMES, LIGHT_ICON_EMBEDDED);
            let dark_icon = load_nsimage(DARK_ICON_BUNDLE_NAMES, DARK_ICON_EMBEDDED);
            let mut shell = Self {
                _tray: tray,
                signal,
                state: ShellState::default(),
                light_icon,
                dark_icon,
                applied_dark: None,
                last_appearance_check: None,
                reopen_installed: false,
            };
            shell.install_reopen_handler(&app);
            shell.refresh_appearance(&app);
            Some(shell)
        }

        pub fn state_mut(&mut self) -> &mut ShellState {
            &mut self.state
        }

        pub fn state(&self) -> &ShellState {
            &self.state
        }

        pub fn drain_commands(&self) -> Vec<ShellCommand> {
            self.signal.drain()
        }

        /// 每个 UI/logic 帧调用：更新 Dock 图标，并在窗口可见时安排下一次外观检查。
        pub fn poll(&mut self, ctx: &egui::Context) {
            let now = Instant::now();
            let due = match self.last_appearance_check {
                Some(last) => now.duration_since(last) >= APPEARANCE_CHECK_INTERVAL,
                None => true,
            };
            if due {
                self.last_appearance_check = Some(now);
                if let Some(mtm) = MainThreadMarker::new() {
                    let app = NSApplication::sharedApplication(mtm);
                    if !self.reopen_installed {
                        self.install_reopen_handler(&app);
                    }
                    self.refresh_appearance(&app);
                }
            }
            // 隐藏到菜单栏时也继续定时检查外观，Dock 图标才能跟随系统明暗切换。
            ctx.request_repaint_after(APPEARANCE_CHECK_INTERVAL);
        }

        fn refresh_appearance(&mut self, app: &NSApplication) {
            let dark = is_dark_appearance(app);
            if self.applied_dark == Some(dark) {
                return;
            }
            let image = if dark {
                self.dark_icon.as_ref().or(self.light_icon.as_ref())
            } else {
                self.light_icon.as_ref().or(self.dark_icon.as_ref())
            };
            if let Some(image) = image {
                // SAFETY: 调用发生在主线程，image 由本结构体持有。
                unsafe {
                    app.setApplicationIconImage(Some(&**image));
                }
            }
            self.applied_dark = Some(dark);
        }

        /// winit 的 NSApplicationDelegate 没有实现 applicationShouldHandleReopen，
        /// 给它的类动态补一个方法，点击 Dock 图标时把主窗口重新显示出来。
        fn install_reopen_handler(&mut self, app: &NSApplication) {
            let Some(delegate) = app.delegate() else {
                return;
            };
            let any: &AnyObject = AsRef::<AnyObject>::as_ref(&*delegate);
            let cls = any.class();
            let selector = sel!(applicationShouldHandleReopen:hasVisibleWindows:);
            // SAFETY: 只在主线程给现有类追加一个不存在的方法，IMP 签名与 selector 匹配。
            unsafe {
                if cls.instance_method(selector).is_some() {
                    self.reopen_installed = true;
                    return;
                }
                let imp: Imp = std::mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut NSApplication,
                        Bool,
                    ) -> Bool,
                    Imp,
                >(handle_application_reopen);
                let added = ffi::class_addMethod(
                    cls as *const AnyClass as *mut AnyClass,
                    selector,
                    imp,
                    REOPEN_TYPE_ENCODING.as_ptr(),
                );
                self.reopen_installed = added.as_bool();
            }
        }
    }

    /// `applicationShouldHandleReopen:hasVisibleWindows:` 的 IMP。
    unsafe extern "C-unwind" fn handle_application_reopen(
        _this: *mut AnyObject,
        _cmd: Sel,
        _sender: *mut NSApplication,
        _has_visible_windows: Bool,
    ) -> Bool {
        if let Some(signal) = REOPEN_SIGNAL.get() {
            signal.push(ShellCommand::ShowWindow);
        }
        Bool::YES
    }

    fn is_dark_appearance(app: &NSApplication) -> bool {
        // 与 winit 一致用字符串构造，避免链接 10.14 才有的静态符号。
        let dark = ns_string!("NSAppearanceNameDarkAqua");
        let light = ns_string!("NSAppearanceNameAqua");
        let names = NSArray::from_slice(&[light, dark]);
        app.effectiveAppearance()
            .bestMatchFromAppearancesWithNames(&names)
            .is_some_and(|best| *best == *dark)
    }

    fn load_nsimage(bundle_names: &[&str], embedded: &[u8]) -> Option<Retained<NSImage>> {
        if let Ok(executable) = std::env::current_exe() {
            for candidate in bundle_resource_candidates(&executable, bundle_names) {
                if !candidate.is_file() {
                    continue;
                }
                let Some(path) = candidate.to_str() else {
                    continue;
                };
                let ns_path = NSString::from_str(path);
                if let Some(image) = NSImage::initWithContentsOfFile(NSImage::alloc(), &ns_path) {
                    return Some(image);
                }
            }
        }
        let data = NSData::with_bytes(embedded);
        NSImage::initWithData(NSImage::alloc(), &data)
    }

    fn create_tray(signal: &Signal) -> Result<TrayIcon, String> {
        let menu = build_menu().map_err(|err| err.to_string())?;
        let icon_bytes = image::load_from_memory(TRAY_ICON_EMBEDDED)
            .map_err(|err| err.to_string())?
            .to_rgba8();
        let icon = tray_icon::Icon::from_rgba_with_scale(
            icon_bytes.as_raw().clone(),
            icon_bytes.width(),
            icon_bytes.height(),
            2.0,
        )
        .map_err(|err| err.to_string())?;

        let tray_handler = {
            let signal = signal.clone();
            move |event: TrayIconEvent| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    signal.push(ShellCommand::ToggleWindow);
                }
            }
        };
        TrayIconEvent::set_event_handler(Some(tray_handler));

        let menu_handler: MenuEventHandler = {
            let signal = signal.clone();
            Arc::new(move |event: MenuEvent| {
                if let Some(command) = menu_command(event.id.as_ref()) {
                    signal.push(command);
                }
            })
        };
        let _ = MenuEvent::set_event_handler(Some(menu_handler));

        TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon_templated(icon)
            .with_tooltip(TRAY_TOOLTIP)
            .with_autosave_name(TRAY_AUTOSAVE_NAME)
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(true)
            .build()
            .map_err(|err| err.to_string())
    }

    fn build_menu() -> Result<Menu, tray_icon::menu::Error> {
        let menu = Menu::new();
        menu.append(&MenuItem::with_id(
            MENU_ID_TOGGLE,
            MENU_LABEL_TOGGLE,
            true,
            None,
        ))?;
        menu.append(&MenuItem::with_id(
            MENU_ID_OPEN_DIR,
            MENU_LABEL_OPEN_DIR,
            true,
            None,
        ))?;
        menu.append(&MenuItem::with_id(
            MENU_ID_OPEN_RELEASES,
            MENU_LABEL_OPEN_RELEASES,
            true,
            None,
        ))?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&MenuItem::with_id(
            MENU_ID_QUIT,
            MENU_LABEL_QUIT,
            true,
            None,
        ))?;
        Ok(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_expected_commands() {
        assert_eq!(
            menu_command(MENU_ID_TOGGLE),
            Some(ShellCommand::ToggleWindow)
        );
        assert_eq!(
            menu_command(MENU_ID_OPEN_DIR),
            Some(ShellCommand::OpenDownloadDir)
        );
        assert_eq!(
            menu_command(MENU_ID_OPEN_RELEASES),
            Some(ShellCommand::OpenReleases)
        );
        assert_eq!(menu_command(MENU_ID_QUIT), Some(ShellCommand::Quit));
        assert_eq!(menu_command("weread.menu.unknown"), None);
    }

    #[test]
    fn toggle_hides_and_shows_window() {
        let mut state = ShellState::default();
        assert!(!state.hidden());
        assert_eq!(state.take_visibility_command(), None);

        state.apply(ShellCommand::ToggleWindow);
        assert!(state.hidden());
        assert_eq!(state.take_visibility_command(), Some(false));
        assert_eq!(state.take_visibility_command(), None);

        state.apply(ShellCommand::ToggleWindow);
        assert!(!state.hidden());
        assert_eq!(state.take_visibility_command(), Some(true));

        state.apply(ShellCommand::ShowWindow);
        assert_eq!(state.take_visibility_command(), None);
    }

    #[test]
    fn close_request_hides_unless_quit_was_requested() {
        let mut state = ShellState::default();
        assert!(state.on_close_requested());
        assert!(state.hidden());
        assert!(!state.quit_requested());
        assert_eq!(state.take_visibility_command(), Some(false));
        assert!(!state.take_close_command());

        state.apply(ShellCommand::Quit);
        assert!(state.quit_requested());
        assert!(!state.on_close_requested());
        assert!(state.take_close_command());
        assert!(!state.take_close_command());
    }

    #[test]
    fn dock_reopen_shows_hidden_window_without_quitting() {
        let mut state = ShellState::default();
        state.apply(ShellCommand::HideWindow);
        assert_eq!(state.take_visibility_command(), Some(false));
        state.apply(ShellCommand::ShowWindow);
        assert!(!state.hidden());
        assert_eq!(state.take_visibility_command(), Some(true));
        assert!(!state.quit_requested());
    }

    #[test]
    fn minimized_window_toggle_restores_instead_of_hiding() {
        assert_eq!(
            resolve_command(ShellCommand::ToggleWindow, false, true),
            ShellCommand::ShowWindow
        );
        assert_eq!(
            resolve_command(ShellCommand::ToggleWindow, true, true),
            ShellCommand::ToggleWindow
        );
        assert_eq!(
            resolve_command(ShellCommand::ToggleWindow, false, false),
            ShellCommand::ToggleWindow
        );
        assert_eq!(
            resolve_command(ShellCommand::Quit, false, true),
            ShellCommand::Quit
        );
    }

    #[test]
    fn bundle_resource_candidates_use_contents_resources() {
        let exe = Path::new("/Applications/WeReadDesktop.app/Contents/MacOS/WeReadDesktop");
        assert_eq!(
            bundle_resource_candidates(exe, &["icon-light.png", "icon-dark.png"]),
            vec![
                PathBuf::from("/Applications/WeReadDesktop.app/Contents/Resources/icon-light.png"),
                PathBuf::from("/Applications/WeReadDesktop.app/Contents/Resources/icon-dark.png"),
            ]
        );
        assert!(bundle_resource_candidates(Path::new("WeReadDesktop"), &["icon.png"]).is_empty());
    }
}
