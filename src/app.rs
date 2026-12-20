//! Application core: command dispatcher, state machine, session lifecycle.
//! The UI thread owns the Host (thread-local). A recording spawns
//! capture + audio workers wired with channels; the encoder thread
//! owns the sink writer until finalization.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{channel, sync_channel};
use std::sync::Arc;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, PostMessageW, PostQuitMessage, SetWindowPos, ShowWindow,
    IsWindow, HWND_TOPMOST, GWLP_USERDATA, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE,
};

use crate::config::{self, Edge, Loc, Settings, Src};
use crate::keys;
use crate::media::{self, capture::Ctx, encode, audio, camera};
use crate::platform::{self, shell, win};
use crate::strutil::{self, Locale, S};
use crate::ui;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase { Idle, Recording, Paused, Saving }

static PHASE: AtomicU8 = AtomicU8::new(0);
/// Which shortcut slot is capturing a key (0..3), 255 = idle.
static REMAP_SLOT: AtomicU8 = AtomicU8::new(255);
pub fn phase() -> Phase {
    match PHASE.load(Ordering::Relaxed) { 1=>Phase::Recording, 2=>Phase::Paused, 3=>Phase::Saving, _=>Phase::Idle }
}
fn set_phase(h: &mut Host, p: Phase) {
    h.phase = p;
    PHASE.store(match p { Phase::Idle=>0, Phase::Recording=>1, Phase::Paused=>2, Phase::Saving=>3 }, Ordering::Relaxed);
}

pub struct Session {
    pub ctx: Arc<Ctx>,
    pub tx: std::sync::mpsc::SyncSender<media::EncSlot>,
    pub workers: Vec<JoinHandle<()>>,
    pub out: String,
}

/// State saved while the text input box fills the recording region. Snap
/// tracking is suspended meanwhile and restored when the box closes.
pub struct TextMode {
    /// Window that was being followed by snap tracking (0 = not snapped).
    tracking: isize,
}

pub struct Host {
    pub prefs: Settings,
    pub phase: Phase,
    pub vp: HWND,
    pub tb: HWND,
    pub sound: Src,
    pub locale: Locale,
    pub shown: bool,
    pub wda_ok: bool,
    quit_after: bool,
    cam: Option<(Arc<camera::Cam>, JoinHandle<()>)>,
    pending: Option<String>,
    pub session: Option<Session>,
    /// Live text overlay draft: typed while idle, carried into the next
    /// recording, and kept in step with the session while one is running.
    pub overlay_text: String,
    /// Some while the text input box is covering the capture region.
    pub text_mode: Option<TextMode>,
}

thread_local! { static HOST: RefCell<Option<Host>> = const { RefCell::new(None) }; }
pub fn swap<R>(f: impl FnOnce(&mut Host) -> R) -> Option<R> {
    HOST.with(|c| { let mut g = c.try_borrow_mut().ok()?; g.as_mut().map(f) })
}
fn locale() -> Locale { swap(|h| h.locale).unwrap_or(Locale::En) }

/// Persist the current settings to the registry.
fn save_prefs(p: &Settings) {
    win::prefs_write(&p.render());
}

// ── Actions ──────────────────────────────────────────────────────────────

/// Shortcut "start recording": begin from idle, or resume when paused.
pub fn on_record_start() {
    match phase() {
        Phase::Idle => begin(),
        Phase::Paused => on_record_toggle(),
        _ => {}
    }
}

/// Shortcut "pause recording": pause while recording, resume when paused.
pub fn on_record_pause() {
    match phase() {
        Phase::Recording | Phase::Paused => on_record_toggle(),
        _ => {}
    }
}

