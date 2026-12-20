//! Export dialog + transcode logic, ported from cadre project.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaBuffer, IMFSample, IMFSinkWriter, IMFSourceReader, MFCreateAttributes,
    MFCreateMediaType, MFCreateSinkWriterFromURL, MFCreateSourceReaderFromURL, MFStartup,
    MFMediaType_Video, MFShutdown, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoFormat_RGB32,
    MF_API_VERSION, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SDK_VERSION, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MFSTARTUP_NOSOCKET,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_PATHMUSTEXIST,
    SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetWindowRect, LoadCursorW, LoadIconW, PostMessageW,
    RegisterClassW, SetForegroundWindow, SetWindowPos, ShowWindow, CS_HREDRAW, CS_VREDRAW,
    HTCAPTION, HTCLIENT, IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW, WM_DESTROY,
    WM_LBUTTONUP, WM_NCHITTEST, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WM_USER,
};

use crate::platform::gdi::{self, Align, Canvas};
use crate::platform::win::{dpi_scale, hi_word, lo_word, scaled_px, wide};
use crate::strutil::{t, Locale, S};
use gdi::argb;
use crate::media::gif::GifWriter;

const W: i32 = 384;
const H: i32 = 452;
const P: i32 = 18;

const SPEEDS: [f64; 5] = [1.0, 2.0, 4.0, 6.0, 8.0];
const RES_H: [Option<u32>; 4] = [None, Some(1080), Some(720), Some(480)];
const DURATIONS: [u32; 4] = [0, 5, 10, 15];

const BG: u32 = argb(250, 0x16, 0x18, 0x1E);
const CARD: u32 = argb(255, 0x1E, 0x21, 0x28);
const PILL: u32 = argb(255, 0x25, 0x28, 0x30);
const BLUE: u32 = argb(255, 0x4C, 0x8D, 0xFF);
const ON_BLUE: u32 = argb(255, 0x0A, 0x1A, 0x33);
const FG: u32 = argb(255, 0xE8, 0xEA, 0xED);
const FG_DIM: u32 = argb(150, 0xE8, 0xEA, 0xED);
const FG_FAINT: u32 = argb(255, 0x8A, 0x90, 0x9C);
const GREEN: u32 = argb(255, 0x5D, 0xCA, 0xA5);
const RED: u32 = argb(255, 0xE5, 0x6B, 0x6B);
const WHITE: u32 = argb(255, 255, 255, 255);

const MF_VERSION: u32 = (MF_SDK_VERSION << 16) | MF_API_VERSION;
const MFVIDEO_INTERLACE_PROGRESSIVE: u32 = 2;

const WM_XPORT_PROG: u32 = WM_USER + 6;
const WM_XPORT_DONE: u32 = WM_USER + 7;

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Close, Format(bool), Choose, Speed(usize), Res(usize),
    Compress, Quality(usize), Duration(usize), Export,
}

struct ExportSettings {
    gif: bool, speed: f64, target_h: Option<u32>,
    compress: bool, quality: usize, max_secs: u32,
}

struct Panel {
    src: Option<PathBuf>,
    info: Option<ProbeInfo>,
    gif: bool,
    speed_idx: usize,
    res_idx: usize,
    compress: bool,
    quality_idx: usize,
    dur_idx: usize,
    running: bool,
    progress: i32,
    message: Option<(String, bool)>,
    cancel: Arc<AtomicBool>,
    locale: Locale,
}

impl Default for Panel {
    fn default() -> Self {
        Panel {
            src: None, info: None, gif: false, speed_idx: 1, res_idx: 0,
            compress: false, quality_idx: 2, dur_idx: 0, running: false,
            progress: 0, message: None, cancel: Arc::new(AtomicBool::new(false)),
            locale: Locale::En,
        }
    }
}

impl Panel {
    fn settings(&self) -> ExportSettings {
        ExportSettings {
            gif: self.gif,
            speed: SPEEDS[self.speed_idx],
            target_h: RES_H[self.res_idx],
            compress: self.compress,
            quality: self.quality_idx,
            max_secs: DURATIONS[self.dur_idx],
        }
    }
}

#[derive(Clone, Copy)]
struct ProbeInfo { w: u32, h: u32, fps: u32, dur_100ns: i64 }

thread_local! { static UI: RefCell<Panel> = RefCell::new(Panel::default()); }
static HWND_CELL: AtomicIsize = AtomicIsize::new(0);

