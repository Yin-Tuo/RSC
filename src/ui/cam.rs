//! The webcam picture-in-picture window: a layered, always-on-top, draggable
//! overlay that paints the live camera feed as a circle or rounded square.
//! Unlike the viewport and toolbar it is NOT excluded from capture, so it
//! shows up in recordings and snapshots when placed inside the capture region.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;

use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, KillTimer, LoadCursorW,
    RegisterClassW, SetTimer, SetWindowPos, ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW,
    HTBOTTOMRIGHT, HTCAPTION, HTTRANSPARENT, IDC_ARROW, MINMAXINFO, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, WM_DESTROY, WM_GETMINMAXINFO, WM_MOUSEWHEEL,
    WM_MOVING, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_SIZING, WM_TIMER, WM_WINDOWPOSCHANGED,
    WINDOWPOS, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use crate::media::camera::{Cam, CamFrame};
use crate::platform::win::{dpi_scale, scaled_px};
use crate::ui::render::{argb, Canvas};

const TIMER_TICK: usize = 1;
const MIN: i32 = 120;
const MAX: i32 = 520;

static HWND_CELL: AtomicIsize = AtomicIsize::new(0);
static ROUND: AtomicBool = AtomicBool::new(true);
/// The viewport whose capture rectangle defines the recording frame.
static VP_HWND: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static CAM: RefCell<Option<Arc<Cam>>> = const { RefCell::new(None) };
}

fn hwnd() -> Option<HWND> {
    let v = HWND_CELL.load(Ordering::Relaxed);
    (v != 0).then_some(HWND(v as *mut core::ffi::c_void))
}

pub fn is_open() -> bool {
    hwnd().is_some()
}

pub fn is_round() -> bool {
    ROUND.load(Ordering::Relaxed)
}

/// Current window rectangle (x, y, w, h) for persisting to prefs.
pub fn rect() -> Option<(i32, i32, i32, i32)> {
    let h = hwnd()?;
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
}

/// The recording frame: the viewport's capture rectangle in screen pixels.
fn frame_rect() -> Option<RECT> {
    let v = VP_HWND.load(Ordering::Relaxed);
    if v == 0 {
        return None;
    }
    let vp = HWND(v as *mut core::ffi::c_void);
    let (x, y, w, h) = crate::ui::frame::grab_rect(vp);
    if w <= 0 || h <= 0 {
        return None;
    }
    Some(RECT { left: x, top: y, right: x + w, bottom: y + h })
}

/// Pull `r` back inside the recording frame. The window stays square; it is
/// only shrunk when it is larger than the frame itself.
fn clamp_rect_to_frame(r: &mut RECT) {
    let Some(f) = frame_rect() else { return };
    let fw = (f.right - f.left).max(1);
    let fh = (f.bottom - f.top).max(1);
    let w = (r.right - r.left).max(1);
    let h = (r.bottom - r.top).max(1);
    let d = w.min(h).min(fw).min(fh).max(1);
    let x = r.left.clamp(f.left, f.right - d);
    let y = r.top.clamp(f.top, f.bottom - d);
    r.left = x;
    r.top = y;
    r.right = x + d;
    r.bottom = y + d;
}

