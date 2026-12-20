#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod config;
mod keys;
mod strutil;

#[cfg(windows)]
mod media;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() {
    // Declare DPI awareness BEFORE any window is created: without this the
    // process runs virtualized (96-DPI coordinate space) while real windows
    // live in physical pixels — the frame never aligns with them.
    unsafe {
        #[link(name = "user32")]
        extern "system" {
            fn SetProcessDPIAware() -> i32;
        }
        // System-wide DPI awareness: coordinates become physical pixels,
        // matching real windows on the desktop.
        let _ = SetProcessDPIAware();
    };
    platform::init_gdiplus();
    let win = platform::WinCtx::new();
    app::run(win);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("rsc: Windows only");
    std::process::exit(1);
}
