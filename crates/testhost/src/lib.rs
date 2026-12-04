//! Backends for a fake Pulsar host: a video source that loops an Annex-B elementary stream
//! from memory at a given frame rate, a silent Opus audio source, and an input sink that
//! records what it gets. Used by the `testhost` binary and by the engines' integration tests.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pulsar_host_engine::{
	AudioInfo, AudioReader, AudioSource, Codec, CodecCaps, EncoderControl, Feedback, FrameInfo, FrameReader, InputEvent,
	InputSink, RecoveryTag, SourceCaps, VideoParams, VideoSource, VideoStream,
};
use pulsar_rtp::annexb::{self, AccessUnitSplitter};

/// What a [`FileVideoSource`] was asked to do (tests read it).
#[derive(Debug, Default)]
pub struct SourceLog {
	/// `open` calls.
	pub opens: AtomicU32,
	/// Readers currently open (0 or 1).
	pub open_now: AtomicU32,
	pub keyframe_requests: AtomicU32,
	/// Every bitrate the encoder was set to.
	pub bitrates: Mutex<Vec<u32>>,
	/// Every `invalidate_from` call (the frame number).
	pub invalidations: Mutex<Vec<u64>>,
	/// The file index of every frame handed to the engine, in order (all opens).
	pub emitted: Mutex<Vec<usize>>,
	/// The parameters of every `open`.
	pub opened: Mutex<Vec<VideoParams>>,
}

/// Loops an elementary stream at a fixed frame rate, like an encoder that never stops.
///
/// * A keyframe request is honoured by jumping to the next IDR of the file, `keyframe_delay`
///   frames after the call (the PS5 encoder: 2–3 frames).
/// * Reference-frame invalidation is not possible on a recorded stream; with
///   [`fake_rfi`](Self::fake_rfi) the source *accepts* `invalidate_from` anyway (nothing in the
///   bitstream changes) so the transport of a recovery frame can be tested.
/// * The bitrate cannot change either; the calls are recorded.
pub struct FileVideoSource {
	codec: Codec,
	frames: Arc<Vec<Vec<u8>>>,
	/// File indices that are IDR frames.
	idr: Arc<Vec<usize>>,
	fps: u32,
	width: u32,
	height: u32,
	fake_rfi: bool,
	keyframe_delay: u32,
	/// Fail the next `open` with this message (tests).
	fail_open: Mutex<Option<String>>,
	clock: Instant,
	next_frame_no: Arc<AtomicU64>,
	log: Arc<SourceLog>,
}

impl FileVideoSource {
	/// Split `stream` (Annex-B, H.264 or H.265) into access units. `width` × `height` is what
	/// the source reports (it does not parse the stream). Fails when the stream has no frame
	/// or does not start with a keyframe.
	pub fn new(codec: Codec, stream: &[u8], fps: u32, width: u32, height: u32) -> Result<Self, String> {
		let frames: Vec<Vec<u8>> = AccessUnitSplitter::split(codec, stream).into_iter().map(<[u8]>::to_vec).collect();
		if frames.is_empty() {
			return Err("no access unit found in the stream".into());
		}
		let idr: Vec<usize> = frames.iter().enumerate().filter(|(_, f)| annexb::au_has_irap(codec, f)).map(|(i, _)| i).collect();
		if idr.first() != Some(&0) {
			return Err("the stream must start with a keyframe".into());
		}
		Ok(Self {
			codec,
			frames: Arc::new(frames),
			idr: Arc::new(idr),
			fps: fps.max(1),
			width,
			height,
			fake_rfi: false,
			keyframe_delay: 2,
			fail_open: Mutex::new(None),
			clock: Instant::now(),
			next_frame_no: Arc::new(AtomicU64::new(1)),
			log: Arc::new(SourceLog::default()),
		})
	}

	/// Accept `invalidate_from` (see the type's documentation).
	pub fn fake_rfi(mut self, on: bool) -> Self {
		self.fake_rfi = on;
		self
	}