/// Re-fit the camera after the recording frame moved or resized, so it can
/// never be left outside the frame.
pub fn refit() {
    let Some(h) = hwnd() else { return };
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    let (l, t, rr, b) = (r.left, r.top, r.right, r.bottom);
    clamp_rect_to_frame(&mut r);
    if r.left != l || r.top != t || r.right != rr || r.bottom != b {
        unsafe {
            let _ = SetWindowPos(
                h,
                HWND::default(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// Show the PIP window bound to `cam`, docked at the bottom-right corner of
/// the recording frame. `size` is the remembered bubble diameter, if any.
pub fn open(cam: Arc<Cam>, round: bool, size: Option<i32>) {
    ROUND.store(round, Ordering::Relaxed);
    CAM.with(|c| *c.borrow_mut() = Some(cam));

    if let Some(h) = hwnd() {
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        refit();
        repaint(h);
        return;
    }
    if let Some(vp) = crate::app::swap(|h| h.vp) {
        VP_HWND.store(vp.0 as isize, Ordering::Relaxed);
    }
    let Ok(h) = create() else { return };
    HWND_CELL.store(h.0 as isize, Ordering::Relaxed);

    let k = dpi_scale(h);
    let (fx, fy, fw, fh) = match frame_rect() {
        Some(f) => (f.left, f.top, f.right - f.left, f.bottom - f.top),
        None => default_work_area(),
    };
    let want = size.filter(|&v| v > 0).unwrap_or_else(|| (fh / 3).clamp(120, 240));
    let margin = scaled_px(20, k);
    // Never bigger than the frame.
    let room = fw.min(fh).max(1);
    let d = want.min(room).clamp(1, scaled_px(MAX, k));
    let mut r = RECT {
        left: fx + fw - d - margin,
        top: fy + fh - d - margin,
        right: fx + fw - margin,
        bottom: fy + fh - margin,
    };
    clamp_rect_to_frame(&mut r);
    let (x, y, w, hh) = (r.left, r.top, r.right - r.left, r.bottom - r.top);
    unsafe {
        let _ = SetWindowPos(h, HWND::default(), x, y, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let _ = SetTimer(h, TIMER_TICK, 33, None);
    }
    repaint(h);
}

/// Hide the window (e.g. when the app minimizes to the tray). The camera
/// thread keeps running; `show` brings the bubble back.
pub fn hide() {
    if let Some(h) = hwnd() {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// Show the window again after `hide`.
pub fn show() {
    if let Some(h) = hwnd() {
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        repaint(h);
    }
}

/// Hide and destroy the window. The caller stops the camera thread.
pub fn close() {
    if let Some(h) = hwnd() {
        unsafe {
            let _ = KillTimer(h, TIMER_TICK);
            let _ = DestroyWindow(h);
        }
    }
    HWND_CELL.store(0, Ordering::Relaxed);
    CAM.with(|c| *c.borrow_mut() = None);
}

/// Fallback when there is no viewport: bottom-right of the primary work area.
fn default_work_area() -> (i32, i32, i32, i32) {
    let d = 220;
    let margin = 40;
    let mut work = RECT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut _ as *mut core::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    (work.right - d - margin, work.bottom - d - margin, d, d)
}

fn create() -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(cam_proc),
            hInstance: HINSTANCE(hinst.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("rscCam"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("rscCam"),
            w!("RSC camera"),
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

/// Paint the camera feed as a circle (or rounded square) with a ring.
pub fn repaint(h: HWND) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    let (w, ht) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || ht <= 0 {
        return;
    }
    let Some(c) = Canvas::new(w, ht) else { return };
    let round = ROUND.load(Ordering::Relaxed);
    let radius = if round {
        (w.min(ht) as f32) / 2.0
    } else {
        (w.min(ht) as f32 * 0.12).max(8.0)
    };
    let inset = 2.0;
    let (fw, fh) = (w as f32 - inset * 2.0, ht as f32 - inset * 2.0);

    let drew = CAM.with(|cell| {
        let cell = cell.borrow();
        let Some(cam) = cell.as_ref() else { return false };
        cam.with_frame(|f: &CamFrame| {
            c.draw_image(&f.bgra, f.w as i32, f.h as i32, inset, inset, fw, fh, radius - inset)
        })
        .is_some()
    });

    if !drew {
        // placeholder while the first frame is still arriving
        c.fill_rounded(inset, inset, fw, fh, radius - inset, argb(235, 0x1A, 0x1D, 0x23));
    }
    // subtle ring
    c.stroke_rounded(inset, inset, fw, fh, radius - inset, 2.0, argb(230, 0xF2, 0xF4, 0xF8));
    c.stroke_rounded(inset - 1.0, inset - 1.0, fw + 2.0, fh + 2.0, radius, 1.0, argb(90, 0, 0, 0));

    c.present(h);
}

unsafe extern "system" fn cam_proc(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            let (sx, sy) = (
                crate::platform::win::lo_word(lparam.0),
                crate::platform::win::hi_word(lparam.0),
            );
            let (px, py) = (sx - r.left, sy - r.top);
            let (w, ht) = (r.right - r.left, r.bottom - r.top);
            let k = dpi_scale(h);
            let grip = scaled_px(20, k);
            // bottom-right grip resizes; the rest of the disc drags
            if px >= w - grip && py >= ht - grip {
                return LRESULT(HTBOTTOMRIGHT as isize);
            }
            let round = ROUND.load(Ordering::Relaxed);
            if round {
                // only the disc is draggable; corners fall through
                let (cx, cy, rr) = (w as f32 / 2.0, ht as f32 / 2.0, (w.min(ht) as f32) / 2.0);
                let dist = ((px as f32 - cx).powi(2) + (py as f32 - cy).powi(2)).sqrt();
                if dist > rr {
                    return LRESULT(HTTRANSPARENT as isize);
                }
            }
            LRESULT(HTCAPTION as isize)
        }
        // Dragging by the caption must not take the bubble outside the frame.
        WM_MOVING => {
            let r = &mut *(lparam.0 as *mut RECT);
            clamp_rect_to_frame(r);
            LRESULT(1)
        }
        // Corner resize: keep it square and inside the frame as well.
        WM_SIZING => {
            let r = &mut *(lparam.0 as *mut RECT);
            let k = dpi_scale(h);
            let mut d = (r.right - r.left).clamp(scaled_px(MIN, k), scaled_px(MAX, k));
            if let Some(f) = frame_rect() {
                let room = (f.right - r.left).min(f.bottom - r.top).max(1);
                d = d.min(room);
            }
            r.right = r.left + d;
            r.bottom = r.top + d;
            LRESULT(1)
        }
        WM_GETMINMAXINFO => {
            let info = lparam.0 as *mut MINMAXINFO;
            let k = dpi_scale(h);
            (*info).ptMinTrackSize.x = scaled_px(MIN, k);
            (*info).ptMinTrackSize.y = scaled_px(MIN, k);
            (*info).ptMaxTrackSize.x = scaled_px(MAX, k);
            (*info).ptMaxTrackSize.y = scaled_px(MAX, k);
            LRESULT(0)
        }
        WM_WINDOWPOSCHANGED => {
            // keep it square: match height to width on resize
            let wp = &*(lparam.0 as *const WINDOWPOS);
            if wp.cx != wp.cy && wp.cx > 0 {
                let d = wp.cx;
                let _ = SetWindowPos(h, HWND::default(), 0, 0, d, d, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            repaint(h);
            LRESULT(0)
        }
        WM_NCLBUTTONDBLCLK => {
            // The disc/body hit-tests as HTCAPTION so it stays draggable, which
            // means a double-click arrives here as a *non-client* message, not
            // WM_LBUTTONDBLCLK. Toggle circle/square and swallow it so the
            // default caption action (maximize) never runs.
            let c = !ROUND.load(Ordering::Relaxed);
            ROUND.store(c, Ordering::Relaxed);
            repaint(h);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // Scroll to zoom: grow / shrink around the centre, kept square and
            // clamped to the same min/max as a corner drag-resize.
            let delta = crate::platform::win::hi_word(wparam.0 as isize);
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            let k = dpi_scale(h);
            let d = r.right - r.left;
            let mut nd = (d + scaled_px(20, k) * delta / 120)
                .clamp(scaled_px(MIN, k), scaled_px(MAX, k));
            if let Some(f) = frame_rect() {
                nd = nd.min(f.right - f.left).min(f.bottom - f.top).max(1);
            }
            if nd != d {
                let cx = (r.left + r.right) / 2;
                let cy = (r.top + r.bottom) / 2;
                let mut nr = RECT {
                    left: cx - nd / 2,
                    top: cy - nd / 2,
                    right: cx - nd / 2 + nd,
                    bottom: cy - nd / 2 + nd,
                };
                clamp_rect_to_frame(&mut nr);
                let _ = SetWindowPos(
                    h,
                    HWND::default(),
                    nr.left,
                    nr.top,
                    nr.right - nr.left,
                    nr.bottom - nr.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                repaint(h);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TICK {
                repaint(h);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            HWND_CELL.store(0, Ordering::Relaxed);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wparam, lparam),
    }
}
