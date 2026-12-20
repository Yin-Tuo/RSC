//! Shortcut settings dialog: one row per action. Click a row and press the
//! new key combination — the row shows "请按下快捷键" while waiting for the
//! next key press. Esc cancels the capture.

use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, LoadCursorW, RegisterClassW,
    SetForegroundWindow, SetWindowPos, ShowWindow, CS_HREDRAW, CS_VREDRAW, HTCAPTION, HTCLIENT,
    IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOW, WM_DESTROY, WM_KEYDOWN,
    WM_LBUTTONUP, WM_NCHITTEST, WM_SYSKEYDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

use crate::app;
use crate::config;
use crate::platform::win::{dpi_scale, hi_word, lo_word, scaled_px};
use crate::strutil::{t, Locale, S};
use crate::ui::render::{argb, Align, Canvas};

const W: i32 = 420;
const H: i32 = 330;

const BG: u32 = argb(250, 0x16, 0x18, 0x1E);
const CARD: u32 = argb(255, 0x1E, 0x21, 0x28);
const BLUE: u32 = argb(255, 0x4C, 0x8D, 0xFF);
const FG: u32 = argb(255, 0xE8, 0xEA, 0xED);
const FG_DIM: u32 = argb(255, 0x8A, 0x90, 0x9C);
const FG_FAINT: u32 = argb(255, 0x6B, 0x72, 0x80);

/// Which shortcut row is waiting for a key: 0..4, 255 = none.
static CAPTURING: AtomicU8 = AtomicU8::new(255);
static HWND_CELL: AtomicIsize = AtomicIsize::new(0);

fn window() -> Option<HWND> {
    let v = HWND_CELL.load(Ordering::Relaxed);
    (v != 0).then_some(HWND(v as *mut core::ffi::c_void))
}

/// Row order: start, pause, stop, snapshot, snip.
fn labels(locale: Locale) -> [&'static str; 5] {
    [
        t(locale, S::RemapStart),
        t(locale, S::RemapPause),
        t(locale, S::RemapStop),
        t(locale, S::ComboShot),
        t(locale, S::ComboSnip),
    ]
}

fn combos() -> [config::Combo; 5] {
    app::swap(|h| [h.prefs.rec, h.prefs.pause, h.prefs.stop, h.prefs.shot, h.prefs.snip])
        .unwrap_or([
            config::Combo::plain(config::Vk::F(9)),
            config::Combo::plain(config::Vk::F(7)),
            config::Combo::plain(config::Vk::F(10)),
            config::Combo::plain(config::Vk::F(8)),
            config::Combo { ctrl: false, shift: false, alt: true, win: false, key: config::Vk::C(b'A') },
        ])
}

pub fn open() {
    if let Some(h) = window() {
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
        repaint(h);
        return;
    }
    let locale = app::swap(|h| h.locale).unwrap_or(Locale::Zh);
    let Ok(h) = create(locale) else { return };
    HWND_CELL.store(h.0 as isize, Ordering::Relaxed);
    unsafe {
        let k = dpi_scale(h);
        let (pw, ph) = (scaled_px(W, k), scaled_px(H, k));
        let mut work = RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut _ as *mut core::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let x = work.left + (work.right - work.left - pw) / 2;
        let y = work.top + (work.bottom - work.top - ph) / 2;
        let _ = SetWindowPos(h, HWND::default(), x, y, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE);
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
    }
    repaint(h);
}

