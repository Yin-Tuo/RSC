//! Region capture. BitBlt from the composited desktop keeps this WYSIWYG:
//! whatever stack of windows is visible inside the region is what gets
//! recorded, across any number of monitors.
//!
//! On top of the raw desktop image the grabber composites the overlays:
//! the cursor, an optional click glow, and pressed-key badges (each a
//! rounded plate carrying the key's name, e.g. `Ctrl+Shift+R`). Key
//! presses are detected with GetAsyncKeyState edge detection, so only
//! down transitions — not auto-repeats — spawn badges.

use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GENERIC_WRITE, POINT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ, ROP_CODE, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFont,
    GdipCreateFontFamilyFromName, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont, GdipDeleteFontFamily,
    GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDeleteStringFormat, GdipDrawEllipse,
    GdipDrawString, GdipFillEllipse, GdipFillPath, GdipFillRectangle, GdipGetGenericFontFamilySansSerif,
    GdipMeasureString, GdipSetSmoothingMode, GdipSetStringFormatAlign, GdipSetStringFormatLineAlign,
    GdipSetTextRenderingHint,
    GpBrush, GpFont, GpFontFamily, GpGraphics, GpPath, GpPen, GpSolidFill, GpStringFormat, RectF,
    SmoothingModeAntiAlias, StringAlignmentCenter, StringAlignmentNear, TextRenderingHintAntiAlias,
    UnitPixel,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Input::Ime::{ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetCursorPos, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL,
    HICON, ICONINFO,
};

/// PrintWindow: capture a window's own content even when covered.
/// (Not exported by the windows crate; declare it directly.)
unsafe extern "system" {
    fn PrintWindow(hWnd: *mut core::ffi::c_void, hdc: HDC, nFlags: u32) -> BOOL;
}
type BOOL = i32;

/// PrintWindow flag: render the window's content even if covered.
const PW_RENDERCONTENTONLY: u32 = 0x00000002;

use crate::keys;
use crate::platform::win::{self, wide};

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
use std::sync::Mutex;

/// One pressed-key badge waiting to be painted into the recording.
pub struct Badge {
    pub caption: String,
    /// Media-milliseconds at which the key went down.
    pub born_ms: i64,
}

/// What a frame strip must be able to do: report the composed output size,
/// its origin inside the output, and stamp the captured region into a
/// frame buffer. Implemented by the platform strip module.
pub trait StripArt {
    fn out_size(&self, w: i32, h: i32) -> (i32, i32);
    fn origin(&self) -> (i32, i32);
    fn place(&self, src: &[u8], w: i32, h: i32, dst: &mut [u8], out_w: i32);
}

/// The screen grabber: owns its DCs and is only ever driven from the
/// thread that constructed it; Send lets us build it inside the capture
/// thread closure.
pub struct Grab {
    w: i32,
    h: i32,
    screen_dc: HDC,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    /// Active click ripples: screen (x, y) and the QPC tick they started at.
    ripples: Vec<(i32, i32, i64)>,
    lbtn: bool,
    /// Pressed-key badges and the per-key "was down last frame" memory, so
    /// only the down transitions (not repeats) spawn badges.
    badges: Vec<Badge>,
    key_prev: [bool; 256],
    now_ms: i64,
    /// Lazily built label font for the badges; the region size (and thus the
    /// badge height) is fixed for a session, so one font serves all frames.
    /// The cache is released in Drop — never deleted mid-session, or the
    /// cached pointers dangle and the next frame paints through freed GDI+
    /// objects (use-after-free).
    badge_font: Option<(*mut GpFontFamily, *mut GpFont, *mut GpStringFormat)>,
    /// Live text overlay (white band, black wrapping text at the top).
    text_overlay: Option<TextOverlay>,
}

unsafe impl Send for Grab {}