	/// Frames between a keyframe request and the jump to the next IDR.
	pub fn keyframe_delay(mut self, frames: u32) -> Self {
		self.keyframe_delay = frames;
		self
	}

	/// Make the next `open` fail.
	pub fn fail_next_open(&self, why: &str) {
		*self.fail_open.lock().unwrap() = Some(why.to_string());
	}

	pub fn log(&self) -> Arc<SourceLog> {
		self.log.clone()
	}

	/// The access units of the file.
	pub fn frames(&self) -> Arc<Vec<Vec<u8>>> {
		self.frames.clone()
	}

	pub fn codec(&self) -> Codec {
		self.codec
	}
}

impl VideoSource for FileVideoSource {
	fn caps(&self) -> SourceCaps {
		SourceCaps {
			codecs: vec![CodecCaps {
				codec: self.codec,
				max_width: self.width,
				max_height: self.height,
				fps: vec![self.fps],
				rfi: self.fake_rfi,
				rfi_max_frames: 7,
				hdr: false,
			}],
			encoder_label: "file".into(),
			display_name: "Recorded stream".into(),
		}
	}

	fn open(&self, p: &VideoParams) -> Result<VideoStream, String> {
		if let Some(why) = self.fail_open.lock().unwrap().take() {
			return Err(why);
		}
		if p.codec != self.codec {
			return Err(format!("this file is {}", self.codec.wire()));
		}
		self.log.opens.fetch_add(1, Ordering::SeqCst);
		self.log.open_now.fetch_add(1, Ordering::SeqCst);
		self.log.opened.lock().unwrap().push(p.clone());
		// The recorded size and rate are what the client gets, whatever it asked for.
		let actual = VideoParams { width: self.width, height: self.height, fps: self.fps, rfi: p.rfi && self.fake_rfi, ..p.clone() };
		let control = Arc::new(FileControl { want_key: AtomicBool::new(false), fake_rfi: self.fake_rfi, max_kbps: p.max_kbps, log: self.log.clone() });
		let reader = FileReaderImpl {
			codec: self.codec,
			frames: self.frames.clone(),
			idr: self.idr.clone(),
			pos: 0,
			interval: Duration::from_secs_f64(1.0 / self.fps as f64),
			next_due: Instant::now(),
			clock: self.clock,
			control: control.clone(),
			key_in: None,
			keyframe_delay: self.keyframe_delay,
			next_frame_no: self.next_frame_no.clone(),
			log: self.log.clone(),
		};
		Ok(VideoStream { actual, reader: Box::new(reader), control, recovery_tag: RecoveryTag::Engine { after_frames: 0 } })
	}
}

struct FileControl {
	want_key: AtomicBool,
	fake_rfi: bool,
	max_kbps: u32,
	log: Arc<SourceLog>,
}

impl EncoderControl for FileControl {
	fn set_bitrate_kbps(&self, kbps: u32) -> bool {
		// Like the PS5 encoder: never above the peak it was opened with.
		if kbps > self.max_kbps {
			return false;
		}
		self.log.bitrates.lock().unwrap().push(kbps);
		true
	}

	fn request_keyframe(&self) {
		self.log.keyframe_requests.fetch_add(1, Ordering::SeqCst);
		self.want_key.store(true, Ordering::SeqCst);
	}

	fn invalidate_from(&self, first_lost_frame_no: u64) -> bool {
		self.log.invalidations.lock().unwrap().push(first_lost_frame_no);
		self.fake_rfi
	}
}

struct FileReaderImpl {
	codec: Codec,
	frames: Arc<Vec<Vec<u8>>>,
	idr: Arc<Vec<usize>>,
	pos: usize,
	interval: Duration,
	next_due: Instant,
	clock: Instant,
	control: Arc<FileControl>,
	/// Frames left before a requested keyframe is produced.
	key_in: Option<u32>,
	keyframe_delay: u32,
	next_frame_no: Arc<AtomicU64>,
	log: Arc<SourceLog>,
}