fn window() -> Option<HWND> {
    let v = HWND_CELL.load(Ordering::Relaxed);
    (v != 0).then_some(HWND(v as *mut core::ffi::c_void))
}

pub fn open(locale: Locale) {
    UI.with(|u| u.borrow_mut().locale = locale);
    if let Some(hwnd) = window() {
        unsafe { let _ = ShowWindow(hwnd, SW_SHOW); let _ = SetForegroundWindow(hwnd); }
        repaint(Some(hwnd));
        return;
    }
    match create() {
        Ok(hwnd) => {
            HWND_CELL.store(hwnd.0 as isize, Ordering::Relaxed);
            unsafe { let _ = ShowWindow(hwnd, SW_SHOW); let _ = SetForegroundWindow(hwnd); }
            repaint(Some(hwnd));
        }
        Err(e) => crate::platform::win::warn(&format!("Could not open the export window:\n{e}")),
    }
}

fn create() -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(panel_proc),
            hInstance: HINSTANCE(hinst.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(HINSTANCE(hinst.0), PCWSTR(1 as *const u16)).unwrap_or_default(),
            lpszClassName: w!("rscExport"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("rscExport"), w!("Export"), WS_POPUP,
            0, 0, 10, 10, None, None, HINSTANCE(hinst.0), None,
        ).map_err(|e| e.to_string())?;
        let k = dpi_scale(hwnd);
        let (pw, ph) = (scaled_px(W, k), scaled_px(H, k));
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let x = wa.left + (wa.right - wa.left - pw) / 2;
        let y = wa.top + (wa.bottom - wa.top - ph) / 2;
        let _ = SetWindowPos(hwnd, HWND::default(), x, y, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE);
        Ok(hwnd)
    }
}

struct Slots {
    items: Vec<(Action, RECT)>, title_h: i32,
    format: Vec<RECT>, source: RECT, speed: Vec<RECT>, res: Vec<RECT>,
    compress_box: RECT, quality: Vec<RECT>, duration: Vec<RECT>,
    export: RECT, close: RECT, k: f32,
}

fn seg(x0: i32, y: i32, total: i32, h: i32, n: usize, gap: i32) -> Vec<RECT> {
    let pw = (total - (n as i32 - 1) * gap) / n as i32;
    (0..n).map(|i| {
        let x = x0 + i as i32 * (pw + gap);
        RECT { left: x, top: y, right: x + pw, bottom: y + h }
    }).collect()
}

fn arrange(hwnd: HWND) -> Slots {
    let k = dpi_scale(hwnd);
    let s = |v: i32| scaled_px(v, k);
    let cw = s(W) - 2 * s(P);
    let x0 = s(P);
    let mut items = Vec::new();
    let gif = UI.with(|u| u.borrow().gif);
    let close = RECT { left: s(W) - s(P) - s(22), top: s(14), right: s(W) - s(P) + s(2), bottom: s(14) + s(24) };
    let format = seg(x0, s(56), s(156), s(30), 2, s(6));
    let source = RECT { left: x0, top: s(98), right: x0 + cw, bottom: s(98) + s(40) };
    let speed = seg(x0, s(170), cw, s(30), 5, s(6));
    let res = seg(x0, s(230), cw, s(30), 4, s(6));
    let compress_box = RECT { left: x0, top: s(292), right: x0 + s(20), bottom: s(292) + s(20) };
    let quality = seg(x0, s(290), s(240), s(30), 3, s(6));
    let duration = seg(x0, s(348), cw, s(30), 4, s(6));
    let export = RECT { left: x0, top: s(400), right: x0 + cw, bottom: s(400) + s(40) };
    items.push((Action::Close, close));
    items.push((Action::Format(false), format[0]));
    items.push((Action::Format(true), format[1]));
    items.push((Action::Choose, source));
    for (i, r) in speed.iter().enumerate() { items.push((Action::Speed(i), *r)); }
    for (i, r) in res.iter().enumerate() { items.push((Action::Res(i), *r)); }
    if gif {
        for (i, r) in quality.iter().enumerate() { items.push((Action::Quality(i), *r)); }
        for (i, r) in duration.iter().enumerate() { items.push((Action::Duration(i), *r)); }
    } else {
        items.push((Action::Compress, compress_box));
    }
    items.push((Action::Export, export));
    Slots { items, title_h: s(48), format, source, speed, res, compress_box, quality, duration, export, close, k }
}

fn probe(hwnd: HWND, x: i32, y: i32) -> Option<Action> {
    arrange(hwnd).items.iter()
        .find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
        .map(|(a, _)| *a)
}

