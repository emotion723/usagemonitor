#![cfg_attr(not(test), windows_subsystem = "windows")]
#![allow(unsafe_code, reason = "sets Per-Monitor V2 DPI awareness on startup")]

mod accounts;
mod app;
mod app_settings;
mod classic_render;
mod diagnose;
mod known_folders;
mod models;
mod native_interop;
mod poller;
mod providers;
mod startup;
mod theme;
mod tooltip;
mod tray;

use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn main() {
    diagnose::install_panic_hook();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--diagnose") {
        let _ = diagnose::init();
    }

    // SAFETY: called once on process startup before creating any windows.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    app::run();
}
