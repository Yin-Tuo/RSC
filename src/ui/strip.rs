//! The special-note editor: pick where the note sits, type its text and
//! watch a live preview of the band.
//!
//! Unlike the rest of the app's chrome this is an ordinary window rather than
//! a layered one, because the text field is a real `EDIT` control — that is
//! what buys a caret, selection, clipboard and the IME (Chinese typing) for
//! free, and child controls cannot live inside a layered window. The
//! background is still drawn with the shared `Canvas` and blitted in
//! `WM_PAINT`, so it looks like the rest of the app.

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, GetDC,
    InvalidateRect, ReleaseDC, SelectObject, SetBkColor, SetBkMode, SetTextColor, DEFAULT_CHARSET,
    DT_EDITCONTROL, DT_LEFT, DT_NOPREFIX, DT_TOP, DT_WORDBREAK, FF_DONTCARE, FW_NORMAL, HBRUSH,
    HFONT, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetWindowTextLengthW, GetWindowTextW, LoadCursorW, RegisterClassW, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, CS_HREDRAW,
    CS_VREDRAW, ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GWLP_WNDPROC, HTCAPTION, HTCLIENT,
    HWND_TOPMOST, IDC_ARROW, SWP_SHOWWINDOW, SW_SHOW, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_SETFOCUS,
    WM_SETFONT, WINDOW_STYLE, WNDCLASSW, WNDPROC, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WS_VISIBLE,
};

use crate::app;
use crate::config::Edge;
use crate::platform::win::{dpi_scale, hi_word, lo_word, scaled_px};
use crate::strutil::{t, Locale, S};
use crate::ui::render::{argb, Align, Canvas};

const W: i32 = 700;
const H: i32 = 480;

// Dark "glass card" palette shared with the text-input box.
const BG: u32 = argb(255, 0x14, 0x16, 0x1B);
const PANEL: u32 = argb(255, 0x1B, 0x1E, 0x25);
const FIELD: u32 = argb(255, 0x1C, 0x1F, 0x27);
const BORDER: u32 = argb(255, 0x2D, 0x32, 0x3D);
const CHIP: u32 = argb(255, 0x1E, 0x22, 0x2A);
const CHIP_HOVER: u32 = argb(255, 0x27, 0x2C, 0x36);
const BLUE: u32 = argb(255, 0x3B, 0x82, 0xF6);
const BLUE_HOVER: u32 = argb(255, 0x5A, 0x98, 0xFF);
const FG: u32 = argb(255, 0xE8, 0xEA, 0xED);
const FG_DIM: u32 = argb(255, 0xB6, 0xC0, 0xCF);
const FG_FAINT: u32 = argb(255, 0x7D, 0x88, 0x99);
const RED: u32 = argb(255, 0xE5, 0x48, 0x4D);
const PLATE: u32 = argb(255, 0x0B, 0x0D, 0x12);
const ON_BLUE: u32 = argb(255, 0xFF, 0xFF, 0xFF);
const LINE: u32 = argb(255, 0x23, 0x28, 0x31);

/// BGR (COLORREF) equivalents for the EDIT control.
const FIELD_BGR: u32 = 0x271F1C;
const FG_BGR: u32 = 0xEDEAE8;
const PLACEHOLDER_BGR: u32 = 0x8C7A6F;

const EDGES: [(Edge, S); 5] = [
    (Edge::Off, S::BgNone),
    (Edge::Top, S::StripTop),
    (Edge::Bottom, S::StripBottom),
    (Edge::Left, S::StripLeft),
    (Edge::Right, S::StripRight),
];
const SIZES: [(i32, &str); 4] = [(0, "Auto"), (48, "48"), (72, "72"), (96, "96")];

// Button indices inside buttons(): 0..5 edges, 5..9 sizes, 9 save,
// 10 cancel, 11 close (the X in the title corner).
const IDX_SAVE: usize = 9;
const IDX_CANCEL: usize = 10;
const IDX_CLOSE: usize = 11;

struct Editor {
    edge: Edge,
    size: i32,
    locale: Locale,
    k: f32,
    edit: HWND,
    font: HFONT,
    brush: HBRUSH,
    hover: Option<usize>,
}

thread_local! {
    static UI: RefCell<Option<Editor>> = const { RefCell::new(None) };
}

