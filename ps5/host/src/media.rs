//! The engine's video and audio backends on the console's hardware capture (`ps5-avcap`).
//!
//! One capture session serves both: the video reader owns its life (it reopens the session when the console
//! takes it away, which happens whenever a title starts or ends or the output changes), the audio reader
//! and the encoder controls reach the current one through [`Shared`].

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use ps5_avcap::record::output_holds;
use ps5_avcap::{Capture, CaptureError, Codec as CapCodec, Size, VideoConfig};
use pulsar_host_engine::{
	AudioInfo, AudioReader, AudioSource, CodecCaps, EncoderControl, FrameInfo, FrameReader, RecoveryTag, SourceCaps, VideoParams, VideoSource, VideoStream,
};
use pulsar_rtp::Codec;

use crate::hevc_refs::{Pending, Verdict};

/// The longest run of lost frames the console's HEVC encoder can step over (its picture order count has 4 bits).
const RFI_MAX_FRAMES: u32 = 7;
/// How long a lost capture is reopened before the stream gives up.
const REOPEN_FOR: Duration = Duration::from_secs(20);
/// Game audio as the console encodes it: Opus, 48 kHz stereo, 10 ms.
const AUDIO_BPS: u32 = 128_000;
const AUDIO_SAMPLES: u32 = 480;

struct Shared {
	capture: RwLock<Option<Arc<Capture>>>,
	/// Counts the capture sessions: frame numbers of an older session mean nothing to the current encoder.
	epoch: AtomicU32,
	/// An invalidation the encoder accepted and whose first clean frame has not been read yet.
	pending_rfi: Mutex<Option<Pending>>,
	base: Instant,
	audio_failed: AtomicBool,
}

impl Shared {
	fn current(&self) -> Option<Arc<Capture>> {
		self.capture.read().unwrap().clone()
	}
}

/// The console's screen and game audio.
#[derive(Clone)]
pub struct Ps5Media {
	shared: Arc<Shared>,
}

impl Ps5Media {
	/// The capture running now and its session number (a new number = a new capture session), for the haptics
	/// reader (`haptics.rs`), which opens its channel on the same session.
	pub fn capture_now(&self) -> Option<(Arc<Capture>, u32)> {
		let cap = self.shared.current()?;
		Some((cap, self.shared.epoch.load(Ordering::SeqCst)))
	}

	pub fn new() -> Ps5Media {
		Ps5Media {
			shared: Arc::new(Shared {
				capture: RwLock::new(None),
				epoch: AtomicU32::new(0),
				pending_rfi: Mutex::new(None),
				base: Instant::now(),
				audio_failed: AtomicBool::new(false),
			}),
		}
	}
}

impl Default for Ps5Media {
	fn default() -> Self {
		Self::new()
	}
}

/// The largest size the output holds now that is not larger than `wanted`.
/// The output mode the last capture saw: the console's mode cannot be read before a capture opens.
static LAST_MODE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The output mode now, else the last one a capture saw, else 0 (unknown).
fn known_output_mode() -> u32 {
	match ps5_avcap::current_output_mode() {
		0 => LAST_MODE.load(Ordering::Relaxed),
		m => m,
	}
}

/// The size a capture opens at. An unknown output mode means 1080p: asking for the large resource while the output
/// cannot hold it (a 120 Hz screen) goes unanswered for seconds, and the stream starts that much later.
fn size_for(wanted: Size, output_mode: u32) -> Size {
	if output_mode != 0 && output_holds(output_mode, wanted) {
		wanted
	} else {
		wanted.min(Size::P1080)
	}
}

fn config_for(p: &VideoParams, output_mode: u32) -> VideoConfig {
	let wanted = if p.width == 0 || p.height == 0 { Size::P1080 } else { Size::fitting(p.width, p.height) };
	let average = p.kbps.clamp(500, 150_000) * 1000;
	let peak = p.max_kbps.max(p.kbps).clamp(1000, 150_000) * 1000;
	VideoConfig {
		codec: if p.codec == Codec::H265 { CapCodec::Hevc } else { CapCodec::H264 },
		size: size_for(wanted, output_mode),
		// 30 fps costs latency with a game in front; only when the client really asks for it.
		fps60: p.fps == 0 || p.fps > 45,
		average_bps: average.min(peak),
		peak_bps: peak,
		// HDR10 (HEVC Main 10, BT.2020, PQ) when the client asks for it: the encoder converts what the console
		// outputs, SDR or HDR (docs/spec/avcap2.md, "HDR"). H.264 has no 10-bit mode on the console.
		ten_bit: p.hdr && p.codec == Codec::H265,
	}
}

