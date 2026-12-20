//! Thin Win32 platform layer for rec: GDI+ lifecycle, window-context
//! bookkeeping, and the shared message/hotkey constants. Everything here is
//! FFI — no business logic lives in this module tree.

pub mod dressup;
pub mod gdi;
pub mod mf;
pub mod shell;
pub mod strip;
pub mod win;

use windows::Win32::Foundation::HWND;
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    VK_F1, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::config::{self, Settings};
use crate::strutil::Locale;

/// Encoder finished the file.
pub const MSG_DONE: u32 = WM_APP + 1;
/// Snapshot saved (or failed); wparam = ok, lparam = boxed message.
pub const MSG_SHOT: u32 = WM_APP + 2;
/// Tray icon callback.
pub const MSG_TRAY: u32 = WM_APP + 3;
/// Encoder progress (percentage in wparam).
pub const MSG_PROG: u32 = WM_APP + 4;
/// Export/convert finished.
pub const MSG_XPORT: u32 = WM_APP + 5;

/// Hotkey ids passed to RegisterHotKey.
pub const HK_REC: i32 = 1;
pub const HK_STOP: i32 = 2;
pub const HK_SHOT: i32 = 3;
pub const HK_SNIP: i32 = 4;
pub const HK_PAUSE: i32 = 5;

/// Bring GDI+ up for the process (idempotent).
pub fn init_gdiplus() {
    gdi::init();
}

/// Tear GDI+ down (process exit path).
pub fn shutdown_gdiplus() {
    gdi::shutdown();
}

/// System UI language mapped onto the shipped locales.
pub fn system_locale() -> Locale {
    let id = unsafe { GetUserDefaultUILanguage() };
    if id & 0x3FF == 0x04 {
        Locale::Zh
    } else {
        Locale::En
    }
}

/// (modifiers, vk) for a settings combo.
fn combo_to_vk(combo: &config::Combo) -> (HOT_KEY_MODIFIERS, u32) {
    let mut mods = MOD_NOREPEAT;
    if combo.ctrl {
        mods |= MOD_CONTROL;
    }
    if combo.shift {
        mods |= MOD_SHIFT;
    }
    if combo.alt {
        mods |= MOD_ALT;
    }
    if combo.win {
        mods |= MOD_WIN;
    }
    let vk = match combo.key {
        config::Vk::F(n) => VK_F1.0 as u32 + (n as u32 - 1),
        config::Vk::C(c) => c as u32, // ASCII uppercase letters/digits equal their VK codes
        config::Vk::PrintScreen => VK_SNAPSHOT.0 as u32,
    };
    (mods, vk)
}

/// Register the global hotkeys on `bar`; returns the combos that lost
/// the race to another program.
pub fn register_hotkeys(bar: HWND, prefs: &Settings) -> Vec<String> {
    let mut failed = Vec::new();
    for (id, combo) in [
        (HK_REC, prefs.rec),
        (HK_PAUSE, prefs.pause),
        (HK_STOP, prefs.stop),
        (HK_SHOT, prefs.shot),
        (HK_SNIP, prefs.snip),
    ] {
        let (mods, vk) = combo_to_vk(&combo);
        if unsafe { RegisterHotKey(bar, id, mods, vk) }.is_err() {
            failed.push(combo.to_string());
        }
    }
    failed
}

/// Release all hotkey registrations (used while the shortcut dialog waits
/// for a new key press, so the old combo is not swallowed by RegisterHotKey).
pub fn unregister_hotkeys(bar: HWND) {
    for id in [HK_REC, HK_PAUSE, HK_STOP, HK_SHOT, HK_SNIP] {
        unsafe {
            let _ = UnregisterHotKey(bar, id);
        }
    }
}

/// Re-register all hotkeys after the user edited them: release the old
/// registrations first, then bind the current combos.
pub fn reregister_hotkeys(bar: HWND, prefs: &Settings) -> Vec<String> {
    unregister_hotkeys(bar);
    register_hotkeys(bar, prefs)
}

/// Window handles and paths the rest of the app borrows. Created once on
/// the UI thread before the message loop starts; hwnd slots are filled in
/// as the two windows come up.
pub struct WinCtx {
    pub viewport: HWND,
    pub toolbar: HWND,
    /// Settings file path.
    pub cfg: std::path::PathBuf,
    /// Recordings and snapshots output directory.
    pub videos: std::path::PathBuf,
}

impl WinCtx {
    pub fn new() -> WinCtx {
        WinCtx {
            viewport: HWND::default(),
            toolbar: HWND::default(),
            cfg: win::prefs_path(),
            videos: win::videos_dir(),
        }
    }
}
