//! The floating control toolbar: a layered, topmost, custom-painted strip of
//! buttons — logo (menu), record/pause, stop, snapshot, snap-to-window,
//! camera, sound cycle, close — plus a timer and the dimensions readout.
//! No common controls involved; the brand mark doubles as the menu button.

use std::cell::RefCell;
use std::sync::atomic::Ordering;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    GetCursorPos, GetWindowRect, KillTimer, LoadCursorW, LoadIconW,
    PostMessageW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, CS_HREDRAW,
    CS_VREDRAW, HMENU, IDC_ARROW, MENU_ITEM_FLAGS, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_CLOSE, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::app::{self, Phase};
use crate::config::{Bg, Loc, Src};
use crate::platform::{self, MSG_DONE, MSG_SHOT, MSG_TRAY, HK_PAUSE, HK_REC, HK_SHOT, HK_SNIP, HK_STOP};
use crate::strutil::{t, Locale, S};
use crate::ui::render::{argb, with_alpha, Canvas};
use crate::ui::{self, cam, frame, strip, UiFacts};

/// Scale a logical pixel value by DPI (thin wrapper over platform::win).
fn sp(v: i32, k: f32) -> i32 {
    crate::platform::win::scaled_px(v, k)
}

const WM_MOUSELEAVE: u32 = 0x02A3;

const TIMER_TICK: usize = 1;
const TIMER_TIP: usize = 2;

const BASE_H: i32 = 46;
const PAD: i32 = 10;
const BTN: i32 = 30;
const LOGO: i32 = 40;
const GAP: i32 = 4;
const SEP: i32 = 12;

const IDC_SOUND_OFF: usize = 10;
const IDC_SOUND_LOOP: usize = 11;
const IDC_SOUND_MIC: usize = 12;
const IDC_SOUND_BOTH: usize = 13;
const IDC_LOCALE_EN: usize = 20;
const IDC_LOCALE_ZH: usize = 21;
const IDC_EXPORT: usize = 30;
const IDC_FOLDER: usize = 31;
const IDC_PREFS: usize = 32;
const IDC_COMBOS: usize = 33;
const IDC_GLOW: usize = 34;
const IDC_KEYS: usize = 35;
// Dedicated block for the nine snapshot-background choices. It must not
// overlap IDC_ZOOM / IDC_ABOUT / IDC_QUIT etc. (it used to start at 36 and
// stole those commands).
const IDC_BACKDROP: usize = 100;
const IDC_ZOOM: usize = 38;
const IDC_AUTOSTART: usize = 39;
const IDC_ABOUT: usize = 40;
const IDC_QUIT: usize = 41;
const IDC_SHOWHIDE: usize = 42;

// Light toolbar theme: dark ink on a white plate.
const FG: u32 = argb(255, 0x1C, 0x20, 0x28);
const FG_DIM: u32 = argb(95, 0x1C, 0x20, 0x28);
const FG_FAINT: u32 = argb(255, 0x66, 0x6E, 0x7C);
const BLUE: u32 = argb(255, 0x2E, 0x6B, 0xE6);
const RED: u32 = argb(255, 0xE5, 0x48, 0x4D);

/// Toolbar icon bitmaps rendered from the SVG assets (128×128 premultiplied
/// BGRA). The glow/key icons are always drawn in full colour: an enabled
/// switch is marked by the red outline, never by fading the artwork.
const ICON_PX: i32 = 128;
const ICON_APP: &[u8] = include_bytes!("../../assets/icon_app.bgra");
const ICON_KEYS: &[u8] = include_bytes!("../../assets/icon_keys.bgra");
const ICON_GLOW: &[u8] = include_bytes!("../../assets/icon_glow.bgra");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolBtn {
    Logo,
    Record,
    Stop,
    Shot,
    Snap,
    Camera,
    Sound,
    Glow,
    Keys,
    Text,
    Strip,
    Export,
    Folder,
    Settings,
    Close,
}