fn fmt_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 { format!("{:.1} GB", bytes as f64 / 1e9) }
    else { format!("{} MB", (bytes / 1_000_000).max(1)) }
}

fn repaint(hwnd: Option<HWND>) {
    let Some(hwnd) = hwnd else { return };
    let l = arrange(hwnd);
    let k = l.k;
    let Some(c) = Canvas::new(scaled_px(W, k), scaled_px(H, k)) else { return };
    let s = |v: i32| scaled_px(v, k) as f32;
    let sf = |v: f32| v * k;
    let fw = scaled_px(W, k) as f32;
    let fh = scaled_px(H, k) as f32;
    c.fill_rounded(0.0, 0.0, fw, fh, s(14), BG);
    c.stroke_rounded(0.5, 0.5, fw - 1.0, fh - 1.0, s(14), 1.0, argb(30, 255, 255, 255));
    UI.with(|u| {
        let u = u.borrow();
        let locale = u.locale;
        c.text(t(locale, S::ExpTitle), s(P), s(12), s(240), s(26), s(16), FG, false, true, Align::Left);
        let cx = (l.close.left + l.close.right) as f32 / 2.0;
        let cy = (l.close.top + l.close.bottom) as f32 / 2.0;
        let d = s(6);
        c.line(cx - d, cy - d, cx + d, cy + d, sf(1.6), FG_DIM);
        c.line(cx - d, cy + d, cx + d, cy - d, sf(1.6), FG_DIM);
        c.text(t(locale, S::ExpSilent), s(P), s(36), s(320), s(16), s(11), FG_FAINT, false, false, Align::Left);
        chip(&c, &l.format[0], "MP4", !u.gif, true, k);
        chip(&c, &l.format[1], "GIF", u.gif, true, k);
        let (sl, stp, sr, sb) = (l.source.left as f32, l.source.top as f32, l.source.right as f32, l.source.bottom as f32);
        c.fill_rounded(sl, stp, sr - sl, sb - stp, s(8), CARD);
        let icy = (stp + sb) / 2.0;
        let ix = sl + s(16);
        c.fill_rounded(ix, icy - s(3), s(15), s(11), sf(2.0), BLUE);
        c.fill_rounded(ix, icy - s(7), s(7), s(4), sf(1.5), BLUE);
        let (label, col) = match &u.src {
            Some(p) => (p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(), FG),
            None => (t(locale, S::ExpPick).to_string(), FG_DIM),
        };
        c.text(&label, ix + s(26), stp, sr - sl - s(96), sb - stp, s(13), col, false, false, Align::Left);
        c.text("Choose", sr - s(70), stp, s(58), sb - stp, s(12), BLUE, false, false, Align::Right);
        c.text(t(locale, S::ExpSpeed), s(P), s(148), s(200), s(18), s(12), FG_FAINT, false, false, Align::Left);
        for (i, r) in l.speed.iter().enumerate() { chip(&c, r, &format!("{}×", SPEEDS[i] as u32), i == u.speed_idx, true, k); }
        c.text(t(locale, S::ExpRes), s(P), s(208), s(200), s(18), s(12), FG_FAINT, false, false, Align::Left);
        for (i, r) in l.res.iter().enumerate() {
            let native_h = u.info.map(|inf| inf.h).unwrap_or(0);
            let (label, enabled) = match RES_H[i] {
                None => (t(locale, S::ExpOrig).to_string(), true),
                Some(h) => (format!("{h}p"), native_h == 0 || h < native_h),
            };
            chip(&c, r, &label, i == u.res_idx, enabled, k);
        }
        if u.gif {
            c.text(t(locale, S::ExpQual), s(P), s(268), s(200), s(18), s(12), FG_FAINT, false, false, Align::Left);
            let ql = [S::ExpQLow, S::ExpQMed, S::ExpQHigh];
            for (i, r) in l.quality.iter().enumerate() { chip(&c, r, t(locale, ql[i]), i == u.quality_idx, true, k); }
            c.text(t(locale, S::ExpLen), s(P), s(326), s(200), s(18), s(12), FG_FAINT, false, false, Align::Left);
            for (i, r) in l.duration.iter().enumerate() {
                let label = if DURATIONS[i] == 0 { t(locale, S::ExpFull).to_string() } else { format!("{}s", DURATIONS[i]) };
                chip(&c, r, &label, i == u.dur_idx, true, k);
            }
        } else {
            let (bl, bt, br) = (l.compress_box.left as f32, l.compress_box.top as f32, l.compress_box.right as f32);
            if u.compress {
                c.fill_rounded(bl, bt, s(20), s(20), s(5), BLUE);
                c.line(bl + s(5), bt + s(10), bl + s(9), bt + s(14), sf(2.0), WHITE);
                c.line(bl + s(9), bt + s(14), bl + s(15), bt + s(6), sf(2.0), WHITE);
            } else {
                c.stroke_rounded(bl + 0.5, bt + 0.5, s(19), s(19), s(5), sf(1.4), FG_DIM);
            }
            c.text(t(locale, S::ExpCompress), br + s(10), bt - s(2), s(320), s(24), s(12), FG, false, false, Align::Left);
        }
        if let Some(info) = &u.info {
            let set = u.settings();
            let (_, th, src_fps) = plan_dimensions(info, set.target_h);
            let fps = src_fps;
            let head = t(locale, S::ExpEst);
            let line = format!("{head} · {}× · {}p · {}fps", set.speed as u32, th, fps);
            c.text(&line, s(P), s(384), fw - 2.0 * s(P), s(18), s(11), FG_FAINT, false, false, Align::Left);
        }
        let (el, et, er, eb) = (l.export.left as f32, l.export.top as f32, l.export.right as f32, l.export.bottom as f32);
        let (ew, eh) = (er - el, eb - et);
        let ready = u.src.is_some();
        if u.running {
            c.fill_rounded(el, et, ew, eh, s(9), PILL);
            let frac = (u.progress as f32 / 1000.0).clamp(0.02, 1.0);
            c.fill_rounded(el, et, ew * frac, eh, s(9), argb(255, 0x2C, 0x5A, 0xA8));
            c.text(&format!("{}  {}%", t(locale, S::ExpRunning), u.progress / 10), el, et, ew, eh, s(14), FG, false, true, Align::Center);
        } else {
            let fill = if ready { BLUE } else { argb(255, 0x2A, 0x2D, 0x34) };
            let tc = if ready { ON_BLUE } else { FG_DIM };
            c.fill_rounded(el, et, ew, eh, s(9), fill);
            c.text(t(locale, S::ExpRun), el, et, ew, eh, s(14), tc, false, true, Align::Center);
        }
        if let Some((msg, err)) = &u.message {
            if !msg.is_empty() {
                let col = if *err { RED } else { GREEN };
                c.text(msg, s(P), eb + s(6), fw - 2.0 * s(P), s(16), s(11), col, false, false, Align::Center);
            }
        }
    });
    c.present(hwnd);
}