impl Grab {
    pub fn new(w: i32, h: i32) -> Result<Grab, String> {
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err("GetDC failed".into());
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down, matches the encoder input layout
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(screen_dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    return Err(format!("CreateDIBSection failed: {e}"));
                }
            };
            let old = SelectObject(mem_dc, bitmap);
            Ok(Grab {
                w,
                h,
                screen_dc,
                mem_dc,
                bitmap,
                old,
                bits: bits as *mut u8,
                ripples: Vec::new(),
                lbtn: false,
                badges: Vec::new(),
                key_prev: [false; 256],
                now_ms: 0,
                badge_font: None,
                text_overlay: None,
            })
        }
    }

    /// Copies the screen region at (x, y) into the internal top-down BGRA
    /// buffer, optionally compositing the overlays on top. `now_ms` (media
    /// milliseconds) ages the key badges.
    pub fn grab(&mut self, x: i32, y: i32, cursor: bool, glow: bool) {
        unsafe {
            // CAPTUREBLT includes layered windows, i.e. exactly what the user
            // sees stacked inside the region.
            let rop = ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0);
            let _ = BitBlt(self.mem_dc, 0, 0, self.w, self.h, self.screen_dc, x, y, rop);
            // One GDI+ graphics object per frame; this function owns it and
            // deletes it exactly once. The paint helpers must not free it.
            if glow || !self.badges.is_empty() {
                let mut g: *mut GpGraphics = std::ptr::null_mut();
                if GdipCreateFromHDC(self.mem_dc, &mut g).0 == 0 {
                    GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                    if glow {
                        self.paint_glow(g, x, y);
                    }
                    if !self.badges.is_empty() {
                        self.paint_badges(g);
                    }
                    GdipDeleteGraphics(g);
                }
            }
            if cursor {
                self.paint_cursor(x, y);
            }
            let _ = GdiFlush();
        }
    }

    /// PrintWindow-based capture: grabs the target window's own content even
    /// when it is covered by other windows. Used during window snap tracking.
    pub fn grab_printwindow(&mut self, hwnd: isize, cursor: bool, glow: bool) {
        use windows::Win32::Foundation::HWND;
        let th = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            let _ = PrintWindow(th.0, self.mem_dc, PW_RENDERCONTENTONLY);
            if glow || !self.badges.is_empty() {
                let mut g: *mut GpGraphics = std::ptr::null_mut();
                if GdipCreateFromHDC(self.mem_dc, &mut g).0 == 0 {
                    GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                    if glow {
                        self.paint_glow(g, 0, 0);
                    }
                    if !self.badges.is_empty() {
                        self.paint_badges(g);
                    }
                    GdipDeleteGraphics(g);
                }
            }
            if cursor {
                self.paint_cursor(0, 0);
            }
            let _ = GdiFlush();
        }
    }

    /// Paint a soft glow under the cursor and an expanding ring on each
    /// click, straight into the captured DIB (GDI+ blends against what
    /// BitBlt copied). Presentation sugar; kept out of snapshots.
    unsafe fn paint_glow(&mut self, g: *mut GpGraphics, ox: i32, oy: i32) {
        let mut cp = POINT::default();
        if GetCursorPos(&mut cp).is_err() {
            return;
        }
        // Down-edge of the physical left button spawns a ripple at the cursor.
        let down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
        if down && !self.lbtn {
            self.ripples.push((cp.x, cp.y, win::perf_counter()));
        }
        self.lbtn = down;

        let now = win::perf_counter();
        let qpf = win::perf_freq() as f32;
        const LIFE: f32 = 0.5; // seconds
        self.ripples.retain(|&(_, _, st)| (now - st) as f32 / qpf < LIFE);

        // Warm glow disc under the cursor hotspot.
        let (lx, ly) = ((cp.x - ox) as f32, (cp.y - oy) as f32);
        let mut brush: *mut GpSolidFill = std::ptr::null_mut();
        GdipCreateSolidFill(0x46FF_D128, &mut brush); // ARGB 70,255,209,40
        let gr = 15.0f32;
        GdipFillEllipse(g, brush as *mut GpBrush, lx - gr, ly - gr, gr * 2.0, gr * 2.0);
        GdipDeleteBrush(brush as *mut GpBrush);

        // Expanding, fading rings for clicks.
        for &(sx, sy, st) in &self.ripples {
            let age = ((now - st) as f32 / qpf / LIFE).clamp(0.0, 1.0);
            let rr = 9.0 + 34.0 * age;
            let alpha = (150.0 * (1.0 - age)) as u32;
            let color = (alpha << 24) | 0x00FF_D128;
            let (rx, ry) = ((sx - ox) as f32, (sy - oy) as f32);
            let mut pen: *mut GpPen = std::ptr::null_mut();
            GdipCreatePen1(color, 3.0, UnitPixel, &mut pen);
            GdipDrawEllipse(g, pen, rx - rr, ry - rr, rr * 2.0, rr * 2.0);
            GdipDeletePen(pen);
        }
    }

    /// Paint the pressed-key badges at the right-middle of the region as a
    /// vertical stack: each badge is a rounded plate carrying the key's name
    /// (a shortcut spells as one badge, e.g. `Ctrl+Shift+R`). Two shortcuts
    /// pressed in quick succession appear one above the other; each badge
    /// fades in quickly, holds, then fades out over its lifetime.
    unsafe fn paint_badges(&mut self, g: *mut GpGraphics) {
        let now = self.now_ms;
        const LIFE: i64 = 5000; // ms a badge stays on screen
        self.badges.retain(|c| now >= c.born_ms && now - c.born_ms < LIFE);
        if self.badges.is_empty() {
            return;
        }
        let w = self.w as f32;
        let h = self.h as f32;
        let margin = (w * 0.025).clamp(10.0, 48.0);
        let bh = (h * 0.085).clamp(18.0, 46.0);
        let gap = bh * 0.25;
        let pad = bh * 0.42;
        let radius = bh * 0.32;

        if self.badge_font.is_none() {
            self.badge_font = Some(self.build_badge_font(bh * 0.5));
        }
        let (_family, font, fmt) = self.badge_font.unwrap();
        GdipSetTextRenderingHint(g, TextRenderingHintAntiAlias);

        // Show only the most recent few badges so a typing burst cannot
        // cover the frame; the stack is centred vertically at the right edge.
        const MAX_SHOWN: usize = 4;
        let start = self.badges.len().saturating_sub(MAX_SHOWN);
        let shown = &self.badges[start..];
        let n = shown.len() as f32;
        let total = n * bh + (n - 1.0) * gap;
        let mut y = (h - total) / 2.0;
        for badge in shown {
            let age_ms = (now - badge.born_ms).max(0);
            // Quick fade-in, long hold, then a one-second fade-out.
            let fade = {
                let t_in = (age_ms as f32 / 180.0).min(1.0);
                let t_out = ((LIFE - age_ms) as f32 / 1000.0).clamp(0.0, 1.0);
                t_in.min(t_out)
            };

            let wide = wide(&badge.caption);
            let mut bounds = RectF::default();
            let probe = RectF { X: 0.0, Y: 0.0, Width: 4096.0, Height: bh };
            GdipMeasureString(
                g,
                PCWSTR(wide.as_ptr()),
                wide.len() as i32,
                font,
                &probe,
                fmt,
                &mut bounds,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            let bw = (bounds.Width + pad * 2.0).max(bh * 0.6);
            let bx = w - margin - bw;

            let plate = crate::platform::gdi::argb((200.0 * fade) as u8, 0x0B, 0x0D, 0x12);
            let path = rounded_shape(bx, y, bw, bh, radius);
            let mut plate_brush: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(plate, &mut plate_brush);
            GdipFillPath(g, plate_brush as *mut GpBrush, path);
            GdipDeleteBrush(plate_brush as *mut GpBrush);
            GdipDeletePath(path);

            let ink = crate::platform::gdi::argb((255.0 * fade) as u8, 0xE8, 0xEA, 0xED);
            let mut ink_brush: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(ink, &mut ink_brush);
            let text_rect = RectF { X: bx + pad, Y: y, Width: bw - pad * 2.0, Height: bh };
            GdipDrawString(
                g,
                PCWSTR(wide.as_ptr()),
                wide.len() as i32,
                font,
                &text_rect,
                fmt,
                ink_brush as *mut GpBrush,
            );
            GdipDeleteBrush(ink_brush as *mut GpBrush);

            y += bh + gap;
        }
        // The font, format, and family live in `self.badge_font` for the whole
        // session; Drop releases them. Deleting them here would leave the
        // cache holding dangling pointers for the next frame.
    }

    /// Build the badge label font (family + font + centered format).
    unsafe fn build_badge_font(&self, size: f32) -> (*mut GpFontFamily, *mut GpFont, *mut GpStringFormat) {
        let name = wide("Segoe UI");
        let mut family: *mut GpFontFamily = std::ptr::null_mut();
        if GdipCreateFontFamilyFromName(PCWSTR(name.as_ptr()), std::ptr::null_mut(), &mut family).0 != 0
        {
            GdipGetGenericFontFamilySansSerif(&mut family);
        }
        let mut font: *mut GpFont = std::ptr::null_mut();
        GdipCreateFont(family, size, 0, UnitPixel, &mut font);
        let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
        GdipCreateStringFormat(0, 0, &mut fmt);
        GdipSetStringFormatAlign(fmt, StringAlignmentCenter);
        (family, font, fmt)
    }

    /// Watch the keyboard for presses that happened since the last frame and
    /// queue a badge for each. Returns the presses (media-ms, label) so the
    /// session can keep them in memory. A key pressed while modifiers are
    /// held spells one combined shortcut badge. The right mouse button
    /// counts as a press too.
    pub fn poll_keys(&mut self, now_ms: i64) -> Vec<(i64, String)> {
        let mut events = Vec::new();
        // Modifiers first: their state at this instant decides how the
        // non-modifier keys pressed in the same frame are labelled.
        let mut held: Vec<u32> = Vec::new();
        for k in keys::WATCHED {
            if !k.mod_ {
                continue;
            }
            let down = unsafe { is_pressed(k.vk) };
            let prev = self.key_prev[k.vk as usize];
            self.key_prev[k.vk as usize] = down;
            if down && !prev {
                events.push((now_ms, k.label.to_string()));
            }
            if down {
                held.push(k.vk);
            }
        }
        for k in keys::WATCHED {
            if k.mod_ {
                continue;
            }
            let down = unsafe { is_pressed(k.vk) };
            let prev = self.key_prev[k.vk as usize];
            self.key_prev[k.vk as usize] = down;
            if down && !prev {
                let caption = if held.is_empty() {
                    k.label.to_string()
                } else {
                    keys::combo_name(&held, k.vk)
                };
                events.push((now_ms, caption.clone()));
                self.badges.push(Badge { caption, born_ms: now_ms });
                if self.badges.len() > 64 {
                    // A typing burst overflows the stack; the oldest badges
                    // make room for the newest.
                    let drop = self.badges.len() - 64;
                    self.badges.drain(..drop);
                }
            }
        }
        // Right mouse button: a click, shown like a key.
        let rbtn = unsafe { is_pressed(VK_RBUTTON.0 as u32) };
        let prev = self.key_prev[VK_RBUTTON.0 as usize];
        self.key_prev[VK_RBUTTON.0 as usize] = rbtn;
        if rbtn && !prev {
            events.push((now_ms, "右键".to_string()));
            self.badges.push(Badge { caption: "右键".to_string(), born_ms: now_ms });
        }
        events
    }

    /// Draw the live text overlay on top of the current frame: an opaque
    /// white band welded to the top edge, black text wrapped so no line is
    /// wider than the captured region. Does nothing for empty text.
    pub fn paint_text_overlay(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        unsafe {
            let mut g: *mut GpGraphics = std::ptr::null_mut();
            if GdipCreateFromHDC(self.mem_dc, &mut g).0 != 0 || g.is_null() {
                return;
            }
            if self.text_overlay.is_none() {
                self.text_overlay = TextOverlay::new(g, self.w, self.h);
            }
            let Some(ov) = self.text_overlay.as_mut() else {
                GdipDeleteGraphics(g);
                return;
            };
            ov.layout(g, text);
            if ov.lines == 0 || ov.box_h <= 0.0 {
                GdipDeleteGraphics(g);
                return;
            }
            GdipSetTextRenderingHint(g, TextRenderingHintAntiAlias);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);

            // Opaque white box, full width, flush with the top edge.
            let mut white: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(0xFFFF_FFFF, &mut white);
            GdipFillRectangle(g, white as *mut GpBrush, 0.0, 0.0, self.w as f32, ov.box_h);
            GdipDeleteBrush(white as *mut GpBrush);

            // Black text, one pre-wrapped line per row.
            let mut black: *mut GpSolidFill = std::ptr::null_mut();
            GdipCreateSolidFill(0xFF00_0000, &mut black);
            let rect = RectF {
                X: ov.pad_x,
                Y: ov.pad_y,
                Width: ov.max_w,
                Height: ov.text_h + 1.0,
            };
            GdipDrawString(
                g,
                PCWSTR(ov.wrapped.as_ptr()),
                ov.wrapped.len() as i32,
                ov.font,
                &rect,
                ov.fmt,
                black as *mut GpBrush,
            );
            GdipDeleteBrush(black as *mut GpBrush);
            GdipDeleteGraphics(g);
            let _ = GdiFlush();
        }
    }

    unsafe fn paint_cursor(&self, ox: i32, oy: i32) {
        let mut ci = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_err() || ci.flags != CURSOR_SHOWING {
            return;
        }
        let icon = HICON(ci.hCursor.0);
        let mut ii = ICONINFO::default();
        let (mut hx, mut hy) = (0, 0);
        if GetIconInfo(icon, &mut ii).is_ok() {
            hx = ii.xHotspot as i32;
            hy = ii.yHotspot as i32;
            // GetIconInfo hands out copies we must release.
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(ii.hbmMask);
            }
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(ii.hbmColor);
            }
        }
        let _ = DrawIconEx(
            self.mem_dc,
            ci.ptScreenPos.x - hx - ox,
            ci.ptScreenPos.y - hy - oy,
            icon,
            0,
            0,
            0,
            None,
            DI_NORMAL,
        );
    }

    /// The captured top-down BGRA pixels.
    pub fn bits(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize) }
    }
}