struct BarPlan {
    w: i32,
    h: i32,
    btns: [(ToolBtn, RECT); 15],
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

fn arrange(k: f32) -> BarPlan {
    let s = |v: i32| sp(v, k);
    let h = s(BASE_H);
    let btn = s(BTN);
    let y = (h - btn) / 2;
    let logo_sz = s(LOGO);
    let mut x = s(PAD);
    // The app logo leads the toolbar and is a little larger than the icons.
    let logo_r = rect(x, (h - logo_sz) / 2, logo_sz, logo_sz);
    x += logo_sz + s(GAP);
    let snap = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let rec = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let stop = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let shot = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let camera = rect(x, y, btn, btn);
    x += btn + s(SEP);
    let sound = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let glow = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let keys = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let text = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let strip = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let export = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let folder = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let settings = rect(x, y, btn, btn);
    x += btn + s(GAP);
    let close = rect(x, y, btn, btn);
    x += btn + s(PAD);
    BarPlan {
        w: x,
        h,
        btns: [
            (ToolBtn::Logo, logo_r),
            (ToolBtn::Snap, snap),
            (ToolBtn::Record, rec),
            (ToolBtn::Stop, stop),
            (ToolBtn::Shot, shot),
            (ToolBtn::Camera, camera),
            (ToolBtn::Sound, sound),
            (ToolBtn::Glow, glow),
            (ToolBtn::Keys, keys),
            (ToolBtn::Text, text),
            (ToolBtn::Strip, strip),
            (ToolBtn::Export, export),
            (ToolBtn::Folder, folder),
            (ToolBtn::Settings, settings),
            (ToolBtn::Close, close),
        ],
    }
}

fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// A left-button drag in progress on the toolbar: the screen cursor position
/// and window rectangle at press time. `moved` flips once the pointer travels
/// far enough that this is a drag (move the bar) rather than a click.
#[derive(Clone, Copy)]
struct Drag {
    cursor: POINT,
    win: RECT,
    moved: bool,
}

#[derive(Default)]
struct BarState {
    hover: Option<ToolBtn>,
    pressed: Option<ToolBtn>,
    tracking: bool,
    drag: Option<Drag>,
}

thread_local! {
    static BAR: RefCell<BarState> = RefCell::new(BarState::default());
}

/// Whether a toolbar drag is currently moving the window.
pub fn is_dragging() -> bool {
    BAR.with(|b| b.borrow().drag.map(|d| d.moved).unwrap_or(false))
}

fn alive(btn: ToolBtn, phase: Phase) -> bool {
    match btn {
        ToolBtn::Record => phase != Phase::Saving,
        ToolBtn::Stop => matches!(phase, Phase::Recording | Phase::Paused),
        ToolBtn::Shot => phase != Phase::Saving,
        ToolBtn::Snap => true, // snap works during recording too
        ToolBtn::Sound => phase == Phase::Idle,
        ToolBtn::Glow | ToolBtn::Keys | ToolBtn::Camera | ToolBtn::Logo | ToolBtn::Close => true,
        ToolBtn::Settings => true,
        ToolBtn::Folder => true,
        ToolBtn::Text => true,
        // The strip is baked into a recording when it starts, so its switch
        // only makes sense while idle.
        ToolBtn::Strip => phase == Phase::Idle,
        ToolBtn::Export => true,
    }
}

/// Buttons that are switches rather than actions. Their "on" state is shown
/// by a red outline around the button; the icon itself keeps its own colours.
fn toggled(btn: ToolBtn, facts: &UiFacts) -> bool {
    match btn {
        ToolBtn::Glow => facts.glow,
        ToolBtn::Keys => facts.keys,
        ToolBtn::Text => facts.text_active,
        ToolBtn::Strip => facts.strip,
        _ => false,
    }
}

/// Create the toolbar and register it as the app's tray owner.
pub fn create() -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(toolbar_proc),
            hInstance: HINSTANCE(hinst.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(HINSTANCE(hinst.0), PCWSTR(1 as *const u16)).unwrap_or_default(),
            lpszClassName: w!("rscToolbar"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err("RegisterClassW(rscToolbar) failed".into());
        }
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("rscToolbar"),
            w!("RSC controls"),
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
        ui::stash_toolbar(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Ok(hwnd)
    }
}

/// Dock the toolbar to the viewport: centered below the region, else above
/// it, else tucked inside its bottom-right corner (where capture exclusion
/// hides it).
pub fn place(toolbar: HWND, viewport: HWND) {
    if is_dragging() {
        return;
    }
    let k = ui::dpi_scale(toolbar);
    let l = arrange(k);
    // Once the user has dragged the toolbar somewhere, leave it there: a
    // saved position wins over the automatic docking below the viewport.
    if let Some(Some((bx, by))) = app::swap(|h| h.prefs.bar) {
        unsafe {
            let _ = SetWindowPos(toolbar, HWND::default(), bx, by, l.w, l.h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        return;
    }
    let (cl, ct, cw, ch) = frame::grab_rect(viewport);
    // Sit tight under the frame's border (the visible border extends a few
    // pixels past the capture rectangle).
    let gap = sp(6, k);

    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mon = unsafe { MonitorFromWindow(viewport, MONITOR_DEFAULTTONEAREST) };
    unsafe {
        let _ = GetMonitorInfoW(mon, &mut mi);
    }
    let work = mi.rcWork;

    let mut x = cl + (cw - l.w) / 2;
    x = x.clamp(work.left + 8, (work.right - l.w - 8).max(work.left + 8));
    let mut y = ct + ch + gap;
    if y + l.h > work.bottom - 8 {
        y = ct - gap - l.h - sp(28, k); // above, clearing the size chip
        if y < work.top + 8 {
            x = (cl + cw - l.w - gap).max(work.left + 8);
            y = ct + ch - l.h - gap;
        }
    }
    unsafe {
        let _ = SetWindowPos(toolbar, HWND::default(), x, y, l.w, l.h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn paint_speaker(canvas: &Canvas, cx: f32, cy: f32, k: f32, color: u32, waves: bool) {
    let s = |v: f32| v * k;
    canvas.polygon(
        &[
            (cx - s(8.0), cy - s(3.5)),
            (cx - s(3.5), cy - s(3.5)),
            (cx + s(1.5), cy - s(8.0)),
            (cx + s(1.5), cy + s(8.0)),
            (cx - s(3.5), cy + s(3.5)),
            (cx - s(8.0), cy + s(3.5)),
        ],
        color,
    );
    if waves {
        canvas.arc(cx + s(1.5), cy, s(5.0), -55.0, 110.0, s(1.7), color);
        canvas.arc(cx + s(1.5), cy, s(8.0), -55.0, 110.0, s(1.7), with_alpha(color, 170));
    }
}

fn paint_mic(canvas: &Canvas, cx: f32, cy: f32, k: f32, color: u32) {
    let s = |v: f32| v * k;
    canvas.fill_rounded(cx - s(2.8), cy - s(8.5), s(5.6), s(10.5), s(2.8), color);
    canvas.arc(cx, cy + s(0.3), s(5.8), 20.0, 140.0, s(1.7), color);
    canvas.line(cx, cy + s(6.1), cx, cy + s(8.3), s(1.7), color);
    canvas.line(cx - s(3.4), cy + s(8.3), cx + s(3.4), cy + s(8.3), s(1.7), color);
}

/// A soft rounded chip behind the two full-colour SVG icons. Their white
/// fills disappear against the white toolbar plate without it.
fn paint_icon_chip(canvas: &Canvas, cx: f32, cy: f32, k: f32) {
    let d = 26.0 * k;
    canvas.fill_rounded(
        cx - d / 2.0,
        cy - d / 2.0,
        d,
        d,
        7.5 * k,
        argb(255, 0xE3, 0xEA, 0xF4),
    );
}

fn paint_icon(canvas: &Canvas, btn: ToolBtn, r: &RECT, facts: &UiFacts, k: f32) {
    let s = |v: f32| v * k;
    let cx = (r.left + r.right) as f32 / 2.0;
    let cy = (r.top + r.bottom) as f32 / 2.0;
    let on = match btn {
        ToolBtn::Glow => facts.glow,
        ToolBtn::Keys => facts.keys,
        _ => alive(btn, facts.phase),
    };
    let fg = if on { FG } else { FG_DIM };

    match btn {
        ToolBtn::Logo => {
            // The app icon, rendered from assets/rec.svg.
            let size = s(22.0);
            canvas.draw_icon(ICON_APP, ICON_PX, ICON_PX, cx - size / 2.0, cy - size / 2.0, size, size);
        }
        ToolBtn::Record => match facts.phase {
            Phase::Idle | Phase::Saving => {
                canvas.fill_circle(cx, cy, s(7.0), if on { RED } else { FG_DIM });
            }
            Phase::Recording => {
                // pause glyph
                let (bw, bh, g) = (s(3.6), s(13.0), s(2.6));
                canvas.fill_rounded(cx - g - bw, cy - bh / 2.0, bw, bh, s(1.4), fg);
                canvas.fill_rounded(cx + g, cy - bh / 2.0, bw, bh, s(1.4), fg);
            }
            Phase::Paused => {
                // resume glyph
                canvas.polygon(
                    &[
                        (cx - s(4.5), cy - s(6.5)),
                        (cx - s(4.5), cy + s(6.5)),
                        (cx + s(6.5), cy),
                    ],
                    fg,
                );
            }
        },
        ToolBtn::Stop => {
            let d = s(12.0);
            canvas.fill_rounded(cx - d / 2.0, cy - d / 2.0, d, d, s(2.5), fg);
        }
        ToolBtn::Shot => {
            let (bw, bh) = (s(17.0), s(12.5));
            canvas.stroke_rounded(cx - bw / 2.0, cy - bh / 2.0 + s(1.0), bw, bh, s(3.0), s(1.7), fg);
            canvas.fill_rounded(cx - s(3.5), cy - bh / 2.0 - s(1.6), s(7.0), s(3.0), s(1.2), fg);
            canvas.circle_stroke(cx, cy + s(1.2), s(3.1), s(1.7), fg);
        }
        ToolBtn::Snap => {
            // a small window hugged by the capture frame's inward corner brackets
            let (ww, hh) = (s(9.5), s(8.0));
            let tracking = crate::ui::frame::is_tracking();
            let col = if tracking { RED } else { BLUE };
            canvas.fill_rounded(cx - ww / 2.0, cy - hh / 2.0, ww, hh, s(1.6), with_alpha(if tracking { RED } else { fg }, 90));
            let (o, a, th) = (s(7.6), s(3.4), s(1.7));
            for (dx, dy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let (bx, by) = (cx + dx * o, cy + dy * o);
                let hx = if dx < 0.0 { bx } else { bx - a };
                let vy = if dy < 0.0 { by } else { by - a };
                canvas.fill_rounded(hx, by - th / 2.0, a, th, s(0.6), col);
                canvas.fill_rounded(bx - th / 2.0, vy, th, a, s(0.6), col);
            }
        }
        ToolBtn::Camera => {
            // presenter silhouette: head + shoulders, accented while live
            let col = if cam::is_open() { BLUE } else { fg };
            canvas.fill_circle(cx, cy - s(3.6), s(3.4), col);
            canvas.fill_rounded(cx - s(6.6), cy + s(1.6), s(13.2), s(8.0), s(4.0), col);
        }
        ToolBtn::Sound => {
            let fg = if on { FG } else { FG_DIM };
            match facts.sound {
                Src::Loop => paint_speaker(canvas, cx, cy, k, fg, true),
                Src::Mic => paint_mic(canvas, cx, cy, k, fg),
                Src::Both => {
                    paint_speaker(canvas, cx - s(1.5), cy, k, fg, false);
                    let (px, py) = (cx + s(6.0), cy - s(5.5));
                    canvas.line(px - s(3.0), py, px + s(3.0), py, s(1.7), fg);
                    canvas.line(px, py - s(3.0), px, py + s(3.0), s(1.7), fg);
                }
                Src::Off => {
                    paint_speaker(canvas, cx, cy, k, FG_DIM, false);
                    canvas.line(cx - s(8.5), cy + s(8.5), cx + s(8.5), cy - s(8.5), s(1.8), RED);
                }
            }
        }
        ToolBtn::Glow => {
            // Cursor/click highlight icon, rendered from assets/cursor-click-highlight.svg.
            // The artwork is mostly white with fine navy outlines, which
            // washes out on the white toolbar: put it on a soft chip so the
            // full-colour icon reads clearly in both states. The red outline
            // shows that the switch is on.
            paint_icon_chip(canvas, cx, cy, k);
            let size = s(26.0);
            canvas.draw_icon(ICON_GLOW, ICON_PX, ICON_PX, cx - size / 2.0, cy - size / 2.0, size, size);
        }
        ToolBtn::Keys => {
            // Keyboard recorder icon, rendered from assets/Keyboard Recorder.svg.
            // Same soft chip as the glow icon for contrast on the white bar.
            paint_icon_chip(canvas, cx, cy, k);
            let size = s(26.0);
            canvas.draw_icon(ICON_KEYS, ICON_PX, ICON_PX, cx - size / 2.0, cy - size / 2.0, size, size);
        }
        ToolBtn::Text => {
            // A text box: rounded frame with a capital T inside.
            let (bw, bh) = (s(20.0), s(16.0));
            canvas.stroke_rounded(cx - bw / 2.0, cy - bh / 2.0, bw, bh, s(3.0), s(1.5), fg);
            let (tw, ty) = (s(4.6), s(2.6));
            canvas.line(cx - tw, cy - ty, cx + tw, cy - ty, s(1.8), fg);
            canvas.line(cx, cy - ty, cx, cy + s(4.3), s(1.8), fg);
        }
        ToolBtn::Strip => {
            // Caption strip: a card with a filled band across the top and
            // two text lines beneath it. Its on/off state is shown by the
            // red outline every toggle button gets (see repaint_from).
            let (bw, bh) = (s(20.0), s(16.0));
            let (x0, y0) = (cx - bw / 2.0, cy - bh / 2.0);
            canvas.stroke_rounded(x0, y0, bw, bh, s(3.2), s(1.5), fg);
            canvas.fill_rounded(x0 + s(1.7), y0 + s(1.7), bw - s(3.4), s(4.6), s(1.2), fg);
            canvas.fill_rounded(x0 + s(4.2), y0 + s(8.6), bw - s(8.4), s(1.5), s(0.7), fg);
            canvas.fill_rounded(x0 + s(4.2), y0 + s(11.5), bw - s(12.4), s(1.5), s(0.7), fg);
        }
        ToolBtn::Export => {
            // Convert video (MP4 / GIF): a film frame with a play mark.
            let (bw, bh) = (s(21.0), s(15.0));
            canvas.stroke_rounded(cx - bw / 2.0, cy - bh / 2.0, bw, bh, s(3.2), s(1.4), fg);
            canvas.polygon(&[
                (cx - s(3.0), cy - s(4.0)),
                (cx - s(3.0), cy + s(4.0)),
                (cx + s(4.5), cy),
            ], fg);
        }
        ToolBtn::Folder => {
            // Folder with a small tab: opens the folder with the videos.
            let fw = s(20.0);
            let fh = s(14.0);
            let (x0, y0) = (cx - fw / 2.0, cy - fh / 2.0);
            canvas.fill_rounded(x0, y0 - s(3.2), s(9.0), s(5.6), s(1.6), fg);
            canvas.fill_rounded(x0, y0, fw, fh, s(3.0), fg);
            // A little slot line under the folder lip.
            canvas.fill_rounded(x0 + s(3.0), y0 + s(3.4), fw - s(6.0), s(1.3), s(0.65), argb(255, 0xFF, 0xFF, 0xFF));
        }
        ToolBtn::Settings => {
            // Three sliders: a compact settings glyph.
            let x0 = cx - s(8.0);
            let rows = [cy - s(5.4), cy, cy + s(5.4)];
            for (i, ty) in rows.iter().enumerate() {
                canvas.fill_rounded(x0, *ty - s(0.9), s(16.0), s(1.8), s(0.9), fg);
                let kx = cx + match i {
                    0 => s(4.2),
                    1 => s(-4.2),
                    _ => s(2.0),
                };
                canvas.fill_circle(kx, *ty, s(2.4), fg);
            }
        }
        ToolBtn::Close => {
            let d = s(5.4);
            canvas.line(cx - d, cy - d, cx + d, cy + d, s(1.7), fg);
            canvas.line(cx - d, cy + d, cx + d, cy - d, s(1.7), fg);
        }
    }
}

/// Repaint the toolbar from a facts snapshot.
pub fn repaint_from(facts: &UiFacts) {
    let toolbar = facts.toolbar_hwnd;
    let k = ui::dpi_scale(toolbar);
    let l = arrange(k);
    let Some(canvas) = Canvas::new(l.w, l.h) else { return };
    let s = |v: i32| sp(v, k) as f32;

    canvas.fill_rounded(0.0, 0.0, l.w as f32, l.h as f32, s(11), argb(250, 0xFF, 0xFF, 0xFF));
    canvas.stroke_rounded(0.5, 0.5, l.w as f32 - 1.0, l.h as f32 - 1.0, s(11), 1.0, argb(38, 0, 0, 0));

    let (hover, pressed) = BAR.with(|b| {
        let b = b.borrow();
        (b.hover, b.pressed)
    });

    for (btn, r) in &l.btns {
        if alive(*btn, facts.phase) && hover == Some(*btn) {
            let a = if pressed == Some(*btn) { 34 } else { 18 };
            let cx = (r.left + r.right) as f32 / 2.0;
            let cy = (r.top + r.bottom) as f32 / 2.0;
            canvas.fill_circle(
                cx,
                cy,
                (r.right - r.left).max(r.bottom - r.top) as f32 / 2.0 + s(2),
                argb(a, 0x1C, 0x20, 0x28),
            );
        }
        paint_icon(&canvas, *btn, r, facts, k);
        if toggled(*btn, facts) {
            // Enabled toggle: just a red border around the button, so the
            // detailed icon artwork keeps its original colours.
            let inset = s(1) as f32;
            canvas.stroke_rounded(
                r.left as f32 + inset,
                r.top as f32 + inset,
                (r.right - r.left) as f32 - inset * 2.0,
                (r.bottom - r.top) as f32 - inset * 2.0,
                s(8),
                1.5 * k,
                RED,
            );
        }
    }

    canvas.present(toolbar);
}

/// Keep the clock chip ticking only while recording (it lives on the frame
/// now, so the toolbar timer also refreshes the viewport).
pub fn sync_timer(facts: &UiFacts) {
    unsafe {
        if facts.phase == Phase::Recording {
            let _ = SetTimer(facts.toolbar_hwnd, TIMER_TICK, 100, None);
        } else {
            let _ = KillTimer(facts.toolbar_hwnd, TIMER_TICK);
        }
    }
}

fn sound_label(locale: Locale, source: Src) -> String {
    match source {
        Src::Off => t(locale, S::SoundOff).to_string(),
        Src::Loop => t(locale, S::SoundLoop).to_string(),
        Src::Mic => t(locale, S::SoundMic).to_string(),
        Src::Both => t(locale, S::SoundBoth).to_string(),
    }
}

fn hover_label(btn: ToolBtn, facts: &UiFacts) -> String {
    let locale = facts.locale;
    match btn {
        ToolBtn::Logo => "RSC 1.0".to_string(),
        ToolBtn::Settings => t(locale, S::MenuSettings).to_string(),
        ToolBtn::Folder => t(locale, S::MenuFolder).to_string(),
        ToolBtn::Record => match facts.phase {
            Phase::Recording => format!("{}  ·  {}", t(locale, S::TipPause), facts.combo_rec),
            Phase::Paused => format!("{}  ·  {}", t(locale, S::TipResume), facts.combo_rec),
            _ => format!("{}  ·  {}", t(locale, S::TipRecord), facts.combo_rec),
        },
        ToolBtn::Stop => format!("{}  ·  {}", t(locale, S::TipStop), facts.combo_stop),
        ToolBtn::Shot => format!("{}  ·  {}", t(locale, S::TipShot), facts.combo_shot),
        ToolBtn::Snap => t(locale, S::TipSnap).to_string(),
        ToolBtn::Camera => t(locale, S::TipCam).to_string(),
        ToolBtn::Glow => t(locale, S::MenuGlow).to_string(),
        ToolBtn::Keys => t(locale, S::MenuKeys2).to_string(),
        ToolBtn::Text => t(locale, S::TipText).to_string(),
        ToolBtn::Strip => t(locale, S::MenuStrip).to_string(),
        ToolBtn::Export => t(locale, S::ExpConvertTip).to_string(),
        ToolBtn::Sound => {
            if facts.phase != Phase::Idle {
                t(locale, S::SoundOff).to_string()
            } else {
                sound_label(locale, facts.sound)
            }
        }
        ToolBtn::Close => t(locale, S::MenuQuit).to_string(),
    }
}

fn probe(toolbar: HWND, x: i32, y: i32) -> Option<ToolBtn> {
    let l = arrange(ui::dpi_scale(toolbar));
    l.btns.iter().find(|(_, r)| inside(r, x, y)).map(|(b, _)| *b)
}

unsafe fn append(menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0); // null-terminated for AppendMenuW
    let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
}

fn check(flag: bool) -> MENU_ITEM_FLAGS {
    if flag {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    }
}

unsafe fn locale_submenu(facts: &UiFacts) -> Option<HMENU> {
    let sub = CreatePopupMenu().ok()?;
    append(sub, check(facts.locale == Locale::En), IDC_LOCALE_EN, "English");
    append(sub, check(facts.locale == Locale::Zh), IDC_LOCALE_ZH, "中文");
    Some(sub)
}

const BACKDROPS: [(Bg, S); 9] = [
    (Bg::None, S::BgNone),
    (Bg::Graphite, S::BgGraphite),
    (Bg::Ocean, S::BgOcean),
    (Bg::Sunset, S::BgSunset),
    (Bg::Snow, S::BgSnow),
    (Bg::Forest, S::BgForest),
    (Bg::Rose, S::BgRose),
    (Bg::Lavender, S::BgLavender),
    (Bg::Sky, S::BgSky),
];

/// Append the nine background choices to `menu`, ticking the current one.
unsafe fn fill_backdrop_menu(menu: HMENU, cur: Bg, locale: Locale) {
    for (i, (bg, name)) in BACKDROPS.iter().enumerate() {
        append(menu, check(*bg == cur), IDC_BACKDROP + i, t(locale, *name));
    }
}

unsafe fn show_menu(toolbar: HWND, menu: HMENU) -> usize {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(toolbar);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        toolbar,
        None,
    );
    let _ = PostMessageW(toolbar, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
    cmd.0 as usize
}

/// Is "rec" registered to start with Windows?
fn autostart_enabled() -> bool {
    let key = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run");
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, key, 0, KEY_READ, &mut hkey).0 != 0 {
            return false;
        }
        let mut bytes = [0u8; 1024];
        let mut len = bytes.len() as u32;
        let ok = RegGetValueW(
            hkey,
            PCWSTR::null(),
            w!("RSC"),
            RRF_RT_REG_SZ,
            None,
            Some(bytes.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok
    }
}

/// Toggle "start with Windows" (HKCU\...\Run).
fn autostart_toggle() -> bool {
    let key = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run");
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, key, 0, KEY_WRITE, &mut hkey).0 != 0 {
            return false;
        }
        let result = if autostart_enabled() {
            RegDeleteValueW(hkey, w!("RSC"))
        } else {
            let exe = match std::env::current_exe() {
                Ok(p) => p.to_string_lossy().into_owned(),
                Err(_) => return false,
            };
            let val = format!("\"{exe}\"");
            // REG_SZ is little-endian UTF-16, null-terminated.
            let bytes: Vec<u8> = val
                .encode_utf16()
                .flat_map(|u| [u as u8, (u >> 8) as u8])
                .chain(Some(0u8))
                .chain(Some(0u8))
                .collect();
            RegSetValueExW(hkey, w!("RSC"), 0, REG_SZ, Some(&bytes))
        };
        let _ = RegCloseKey(hkey);
        result.0 == 0
    }
}

fn dispatch(cmd: usize) {
    match cmd {
        IDC_SOUND_OFF => app::on_sound_pick(Src::Off),
        IDC_SOUND_LOOP => app::on_sound_pick(Src::Loop),
        IDC_SOUND_MIC => app::on_sound_pick(Src::Mic),
        IDC_SOUND_BOTH => app::on_sound_pick(Src::Both),
        IDC_LOCALE_EN => app::on_locale_pick(Loc::En),
        IDC_LOCALE_ZH => app::on_locale_pick(Loc::Zh),
        IDC_EXPORT => export_open(),
        IDC_FOLDER => open_videos_folder(),
        IDC_PREFS => edit_prefs(),
        IDC_COMBOS => crate::ui::remap::open(),
        IDC_GLOW => app::on_glow_toggle(),
        IDC_KEYS => app::on_keys_toggle(),
        IDC_QUIT => app::on_quit(),
        IDC_ZOOM => app::on_zoom_toggle(),
        IDC_ABOUT => show_about(),
        IDC_SHOWHIDE => app::on_show_hide(),
        cmd if (IDC_BACKDROP..=IDC_BACKDROP + 8).contains(&cmd) => {
            let bgs = [
                Bg::None, Bg::Graphite, Bg::Ocean, Bg::Sunset, Bg::Snow,
                Bg::Forest, Bg::Rose, Bg::Lavender, Bg::Sky,
            ];
            app::on_backdrop_pick(bgs[cmd - IDC_BACKDROP]);
        }
        _ => {}
    }
}

fn export_open() {
    if let Some(f) = ui::facts() {
        crate::ui::export::open(f.locale);
    }
}

fn open_videos_folder() {
    let dir = crate::platform::win::videos_dir();
    let _ = std::fs::create_dir_all(&dir);
    // ShellExecuteW opens the folder cleanly (no console window flash).
    let dir_w = platform::win::wide(&dir.to_string_lossy());
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(dir_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn edit_prefs() {
    let path = crate::platform::win::prefs_path();
    if !path.exists() {
        if let Some(h) = app::swap(|h| h.prefs.clone()) {
            let _ = h.save(&path);
        }
    }
    let path_w = platform::win::wide(&path.to_string_lossy());
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            w!("explorer.exe"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn show_combos() {
    if let Some(f) = ui::facts() {
        crate::platform::win::info(&format!(
            "{}:  {}\n{}:  {}\n{}:  {}\n{}:  {}\n\n{}",
            t(f.locale, S::ComboRec),
            f.combo_rec,
            t(f.locale, S::ComboStop),
            f.combo_stop,
            t(f.locale, S::ComboShot),
            f.combo_shot,
            t(f.locale, S::ComboSnip),
            f.combo_snip,
            t(Locale::En, S::ComboRemap)
        ));
    }
}

fn show_about() {
    if let Some(f) = ui::facts() {
        crate::platform::win::info(&format!("RSC 1.0\n{}", t(f.locale, S::AboutBody)));
    }
}

/// Right click on the snapshot button: just the background choices for
/// snapshots, flat in one popup (no app-wide menu).
fn shot_bg_menu(toolbar: HWND) {
    let Some(facts) = ui::facts() else { return };
    let bg = app::swap(|h| h.prefs.shot_bg).unwrap_or(Bg::None);
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        // Menu title: a greyed, unselectable caption row.
        append(
            menu,
            MF_STRING
                | windows::Win32::UI::WindowsAndMessaging::MF_DISABLED
                | windows::Win32::UI::WindowsAndMessaging::MF_GRAYED,
            0,
            t(facts.locale, S::MenuBg),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        fill_backdrop_menu(menu, bg, facts.locale);
        dispatch(show_menu(toolbar, menu));
    }
}

/// Right click on the sound button: the four sound sources, ticking the
/// current one. Left click still cycles through the same four modes.
fn sound_menu(toolbar: HWND) {
    let Some(facts) = ui::facts() else { return };
    let locale = facts.locale;
    let idle = facts.phase == Phase::Idle;
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let sound_flags = |src| {
            let mut f = check(facts.sound == src);
            if !idle {
                f |= windows::Win32::UI::WindowsAndMessaging::MF_GRAYED;
            }
            f
        };
        // Menu title: a greyed, unselectable caption row.
        append(
            menu,
            MF_STRING
                | windows::Win32::UI::WindowsAndMessaging::MF_DISABLED
                | windows::Win32::UI::WindowsAndMessaging::MF_GRAYED,
            0,
            t(locale, S::SoundTitle),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append(menu, sound_flags(Src::Loop), IDC_SOUND_LOOP, t(locale, S::SoundLoop));
        append(menu, sound_flags(Src::Mic), IDC_SOUND_MIC, t(locale, S::SoundMic));
        append(menu, sound_flags(Src::Both), IDC_SOUND_BOTH, t(locale, S::SoundBoth));
        append(menu, sound_flags(Src::Off), IDC_SOUND_OFF, t(locale, S::SoundOff));
        dispatch(show_menu(toolbar, menu));
    }
}

/// Right click on the logo button: language, shortcuts and about only.
fn logo_menu(toolbar: HWND) {
    let Some(facts) = ui::facts() else { return };
    let locale = facts.locale;
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        if let Some(sub) = locale_submenu(&facts) {
            append(menu, MF_POPUP, sub.0 as usize, t(locale, S::MenuLang));
        }
        append(menu, MF_STRING, IDC_COMBOS, t(locale, S::MenuKeys));
        append(menu, MF_STRING, IDC_ABOUT, t(locale, S::MenuAbout));
        dispatch(show_menu(toolbar, menu));
    }
}

/// The tray context menu.
pub fn tray_menu(toolbar: HWND) {
    let Some(facts) = ui::facts() else { return };
    let locale = facts.locale;
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        append(menu, MF_STRING, IDC_SHOWHIDE, t(locale, S::MenuShow));
        append(menu, MF_STRING, IDC_EXPORT, t(locale, S::MenuExport));
        append(menu, MF_STRING, IDC_FOLDER, t(locale, S::MenuFolder));
        if let Some(sub) = locale_submenu(&facts) {
            append(menu, MF_POPUP, sub.0 as usize, t(locale, S::MenuLang));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append(menu, MF_STRING, IDC_QUIT, t(locale, S::MenuQuit));
        dispatch(show_menu(toolbar, menu));
    }
}

unsafe extern "system" fn toolbar_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            // Dragging: move the toolbar with the cursor once the pointer has
            // travelled past a small threshold (so a click stays a click).
            let dragged = BAR.with(|b| {
                let mut b = b.borrow_mut();
                let Some(d) = b.drag.as_mut() else { return None };
                let mut cp = POINT::default();
                let _ = GetCursorPos(&mut cp);
                if !d.moved && ((cp.x - d.cursor.x).abs() > 4 || (cp.y - d.cursor.y).abs() > 4) {
                    d.moved = true;
                }
                if d.moved {
                    Some((d.win.left + cp.x - d.cursor.x, d.win.top + cp.y - d.cursor.y))
                } else {
                    None
                }
            });
            if let Some((nx, ny)) = dragged {
                crate::ui::render::hide();
                let _ = SetWindowPos(hwnd, HWND::default(), nx, ny, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                return LRESULT(0);
            }
            let (x, y) = (
                crate::platform::win::lo_word(lparam.0),
                crate::platform::win::hi_word(lparam.0),
            );
            let new = probe(hwnd, x, y);
            let changed = BAR.with(|b| {
                let mut b = b.borrow_mut();
                let changed = b.hover != new;
                b.hover = new;
                if !b.tracking {
                    b.tracking = true;
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                changed
            });
            if changed {
                crate::ui::render::hide();
                if new.is_some() {
                    let _ = SetTimer(hwnd, TIMER_TIP, 400, None);
                } else {
                    let _ = KillTimer(hwnd, TIMER_TIP);
                }
                if let Some(f) = ui::facts() {
                    repaint_from(&f);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            BAR.with(|b| {
                let mut b = b.borrow_mut();
                b.hover = None;
                b.pressed = None;
                b.tracking = false;
            });
            crate::ui::render::hide();
            let _ = KillTimer(hwnd, TIMER_TIP);
            if let Some(f) = ui::facts() {
                repaint_from(&f);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = (
                crate::platform::win::lo_word(lparam.0),
                crate::platform::win::hi_word(lparam.0),
            );
            let target = probe(hwnd, x, y);
            let mut cp = POINT::default();
            let _ = GetCursorPos(&mut cp);
            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            BAR.with(|b| {
                let mut b = b.borrow_mut();
                b.pressed = target;
                b.drag = Some(Drag { cursor: cp, win: wr, moved: false });
            });
            let _ = SetCapture(hwnd);
            if let Some(f) = ui::facts() {
                repaint_from(&f);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let (x, y) = (
                crate::platform::win::lo_word(lparam.0),
                crate::platform::win::hi_word(lparam.0),
            );
            let target = probe(hwnd, x, y);
            let (pressed, drag_moved) = BAR.with(|b| {
                let mut b = b.borrow_mut();
                let moved = b.drag.take().map(|d| d.moved).unwrap_or(false);
                (b.pressed.take(), moved)
            });
            if drag_moved {
                // Remember where the user dropped the toolbar.
                let mut wr = RECT::default();
                let _ = GetWindowRect(hwnd, &mut wr);
                app::on_bar_moved(wr.left, wr.top);
            } else if let (Some(p), Some(target)) = (pressed, target) {
                if p == target {
                    crate::ui::render::hide();
                    let phase = app::phase();
                    if alive(p, phase) {
                        match p {
                            // The logo is branding only: no click action.
                            ToolBtn::Logo => {}
                            ToolBtn::Record => app::on_record_toggle(),
                            ToolBtn::Stop => app::on_stop(),
                            ToolBtn::Shot => app::on_shot(),
                            ToolBtn::Snap => app::on_snap(),
                            ToolBtn::Camera => app::on_cam_toggle(),
                            ToolBtn::Sound => app::on_sound_cycle(),
                            ToolBtn::Glow => app::on_glow_toggle(),
                            ToolBtn::Keys => app::on_keys_toggle(),
                            ToolBtn::Text => app::on_text_toggle(),
                            // Left click switches the special note on/off;
                            // right click opens/closes its editor.
                            ToolBtn::Strip => app::on_strip_toggle(),
                            ToolBtn::Export => export_open(),
                            // Folder button: same as the Logo's left click.
                            ToolBtn::Folder => open_videos_folder(),
                            // Settings has no left-click action: its menu
                            // opens on right click only.
                            ToolBtn::Settings => {}
                            ToolBtn::Close => app::on_quit(),
                        }
                    }
                }
            }
            if let Some(f) = ui::facts() {
                repaint_from(&f);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = (
                crate::platform::win::lo_word(lparam.0),
                crate::platform::win::hi_word(lparam.0),
            );
            // Right click is per-button now. Most toolbar buttons have no
            // context menu at all; only these four have one:
            //   Shot  -> snapshot background choices
            //   Sound -> the four sound sources
            //   Strip -> open/close its content editor
            //   Logo  -> language / shortcuts / about
            match probe(hwnd, x, y) {
                Some(ToolBtn::Shot) => {
                    crate::ui::render::hide();
                    shot_bg_menu(hwnd);
                }
                Some(ToolBtn::Sound) => {
                    crate::ui::render::hide();
                    sound_menu(hwnd);
                }
                Some(ToolBtn::Strip) => {
                    if alive(ToolBtn::Strip, app::phase()) {
                        crate::ui::render::hide();
                        strip::toggle();
                    }
                }
                // Settings opens the language / shortcuts / about menu.
                // The logo is branding only and has no right-click action.
                Some(ToolBtn::Settings) => {
                    crate::ui::render::hide();
                    logo_menu(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_TICK => {
                    if let Some(f) = ui::facts() {
                        repaint_from(&f);
                        crate::ui::clockwin::tick();
                    }
                }
                TIMER_TIP => {
                    let _ = KillTimer(hwnd, TIMER_TIP);
                    let hover = BAR.with(|b| b.borrow().hover);
                    if let (Some(btn), Some(f)) = (hover, ui::facts()) {
                        let l = arrange(ui::dpi_scale(hwnd));
                        if let Some((_, r)) = l.btns.iter().find(|(b, _)| *b == btn) {
                            let mut wr = RECT::default();
                            let _ = GetWindowRect(hwnd, &mut wr);
                            crate::ui::render::show(
                                &hover_label(btn, &f),
                                wr.left + (r.left + r.right) / 2,
                                wr.top,
                                None,
                            );
                        }
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            match wparam.0 as i32 {
                HK_REC => app::on_record_start(),
                HK_PAUSE => app::on_record_pause(),
                HK_STOP => app::on_stop(),
                HK_SHOT => app::on_shot(),
                HK_SNIP => app::on_snip(),
                _ => {}
            }
            LRESULT(0)
        }
        MSG_TRAY => {
            match lparam.0 as u32 {
                0x0202 => app::on_show_hide(), // WM_LBUTTONUP
                0x0205 => tray_menu(hwnd),     // WM_RBUTTONUP
                _ => {}
            }
            LRESULT(0)
        }
        MSG_SHOT => {
            // Snapshot worker finished: lparam = Boxed String with the
            // outcome ("" on failure). Toast the result; the app's snapshot
            // path already recorded the file name.
            let text = *Box::from_raw(lparam.0 as *mut String);
            if let Some(f) = ui::facts() {
                let msg = if text.is_empty() {
                    t(f.locale, S::ErrShot).to_string()
                } else {
                    format!("{}{text}", t(f.locale, S::Saved))
                };
                toast(&msg);
            }
            LRESULT(0)
        }
        MSG_DONE => {
            // Encoder finished (or failed); lparam = Boxed Option<String>
            // error. Toast the outcome and repaint; the app leaves Saving
            // through its own encoder-done path.
            let err: Option<String> = if lparam.0 == 0 {
                None
            } else {
                Some(*Box::from_raw(lparam.0 as *mut String))
            };
            app::on_encoded(err);
            LRESULT(0)
        }
        WM_CLOSE => {
            // Alt+F4 on the toolbar minimizes to the tray, like the close
            // button; quitting for real goes through the tray or menu Quit.
            app::on_minimize();
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Toast anchored above the toolbar (used for saved/failed messages).
pub fn toast(text: &str) {
    if let Some(f) = ui::facts() {
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(f.toolbar_hwnd, &mut wr);
        }
        crate::ui::render::show(text, (wr.left + wr.right) / 2, wr.top, Some(2600));
    }
}