fn create(_locale: Locale) -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_),
            hInstance: HINSTANCE(hinst.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: windows::Win32::UI::WindowsAndMessaging::LoadIconW(
                HINSTANCE(hinst.0),
                windows::core::PCWSTR(1 as *const u16),
            )
            .unwrap_or_default(),
            lpszClassName: w!("rscRemap"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("rscRemap"),
            w!("RSC shortcuts"),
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

fn close(h: HWND) {
    HWND_CELL.store(0, Ordering::Relaxed);
    unsafe {
        let _ = DestroyWindow(h);
    }
}

fn rows(k: f32) -> [RECT; 5] {
    let mut out = [RECT::default(); 5];
    for (i, r) in out.iter_mut().enumerate() {
        let y = scaled_px(58 + i as i32 * 46, k);
        *r = RECT {
            left: scaled_px(18, k),
            top: y,
            right: scaled_px(W - 18, k),
            bottom: y + scaled_px(38, k),
        };
    }
    out
}

fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

unsafe extern "system" fn proc_(
    h: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONUP => {
            let k = dpi_scale(h);
            let (x, y) = (lo_word(lparam.0), hi_word(lparam.0));
            for (i, r) in rows(k).iter().enumerate() {
                if inside(r, x, y) {
                    CAPTURING.store(i as u8, Ordering::Relaxed);
                    app::remap_capture_start(i);
                    repaint(h);
                    return LRESULT(0);
                }
            }
            let (cx, cy, cx1, cy1) = (
                scaled_px(W - 44, k),
                scaled_px(10, k),
                scaled_px(W - 12, k),
                scaled_px(40, k),
            );
            if x >= cx && x < cx1 && y >= cy && y < cy1 {
                // Cancel any pending capture, then close.
                if CAPTURING.load(Ordering::Relaxed) != 255 {
                    CAPTURING.store(255, Ordering::Relaxed);
                    app::remap_capture_cancel();
                }
                close(h);
                return LRESULT(0);
            }
            LRESULT(0)
        }
        // F10 (and Alt-combinations) arrive as WM_SYSKEYDOWN, not WM_KEYDOWN:
        // without this arm F10 could never be assigned again.
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let slot = CAPTURING.load(Ordering::Relaxed);
            if slot != 255 {
                let vk = wparam.0 as u16;
                if vk == 0x1B {
                    // Esc: cancel capture and restore the old hotkeys.
                    CAPTURING.store(255, Ordering::Relaxed);
                    app::remap_capture_cancel();
                    repaint(h);
                    return LRESULT(0);
                }
                // Ignore bare modifier presses — wait for the actual key.
                if matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
                    return LRESULT(0);
                }
                if let Some(combo) = app::remap_capture_take(vk) {
                    app::remap_apply(slot as usize, combo);
                    CAPTURING.store(255, Ordering::Relaxed);
                    repaint(h);
                }
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let mut r = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(h, &mut r);
            let x = lo_word(lparam.0) - r.left;
            let y = hi_word(lparam.0) - r.top;
            let k = dpi_scale(h);
            if y < scaled_px(44, k) && x < scaled_px(W - 50, k) {
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_DESTROY => {
            HWND_CELL.store(0, Ordering::Relaxed);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wparam, lparam),
    }
}

fn repaint(h: HWND) {
    let k = dpi_scale(h);
    let s = |v: i32| -> f32 { scaled_px(v, k) as f32 };
    let Some(canvas) = Canvas::new(scaled_px(W, k), scaled_px(H, k)) else { return };
    let fw = s(W);
    let fh = s(H);
    canvas.fill_rounded(0.0, 0.0, fw, fh, s(14), BG);
    canvas.stroke_rounded(0.5, 0.5, fw - 1.0, fh - 1.0, s(14), 1.0, argb(30, 255, 255, 255));

    let locale = app::swap(|h| h.locale).unwrap_or(Locale::Zh);
    canvas.text(t(locale, S::RemapTitle), s(24), s(10), s(260), s(30), s(16), FG, false, true, Align::Left);

    // Close X
    let cx = s(W - 28);
    let cy = s(25);
    let d = s(6);
    canvas.line(cx - d, cy - d, cx + d, cy + d, 1.6 * k, FG_DIM);
    canvas.line(cx - d, cy + d, cx + d, cy - d, 1.6 * k, FG_DIM);

    let names = labels(locale);
    let combos = combos();
    let capturing = CAPTURING.load(Ordering::Relaxed);
    for (i, r) in rows(k).iter().enumerate() {
        let (x, y) = (r.left as f32, r.top as f32);
        let (rw, rh) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
        let hot = capturing == i as u8;
        canvas.fill_rounded(x, y, rw, rh, s(8), if hot { argb(255, 0x1B, 0x2A, 0x45) } else { CARD });
        if hot {
            canvas.stroke_rounded(x + 0.5, y + 0.5, rw - 1.0, rh - 1.0, s(8), 1.4, BLUE);
        }
        canvas.text(names[i], x + s(16), y, rw * 0.45, rh, s(13), FG, false, false, Align::Left);
        if hot {
            canvas.text(t(locale, S::RemapPress), x, y, rw - s(16), rh, s(13), BLUE, false, true, Align::Right);
        } else {
            canvas.text(&combos[i].to_string(), x, y, rw - s(16), rh, s(13), FG_DIM, true, false, Align::Right);
        }
    }

    canvas.text(
        t(locale, S::RemapHint),
        s(24),
        s(H - 30),
        fw - s(48),
        s(20),
        s(11),
        FG_FAINT,
        false,
        false,
        Align::Left,
    );
    canvas.present(h);
}