/// Opens the capture; when the output cannot hold the size after all (a 120 Hz title came up), at 1080p.
fn open_capture(mut cfg: VideoConfig) -> Result<Capture, CaptureError> {
	// The session before may still be closing: the audio reader holds the capture for up to one read (100 ms),
	// and a stream that restarts (a client's new request) asks for it at once. Wait for it, a second at most.
	let mut first = Capture::open(&cfg);
	for _ in 0..25 {
		if !matches!(first, Err(CaptureError::Busy)) {
			break;
		}
		std::thread::sleep(Duration::from_millis(40));
		first = Capture::open(&cfg);
	}
	match first {
		Err(CaptureError::Size) if cfg.size > Size::P1080 => {
			log!("capture: the output does not hold {:?} now, opening at 1080p", cfg.size);
			cfg.size = Size::P1080;
			Capture::open(&cfg)
		}
		other => other,
	}
}

impl VideoSource for Ps5Media {
	fn caps(&self) -> SourceCaps {
		// What the output holds now; a stream asked for more is opened at what it holds then.
		let mode = known_output_mode();
		let (w, h) = size_for(Size::P2160, mode).max(size_for(Size::P1440, mode)).dimensions();
		let codec = |codec, rfi| CodecCaps { codec, max_width: w, max_height: h, fps: vec![60, 30], rfi, rfi_max_frames: if rfi { RFI_MAX_FRAMES } else { 0 }, hdr: codec == Codec::H265 };
		SourceCaps { codecs: vec![codec(Codec::H265, true), codec(Codec::H264, false)], encoder_label: "PS5 hardware encoder".into(), display_name: "PS5".into() }
	}

	fn open(&self, p: &VideoParams) -> Result<VideoStream, String> {
		// One capture per console: a stream that is still open goes first.
		*self.shared.capture.write().unwrap() = None;
		let cfg = config_for(p, known_output_mode());
		let cap = open_capture(cfg).map_err(|e| e.to_string())?;
		if cap.output_mode() != 0 {
			LAST_MODE.store(cap.output_mode(), Ordering::Relaxed);
		}
		let cfg = *cap.config();
		let report = cap.report();
		log!(
			"capture: {:?} {:?} {} fps, {}/{} kbit/s, output mode {:#x}, frames ready after {:.1} ms ({} open{}, {:.0} ms)",
			cfg.codec,
			cfg.size,
			if cfg.fps60 { 60 } else { 30 },
			cfg.average_bps / 1000,
			cfg.peak_bps / 1000,
			cap.output_mode(),
			report.ready_age_ms,
			report.attempts,
			if report.attempts == 1 { "" } else { "s" },
			report.took_ms
		);
		let cap = Arc::new(cap);
		*self.shared.pending_rfi.lock().unwrap() = None;
		let epoch = self.shared.epoch.fetch_add(1, Ordering::SeqCst) + 1;
		*self.shared.capture.write().unwrap() = Some(cap.clone());
		let (width, height) = cfg.size.dimensions();
		let actual = VideoParams { width, height, fps: if cfg.fps60 { 60 } else { 30 }, kbps: cfg.average_bps / 1000, max_kbps: cfg.peak_bps / 1000, hdr: cfg.ten_bit, ..p.clone() };
		Ok(VideoStream {
			actual,
			reader: Box::new(Reader { shared: self.shared.clone(), cfg, capture: Some(cap), epoch, lost_at: None, next_try: Instant::now(), stats: Stats::default(), snap_wanted: false }),
			control: Arc::new(Control { shared: self.shared.clone() }),
			// The reader marks the recovery frame itself, from the frame's slice header.
			recovery_tag: RecoveryTag::Backend,
		})
	}
}

