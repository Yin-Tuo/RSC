//! The capture viewport: a hollow, layered, always-on-top window. Only the
//! border, the resize grips and the clock chip carry opaque pixels, so clicks
//! inside the region fall straight through to whatever is being recorded.
//!
//! Hit-testing rides on WM_NCHITTEST (HTTRANSPARENT inside, HTCAPTION on the
//! frame), but the drag itself is ours: the native SC_MOVE / SC_SIZE loops
//! refuse to take a window's top edge above the top of the screen, which
//! would leave the topmost strip of the desktop permanently unrecordable —
//! the capture rectangle sits `INSET_TOP` below the window top. Tracking the
//! mouse ourselves lets the frame hang above the screen edge so the capture
//! rectangle reaches the very first row of pixels.

use std::sync::atomic::{AtomicI32, AtomicIsize, AtomicU8, AtomicU32, Ordering};
use std::sync::Arc;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetCursorPos, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowRect, IsWindow, KillTimer, LoadCursorW, LoadIconW, RegisterClassW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, HTTRANSPARENT, IDC_ARROW, MINMAXINFO, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
    SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SWP_NOACTIVATE, SWP_NOZORDER,
    SW_SHOWNOACTIVATE,
    WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_GETMINMAXINFO, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_TIMER, WM_WINDOWPOSCHANGED, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::app::Phase;
use crate::config::Settings;
use crate::media::capture::Ctx;
use crate::platform::win::{dpi_scale, scaled_px};
use crate::ui::{self, render::{argb, Align, Canvas}};

const TIMER_FLASH: usize = 1;
const TIMER_SETTLE: usize = 2;

// Margins around the capture rectangle (base 96 dpi): room for the border,
// the grips, and the size chip above the top-left corner.
const INSET_SIDE: i32 = 14;
const INSET_TOP: i32 = 44;

static FLASH: AtomicU8 = AtomicU8::new(0);
static LAST_W: AtomicI32 = AtomicI32::new(0);
static LAST_H: AtomicI32 = AtomicI32::new(0);
static LAST_PAINT_QPC: AtomicIsize = AtomicIsize::new(0);

// Live drag state: which edge (or the body) was grabbed, the cursor position
// at grab time, and the window rectangle it started from.
static DRAG_MODE: AtomicU32 = AtomicU32::new(0);
static GRAB: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
static START: [AtomicI32; 4] =
    [AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];

// Window tracking: when snap is clicked, store the target HWND and poll its
// position every 500ms so the capture rectangle follows the window even if
// it is moved or resized.
static TRACK_HWND: AtomicIsize = AtomicIsize::new(0);
// Saved capture rectangle before snapping (for restore on interrupt).
static SNAP_RESTORE: AtomicI32 = AtomicI32::new(0);
static SNAP_RESTORE_Y: AtomicI32 = AtomicI32::new(0);
static SNAP_RESTORE_W: AtomicI32 = AtomicI32::new(0);
static SNAP_RESTORE_H: AtomicI32 = AtomicI32::new(0);
const TIMER_TRACK: usize = 3;

/// Begin tracking a target window: store its HWND and poll every 100ms so
/// the capture rectangle follows the window even if it is moved or resized.
pub fn start_tracking(hwnd: HWND, target: HWND) {
    TRACK_HWND.store(target.0 as isize, Ordering::Relaxed);
    // Tell the capture thread to use PrintWindow for this target.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr != 0 {
        let ctx = unsafe { &*(ptr as *const Ctx) };
        ctx.use_printwindow.store(true, Ordering::Relaxed);
        ctx.track_hwnd.store(target.0 as isize, Ordering::Relaxed);
    }
    unsafe {
        SetTimer(hwnd, TIMER_TRACK, 500, None); // 0.5s dynamic read
    }
}

/// Stop tracking: clear the target and kill the timer.
pub fn stop_tracking(hwnd: HWND) {
    TRACK_HWND.store(0, Ordering::Relaxed);
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr != 0 {
        let ctx = unsafe { &*(ptr as *const Ctx) };
        ctx.use_printwindow.store(false, Ordering::Relaxed);
        ctx.track_hwnd.store(0, Ordering::Relaxed);
    }
    unsafe {
        let _ = KillTimer(hwnd, TIMER_TRACK);
    }
}

