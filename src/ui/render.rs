//! Shared renderer glue: the `Canvas` re-export plus the one tooltip/toast
//! window ("rscHint") every floating window reuses for hover hints and
//! transient messages. Layered, topmost, click-through, never activated.

pub use crate::platform::gdi::{Align, Canvas, argb, with_alpha};

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, KillTimer, LoadCursorW, RegisterClassW, SetTimer, SetWindowPos,
    ShowWindow, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE,
    SW_SHOWNOACTIVATE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::platform::win::{dpi_scale, scaled_px};

const TIMER_AUTO_HIDE: usize = 1;

static TIP: AtomicIsize = AtomicIsize::new(0);

fn window() -> Option<HWND> {
    let cached = TIP.load(Ordering::Relaxed);
    if cached != 0 {
        return Some(HWND(cached as *mut core::ffi::c_void));
    }
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(hint_proc),
            hInstance: HINSTANCE(hinst.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("rscHint"),
            ..Default::default()
        };
        // Registering an existing class simply fails; the class persists.
        let _ = RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("rscHint"),
            w!(""),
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
        .ok()?;
        TIP.store(hwnd.0 as isize, Ordering::Relaxed);
        Some(hwnd)
    }
}

/// Show `text` centered on `cx`, its bottom edge `top_y` pixels above the
/// anchor. With `auto_hide_ms` the toast fades away on its own; tooltips pass
/// `None` and hide on the next interaction.
pub fn show(text: &str, cx: i32, top_y: i32, auto_hide_ms: Option<u32>) {
    let Some(hwnd) = window() else { return };
    let k = dpi_scale(hwnd);
    let s = |v: i32| scaled_px(v, k);

    let Some(probe) = Canvas::new(4, 4) else { return };
    let tw = probe.text_width(text, s(12) as f32, false, false);
    drop(probe);

    let (w, h) = (tw as i32 + s(20), s(26));
    let Some(canvas) = Canvas::new(w, h) else { return };
    canvas.fill_rounded(
        0.0,
        0.0,
        w as f32,
        h as f32,
        s(6) as f32,
        argb(245, 0x1A, 0x1D, 0x23),
    );
    canvas.stroke_rounded(
        0.5,
        0.5,
        w as f32 - 1.0,
        h as f32 - 1.0,
        s(6) as f32,
        1.0,
        argb(30, 255, 255, 255),
    );
    canvas.text(
        text,
        0.0,
        0.0,
        w as f32,
        h as f32,
        s(12) as f32,
        argb(255, 0xE6, 0xEA, 0xF0),
        false,
        false,
        Align::Center,
    );

    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            cx - w / 2,
            top_y - h - s(8),
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        canvas.present(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = KillTimer(hwnd, TIMER_AUTO_HIDE);
        if let Some(ms) = auto_hide_ms {
            let _ = SetTimer(hwnd, TIMER_AUTO_HIDE, ms, None);
        }
    }
}

/// Hide the toast (no-op when it was never created).
pub fn hide() {
    let cached = TIP.load(Ordering::Relaxed);
    if cached != 0 {
        unsafe {
            let _ = ShowWindow(HWND(cached as *mut core::ffi::c_void), SW_HIDE);
        }
    }
}

unsafe extern "system" fn hint_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wparam.0 == TIMER_AUTO_HIDE {
        let _ = KillTimer(hwnd, TIMER_AUTO_HIDE);
        let _ = ShowWindow(hwnd, SW_HIDE);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
