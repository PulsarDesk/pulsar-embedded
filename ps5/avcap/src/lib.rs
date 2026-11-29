//! PS5 hardware capture through the console's Avcap2 service: the composited screen as H.264 / HEVC from
//! the hardware encoder, and the game-audio mix as Opus.
//!
//! Interface notes: `docs/spec/avcap2.md`; measured behaviour: `docs/agents/latency-fps.md`. The record
//! builder ([`record`]) and the open timing ([`timing`]) are plain code, tested on any system; [`Capture`]
//! exists on the console only.

pub mod record;
pub mod timing;

#[cfg(target_os = "freebsd")]
mod capture;

#[cfg(target_os = "freebsd")]
pub use capture::{current_output_mode, firmware, set_logger, set_start_research, supported, tsc_hz, tsc_now, Capture, CaptureError, Frame, OpenReport};
pub use record::{out_mode, Codec, Size, VideoConfig};