struct Reader {
	shared: Arc<Shared>,
	cfg: VideoConfig,
	capture: Option<Arc<Capture>>,
	epoch: u32,
	/// When the console took the capture away.
	lost_at: Option<Instant>,
	next_try: Instant,
	stats: Stats,
	snap_wanted: bool,
}

/// What the capture did since the last log line (one per ten seconds of frames).
#[derive(Default)]
struct Stats {
	frames: u32,
	keyframes: u32,
	bytes: u64,
	ready_us_sum: u64,
	ready_us_max: u32,
	/// Largest time between two frames becoming available to this thread, µs.
	gap_us_max: u32,
	last_frame: Option<Instant>,
	missed: u32,
	last_counter: u32,
}

impl Stats {
	fn frame(&mut self, f: &ps5_avcap::Frame, bytes: usize) {
		let now = Instant::now();
		if let Some(last) = self.last_frame {
			self.gap_us_max = self.gap_us_max.max(now.duration_since(last).as_micros() as u32);
		}
		self.last_frame = Some(now);
		if self.last_counter != 0 && f.counter > self.last_counter + 1 {
			self.missed += f.counter - self.last_counter - 1;
		}
		self.last_counter = f.counter;
		self.frames += 1;
		self.keyframes += f.keyframe as u32;
		self.bytes += bytes as u64;
		self.ready_us_sum += f.ready_age_us as u64;
		self.ready_us_max = self.ready_us_max.max(f.ready_age_us);
		if self.frames >= 600 {
			log!(
				"capture: {} frames, {} keyframes, {:.1} Mbit/s, ready after {:.1} ms avg / {:.1} max, longest gap {:.1} ms, {} never read",
				self.frames,
				self.keyframes,
				self.bytes as f64 * 8.0 / (self.frames as f64 / 59.94) / 1e6,
				self.ready_us_sum as f64 / self.frames as f64 / 1000.0,
				self.ready_us_max as f64 / 1000.0,
				self.gap_us_max as f64 / 1000.0,
				self.missed
			);
			let (last_frame, last_counter) = (self.last_frame, self.last_counter);
			*self = Stats { last_frame, last_counter, ..Stats::default() };
		}
	}
}

impl Reader {
	fn lose(&mut self, why: &str) {
		log!("capture: lost ({why}), reopening");
		*self.shared.capture.write().unwrap() = None;
		*self.shared.pending_rfi.lock().unwrap() = None;
		self.capture = None;
		self.lost_at = Some(Instant::now());
		self.next_try = Instant::now() + Duration::from_millis(250);
	}

	/// One reopen attempt at most per call; the engine's loop keeps calling.
	fn reopen(&mut self) -> Result<(), String> {
		let lost_at = self.lost_at.unwrap_or_else(Instant::now);
		if Instant::now() < self.next_try {
			std::thread::sleep(Duration::from_millis(20));
			return Ok(());
		}
		let mut cfg = self.cfg;
		cfg.size = size_for(cfg.size, known_output_mode());
		match open_capture(cfg) {
			Ok(cap) => {
				let report = cap.report();
				log!("capture: back after {:.1} s at {:?}, frames ready after {:.1} ms", lost_at.elapsed().as_secs_f64(), cap.config().size, report.ready_age_ms);
				let cap = Arc::new(cap);
				self.epoch = self.shared.epoch.fetch_add(1, Ordering::SeqCst) + 1;
				*self.shared.capture.write().unwrap() = Some(cap.clone());
				self.capture = Some(cap);
				self.lost_at = None;
				self.stats = Stats::default();
				Ok(())
			}
			Err(e) if lost_at.elapsed() > REOPEN_FOR => Err(format!("the capture did not come back: {e}")),
			Err(_) => {
				self.next_try = Instant::now() + Duration::from_millis(250);
				Ok(())
			}
		}
	}
}

/// Diagnostics: `touch /data/pulsar-ps5/snap.req` and the next keyframe is written to `snap.h265` / `snap.h264`
/// (one decodable picture of what is being streamed).
const SNAP_REQUEST: &str = "/data/pulsar-ps5/snap.req";