/// A live text overlay's cached GDI+ objects and the last wrapped layout.
/// Rebuilt only when the text changes; the font objects live until the
/// capture session's `Grab` is dropped.
struct TextOverlay {
    family: *mut GpFontFamily,
    font: *mut GpFont,
    fmt: *mut GpStringFormat,
    w: f32,
    h: f32,
    pad_x: f32,
    pad_y: f32,
    line_h: f32,
    max_w: f32,
    key: String,
    wrapped: Vec<u16>,
    lines: usize,
    text_h: f32,
    box_h: f32,
}

impl TextOverlay {
    unsafe fn new(g: *mut GpGraphics, w: i32, h: i32) -> Option<TextOverlay> {
        let wf = w as f32;
        let hf = h as f32;
        // Type size follows the capture width, clamped to something legible
        // on small regions and not overwhelming on very large ones.
        let fs = (wf * 0.030).clamp(15.0, 46.0);
        let mut family: *mut GpFontFamily = std::ptr::null_mut();
        let name = wide("Segoe UI");
        if GdipCreateFontFamilyFromName(PCWSTR(name.as_ptr()), std::ptr::null_mut(), &mut family).0 != 0
            || family.is_null()
        {
            GdipGetGenericFontFamilySansSerif(&mut family);
        }
        let mut font: *mut GpFont = std::ptr::null_mut();
        if GdipCreateFont(family, fs, 0, UnitPixel, &mut font).0 != 0 || font.is_null() {
            GdipDeleteFontFamily(family);
            return None;
        }
        let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
        GdipCreateStringFormat(0, 0, &mut fmt);
        GdipSetStringFormatAlign(fmt, StringAlignmentNear);
        GdipSetStringFormatLineAlign(fmt, StringAlignmentNear);
        let (_, line_h) = measure_text(g, font, fmt, "Ag");
        let pad_x = (fs * 0.62).round();
        let pad_y = (fs * 0.42).round();
        Some(TextOverlay {
            family,
            font,
            fmt,
            w: wf,
            h: hf,
            pad_x,
            pad_y,
            line_h: line_h.max(1.0),
            max_w: (wf - pad_x * 2.0 - 1.0).max(1.0),
            key: String::new(),
            wrapped: Vec::new(),
            lines: 0,
            text_h: 0.0,
            box_h: 0.0,
        })
    }

