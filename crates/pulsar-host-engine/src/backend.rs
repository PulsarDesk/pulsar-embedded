//! The backends a platform supplies: a video source (capture + hardware encoder), an optional
//! audio source (ready-made Opus), and an input sink (virtual controller / keyboard / mouse).
//!
//! The engine owns everything else. Threading: `FrameReader` / `AudioReader` are each used by
//! one dedicated OS thread of the engine (never a tokio worker), `EncoderControl` is called
//! from tokio tasks while the reader blocks, `InputSink` is called under a lock from the
//! session's task.

use std::sync::Arc;

pub use pulsar_core::service::InputEvent;
use pulsar_core::service::DataMsg;
pub use pulsar_rtp::Codec;

/// One per host: describes and opens the capture + encode pipeline.
pub trait VideoSource: Send + Sync {
	/// What this host can encode. Asked for every caps query and stream request; keep it cheap.
	fn caps(&self) -> SourceCaps;

	/// Open the capture with these parameters. It may grant another size or frame rate than
	/// asked (`VideoStream::actual` says what); it must honour `codec` or fail. May block
	/// (the engine calls it off the async runtime). At most one stream is open at a time: the
	/// engine drops the previous `FrameReader` first.
	fn open(&self, p: &VideoParams) -> Result<VideoStream, String>;
}

/// What a [`VideoSource`] can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceCaps {
	/// Best codec first. Never empty.
	pub codecs: Vec<CodecCaps>,
	/// Label of the encoder for the client's stats panel (`"ps5"`). Do not use `"software"`
	/// for a hardware encoder: the desktop client caps its frame rate at 60 for it.
	pub encoder_label: String,
	/// Name of the display in the client's monitor list.
	pub display_name: String,
}

/// One codec of a [`VideoSource`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodecCaps {
	pub codec: Codec,
	/// Largest picture the encoder takes for this codec.
	pub max_width: u32,
	pub max_height: u32,
	/// Frame-rate choices, highest first, as integers (59.94 is written 60). Never empty.
	pub fps: Vec<u32>,
	/// [`EncoderControl::invalidate_from`] can work for this codec (given `VideoParams::rfi`).
	pub rfi: bool,
	/// Longest run of frames — from the first lost one to the newest encoded one — that an
	/// invalidation can still heal. The PS5's HEVC encoder: 7. Ignored when `rfi` is false.
	pub rfi_max_frames: u32,
	/// Real 10-bit HDR output is possible for this codec.
	pub hdr: bool,
}

/// Parameters of one capture + encode run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoParams {
	pub codec: Codec,
	pub width: u32,
	pub height: u32,
	/// Nominal frame rate (60 for 59.94).
	pub fps: u32,
	/// Average bitrate to start with (kbit/s).
	pub kbps: u32,
	/// The highest bitrate this run may be asked for later (kbit/s): open the encoder with
	/// this as its peak. (The PS5 encoder dies when raised above the peak it was opened
	/// with.) The engine never passes more to [`EncoderControl::set_bitrate_kbps`].
	pub max_kbps: u32,
	/// The client will report losses for reference-frame invalidation: keep a deep reference
	/// buffer (the PS5: the `full` record variant).
	pub rfi: bool,
	/// The client asked for HDR10 and can show it.
	pub hdr: bool,
}

/// An open capture.
pub struct VideoStream {
	/// What was really opened (size, fps, bitrate, peak, whether RFI is on).
	pub actual: VideoParams,
	pub reader: Box<dyn FrameReader>,
	pub control: Arc<dyn EncoderControl>,
	/// Which frame the engine tags as the recovery frame after an accepted
	/// [`EncoderControl::invalidate_from`].
	pub recovery_tag: RecoveryTag,
}

/// How the recovery frame of a reference-frame invalidation is found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryTag {
	/// The engine tags the frame it reads `after_frames` frames after the accepted call
	/// (0 = the very next frame read). For an encoder that applies the invalidation to the
	/// next frame it encodes, with `after_frames` frames already encoded and waiting to be
	/// read.
	Engine { after_frames: u32 },
	/// The backend marks the frame itself ([`FrameInfo::recovery`]).
	Backend,
}

