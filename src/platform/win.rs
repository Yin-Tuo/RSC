//! Window plumbing and small system helpers: DPI scaling, capture
//! exclusion, perf counters, paths, message boxes, and the shared layered
//! popup factory. No UI logic — just the Win32 calls the rest of the app
//! stands on.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicIsize, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, KillTimer, MessageBoxW,
    RegisterClassW, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_TOPMOST, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_SHOWNOACTIVATE, SW_HIDE, WDA_EXCLUDEFROMCAPTURE, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WNDCLASSW,
};

use super::gdi::{self, Align, Canvas};

/// Window procedure for a platform-created popup.
pub type PopupProc =
    unsafe extern "system" fn(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;

/// DPI scale of a window, 1.0 at 96 dpi.
pub fn dpi_scale(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

/// Scale a 96-dpi design pixel value by `k`.
pub fn scaled_px(v: i32, k: f32) -> i32 {
    (v as f32 * k).round() as i32
}

/// Keep a window out of captures and snapshots where the OS supports it
/// (Windows 10 2004+); older systems reject the flag, which is fine.
pub fn keep_out_of_capture(hwnd: HWND) -> bool {
    unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok() }
}

/// UTF-16, NUL-terminated.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn perf_freq() -> i64 {
    static CACHE: AtomicI64 = AtomicI64::new(0);
    let cached = CACHE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    let mut f = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut f);
    }
    let f = f.max(1);
    CACHE.store(f, Ordering::Relaxed);
    f
}

pub fn perf_counter() -> i64 {
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    c
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Recordings and snapshots land here, next to the executable.
pub fn videos_dir() -> PathBuf {
    exe_dir().join("video")
}

pub fn prefs_path() -> PathBuf {
    exe_dir().join("rsc.toml")
}

// ── Settings storage: Windows registry (HKCU\Software\RSC) ──────────────
// The app keeps its settings inside the registry; no external file needed.

/// Read the settings text stored in HKCU\Software\RSC (None if never saved).
pub fn prefs_read() -> Option<String> {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_VALUE_TYPE,
    };
    unsafe {
        let key = wide(r"Software\RSC");
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), 0, KEY_READ, &mut hkey).0 != 0 {
            return None;
        }
        let name = wide("settings");
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        let rc = RegQueryValueExW(
            hkey, PCWSTR(name.as_ptr()), None, Some(&mut kind), None, Some(&mut size),
        );
        if rc.0 != 0 || size < 2 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u8; size as usize + 2];
        let mut size2 = buf.len() as u32;
        let rc = RegQueryValueExW(
            hkey, PCWSTR(name.as_ptr()), None, Some(&mut kind),
            Some(buf.as_mut_ptr()), Some(&mut size2),
        );
        let _ = RegCloseKey(hkey);
        if rc.0 != 0 {
            return None;
        }
        let n = (size2 as usize / 2).saturating_sub(1);
        let units = std::slice::from_raw_parts(buf.as_ptr() as *const u16, n);
        Some(String::from_utf16_lossy(units))
    }
}

/// Write the settings text to HKCU\Software\RSC.
pub fn prefs_write(text: &str) -> bool {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    unsafe {
        let key = wide(r"Software\RSC");
        let mut hkey = HKEY::default();
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), 0, PCWSTR::null(),
            REG_OPTION_NON_VOLATILE, KEY_READ | KEY_WRITE, None, &mut hkey, None,
        );
        if rc.0 != 0 {
            return false;
        }
        let mut data: Vec<u16> = text.encode_utf16().collect();
        data.push(0);
        let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
        let name = wide("settings");
        let rc = RegSetValueExW(hkey, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(bytes));
        let _ = RegCloseKey(hkey);
        rc.0 == 0
    }
}

/// Local time as `2026-07-07_21-30-05`, suitable for file names.
pub fn stamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

fn message_box(text: &str, kind: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE) {
    let text = wide(text);
    let title = wide("RSC");
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), kind);
    }
}

pub fn warn(text: &str) {
    message_box(text, MB_OK | MB_ICONWARNING | MB_TOPMOST);
}

pub fn info(text: &str) {
    message_box(text, MB_OK | MB_ICONINFORMATION | MB_TOPMOST);
}

pub fn lo_word(l: isize) -> i32 {
    (l & 0xFFFF) as u16 as i16 as i32
}

