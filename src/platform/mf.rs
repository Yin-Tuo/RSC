//! Media Foundation constants shared with the encoder. The actual sink
//! writer plumbing lives in `media/encode.rs`; this module only carries the
//! version stamp and the interlace-mode constants both sides agree on.

/// MF_VERSION from mfapi.h on Windows 7+: (MF_SDK_VERSION << 16) |
/// MF_API_VERSION. Passed to MFCreateFactory / MFStartup.
pub const MF_VERSION: u32 = 0x0002_0070;

/// MFVideoInterlace_Progressive from mfobjects.h: progressive frames.
pub const MFVIDEO_INTERLACE_PROGRESSIVE: u32 = 2;

/// Pack a (hi, lo) version pair the way the MF headers do.
pub const fn packed(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}
