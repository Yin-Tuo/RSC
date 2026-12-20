//! Explanatory strip: a solid band welded to one edge of the recording,
//! carrying whatever label the user configured. It only appears when it is
//! switched on and the user actually typed some text — an empty strip is no
//! strip at all, and there is no built-in credit/watermark on the band. The
//! band never changes during a session, so it is rasterised once when
//! recording starts and then memcpy'd into each frame alongside the captured
//! region.

use crate::config::{Edge, Settings};
use crate::media::capture::StripArt;
use super::gdi::{self, Align, Canvas};

const PLATE: u32 = gdi::argb(255, 0x0B, 0x0D, 0x12);
const INK: u32 = gdi::argb(255, 0xE8, 0xEA, 0xED);

/// Default band thickness in capture pixels, before extra text lines.
const BAND_H: i32 = 56;
const BAND_W: i32 = 240; // for the vertical edges
const LINE: i32 = 26;

pub struct Strip {
    edge: Edge,
    /// Band pixels, top-down BGRA, `w` × `h`.
    bgra: Vec<u8>,
    w: i32,
    h: i32,
}

/// Rasterise the band for a `rw`×`rh` capture region, or `None` when the
/// strip is switched off, the edge is "none", or there is no text to show.
pub fn build(rw: i32, rh: i32, prefs: &Settings) -> Option<Strip> {
    let edge = prefs.edge;
    if !prefs.strip_enabled() || rw < 8 || rh < 8 {
        return None;
    }
    let lines: Vec<&str> = prefs.strip.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return None;
    }
    let horizontal = matches!(edge, Edge::Top | Edge::Bottom);

    let thickness = if prefs.strip_h > 0 {
        prefs.strip_h
    } else if horizontal {
        BAND_H + LINE * (lines.len().max(1) as i32 - 1)
    } else {
        BAND_W
    };
    // Even, and never more than half the region it is attached to.
    let limit = if horizontal { rh } else { rw };
    let thickness = (thickness.clamp(24, (limit / 2).max(24))) & !1;
    let (w, h) = if horizontal { (rw, thickness) } else { (thickness, rh) };

    let canvas = Canvas::new(w, h)?;
    canvas.fill_rect(0.0, 0.0, w as f32, h as f32, PLATE);
    if horizontal {
        paint_band(&canvas, w, h, &lines);
    } else {
        paint_side(&canvas, w, h, &lines);
    }
    canvas.opaque();
    Some(Strip { edge, bgra: canvas.read_bgra(), w, h })
}

impl Strip {
    /// Frame size once the band is attached.
    pub fn out_size(&self, rw: i32, rh: i32) -> (i32, i32) {
        match self.edge {
            Edge::Top | Edge::Bottom => (rw, rh + self.h),
            Edge::Left | Edge::Right => (rw + self.w, rh),
            Edge::Off => (rw, rh),
        }
    }

    /// Where the captured region sits inside the frame.
    pub fn origin(&self) -> (i32, i32) {
        match self.edge {
            Edge::Top => (0, self.h),
            Edge::Left => (self.w, 0),
            _ => (0, 0),
        }
    }

    /// Write the band and the captured region into an output frame.
    pub fn place(&self, region: &[u8], rw: i32, rh: i32, dst: &mut [u8], out_w: i32) {
        let (ox, oy) = self.origin();
        let dst_stride = (out_w * 4) as usize;
        let reg_stride = (rw * 4) as usize;
        let band_stride = (self.w * 4) as usize;

        // Horizontal bands span the full width, so both halves are contiguous.
        if matches!(self.edge, Edge::Top | Edge::Bottom) {
            let band_off = if self.edge == Edge::Top {
                0
            } else {
                rh as usize * dst_stride
            };
            let reg_off = oy as usize * dst_stride;
            let band_len = band_stride * self.h as usize;
            let reg_len = reg_stride * rh as usize;
            if dst.len() >= band_off + band_len && dst.len() >= reg_off + reg_len {
                dst[band_off..band_off + band_len].copy_from_slice(&self.bgra[..band_len]);
                dst[reg_off..reg_off + reg_len].copy_from_slice(&region[..reg_len]);
            }
            return;
        }

        // Vertical bands: every row is band + region (or region + band).
        let band_x = if self.edge == Edge::Left {
            0usize
        } else {
            rw as usize * 4
        };
        let reg_x = ox as usize * 4;
        for row in 0..rh as usize {
            let d = row * dst_stride;
            if d + dst_stride > dst.len()
                || (row + 1) * band_stride > self.bgra.len()
                || (row + 1) * reg_stride > region.len()
            {
                break;
            }
            let s = row * band_stride;
            let r = row * reg_stride;
            dst[d + band_x..d + band_x + band_stride]
                .copy_from_slice(&self.bgra[s..s + band_stride]);
            dst[d + reg_x..d + reg_x + reg_stride].copy_from_slice(&region[r..r + reg_stride]);
        }
    }
}

/// Label on the left, vertically centred. No credit: the band shows only
/// what the user typed.
fn paint_band(canvas: &Canvas, w: i32, h: i32, lines: &[&str]) {
    let (wf, hf) = (w as f32, h as f32);
    let pad = (hf * 0.30).clamp(14.0, 30.0);
    let size = (hf * 0.32).clamp(12.0, 26.0);

    let lh = size * 1.35;
    let block = lh * lines.len() as f32;
    let mut ty = (hf - block) / 2.0;
    let tw = (wf - pad * 2.0).max(1.0);
    for line in lines {
        canvas.text(line, pad, ty, tw, lh, size, INK, false, true, Align::Left);
        ty += lh;
    }
}

/// Label centred on the band.
fn paint_side(canvas: &Canvas, w: i32, h: i32, lines: &[&str]) {
    let (wf, hf) = (w as f32, h as f32);
    let pad = 16.0;
    let size = (wf * 0.085).clamp(11.0, 22.0);

    let lh = size * 1.35;
    let block = lh * lines.len() as f32;
    let mut ty = (hf - block) / 2.0;
    for line in lines {
        canvas.text(line, pad, ty, wf - pad * 2.0, lh, size, INK, false, true, Align::Center);
        ty += lh;
    }
}

impl StripArt for Strip {
    fn out_size(&self, w: i32, h: i32) -> (i32, i32) {
        Strip::out_size(self, w, h)
    }
    fn origin(&self) -> (i32, i32) {
        Strip::origin(self)
    }
    fn place(&self, src: &[u8], w: i32, h: i32, dst: &mut [u8], out_w: i32) {
        Strip::place(self, src, w, h, dst, out_w)
    }
}