    /// Greedy wrap: CJK characters break anywhere, Latin words at spaces
    /// (a word wider than the region is broken between characters).
    unsafe fn layout(&mut self, g: *mut GpGraphics, text: &str) {
        if self.key == text {
            return;
        }
        let font = self.font;
        let fmt = self.fmt;
        let max_w = self.max_w;
        let width_of = |s: &str| -> f32 {
            let wide_s: Vec<u16> = s.encode_utf16().collect();
            let probe = RectF { X: 0.0, Y: 0.0, Width: 100000.0, Height: 100000.0 };
            let mut bounds = RectF::default();
            GdipMeasureString(
                g,
                PCWSTR(wide_s.as_ptr()),
                wide_s.len() as i32,
                font,
                &probe,
                fmt,
                &mut bounds,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            bounds.Width
        };

        let mut lines: Vec<String> = Vec::new();
        for raw in text.split('\n') {
            let para = raw.trim_end_matches('\r');
            if para.is_empty() {
                lines.push(String::new());
                continue;
            }
            // Split into breakable tokens: each wide (CJK) character alone,
            // runs of narrow characters as words, whitespace as spaces.
            let mut tokens: Vec<String> = Vec::new();
            let mut word = String::new();
            for ch in para.chars() {
                if ch.is_whitespace() {
                    if !word.is_empty() {
                        tokens.push(std::mem::take(&mut word));
                    }
                    if tokens.last().map(|t| t != " ").unwrap_or(true) {
                        tokens.push(" ".to_string());
                    }
                } else if is_wide_char(ch) {
                    if !word.is_empty() {
                        tokens.push(std::mem::take(&mut word));
                    }
                    tokens.push(ch.to_string());
                } else {
                    word.push(ch);
                }
            }
            if !word.is_empty() {
                tokens.push(word);
            }

            let mut line = String::new();
            let mut before = lines.len();
            for tok in tokens {
                if tok == " " {
                    if line.is_empty() {
                        continue;
                    }
                    let mut cand = line.clone();
                    cand.push(' ');
                    if width_of(&cand) <= max_w {
                        line = cand;
                    } else {
                        lines.push(line.trim_end().to_string());
                        line.clear();
                    }
                    continue;
                }
                let cand = format!("{line}{tok}");
                if width_of(&cand) <= max_w {
                    line = cand;
                    continue;
                }
                if !line.trim().is_empty() {
                    lines.push(line.trim_end().to_string());
                    line.clear();
                }
                if width_of(&tok) <= max_w {
                    line = tok;
                    continue;
                }
                // A single word wider than the region: break it per char.
                for ch in tok.chars() {
                    let mut c = line.clone();
                    c.push(ch);
                    if !line.is_empty() && width_of(&c) > max_w {
                        lines.push(line.trim_end().to_string());
                        line.clear();
                        line.push(ch);
                    } else {
                        line = c;
                    }
                }
            }
            if !line.trim().is_empty() {
                lines.push(line.trim_end().to_string());
            } else if lines.len() == before {
                lines.push(String::new());
            }
        }

        // Never let the band grow past the bottom of the picture.
        let max_lines = (((self.h - self.pad_y * 2.0) / self.line_h).floor().max(1.0)) as usize;
        let shown = lines.len().min(max_lines);
        lines.truncate(shown);
        let joined = lines.join("\n");
        self.wrapped = joined.encode_utf16().collect();
        self.lines = shown;
        self.text_h = shown as f32 * self.line_h;
        self.box_h = self.text_h + self.pad_y * 2.0;
        self.key.clear();
        self.key.push_str(text);
    }
}

impl Drop for TextOverlay {
    fn drop(&mut self) {
        unsafe {
            if !self.fmt.is_null() {
                GdipDeleteStringFormat(self.fmt);
            }
            if !self.font.is_null() {
                GdipDeleteFont(self.font);
            }
            if !self.family.is_null() {
                GdipDeleteFontFamily(self.family);
            }
        }
    }
}

/// Measure a single line in an effectively unbounded layout box.
unsafe fn measure_text(
    g: *mut GpGraphics,
    font: *mut GpFont,
    fmt: *mut GpStringFormat,
    s: &str,
) -> (f32, f32) {
    let wide_s: Vec<u16> = s.encode_utf16().collect();
    let layout = RectF { X: 0.0, Y: 0.0, Width: 100000.0, Height: 100000.0 };
    let mut bounds = RectF::default();
    GdipMeasureString(
        g,
        PCWSTR(wide_s.as_ptr()),
        wide_s.len() as i32,
        font,
        &layout,
        fmt,
        &mut bounds,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    );
    (bounds.Width, bounds.Height)
}

/// Characters that may break anywhere (CJK ideographs, kana, hangul, emoji).
fn is_wide_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    )
}