fn chip(c: &Canvas, r: &RECT, label: &str, selected: bool, enabled: bool, k: f32) {
    let s = |v: i32| scaled_px(v, k) as f32;
    let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let fill = if selected { BLUE } else { PILL };
    c.fill_rounded(x, y, w, h, s(7), fill);
    let col = if selected { ON_BLUE } else if enabled { FG } else { FG_DIM };
    c.text(label, x, y, w, h, s(12), col, false, selected, Align::Center);
}

fn pick_file(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let types = [
            COMDLG_FILTERSPEC { pszName: w!("MP4 video"), pszSpec: w!("*.mp4") },
            COMDLG_FILTERSPEC { pszName: w!("GIF video"), pszSpec: w!("*.gif") },
            COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
        ];
        let _ = dialog.SetFileTypes(&types);
        let _ = dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST);
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pw.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
        path
    }
}

fn on_pick(hwnd: HWND) {
    if let Some(path) = pick_file(hwnd) {
        let info = unsafe { probe_file(&path) }.ok();
        UI.with(|u| {
            let mut u = u.borrow_mut();
            u.src = Some(path);
            u.info = info;
            u.message = None;
            if let (Some(inf), Some(h)) = (u.info, RES_H[u.res_idx]) {
                if h >= inf.h { u.res_idx = 0; }
            }
        });
        repaint(Some(hwnd));
    }
}

// ── transcode ────────────────────────────────────────────────────────────

fn pack(hi: u32, lo: u32) -> u64 { ((hi as u64) << 32) | lo as u64 }
fn unpack(v: u64) -> (u32, u32) { ((v >> 32) as u32, v as u32) }

