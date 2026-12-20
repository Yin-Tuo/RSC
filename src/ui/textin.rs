//! The text input box: opened from the toolbar, it fills the recording
//! region (same screen rectangle as the capture area) so that what the user
//! types is recorded as part of the video. Closing the box (Done) returns to
//! the previous recording view — if the frame was snapped to a window, the
//! app re-snaps to that same window.
//!
//! It is an ordinary window with a real `EDIT` control so typing, selection,
//! clipboard and the IME all work; the chrome is painted with the shared
//! `Canvas` and blitted in `WM_PAINT`. There is no title bar: the text field
//! itself carries a grey placeholder that vanishes as soon as typing starts.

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
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    LoadCursorW, RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, CS_HREDRAW, CS_VREDRAW, ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN,
    GWLP_WNDPROC, HWND_TOPMOST, IDC_ARROW, SWP_SHOWWINDOW, SW_SHOW, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_DESTROY, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT,
    WM_SETFOCUS, WM_SETFONT, WINDOW_STYLE, WNDCLASSW, WNDPROC, WS_CHILD, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::app;
use crate::platform::win::{dpi_scale, hi_word, lo_word, scaled_px, wide};
use crate::strutil::{t, Locale, S};
use crate::ui::render::{argb, Align, Canvas};

/// Window backdrop around the rounded text field.
const BG: u32 = argb(255, 0x14, 0x16, 0x1B);
/// The field the user types into (the EDIT control shares this colour).
const FIELD: u32 = argb(255, 0x1C, 0x1F, 0x27);
const FIELD_BORDER: u32 = argb(255, 0x2D, 0x32, 0x3D);
const BTN: u32 = argb(255, 0x26, 0x2A, 0x33);
const BTN_HOVER: u32 = argb(255, 0x31, 0x36, 0x42);
const ACCENT: u32 = argb(255, 0x3B, 0x82, 0xF6);
const ACCENT_HOVER: u32 = argb(255, 0x5A, 0x98, 0xFF);
const ON_ACCENT: u32 = argb(255, 0xFF, 0xFF, 0xFF);
const FG: u32 = argb(255, 0xE8, 0xEA, 0xED);
const FG_DIM: u32 = argb(255, 0xC3, 0xC9, 0xD3);

/// BGR (COLORREF) equivalents of FIELD / FG / the placeholder grey.
const FIELD_BGR: u32 = 0x271F1C;
const FG_BGR: u32 = 0xEDEAE8;
const PLACEHOLDER_BGR: u32 = 0x96857C;

struct Editor {
    locale: Locale,
    k: f32,
    w: i32,
    h: i32,
    edit: HWND,
    font: HFONT,
    brush: HBRUSH,
    hover: Option<usize>,
}

thread_local! {
    static UI: RefCell<Option<Editor>> = const { RefCell::new(None) };
}

static HWND_CELL: AtomicIsize = AtomicIsize::new(0);
/// The EDIT control's original window procedure (we subclass it only to
/// paint the placeholder text while the field is empty).
static EDIT_OLD_PROC: AtomicIsize = AtomicIsize::new(0);

fn window() -> Option<HWND> {
    let v = HWND_CELL.load(Ordering::Relaxed);
    (v != 0).then_some(HWND(v as *mut core::ffi::c_void))
}

/// Open the text box covering the screen rectangle (x, y, w, h) — the
/// capture region — so that the box is what gets recorded while it is up.
pub fn open_region(x: i32, y: i32, w: i32, h: i32) {
    if window().is_some() {
        return;
    }
    let locale = app::swap(|h| h.locale).unwrap_or(Locale::En);
    let text = app::live_text();
    let Ok(hwnd) = create() else { return };
    HWND_CELL.store(hwnd.0 as isize, Ordering::Relaxed);
    let k = dpi_scale(hwnd);

    unsafe {
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
    }

    // The real multiline text field (caret, selection, clipboard, IME).
    // No scroll bar: the field scrolls on its own and the clean edge looks
    // much better inside the rounded card.
    let (ex, ey, ew, eh) = edit_rect(w, h, k);
    let edit = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32),
            ex,
            ey,
            ew,
            eh,
            hwnd,
            None,
            HINSTANCE(GetModuleHandleW(None).map(|m| m.0).unwrap_or_default()),
            None,
        )
    }
    .unwrap_or_default();

    let font = unsafe {
        let face = wide("Segoe UI");
        CreateFontW(
            scaled_px(18, k),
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
        *c.borrow_mut() = Some(Editor { locale, k, w, h, edit, font, brush, hover: None });
    });

    unsafe {
        let _ = SendMessageW(edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        // Subclass the EDIT so it can draw the grey placeholder while empty.
        let old = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as isize);
        EDIT_OLD_PROC.store(old, Ordering::Relaxed);
        let title = wide(&text);
        let _ = SetWindowTextW(edit, PCWSTR(title.as_ptr()));
        let _ = InvalidateRect(edit, None, true);
        let _ = ShowWindow(hwnd, SW_SHOW);
        activate(hwnd, edit);
    }
    repaint(hwnd);
}

