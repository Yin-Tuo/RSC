//! Freeform region pick with annotation. The hotkey freezes the whole virtual
//! desktop under a dimmed overlay — everything on screen stops moving — and a
//! drag cuts a bright rectangle out of the dimming. Releasing does not finish
//! the pick: a strip appears and the region can be marked up (pen, arrow,
//! rectangle, mosaic, tiled watermark, six colours) before it is copied to the
//! clipboard or saved as a PNG. Esc or right-click cancels. The overlay is
//! excluded from capture, so an ongoing recording never sees it.

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, LoadCursorW, RegisterClassW,
    SetForegroundWindow, SetWindowPos, ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW,
    HWND_TOPMOST, IDC_CROSS, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_SHOW, WM_DESTROY, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::app;
use crate::media::capture;
use crate::platform::win::{dpi_scale, keep_out_of_capture, lo_word, hi_word, scaled_px, stamp, videos_dir};
use crate::strutil::{t, Locale, S};
use crate::ui::render::{argb, with_alpha, Align, Canvas};

/// `CF_DIB` from winuser; a literal here saves pulling a feature gate
/// for one constant.
const CF_DIB: u32 = 8;

const BLUE: u32 = argb(255, 0x4C, 0x8D, 0xFF);
const INK: u32 = argb(255, 0xE8, 0xEA, 0xED);
const INK_DIM: u32 = argb(255, 0x9A, 0xA2, 0xB0);
const PLATE: u32 = argb(238, 0x14, 0x16, 0x1C);

/// Annotation colours, in strip order.
const COLORS: [u32; 6] = [
    argb(255, 0xE5, 0x48, 0x4D), // red
    argb(255, 0xE8, 0xA3, 0x3D), // amber
    argb(255, 0x5D, 0xCA, 0xA5), // green
    argb(255, 0x4C, 0x8D, 0xFF), // blue
    argb(255, 0xFF, 0xFF, 0xFF), // white
    argb(255, 0x14, 0x16, 0x1C), // near-black
];

const MOSAIC_BLOCK: i32 = 12; // logical px per mosaic cell

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    None,
    Pen,
    Arrow,
    Rect,
    Mosaic,
}