impl Drop for Grab {
    fn drop(&mut self) {
        unsafe {
            // Session end: only now may the cached badge font go away.
            if let Some((family, font, fmt)) = self.badge_font.take() {
                GdipDeleteFontFamily(family);
                GdipDeleteFont(font);
                GdipDeleteStringFormat(fmt);
            }
            SelectObject(self.mem_dc, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
            ReleaseDC(None, self.screen_dc);
        }
    }
}

/// Whether `vk` is currently held (the high bit of GetAsyncKeyState).
unsafe fn is_pressed(vk: u32) -> bool {
    (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0
}

/// Whether an IME is currently composing text (so the keys being pressed are
/// typing characters, not shortcuts — the badges stay hidden then).
pub fn composing_ime() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO};
    unsafe {
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(0, &mut gti).is_err() || gti.hwndActive.0.is_null() {
            return false;
        }
        let himc = ImmGetContext(gti.hwndActive);
        if himc.0.is_null() {
            return false;
        }
        let mut buf = [0u8; 64];
        let len = ImmGetCompositionStringW(
            himc,
            GCS_COMPSTR,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            buf.len() as u32,
        );
        let _ = ImmReleaseContext(gti.hwndActive, himc);
        len > 0
    }
}

/// A rounded-rectangle path, the shape of a key badge.
unsafe fn rounded_shape(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
    let mut p: *mut GpPath = std::ptr::null_mut();
    GdipCreatePath(FillModeAlternate, &mut p);
    let d = (r * 2.0).min(w).min(h);
    GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
    GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(p);
    p
}