pub fn on_record_toggle() {
    match phase() {
        Phase::Idle => begin(),
        Phase::Recording => { swap(|h| { if let Some(s)=&h.session { s.ctx.live.store(false,Ordering::Release); s.ctx.clock.hold(); } set_phase(h,Phase::Paused); }).unwrap(); ui::repaint_all(); }
        Phase::Paused => { swap(|h| { if let Some(s)=&h.session { s.ctx.clock.release(); s.ctx.live.store(true,Ordering::Release); } set_phase(h,Phase::Recording); }).unwrap(); ui::repaint_all(); }
        Phase::Saving => {}
    }
}

fn begin() {
    let Some((vp,tb,prefs,src,loc)) = swap(|h|(h.vp,h.tb,h.prefs.clone(),h.sound,h.locale)) else { return };
    let (x,y,mut w,mut h) = ui::frame::grab_rect(vp);
    w&=!1; h&=!1;
    if w<64||h<64 { win::warn(strutil::t(loc,S::ErrSmall)); return; }
    ui::frame::lock_rect(vp,x,y,w,h);
    let dir = win::videos_dir();
    if let Err(e)=std::fs::create_dir_all(&dir) { win::warn(&format!("{}\n{}\n{e}",strutil::t(loc,S::ErrFolder),dir.display())); return; }
    let out = format!("RSC_{}.mp4", win::stamp());
    let path = dir.join(&out);
    let ctx = Arc::new(Ctx::new(x,y,w,h));
    ctx.glow.store(prefs.glow,Ordering::Release);
    ctx.keys_on.store(prefs.keys,Ordering::Release);
    // If the region is snapped to a window, carry the target into the
    // recording session: the capture thread then uses PrintWindow on that
    // window, so its own content is recorded even while other windows cover it.
    let tracked = ui::frame::tracked_hwnd();
    if tracked != 0 {
        ctx.track_hwnd.store(tracked, Ordering::Relaxed);
        ctx.use_printwindow.store(true, Ordering::Relaxed);
    }
    let (tx,rx) = sync_channel::<media::EncSlot>(32);
    let (ptx,prx) = channel::<Vec<u8>>();
    let mut workers = Vec::new();
    let mut sparams = None;
    if src != Src::Off {
        let (rtx,rrx) = channel();
        let c2=ctx.clone(); let t2=tx.clone();
        workers.push(std::thread::spawn(move || audio::run(c2,t2,rtx,src)));
        match rrx.recv_timeout(std::time::Duration::from_millis(2000)) {
            Ok(Ok(rate)) => sparams = Some(encode::SoundSpec{rate}),
            Ok(Err(e)) => win::warn(&format!("{}\n({e})",strutil::t(loc,S::ErrSound))),
            Err(_) => win::warn(strutil::t(loc,S::ErrSoundTO)),
        }
    }
    let strip = crate::platform::strip::build(w,h,&prefs).map(Arc::new);
    // Strip module not yet written — skip if unavailable
    let (ow,oh) = match &strip { Some(s)=>s.out_size(w,h), None=>(w,h) };
    let kbps = if prefs.bitrate==0 { config::auto_bitrate(ow as u32,oh as u32,prefs.fps) } else { prefs.bitrate };
    let vid = encode::VidSpec{w:ow as u32,h:oh as u32,fps:prefs.fps,bitrate_bps:kbps.saturating_mul(1000)};
    let notify = encode::HwndPoster::from(tb);
    let ptx2 = ptx.clone();
    std::thread::spawn(move || encode::run(path,vid,sparams,rx,ptx2,notify));
    let c3=ctx.clone(); let t3=tx.clone();
    let (fps,cursor)=(prefs.fps,prefs.cursor);
    workers.push(std::thread::spawn(move || media::capture::grab_loop(c3,w,h,fps,cursor,strip,t3,prx,ptx)));
    ctx.clock.start_now();
    ctx.live.store(true,Ordering::Release);
    ui::frame::attach(vp,Some(ctx.clone()));
    swap(|h| { h.session=Some(Session{ctx,tx,workers,out}); set_phase(h,Phase::Recording); }).unwrap();
    ui::repaint_all();
}