/// Close the text box from code (toolbar button toggle) — the same path as
/// clicking Done: the app restores the previous recording view.
pub fn close_window() {
    if let Some(h) = window() {
        finish(h);
    }
}

fn finish(h: HWND) {
    close(h);
    app::on_text_mode_closed();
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
            lpszClassName: w!("rscTextIn"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("rscTextIn"),
            w!("RSC text"),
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

/// Give the editor keyboard focus. The toolbar button that opens it never
/// activates (WS_EX_NOACTIVATE), so Windows refuses a plain
/// SetForegroundWindow while another app owns the foreground. Temporarily
/// attach to the foreground thread's input queue to get around that.
unsafe fn activate(h: HWND, edit: HWND) {
    let fg = GetForegroundWindow();
    let fg_tid = if fg.0.is_null() { 0 } else { GetWindowThreadProcessId(fg, None) };
    let cur = GetCurrentThreadId();
    let attached = fg_tid != 0 && fg_tid != cur && AttachThreadInput(cur, fg_tid, true).as_bool();
    let _ = SetForegroundWindow(h);
    if attached {
        let _ = AttachThreadInput(cur, fg_tid, false);
    }
    let _ = SetFocus(edit);
}

// ---- layout (pixels, scaled by the window DPI) ----

/// The rounded field that carries the text. Buttons live below it, aligned
/// to its right edge.
fn field_rect(w: i32, h: i32, k: f32) -> (f32, f32, f32, f32) {
    let pad = scaled_px(18, k) as f32;
    let bh = scaled_px(36, k) as f32;
    let gap = 12.0 * k;
    let fw = (w as f32 - pad * 2.0).max(1.0);
    let fh = (h as f32 - pad - (pad + bh + gap)).max(1.0);
    (pad, pad, fw, fh)
}

fn edit_rect(w: i32, h: i32, k: f32) -> (i32, i32, i32, i32) {
    let (fx, fy, fw, fh) = field_rect(w, h, k);
    let ip = scaled_px(18, k);
    let ew = (fw as i32 - ip * 2).max(1);
    let eh = (fh as i32 - ip * 2).max(1);
    (fx as i32 + ip, fy as i32 + ip, ew, eh)
}

/// Buttons: 0 = clear, 1 = done.
fn buttons(w: i32, h: i32, k: f32) -> Vec<(f32, f32, f32, f32)> {
    let bw = scaled_px(92, k) as f32;
    let bh = scaled_px(36, k) as f32;
    let pad = scaled_px(18, k) as f32;
    let bottom = scaled_px(18, k) as f32;
    let y = h as f32 - bottom - bh;
    let done_x = w as f32 - pad - bw;
    vec![(done_x - bw - 10.0 * k, y, bw, bh), (done_x, y, bw, bh)]
}

fn hit(k: f32, w: i32, h: i32, x: i32, y: i32) -> Option<usize> {
    let (fx, fy) = (x as f32, y as f32);
    buttons(w, h, k)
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

/// Called from the EDIT's subclass after its normal WM_PAINT: when the field
/// has no text, draw the hint in grey over the (already painted) field.
unsafe fn draw_placeholder(edit: HWND) {
    if GetWindowTextLengthW(edit) > 0 {
        return;
    }
    let (hint, font) = UI.with(|c| {
        c.borrow()
            .as_ref()
            .map(|u| (t(u.locale, S::TxtHint).to_string(), u.font))
    })
    .unwrap_or_default();
    if hint.is_empty() {
        return;
    }
    let mut rc = RECT::default();
    if GetClientRect(edit, &mut rc).is_err() {
        return;
    }
    let k = UI.with(|c| c.borrow().as_ref().map(|u| u.k)).unwrap_or(1.0);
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

fn draw(hdc: windows::Win32::Graphics::Gdi::HDC) {
    UI.with(|c| {
        let b = c.borrow();
        let Some(u) = b.as_ref() else { return };
        let k = u.k;
        let (cw, ch) = (u.w, u.h);
        let Some(canvas) = Canvas::new(cw, ch) else { return };
        let s = |v: i32| scaled_px(v, k) as f32;
        canvas.fill_rect(0.0, 0.0, cw as f32, ch as f32, BG);

        // Rounded text field: the EDIT control sits inside it and shares its
        // fill colour, so the field reads as one seamless writing surface.
        let (fx, fy, fw, fh) = field_rect(u.w, u.h, k);
        canvas.fill_rounded(fx, fy, fw, fh, s(14), FIELD);
        canvas.stroke_rounded(fx + 0.5, fy + 0.5, fw - 1.0, fh - 1.0, s(14), 1.0, FIELD_BORDER);

        let btns = buttons(u.w, u.h, k);
        for (i, (bx, by, bw, bh)) in btns.iter().enumerate() {
            let done = i == btns.len() - 1;
            let hovered = u.hover == Some(i);
            let (label, bgc, fgc) = if done {
                (
                    t(u.locale, S::TxtDone),
                    if hovered { ACCENT_HOVER } else { ACCENT },
                    ON_ACCENT,
                )
            } else {
                (
                    t(u.locale, S::TxtClear),
                    if hovered { BTN_HOVER } else { BTN },
                    if hovered { FG } else { FG_DIM },
                )
            };
            canvas.fill_rounded(*bx, *by, *bw, *bh, bh / 2.0, bgc);
            canvas.text(&label, *bx, *by, *bw, *bh, 12.0 * k, fgc, false, done, Align::Center);
        }

        canvas.blit(hdc);
    });
}

// ---- input ----

unsafe extern "system" fn proc_(
    h: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(h, &mut ps);
            draw(hdc);
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        // EN_CHANGE from the text field: remember what was typed and refresh
        // the placeholder (it disappears as soon as there is text).
        WM_COMMAND => {
            if hi_word(wparam.0 as isize) == 0x0300 {
                let (txt, edit) = UI
                    .with(|c| c.borrow().as_ref().map(|u| (edit_text(u), u.edit)))
                    .unwrap_or_default();
                app::on_text_changed(txt);
                if !edit.0.is_null() {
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
        WM_MOUSEMOVE => {
            let (x, y) = (lo_word(lparam.0), hi_word(lparam.0));
            let changed = UI.with(|c| {
                let mut b = c.borrow_mut();
                let Some(u) = b.as_mut() else { return false };
                let hv = hit(u.k, u.w, u.h, x, y);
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
            let (idx, edit) = UI.with(|c| {
                let b = c.borrow();
                b.as_ref()
                    .map(|u| (hit(u.k, u.w, u.h, x, y), u.edit))
                    .unwrap_or((None, HWND::default()))
            });
            match idx {
                Some(0) => {
                    // Clear: empty the edit and the saved draft.
                    if !edit.0.is_null() {
                        let empty = [0u16];
                        let _ = SetWindowTextW(edit, PCWSTR(empty.as_ptr()));
                        let _ = SetFocus(edit);
                        app::on_text_changed(String::new());
                    }
                }
                Some(_) => finish(h),
                None => {
                    // Clicking the card margin gives the keyboard back to the
                    // field instead of doing nothing.
                    if !edit.0.is_null() {
                        let _ = SetFocus(edit);
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            finish(h);
            LRESULT(0)
        }
        WM_DESTROY => {
            HWND_CELL.store(0, Ordering::Relaxed);
            LRESULT(0)
        }
        // Swallow keys that bubble up from the EDIT control: Enter must make
        // a newline, never trigger the default button of a dialog.
        WM_KEYDOWN => LRESULT(0),
        _ => DefWindowProcW(h, msg, wparam, lparam),
    }
}