/// State handed to the capture threads. `x`/`y` follow the region while it
/// is dragged mid-recording; `w`/`h` are fixed for the session.
pub struct Ctx {
    pub x: AtomicI32,
    pub y: AtomicI32,
    pub w: AtomicI32,
    pub h: AtomicI32,
    pub live: AtomicBool,
    pub stop: AtomicBool,
    /// Live toggle for the cursor/click glow, read each captured frame.
    pub glow: AtomicBool,
    /// Live toggle for the pressed-key badges, read each captured frame.
    pub keys_on: AtomicBool,
    /// When snapping, use PrintWindow instead of BitBlt so covered windows
    /// still capture their own content.
    pub use_printwindow: AtomicBool,
    /// Target HWND for PrintWindow capture (0 = screen).
    pub track_hwnd: AtomicIsize,
    /// Recorded clicks (media-ms, region-relative x, y) — kept only in
    /// memory; export can consume them if sidecar writing is re-enabled.
    pub clicks: Mutex<Vec<(i64, i32, i32)>>,
    /// Recorded key presses (media-ms, label) — kept only in memory.
    pub keys: Mutex<Vec<(i64, String)>>,
    pub clock: crate::media::clock::MediaClock,
}

impl Ctx {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Ctx {
        Ctx {
            x: AtomicI32::new(x),
            y: AtomicI32::new(y),
            w: AtomicI32::new(w),
            h: AtomicI32::new(h),
            live: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            glow: AtomicBool::new(false),
            keys_on: AtomicBool::new(false),
            use_printwindow: AtomicBool::new(false),
            track_hwnd: AtomicIsize::new(0),
            clicks: Mutex::new(Vec::new()),
            keys: Mutex::new(Vec::new()),
            clock: crate::media::clock::MediaClock::new(),
        }
    }
}

/// Samples flowing from the capture threads to the encoder thread.
pub enum EncSlot {
    Frame { data: Vec<u8>, stamp: i64 },
    Sound { pcm: Vec<i16>, stamp: i64, frames: u32 },
    Done,
}

