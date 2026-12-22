//! Pulsar host engine — a portable, headless Pulsar host.
//!
//! "Engine + backends = a host": the engine owns the `pulsar_core::Node` (relay registration
//! with a persisted identity, LAN beacon), authenticates and serves sessions with pulsar-core's
//! serve loop, answers capability queries, turns stream requests into a running capture, and
//! ships what the capture produces — RTP packetization, Reed-Solomon / XOR parity sized by
//! pulsar-core's policy, pacing, a retransmit ring for NACKs, keyframe and
//! reference-frame-invalidation requests, bitrate steps, Opus audio — and forwards the
//! client's input. The platform supplies three traits ([`VideoSource`], [`AudioSource`],
//! [`InputSink`]).
//!
//! It interoperates with the released Pulsar desktop and mobile clients; the wire rules it
//! follows are written down in `docs/spec/session-protocol.md`.
//!
//! ```no_run
//! # async fn demo(video: std::sync::Arc<dyn pulsar_host_engine::VideoSource>) {
//! use pulsar_host_engine::{Backends, Host, HostConfig, HostEvent, HostExtras};
//! let config = HostConfig::load("/data/pulsar");
//! let events = std::sync::Arc::new(|ev: HostEvent| println!("{ev:?}"));
//! let host = Host::start(config, Backends::video_only(video), events, HostExtras::default()).await.unwrap();
//! println!("ID: {:?}", host.wait_registered(std::time::Duration::from_secs(5)).await);
//! # }
//! ```
//!
//! Nothing here is platform specific: no C library, no OS API beyond what pulsar-core uses.

mod auth;
mod backend;
mod config;
pub mod copies;
pub mod files;
mod host;
pub mod journal;
pub mod pairing;
mod session;
mod store;
mod stream;
mod throttle;
mod twofa;

pub use backend::{
	AudioInfo, AudioReader, AudioSource, Backends, Codec, CodecCaps, EncoderControl, Feedback, FrameInfo, FrameReader,
	InputEvent, InputSink, NoInput, RecoveryTag, SourceCaps, VideoParams, VideoSource, VideoStream, MAX_PLAYERS,
};
pub use config::{
	Approval, ApprovalRequest, Approver, AuthVia, BusyPolicy, EventSink, HostConfig, HostEvent, HostOptions, PeerInfo, StreamInfo,
};
pub use copies::{volume_of, Copies, Place, Trouble, Volume};
pub use files::FsRoots;
pub use throttle::Source;
pub use host::{resolve_relay, run, GameLibrary, Host, HostError, HostExtras, WakeInfoFn};
pub use stream::{DropFilter, StreamCounters};

/// Re-exported so a backend needs no direct dependency for the types in its signatures.
pub use pulsar_core;
pub use pulsar_rtp;

#[cfg(test)]
mod pins {
	//! `pulsar-rtp` mirrors a few of pulsar-core's constants (it has no core dependency).
	#[test]
	fn rtp_constants_match_the_core() {
		use pulsar_core::service::media;
		assert_eq!(pulsar_rtp::RTP_MAX_PACKET, media::RTP_MAX_PACKET);
		assert_eq!(pulsar_rtp::RFI_RECOVERY_UUID, media::RFI_RECOVERY_UUID);
		assert_eq!(pulsar_rtp::OPUS_PAYLOAD_TYPE, pulsar_core::audio::OPUS_PAYLOAD_TYPE);
		assert_eq!(pulsar_rtp::L16_PAYLOAD_TYPE, pulsar_core::audio::L16_PAYLOAD_TYPE);
		assert_eq!(pulsar_rtp::AUDIO_CLOCK, pulsar_core::audio::SAMPLE_RATE);
		assert_eq!(pulsar_rtp::reorder::MAX_DELAY_CAP_MS, pulsar_core::adapt::repair::RENDERER_WAIT_MAX_MS);
	}
}
