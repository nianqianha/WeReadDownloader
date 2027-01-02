//! 平台相关路径与可执行文件布局规则，由 GUI 与 Worker 共用。
//!
//! 纯函数接收平台标志与输入值，便于在 Windows 上单测 macOS 规则；
//! 读取环境变量的封装只在运行时调用。
use std::path::{Path, PathBuf};

pub const APP_DIR_NAME: &str = "WeReadDesktop";

/// 私有数据目录。
///
/// 优先级：WEREAD_PRIVATE（非空）→ LOCALAPPDATA（非空，兼容已有测试与覆盖）
/// → macOS 的 $HOME/Library/Application Support/WeReadDesktop
/// → 其他平台的 $HOME/AppData/Local/WeReadDesktop。
pub fn private_dir_from(
    weread_private: Option<&str>,
    local_app_data: Option<&str>,
    home: Option<&str>,
    macos: bool,
) -> PathBuf {
    if let Some(v) = weread_private.filter(|v| !v.is_empty()) {
        return PathBuf::from(v);
    }
    if let Some(v) = local_app_data.filter(|v| !v.is_empty()) {
        return PathBuf::from(v).join(APP_DIR_NAME);
    }
    let home = PathBuf::from(home.unwrap_or_default());
    if macos {
        home.join("Library")
            .join("Application Support")
            .join(APP_DIR_NAME)
    } else {
        home.join("AppData").join("Local").join(APP_DIR_NAME)
    }
}

pub fn private_dir() -> PathBuf {
    private_dir_from(
        std::env::var("WEREAD_PRIVATE").ok().as_deref(),
        std::env::var("LOCALAPPDATA").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
        cfg!(target_os = "macos"),
    )
}

/// macOS 默认使用系统 Keychain 保存凭据；设置 WEREAD_PRIVATE 进入隔离测试目录时改用文件，
/// 避免调试或测试读写日常登录项。
pub fn macos_keychain_enabled_for(weread_private: Option<&str>, macos: bool) -> bool {
    macos && weread_private.is_none_or(|v| v.trim().is_empty())
}

pub fn macos_keychain_enabled() -> bool {
    macos_keychain_enabled_for(
        std::env::var("WEREAD_PRIVATE").ok().as_deref(),
        cfg!(target_os = "macos"),
    )
}

/// Worker 可执行文件名：Windows 为 WeReadWorker.exe，macOS 为 WeReadWorker。
pub const fn worker_file_name(macos: bool) -> &'static str {
    if macos {
        "WeReadWorker"
    } else {
        "WeReadWorker.exe"
    }
}

/// Worker 所在目录。Windows 保持 WeReadWorker 子目录布局；
/// macOS 与 WeReadDesktop 同在 Contents/MacOS 下。
pub fn worker_dir_for(exe_dir: &Path, macos: bool) -> PathBuf {
    if macos {
        return exe_dir.to_path_buf();
    }
    if exe_dir
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("WeReadDesktop"))
    {
        exe_dir
            .parent()
            .map(|p| p.join("WeReadWorker"))
            .unwrap_or_else(|| exe_dir.join("WeReadWorker"))
    } else {
        exe_dir.join("WeReadWorker")
    }
}

pub fn worker_path_for(exe_dir: &Path, macos: bool) -> PathBuf {
    worker_dir_for(exe_dir, macos).join(worker_file_name(macos))
}

/// 填写绝对路径时的平台示例。
pub fn output_dir_hint(macos: bool) -> &'static str {
    if macos {
        "请填写完整路径（例如 /Users/Shared/WeReadExport）。"
    } else {
        "请填写完整路径（例如 D:\\WeReadExport）。"
    }
}

/// 从 `.app` 内可执行文件路径推出 bundle 根：
/// `.../Foo.app/Contents/MacOS/Foo` → `.../Foo.app`。
pub fn bundle_root_from_exe(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    let contents = macos_dir.parent()?;
    let bundle = contents.parent()?;
    if macos_dir.file_name().and_then(|s| s.to_str()) != Some("MacOS")
        || contents.file_name().and_then(|s| s.to_str()) != Some("Contents")
        || !bundle
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| name.ends_with(".app"))
    {
        return None;
    }
    Some(bundle.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_dir_prefers_override_then_localappdata() {
        assert_eq!(
            private_dir_from(
                Some("/custom/private"),
                Some("/appdata"),
                Some("/home/u"),
                true
            ),
            PathBuf::from("/custom/private")
        );
        assert_eq!(
            private_dir_from(Some(""), Some("/appdata"), Some("/home/u"), true),
            Path::new("/appdata").join("WeReadDesktop")
        );
    }

    #[test]
    fn private_dir_defaults_per_platform() {
        assert_eq!(
            private_dir_from(None, None, Some("/Users/u"), true),
            Path::new("/Users/u")
                .join("Library")
                .join("Application Support")
                .join("WeReadDesktop")
        );
        assert_eq!(
            private_dir_from(None, None, Some("/Users/u"), false),
            Path::new("/Users/u")
                .join("AppData")
                .join("Local")
                .join("WeReadDesktop")
        );
        assert_eq!(
            private_dir_from(Some(""), Some(""), Some(""), true),
            Path::new("Library")
                .join("Application Support")
                .join("WeReadDesktop")
        );
    }

    #[test]
    fn worker_layout_differs_between_windows_and_macos() {
        assert_eq!(worker_file_name(false), "WeReadWorker.exe");
        assert_eq!(worker_file_name(true), "WeReadWorker");
        assert_eq!(
            worker_path_for(Path::new("/opt/WeReadDesktop"), false),
            Path::new("/opt")
                .join("WeReadWorker")
                .join("WeReadWorker.exe")
        );
        assert_eq!(
            worker_path_for(Path::new("/opt/tools"), false),
            Path::new("/opt/tools")
                .join("WeReadWorker")
                .join("WeReadWorker.exe")
        );
        assert_eq!(
            worker_path_for(
                Path::new("/Applications/WeReadDesktop.app/Contents/MacOS"),
                true
            ),
            Path::new("/Applications/WeReadDesktop.app/Contents/MacOS").join("WeReadWorker")
        );
    }

    #[test]
    fn bundle_root_requires_contents_macos_inside_dot_app() {
        assert_eq!(
            bundle_root_from_exe(Path::new(
                "/Applications/WeReadDesktop.app/Contents/MacOS/WeReadDesktop"
            )),
            Some(PathBuf::from("/Applications/WeReadDesktop.app"))
        );
        assert_eq!(
            bundle_root_from_exe(Path::new("/usr/local/bin/WeReadDesktop")),
            None
        );
        assert_eq!(
            bundle_root_from_exe(Path::new(
                "/Applications/WeReadDesktop.app/Contents/bin/WeReadDesktop"
            )),
            None
        );
    }

    #[test]
    fn output_dir_hint_names_platform_example() {
        assert!(output_dir_hint(false).contains("D:\\WeReadExport"));
        assert!(output_dir_hint(true).contains("/Users/Shared/WeReadExport"));
    }

    #[test]
    fn keychain_is_disabled_for_isolated_private_dirs() {
        assert!(macos_keychain_enabled_for(None, true));
        assert!(macos_keychain_enabled_for(Some("  "), true));
        assert!(!macos_keychain_enabled_for(Some("/tmp/test"), true));
        assert!(!macos_keychain_enabled_for(None, false));
        assert!(!macos_keychain_enabled_for(Some("/tmp/test"), false));
    }
}