pub fn on_stop() {
    let taken = swap(|h| {
        if !matches!(h.phase,Phase::Recording|Phase::Paused) { return None; }
        set_phase(h,Phase::Saving);
        let s=h.session.take();
        if let Some(s)=&s { h.pending=Some(s.out.clone()); }
        s.map(|s|(s,h.vp))
    }).flatten();
    let Some((sess,vp)) = taken else { return };
    ui::frame::attach(vp,None);
    sess.ctx.live.store(false,Ordering::Release);
    sess.ctx.stop.store(true,Ordering::Release);
    let Session{tx,workers,..}=sess;
    std::thread::spawn(move || { for w in workers { let _=w.join(); } let _=tx.send(media::EncSlot::Done); });
    ui::repaint_all();
}

pub fn on_shot() {
    if phase()==Phase::Saving { return; }
    let Some((vp,tb,cursor,bg,wda,loc)) = swap(|h|(h.vp,h.tb,h.prefs.cursor,h.prefs.shot_bg,h.wda_ok,h.locale)) else { return };
    let (x,y,w,h)=ui::frame::grab_rect(vp);
    if w<8||h<8 { return; }
    let dir=win::videos_dir();
    if let Err(e)=std::fs::create_dir_all(&dir) { win::warn(&format!("{}\n{}\n{e}",strutil::t(loc,S::ErrFolder),dir.display())); return; }
    let name=format!("SHOT_{}.png",win::stamp());
    let path=dir.join(&name);
    match media::capture::snapshot(x,y,w,h,cursor) {
        Err(e)=>win::warn(&format!("{}\n{e}",strutil::t(loc,S::ErrShot))),
        Ok(px)=>{
            let (px,ow,oh)=match crate::platform::dressup::dress(&px,w,h,bg) { Some((p,ow,oh))=>((p,ow as u32,oh as u32)), None=>(px,w as u32,h as u32) };
            if wda||phase()==Phase::Idle { ui::frame::blink(vp); }
            let notify=encode::HwndPoster::from(tb);
            std::thread::spawn(move || {
                let (ok,txt)=match media::capture::save_png(&path,ow,oh,&px) { Ok(()) => (1usize,name), Err(e) => (0usize,e) };
                let b=Box::into_raw(Box::new(txt));
                unsafe { let _=PostMessageW(notify.hwnd(),platform::MSG_SHOT,WPARAM(ok),LPARAM(b as isize)); }
            });
        }
    }
}

pub fn on_snip() { ui::picker::begin(); }

pub fn on_strip_set(edge: Edge, text: String, size: i32) {
    let _ = swap(|h| {
        h.prefs.edge = edge;
        h.prefs.strip = text;
        h.prefs.strip_h = size;
        // Saving an edge also switches the strip on (picking "none" = off).
        h.prefs.strip_on = edge != Edge::Off;
        save_prefs(&h.prefs);
    });
    ui::repaint_all();
}

/// Toolbar button: turn the special note on or off. The choice is
/// remembered; an enabled note with empty text draws nothing, so it never
/// adds a watermark to the video. No toast here: the button's red outline
/// already shows the state, and a popup would be recorded along with the UI.
pub fn on_strip_toggle() {
    let _ = swap(|h| {
        if h.prefs.strip_enabled() {
            h.prefs.strip_on = false;
        } else {
            h.prefs.strip_on = true;
            if h.prefs.edge == Edge::Off {
                h.prefs.edge = Edge::Top;
            }
        }
        save_prefs(&h.prefs);
    });
    ui::repaint_all();
}

/// The text box editor calls this on every change; the text is kept as a
/// draft so closing and reopening the text box shows what was typed.
pub fn on_text_changed(text: String) {
    swap(|h| h.overlay_text = text);
}

/// The text currently shown on the live overlay (the draft while idle).
pub fn live_text() -> String {
    swap(|h| h.overlay_text.clone()).unwrap_or_default()
}