/// Paced capture loop. Frames are stamped with the shared pause-aware clock,
/// so a slow encoder shows up as dropped frames rather than time drift.
#[allow(clippy::too_many_arguments)]
/// Scale a BGRA frame from (sw, sh) to (dw, dh) — bilinear.
/// Used when the capture size changes mid-recording (window snap): the
/// encoder stream is fixed at the session's initial size, so frames are
/// rescaled to keep the MP4 valid.
pub fn scale_bgra(src: &[u8], sw: i32, sh: i32, dw: i32, dh: i32, dst: &mut [u8]) {
    if sw <= 0 || sh <= 0 || dw <= 0 || dh <= 0 {
        return;
    }
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    let sx = (sw as f32) / (dw as f32);
    let sy = (sh as f32) / (dh as f32);
    for y in 0..dh {
        let fy = (y as f32) * sy;
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f32;
        for x in 0..dw {
            let fx = (x as f32) * sx;
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f32;
            let i00 = (y0 * sw + x0) * 4;
            let i01 = (y0 * sw + x1) * 4;
            let i10 = (y1 * sw + x0) * 4;
            let i11 = (y1 * sw + x1) * 4;
            let o = (y * dw + x) * 4;
            for c in 0..4 {
                let p00 = src[i00 + c] as f32;
                let p01 = src[i01 + c] as f32;
                let p10 = src[i10 + c] as f32;
                let p11 = src[i11 + c] as f32;
                let top = p00 + (p01 - p00) * tx;
                let bot = p10 + (p11 - p10) * tx;
                dst[o + c] = (top + (bot - top) * ty) as u8;
            }
        }
    }
}

pub fn grab_loop<S: StripArt + Send + Sync>(
    ctx: Arc<Ctx>,
    w: i32,
    h: i32,
    fps: u32,
    cursor: bool,
    strip: Option<Arc<S>>,
    tx: SyncSender<EncSlot>,
    pool_rx: Receiver<Vec<u8>>,
    pool_tx: Sender<Vec<u8>>,
) {
    let mut grab = match Grab::new(w, h) {
        Ok(g) => g,
        Err(_) => return,
    };
    let mut cur_w = w;
    let mut cur_h = h;
    // The encoder stream is fixed at the session's initial size; when the
    // capture size changes mid-recording (window snap), frames are scaled
    // back to this size so the MP4 stays valid.
    let w0 = w;
    let h0 = h;
    unsafe {
        timeBeginPeriod(1);
    }
    // The explanatory strip grows the encoded frame; the captured region
    // keeps its own size and is placed inside it.
    let (out_w, out_h) = match &strip {
        Some(s) => s.out_size(w, h),
        None => (w, h),
    };
    let (ox, oy) = match &strip {
        Some(s) => s.origin(),
        None => (0, 0),
    };
    let frame_len = (out_w * out_h * 4) as usize;
    let interval = 10_000_000i64 / fps.max(1) as i64;
    let mut allocated = 0usize;
    let mut next: Option<i64> = None;
    let mut click_prev = false;
    // Last non-blank output frame, used to cover up a failed capture.
    let mut last_good: Option<Vec<u8>> = None;
    // Scratch buffer used to scale a changed capture size back to the
    // session's fixed output size (snapped window resized mid-recording).
    let mut scaled: Vec<u8> = Vec::new();

    loop {
        if ctx.stop.load(Ordering::Acquire) {
            break;
        }
        if !ctx.live.load(Ordering::Acquire) {
            next = None;
            std::thread::sleep(Duration::from_millis(15));
            continue;
        }
        let now = ctx.clock.elapsed_100ns();
        let target = next.unwrap_or(now);
        if now < target {
            std::thread::sleep(Duration::from_nanos(((target - now) * 100) as u64));
        }
        let stamp = ctx.clock.elapsed_100ns();
        // If capture fell far behind, restart pacing from now instead of
        // bursting to catch up.
        next = Some(if stamp > target + 2 * interval { stamp + interval } else { target + interval });

        let x = ctx.x.load(Ordering::Relaxed);
        let y = ctx.y.load(Ordering::Relaxed);
        // Recreate the grabber when the capture size changes (e.g. snapping
        // to a smaller/larger window).
        let cw = ctx.w.load(Ordering::Relaxed);
        let ch = ctx.h.load(Ordering::Relaxed);
        if cw != cur_w || ch != cur_h {
            cur_w = cw;
            cur_h = ch;
            drop(grab);
            match Grab::new(cw.max(64), ch.max(64)) {
                Ok(g) => grab = g,
                Err(_) => break,
            }
        }
        // Record click positions (region-relative, on the media clock) for
        // export auto-zoom.
        let click_now = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
        if click_now && !click_prev {
            let mut cp = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut cp);
            }
            if let Ok(mut v) = ctx.clicks.lock() {
                if v.len() < 8192 {
                    // Frame-relative, so an export's auto-zoom still lines up
                    // once the strip has shifted the region.
                    v.push((
                        stamp / 10_000,
                        (cp.x - x).clamp(0, w - 1) + ox,
                        (cp.y - y).clamp(0, h - 1) + oy,
                    ));
                }
            }
        }
        click_prev = click_now;
        let glow = ctx.glow.load(Ordering::Relaxed);
        grab.now_ms = stamp / 10_000;
        // When tracking a snapped window, use PrintWindow so the target's
        // own content is captured even when covered by other windows.
        let track_hwnd = ctx.track_hwnd.load(Ordering::Relaxed);
        // A capture can occasionally come back empty (all black) while the
        // desktop is busy. Retry a couple of times before accepting the frame.
        for attempt in 0..4 {
            if track_hwnd != 0 {
                grab.grab_printwindow(track_hwnd, cursor, glow);
            } else {
                grab.grab(x, y, cursor, glow);
            }
            if attempt == 3 || !frame_looks_blank(grab.bits()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if ctx.keys_on.load(Ordering::Relaxed) {
            // Record what was pressed (media-ms, label) and let the grabber
            // paint the badges into the next frame. While an IME is
            // composing, the keys are typing characters — no badges.
            if !composing_ime() {
                if let Ok(mut v) = ctx.keys.lock() {
                    if v.len() < 8192 {
                        for (ms, name) in grab.poll_keys(stamp / 10_000) {
                            v.push((ms, name));
                        }
                    }
                }
            }
        }
        let mut buf = match pool_rx.try_recv() {
            Ok(b) => b,
            Err(_) => {
                if allocated >= 6 {
                    continue; // encoder is saturated; drop this frame
                }
                allocated += 1;
                vec![0u8; frame_len]
            }
        };
        match &strip {
            Some(s) => {
                if cw == w0 && ch == h0 {
                    s.place(grab.bits(), cw, ch, &mut buf, out_w);
                } else {
                    // The capture size changed mid-session (snapped window
                    // resized): scale the region back to the session size
                    // before welding the strip on, otherwise `place` skips
                    // the frame (buffer stays stale/blank).
                    let need = (w0 * h0 * 4) as usize;
                    if scaled.len() != need {
                        scaled.resize(need, 0);
                    }
                    scale_bgra(grab.bits(), cw.max(64), ch.max(64), w0, h0, &mut scaled);
                    s.place(&scaled, w0, h0, &mut buf, out_w);
                }
            }
            None => scale_bgra(grab.bits(), cw.max(64), ch.max(64), w0, h0, &mut buf),
        }
        // Never hand the encoder an empty frame: if the capture is blank,
        // repeat the last good picture instead (the recording stays usable
        // rather than flashing black).
        if frame_looks_blank(&buf) {
            if let Some(g) = &last_good {
                buf.copy_from_slice(g);
            }
        } else {
            last_good = Some(buf.clone());
        }
        match tx.try_send(EncSlot::Frame { data: buf, stamp }) {
            Ok(()) => {}
            Err(TrySendError::Full(EncSlot::Frame { data, .. })) => {
                let _ = pool_tx.send(data); // recycle the dropped frame
            }
            Err(_) => break,
        }
    }
    unsafe {
        timeEndPeriod(1);
    }
}