/// Reads encoded frames. Used by the engine's read thread only; dropping it closes the capture.
pub trait FrameReader: Send {
	/// The next encoded frame as one Annex-B access unit, written into `out` (cleared by the
	/// engine before the call). Blocks up to ~100 ms; `Ok(None)` = no frame yet (lets the
	/// loop see its stop flag). `Err` ends the stream (the client is told).
	///
	/// Parameter sets may be missing in front of later keyframes: the engine caches the
	/// first ones and inserts them.
	fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<FrameInfo>, String>;
}

/// What the reader knows about the frame it just returned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameInfo {
	/// The encoder's frame counter — the value [`EncoderControl::invalidate_from`] takes.
	/// Must increase from frame to frame.
	pub frame_no: u64,
	/// Host monotonic clock at CAPTURE (µs, any epoch): becomes the RTP timestamp, which the
	/// client's delay estimator compares with arrival times. Not the read time.
	pub capture_micros: u64,
	/// An IDR / IRAP frame.
	pub keyframe: bool,
	/// With [`RecoveryTag::Backend`]: this is the first frame encoded after an accepted
	/// `invalidate_from` (predicted only from frames older than the invalidated ones).
	pub recovery: bool,
	/// How long the frame took from its capture until the encoder had it ready (µs), when the
	/// backend can tell; 0 = unknown. The engine averages it into the client's stats panel
	/// ("… ms encode", as the desktop host reports its encoder).
	pub encode_micros: u32,
}

/// Live control of the open encoder. Callable from any thread while the reader blocks.
pub trait EncoderControl: Send + Sync {
	/// Change the average bitrate (never above `VideoParams::max_kbps`). `false` = refused.
	fn set_bitrate_kbps(&self, kbps: u32) -> bool;
	/// Make one of the next frames a keyframe. The engine coalesces requests: it calls this
	/// once and waits for the keyframe (or 500 ms) before it calls again.
	fn request_keyframe(&self);
	/// The frame `first_lost_frame_no` and everything encoded after it did not reach the
	/// client: predict the next frame from an older one. `false` = not possible (then nothing
	/// happens; the client asks for a keyframe itself if its repair fails).
	fn invalidate_from(&self, first_lost_frame_no: u64) -> bool;
}

/// One per host: the audio that goes with the picture.
pub trait AudioSource: Send + Sync {
	/// Open the Opus stream: every `read` returns one Opus packet.
	fn open(&self) -> Result<Box<dyn AudioReader>, String>;

	/// Whether [`open_raw`](Self::open_raw) works. The host then advertises `audio_raw`, and a
	/// client that asks for `AudioQuality::Raw` (one without an Opus decoder, or on a fast
	/// path) gets uncompressed audio. Default: no.
	fn has_raw(&self) -> bool {
		false
	}

	/// Open the uncompressed stream: every `read` returns one L16 packet — 5 ms of 48 kHz
	/// stereo as big-endian signed 16-bit samples, left then right (960 bytes), with
	/// `AudioInfo::samples` = 240. Only called when [`has_raw`](Self::has_raw) says yes.
	fn open_raw(&self) -> Result<Box<dyn AudioReader>, String> {
		Err("this audio source has no uncompressed stream".into())
	}
}

/// Reads encoded audio. Used by the engine's audio thread only; dropping it closes the capture.
pub trait AudioReader: Send {
	/// The next ready-made packet (one Opus packet, 48 kHz stereo; or one L16 packet from a
	/// reader opened with `open_raw`), written into `out` (cleared by the engine). Blocks up
	/// to ~100 ms; `Ok(None)` = none yet. `Err` ends the audio.
	fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<AudioInfo>, String>;
}

/// What the reader knows about the packet it just returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioInfo {
	/// Samples per channel in the packet: 480 for the 10 ms Opus packets every Pulsar client
	/// expects, 240 for a 5 ms L16 packet.
	pub samples: u32,
}

impl Default for AudioInfo {
	fn default() -> Self {
		Self { samples: pulsar_rtp::OPUS_FRAME_SAMPLES }
	}
}

/// Where the streaming client's input goes. One per host; the engine serialises the calls.
pub trait InputSink: Send {
	/// One event from the client that owns the stream. See `docs/spec/session-protocol.md`
	/// section 12 for the units. Clients repeat pad state about once a second; there is no
	/// staleness timer — hold the last state.
	fn handle(&mut self, ev: &InputEvent);
	/// The next pending feedback for the client (rumble, DualSense output), if any. Polled
	/// every few milliseconds while a client owns the stream.
	fn feedback(&mut self) -> Option<Feedback>;
	/// The client is gone (or was replaced): release every key and button, neutralise or
	/// remove the pads.
	fn release_all(&mut self);