/// Toolbar text button: enter the text-box mode, or leave it if already on.
pub fn on_text_toggle() {
    if swap(|h| h.text_mode.is_some()).unwrap_or(false) {
        ui::textin::close_window();
    } else {
        enter_text_mode();
    }
}

/// Turn the recording region into a text box: the editor window covers the
/// capture rectangle so what is typed is captured. Snap tracking pauses while
/// the box is up; its target is remembered for when the box closes.
fn enter_text_mode() {
    if phase() == Phase::Saving {
        return;
    }
    let Some(vp) = swap(|h| h.vp) else { return };
    let (x, y, w, h) = ui::frame::grab_rect(vp);
    // Leave enough room for the text field plus its buttons.
    if w < 280 || h < 180 {
        win::warn(strutil::t(locale(), S::ErrTextSmall));
        return;
    }
    let tracking = ui::frame::tracked_hwnd();
    if tracking != 0 {
        ui::frame::stop_tracking(vp);
    }
    swap(|h| h.text_mode = Some(TextMode { tracking }));
    ui::textin::open_region(x, y, w, h);
    // The T button shows its active (red outline) state while the box is up.
    ui::repaint_all();
}

/// The text box has been closed: go back to the recording view as it was —
/// if the frame was snapped to a window, snap to that same window again.
pub fn on_text_mode_closed() {
    let Some(Some(tm)) = swap(|h| h.text_mode.take()) else { return };
    if tm.tracking != 0 {
        if let Some(vp) = swap(|h| h.vp) {
            let target = HWND(tm.tracking as *mut core::ffi::c_void);
            if unsafe { IsWindow(target).as_bool() } {
                ui::frame::start_tracking(vp, target);
                ui::frame::follow_target(vp);
            }
        }
    }
    ui::repaint_all();
}

pub fn on_cam_toggle() {
    if ui::cam::is_open() {
        swap(|h| {
            if let Some(r)=ui::cam::rect() { h.prefs.cam=Some(r); }
            h.prefs.cam_round=ui::cam::is_round();
            if let Some((cam,w)) = h.cam.take() { cam.request_stop(); let _=w.join(); }
        });
        ui::cam::close();
    } else {
        match camera::start() {
            Some((cam,w)) => {
                // Dock the bubble at the bottom-right of the recording frame;
                // only its remembered size is kept between sessions.
                let (round,saved)=swap(|h|(h.prefs.cam_round,h.prefs.cam)).unwrap_or((true,None));
                let size=saved.map(|(_,_,w,_)| w);
                ui::cam::open(cam.clone(),round,size);
                swap(|h| h.cam=Some((cam,w))).unwrap();
            }
            None => win::warn(strutil::t(locale(),S::ErrNoCam)),
        }
    }
    ui::repaint_all();
}

pub fn on_sound_pick(s: Src) {
    if phase()!=Phase::Idle { return; }
    swap(|h| { h.sound=s; h.prefs.sound=s; h.locale }).unwrap_or(Locale::En);
    ui::repaint_all();
}
pub fn on_sound_cycle() { if let Some(n)=swap(|h|h.sound.next()) { on_sound_pick(n); } }

pub fn on_glow_toggle() { let loc=swap(|h|{h.prefs.glow=!h.prefs.glow; if let Some(s)=&h.session {s.ctx.glow.store(h.prefs.glow,Ordering::Release);} h.locale}).unwrap_or(Locale::En); ui::repaint_all(); win::toast(strutil::t(loc,S::MenuGlow)); }
pub fn on_keys_toggle() { let loc=swap(|h|{h.prefs.keys=!h.prefs.keys; if let Some(s)=&h.session {s.ctx.keys_on.store(h.prefs.keys,Ordering::Release);} h.locale}).unwrap_or(Locale::En); ui::repaint_all(); win::toast(strutil::t(loc,S::MenuKeys2)); }
pub fn on_zoom_toggle() { swap(|h|{h.prefs.zoom=!h.prefs.zoom;}).unwrap(); ui::repaint_all(); }
pub fn on_backdrop_pick(bg: crate::config::Bg) { let loc=swap(|h|{h.prefs.shot_bg=bg; save_prefs(&h.prefs); h.locale}).unwrap_or(Locale::En); ui::repaint_all(); }