/// Whether tracking is active.
pub fn is_tracking() -> bool {
    TRACK_HWND.load(Ordering::Relaxed) != 0
}

/// Move the viewport onto the tracked window's current rectangle right now.
/// Returns false when there is no tracked window (any more).
pub fn follow_target(hwnd: HWND) -> bool {
    let target = TRACK_HWND.load(Ordering::Relaxed);
    if target == 0 {
        return false;
    }
    let th = HWND(target as *mut core::ffi::c_void);
    if !unsafe { IsWindow(th).as_bool() } {
        return false;
    }
    // Read the target window's real rectangle (title bar + borders, no DWM
    // shadow padding). Anchor the frame's top-left to the window's top-left;
    // derive the other vertices from the window's width and height.
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(th, &mut r);
    };
    let l = r.left;
    let t = r.top;
    let w = (r.right - r.left).max(64);
    let h = (r.bottom - r.top).max(64);
    lock_rect(hwnd, l, t, w, h);
    // Update the capture position so a recording follows.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr != 0 {
        let ctx = unsafe { &*(ptr as *const Ctx) };
        ctx.x.store(l, Ordering::Relaxed);
        ctx.y.store(t, Ordering::Relaxed);
        ctx.w.store(w, Ordering::Relaxed);
        ctx.h.store(h, Ordering::Relaxed);
    }
    repaint(hwnd);
    true
}

/// HWND of the window currently snapped to, or 0 when not tracking.
pub fn tracked_hwnd() -> isize {
    TRACK_HWND.load(Ordering::Relaxed)
}

/// Save the current capture rectangle for later restore.
pub fn save_snap_restore(hwnd: HWND) {
    let (x, y, w, h) = grab_rect(hwnd);
    SNAP_RESTORE.store(x, Ordering::Relaxed);
    SNAP_RESTORE_Y.store(y, Ordering::Relaxed);
    SNAP_RESTORE_W.store(w, Ordering::Relaxed);
    SNAP_RESTORE_H.store(h, Ordering::Relaxed);
}

/// Restore the saved capture rectangle and stop tracking.
pub fn restore_snap(hwnd: HWND) {
    let x = SNAP_RESTORE.load(Ordering::Relaxed);
    let y = SNAP_RESTORE_Y.load(Ordering::Relaxed);
    let w = SNAP_RESTORE_W.load(Ordering::Relaxed);
    let h = SNAP_RESTORE_H.load(Ordering::Relaxed);
    stop_tracking(hwnd);
    lock_rect(hwnd, x, y, w, h);
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr != 0 {
            let ctx = &*(ptr as *const Ctx);
            ctx.x.store(x, Ordering::Relaxed);
            ctx.y.store(y, Ordering::Relaxed);
            ctx.w.store(w, Ordering::Relaxed);
            ctx.h.store(h, Ordering::Relaxed);
        }
    }
    repaint(hwnd);
}

fn insets(hwnd: HWND) -> (i32, i32, i32, i32) {
    let k = dpi_scale(hwnd);
    (
        scaled_px(INSET_SIDE, k),
        scaled_px(INSET_TOP, k),
        scaled_px(INSET_SIDE, k),
        scaled_px(INSET_SIDE, k),
    )
}

/// Default size of the capture region on launch: 1144×733. The capture
/// rectangle is centred on the primary screen by `create`.
const START_W: i32 = 1144;
const START_H: i32 = 733;

/// Create the viewport: layered, topmost, non-activating popup. The initial
/// rectangle is the saved one, else the 1144×733 start-up region centred on
/// the primary screen (shrunk to fit small screens).
pub fn create(prefs: &Settings) -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(viewport_proc),
            hInstance: HINSTANCE(hinst.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(HINSTANCE(hinst.0), PCWSTR(1 as *const u16)).unwrap_or_default(),
            lpszClassName: w!("rscViewport"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err("RegisterClassW(rscViewport) failed".into());
        }

        let (x, y, w, h) = prefs.frame.unwrap_or_else(|| {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let w = START_W.min((sw - 40).max(320));
            let h = START_H.min((sh - 80).max(200));
            // Centre the capture rectangle on the primary screen centre.
            ((sw - w + 1) / 2, (sh - h + 1) / 2, w, h)
        });

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("rscViewport"),
            w!("RSC"),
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
        .map_err(|e| e.to_string())?;

        lock_rect(hwnd, x, y, w.max(64), h.max(64));
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Ok(hwnd)
    }
}