/// True when a BGRA frame is (nearly) all black — the signature of a capture
/// that failed and returned an empty surface.
fn frame_looks_blank(bgra: &[u8]) -> bool {
    let mut sum: u64 = 0;
    let mut n: u64 = 0;
    let step = 4 * 101;
    let mut i = 0;
    while i + 2 < bgra.len() {
        sum += bgra[i] as u64 + bgra[i + 1] as u64 + bgra[i + 2] as u64;
        n += 3;
        i += step;
    }
    n > 0 && sum / n < 2
}

/// One-off grab for snapshots; returns top-down BGRA pixels.
pub fn snapshot(x: i32, y: i32, w: i32, h: i32, cursor: bool) -> Result<Vec<u8>, String> {
    let mut g = Grab::new(w, h)?;
    g.grab(x, y, cursor, false);
    Ok(g.bits().to_vec())
}

pub fn save_png(path: &std::path::Path, w: u32, h: u32, bgra: &[u8]) -> Result<(), String> {
    let path_w = wide(&path.to_string_lossy());
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result = (|| -> windows::core::Result<()> {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = factory.CreateStream()?;
            stream.InitializeFromFilename(PCWSTR(path_w.as_ptr()), GENERIC_WRITE.0)?;
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;

            let mut frame = None;
            let mut props = None;
            encoder.CreateNewFrame(&mut frame, &mut props)?;
            let frame = frame.unwrap();
            frame.Initialize(props.as_ref())?;
            frame.SetSize(w, h)?;
            let mut format = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut format)?;
            frame.WritePixels(h, w * 4, bgra)?;
            frame.Commit()?;
            encoder.Commit()?;
            Ok(())
        })();
        CoUninitialize();
        result.map_err(|e| e.to_string())
    }
}
