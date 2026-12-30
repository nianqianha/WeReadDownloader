#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args_os().nth(1).is_some_and(|v| v == "--version") {
        println!(concat!("WeReadDesktop@", env!("CARGO_PKG_VERSION"), ";"));
        return;
    }
    if !weread_desktop_lib::core::claim_single_instance(
        weread_desktop_lib::core::SINGLE_INSTANCE_KEY,
        weread_desktop_lib::core::APP_TITLE,
    ) {
        return;
    }
    if let Err(err) = weread_desktop_lib::app::run() {
        eprintln!("WeReadDesktop failed to start: {err}");
        std::process::exit(1);
    }
}