fn plan_dimensions(info: &ProbeInfo, target_h: Option<u32>) -> (u32, u32, u32) {
    let src_h = info.h.max(2);
    let src_w = info.w.max(2);
    let mut th = target_h.unwrap_or(src_h).min(src_h).max(64);
    let mut tw = ((src_w as u64 * th as u64 + src_h as u64 / 2) / src_h as u64) as u32;
    tw &= !1; th &= !1;
    let fps = info.fps.clamp(1, 120);
    (tw.max(2), th.max(2), fps)
}

fn plan_bitrate_kbps(tw: u32, th: u32, fps: u32, compress: bool) -> u32 {
    let base = crate::config::auto_bitrate(tw, th, fps);
    if compress { (base / 2).max(800) } else { base }
}

fn gif_params(quality: usize) -> (u16, u32) {
    match quality { 2 => (256, 20), 1 => (128, 15), _ => (64, 10) }
}
fn gif_fps(quality: usize, src_fps: u32) -> u32 { gif_params(quality).1.min(src_fps.max(1)) }

struct MfGuard;
impl MfGuard {
    fn new() -> windows::core::Result<MfGuard> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?; Ok(MfGuard) }
    }
}
impl Drop for MfGuard {
    fn drop(&mut self) { unsafe { let _ = MFShutdown(); } }
}

unsafe fn probe_file(path: &Path) -> windows::core::Result<ProbeInfo> {
    let _mf = MfGuard::new()?;
    let url = wide(&path.to_string_lossy());
    let reader = MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), None)?;
    let t = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)?;
    let (w, h) = unpack(t.GetUINT64(&MF_MT_FRAME_SIZE)?);
    let fps = match t.GetUINT64(&MF_MT_FRAME_RATE) {
        Ok(v) => { let (num, den) = unpack(v); if den == 0 { 30 } else { ((num as f64 / den as f64).round() as u32).clamp(1, 120) } }
        Err(_) => 30,
    };
    let dur = duration_100ns(&reader);
    Ok(ProbeInfo { w: w.max(2), h: h.max(2), fps, dur_100ns: dur })
}

unsafe fn duration_100ns(reader: &IMFSourceReader) -> i64 {
    use windows::Win32::Media::MediaFoundation::{MF_PD_DURATION, MF_SOURCE_READER_MEDIASOURCE};
    use windows::Win32::System::Com::StructuredStorage::PropVariantToInt64;
    match reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) {
        Ok(pv) => PropVariantToInt64(&pv).unwrap_or(0).max(0),
        Err(_) => 0,
    }
}

unsafe fn open_reader(path: &Path) -> windows::core::Result<IMFSourceReader> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 2)?;
    let attrs = attrs.unwrap();
    // Advanced video processing is what enables resizing (downscale) in the
    // source reader; it cannot be combined with ENABLE_VIDEO_PROCESSING
    // (MFCreateSourceReaderFromURL rejects that with E_INVALIDARG).
    attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
    attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
    let url = wide(&path.to_string_lossy());
    let reader = MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), Some(&attrs))?;
    reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
    reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)?;
    Ok(reader)
}

unsafe fn set_reader_output(reader: &IMFSourceReader, tw: u32, th: u32) -> windows::core::Result<()> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVIDEO_INTERLACE_PROGRESSIVE)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, pack(tw, th))?;
    reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &t)
}

unsafe fn set_reader_output_rgb(reader: &IMFSourceReader, tw: u32, th: u32) -> windows::core::Result<()> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVIDEO_INTERLACE_PROGRESSIVE)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, pack(tw, th))?;
    t.SetUINT32(&MF_MT_DEFAULT_STRIDE, tw * 4)?;
    reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &t)
}

/// The reader's actual output frame size after SetCurrentMediaType. If the
/// requested downscale was rejected the reader keeps the native size, so the
/// sink writer must be created with whatever the reader really produces.
unsafe fn reader_output_size(reader: &IMFSourceReader) -> Option<(u32, u32)> {
    let t = reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32).ok()?;
    let (w, h) = unpack(t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?);
    if w >= 2 && h >= 2 { Some((w, h)) } else { None }
}

unsafe fn open_writer(path: &Path, tw: u32, th: u32, fps: u32, bitrate_bps: u32) -> windows::core::Result<(IMFSinkWriter, u32)> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 1)?;
    let attrs = attrs.unwrap();
    attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
    let url = wide(&path.to_string_lossy());
    let writer = MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, Some(&attrs))?;
    let out = MFCreateMediaType()?;
    out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
    out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
    out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVIDEO_INTERLACE_PROGRESSIVE)?;
    out.SetUINT64(&MF_MT_FRAME_SIZE, pack(tw, th))?;
    out.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
    out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
    let stream = writer.AddStream(&out)?;
    let inp = MFCreateMediaType()?;
    inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVIDEO_INTERLACE_PROGRESSIVE)?;
    inp.SetUINT64(&MF_MT_FRAME_SIZE, pack(tw, th))?;
    inp.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
    writer.SetInputMediaType(stream, &inp, None)?;
    writer.BeginWriting()?;
    Ok((writer, stream))
}