/// One annotation, in virtual-desktop (overlay client) coordinates.
#[derive(Clone)]
struct Mark {
    tool: Tool,
    color: u32,
    /// Pen keeps every sampled point; the others keep [start, end].
    pts: Vec<(i32, i32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pick {
    Tool(Tool),
    Color(usize),
    Watermark,
    Undo,
    Save,
    Copy,
    Cancel,
}

/// What the pressed mouse button is currently doing.
enum Gesture {
    None,
    /// Rubber-banding the initial selection from this anchor.
    NewSel((i32, i32)),
    /// Sliding the whole selection: cursor-to-origin offset.
    MoveSel((i32, i32)),
    /// Dragging grip `idx` of the selection.
    ResizeSel(usize),
    /// Building `Pick::draft`.
    Draw,
}

struct State {
    /// Frozen top-down BGRA of the entire virtual desktop.
    shot: Vec<u8>,
    w: i32,
    h: i32,
    k: f32,
    locale: Locale,
    /// Committed selection; `None` until the first drag ends.
    sel: Option<(i32, i32, i32, i32)>,
    gesture: Gesture,
    cur: (i32, i32),
    tool: Tool,
    color: usize,
    watermark: bool,
    marks: Vec<Mark>,
    draft: Option<Mark>,
    hover: Option<Pick>,
}

thread_local! {
    static UI: RefCell<Option<State>> = const { RefCell::new(None) };
}

static HWND_CELL: AtomicIsize = AtomicIsize::new(0);

/// Freeze the screen and open the selection overlay (no-op while one is up).
pub fn begin() {
    if HWND_CELL.load(Ordering::Relaxed) != 0 {
        return;
    }
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if vw < 2 || vh < 2 {
        return;
    }
    // Snapshot first, then cover the desktop — the overlay never shoots itself.
    let Ok(shot) = capture::snapshot(vx, vy, vw, vh, false) else { return };
    let Ok(h) = create() else { return };
    HWND_CELL.store(h.0 as isize, Ordering::Relaxed);
    let _ = keep_out_of_capture(h); // keep the overlay out of ongoing recordings
    let locale = app::swap(|a| a.locale).unwrap_or(Locale::En);
    let watermark = app::swap(|a| a.prefs.watermark.clone()).unwrap_or_default();
    let state = State {
        shot,
        w: vw,
        h: vh,
        k: dpi_scale(h),
        locale,
        sel: None,
        gesture: Gesture::None,
        cur: (-1, -1),
        tool: Tool::None,
        color: 0,
        watermark: !watermark.trim().is_empty(),
        marks: Vec::new(),
        draft: None,
        hover: None,
    };
    UI.with(|c| *c.borrow_mut() = Some(state));
    unsafe {
        let _ = SetWindowPos(h, HWND_TOPMOST, vx, vy, vw, vh, SWP_SHOWWINDOW);
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h); // so Esc and Ctrl+Z reach the overlay
        // Activating can reshuffle the topmost band (a player or another
        // always-on-top window may sit above); claim the top of it again.
        let _ = SetWindowPos(h, HWND_TOPMOST, vx, vy, vw, vh, SWP_NOACTIVATE);
    }
    repaint(h);
}

fn close(h: HWND) {
    unsafe {
        let _ = DestroyWindow(h);
    }
    HWND_CELL.store(0, Ordering::Relaxed);
    UI.with(|c| *c.borrow_mut() = None);
}

fn create() -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            // CS_DBLCLKS or WM_LBUTTONDBLCLK is never delivered at all.
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(pick_proc),
            hInstance: HINSTANCE(hinst.0),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: w!("rscPick"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("rscPick"),
            w!("RSC pick"),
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

// ---- geometry ----

/// The selection to draw right now: the committed one, or the rubber band.
fn active_sel(s: &State) -> Option<(i32, i32, i32, i32)> {
    if let Gesture::NewSel((px, py)) = s.gesture {
        let (cx, cy) = s.cur;
        let x = px.min(cx).max(0);
        let y = py.min(cy).max(0);
        let r = px.max(cx).min(s.w);
        let b = py.max(cy).min(s.h);
        return (r - x > 0 && b - y > 0).then_some((x, y, r - x, b - y));
    }
    s.sel
}

/// The eight resize grips, clockwise from the top-left corner.
fn grips(x: i32, y: i32, w: i32, h: i32) -> [(i32, i32); 8] {
    [
        (x, y),
        (x + w / 2, y),
        (x + w, y),
        (x + w, y + h / 2),
        (x + w, y + h),
        (x + w / 2, y + h),
        (x, y + h),
        (x, y + h / 2),
    ]
}

fn grip_at(s: &State, px: i32, py: i32) -> Option<usize> {
    let (x, y, w, h) = s.sel?;
    let grab = (9.0 * s.k) as i32;
    grips(x, y, w, h)
        .iter()
        .position(|(gx, gy)| (px - gx).abs() <= grab && (py - gy).abs() <= grab)
}

/// Apply a grip drag to the selection, keeping it non-degenerate.
fn stretch(s: &State, idx: usize, cx: i32, cy: i32) -> (i32, i32, i32, i32) {
    let (x, y, w, h) = s.sel.unwrap_or((0, 0, 0, 0));
    let (mut l, mut t, mut r, mut b) = (x, y, x + w, y + h);
    let cx = cx.clamp(0, s.w);
    let cy = cy.clamp(0, s.h);
    if idx == 0 || (6..=7).contains(&idx) {
        l = cx;
    }
    if (2..=4).contains(&idx) {
        r = cx;
    }
    if (0..=2).contains(&idx) {
        t = cy;
    }
    if (4..=6).contains(&idx) {
        b = cy;
    }
    let (l, r) = (l.min(r), l.max(r));
    let (t, b) = (t.min(b), t.max(b));
    (l, t, (r - l).max(1), (b - t).max(1))
}

// ---- strip ----

/// A rectangle as (x, y, w, h) in overlay coordinates.
type Rect = (f32, f32, f32, f32);

/// Strip geometry: the plate rect plus each button's rect and identity.
fn strip(s: &State) -> Option<(Rect, Vec<(Rect, Pick)>)> {
    let (x, y, w, h) = s.sel?;
    let k = s.k;
    let (bw, bh, pad, gap) = (30.0 * k, 30.0 * k, 7.0 * k, 3.0 * k);
    let sw = 20.0 * k; // colour swatch cell
    let sep = 9.0 * k;

    let order: [Pick; 5] = [
        Pick::Tool(Tool::Pen),
        Pick::Tool(Tool::Arrow),
        Pick::Tool(Tool::Rect),
        Pick::Tool(Tool::Mosaic),
        Pick::Watermark,
    ];
    let tail: [Pick; 4] = [Pick::Undo, Pick::Save, Pick::Copy, Pick::Cancel];

    let plate_w = pad * 2.0
        + order.len() as f32 * (bw + gap)
        + sep
        + COLORS.len() as f32 * (sw + gap)
        + sep
        + tail.len() as f32 * (bw + gap)
        - gap;
    let plate_h = bh + pad * 2.0;

    // Below the selection when there is room, else above it, else inside.
    let below = (y + h) as f32 + 10.0 * k;
    let above = y as f32 - 10.0 * k - plate_h;
    let py = if below + plate_h <= s.h as f32 {
        below
    } else if above >= 0.0 {
        above
    } else {
        (s.h as f32 - plate_h - 10.0 * k).max(0.0)
    };
    let px = ((x + w) as f32 - plate_w).clamp(0.0, (s.w as f32 - plate_w).max(0.0));

    let mut out = Vec::with_capacity(order.len() + COLORS.len() + tail.len());
    let mut cx = px + pad;
    let cy = py + pad;
    for b in order {
        out.push(((cx, cy, bw, bh), b));
        cx += bw + gap;
    }
    cx += sep - gap;
    for i in 0..COLORS.len() {
        out.push(((cx, cy, sw, bh), Pick::Color(i)));
        cx += sw + gap;
    }
    cx += sep - gap;
    for b in tail {
        out.push(((cx, cy, bw, bh), b));
        cx += bw + gap;
    }
    Some(((px, py, plate_w, plate_h), out))
}

fn pick_at(s: &State, px: i32, py: i32) -> Option<Pick> {
    let (_, btns) = strip(s)?;
    let (fx, fy) = (px as f32, py as f32);
    btns.iter()
        .find(|((bx, by, bw, bh), _)| fx >= *bx && fx < bx + bw && fy >= *by && fy < by + bh)
        .map(|(_, b)| *b)
}

fn over_strip(s: &State, px: i32, py: i32) -> bool {
    let Some(((x, y, w, h), _)) = strip(s) else { return false };
    let (fx, fy) = (px as f32, py as f32);
    fx >= x && fx < x + w && fy >= y && fy < y + h
}

// ---- annotation rendering ----

/// Draw the committed marks (plus the in-progress one) onto `canvas`.
/// `ox`/`oy` translate desktop coordinates into canvas coordinates: zero for
/// the overlay, `-sel.x`/`-sel.y` when rendering the finished image.
fn paint_marks(canvas: &Canvas, s: &State, ox: f32, oy: f32) {
    let k = s.k;
    let stroke = 3.0 * k;
    for sh in s.marks.iter().chain(s.draft.iter()) {
        match sh.tool {
            Tool::Pen => {
                for pair in sh.pts.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    canvas.line(
                        a.0 as f32 + ox,
                        a.1 as f32 + oy,
                        b.0 as f32 + ox,
                        b.1 as f32 + oy,
                        stroke,
                        sh.color,
                    );
                }
                if sh.pts.len() == 1 {
                    let p = sh.pts[0];
                    canvas.fill_circle(p.0 as f32 + ox, p.1 as f32 + oy, stroke / 2.0, sh.color);
                }
            }
            Tool::Arrow => {
                let (Some(a), Some(b)) = (sh.pts.first(), sh.pts.last()) else { continue };
                let (x1, y1) = (a.0 as f32 + ox, a.1 as f32 + oy);
                let (x2, y2) = (b.0 as f32 + ox, b.1 as f32 + oy);
                let (dx, dy) = (x2 - x1, y2 - y1);
                let len = (dx * dx + dy * dy).sqrt().max(1.0);
                let head = (18.0 * k).min(len * 0.45);
                let (ux, uy) = (dx / len, dy / len);
                // shaft stops where the head begins, so the tip stays sharp
                canvas.line(x1, y1, x2 - ux * head * 0.8, y2 - uy * head * 0.8, stroke, sh.color);
                let (bx, by) = (x2 - ux * head, y2 - uy * head);
                let (px, py) = (-uy * head * 0.42, ux * head * 0.42);
                canvas.polygon(&[(x2, y2), (bx + px, by + py), (bx - px, by - py)], sh.color);
            }
            Tool::Rect => {
                let (Some(a), Some(b)) = (sh.pts.first(), sh.pts.last()) else { continue };
                let (x1, y1) = (a.0.min(b.0) as f32 + ox, a.1.min(b.1) as f32 + oy);
                let (w, h) = ((a.0 - b.0).abs() as f32, (a.1 - b.1).abs() as f32);
                canvas.stroke_rounded(x1, y1, w.max(1.0), h.max(1.0), 3.0 * k, stroke * 0.8, sh.color);
            }
            Tool::Mosaic => {
                let (Some(a), Some(b)) = (sh.pts.first(), sh.pts.last()) else { continue };
                mosaic(canvas, s, a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs(), ox, oy);
            }
            Tool::None => {}
        }
    }
}

/// Pixelate a rectangle of the frozen desktop by filling cells with the colour
/// sampled at each cell's centre.
#[allow(clippy::too_many_arguments)]
fn mosaic(canvas: &Canvas, s: &State, x: i32, y: i32, w: i32, h: i32, ox: f32, oy: f32) {
    let cell = scaled_px(MOSAIC_BLOCK, s.k).max(4);
    let stride = (s.w * 4) as usize;
    let mut by = y;
    while by < y + h {
        let mut bx = x;
        while bx < x + w {
            let sx = (bx + cell / 2).clamp(0, s.w - 1);
            let sy = (by + cell / 2).clamp(0, s.h - 1);
            let off = sy as usize * stride + sx as usize * 4;
            if off + 2 >= s.shot.len() {
                break;
            }
            let c = argb(255, s.shot[off + 2], s.shot[off + 1], s.shot[off]);
            let cw = cell.min(x + w - bx) as f32;
            let ch = cell.min(y + h - by) as f32;
            canvas.fill_rect(bx as f32 + ox, by as f32 + oy, cw, ch, c);
            bx += cell;
        }
        by += cell;
    }
}

/// Tile a translucent wordmark across the selection.
fn paint_watermark(canvas: &Canvas, s: &State, x: f32, y: f32, w: f32, h: f32) {
    if !s.watermark {
        return;
    }
    let text = app::swap(|a| a.prefs.watermark.clone()).unwrap_or_default();
    let text = if text.trim().is_empty() {
        t(s.locale, S::SnipWatermark).to_string()
    } else {
        text
    };
    let size = 15.0;
    let tw = canvas.text_width(&text, size, false, true);
    let (step_x, step_y) = (tw + 70.0 * s.k, 62.0 * s.k);
    let mut row = 0;
    let mut ty = y;
    while ty < y + h {
        let offset = if row % 2 == 0 { 0.0 } else { step_x / 2.0 };
        let mut tx = x - step_x + offset;
        while tx < x + w {
            canvas.text(
                &text,
                tx,
                ty,
                tw + 4.0,
                26.0 * s.k,
                size,
                argb(64, 255, 255, 255),
                false,
                true,
                Align::Left,
            );
            tx += step_x;
        }
        ty += step_y;
        row += 1;
    }
}

// ---- painting ----

fn repaint(h: HWND) {
    UI.with(|c| {
        let b = c.borrow();
        let Some(s) = b.as_ref() else { return };
        let Some(canvas) = Canvas::new(s.w, s.h) else { return };
        let (sw, sh) = (s.w as f32, s.h as f32);
        canvas.draw_image(&s.shot, s.w, s.h, 0.0, 0.0, sw, sh, 0.0);
        canvas.fill_rect(0.0, 0.0, sw, sh, argb(120, 0, 0, 0));
        let k = s.k;

        let Some((x, y, w, hh)) = active_sel(s) else {
            let hint = t(s.locale, S::SnipHint);
            let tw = canvas.text_width(hint, 12.5, false, false) + 28.0 * k;
            let th = 30.0 * k;
            canvas.fill_rounded((sw - tw) / 2.0, 28.0 * k, tw, th, th / 2.0, PLATE);
            canvas.text(hint, (sw - tw) / 2.0, 28.0 * k, tw, th, 12.5, INK, false, false, Align::Center);
            canvas.opaque();
            canvas.present(h);
            return;
        };

        let (xf, yf, wf, hf) = (x as f32, y as f32, w as f32, hh as f32);
        // the selection shows through undimmed, then the annotations on top
        canvas.draw_image_crop(&s.shot, s.w, s.h, xf, yf, wf, hf, xf, yf, wf, hf, 0.0);
        paint_marks(&canvas, s, 0.0, 0.0);
        paint_watermark(&canvas, s, xf, yf, wf, hf);

        // border + grips
        canvas.fill_rect(xf - 1.0, yf - 1.0, wf + 2.0, 1.5, BLUE);
        canvas.fill_rect(xf - 1.0, yf + hf - 0.5, wf + 2.0, 1.5, BLUE);
        canvas.fill_rect(xf - 1.0, yf, 1.5, hf, BLUE);
        canvas.fill_rect(xf + wf - 0.5, yf, 1.5, hf, BLUE);
        let hs = 3.5 * k;
        for (gx, gy) in grips(x, y, w, hh) {
            let (gx, gy) = (gx as f32, gy as f32);
            canvas.fill_rect(gx - hs, gy - hs, hs * 2.0, hs * 2.0, BLUE);
            canvas.fill_rect(gx - hs + 1.0, gy - hs + 1.0, hs * 2.0 - 2.0, hs * 2.0 - 2.0, INK);
        }

        // size readout
        let label = format!("{w} × {hh}");
        let tw = canvas.text_width(&label, 11.5, true, false) + 16.0 * k;
        let th = 22.0 * k;
        let ly = if yf - th - 6.0 * k >= 0.0 { yf - th - 6.0 * k } else { yf + 6.0 * k };
        let lx = xf.min(sw - tw).max(0.0);
        canvas.fill_rounded(lx, ly, tw, th, 5.0 * k, PLATE);
        canvas.text(&label, lx, ly, tw, th, 11.5, INK, true, false, Align::Center);

        if s.sel.is_some() {
            paint_strip(&canvas, s);
        }
        canvas.opaque();
        canvas.present(h);
    });
}

fn paint_strip(canvas: &Canvas, s: &State) {
    let Some(((px, py, pw, ph), btns)) = strip(s) else { return };
    let k = s.k;
    canvas.fill_rounded(px, py, pw, ph, 10.0 * k, PLATE);
    canvas.stroke_rounded(px, py, pw, ph, 10.0 * k, 1.0, argb(40, 255, 255, 255));

    for ((bx, by, bw, bh), b) in btns {
        let active = match b {
            Pick::Tool(tool) => s.tool == tool,
            Pick::Watermark => s.watermark,
            Pick::Color(i) => s.color == i,
            _ => false,
        };
        let hovered = s.hover == Some(b);
        if active {
            canvas.fill_rounded(bx, by, bw, bh, 7.0 * k, argb(56, 0x4C, 0x8D, 0xFF));
        } else if hovered {
            canvas.fill_rounded(bx, by, bw, bh, 7.0 * k, argb(40, 255, 255, 255));
        }
        let (cx, cy) = (bx + bw / 2.0, by + bh / 2.0);
        let tint = if active { BLUE } else if hovered { INK } else { INK_DIM };
        let r = 7.0 * k;
        let lw = 1.9 * k;
        match b {
            Pick::Tool(Tool::Pen) => {
                canvas.line(cx - r, cy + r, cx + r * 0.55, cy - r * 0.85, lw, tint);
                canvas.polygon(
                    &[(cx - r, cy + r), (cx - r * 0.45, cy + r * 0.55), (cx - r * 0.9, cy + r * 0.2)],
                    tint,
                );
            }
            Pick::Tool(Tool::Arrow) => {
                canvas.line(cx - r, cy + r, cx + r * 0.45, cy - r * 0.45, lw, tint);
                canvas.polygon(
                    &[(cx + r, cy - r), (cx + r * 0.1, cy - r * 0.75), (cx + r * 0.75, cy - r * 0.1)],
                    tint,
                );
            }
            Pick::Tool(Tool::Rect) => {
                canvas.stroke_rounded(cx - r, cy - r * 0.78, r * 2.0, r * 1.56, 2.0 * k, lw, tint);
            }
            Pick::Tool(Tool::Mosaic) => {
                let c = r * 0.66;
                for (i, j) in [(0, 0), (1, 1), (2, 0), (0, 2), (1, 0), (2, 2)] {
                    let a = if (i + j) % 2 == 0 { 255 } else { 120 };
                    canvas.fill_rect(
                        cx - r + i as f32 * c,
                        cy - r + j as f32 * c,
                        c - 1.0,
                        c - 1.0,
                        with_alpha(tint, a),
                    );
                }
            }
            Pick::Watermark => {
                for i in 0..3 {
                    let o = -r + i as f32 * r * 0.85;
                    canvas.line(cx + o, cy + r * 0.7, cx + o + r * 0.7, cy - r * 0.7, lw * 0.9, tint);
                }
            }
            Pick::Color(i) => {
                let col = COLORS[i];
                canvas.fill_circle(cx, cy, r * 0.72, col);
                if active {
                    canvas.circle_stroke(cx, cy, r * 0.98, 1.6 * k, INK);
                } else if col == COLORS[5] {
                    canvas.circle_stroke(cx, cy, r * 0.72, 1.0, argb(90, 255, 255, 255));
                }
            }
            Pick::Undo => {
                canvas.arc(cx, cy + r * 0.15, r * 0.75, 160.0, 210.0, lw, tint);
                canvas.polygon(
                    &[
                        (cx - r * 0.78, cy - r * 0.55),
                        (cx - r * 0.1, cy - r * 0.45),
                        (cx - r * 0.62, cy + r * 0.15),
                    ],
                    tint,
                );
            }
            Pick::Save => {
                canvas.line(cx, cy - r * 0.9, cx, cy + r * 0.15, lw, tint);
                canvas.polygon(
                    &[(cx, cy + r * 0.55), (cx - r * 0.42, cy - r * 0.05), (cx + r * 0.42, cy - r * 0.05)],
                    tint,
                );
                canvas.line(cx - r * 0.8, cy + r * 0.85, cx + r * 0.8, cy + r * 0.85, lw, tint);
            }
            Pick::Copy => {
                let g = argb(255, 0x5D, 0xCA, 0xA5);
                canvas.line(cx - r * 0.75, cy + r * 0.05, cx - r * 0.15, cy + r * 0.65, 2.4 * k, g);
                canvas.line(cx - r * 0.15, cy + r * 0.65, cx + r * 0.8, cy - r * 0.6, 2.4 * k, g);
            }
            Pick::Cancel => {
                let rd = argb(255, 0xE5, 0x6B, 0x6B);
                canvas.line(cx - r * 0.6, cy - r * 0.6, cx + r * 0.6, cy + r * 0.6, 2.2 * k, rd);
                canvas.line(cx + r * 0.6, cy - r * 0.6, cx - r * 0.6, cy + r * 0.6, 2.2 * k, rd);
            }
            Pick::Tool(Tool::None) => {}
        }
    }
}

// ---- output ----

/// Render the selection plus its annotations into a tight top-down BGRA
/// buffer. Returns (pixels, w, h).
fn build_region(s: &State, x: i32, y: i32, w: i32, h: i32) -> Option<(Vec<u8>, i32, i32)> {
    let canvas = Canvas::new(w, h)?;
    canvas.draw_image_crop(
        &s.shot, s.w, s.h,
        x as f32, y as f32, w as f32, h as f32,
        0.0, 0.0, w as f32, h as f32,
        0.0,
    );
    paint_marks(&canvas, s, -x as f32, -y as f32);
    paint_watermark(&canvas, s, 0.0, 0.0, w as f32, h as f32);
    let mut region = canvas.read_bgra();
    // A screen grab carries no alpha (BitBlt leaves the channel at zero), and
    // a receiver that honours alpha would paste the whole thing as a black
    // rectangle. The pick is always fully opaque.
    for px in region.chunks_exact_mut(4) {
        px[3] = 0xFF;
    }
    Some((region, w, h))
}

/// Put a finished top-down BGRA image on the clipboard as a bottom-up CF_DIB.
fn clipboard_put(hwnd: HWND, buf: &[u8], bw: i32, bh: i32) -> bool {
    let stride = (bw * 4) as usize;
    let hdr = std::mem::size_of::<BITMAPINFOHEADER>();
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        let mut ok = false;
        let _ = EmptyClipboard();
        if let Ok(hg) = GlobalAlloc(GMEM_MOVEABLE, hdr + stride * bh as usize) {
            let base = GlobalLock(hg) as *mut u8;
            if !base.is_null() {
                let mut info: BITMAPINFOHEADER = std::mem::zeroed();
                info.biSize = hdr as u32;
                info.biWidth = bw;
                info.biHeight = bh; // positive → bottom-up rows
                info.biPlanes = 1;
                info.biBitCount = 32;
                info.biSizeImage = (stride * bh as usize) as u32;
                std::ptr::write(base as *mut BITMAPINFOHEADER, info);
                let pixels = base.add(hdr);
                for row in 0..bh as usize {
                    let sy = bh as usize - 1 - row; // flip top-down source to bottom-up
                    std::ptr::copy_nonoverlapping(
                        buf.as_ptr().add(sy * stride),
                        pixels.add(row * stride),
                        stride,
                    );
                }
                let _ = GlobalUnlock(hg);
                ok = SetClipboardData(CF_DIB, HANDLE(hg.0)).is_ok();
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

/// Finish the pick: copy to the clipboard, and optionally also write a PNG.
fn complete(h: HWND, save: bool) {
    let done = UI.with(|c| {
        let b = c.borrow();
        let s = b.as_ref()?;
        let (x, y, w, hh) = s.sel?;
        let (buf, bw, bh) = build_region(s, x, y, w, hh)?;
        let copied = clipboard_put(h, &buf, bw, bh);
        let mut msg = if copied { S::SnipCopied } else { S::ErrShot };
        if save {
            let dir = videos_dir();
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("SHOT_{}.png", stamp()));
            msg = match capture::save_png(&path, bw as u32, bh as u32, &buf) {
                Ok(()) => S::SnipSaved,
                Err(_) => S::ErrShot,
            };
        }
        Some((s.locale, msg))
    });
    if let Some((locale, msg)) = done {
        close(h);
        crate::ui::controls::toast(t(locale, msg));
    }
}

// ---- input ----

fn ctrl_held() -> bool {
    unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 }
}

/// Route a press: strip button, grip, tool stroke, or selection move.
fn press(s: &mut State, px: i32, py: i32) -> Option<Pick> {
    if s.sel.is_some() && over_strip(s, px, py) {
        return pick_at(s, px, py);
    }
    if s.sel.is_none() {
        s.gesture = Gesture::NewSel((px, py));
        return None;
    }
    if let Some(idx) = grip_at(s, px, py) {
        s.gesture = Gesture::ResizeSel(idx);
        return None;
    }
    let (x, y, w, h) = s.sel.unwrap_or((0, 0, 0, 0));
    let inside = px >= x && px < x + w && py >= y && py < y + h;
    if inside && s.tool != Tool::None {
        let p = (px.clamp(x, x + w), py.clamp(y, y + h));
        s.draft = Some(Mark { tool: s.tool, color: COLORS[s.color], pts: vec![p] });
        s.gesture = Gesture::Draw;
    } else if inside {
        s.gesture = Gesture::MoveSel((px - x, py - y));
    }
    None
}

fn on_button(h: HWND, b: Pick) {
    let mut act: Option<bool> = None; // Some(save?) → finish
    UI.with(|c| {
        let mut bo = c.borrow_mut();
        let Some(s) = bo.as_mut() else { return };
        match b {
            Pick::Tool(tool) => s.tool = if s.tool == tool { Tool::None } else { tool },
            Pick::Color(i) => s.color = i,
            Pick::Watermark => s.watermark = !s.watermark,
            Pick::Undo => {
                s.marks.pop();
            }
            Pick::Save => act = Some(true),
            Pick::Copy => act = Some(false),
            Pick::Cancel => act = None,
        }
    });
    match b {
        Pick::Cancel => close(h),
        Pick::Save | Pick::Copy => complete(h, act == Some(true)),
        _ => repaint(h),
    }
}

unsafe extern "system" fn pick_proc(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            let (px, py) = (lo_word(lparam.0), hi_word(lparam.0));
            let btn = UI.with(|c| {
                let mut b = c.borrow_mut();
                let s = b.as_mut()?;
                s.cur = (px, py);
                press(s, px, py)
            });
            match btn {
                Some(b) => on_button(h, b),
                None => repaint(h),
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (px, py) = (lo_word(lparam.0), hi_word(lparam.0));
            let dirty = UI.with(|c| {
                let mut b = c.borrow_mut();
                let Some(s) = b.as_mut() else { return false };
                s.cur = (px, py);
                let hover = if s.sel.is_some() { pick_at(s, px, py) } else { None };
                let hover_changed = hover != s.hover;
                s.hover = hover;
                match s.gesture {
                    Gesture::None => hover_changed,
                    Gesture::NewSel(_) => true,
                    Gesture::ResizeSel(idx) => {
                        s.sel = Some(stretch(s, idx, px, py));
                        true
                    }
                    Gesture::MoveSel((gx, gy)) => {
                        if let Some((_, _, w, hh)) = s.sel {
                            let nx = (px - gx).clamp(0, (s.w - w).max(0));
                            let ny = (py - gy).clamp(0, (s.h - hh).max(0));
                            s.sel = Some((nx, ny, w, hh));
                        }
                        true
                    }
                    Gesture::Draw => {
                        let (x, y, w, hh) = s.sel.unwrap_or((0, 0, 0, 0));
                        let p = (px.clamp(x, x + w), py.clamp(y, y + hh));
                        if let Some(d) = s.draft.as_mut() {
                            if d.tool == Tool::Pen || d.pts.len() < 2 {
                                d.pts.push(p);
                            } else {
                                d.pts[1] = p;
                            }
                        }
                        true
                    }
                }
            });
            if dirty {
                repaint(h);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (px, py) = (lo_word(lparam.0), hi_word(lparam.0));
            UI.with(|c| {
                let mut b = c.borrow_mut();
                let Some(s) = b.as_mut() else { return };
                s.cur = (px, py);
                match std::mem::replace(&mut s.gesture, Gesture::None) {
                    Gesture::NewSel(_) => {
                        s.sel = active_sel(s).filter(|(_, _, w, hh)| *w >= 2 && *hh >= 2);
                    }
                    Gesture::Draw => {
                        if let Some(d) = s.draft.take() {
                            let keep = match d.tool {
                                Tool::Pen => d.pts.len() > 1,
                                _ => d.pts.len() > 1 && d.pts[0] != d.pts[1],
                            };
                            if keep {
                                s.marks.push(d);
                            }
                        }
                    }
                    _ => {}
                }
            });
            repaint(h);
            LRESULT(0)
        }
        // Double-clicking inside the selection finishes the pick, the same as
        // Enter or the check button.
        WM_LBUTTONDBLCLK => {
            let (px, py) = (lo_word(lparam.0), hi_word(lparam.0));
            let inside = UI.with(|c| {
                let mut b = c.borrow_mut();
                let Some(s) = b.as_mut() else { return false };
                s.gesture = Gesture::None;
                s.draft = None; // the opening click of the pair started nothing
                let Some((x, y, w, hh)) = s.sel else { return false };
                !over_strip(s, px, py) && px >= x && px < x + w && py >= y && py < y + hh
            });
            if inside {
                complete(h, false);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            close(h);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                close(h);
            } else if vk == VK_RETURN.0 {
                complete(h, false);
            } else if ctrl_held() && (vk == b'Z' as u16) {
                UI.with(|c| {
                    if let Some(s) = c.borrow_mut().as_mut() {
                        s.marks.pop();
                    }
                });
                repaint(h);
            } else if ctrl_held() && (vk == b'S' as u16) {
                complete(h, true);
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