static HWND_CELL: AtomicIsize = AtomicIsize::new(0);
/// Original EDIT window procedure (we subclass it only to paint the grey
/// placeholder while the field is empty).
static EDIT_OLD_PROC: AtomicIsize = AtomicIsize::new(0);

fn window() -> Option<HWND> {
    let v = HWND_CELL.load(Ordering::Relaxed);
    (v != 0).then_some(HWND(v as *mut core::ffi::c_void))
}

/// Open the editor (or raise it if it is already up).
pub fn open() {
    if let Some(h) = window() {
        unsafe {
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    let (edge, text, size, locale) = app::swap(|h| {
        (h.prefs.edge, h.prefs.strip.clone(), h.prefs.strip_h, h.locale)
    })
    .unwrap_or((Edge::Off, String::new(), 0, Locale::En));

    let Ok(h) = create() else { return };
    HWND_CELL.store(h.0 as isize, Ordering::Relaxed);
    let win_title = crate::platform::win::wide(t(locale, S::StripEditTitle));
    unsafe {
        let _ = SetWindowTextW(h, PCWSTR(win_title.as_ptr()));
    }
    let k = dpi_scale(h);

    // Centre on the primary work area.
    let (sw, sh) = (scaled_px(W, k), scaled_px(H, k));
    let mut work = RECT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut _ as *mut core::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let _ = SetWindowPos(
            h,
            HWND_TOPMOST,
            work.left + (work.right - work.left - sw) / 2,
            work.top + (work.bottom - work.top - sh) / 2,
            sw,
            sh,
            SWP_SHOWWINDOW,
        );
    }

    // The real text field, sitting inside the rounded field card.
    let (ex, ey, ew, eh) = edit_rect(k);
    let edit = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            PCWSTR::null(),
            // The ES_* edit styles are plain i32 constants, not WINDOW_STYLE.
            WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32),
            ex,
            ey,
            ew,
            eh,
            h,
            None,
            HINSTANCE(GetModuleHandleW(None).map(|m| m.0).unwrap_or_default()),
            None,
        )
    }
    .unwrap_or_default();

    let font = unsafe {
        let face: Vec<u16> = "Segoe UI".encode_utf16().chain(std::iter::once(0)).collect();
        CreateFontW(
            scaled_px(16, k),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            0,
            0,
            0,
            FF_DONTCARE.0 as u32,
            PCWSTR(face.as_ptr()),
        )
    };
    let brush = unsafe { CreateSolidBrush(COLORREF(FIELD_BGR)) };
    UI.with(|c| {
        *c.borrow_mut() = Some(Editor { edge, size, locale, k, edit, font, brush, hover: None })
    });
    unsafe {
        let _ = SendMessageW(edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        let old = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as isize);
        EDIT_OLD_PROC.store(old, Ordering::Relaxed);
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = SetWindowTextW(edit, PCWSTR(wide.as_ptr()));
        let _ = InvalidateRect(edit, None, true);
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
        let _ = SetFocus(edit);
    }
    repaint(h);
}

/// Right click on the toolbar button: show the editor, or close it again
/// when it is already up. Closing this way is a plain dismiss (like Cancel /
/// Esc) — use the Save button to commit the text and edge settings.
pub fn toggle() {
    if let Some(h) = window() {
        apply(h, false);
    } else {
        open();
    }
}

fn close(h: HWND) {
    UI.with(|c| {
        if let Some(u) = c.borrow_mut().take() {
            unsafe {
                let _ = DeleteObject(u.font);
                let _ = DeleteObject(u.brush);
            }
        }
    });
    EDIT_OLD_PROC.store(0, Ordering::Relaxed);
    unsafe {
        let _ = DestroyWindow(h);
    }
    HWND_CELL.store(0, Ordering::Relaxed);
}

