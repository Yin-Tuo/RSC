//! The recording clock chip: a small layered, always-on-top window showing the
//! elapsed time at the top-right corner of the recording frame.
//!
//! It is deliberately a separate window from the frame: ticking the clock only
//! repaints this small window. The big frame window (excluded from capture) is
//! not repainted while a recording is running.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetWindowRect, LoadCursorW, RegisterClassW, SetWindowPos,
    ShowWindow, CS_HREDRAW, CS_VREDRAW, HTTRANSPARENT, IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_HIDE, SW_SHOWNOACTIVATE, WM_DESTROY, WM_NCHITTEST, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::app::Phase;
use crate::platform::win::{dpi_scale, keep_out_of_capture, scaled_px};
use crate::ui::render::{argb, Align, Canvas};

static HWND_CELL: AtomicIsize = AtomicIsize::new(0);
static SHOWN: AtomicBool = AtomicBool::new(true);

fn hwnd() -> Option<HWND> {
    let v = HWND_CELL.load(Ordering::Relaxed);
    (v != 0).then_some(HWND(v as *mut core::ffi::c_void))
}

/// Create the chip if needed, keep it at the frame's top-right corner and
/// repaint it with the current clock. Called whenever app state changes and
/// when the frame moves or resizes.
pub fn sync() {
    let Some(f) = crate::ui::facts() else { return };
    let target = crate::ui::frame::clock_rect(f.viewport_hwnd);
    let h = match hwnd() {
        Some(h) => h,
        None => {
            let Ok(h) = create() else { return };
            HWND_CELL.store(h.0 as isize, Ordering::Relaxed);
            let _ = keep_out_of_capture(h);
            h
        }
    };
    unsafe {
        let _ = SetWindowPos(
            h,
            HWND::default(),
            target.left,
            target.top,
            target.right - target.left,
            target.bottom - target.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if SHOWN.load(Ordering::Relaxed) {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }
    }
    repaint(h);
}

/// Called from the recording timer: refresh the elapsed time.
pub fn tick() {
    if let Some(h) = hwnd() {
        repaint(h);
    }
}

/// Hide / show along with the rest of the app's windows (tray minimize).
pub fn set_visible(v: bool) {
    SHOWN.store(v, Ordering::Relaxed);
    if let Some(h) = hwnd() {
        unsafe {
            let _ = ShowWindow(h, if v { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }
}

fn create() -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_),
            hInstance: HINSTANCE(hinst.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("rscClock"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_LAYERED
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_TRANSPARENT,
            w!("rscClock"),
            w!("RSC clock"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            HINSTANCE(hinst.0),
            None,
        )
        .map_err(|e| e.to_string())
    }
}

fn repaint(h: HWND) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    let (w, hh) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || hh <= 0 {
        return;
    }
    let Some(c) = Canvas::new(w, hh) else { return };
    let k = dpi_scale(h);
    let s = |v: i32| scaled_px(v, k) as f32;
    let phase = crate::app::phase();
    let elapsed = crate::ui::facts()
        .map(|f| f.elapsed)
        .unwrap_or_else(|| "0:00:00".to_string());
    let (dot, ink) = match phase {
        Phase::Recording => (Some(argb(255, 0xE5, 0x48, 0x4D)), argb(255, 0xF2, 0xF4, 0xF8)),
        Phase::Paused => (Some(argb(255, 0xE0, 0xA3, 0x3C)), argb(255, 0xF2, 0xF4, 0xF8)),
        _ => (None, argb(255, 0x9A, 0xA4, 0xB4)),
    };
    c.fill_rounded(0.0, 0.0, w as f32, hh as f32, s(6), argb(235, 0x15, 0x17, 0x1C));
    let (tx, tw) = if let Some(d) = dot {
        c.fill_circle(s(14), hh as f32 / 2.0, s(4), d);
        (s(24), w as f32 - s(24) - s(6))
    } else {
        (s(6), w as f32 - s(12))
    };
    c.text(&elapsed, tx, 0.0, tw, hh as f32, s(13), ink, true, false, Align::Left);
    c.present(h);
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Let mouse input fall through to the frame window below; its probe
        // still treats the chip area as the frame's drag handle.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_DESTROY => {
            HWND_CELL.store(0, Ordering::Relaxed);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wparam, lparam),
    }
}