impl Reader {
	fn snapshot(&mut self, cap: &Capture, f: &ps5_avcap::Frame, unit: &[u8]) {
		if self.snap_wanted {
			if f.keyframe {
				self.snap_wanted = false;
				let ext = if self.cfg.codec == CapCodec::Hevc { "h265" } else { "h264" };
				let _ = std::fs::write(format!("/data/pulsar-ps5/snap.{ext}"), unit);
				log!("snapshot written ({} B)", unit.len());
			}
		} else if f.counter % 30 == 0 && std::fs::remove_file(SNAP_REQUEST).is_ok() {
			self.snap_wanted = true;
			cap.request_keyframe();
		}
	}
}

impl FrameReader for Reader {
	fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<FrameInfo>, String> {
		let Some(cap) = self.capture.clone() else {
			self.reopen()?;
			return Ok(None);
		};
		match cap.read(out, Duration::from_millis(100)) {
			Ok(Some(f)) => {
				self.stats.frame(&f, out.len());
				self.snapshot(&cap, &f, out);
				let mut recovery = false;
				let mut pending = self.shared.pending_rfi.lock().unwrap();
				if let Some(p) = pending.as_mut() {
					match p.frame(f.counter, out, f.keyframe) {
						Verdict::NotYet => {}
						Verdict::Recovered => {
							recovery = !f.keyframe;
							*pending = None;
						}
						Verdict::GaveUp => *pending = None,
					}
				}
				Ok(Some(FrameInfo {
					frame_no: ((self.epoch as u64) << 32) | f.counter as u64,
					capture_micros: f.capture_instant().saturating_duration_since(self.shared.base).as_micros() as u64,
					keyframe: f.keyframe,
					recovery,
					// From the vsync the picture belongs to until the console made it readable: its capture and its
					// encoder together (the console does not tell them apart).
					encode_micros: f.ready_age_us,
				}))
			}
			Ok(None) => Ok(None),
			Err(e) => {
				drop(cap);
				self.lose(&e.to_string());
				Ok(None)
			}
		}
	}
}

impl Drop for Reader {
	fn drop(&mut self) {
		// The stream ended: release the console's capture (the last reference goes with `self.capture`).
		*self.shared.capture.write().unwrap() = None;
		*self.shared.pending_rfi.lock().unwrap() = None;
	}
}

struct Control {
	shared: Arc<Shared>,
}

impl EncoderControl for Control {
	fn set_bitrate_kbps(&self, kbps: u32) -> bool {
		self.shared.current().map(|c| c.set_bitrate(kbps.saturating_mul(1000))).unwrap_or(false)
	}

	fn request_keyframe(&self) {
		if let Some(c) = self.shared.current() {
			c.request_keyframe();
		}
	}

	fn invalidate_from(&self, first_lost_frame_no: u64) -> bool {
		let Some(c) = self.shared.current() else { return false };
		// A frame of an earlier capture session: this encoder never made it.
		if (first_lost_frame_no >> 32) as u32 != self.shared.epoch.load(Ordering::SeqCst) {
			return false;
		}
		let counter = first_lost_frame_no as u32;
		let mut pending = self.shared.pending_rfi.lock().unwrap();
		// An older loss still waiting covers this one.
		if let Some(p) = pending.as_ref() {
			if p.first_lost <= counter {
				return true;
			}
		}
		if !c.invalidate_from(counter) {
			return false;
		}
		*pending = Some(Pending::new(counter));
		true
	}
}

impl AudioSource for Ps5Media {
	fn open(&self) -> Result<Box<dyn AudioReader>, String> {
		self.shared.audio_failed.store(false, Ordering::SeqCst);
		Ok(Box::new(Audio { shared: self.shared.clone(), started_for: 0, raw: None }))
	}

	fn has_raw(&self) -> bool {
		true
	}

	fn open_raw(&self) -> Result<Box<dyn AudioReader>, String> {
		self.shared.audio_failed.store(false, Ordering::SeqCst);
		Ok(Box::new(Audio { shared: self.shared.clone(), started_for: 0, raw: Some(RawSplit::default()) }))
	}
}