/// The capture rectangle (x, y, w, h) in screen pixels: window rect shrunk by
/// the border insets.
pub fn grab_rect(hwnd: HWND) -> (i32, i32, i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    let (l, t, rr, b) = insets(hwnd);
    (
        r.left + l,
        r.top + t,
        (r.right - r.left - l - rr).max(0),
        (r.bottom - r.top - t - b).max(0),
    )
}

/// Place the window so its capture rectangle is exactly (x, y, w, h).
pub fn lock_rect(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    let (l, t, r, b) = insets(hwnd);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            x - l,
            y - t,
            w + l + r,
            h + t + b,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Attach or detach the live session; the viewport writes its position into
/// the shared atomics whenever it moves so a recording follows the drag.
pub fn attach(hwnd: HWND, session: Option<Arc<Ctx>>) {
    unsafe {
        let new = session.map(|s| Arc::into_raw(s) as isize).unwrap_or(0);
        let old = SetWindowLongPtrW(hwnd, GWLP_USERDATA, new);
        if old != 0 {
            drop(Arc::from_raw(old as *const Ctx));
        }
    }
}

/// White flash over the capture region, for snapshots.
pub fn blink(hwnd: HWND) {
    FLASH.store(150, Ordering::Relaxed);
    repaint(hwnd);
    unsafe {
        let _ = SetTimer(hwnd, TIMER_FLASH, 30, None);
    }
}

fn phase_color(phase: Phase) -> u32 {
    match phase {
        Phase::Idle => argb(255, 0x4C, 0x8D, 0xFF),
        Phase::Recording => argb(255, 0xE5, 0x48, 0x4D),
        Phase::Paused => argb(255, 0xE8, 0xA3, 0x3D),
        Phase::Saving => argb(255, 0x8A, 0x8F, 0x98),
    }
}

/// Eight grip centers on the border line of `rect` (local coords).
fn grip_centers(l: i32, t: i32, w: i32, h: i32) -> [(i32, i32); 8] {
    let (cx, cy) = (l + w / 2, t + h / 2);
    let (r, b) = (l + w, t + h);
    [
        (l, t),
        (cx, t),
        (r, t),
        (l, cy),
        (r, cy),
        (l, b),
        (cx, b),
        (r, b),
    ]
}

const GRIP_HITS: [u32; 8] = [
    HTTOPLEFT, HTTOP, HTTOPRIGHT,
    HTLEFT, HTRIGHT,
    HTBOTTOMLEFT, HTBOTTOM, HTBOTTOMRIGHT,
];

/// Repaint the frame: grab band, border, grips, size chip, flash.
pub fn repaint(hwnd: HWND) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        return;
    }
    let Some(canvas) = Canvas::new(w, h) else { return };
    let k = dpi_scale(hwnd);
    let s = |v: i32| scaled_px(v, k) as f32;
    let (ml, mt, mr, mb) = insets(hwnd);
    let (rw, rh) = ((w - ml - mr) as f32, (h - mt - mb) as f32);
    let (rx, ry) = (ml as f32, mt as f32);

    let phase = crate::app::phase();
    let color = phase_color(phase);

    // Near-invisible grab ring filling the margin around the capture region.
    // Layered windows hit-test by pixel alpha (fully transparent pixels are
    // click-through), so these faint pixels let the whole border area be
    // grabbed to move the frame — not just the 2px line. They sit outside
    // the capture rectangle, so they never appear in recordings.
    let grab_fill = argb(6, 0x8A, 0x93, 0xA6);
    canvas.fill_rect(0.0, 0.0, rx, h as f32, grab_fill);
    canvas.fill_rect(rx + rw, 0.0, w as f32 - (rx + rw), h as f32, grab_fill);
    canvas.fill_rect(rx, 0.0, rw, ry, grab_fill);
    canvas.fill_rect(rx, ry + rh, rw, h as f32 - (ry + rh), grab_fill);

    // Border drawn just outside the capture rectangle so it never appears in
    // the output.
    let bw = s(2).max(2.0);
    canvas.stroke_rounded(
        rx - bw, ry - bw, rw + bw * 2.0, rh + bw * 2.0,
        s(7), bw, color,
    );

    // A whisper of contrast against light backgrounds.
    canvas.stroke_rounded(
        rx - bw * 2.0, ry - bw * 2.0, rw + bw * 4.0, rh + bw * 4.0,
        s(8), 1.0, argb(70, 0, 0, 0),
    );

    if phase == Phase::Idle {
        let gs = s(4);
        for (gx, gy) in grip_centers(ml, mt, w - ml - mr, h - mt - mb) {
            canvas.fill_rounded(
                gx as f32 - gs - 1.0, gy as f32 - gs - 1.0,
                (gs + 1.0) * 2.0, (gs + 1.0) * 2.0, s(2) + 1.0,
                argb(140, 0, 0, 0),
            );
            canvas.fill_rounded(
                gx as f32 - gs, gy as f32 - gs,
                gs * 2.0, gs * 2.0, s(2),
                argb(255, 0xF2, 0xF4, 0xF8),
            );
        }
    }

    // Snapshot blink.
    let f = FLASH.load(Ordering::Relaxed);
    if f > 0 {
        canvas.fill_rounded(rx, ry, rw, rh, s(4), argb(f, 255, 255, 255));
    }

    canvas.present(hwnd);
}