impl FrameReader for FileReaderImpl {
	fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<FrameInfo>, String> {
		let now = Instant::now();
		if now < self.next_due {
			// Sleep to the frame's time, at most ~100 ms per call.
			let wait = self.next_due - now;
			std::thread::sleep(wait.min(Duration::from_millis(100)));
			if wait > Duration::from_millis(100) {
				return Ok(None);
			}
		}
		// A late reader does not burst to catch up.
		let due = self.next_due;
		self.next_due = (due + self.interval).max(Instant::now() - self.interval);

		if self.control.want_key.swap(false, Ordering::SeqCst) && self.key_in.is_none() {
			self.key_in = Some(self.keyframe_delay);
		}
		match self.key_in {
			Some(0) => {
				// Jump to the next IDR of the file (wrapping to its first frame).
				self.key_in = None;
				self.pos = self.idr.iter().copied().find(|&i| i >= self.pos).unwrap_or(0);
			}
			Some(n) => self.key_in = Some(n - 1),
			None => {}
		}
		if self.pos >= self.frames.len() {
			self.pos = 0; // loop: frame 0 is a keyframe with its parameter sets
		}
		let au = &self.frames[self.pos];
		out.extend_from_slice(au);
		self.log.emitted.lock().unwrap().push(self.pos);
		self.pos += 1;
		Ok(Some(FrameInfo {
			frame_no: self.next_frame_no.fetch_add(1, Ordering::SeqCst),
			// "Captured" when it fell due.
			capture_micros: due.saturating_duration_since(self.clock).as_micros() as u64,
			keyframe: annexb::au_has_irap(self.codec, au),
			recovery: false,
			// A file has no encoder: a fixed figure, so that clients show the field.
			encode_micros: 2_500,
		}))
	}
}

impl Drop for FileReaderImpl {
	fn drop(&mut self) {
		self.log.open_now.fetch_sub(1, Ordering::SeqCst);
	}
}

/// One Opus packet of digital silence: CELT fullband, 10 ms, stereo (TOC `0xF4`), with the
/// two-byte silent CELT frame every Opus decoder accepts. No encoder needed.
pub const OPUS_SILENCE_10MS_STEREO: [u8; 3] = [0xF4, 0xFF, 0xFE];

/// 100 silent Opus packets a second. Each packet carries a counter after the silence frame's
/// bytes when `numbered` — not valid Opus then, but it lets a test check order and content.
pub struct SilentAudio {
	pub numbered: bool,
	pub opens: Arc<AtomicU32>,
	/// Not silent after all: the uncompressed stream carries a sine of this frequency on the left channel and
	/// twice it on the right (0 = silence). For checking a client's audio path by ear or by spectrum.
	pub tone_hz: u32,
	/// Recorded Opus packets (10 ms each) to send instead of silence, in a loop. With them the source offers no
	/// uncompressed stream, so every client gets Opus.
	pub opus_packets: Option<Arc<Vec<Vec<u8>>>>,
}

impl SilentAudio {
	pub fn new() -> Self {
		Self { numbered: false, opens: Arc::new(AtomicU32::new(0)), tone_hz: 0, opus_packets: None }
	}

	/// See the type's documentation.
	pub fn numbered() -> Self {
		Self { numbered: true, opens: Arc::new(AtomicU32::new(0)), tone_hz: 0, opus_packets: None }
	}
}

impl Default for SilentAudio {
	fn default() -> Self {
		Self::new()
	}
}

impl AudioSource for SilentAudio {
	fn open(&self) -> Result<Box<dyn AudioReader>, String> {
		self.opens.fetch_add(1, Ordering::SeqCst);
		Ok(Box::new(SilentReader { next_due: Instant::now(), n: 0, numbered: self.numbered, raw: false, tone_hz: 0, opus_packets: self.opus_packets.clone() }))
	}