/// L16 for the engine out of the console's PCM: 5 ms packets of big-endian s16 stereo.
struct RawSplit {
	/// Keeps the console's mix under full scale before the s16 packing clips it.
	limiter: pulsar_client_engine::pulsar_core::audio::Limiter,
	/// Converted samples (bytes, big-endian) not handed out yet.
	pending: std::collections::VecDeque<u8>,
	pcm: Vec<u8>,
	logged: bool,
}

/// One L16 packet: 240 frames of stereo s16.
const L16_BYTES: usize = 240 * 4;

impl Default for RawSplit {
	fn default() -> Self {
		Self {
			limiter: pulsar_client_engine::pulsar_core::audio::Limiter::new(2, 48_000),
			pending: Default::default(),
			pcm: Vec::new(),
			logged: false,
		}
	}
}

impl RawSplit {
	/// Takes one console packet: f32le stereo at 48 kHz. Measured on 13.60: packets of 8192 bytes (1024 frames,
	/// 21.3 ms) at the byte rate of 48 kHz f32 stereo (384 KB/s); read as s16 the sound ran twice as fast.
	fn push(&mut self, pcm: &[u8]) {
		let float = true;
		if !self.logged {
			self.logged = true;
			log!("audio: uncompressed packets of {} bytes, read as {}", pcm.len(), if float { "f32" } else { "s16" });
		}
		if float {
			let mut f: Vec<f32> = pcm.chunks_exact(4).map(|s| f32::from_le_bytes([s[0], s[1], s[2], s[3]])).collect();
			self.limiter.process(&mut f);
			for v in f {
				let i = (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
				self.pending.extend(i.to_be_bytes());
			}
		} else {
			for s in pcm.chunks_exact(2) {
				self.pending.extend([s[1], s[0]]);
			}
		}
	}

	fn pop(&mut self, out: &mut Vec<u8>) -> bool {
		if self.pending.len() < L16_BYTES {
			return false;
		}
		out.clear();
		out.extend(self.pending.drain(..L16_BYTES));
		true
	}
}

/// Game audio rides on the video session: it exists while a stream runs.
struct Audio {
	shared: Arc<Shared>,
	/// The capture session (epoch) the audio channel was started on.
	started_for: u32,
	/// Uncompressed (L16) instead of Opus.
	raw: Option<RawSplit>,
}

impl AudioReader for Audio {
	fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<AudioInfo>, String> {
		if let Some(raw) = self.raw.as_mut() {
			if raw.pop(out) {
				return Ok(Some(AudioInfo { samples: 240 }));
			}
		}
		let Some(cap) = self.shared.current() else {
			std::thread::sleep(Duration::from_millis(20));
			return Ok(None);
		};
		let epoch = self.shared.epoch.load(Ordering::SeqCst);
		if self.started_for != epoch {
			let started = if self.raw.is_some() { cap.start_audio_pcm() } else { cap.start_audio(AUDIO_BPS) };
			if let Err(e) = started {
				if !self.shared.audio_failed.swap(true, Ordering::SeqCst) {
					log!("audio: {e}");
				}
				std::thread::sleep(Duration::from_millis(200));
				return Ok(None);
			}
			self.started_for = epoch;
		}
		if let Some(raw) = self.raw.as_mut() {
			return match cap.read_audio(&mut raw.pcm, Duration::from_millis(100)) {
				Ok(true) => {
					let pcm = std::mem::take(&mut raw.pcm);
					raw.push(&pcm);
					raw.pcm = pcm;
					Ok(raw.pop(out).then_some(AudioInfo { samples: 240 }))
				}
				Ok(false) => Ok(None),
				Err(_) => {
					std::thread::sleep(Duration::from_millis(20));
					Ok(None)
				}
			};
		}
		match cap.read_audio(out, Duration::from_millis(100)) {
			Ok(true) => Ok(Some(AudioInfo { samples: AUDIO_SAMPLES })),
			Ok(false) => Ok(None),
			// The video reader notices the same loss and reopens; audio starts again on the new session.
			Err(_) => {
				std::thread::sleep(Duration::from_millis(20));
				Ok(None)
			}
		}
	}
}