/// The user dragged the toolbar to (x, y): remember that position so the bar
/// stays docked there instead of snapping back under the viewport.
pub fn on_bar_moved(x: i32, y: i32) {
    swap(|h| {
        h.prefs.bar = Some((x, y));
        save_prefs(&h.prefs);
    });
}
pub fn on_locale_pick(l: Loc) { swap(|h|{h.prefs.lang=l; h.locale=match l{Loc::En=>Locale::En,Loc::Zh=>Locale::Zh,_=>platform::system_locale()}}).unwrap(); ui::repaint_all(); }
pub fn on_show_hide() { let show=swap(|h|!h.shown).unwrap_or(true); apply_shown(show); }
pub fn on_minimize() { apply_shown(false); }

fn apply_shown(show: bool) {
    if let Some(Some(Some((vp,tb)))) = swap(|h| { h.shown=show; Some(Some((h.vp,h.tb))) }) {
    unsafe {
        if show { ShowWindow(vp,SW_SHOWNOACTIVATE); ShowWindow(tb,SW_SHOWNOACTIVATE);
            SetWindowPos(vp,HWND_TOPMOST,0,0,0,0,SWP_NOMOVE|SWP_NOSIZE|SWP_NOACTIVATE|SWP_SHOWWINDOW);
            SetWindowPos(tb,HWND::default(),0,0,0,0,SWP_NOMOVE|SWP_NOSIZE|SWP_NOACTIVATE|SWP_SHOWWINDOW);
        } else { ShowWindow(vp,SW_HIDE); ShowWindow(tb,SW_HIDE); }
    }
    if show { ui::cam::show(); } else { ui::cam::hide(); }
    ui::clockwin::set_visible(show);
    if show { ui::repaint_all(); } else { ui::hide_tip(); }
    }
}

pub fn on_snap() {
    let Some((vp,tb,loc))=swap(|h|(h.vp,h.tb,h.locale)) else { return };
    if ui::frame::is_tracking() {
        ui::frame::restore_snap(vp);
    } else {
        let fg=unsafe{GetForegroundWindow()}; let (dsh,shl)=unsafe{(GetDesktopWindow(),GetShellWindow())};
        if fg.0.is_null()||fg.0==vp.0||fg.0==tb.0||fg.0==dsh.0||fg.0==shl.0 { win::warn(strutil::t(loc,S::ErrSnap)); return; }
        let mut r=RECT::default();
        unsafe { let _ = GetWindowRect(fg, &mut r); };
        let l=r.left; let t=r.top;
        let w=(r.right-r.left).max(64); let h=(r.bottom-r.top).max(64);
        ui::frame::save_snap_restore(vp);
        ui::frame::lock_rect(vp,l,t,w,h);
        ui::frame::start_tracking(vp, fg);
        let ptr = unsafe { GetWindowLongPtrW(vp, GWLP_USERDATA) };
        if ptr != 0 {
            let ctx = unsafe { &*(ptr as *const Ctx) };
            ctx.x.store(l, Ordering::Relaxed);
            ctx.y.store(t, Ordering::Relaxed);
            ctx.w.store(w, Ordering::Relaxed);
            ctx.h.store(h, Ordering::Relaxed);
        }
    }
    ui::frame::repaint(vp); ui::controls::place(tb,vp);
}

/// Begin capturing a key combo for shortcut slot `i`
/// (0=start 1=pause 2=stop 3=shot 4=snip).
pub fn remap_capture_start(i: usize) {
    REMAP_SLOT.store(i as u8, Ordering::Relaxed);
    // While waiting for the new key, release the global hotkeys so the
    // current combo reaches the dialog as a normal key press.
    let _ = swap(|h| platform::unregister_hotkeys(h.tb));
}

