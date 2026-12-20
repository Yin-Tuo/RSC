//! Media pipeline: capture, encoding, audio, and camera.
//!
//! The media layer owns everything OS-specific about producing a recording:
//! screen capture with overlays (capture.rs), MP4 muxing/encoding through
//! Media Foundation (encode.rs), WASAPI audio capture (audio.rs), and the
//! webcam feed (camera.rs). A pause-aware media clock (clock.rs) stamps
//! every sample so video and audio share one timeline across pauses.
//!
//! Threading model: a session spawns a capture thread, an optional audio
//! thread, and an encoder thread, wired with channels. Capture threads
//! stamp samples with the shared clock; the encoder consumes them until
//! `EncSlot::Done` and finalizes the file exactly once.

pub mod clock;
pub mod capture;
pub mod encode;
pub mod audio;
pub mod camera;
pub mod gif;

pub use capture::{Ctx, EncSlot};
