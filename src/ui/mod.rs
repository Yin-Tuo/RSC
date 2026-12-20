//! The window layer of rec: every window the app owns — the capture
//! viewport, the floating toolbar, the camera bubble, the snip picker, the
//! caption editor and the export dialog — is custom-drawn over
//! `platform::gdi::Canvas` and reports user actions back into `app`.
//!
//! `facts()` snapshots the mutable host state in one borrow so the painters
//! never race the capture workers; `repaint_all()` is the single refresh
//! point the app calls after any state change.

pub mod cam;
pub mod clockwin;
pub mod controls;
pub mod export;
pub mod frame;
pub mod picker;
pub mod render;
pub mod remap;
pub mod strip;
pub mod textin;

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::HWND;

use crate::app::{self, Phase};
use crate::config::Src;
use crate::strutil::Locale;

// DPI helpers re-exported so the window modules can call ui::dpi_scale /
// ui::scaled_px without reaching into platform directly.
pub use crate::platform::win::{dpi_scale, scaled_px};

/// Everything the painters need, snapshotted in one borrow of the host.
pub struct UiFacts {
    pub phase: Phase,
    pub sound: Src,
    pub locale: Locale,
    pub elapsed: String,
    pub viewport_hwnd: HWND,
    pub toolbar_hwnd: HWND,
    pub combo_rec: String,
    pub combo_stop: String,
    pub combo_shot: String,
    pub combo_snip: String,
    pub glow: bool,
    pub keys: bool,
    /// Caption strip switched on (toolbar toggle / menu checkbox).
    pub strip: bool,
    /// The text-input box is open (the T button is active).
    pub text_active: bool,
}

/// Snapshot the host: phase, sound source, locale, elapsed time, capture
/// rectangle, both window handles, and the four shortcut combos.
pub fn facts() -> Option<UiFacts> {
    app::swap(|h| {
        let elapsed = h
            .session
            .as_ref()
            .map(|s| clock_label(s.ctx.clock.elapsed_100ns()))
            .unwrap_or_else(|| clock_label(0));
        UiFacts {
            phase: h.phase,
            sound: h.sound,
            locale: h.locale,
            elapsed,
            viewport_hwnd: h.vp,
            toolbar_hwnd: h.tb,
            combo_rec: h.prefs.rec.to_string(),
            combo_stop: h.prefs.stop.to_string(),
            combo_shot: h.prefs.shot.to_string(),
            combo_snip: h.prefs.snip.to_string(),
            glow: h.prefs.glow,
            keys: h.prefs.keys,
            strip: h.prefs.strip_enabled(),
            text_active: h.text_mode.is_some(),
        }
    })
}

/// `H:MM:SS` from a 100-ns tick count (0:00:00 when not recording).
fn clock_label(ticks: i64) -> String {
    let secs = (ticks / 100_000).max(0) as u64;
    format!(
        "{}:{:02}:{:02}",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

/// Repaint both main windows and sync the tray icon. Called by the app
/// after every state transition.
pub fn repaint_all() {
    if let Some(f) = facts() {
        frame::repaint(f.viewport_hwnd);
        controls::place(f.toolbar_hwnd, f.viewport_hwnd);
        controls::repaint_from(&f);
        controls::sync_timer(&f);
        clockwin::sync();
        crate::platform::shell::sync(
            f.toolbar_hwnd,
            f.phase == Phase::Recording,
            f.locale,
        );
    }
}

/// Hide the shared tooltip/toast (used when the windows hide).
pub fn hide_tip() {
    render::hide();
}

// The viewport's window procedure repositions the toolbar while dragging;
// it reads the handle from here instead of borrowing the host mid-message.
static TOOLBAR_CELL: AtomicIsize = AtomicIsize::new(0);

pub(crate) fn stash_toolbar(hwnd: HWND) {
    TOOLBAR_CELL.store(hwnd.0 as isize, Ordering::Relaxed);
}

pub(crate) fn toolbar_hwnd() -> Option<HWND> {
    let v = TOOLBAR_CELL.load(Ordering::Relaxed);
    (v != 0).then_some(HWND(v as *mut core::ffi::c_void))
}