pub fn hi_word(l: isize) -> i32 {
    ((l >> 16) & 0xFFFF) as u16 as i16 as i32
}

/// Register `class` (idempotent enough: a second registration fails, the
/// class persists) and create a layered, topmost, no-activate popup at
/// (`x`, `y`) sized `w`×`h`, wired to `proc`.
pub fn create_layered_popup(
    class: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    proc: PopupProc,
) -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class_w = wide(class);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: HINSTANCE(hinst.0),
            lpszClassName: PCWSTR(class_w.as_ptr()),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(format!(
                "RegisterClassW({class}) failed (error {})",
                GetLastError().0
            ));
        }
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            PCWSTR(class_w.as_ptr()),
            w!("RSC"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            HINSTANCE(hinst.0),
            None,
        )
        .map_err(|e| e.to_string())?;
        Ok(hwnd)
    }
}

// ── Toast ───────────────────────────────────────────────────────────────────

static TOAST_HWND: AtomicIsize = AtomicIsize::new(0);
static TOAST_OWNER: AtomicIsize = AtomicIsize::new(0);

/// Anchor windows (the toolbar) register themselves here so `toast` knows
/// where to hover; `shell::add` does it at startup.
pub fn set_toast_owner(hwnd: HWND) {
    TOAST_OWNER.store(hwnd.0 as isize, Ordering::Relaxed);
}

fn toast_owner() -> Option<HWND> {
    let v = TOAST_OWNER.load(Ordering::Relaxed);
    if v == 0 {
        None
    } else {
        Some(HWND(v as *mut core::ffi::c_void))
    }
}

const TOAST_MS: u32 = 2600;

/// A small click-through toast above the toolbar, auto-hiding after a few
/// seconds. Reused for any short confirmation the app wants to surface.
pub fn toast(text: &str) {
    show_toast(text, TOAST_MS);
}

pub fn hide_toast() {
    let v = TOAST_HWND.load(Ordering::Relaxed);
    if v != 0 {
        unsafe {
            let _ = ShowWindow(HWND(v as *mut core::ffi::c_void), SW_HIDE);
        }
    }
}

fn show_toast(text: &str, auto_hide_ms: u32) {
    let Some(owner) = toast_owner() else {
        return;
    };
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(owner, &mut wr);
    }
    let cx = (wr.left + wr.right) / 2;
    let above_y = wr.top;

    unsafe {
        let Some(hinst) = GetModuleHandleW(None).ok() else {
            return;
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(toast_proc),
            hInstance: HINSTANCE(hinst.0),
            lpszClassName: w!("RscToast"),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc); // idempotent: a repeat fails, the class persists
        let Some(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("RscToast"),
            PCWSTR::null(),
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
        .ok() else {
            return;
        };
        let previous = TOAST_HWND.swap(hwnd.0 as isize, Ordering::Relaxed);
        if previous != 0 {
            let _ = DestroyWindow(HWND(previous as *mut core::ffi::c_void));
        }

        let k = dpi_scale(hwnd);
        let s = |v: i32| scaled_px(v, k);
        let tw = Canvas::new(4, 4)
            .map(|c| c.text_width(text, s(12) as f32, false, false))
            .unwrap_or(0.0);
        let (w, h) = (tw as i32 + s(20), s(26));
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            cx - w / 2,
            above_y - h - s(8),
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );

        if let Some(canvas) = Canvas::new(w, h) {
            canvas.fill_rounded(
                0.0,
                0.0,
                w as f32,
                h as f32,
                s(6) as f32,
                gdi::argb(245, 0x1A, 0x1D, 0x23),
            );
            canvas.stroke_rounded(
                0.5,
                0.5,
                w as f32 - 1.0,
                h as f32 - 1.0,
                s(6) as f32,
                1.0,
                gdi::argb(30, 255, 255, 255),
            );
            canvas.text(
                text,
                0.0,
                0.0,
                w as f32,
                h as f32,
                s(12) as f32,
                gdi::argb(255, 0xE6, 0xEA, 0xF0),
                false,
                false,
                Align::Center,
            );
            canvas.present(hwnd);
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = KillTimer(hwnd, 1);
        SetTimer(hwnd, 1, auto_hide_ms, None);
    }
}

unsafe extern "system" fn toast_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_TIMER {
        TOAST_HWND.store(0, Ordering::Relaxed);
        let _ = KillTimer(hwnd, 1);
        let _ = ShowWindow(hwnd, SW_HIDE);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