fn probe(hwnd: HWND, sx: i32, sy: i32) -> u32 {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    let (px, py) = (sx - r.left, sy - r.top);
    let (ml, mt, mr, mb) = insets(hwnd);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let (rl, rt, rw, rh) = (ml, mt, w - ml - mr, h - mt - mb);
    let k = dpi_scale(hwnd);

    // Resize grips take priority, but only while idle.
    if crate::app::phase() == Phase::Idle {
        let grab = scaled_px(9, k);
        for (i, (gx, gy)) in grip_centers(rl, rt, rw, rh).iter().enumerate() {
            if (px - gx).abs() <= grab && (py - gy).abs() <= grab {
                return GRIP_HITS[i];
            }
        }

        // The whole border is a resize handle: anywhere along an edge (not
        // just the 8 grip dots) grabs that edge, corners included.
        let band = scaled_px(8, k).max(4);
        let on_l = px >= rl - band && px < rl + 1;
        let on_r = px > rl + rw - 1 && px <= rl + rw + band;
        let on_t = py >= rt - band && py < rt + 1;
        let on_b = py > rt + rh - 1 && py <= rt + rh + band;
        if px >= rl - band && px <= rl + rw + band && py >= rt - band && py <= rt + rh + band {
            match (on_l, on_r, on_t, on_b) {
                (true, _, true, _) => return HTTOPLEFT as u32,
                (_, true, true, _) => return HTTOPRIGHT as u32,
                (true, _, _, true) => return HTBOTTOMLEFT as u32,
                (_, true, _, true) => return HTBOTTOMRIGHT as u32,
                (true, _, _, _) => return HTLEFT as u32,
                (_, true, _, _) => return HTRIGHT as u32,
                (_, _, true, _) => return HTTOP as u32,
                (_, _, _, true) => return HTBOTTOM as u32,
                _ => {}
            }
        }
    }

    // The clock chip (top-right of the frame, drawn by its own small window)
    // is the move handle: dragging it repositions the whole frame.
    let cr = clock_rect(hwnd);
    if sx >= cr.left && sx < cr.right && sy >= cr.top && sy < cr.bottom {
        return HTCAPTION as u32;
    }

    // The capture region itself is click-through so the app underneath stays
    // usable; only the 8 resize grips grab the pointer. The margin ring
    // (border, clock chip, grab band) is click-through too, so a window
    // underneath is never blocked by the frame's edge.
    HTTRANSPARENT as u32
}