/// Cancel the pending shortcut capture and restore the current hotkeys.
pub fn remap_capture_cancel() {
    REMAP_SLOT.store(255, Ordering::Relaxed);
    let _ = swap(|h| {
        let _ = platform::reregister_hotkeys(h.tb, &h.prefs);
    });
}

/// Called on WM_KEYDOWN while capturing; returns the combo pressed or None.
pub fn remap_capture_take(vk: u16) -> Option<config::Combo> {
    let slot = REMAP_SLOT.load(Ordering::Relaxed) as usize;
    if slot > 4 {
        return None;
    }
    let (ctrl, shift, alt, win) = unsafe {
        (
            (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0,
            (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0,
            (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0,
            (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0,
        )
    };
    Some(config::Combo { ctrl, shift, alt, win, key: config::Vk::from_code(vk) })
}

/// Shortcut slot order everywhere (dialog rows, settings, hotkey ids):
/// 0 = start recording, 1 = pause, 2 = stop, 3 = snapshot, 4 = snip.
fn combo_of(p: &Settings, i: usize) -> config::Combo {
    match i {
        0 => p.rec,
        1 => p.pause,
        2 => p.stop,
        3 => p.shot,
        _ => p.snip,
    }
}

fn set_combo(p: &mut Settings, i: usize, combo: config::Combo) {
    match i {
        0 => p.rec = combo,
        1 => p.pause = combo,
        2 => p.stop = combo,
        3 => p.shot = combo,
        _ => p.snip = combo,
    }
}

/// No two actions may share a shortcut: the global hotkey for the second one
/// would silently fail to register. Duplicated slots (which an older build
/// could leave behind) fall back to their own default, or to the first free
/// default when even that is taken. Returns true when something changed.
fn sanitize_combos(p: &mut Settings) -> bool {
    let d = Settings::default();
    let defaults = [d.rec, d.pause, d.stop, d.shot, d.snip];
    let mut used: Vec<config::Combo> = Vec::with_capacity(5);
    let mut changed = false;
    for i in 0..5 {
        let mut c = combo_of(p, i);
        if used.contains(&c) {
            let mut repl = None;
            if !used.contains(&defaults[i]) {
                repl = Some(defaults[i]);
            } else {
                for cand in defaults.iter() {
                    if !used.contains(cand) {
                        repl = Some(*cand);
                        break;
                    }
                }
            }
            if let Some(r) = repl {
                set_combo(p, i, r);
                c = r;
                changed = true;
            }
        }
        used.push(c);
    }
    changed
}

/// Apply a captured combo to shortcut slot `i` and save prefs. If another
/// action already uses that combo the two actions swap shortcuts, so every
/// action keeps a distinct, working global hotkey.
pub fn remap_apply(i: usize, combo: config::Combo) {
    let _ = swap(|h| {
        let old = combo_of(&h.prefs, i);
        if old != combo {
            let mut other = None;
            for j in 0..5 {
                if j != i && combo_of(&h.prefs, j) == combo {
                    other = Some(j);
                    break;
                }
            }
            set_combo(&mut h.prefs, i, combo);
            if let Some(j) = other {
                set_combo(&mut h.prefs, j, old);
            }
        }
        save_prefs(&h.prefs);
        // Rebind the global hotkeys right away so the new combo works
        // without restarting the app.
        let _ = platform::reregister_hotkeys(h.tb, &h.prefs);
        h.locale
    });
}

pub fn on_quit() {
    match phase() {
        Phase::Recording|Phase::Paused => { swap(|h|h.quit_after=true).unwrap(); on_stop(); }
        Phase::Saving => { swap(|h|h.quit_after=true).unwrap(); }
        Phase::Idle => unsafe{PostQuitMessage(0)},
    }
}

/// Encoder finished: leave Saving, toast the outcome, and quit if asked.
/// Guarded: if a NEW session already started (phase Recording) while this
/// one finalized, don't clobber its phase.
pub fn on_encoded(err: Option<String>) {
    if phase() != Phase::Saving {
        return; // a newer session owns the phase now
    }
    swap(|h| {
        set_phase(h, Phase::Idle);
        h.pending = None;
        let quit = h.quit_after;
        if quit {
            h.quit_after = false;
        }
        (err.is_none(), quit)
    });
    if let Some(e) = err {
        win::warn(&format!("{}\n{e}", strutil::t(locale(), S::ErrRec)));
    }
    if swap(|h| h.quit_after).unwrap_or(false) {
        unsafe { PostQuitMessage(0) };
    }
}

// ── Main loop ───────────────────────────────────────────────────────────

pub fn run(win: platform::WinCtx) {
    // Settings live in the registry (HKCU\Software\RSC). On the first run after
    // upgrading, import a legacy rsc.toml once and then drop the file.
    let mut prefs = match win::prefs_read() {
        Some(t) => config::Settings::parse(&t),
        None => {
            let p = config::Settings::load(&win::prefs_path());
            if win::prefs_write(&p.render()) {
                let _ = std::fs::remove_file(win::prefs_path());
            }
            p
        }
    };
    // Repair shortcut clashes left behind by older builds (two actions on
    // the same key made all but the first one stop working).
    if sanitize_combos(&mut prefs) {
        win::prefs_write(&prefs.render());
    }
    // The special note always starts empty: its text is a per-session caption
    // and must not be carried over into the next launch of the app.
    if !prefs.strip.is_empty() {
        prefs.strip.clear();
        win::prefs_write(&prefs.render());
    }
    // Fixed startup layout: the recording frame opens at 1144×733 in the
    // centre of the screen and the toolbar docks immediately below it.
    // Moving/resizing them still works for the rest of the session.
    prefs.frame = None;
    prefs.bar = None;
    let locale = match prefs.lang { Loc::En=>Locale::En, Loc::Zh=>Locale::Zh, Loc::Auto=>platform::system_locale() };
    let _lock = unsafe { windows::Win32::System::Threading::CreateMutexW(None,true,windows::core::w!("Local\\rsc-single")) };
    // Single-instance check omitted for simplicity
    let vp = match ui::frame::create(&prefs) { Ok(h)=>h, Err(e)=>{ win::warn(&format!("Cannot create viewport:\n{e}")); return; } };
    let tb = match ui::controls::create() { Ok(h)=>h, Err(e)=>{ win::warn(&format!("Cannot create toolbar:\n{e}")); return; } };
    let wda = platform::win::keep_out_of_capture(vp) & platform::win::keep_out_of_capture(tb);
    platform::register_hotkeys(tb,&prefs);
    let sound = prefs.sound;
    HOST.with(|c| *c.borrow_mut() = Some(Host{prefs,phase:Phase::Idle,vp,tb,sound,locale,shown:true,wda_ok:wda,quit_after:false,cam:None,pending:None,session:None,overlay_text:String::new(),text_mode:None}));
    shell::add(tb,false,locale);
    ui::controls::place(tb,vp);
    ui::repaint_all();
    let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    unsafe { while windows::Win32::UI::WindowsAndMessaging::GetMessageW(&mut msg,None,0,0).as_bool() {
        let _=windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&msg);
        windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
    }}
    shell::remove(tb);
    swap(|h| { let (x,y,w,hh)=ui::frame::grab_rect(h.vp); h.prefs.frame=Some((x,y,w,hh)); h.prefs.sound=h.sound;
        if let Some((cam,_))=h.cam.take() { cam.request_stop(); }
        save_prefs(&h.prefs);
    });
    ui::cam::close();
    platform::shutdown_gdiplus();
}