	/// Whether this sink takes input from more than one client at once ([`handle_from`](Self::handle_from)
	/// with players other than the stream's owner): sessions that watch a shared stream
	/// (`BusyPolicy::Share`) then play too, each on devices of its own. Default: no — only the
	/// owner's input arrives, as [`handle`](Self::handle).
	fn players(&self) -> bool {
		false
	}

	/// One event from player `player` (0..[`MAX_PLAYERS`]): the number the engine gave the session
	/// when it first sent input. Only the stream's owner unless [`players`](Self::players).
	fn handle_from(&mut self, player: u8, ev: &InputEvent) {
		let _ = player;
		self.handle(ev);
	}

	/// The next pending feedback for player `player`'s client.
	fn feedback_for(&mut self, player: u8) -> Option<Feedback> {
		let _ = player;
		self.feedback()
	}

	/// Player `player`'s client is gone: release its keys and buttons, remove its devices.
	fn release_player(&mut self, player: u8) {
		let _ = player;
		self.release_all();
	}
}

/// How many clients can play at once on a sink that takes [`InputSink::players`].
pub const MAX_PLAYERS: usize = 4;

/// Host → client feedback an [`InputSink`] produces.
#[derive(Clone, Debug, PartialEq)]
pub enum Feedback {
	/// A game's rumble command for the pad at `slot`: heavy / light motor, 0–255; `0, 0` stops.
	Rumble { slot: u8, large: u8, small: u8 },
	/// DualSense output state (the 63 bytes after USB report id 0x02) for the pad at `slot`.
	/// Send it on change and about every 500 ms (the transport is lossy).
	Ds5Output { slot: u8, report: Vec<u8> },
	/// No virtual pad could be created for `slot` (`reason`: a short token, e.g. `unavailable`).
	PadUnavailable { slot: u8, reason: String },
	/// Keyboard / mouse input cannot be injected (`reason`: a short token).
	InputUnavailable { reason: String },
	/// Any other side-channel message, sent as is.
	Data(DataMsg),
	/// A whole media-over-session payload, tag included, sent as is on the session (e.g. `TAG_DS5`
	/// `Ds5Media::Slot`: a DualSense's haptics). Lossy and unordered like the rest of the media.
	Media(Vec<u8>),
}

impl Feedback {
	/// The side-channel message for this feedback; `Err` hands back a [`Feedback::Media`] payload,
	/// which goes on the session as media instead.
	pub(crate) fn into_data(self) -> Result<DataMsg, Vec<u8>> {
		Ok(match self {
			Feedback::Rumble { slot, large, small } => DataMsg::Rumble { slot, large, small },
			Feedback::Ds5Output { slot, report } => DataMsg::Ds5Output { slot, report },
			Feedback::PadUnavailable { slot, reason } => DataMsg::PadUnavailable { slot, reason },
			Feedback::InputUnavailable { reason } => DataMsg::InputUnavailable { reason },
			Feedback::Data(m) => m,
			Feedback::Media(p) => return Err(p),
		})
	}
}

/// An [`InputSink`] that drops everything (a host without input).
pub struct NoInput;

impl InputSink for NoInput {
	fn handle(&mut self, _ev: &InputEvent) {}
	fn feedback(&mut self) -> Option<Feedback> {
		None
	}
	fn release_all(&mut self) {}
}

/// Everything a platform hands to the engine.
pub struct Backends {
	pub video: Arc<dyn VideoSource>,
	/// `None` = a host without audio.
	pub audio: Option<Arc<dyn AudioSource>>,
	pub input: Box<dyn InputSink>,
	/// Input feature strings the sink really implements, advertised to clients on top of the
	/// engine's own list: `"mouse_x"` (side buttons), `"ds5"` (`InputEvent::Ds5Input` + DualSense
	/// output), `"touch"`, `"pen"`, `"pinch"`, `"gesture"`. Clients send those events only to a
	/// host that lists them.
	pub input_features: Vec<String>,
}

impl Backends {
	/// Video only: no audio, input dropped.
	pub fn video_only(video: Arc<dyn VideoSource>) -> Self {
		Self { video, audio: None, input: Box::new(NoInput), input_features: Vec::new() }
	}
}