unsafe fn transcode(reader: &IMFSourceReader, writer: &IMFSinkWriter, stream: u32, speed: f64, fps: u32, dur_100ns: i64, cancel: &AtomicBool, hwnd: HWND) -> Result<(), String> {
    let out_dur = 10_000_000i64 / fps.max(1) as i64;
    let mut next_emit = 0i64;
    let mut wrote_any = false;
    let mut last_permille = -1i32;
    loop {
        if cancel.load(Ordering::Relaxed) { return Err("canceled".into()); }
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample: Option<IMFSample> = None;
        reader.ReadSample(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))
            .map_err(|e| format!("read failed: {e}"))?;
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 { break; }
        let Some(sample) = sample else { continue; };
        let out_pts = (ts as f64 / speed.max(0.1)) as i64;
        if out_pts < next_emit { continue; }
        sample.SetSampleTime(out_pts).map_err(|e| e.to_string())?;
        sample.SetSampleDuration(out_dur).map_err(|e| e.to_string())?;
        writer.WriteSample(stream, &sample).map_err(|e| format!("write failed: {e}"))?;
        next_emit = out_pts + out_dur;
        wrote_any = true;
        if dur_100ns > 0 {
            let permille = ((ts.min(dur_100ns) * 1000) / dur_100ns) as i32;
            if permille != last_permille {
                last_permille = permille;
                let _ = PostMessageW(hwnd, WM_XPORT_PROG, WPARAM(permille as usize), LPARAM(0));
            }
        }
    }
    writer.Finalize().map_err(|e| format!("finalize failed: {e}"))?;
    if !wrote_any { return Err("no frames were exported".into()); }
    Ok(())
}

unsafe fn export_gif(reader: &IMFSourceReader, tw: u32, th: u32, fps: u32, speed: f64, dur_100ns: i64, max_secs: u32, max_colors: u16, dst: &Path, cancel: &AtomicBool, hwnd: HWND) -> Result<(), String> {
    let mut gw = GifWriter::new(tw as u16, th as u16);
    let interval = 10_000_000i64 / fps.max(1) as i64;
    let cap = if max_secs > 0 { max_secs as i64 * 10_000_000 } else { i64::MAX };
    let denom = { let full = (dur_100ns as f64 / speed.max(0.1)) as i64; (if cap < full { cap } else { full }).max(1) };
    let stride = tw as usize * 4;
    let mut rgb = vec![0u8; tw as usize * th as usize * 3];
    let mut next_emit = 0i64;
    let mut delay_acc = 0.0f64;
    let mut wrote = false;
    let mut last_permille = -1i32;
    loop {
        if cancel.load(Ordering::Relaxed) { return Err("canceled".into()); }
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample: Option<IMFSample> = None;
        reader.ReadSample(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))
            .map_err(|e| format!("read failed: {e}"))?;
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 { break; }
        let Some(sample) = sample else { continue; };
        let out_pts = (ts as f64 / speed.max(0.1)) as i64;
        if out_pts > cap { break; }
        if out_pts < next_emit { continue; }
        let buffer: IMFMediaBuffer = sample.ConvertToContiguousBuffer().map_err(|e| e.to_string())?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        buffer.Lock(&mut ptr, None, Some(&mut len)).map_err(|e| e.to_string())?;
        if !ptr.is_null() && len as usize >= stride * th as usize {
            let src = std::slice::from_raw_parts(ptr, len as usize);
            for y in 0..th as usize {
                let row = y * stride;
                let orow = y * tw as usize * 3;
                for x in 0..tw as usize {
                    let i = row + x * 4;
                    let o = orow + x * 3;
                    rgb[o] = src[i + 2]; rgb[o + 1] = src[i + 1]; rgb[o + 2] = src[i];
                }
            }
        }
        let _ = buffer.Unlock();
        delay_acc += 100.0 / fps.max(1) as f64;
        let d = delay_acc.round();
        delay_acc -= d;
        gw.add_frame(&rgb, (d as u16).max(2), max_colors);
        next_emit = out_pts + interval;
        wrote = true;
        let permille = ((out_pts.min(denom) * 1000) / denom) as i32;
        if permille != last_permille {
            last_permille = permille;
            let _ = PostMessageW(hwnd, WM_XPORT_PROG, WPARAM(permille as usize), LPARAM(0));
        }
    }
    if !wrote { return Err("no frames were exported".into()); }
    std::fs::write(dst, gw.finish()).map_err(|e| format!("write failed: {e}"))?;
    Ok(())
}