/// Screen rectangle of the clock chip: top-right of the frame, in the margin
/// just above the capture region when there is room (so it never covers
/// captured pixels); otherwise just inside the top-right corner.
pub fn clock_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    let k = dpi_scale(hwnd);
    let s = |v: i32| scaled_px(v, k) as f32;
    let (ml, mt, mr, mb) = insets(hwnd);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let (rx, ry) = (ml as f32, mt as f32);
    let (rw, rh) = ((w - ml - mr) as f32, (h - mt - mb) as f32);
    let bw = s(2).max(2.0);
    let chip_w = s(104);
    let chip_h = s(24);
    let above = ry - bw - s(6) - chip_h;
    let desk_top = desktop_rect().top as f32;
    let mut chip_y = above;
    if r.top as f32 + chip_y < desk_top {
        // No room above: slide down to the screen top while it still fits in
        // the top margin, else flip just inside the frame.
        let shifted = desk_top - r.top as f32;
        chip_y = if shifted + chip_h <= ry - 2.0 { shifted } else { ry + s(6) };
    }
    let chip_x = rx + rw - chip_w + bw;
    RECT {
        left: r.left + chip_x as i32,
        top: r.top + chip_y as i32,
        right: r.left + chip_x as i32 + chip_w as i32,
        bottom: r.top + chip_y as i32 + chip_h as i32,
    }
}