fn create() -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_),
            hInstance: HINSTANCE(hinst.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("rscStrip"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("rscStrip"),
            w!("RSC special note"),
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

// ---- layout (logical px, scaled at use) ----

fn edit_rect(k: f32) -> (i32, i32, i32, i32) {
    (
        scaled_px(44, k),
        scaled_px(200, k),
        scaled_px(364, k),
        scaled_px(94, k),
    )
}

/// `n` equal-width pill buttons in one row.
fn chip_row(k: f32, x: f32, y: f32, total_w: f32, h: f32, n: usize) -> Vec<(f32, f32, f32, f32)> {
    let gap = 8.0 * k;
    let bw = (total_w - gap * (n as f32 - 1.0)) / n as f32;
    (0..n)
        .map(|i| (x + i as f32 * (bw + gap), y, bw, h))
        .collect()
}

fn buttons(k: f32) -> Vec<(f32, f32, f32, f32)> {
    let mut v = chip_row(k, 28.0 * k, 114.0 * k, 396.0 * k, 36.0 * k, EDGES.len());
    v.extend(chip_row(k, 28.0 * k, 344.0 * k, 396.0 * k, 34.0 * k, SIZES.len()));
    let bw = 104.0 * k;
    let bh = 38.0 * k;
    let by = 416.0 * k;
    let sx = (W as f32 - 28.0) * k - bw;
    v.push((sx, by, bw, bh)); // save
    v.push((sx - 10.0 * k - bw, by, bw, bh)); // cancel
    v.push(((W as f32 - 58.0) * k, 12.0 * k, 44.0 * k, 44.0 * k)); // close
    v
}

fn hit(k: f32, x: i32, y: i32) -> Option<usize> {
    let (fx, fy) = (x as f32, y as f32);
    buttons(k)
        .iter()
        .position(|(bx, by, bw, bh)| fx >= *bx && fx < bx + bw && fy >= *by && fy < by + bh)
}

fn edit_text(u: &Editor) -> String {
    unsafe {
        let n = GetWindowTextLengthW(u.edit);
        if n <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(u.edit, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

// ---- placeholder (painted inside the EDIT control while it is empty) ----

unsafe fn draw_placeholder(edit: HWND) {
    if GetWindowTextLengthW(edit) > 0 {
        return;
    }
    let Some((hint, font, k)) = UI.with(|c| {
        c.borrow()
            .as_ref()
            .map(|u| (t(u.locale, S::StripPlaceholder).to_string(), u.font, u.k))
    }) else {
        return;
    };
    let mut rc = RECT::default();
    if GetClientRect(edit, &mut rc).is_err() {
        return;
    }
    rc.left += scaled_px(1, k);
    rc.right -= scaled_px(2, k);
    let hdc = GetDC(edit);
    if hdc.0.is_null() {
        return;
    }
    let old_font = SelectObject(hdc, font);
    let _ = SetBkMode(hdc, TRANSPARENT);
    let old_color = SetTextColor(hdc, COLORREF(PLACEHOLDER_BGR));
    let mut wide: Vec<u16> = hint.encode_utf16().collect();
    let _ = DrawTextW(
        hdc,
        &mut wide,
        &mut rc,
        DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
    );
    let _ = SetTextColor(hdc, old_color);
    let _ = SelectObject(hdc, old_font);
    let _ = ReleaseDC(edit, hdc);
}

unsafe extern "system" fn edit_proc(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let old: WNDPROC = std::mem::transmute(EDIT_OLD_PROC.load(Ordering::Relaxed));
    let res = CallWindowProcW(old, h, msg, wparam, lparam);
    match msg {
        WM_PAINT => draw_placeholder(h),
        WM_SETFOCUS | WM_KILLFOCUS => {
            let _ = InvalidateRect(h, None, false);
        }
        _ => {}
    }
    res
}

// ---- painting ----

fn repaint(h: HWND) {
    unsafe {
        let _ = InvalidateRect(h, None, false);
    }
}

fn draw_chip(canvas: &Canvas, r: &(f32, f32, f32, f32), label: &str, active: bool, hovered: bool, k: f32) {
    let (x, y, w, h) = *r;
    let bg = if active {
        if hovered { BLUE_HOVER } else { BLUE }
    } else if hovered {
        CHIP_HOVER
    } else {
        CHIP
    };
    canvas.fill_rounded(x, y, w, h, h / 2.0, bg);
    if !active {
        canvas.stroke_rounded(x + 0.5, y + 0.5, w - 1.0, h - 1.0, (h - 1.0) / 2.0, 1.0 * k, BORDER);
    }
    let fg = if active { ON_BLUE } else if hovered { FG } else { FG_DIM };
    canvas.text(label, x, y, w, h, 13.0 * k, fg, false, active, Align::Center);
}

fn draw_action(canvas: &Canvas, r: &(f32, f32, f32, f32), label: &str, primary: bool, hovered: bool, k: f32) {
    let (x, y, w, h) = *r;
    let bg = if primary {
        if hovered { BLUE_HOVER } else { BLUE }
    } else if hovered {
        CHIP_HOVER
    } else {
        CHIP
    };
    canvas.fill_rounded(x, y, w, h, h / 2.0, bg);
    if !primary {
        canvas.stroke_rounded(x + 0.5, y + 0.5, w - 1.0, h - 1.0, (h - 1.0) / 2.0, 1.0 * k, BORDER);
    }
    let fg = if primary { ON_BLUE } else if hovered { FG } else { FG_DIM };
    canvas.text(label, x, y, w, h, 13.0 * k, fg, false, primary, Align::Center);
}

fn truncate(s: &str, n: usize) -> String {
    let mut it = s.chars();
    let mut out = String::new();
    for _ in 0..n {
        match it.next() {
            Some(c) => out.push(c),
            None => return out,
        }
    }
    if it.next().is_some() {
        out.push('…');
    }
    out
}

/// Live preview: a small mock recording area with the band attached to the
/// chosen edge, carrying the first line of the typed text.
fn draw_preview(canvas: &Canvas, u: &Editor, k: f32) {
    let p = |v: f32| v * k;
    canvas.fill_rounded(p(448.0), p(90.0), p(224.0), p(300.0), p(16.0), PANEL);
    canvas.stroke_rounded(
        p(448.0) + 0.5,
        p(90.0) + 0.5,
        p(224.0) - 1.0,
        p(300.0) - 1.0,
        p(16.0),
        1.0 * k,
        BORDER,
    );
    canvas.text(
        t(u.locale, S::StripPreview),
        p(464.0), p(102.0), p(190.0), p(20.0), p(12.0), FG_FAINT, false, false, Align::Left,
    );

    let (mx, my, mw, mh) = (p(464.0), p(132.0), p(192.0), p(170.0));
    // Mock recording area: a pale window with a couple of faux content lines.
    canvas.fill_rounded(mx, my, mw, mh, p(10.0), argb(255, 0xE6, 0xEB, 0xF3));
    canvas.fill_rounded(mx + p(16.0), my + p(46.0), mw - p(32.0), mh - p(62.0), p(7.0), argb(255, 0xF7, 0xF9, 0xFC));
    canvas.fill_rounded(mx + p(28.0), my + p(60.0), mw - p(84.0), p(6.0), p(3.0), argb(255, 0xC8, 0xD1, 0xDF));
    canvas.fill_rounded(mx + p(28.0), my + p(74.0), mw - p(104.0), p(6.0), p(3.0), argb(255, 0xD8, 0xDF, 0xEA));
    canvas.fill_rounded(mx + p(28.0), my + p(88.0), mw - p(120.0), p(6.0), p(3.0), argb(255, 0xD8, 0xDF, 0xEA));

    if u.edge == Edge::Off {
        canvas.text(
            t(u.locale, S::StripHidden),
            p(464.0), p(318.0), p(192.0), p(18.0), p(11.0), FG_FAINT, false, false, Align::Left,
        );
        return;
    }

    let text = edit_text(u);
    let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let horizontal = matches!(u.edge, Edge::Top | Edge::Bottom);
    let auto_t = if horizontal { 56.0 } else { 240.0 };
    let real = if u.size > 0 { u.size as f32 } else { auto_t };
    let t_logical = if horizontal {
        (real * 0.42).clamp(16.0, 40.0)
    } else {
        (real * 0.18).clamp(18.0, 38.0)
    };
    let tpx = p(t_logical);
    let (bx, by, bw, bh) = match u.edge {
        Edge::Top => (mx, my, mw, tpx),
        Edge::Bottom => (mx, my + mh - tpx, mw, tpx),
        Edge::Left => (mx, my, tpx, mh),
        Edge::Right => (mx + mw - tpx, my, tpx, mh),
        Edge::Off => unreachable!(),
    };
    canvas.fill_rect(bx, by, bw, bh, PLATE);
    let ink = argb(255, 0xE8, 0xEA, 0xED);
    if !first_line.is_empty() {
        if horizontal {
            let short = truncate(first_line, 16);
            let ts = (tpx * 0.48).clamp(p(9.0), p(15.0));
            canvas.text(
                &short, bx + p(10.0), by, bw - p(20.0), bh, ts,
                ink, false, false, Align::Left,
            );
        } else {
            // A vertical band is narrow in the thumbnail: stack the text
            // characters down it so the note text is visible for left/right
            // just like it is for top/bottom.
            let ts = (tpx * 0.30).clamp(p(9.0), p(14.0));
            let lh = ts * 1.22;
            let avail = (bh - p(10.0)).max(lh);
            let max_chars = ((avail / lh).floor() as usize).max(1);
            let chars: Vec<char> = first_line.chars().filter(|c| !c.is_whitespace()).collect();
            let truncated = chars.len() > max_chars;
            let shown = if truncated { max_chars.saturating_sub(1) } else { chars.len() };
            let total_rows = shown + usize::from(truncated);
            let mut ty = by + (bh - lh * total_rows as f32) / 2.0;
            for c in chars.iter().take(shown) {
                let cs = c.to_string();
                canvas.text(&cs, bx, ty, bw, lh, ts, ink, false, true, Align::Center);
                ty += lh;
            }
            if truncated {
                canvas.text("…", bx, ty, bw, lh, ts, ink, false, true, Align::Center);
            }
        }
    }
    let edge_name = EDGES
        .iter()
        .find(|(e, _)| *e == u.edge)
        .map(|(_, s)| t(u.locale, *s))
        .unwrap_or("");
    let caption = format!("{} · {} px", edge_name, real as i32);
    canvas.text(
        &caption,
        p(464.0), p(318.0), p(192.0), p(18.0), p(11.0), FG_FAINT, false, false, Align::Left,
    );
}

fn draw(hdc: windows::Win32::Graphics::Gdi::HDC) {
    UI.with(|c| {
        let b = c.borrow();
        let Some(u) = b.as_ref() else { return };
        let k = u.k;
        let (cw, ch) = (scaled_px(W, k), scaled_px(H, k));
        let Some(canvas) = Canvas::new(cw, ch) else { return };
        let p = |v: f32| v * k;
        canvas.fill_rect(0.0, 0.0, cw as f32, ch as f32, BG);

        // Title: red accent bar + name, close X on the right.
        canvas.fill_rounded(p(28.0), p(25.0), p(4.0), p(20.0), p(2.0), RED);
        canvas.text(
            t(u.locale, S::StripEditTitle),
            p(42.0), p(18.0), p(360.0), p(34.0), p(19.0), FG, false, true, Align::Left,
        );
        let close_hover = u.hover == Some(IDX_CLOSE);
        let (cx, cy) = (p(W as f32 - 36.0), p(34.0));
        if close_hover {
            canvas.fill_circle(cx, cy, p(16.0), argb(255, 0x25, 0x2A, 0x34));
        }
        let cd = p(6.0);
        let xcol = if close_hover { FG } else { FG_FAINT };
        canvas.line(cx - cd, cy - cd, cx + cd, cy + cd, p(1.7), xcol);
        canvas.line(cx - cd, cy + cd, cx + cd, cy - cd, p(1.7), xcol);
        canvas.fill_rect(p(28.0), p(76.0), cw as f32 - p(56.0), p(1.0), LINE);

        // Section labels.
        canvas.text(
            t(u.locale, S::StripEdge),
            p(28.0), p(88.0), p(300.0), p(20.0), p(12.5), FG_FAINT, false, false, Align::Left,
        );
        canvas.text(
            t(u.locale, S::StripText),
            p(28.0), p(162.0), p(200.0), p(20.0), p(12.5), FG_FAINT, false, false, Align::Left,
        );
        canvas.text(
            t(u.locale, S::StripEachLine),
            p(28.0), p(162.0), p(396.0), p(20.0), p(11.0), FG_FAINT, false, false, Align::Right,
        );
        canvas.text(
            t(u.locale, S::StripThick),
            p(28.0), p(320.0), p(300.0), p(20.0), p(12.5), FG_FAINT, false, false, Align::Left,
        );

        // Rounded field behind the real EDIT control.
        canvas.fill_rounded(p(28.0), p(186.0), p(396.0), p(122.0), p(14.0), FIELD);
        canvas.stroke_rounded(
            p(28.0) + 0.5, p(186.0) + 0.5, p(396.0) - 1.0, p(122.0) - 1.0,
            p(14.0), 1.0 * k, BORDER,
        );

        let btns = buttons(k);
        for (i, (edge, name)) in EDGES.iter().enumerate() {
            draw_chip(&canvas, &btns[i], t(u.locale, *name), u.edge == *edge, u.hover == Some(i), k);
        }
        for (j, (v, name)) in SIZES.iter().enumerate() {
            let idx = EDGES.len() + j;
            let label = if *v == 0 { t(u.locale, S::StripAuto).to_string() } else { name.to_string() };
            draw_chip(&canvas, &btns[idx], &label, u.size == *v, u.hover == Some(idx), k);
        }

        // Footer.
        canvas.fill_rect(p(28.0), p(400.0), cw as f32 - p(56.0), p(1.0), LINE);
        draw_action(&canvas, &btns[IDX_CANCEL], t(u.locale, S::StripCancel), false, u.hover == Some(IDX_CANCEL), k);
        draw_action(&canvas, &btns[IDX_SAVE], t(u.locale, S::StripSave), true, u.hover == Some(IDX_SAVE), k);

        draw_preview(&canvas, u, k);
        canvas.blit(hdc);
    });
}

// ---- input ----

fn apply(h: HWND, save: bool) {
    if save {
        let vals = UI.with(|c| {
            let b = c.borrow();
            b.as_ref().map(|u| (u.edge, edit_text(u), u.size))
        });
        if let Some((edge, text, size)) = vals {
            app::on_strip_set(edge, text, size);
        }
    }
    close(h);
}

unsafe extern "system" fn proc_(
    h: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // Handle creation messages explicitly: when they fall through to the
        // catch-all below, CreateWindowExW fails (returns NULL with error 0)
        // and the editor never appears.
        0x0081 | 0x0001 => DefWindowProcW(h, msg, wparam, lparam),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(h, &mut ps);
            draw(hdc);
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        // EN_CHANGE from the text field: refresh the live preview and the
        // placeholder inside the field.
        WM_COMMAND => {
            if hi_word(wparam.0 as isize) == 0x0300 {
                repaint(h);
                if let Some(edit) = UI.with(|c| c.borrow().as_ref().map(|u| u.edit)) {
                    let _ = InvalidateRect(edit, None, true);
                }
            }
            LRESULT(0)
        }
        // Dark field: the EDIT control asks for its colours here.
        WM_CTLCOLOREDIT => {
            let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut core::ffi::c_void);
            let _ = SetTextColor(hdc, COLORREF(FG_BGR));
            let _ = SetBkColor(hdc, COLORREF(FIELD_BGR));
            let br = UI.with(|c| c.borrow().as_ref().map(|u| u.brush)).unwrap_or_default();
            LRESULT(br.0 as isize)
        }
        // Drag the dialog by its title bar, not by the controls.
        WM_NCHITTEST => {
            let k = UI.with(|c| c.borrow().as_ref().map(|u| u.k)).unwrap_or(1.0);
            let mut r = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(h, &mut r);
            let (x, y) = (lo_word(lparam.0) - r.left, hi_word(lparam.0) - r.top);
            if y < scaled_px(74, k) && hit(k, x, y).is_none() {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_MOUSEMOVE => {
            let (x, y) = (lo_word(lparam.0), hi_word(lparam.0));
            let changed = UI.with(|c| {
                let mut b = c.borrow_mut();
                let Some(u) = b.as_mut() else { return false };
                let hv = hit(u.k, x, y);
                let ch = hv != u.hover;
                u.hover = hv;
                ch
            });
            if changed {
                repaint(h);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = (lo_word(lparam.0), hi_word(lparam.0));
            let idx = UI.with(|c| c.borrow().as_ref().and_then(|u| hit(u.k, x, y)));
            let Some(i) = idx else { return LRESULT(0) };
            let n_edges = EDGES.len();
            let n_sizes = SIZES.len();
            if i < n_edges {
                UI.with(|c| {
                    if let Some(u) = c.borrow_mut().as_mut() {
                        u.edge = EDGES[i].0;
                    }
                });
                repaint(h);
            } else if i < n_edges + n_sizes {
                UI.with(|c| {
                    if let Some(u) = c.borrow_mut().as_mut() {
                        u.size = SIZES[i - n_edges].0;
                    }
                });
                repaint(h);
            } else if i == IDX_SAVE {
                apply(h, true);
            } else {
                // Cancel or the title-bar close X: dismiss without saving.
                apply(h, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 as u16 == windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0 => {
            apply(h, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            HWND_CELL.store(0, Ordering::Relaxed);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wparam, lparam),
    }
}