	fn has_raw(&self) -> bool {
		self.opus_packets.is_none()
	}

	/// 200 packets a second of 5 ms L16 silence (960 zero bytes; with `numbered` the first
	/// four bytes are the packet counter).
	fn open_raw(&self) -> Result<Box<dyn AudioReader>, String> {
		self.opens.fetch_add(1, Ordering::SeqCst);
		Ok(Box::new(SilentReader { next_due: Instant::now(), n: 0, numbered: self.numbered, raw: true, tone_hz: self.tone_hz, opus_packets: None }))
	}
}

struct SilentReader {
	next_due: Instant,
	n: u32,
	numbered: bool,
	raw: bool,
	tone_hz: u32,
	opus_packets: Option<Arc<Vec<Vec<u8>>>>,
}

impl AudioReader for SilentReader {
	fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<AudioInfo>, String> {
		let now = Instant::now();
		if now < self.next_due {
			std::thread::sleep((self.next_due - now).min(Duration::from_millis(100)));
		}
		let step = Duration::from_millis(if self.raw { 5 } else { 10 });
		self.next_due = (self.next_due + step).max(Instant::now() - step);
		let n = self.n;
		self.n = self.n.wrapping_add(1);
		if self.raw {
			let samples = pulsar_rtp::L16_FRAME_SAMPLES;
			out.resize(samples as usize * 4, 0);
			if self.numbered {
				out[..4].copy_from_slice(&n.to_be_bytes());
			}
			if self.tone_hz != 0 {
				// A fifth of full scale; the phase runs on from packet to packet.
				for i in 0..samples as u64 {
					let t = (n as u64 * samples as u64 + i) as f64 / 48_000.0;
					let left = (t * self.tone_hz as f64 * std::f64::consts::TAU).sin();
					let right = (t * 2.0 * self.tone_hz as f64 * std::f64::consts::TAU).sin();
					let at = i as usize * 4;
					out[at..at + 2].copy_from_slice(&((left * 6500.0) as i16).to_be_bytes());
					out[at + 2..at + 4].copy_from_slice(&((right * 6500.0) as i16).to_be_bytes());
				}
			}
			return Ok(Some(AudioInfo { samples }));
		}
		if let Some(packets) = self.opus_packets.as_ref().filter(|p| !p.is_empty()) {
			out.extend_from_slice(&packets[n as usize % packets.len()]);
			return Ok(Some(AudioInfo::default()));
		}
		out.extend_from_slice(&OPUS_SILENCE_10MS_STEREO);
		if self.numbered {
			out.extend_from_slice(&n.to_be_bytes());
		}
		Ok(Some(AudioInfo::default()))
	}
}

/// Records the input it gets (and prints it when `print`), and plays back queued feedback.
#[derive(Clone, Default)]
pub struct LogInput {
	pub events: Arc<Mutex<Vec<InputEvent>>>,
	pub releases: Arc<AtomicU32>,
	pub feedback: Arc<Mutex<Vec<Feedback>>>,
	pub print: bool,
	/// Take input from sessions that watch a shared stream too ([`InputSink::players`]).
	pub players: bool,
}

impl LogInput {
	pub fn new(print: bool) -> Self {
		Self { print, ..Self::default() }
	}
}

impl InputSink for LogInput {
	fn handle(&mut self, ev: &InputEvent) {
		if self.print {
			println!("input: {ev:?}");
		}
		self.events.lock().unwrap().push(*ev);
	}

	fn feedback(&mut self) -> Option<Feedback> {
		let mut q = self.feedback.lock().unwrap();
		if q.is_empty() {
			None
		} else {
			Some(q.remove(0))
		}
	}

	fn release_all(&mut self) {
		if self.print {
			println!("input: release all");
		}
		self.releases.fetch_add(1, Ordering::SeqCst);
	}

	fn players(&self) -> bool {
		self.players
	}
}