/// The virtual desktop, in screen pixels.
fn desktop_rect() -> RECT {
    unsafe {
        let (x, y) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        );
        RECT {
            left: x,
            top: y,
            right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

fn mouse_xy() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

/// Begin tracking a move or resize started on the viewport's frame.
fn start_drag(hwnd: HWND, mode: u32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
        let _ = SetCapture(hwnd);
    }
    let (cx, cy) = mouse_xy();
    GRAB[0].store(cx, Ordering::Relaxed);
    GRAB[1].store(cy, Ordering::Relaxed);
    for (slot, v) in START.iter().zip([r.left, r.top, r.right, r.bottom]) {
        slot.store(v, Ordering::Relaxed);
    }
    DRAG_MODE.store(mode, Ordering::Relaxed);
}

fn end_drag(release: bool) {
    if DRAG_MODE.swap(0, Ordering::Relaxed) != 0 && release {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
}

/// Apply the cursor delta to the grabbed edge (or the whole window) and move
/// the viewport there. Unlike the native tracking loops this allows the window
/// to hang above the top of the screen, which is what lets the capture
/// rectangle reach the topmost row of pixels.
fn track(hwnd: HWND, mode: u32) {
    let (cx, cy) = mouse_xy();
    let dx = cx - GRAB[0].load(Ordering::Relaxed);
    let dy = cy - GRAB[1].load(Ordering::Relaxed);
    let (sl, st, sr, sb) = (
        START[0].load(Ordering::Relaxed),
        START[1].load(Ordering::Relaxed),
        START[2].load(Ordering::Relaxed),
        START[3].load(Ordering::Relaxed),
    );
    let (ml, mt, mr, mb) = insets(hwnd);
    let (min_w, min_h) = (160 + ml + mr, 90 + mt + mb);
    let (mut l, mut t, mut r, mut b) = (sl, st, sr, sb);

    match mode {
        HTCAPTION => {
            l += dx;
            t += dy;
            r += dx;
            b += dy;
        }
        _ => {
            if matches!(mode, HTLEFT | HTTOPLEFT | HTBOTTOMLEFT) {
                l = (sl + dx).min(sr - min_w);
            }
            if matches!(mode, HTRIGHT | HTTOPRIGHT | HTBOTTOMRIGHT) {
                r = (sr + dx).max(sl + min_w);
            }
            if matches!(mode, HTTOP | HTTOPLEFT | HTTOPRIGHT) {
                t = (st + dy).min(sb - min_h);
            }
            if matches!(mode, HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT) {
                b = (sb + dy).max(st + min_h);
            }
        }
    }

    // Keep the capture rectangle inside the virtual desktop: its edges may
    // touch the very first and last pixel rows, no further, so the frame can
    // never be dragged out of reach.
    let vs = desktop_rect();
    if mode == HTCAPTION {
        let (w, h) = (r - l, b - t);
        l = l.clamp(vs.left - ml, vs.right - w + mr);
        t = t.clamp(vs.top - mt, vs.bottom - h + mb);
        r = l + w;
        b = t + h;
    } else {
        l = l.max(vs.left - ml);
        t = t.max(vs.top - mt);
        r = r.min(vs.right + mr);
        b = b.min(vs.bottom + mb);
    }

    unsafe {
        let _ = SetWindowPos(hwnd, HWND::default(), l, t, r - l, b - t, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

unsafe extern "system" fn viewport_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            let (sx, sy) = (
                crate::platform::win::lo_word(lparam.0),
                crate::platform::win::hi_word(lparam.0),
            );
            LRESULT(probe(hwnd, sx, sy) as isize)
        }
        // Take the drag over from DefWindowProc's SC_MOVE / SC_SIZE loops,
        // which clamp the window to the screen and so make the top strip of
        // the desktop unreachable.
        WM_NCLBUTTONDOWN => {
            let mode = wparam.0 as u32;
            if mode == HTCAPTION
                || matches!(
                    mode,
                    HTTOP | HTBOTTOM | HTLEFT | HTRIGHT | HTTOPLEFT | HTTOPRIGHT | HTBOTTOMLEFT
                        | HTBOTTOMRIGHT
                )
            {
                start_drag(hwnd, mode);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let mode = DRAG_MODE.load(Ordering::Relaxed);
            if mode != 0 {
                track(hwnd, mode);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            end_drag(true);
            repaint(hwnd);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            end_drag(false); // capture already lost; just drop the state
            LRESULT(0)
        }
        WM_WINDOWPOSCHANGED => {
            // Follow the drag mid-recording.
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            if ptr != 0 {
                let ctx = &*(ptr as *const Ctx);
                let (x, y, _, _) = grab_rect(hwnd);
                ctx.x.store(x, Ordering::Relaxed);
                ctx.y.store(y, Ordering::Relaxed);
            }
            if let Some(bar) = ui::toolbar_hwnd() {
                super::controls::place(bar, hwnd);
            }
            // The camera bubble is docked inside the frame: follow the frame
            // when it is dragged, resized or snapped to a window.
            crate::ui::cam::refit();
            // The clock chip is its own small window: move it with the frame.
            crate::ui::clockwin::sync();
            // Repaint on size changes, throttled during interactive resize.
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            if LAST_W.swap(w, Ordering::Relaxed) != w || LAST_H.swap(h, Ordering::Relaxed) != h {
                let now = crate::platform::win::perf_counter() as isize;
                let min_gap = (crate::platform::win::perf_freq() / 30) as isize;
                if now - LAST_PAINT_QPC.load(Ordering::Relaxed) > min_gap {
                    LAST_PAINT_QPC.store(now, Ordering::Relaxed);
                    repaint(hwnd);
                }
                let _ = SetTimer(hwnd, TIMER_SETTLE, 40, None);
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let (l, t, r, b) = insets(hwnd);
            let info = lparam.0 as *mut MINMAXINFO;
            (*info).ptMinTrackSize.x = 160 + l + r;
            (*info).ptMinTrackSize.y = 90 + t + b;
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_FLASH => {
                    let f = FLASH.load(Ordering::Relaxed).saturating_sub(45);
                    FLASH.store(f, Ordering::Relaxed);
                    if f == 0 {
                        let _ = KillTimer(hwnd, TIMER_FLASH);
                    }
                    repaint(hwnd);
                }
                TIMER_SETTLE => {
                    let _ = KillTimer(hwnd, TIMER_SETTLE);
                    repaint(hwnd);
                }
                TIMER_TRACK => {
                    let target = TRACK_HWND.load(Ordering::Relaxed);
                    if target == 0 {
                        let _ = KillTimer(hwnd, TIMER_TRACK);
                    } else if !follow_target(hwnd) {
                        // The target window was destroyed.
                        stop_tracking(hwnd);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            repaint(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            crate::app::on_minimize();
            LRESULT(0)
        }
        WM_DESTROY => {
            attach(hwnd, None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