fn output_path(src: &Path, s: &ExportSettings) -> PathBuf {
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "export".into());
    let dir = src.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let mut tag = String::new();
    if s.speed > 1.0 { tag.push_str(&format!("_{}x", s.speed as u32)); }
    if let Some(h) = s.target_h { tag.push_str(&format!("_{h}p")); }
    let ext = if s.gif { "gif" } else { "mp4" };
    if tag.is_empty() { tag.push_str("_export"); }
    let mut path = dir.join(format!("{stem}{tag}.{ext}"));
    let mut n = 2;
    while path.exists() { path = dir.join(format!("{stem}{tag}_{n}.{ext}")); n += 1; }
    path
}

fn run_export(hwnd: HWND) {
    let (src, info, settings, locale, running) = UI.with(|u| {
        let u = u.borrow();
        (u.src.clone(), u.info, u.settings(), u.locale, u.running)
    });
    if running { return; }
    let Some(src) = src else {
        UI.with(|u| u.borrow_mut().message = Some((t(locale, S::ExpPickFirst).to_string(), true)));
        repaint(Some(hwnd));
        return;
    };
    let info = info.unwrap_or(ProbeInfo { w: 1920, h: 1080, fps: 30, dur_100ns: 0 });
    let dst = output_path(&src, &settings);
    let cancel = Arc::new(AtomicBool::new(false));
    UI.with(|u| {
        let mut u = u.borrow_mut();
        u.running = true; u.progress = 0; u.message = None; u.cancel = cancel.clone();
    });
    repaint(Some(hwnd));
    let post = SendHwnd(hwnd);
    std::thread::spawn(move || {
        let result: Result<String, String> = if settings.gif {
            export_gif_path(&src, &dst, info, &settings, &cancel, post.hwnd())
        } else {
            export_mp4_path(&src, &dst, info, &settings, &cancel, post.hwnd())
        };
        let (text, is_err) = match result {
            Ok(name) => (format!("{}{name}", t(locale, S::Saved)), false),
            Err(e) if e == "canceled" => (String::new(), false),
            Err(e) => (format!("{} {e}", t(locale, S::ExpFail)), true),
        };
        let boxed = Box::new((text, is_err));
        unsafe { let _ = PostMessageW(post.hwnd(), WM_XPORT_DONE, WPARAM(0), LPARAM(Box::into_raw(boxed) as isize)); }
    });
}

struct SendHwnd(HWND);
unsafe impl Send for SendHwnd {}
impl SendHwnd { fn hwnd(&self) -> HWND { self.0 } }

fn export_mp4_path(src: &Path, dst: &Path, info: ProbeInfo, s: &ExportSettings, cancel: &AtomicBool, hwnd: HWND) -> Result<String, String> {
    unsafe {
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result: Result<String, String> = (|| -> Result<String, String> {
            let _mf = MfGuard::new().map_err(|e| e.to_string())?;
            let (tw, th, fps) = plan_dimensions(&info, s.target_h);
            let reader = open_reader(src).map_err(|e| e.to_string())?;
            let scaled = set_reader_output(&reader, tw, th).is_ok();
            // If the reader refuses the requested size, fall back to the native
            // size. A reader whose SetCurrentMediaType failed is left in a bad
            // state, so use a fresh reader for the fallback.
            let (reader, aw, ah) = if scaled {
                let (aw, ah) = reader_output_size(&reader).unwrap_or((tw, th));
                (reader, aw, ah)
            } else {
                drop(reader);
                let reader = open_reader(src).map_err(|e| e.to_string())?;
                set_reader_output(&reader, info.w, info.h).map_err(|e| e.to_string())?;
                let (aw, ah) = reader_output_size(&reader).unwrap_or((info.w, info.h));
                (reader, aw, ah)
            };
            let kbps = plan_bitrate_kbps(aw, ah, fps, s.compress);
            let (writer, stream) = open_writer(dst, aw, ah, fps, kbps.saturating_mul(1000)).map_err(|e| e.to_string())?;
            transcode(&reader, &writer, stream, s.speed, fps, info.dur_100ns, cancel, hwnd).map_err(|e| e.to_string())?;
            Ok(dst.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| "export.mp4".into()))
        })();
        if co.is_ok() { CoUninitialize(); }
        result
    }
}

