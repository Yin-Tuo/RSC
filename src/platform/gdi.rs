//! GDI+ canvas for rec: a premultiplied-BGRA DIB section that GDI+ paints
//! into directly, then handed to layered windows through `present`. Pure
//! FFI — every method maps onto one or two GDI+ flat-API calls, with no
//! app logic of its own.

use std::sync::atomic::{AtomicUsize, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateBitmapFromScan0,
    GdipCreateFont, GdipCreateFontFamilyFromName, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont,
    GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDeleteStringFormat, GdipDisposeImage, GdipDrawArc, GdipDrawEllipse, GdipDrawImageRectRect,
    GdipDrawLine, GdipDrawPath, GdipDrawString, GdipFillEllipse, GdipFillPath, GdipFillPolygon,
    GdipFillRectangle, GdipGetGenericFontFamilySansSerif, GdipGetImageGraphicsContext,
    GdipMeasureString, GdipResetClip, GdipSetClipPath, GdipSetInterpolationMode,
    GdipSetSmoothingMode, GdipSetStringFormatAlign, GdipSetStringFormatLineAlign,
    GdipSetTextRenderingHint, GdipCreateLineBrushFromRect, GdiplusShutdown, GdiplusStartup,
    GdiplusStartupInput, GpBitmap, GpBrush, GpFont, GpFontFamily, GpGraphics, GpImage,
    GpLineGradient, GpPath, GpPen, GpSolidFill, GpStringFormat, InterpolationModeHighQualityBicubic,
    PointF, RectF, SmoothingModeAntiAlias, StringAlignmentCenter, StringAlignmentFar,
    StringAlignmentNear, TextRenderingHintAntiAlias, UnitPixel, CombineModeReplace,
    LinearGradientModeVertical, WrapModeTileFlipXY,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use super::win::wide;

/// Pixel formats for `GdipCreateBitmapFromScan0`.
const PIXEL_PARGB: i32 = 0xE200B;
const PIXEL_RGB: i32 = 0x22009;

static TOKEN: AtomicUsize = AtomicUsize::new(0);

/// Bring GDI+ up once for the process. Safe to call repeatedly; only the
/// first call wins.
pub fn init() {
    let input = GdiplusStartupInput {
        GdiplusVersion: 1,
        ..Default::default()
    };
    let mut token = 0usize;
    let mut output = Default::default();
    unsafe {
        if GdiplusStartup(&mut token, &input, &mut output).0 == 0 && token != 0 {
            TOKEN.store(token, Ordering::Relaxed);
        }
    }
}

/// Tear GDI+ down (process exit path).
pub fn shutdown() {
    let token = TOKEN.swap(0, Ordering::Relaxed);
    if token != 0 {
        unsafe { GdiplusShutdown(token) };
    }
}

/// ARGB color as u32, for the GDI+ API.
pub const fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

/// Replace the alpha channel of `color`, keeping RGB.
pub fn with_alpha(color: u32, a: u8) -> u32 {
    (color & 0x00FF_FFFF) | ((a as u32) << 24)
}

/// Horizontal text alignment inside a text rect.
#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A GDI+ font pair with automatic cleanup.
struct Fonts {
    family: *mut GpFontFamily,
    font: *mut GpFont,
}

impl Fonts {
    fn pick(size: f32, mono: bool, bold: bool) -> Fonts {
        unsafe {
            let mut family: *mut GpFontFamily = std::ptr::null_mut();
            let name = wide(if mono { "Consolas" } else { "Segoe UI" });
            if GdipCreateFontFamilyFromName(PCWSTR(name.as_ptr()), std::ptr::null_mut(), &mut family).0 != 0
                || family.is_null()
            {
                GdipGetGenericFontFamilySansSerif(&mut family);
            }
            let mut font: *mut GpFont = std::ptr::null_mut();
            GdipCreateFont(family, size, if bold { 1 } else { 0 }, UnitPixel, &mut font);
            Fonts { family, font }
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            if !self.font.is_null() {
                GdipDeleteFont(self.font);
            }
            if !self.family.is_null() {
                GdipDeleteFontFamily(self.family);
            }
        }
    }
}

/// A premultiplied-BGRA drawing surface.
pub struct Canvas {
    w: i32,
    h: i32,
    dc: HDC,
    bitmap: HBITMAP,
    prev: HGDIOBJ,
    bits: *mut u8,
    gfx: *mut GpGraphics,
    image: *mut GpBitmap,
}

impl Canvas {
    /// Allocate `w`×`h` premultiplied BGRA pixels plus a GDI+ context on
    /// them. Fails on allocation or format-creation errors.
    pub fn new(w: i32, h: i32) -> Option<Canvas> {
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let dc = CreateCompatibleDC(HDC::default());
            if dc.is_invalid() {
                return None;
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut u8 = std::ptr::null_mut();
            let ppvbits = &mut bits as *mut *mut u8 as *mut *mut core::ffi::c_void;
            let bitmap = match CreateDIBSection(HDC::default(), &bi, DIB_RGB_COLORS, ppvbits, None, 0)
            {
                Ok(b) => b,
                Err(_) => {
                    let _ = DeleteDC(dc);
                    return None;
                }
            };
            let prev = SelectObject(dc, bitmap);
            if !bits.is_null() {
                std::ptr::write_bytes(bits, 0, (w * h * 4) as usize);
            }

            let mut image: *mut GpBitmap = std::ptr::null_mut();
            if GdipCreateBitmapFromScan0(w, h, w * 4, PIXEL_PARGB, Some(bits), &mut image).0 != 0
                || image.is_null()
            {
                SelectObject(dc, prev);
                let _ = DeleteObject(bitmap);
                let _ = DeleteDC(dc);
                return None;
            }
            let mut gfx: *mut GpGraphics = std::ptr::null_mut();
            GdipGetImageGraphicsContext(image as *mut GpImage, &mut gfx);
            GdipSetSmoothingMode(gfx, SmoothingModeAntiAlias);
            GdipSetTextRenderingHint(gfx, TextRenderingHintAntiAlias);
            Some(Canvas { w, h, dc, bitmap, prev, bits, gfx, image })
        }
    }

    /// A solid brush for one color; freed by the caller right after use.
    unsafe fn brush(color: u32) -> *mut GpSolidFill {
        let mut b: *mut GpSolidFill = std::ptr::null_mut();
        GdipCreateSolidFill(color, &mut b);
        b
    }

    /// A one-pixel-unit pen; freed by the caller right after use.
    unsafe fn pen(color: u32, width: f32) -> *mut GpPen {
        let mut p: *mut GpPen = std::ptr::null_mut();
        GdipCreatePen1(color, width, UnitPixel, &mut p);
        p
    }

    /// Rounded-rectangle path on the four corner arcs.
    unsafe fn rounded_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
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

    pub fn fill_rect(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        unsafe {
            let b = Self::brush(color);
            GdipFillRectangle(self.gfx, b as *mut GpBrush, x, y, w, h);
            GdipDeleteBrush(b as *mut GpBrush);
        }
    }

    pub fn fill_rounded(&self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32) {
        unsafe {
            let p = Self::rounded_path(x, y, w, h, r);
            let b = Self::brush(color);
            GdipFillPath(self.gfx, b as *mut GpBrush, p);
            GdipDeleteBrush(b as *mut GpBrush);
            GdipDeletePath(p);
        }
    }

    pub fn stroke_rounded(&self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, color: u32) {
        unsafe {
            let p = Self::rounded_path(x, y, w, h, r);
            let pen = Self::pen(color, width);
            GdipDrawPath(self.gfx, pen, p);
            GdipDeletePen(pen);
            GdipDeletePath(p);
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: u32) {
        unsafe {
            let b = Self::brush(color);
            GdipFillEllipse(self.gfx, b as *mut GpBrush, cx - r, cy - r, r * 2.0, r * 2.0);
            GdipDeleteBrush(b as *mut GpBrush);
        }
    }

    pub fn circle_stroke(&self, cx: f32, cy: f32, r: f32, width: f32, color: u32) {
        unsafe {
            let pen = Self::pen(color, width);
            GdipDrawEllipse(self.gfx, pen, cx - r, cy - r, r * 2.0, r * 2.0);
            GdipDeletePen(pen);
        }
    }

    pub fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: u32) {
        unsafe {
            let pen = Self::pen(color, width);
            GdipDrawLine(self.gfx, pen, x1, y1, x2, y2);
            GdipDeletePen(pen);
        }
    }

    pub fn polygon(&self, pts: &[(f32, f32)], color: u32) {
        unsafe {
            let points: Vec<PointF> = pts.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
            let b = Self::brush(color);
            GdipFillPolygon(
                self.gfx,
                b as *mut GpBrush,
                points.as_ptr(),
                points.len() as i32,
                FillModeAlternate,
            );
            GdipDeleteBrush(b as *mut GpBrush);
        }
    }

    /// Circular arc centered at (cx, cy); degrees, 0 = +x.
    pub fn arc(&self, cx: f32, cy: f32, r: f32, start: f32, sweep: f32, width: f32, color: u32) {
        unsafe {
            let pen = Self::pen(color, width);
            GdipDrawArc(self.gfx, pen, cx - r, cy - r, r * 2.0, r * 2.0, start, sweep);
            GdipDeletePen(pen);
        }
    }

    /// Vertical linear-gradient fill (top color → bottom color).
    pub fn fill_gradient(&self, x: f32, y: f32, w: f32, h: f32, top: u32, bottom: u32) {
        unsafe {
            let rect = RectF { X: x, Y: y, Width: w.max(1.0), Height: h.max(1.0) };
            let mut brush: *mut GpLineGradient = std::ptr::null_mut();
            if GdipCreateLineBrushFromRect(&rect, top, bottom, LinearGradientModeVertical, WrapModeTileFlipXY, &mut brush).0 == 0
                && !brush.is_null()
            {
                GdipFillRectangle(self.gfx, brush as *mut GpBrush, x, y, w, h);
                GdipDeleteBrush(brush as *mut GpBrush);
            }
        }
    }

    /// Draw `text` inside the rect, vertically centered.
    #[allow(clippy::too_many_arguments)]
    pub fn text(
        &self,
        text: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        size: f32,
        color: u32,
        mono: bool,
        bold: bool,
        align: Align,
    ) {
        unsafe {
            let fonts = Fonts::pick(size, mono, bold);
            let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
            GdipCreateStringFormat(0, 0, &mut fmt);
            GdipSetStringFormatAlign(
                fmt,
                match align {
                    Align::Left => StringAlignmentNear,
                    Align::Center => StringAlignmentCenter,
                    Align::Right => StringAlignmentFar,
                },
            );
            GdipSetStringFormatLineAlign(fmt, StringAlignmentCenter);
            let b = Self::brush(color);
            let wide_text: Vec<u16> = text.encode_utf16().collect();
            let layout = RectF { X: x, Y: y, Width: w, Height: h };
            GdipDrawString(
                self.gfx,
                PCWSTR(wide_text.as_ptr()),
                wide_text.len() as i32,
                fonts.font,
                &layout,
                fmt,
                b as *mut GpBrush,
            );
            GdipDeleteBrush(b as *mut GpBrush);
            GdipDeleteStringFormat(fmt);
            drop(fonts);
        }
    }

    /// Measured width of `text` at `size` (same font rules as `text`).
    pub fn text_width(&self, text: &str, size: f32, mono: bool, bold: bool) -> f32 {
        unsafe {
            let fonts = Fonts::pick(size, mono, bold);
            let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
            GdipCreateStringFormat(0, 0, &mut fmt);
            let wide_text: Vec<u16> = text.encode_utf16().collect();
            let layout = RectF { X: 0.0, Y: 0.0, Width: 4096.0, Height: 256.0 };
            let mut bounds = RectF::default();
            GdipMeasureString(
                self.gfx,
                PCWSTR(wide_text.as_ptr()),
                wide_text.len() as i32,
                fonts.font,
                &layout,
                fmt,
                &mut bounds,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            GdipDeleteStringFormat(fmt);
            drop(fonts);
            bounds.Width
        }
    }

    /// Blit top-down BGRA `bgra` (`iw`×`ih`) into the rect, cover-fitting
    /// (center-crop) and clipped to a rounded shape when `radius > 0`.
    pub fn draw_image(
        &self,
        bgra: &[u8],
        iw: i32,
        ih: i32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
    ) {
        if iw <= 0 || ih <= 0 || bgra.len() < (iw * ih * 4) as usize {
            return;
        }
        unsafe {
            let mut img: *mut GpBitmap = std::ptr::null_mut();
            if GdipCreateBitmapFromScan0(iw, ih, iw * 4, PIXEL_RGB, Some(bgra.as_ptr()), &mut img).0 != 0 {
                return;
            }
            let clip = if radius > 0.5 {
                let p = Self::rounded_path(x, y, w, h, radius);
                GdipSetClipPath(self.gfx, p, CombineModeReplace);
                Some(p)
            } else {
                None
            };
            // Cover fit: scale so the source fills the target, crop the rest.
            let scale = (w / iw as f32).max(h / ih as f32).max(0.0001);
            let (sw, sh) = (w / scale, h / scale);
            let (sx, sy) = ((iw as f32 - sw) / 2.0, (ih as f32 - sh) / 2.0);
            GdipDrawImageRectRect(
                self.gfx,
                img as *mut GpImage,
                x, y, w, h,
                sx, sy, sw, sh,
                UnitPixel,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
            );
            if let Some(p) = clip {
                GdipResetClip(self.gfx);
                GdipDeletePath(p);
            }
            GdipDisposeImage(img as *mut GpImage);
        }
    }

    /// Draw an RGBA icon (premultiplied BGRA, `iw`×`ih`) into the rect,
    /// scaling with high-quality filtering. Unlike `draw_image`, alpha is
    /// preserved so the icon blends over the canvas background.
    pub fn draw_icon(&self, bgra: &[u8], iw: i32, ih: i32, x: f32, y: f32, w: f32, h: f32) {
        if iw <= 0 || ih <= 0 || bgra.len() < (iw * ih * 4) as usize {
            return;
        }
        unsafe {
            let mut img: *mut GpBitmap = std::ptr::null_mut();
            if GdipCreateBitmapFromScan0(iw, ih, iw * 4, PIXEL_PARGB, Some(bgra.as_ptr()), &mut img).0 != 0 {
                return;
            }
            GdipSetInterpolationMode(self.gfx, InterpolationModeHighQualityBicubic);
            GdipDrawImageRectRect(
                self.gfx,
                img as *mut GpImage,
                x, y, w, h,
                0.0, 0.0, iw as f32, ih as f32,
                UnitPixel,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
            );
            GdipDisposeImage(img as *mut GpImage);
        }
    }

    /// Blit a source sub-rectangle of `bgra` into the destination rect,
    /// scaling as needed; clipped to rounded corners when `radius > 0`.
    /// Used for zoom (crop a region and scale it up).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_image_crop(
        &self,
        bgra: &[u8],
        iw: i32,
        ih: i32,
        sx: f32,
        sy: f32,
        sw: f32,
        sh: f32,
        dx: f32,
        dy: f32,
        dw: f32,
        dh: f32,
        radius: f32,
    ) {
        if iw <= 0 || ih <= 0 || bgra.len() < (iw * ih * 4) as usize {
            return;
        }
        unsafe {
            let mut img: *mut GpBitmap = std::ptr::null_mut();
            if GdipCreateBitmapFromScan0(iw, ih, iw * 4, PIXEL_RGB, Some(bgra.as_ptr()), &mut img).0 != 0 {
                return;
            }
            let clip = if radius > 0.5 {
                let p = Self::rounded_path(dx, dy, dw, dh, radius);
                GdipSetClipPath(self.gfx, p, CombineModeReplace);
                Some(p)
            } else {
                None
            };
            GdipDrawImageRectRect(
                self.gfx,
                img as *mut GpImage,
                dx, dy, dw, dh,
                sx, sy, sw, sh,
                UnitPixel,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
            );
            if let Some(p) = clip {
                GdipResetClip(self.gfx);
                GdipDeletePath(p);
            }
            GdipDisposeImage(img as *mut GpImage);
        }
    }

    /// Copy the canvas out as top-down BGRA (`w * h * 4` bytes).
    pub fn read_bgra(&self) -> Vec<u8> {
        unsafe { std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize).to_vec() }
    }

    /// Force every pixel fully opaque — layered windows composite per
    /// pixel through this alpha channel, so a surface meant to cover
    /// something (a frozen desktop, a composed snapshot) must be flattened.
    pub fn opaque(&self) {
        unsafe {
            let px = std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize);
            for p in px.chunks_exact_mut(4) {
                p[3] = 0xFF;
            }
        }
    }

    /// Blit the canvas into an ordinary window's DC (a `WM_PAINT` handler).
    pub fn blit(&self, hdc: HDC) {
        unsafe {
            let _ = BitBlt(hdc, 0, 0, self.w, self.h, self.dc, 0, 0, SRCCOPY);
        }
    }

    /// Push the canvas to a layered window; only the surface (and thus the
    /// size) is updated, position stays with the window manager.
    pub fn present(&self, hwnd: HWND) {
        let size = SIZE { cx: self.w, cy: self.h };
        let src = POINT { x: 0, y: 0 };
        let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
            BlendOp: 0,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: 1,
        };
        unsafe {
            let _ = UpdateLayeredWindow(
                hwnd,
                HDC::default(),
                None,
                Some(&size),
                self.dc,
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteGraphics(self.gfx);
            GdipDisposeImage(self.image as *mut GpImage);
            SelectObject(self.dc, self.prev);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}
