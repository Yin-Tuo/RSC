//! Pause-aware media clock.
//!
//! Every captured frame and audio packet is stamped from this clock, so
//! pausing simply removes wall time from the media timeline: video and
//! audio stay on one clock across pause/resume, and a slow encoder shows
//! up as dropped frames instead of time drift. Built on the platform
//! performance counter (QPC), converted to 100 ns units.

use std::sync::atomic::{AtomicI64, Ordering};

use crate::platform::win::{perf_counter, perf_freq};

/// Monotonic clock that can subtract paused spans. Media timestamps come
/// from here so sound and video stay on one timeline across pause/resume.
pub struct MediaClock {
    start: AtomicI64,
    paused_at: AtomicI64,
    paused_total: AtomicI64,
}

impl MediaClock {
    pub fn new() -> MediaClock {
        MediaClock {
            start: AtomicI64::new(0),
            paused_at: AtomicI64::new(0),
            paused_total: AtomicI64::new(0),
        }
    }

    /// Anchor the clock to now. Call once when a session starts.
    pub fn start_now(&self) {
        self.start.store(perf_counter(), Ordering::Release);
    }

    /// Begin a paused span: remember when pausing started.
    pub fn hold(&self) {
        self.paused_at.store(perf_counter(), Ordering::Release);
    }

    /// End a paused span: fold its length into the accumulated pause.
    pub fn release(&self) {
        let at = self.paused_at.swap(0, Ordering::AcqRel);
        if at != 0 {
            self.paused_total.fetch_add(perf_counter() - at, Ordering::AcqRel);
        }
    }

    /// 100 ns units since start, with paused time removed.
    pub fn elapsed_100ns(&self) -> i64 {
        let delta = perf_counter() - self.start.load(Ordering::Acquire)
            - self.paused_total.load(Ordering::Acquire);
        (delta as i128 * 10_000_000 / perf_freq() as i128) as i64
    }
}

impl Default for MediaClock {
    fn default() -> Self {
        MediaClock::new()
    }
}