fn export_gif_path(src: &Path, dst: &Path, info: ProbeInfo, s: &ExportSettings, cancel: &AtomicBool, hwnd: HWND) -> Result<String, String> {
    unsafe {
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result: Result<String, String> = (|| -> Result<String, String> {
            let _mf = MfGuard::new().map_err(|e| e.to_string())?;
            let (tw, th, src_fps) = plan_dimensions(&info, s.target_h);
            let (colors, gfps) = gif_params(s.quality);
            let fps = gfps.min(src_fps.max(1));
            let reader = open_reader(src).map_err(|e| e.to_string())?;
            let scaled = set_reader_output_rgb(&reader, tw, th).is_ok();
            let (reader, aw, ah) = if scaled {
                let (aw, ah) = reader_output_size(&reader).unwrap_or((tw, th));
                (reader, aw, ah)
            } else {
                drop(reader);
                let reader = open_reader(src).map_err(|e| e.to_string())?;
                set_reader_output_rgb(&reader, info.w, info.h).map_err(|e| e.to_string())?;
                let (aw, ah) = reader_output_size(&reader).unwrap_or((info.w, info.h));
                (reader, aw, ah)
            };
            export_gif(&reader, aw, ah, fps, s.speed, info.dur_100ns, s.max_secs, colors, dst, cancel, hwnd).map_err(|e| e.to_string())?;
            Ok(dst.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| "export.gif".into()))
        })();
        if co.is_ok() { CoUninitialize(); }
        result
    }
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let y = hi_word(lparam.0) - r.top;
            let x = lo_word(lparam.0) - r.left;
            let l = arrange(hwnd);
            if y < l.title_h && !(x >= l.close.left && x < l.close.right && y >= l.close.top && y < l.close.bottom) {
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_LBUTTONUP => {
            let (x, y) = (lo_word(lparam.0), hi_word(lparam.0));
            if let Some(act) = probe(hwnd, x, y) {
                let running = UI.with(|u| u.borrow().running);
                match act {
                    Action::Close => { UI.with(|u| u.borrow().cancel.store(true, Ordering::Relaxed)); let _ = ShowWindow(hwnd, SW_HIDE); }
                    _ if running => {}
                    Action::Format(gif) => { UI.with(|u| u.borrow_mut().gif = gif); repaint(Some(hwnd)); }
                    Action::Choose => on_pick(hwnd),
                    Action::Speed(i) => { UI.with(|u| u.borrow_mut().speed_idx = i); repaint(Some(hwnd)); }
                    Action::Res(i) => {
                        let ok = UI.with(|u| {
                            let mut u = u.borrow_mut();
                            let allowed = match (u.info, RES_H[i]) { (Some(inf), Some(h)) => h < inf.h, _ => true };
                            if allowed { u.res_idx = i; }
                            allowed
                        });
                        if ok { repaint(Some(hwnd)); }
                    }
                    Action::Compress => { UI.with(|u| { let mut u = u.borrow_mut(); u.compress = !u.compress; }); repaint(Some(hwnd)); }
                    Action::Quality(i) => { UI.with(|u| u.borrow_mut().quality_idx = i); repaint(Some(hwnd)); }
                    Action::Duration(i) => { UI.with(|u| u.borrow_mut().dur_idx = i); repaint(Some(hwnd)); }
                    Action::Export => run_export(hwnd),
                }
            }
            LRESULT(0)
        }
        WM_XPORT_PROG => { UI.with(|u| u.borrow_mut().progress = wparam.0 as i32); repaint(Some(hwnd)); LRESULT(0) }
        WM_XPORT_DONE => {
            let (text, is_err) = *Box::from_raw(lparam.0 as *mut (String, bool));
            UI.with(|u| {
                let mut u = u.borrow_mut();
                u.running = false; u.progress = 0;
                u.message = Some((text, is_err));
            });
            repaint(Some(hwnd));
            LRESULT(0)
        }
        WM_DESTROY => { UI.with(|u| u.borrow().cancel.store(true, Ordering::Relaxed)); HWND_CELL.store(0, Ordering::Relaxed); LRESULT(0) }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
