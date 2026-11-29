//! Pulsar RTP — the video / audio packet format of a Pulsar stream, both directions.
//!
//! Wire-compatible with the released Pulsar apps:
//!
//! * host side ([`packetizer`], [`opus`]): the packets the desktop host's native path emits
//!   (`pulsar-desktop/crates/pulsar-capture/src/rtp.rs`, `src-tauri/src/host/handlers/opus_rtp.rs`);
//! * client side ([`depacketizer`], [`reorder`], [`rfi`], [`receiver`]): what the mobile client
//!   does with them (`pulsar-mobile/mobile/src/rtp.rs`, itself a port of the desktop renderer's
//!   `pulsar-render/src/stream/rtp.rs`).
//!
//! The code is adapted from those files (same project, GPL-3.0-or-later). It has no
//! dependencies: the few constants it shares with `pulsar-core` are mirrored here and pinned
//! against the core by the engines' tests.
//!
//! Video RTP in one paragraph: 12-byte header, V=2, no padding / extension / CSRC, payload
//! type 96 for every video codec, 90 kHz timestamp (the same for every packet of an access
//! unit), marker on the last packet of an access unit, sequence numbers +1 per packet, a
//! random non-zero SSRC per stream. H.264: RFC 6184 single NAL + FU-A. H.265: RFC 7798 single
//! NAL + FU (no DONL). No aggregation packets are sent (they are accepted). Parameter sets
//! travel in-band as their own packets in front of each keyframe.

pub mod annexb;
pub mod depacketizer;
pub mod opus;
pub mod packetizer;
pub mod receiver;
pub mod reorder;
pub mod rfi;
pub mod rtp;

#[cfg(test)]
mod ported_tests;

pub use annexb::{au_is_keyframe, AccessUnitSplitter, ParamCheck, ParamSets};
pub use depacketizer::Depacketizer;
pub use opus::{parse_audio, AudioPacket, OpusPacketizer, L16_FRAME_SAMPLES};
pub use packetizer::{SentFrame, VideoPacketizer};
pub use receiver::{AccessUnit, ReceiverEvent, VideoReceiver};
pub use reorder::ReorderBuffer;
pub use rfi::RfiGate;

/// Video codec of a stream. The wire names are `h264` / `h265` / `av1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
	H264,
	H265,
	/// AV1 (the aomedia RTP format). Output / input is a raw OBU temporal unit.
	Av1,
}

impl Codec {
	/// Parse a wire codec id (`h264` / `h265` / `hevc` / `av1`, any case).
	pub fn from_wire(id: &str) -> Option<Self> {
		match id.trim().to_ascii_lowercase().as_str() {
			"h264" | "avc" => Some(Self::H264),
			"h265" | "hevc" => Some(Self::H265),
			"av1" => Some(Self::Av1),
			_ => None,
		}
	}

	/// The wire codec id.
	pub fn wire(self) -> &'static str {
		match self {
			Self::H264 => "h264",
			Self::H265 => "h265",
			Self::Av1 => "av1",
		}
	}
}

/// RTP payload type of every Pulsar video stream (H.264, H.265 and AV1 alike). The desktop
/// host's media forwarder drops anything else (`host/handlers.rs`, the loopback intake check).
pub const VIDEO_PAYLOAD_TYPE: u8 = 96;
/// RTP payload type of the Opus audio stream.
pub const OPUS_PAYLOAD_TYPE: u8 = 97;
/// RTP payload type of uncompressed L16 audio (`AudioQuality::Raw`); only parsed here.
pub const L16_PAYLOAD_TYPE: u8 = 98;
/// Video RTP clock rate (Hz).
pub const VIDEO_CLOCK: u32 = 90_000;
/// Audio RTP clock rate (Hz) = the sample rate.
pub const AUDIO_CLOCK: u32 = 48_000;
/// Opus frame length the hosts send: 10 ms = 480 samples per channel.
pub const OPUS_FRAME_SAMPLES: u32 = 480;

/// Largest video RTP packet (header + payload) a host may emit. Mirrors
/// `pulsar_core::service::media::RTP_MAX_PACKET`: sized so its Reed-Solomon parity, sealed,
/// relay-framed, in UDP over IPv6 still fits a 1280-byte MTU.
pub const RTP_MAX_PACKET: usize = 1136;
/// RTP fixed header length (no CSRC, no extension).
pub const RTP_HEADER_LEN: usize = 12;

/// The UUID of the user-data-unregistered SEI that tags a host's reference-frame-invalidation
/// recovery frame. Mirrors `pulsar_core::service::media::RFI_RECOVERY_UUID`.
pub const RFI_RECOVERY_UUID: [u8; 16] = *b"PULSAR-RFI-RECOV";

/// Capture time (µs on any monotonic clock) → 90 kHz RTP timestamp, as the desktop host stamps
/// its frames (`elapsed_micros * 9 / 100`, wrapping).
pub fn micros_to_90k(micros: u64) -> u32 {
	(micros.wrapping_mul(9) / 100) as u32
}
