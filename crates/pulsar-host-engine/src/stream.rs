//! The media pipeline of one session: backend frames → RTP → FEC → pacer → the session, the
//! retransmit ring, keyframe / reference-frame-invalidation handling, and the audio flow.
//!
//! Shape (per session):
//!
//! ```text
//!  read thread (OS)           video forwarder (tokio task)                 session
//!  FrameReader::read ──► packetize ──► ring + FEC ──► pacer ──► TAG_VIDEO / TAG_FEC(_RS) ──►
//!        ▲   keyframe gate, parameter sets,      ▲ NACKs (retransmits jump the queue)
//!        │   recovery tag, capture timestamps    │
//!  EncoderControl ◄── keyframe requests / RFI / bitrate (from the serve loop)
//!
//!  audio thread (OS): AudioReader::read ──► Opus RTP ──► audio forwarder ──► TAG_AUDIO (+ parity)
//! ```
//!
//! The forwarder is the desktop host's (`pulsar-desktop/src-tauri/src/host/handlers.rs`
//! `spawn_media_forwarders`) with a channel in place of its loopback intake socket.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pulsar_core::service::media::{self, MediaSendStats};
use pulsar_core::SessionSender;
use pulsar_rtp::annexb::{self, ParamSets};
use pulsar_rtp::{micros_to_90k, Codec, OpusPacketizer, VideoPacketizer};
use tokio::sync::mpsc;

use crate::backend::{AudioReader, EncoderControl, FrameInfo, FrameReader, RecoveryTag};
use pulsar_core::adapt::pacer::{self, Class, Pacer};

/// Retransmit ring depth (video datagrams): the desktop host's `NACK_RING`.
pub(crate) const NACK_RING: usize = 1024;
/// A keyframe request stays pending this long before another one may go to the encoder.
pub(crate) const KF_PENDING: Duration = Duration::from_millis(500);
/// No keyframe is requested within this of the last keyframe that was sent: the request was
/// almost certainly made before the client saw that one.
pub(crate) const KF_AFTER_KEYFRAME: Duration = Duration::from_millis(250);
/// A new stream starts this far from the old one in sequence space, so clients (which detect
/// a restart from a jump of more than 128 / 256) resync at once.
pub(crate) const RESTART_SEQ_JUMP: u16 = 1 << 14;
/// The multi-frame RS block of small frames is flushed after this much silence.
const RS_IDLE_FLUSH: Duration = Duration::from_millis(25);
/// How long sends may keep failing before the forwarder gives up (the session is gone).
const SEND_FAIL_GIVE_UP: Duration = Duration::from_secs(3);

/// Fault injection for tests: called with every media session payload (`[tag][body]`) right
/// before it is sent; `true` = drop it (as if the network had).
pub type DropFilter = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;

// ── Timestamps ─────────────────────────────────────────────────────────────────────────

/// Maps capture times to RTP timestamps that never go backwards within a session — across
/// encoder restarts too (clients drop packets whose timestamp is a little older than the
/// newest they saw).
#[derive(Debug, Default)]
pub(crate) struct TsClock {
	offset: u32,
	last: Option<u32>,
}

impl TsClock {
	pub(crate) fn map(&mut self, capture_micros: u64) -> u32 {
		let mut t = micros_to_90k(capture_micros).wrapping_add(self.offset);
		if let Some(last) = self.last {
			if (t.wrapping_sub(last) as i32) <= 0 {
				// The source's clock stepped back (a new capture with its own epoch, two frames
				// with one stamp): shift everything from here on.
				let shift = last.wrapping_sub(t).wrapping_add(1);
				self.offset = self.offset.wrapping_add(shift);
				t = last.wrapping_add(1);
			}
		}
		self.last = Some(t);
		t
	}
}

// ── Keyframe requests ──────────────────────────────────────────────────────────────────

/// Coalesces keyframe requests: clients repeat theirs (every 0.5–4 s while they wait), a
/// keyframe on the PS5 arrives 2–3 frames after the call and costs skipped frames, so one
/// request is passed on and the rest are swallowed until its keyframe was read.
#[derive(Debug, Default)]
pub(crate) struct KeyframeGate {
	pending_since: Option<Instant>,
	last_keyframe: Option<Instant>,
}

impl KeyframeGate {
	/// A keyframe is wanted at `now`. `true` = call the encoder.
	pub(crate) fn should_request(&mut self, now: Instant) -> bool {
		if self.pending_since.is_some_and(|t| now.saturating_duration_since(t) < KF_PENDING) {
			return false;
		}
		if self.last_keyframe.is_some_and(|t| now.saturating_duration_since(t) < KF_AFTER_KEYFRAME) {
			return false;
		}
		self.pending_since = Some(now);
		true
	}

	/// A keyframe was read from the encoder at `now`.
	pub(crate) fn on_keyframe(&mut self, now: Instant) {
		self.pending_since = None;
		self.last_keyframe = Some(now);
	}
}

// ── Reference-frame invalidation ───────────────────────────────────────────────────────

/// What to do with a client's loss report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RfiAction {
	/// Call `EncoderControl::invalidate_from` with this frame number.
	Invalidate(u64),
	/// A recovery already under way (or just done) does not predict from the lost frames.
	Covered,
	/// The loss is out of the encoder's reach: do nothing (the client asks for a keyframe).
	TooOld,
}

/// Tracks invalidations so each loss costs at most one, and finds the recovery frame.
#[derive(Debug, Default)]
pub(crate) struct RfiPlanner {
	/// An accepted invalidation whose recovery frame has not been read yet: (first lost
	/// frame, frames still to read before the tagged one).
	pending: Option<(u64, u32)>,
	/// The last finished recovery: frames `from..to` are not referenced by frame `to` on.
	covered: Option<(u64, u64)>,
}

impl RfiPlanner {
	/// A report for a loss whose oldest frame is `oldest`; `newest` = the newest frame read.
	pub(crate) fn on_report(&self, oldest: u64, newest: u64, max_frames: u32) -> RfiAction {
		if let Some((from, _)) = self.pending {
			if oldest >= from {
				return RfiAction::Covered;
			}
		} else if let Some((from, to)) = self.covered {
			if oldest >= from && oldest < to {
				return RfiAction::Covered;
			}
		}
		// Everything from the first lost frame to the frame being encoded now is unusable as a
		// reference: that run (+1 for the frame in the encoder) must fit the reference buffer.
		if newest.saturating_sub(oldest) + 1 > max_frames as u64 {
			return RfiAction::TooOld;
		}
		RfiAction::Invalidate(oldest)
	}

	/// The encoder accepted an invalidation from frame `from`.
	pub(crate) fn accepted(&mut self, from: u64, tag: RecoveryTag) {
		let reads = match tag {
			RecoveryTag::Engine { after_frames } => after_frames,
			RecoveryTag::Backend => u32::MAX,
		};
		self.pending = Some((from, reads));
	}

	/// A frame was read. `true` = it is the recovery frame: tag it.
	pub(crate) fn on_frame(&mut self, info: &FrameInfo, keyframe: bool) -> bool {
		let Some((from, reads)) = self.pending else { return false };
		if keyframe {
			// A keyframe resets the reference chain: nothing to tag.
			self.pending = None;
			self.covered = None;
			return false;
		}
		let hit = if reads == u32::MAX { info.recovery } else { reads == 0 || info.recovery };
		if hit {
			self.pending = None;
			self.covered = Some((from, info.frame_no));
			return true;
		}
		if reads != u32::MAX {
			self.pending = Some((from, reads - 1));
		}
		false
	}
}

// ── One running video stream ───────────────────────────────────────────────────────────

/// Counters of a video stream (events, tests).
#[derive(Debug, Default)]
pub struct StreamCounters {
	pub frames: AtomicU64,
	pub keyframes: AtomicU64,
	/// Keyframe requests passed to the encoder / swallowed by the gate.
	pub keyframe_requests: AtomicU64,
	pub keyframe_requests_coalesced: AtomicU64,
	/// Loss reports: invalidated / covered by another recovery / ignored (out of reach, not
	/// possible, RFI off).
	pub rfi_invalidated: AtomicU64,
	pub rfi_covered: AtomicU64,
	pub rfi_ignored: AtomicU64,
	/// Recovery frames tagged.
	pub rfi_tagged: AtomicU64,
}

/// What the serve loop and the read thread share about the open stream.
pub(crate) struct VideoShared {
	pub control: Arc<dyn EncoderControl>,
	pub codec: Codec,
	pub packetizer: Mutex<VideoPacketizer>,
	/// RFI is live for this stream (the client asked, the codec can, the stream was opened so).
	pub rfi: bool,
	pub rfi_max_frames: u32,
	pub recovery_tag: RecoveryTag,
	pub max_kbps: u32,
	stop: AtomicBool,
	/// The read thread has ended (stopped, or the reader failed) and the capture is closed.
	finished: AtomicBool,
	kf: Mutex<KeyframeGate>,
	planner: Mutex<RfiPlanner>,
	newest_frame: AtomicU64,
	/// Sum and count of the frames' `encode_micros` since the last [`Self::take_encode_ms`].
	encode_us: AtomicU64,
	encode_frames: AtomicU32,
	pub counters: Arc<StreamCounters>,
}

impl VideoShared {
	/// The average capture-to-encoded time of the frames read since the last call (ms).
	/// `None`: no frame since then, or the backend does not measure it.
	pub(crate) fn take_encode_ms(&self) -> Option<f32> {
		let frames = self.encode_frames.swap(0, Ordering::Relaxed);
		let us = self.encode_us.swap(0, Ordering::Relaxed);
		(frames > 0).then(|| us as f32 / frames as f32 / 1000.0)
	}

	/// The read thread has stopped or was told to.
	pub(crate) fn ended(&self) -> bool {
		self.stop.load(Ordering::SeqCst) || self.finished.load(Ordering::SeqCst)
	}

	/// A keyframe is wanted (client request, stream start). Coalesced.
	pub(crate) fn request_keyframe(&self) {
		if self.kf.lock().unwrap().should_request(Instant::now()) {
			self.counters.keyframe_requests.fetch_add(1, Ordering::Relaxed);
			self.control.request_keyframe();
		} else {
			self.counters.keyframe_requests_coalesced.fetch_add(1, Ordering::Relaxed);
		}
	}

	/// The client lost the video packets `first..=last` (`DataMsg::MediaRfi`). Never a
	/// keyframe from here: the report comes before the client's repair has run.
	pub(crate) fn on_rfi(&self, first: u16, last: u16) {
		if !self.rfi {
			self.counters.rfi_ignored.fetch_add(1, Ordering::Relaxed);
			return;
		}
		let lost = self.packetizer.lock().unwrap().frames_in_seq_range(first, last);
		let Some(oldest) = lost.iter().map(|f| f.tag).min() else {
			// Older than the send log, or not ours.
			self.counters.rfi_ignored.fetch_add(1, Ordering::Relaxed);
			return;
		};
		let newest = self.newest_frame.load(Ordering::Relaxed);
		let mut planner = self.planner.lock().unwrap();
		match planner.on_report(oldest, newest, self.rfi_max_frames) {
			RfiAction::Covered => {
				self.counters.rfi_covered.fetch_add(1, Ordering::Relaxed);
			}
			RfiAction::TooOld => {
				tracing::debug!(first, last, oldest, newest, "rfi: loss out of reach (the client will ask for a keyframe)");
				self.counters.rfi_ignored.fetch_add(1, Ordering::Relaxed);
			}
			RfiAction::Invalidate(from) => {
				if self.control.invalidate_from(from) {
					planner.accepted(from, self.recovery_tag);
					self.counters.rfi_invalidated.fetch_add(1, Ordering::Relaxed);
					tracing::debug!(first, last, from, "rfi: frames invalidated");
				} else {
					self.counters.rfi_ignored.fetch_add(1, Ordering::Relaxed);
				}
			}
		}
	}

	/// Whether the read thread has ended (the capture is closed).
	pub(crate) fn finished(&self) -> bool {
		self.finished.load(Ordering::SeqCst)
	}

	/// Live bitrate change (clamped to the peak the encoder was opened with).
	pub(crate) fn set_bitrate(&self, kbps: u32) -> bool {
		self.control.set_bitrate_kbps(kbps.min(self.max_kbps).max(1))
	}
}

/// A running capture: the shared state and its read thread.
pub(crate) struct VideoRun {
	pub shared: Arc<VideoShared>,
	thread: Option<std::thread::JoinHandle<()>>,
}

/// What a read thread needs to start.
pub(crate) struct VideoStart {
	pub reader: Box<dyn FrameReader>,
	pub control: Arc<dyn EncoderControl>,
	pub codec: Codec,
	pub rfi: bool,
	pub rfi_max_frames: u32,
	pub recovery_tag: RecoveryTag,
	pub max_kbps: u32,
	/// First sequence number of this stream.
	pub first_seq: Option<u16>,
	pub ts: Arc<Mutex<TsClock>>,
	/// Where the RTP datagrams go (the session's video forwarder).
	pub out: mpsc::UnboundedSender<Vec<u8>>,
	pub counters: Arc<StreamCounters>,
	/// Called once from the read thread when the reader fails.
	pub on_error: Box<dyn FnOnce(String) + Send>,
}

impl VideoRun {
	pub(crate) fn start(s: VideoStart) -> std::io::Result<Self> {
		let packetizer = match s.first_seq {
			Some(seq) => VideoPacketizer::with_ids(s.codec, pulsar_rtp::rtp::random_u32() | 1, seq),
			None => VideoPacketizer::new(s.codec),
		};
		let shared = Arc::new(VideoShared {
			control: s.control,
			codec: s.codec,
			packetizer: Mutex::new(packetizer),
			rfi: s.rfi,
			rfi_max_frames: s.rfi_max_frames,
			recovery_tag: s.recovery_tag,
			max_kbps: s.max_kbps,
			stop: AtomicBool::new(false),
			finished: AtomicBool::new(false),
			kf: Mutex::new(KeyframeGate::default()),
			planner: Mutex::new(RfiPlanner::default()),
			newest_frame: AtomicU64::new(0),
			encode_us: AtomicU64::new(0),
			encode_frames: AtomicU32::new(0),
			counters: s.counters,
		});
		let th_shared = shared.clone();
		let (reader, ts, out, on_error) = (s.reader, s.ts, s.out, s.on_error);
		let thread = std::thread::Builder::new()
			.name("pulsar-video-read".into())
			.spawn(move || read_loop(th_shared, reader, ts, out, on_error))?;
		Ok(Self { shared, thread: Some(thread) })
	}

	/// The sequence number the stream's next packet would carry.
	pub(crate) fn next_seq(&self) -> u16 {
		self.shared.packetizer.lock().unwrap().next_seq()
	}

	/// Stop the read thread and wait until it has dropped the reader (= the capture is
	/// closed). Blocks up to one `FrameReader::read` (~100 ms): call it off the async runtime.
	pub(crate) fn stop_and_join(mut self) {
		self.shared.stop.store(true, Ordering::SeqCst);
		if let Some(t) = self.thread.take() {
			let _ = t.join();
		}
	}
}

impl Drop for VideoRun {
	fn drop(&mut self) {
		// Not joined here (a drop may run on the async runtime): the thread sees the flag
		// within one read and closes the capture by itself.
		self.shared.stop.store(true, Ordering::SeqCst);
	}
}

fn read_loop(
	shared: Arc<VideoShared>,
	mut reader: Box<dyn FrameReader>,
	ts: Arc<Mutex<TsClock>>,
	out: mpsc::UnboundedSender<Vec<u8>>,
	on_error: Box<dyn FnOnce(String) + Send>,
) {
	let codec = shared.codec;
	let mut buf: Vec<u8> = Vec::with_capacity(256 * 1024);
	let mut tagged: Vec<u8> = Vec::new();
	let mut params = ParamSets::new(codec);
	// Every stream starts on a keyframe with its parameter sets: clients drop everything
	// before one and do not ask for it at stream start.
	let mut started = false;
	let mut warned_bare = false;
	shared.request_keyframe();
	while !shared.stop.load(Ordering::SeqCst) {
		buf.clear();
		let info = match reader.read(&mut buf) {
			Ok(Some(info)) => info,
			Ok(None) => {
				if !started {
					shared.request_keyframe();
				}
				continue;
			}
			Err(e) => {
				if !shared.stop.load(Ordering::SeqCst) {
					on_error(e);
				}
				break;
			}
		};
		if buf.is_empty() {
			continue;
		}
		let now = Instant::now();
		shared.newest_frame.store(info.frame_no, Ordering::Relaxed);
		if info.encode_micros != 0 {
			shared.encode_us.fetch_add(info.encode_micros as u64, Ordering::Relaxed);
			shared.encode_frames.fetch_add(1, Ordering::Relaxed);
		}
		let key = info.keyframe || annexb::au_has_irap(codec, &buf);
		// Remember the parameter sets (also of frames we do not send) and complete keyframes.
		params.apply(&mut buf);
		if key {
			shared.kf.lock().unwrap().on_keyframe(now);
			if !params.complete() && !warned_bare {
				warned_bare = true;
				tracing::warn!("keyframe without parameter sets and none seen before: clients cannot decode it");
			}
		}
		if !started {
			if !key {
				shared.request_keyframe();
				continue;
			}
			started = true;
		}
		let tag = shared.planner.lock().unwrap().on_frame(&info, key);
		let au: &[u8] = if tag {
			shared.counters.rfi_tagged.fetch_add(1, Ordering::Relaxed);
			tagged.clear();
			tagged.extend_from_slice(&annexb::recovery_sei(codec));
			tagged.extend_from_slice(&buf);
			&tagged
		} else {
			&buf
		};
		let rtp_ts = ts.lock().unwrap().map(info.capture_micros);
		let mut closed = false;
		shared.packetizer.lock().unwrap().packetize_with(au, rtp_ts, info.frame_no, |p| {
			closed |= out.send(p.to_vec()).is_err();
		});
		shared.counters.frames.fetch_add(1, Ordering::Relaxed);
		if key {
			shared.counters.keyframes.fetch_add(1, Ordering::Relaxed);
		}
		if closed {
			break; // the session's forwarder is gone
		}
	}
	// Dropping the reader closes the capture.
	drop(reader);
	shared.finished.store(true, Ordering::SeqCst);
}

// ── The video forwarder ────────────────────────────────────────────────────────────────

/// Parity mode of a session's video (from the client's request).
pub(crate) const FEC_OFF: u8 = 0;
pub(crate) const FEC_XOR: u8 = 1;
pub(crate) const FEC_RS: u8 = 2;

/// Live settings of the forwarders, written by the serve loop.
#[derive(Debug, Default)]
pub(crate) struct ForwardCfg {
	pub fec_mode: AtomicU8,
	/// Parity ratio in ‰ (0 = none), from the FEC policy.
	pub fec_milli: AtomicU16,
	/// The video bitrate the client asked for (kbit/s; 0 = unknown): the pacer's rate.
	pub target_kbps: AtomicU32,
	/// The client's pre-repair loss per stats window: window counter << 32 | ‰.
	pub pace_loss: AtomicU64,
	/// The client asked for audio parity.
	pub audio_fec: AtomicBool,
}

/// Ships a session's video: everything the read threads packetize, its parity and the
/// retransmits clients ask for, through one pacer. Runs until the session ends.
pub(crate) async fn forward_video(
	tx: SessionSender,
	mut intake: mpsc::UnboundedReceiver<Vec<u8>>,
	mut nacks: mpsc::UnboundedReceiver<Vec<u16>>,
	cfg: Arc<ForwardCfg>,
	sent: Arc<MediaSendStats>,
	pacing: bool,
	drop_filter: Option<DropFilter>,
) {
	// seq → datagram retransmit ring (a linear scan is fine at this size).
	let mut ring: VecDeque<(u16, Vec<u8>)> = VecDeque::with_capacity(NACK_RING);
	let mut fec_xor = media::FecEncoder::new(0);
	let mut fec_rs = media::RsFecEncoder::new(0.0).with_parity_credit();
	let mut pacer = Pacer::new(pacing, Instant::now());
	let mut loss_gen = pacer::loss_word_gen(cfg.pace_loss.load(Ordering::Relaxed));
	let mut last_video_at = Instant::now();
	let mut rs_held = false;
	let mut send_fail_since: Option<Instant> = None;
	'fwd: loop {
		if rs_held && last_video_at.elapsed() >= RS_IDLE_FLUSH {
			rs_held = false;
			let now = Instant::now();
			for parity in fec_rs.flush_pending() {
				pacer.push(Class::Parity, parity, None, now);
			}
		}
		// Put on the wire everything the pacer allows now. A failed send is skipped: one
		// transient socket error must not end the video for good.
		while let Some((class, dg)) = pacer.pop(Instant::now()) {
			let dropped = drop_filter.as_ref().is_some_and(|f| f(&dg));
			if !dropped {
				if let Err(e) = tx.send(&dg).await {
					let now = Instant::now();
					let since = *send_fail_since.get_or_insert(now);
					if now.duration_since(since) >= SEND_FAIL_GIVE_UP {
						tracing::warn!(error = ?e, "video forwarder: sends keep failing, stopping");
						break 'fwd;
					}
					continue;
				}
				send_fail_since = None;
			}
			match class {
				Class::Video => sent.add_video(dg.len()),
				Class::Parity => sent.add_parity(dg.len()),
				Class::Retransmit => sent.add_rtx(dg.len()),
			}
		}
		let mut wake = pacer.next_wake(Instant::now());
		if rs_held {
			let flush_at = last_video_at + RS_IDLE_FLUSH;
			wake = Some(wake.map_or(flush_at, |t| t.min(flush_at)));
		}
		tokio::select! {
			pkt = intake.recv() => {
				let Some(rtp) = pkt else { break };
				let now = Instant::now();
				let Some(seq) = media::rtp_seq(&rtp) else { continue };
				let milli = cfg.fec_milli.load(Ordering::Relaxed);
				let mode = cfg.fec_mode.load(Ordering::Relaxed);
				let ratio = if mode == FEC_OFF { 0.0 } else { milli as f32 / 1000.0 };
				pacer.set_target(cfg.target_kbps.load(Ordering::Relaxed), ratio, now);
				let pl = cfg.pace_loss.load(Ordering::Relaxed);
				if pacer::loss_word_gen(pl) != loss_gen {
					loss_gen = pacer::loss_word_gen(pl);
					pacer.on_loss_window(pacer::loss_word_loss(pl));
				}
				pacer.push(Class::Video, media::frame(media::TAG_VIDEO, &rtp), Some(seq), now);
				// Parity behind every frame / group, queued right behind the packet that
				// completed it, inside the same pacing budget.
				match mode {
					FEC_RS => {
						if (ratio - fec_rs.ratio()).abs() > 1e-4 {
							fec_rs.set_ratio(ratio);
						}
						for parity in fec_rs.push(seq, &rtp) {
							pacer.push(Class::Parity, parity, None, now);
						}
						last_video_at = now;
						rs_held = ratio > 0.0;
					}
					FEC_XOR => {
						let n: u8 = if milli == 0 { 0 } else { (1000 / milli.max(1)).clamp(5, 32) as u8 };
						if n != fec_xor.n() {
							fec_xor.set_n(n);
						}
						if let Some(parity) = fec_xor.push(seq, &rtp) {
							pacer.push(Class::Parity, parity, None, now);
						}
					}
					_ => {}
				}
				if ring.len() == NACK_RING {
					ring.pop_front();
				}
				ring.push_back((seq, rtp));
			}
			q = nacks.recv() => {
				let Some(seqs) = q else { break };
				// The peer controls the list: de-duplicate into a set capped at the ring depth,
				// then scan the ring once.
				let mut want: HashSet<u16> = HashSet::with_capacity(seqs.len().min(NACK_RING));
				for seq in seqs {
					if want.len() >= NACK_RING {
						break;
					}
					want.insert(seq);
				}
				// A seq still waiting in the pacer is about to leave anyway.
				let unsent = pacer.unsent_seqs();
				let now = Instant::now();
				for (s, pkt) in ring.iter() {
					if want.contains(s) && !unsent.contains(s) {
						// Retransmits go ahead of queued video, through the same budget; past
						// their share of the wire the pacer drops them.
						pacer.push(Class::Retransmit, media::frame(media::TAG_VIDEO, pkt), Some(*s), now);
					}
				}
			}
			_ = async {
				match wake {
					Some(t) => tokio::time::sleep_until(tokio::time::Instant::from_std(t)).await,
					None => std::future::pending::<()>().await,
				}
			} => {}
		}
	}
}

// ── Audio ──────────────────────────────────────────────────────────────────────────────

/// A running audio capture: its read thread.
pub(crate) struct AudioRun {
	stop: Arc<AtomicBool>,
	thread: Option<std::thread::JoinHandle<()>>,
}

impl AudioRun {
	/// Start reading audio packets (Opus, or L16 when `raw`) and hand them, as RTP, to the
	/// session's audio forwarder.
	pub(crate) fn start(
		mut reader: Box<dyn AudioReader>,
		raw: bool,
		out: mpsc::UnboundedSender<Vec<u8>>,
	) -> std::io::Result<Self> {
		let stop = Arc::new(AtomicBool::new(false));
		let th_stop = stop.clone();
		let thread = std::thread::Builder::new().name("pulsar-audio-read".into()).spawn(move || {
			let mut rtp = if raw { OpusPacketizer::l16() } else { OpusPacketizer::new() };
			let mut buf = Vec::with_capacity(1500);
			while !th_stop.load(Ordering::SeqCst) {
				buf.clear();
				match reader.read(&mut buf) {
					Ok(Some(info)) => {
						if buf.is_empty() || buf.len() > 1400 {
							continue;
						}
						let mut dg = Vec::with_capacity(12 + buf.len());
						rtp.packetize_into(&buf, info.samples.max(1), &mut dg);
						if out.send(dg).is_err() {
							break;
						}
					}
					Ok(None) => {}
					Err(e) => {
						if !th_stop.load(Ordering::SeqCst) {
							tracing::warn!(error = %e, "audio source failed: the stream goes on without audio");
						}
						break;
					}
				}
			}
			drop(reader);
		})?;
		Ok(Self { stop, thread: Some(thread) })
	}

	/// Stop and wait for the capture to close (blocks up to one read).
	pub(crate) fn stop_and_join(mut self) {
		self.stop.store(true, Ordering::SeqCst);
		if let Some(t) = self.thread.take() {
			let _ = t.join();
		}
	}
}

impl Drop for AudioRun {
	fn drop(&mut self) {
		self.stop.store(true, Ordering::SeqCst);
	}
}

/// Ships a session's audio: one `TAG_AUDIO` datagram per RTP packet, plus Reed-Solomon parity
/// behind each ~20 ms block for clients that asked. Not paced (100 small packets a second).
pub(crate) async fn forward_audio(
	tx: SessionSender,
	mut intake: mpsc::UnboundedReceiver<Vec<u8>>,
	cfg: Arc<ForwardCfg>,
	drop_filter: Option<DropFilter>,
) {
	let mut afec = media::AudioFecEncoder::new();
	while let Some(rtp) = intake.recv().await {
		let dg = media::frame(media::TAG_AUDIO, &rtp);
		if !drop_filter.as_ref().is_some_and(|f| f(&dg)) {
			let _ = tx.send(&dg).await;
		}
		if cfg.audio_fec.load(Ordering::Relaxed) {
			for parity in afec.push(&rtp) {
				if !drop_filter.as_ref().is_some_and(|f| f(&parity)) {
					let _ = tx.send(&parity).await;
				}
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn timestamps_follow_the_capture_clock_and_never_go_back() {
		let mut c = TsClock::default();
		assert_eq!(c.map(1_000_000), 90_000);
		assert_eq!(c.map(1_016_683), 91_501, "one 59.94 Hz frame later");
		// Two frames with one stamp.
		assert_eq!(c.map(1_016_683), 91_502);
		// A new capture whose clock starts over: continues right behind, and keeps the cadence.
		let a = c.map(5_000);
		assert_eq!(a, 91_503);
		assert_eq!(c.map(5_000 + 16_683), a + 1501);
	}

	#[test]
	fn keyframe_requests_are_coalesced_until_the_keyframe_was_read() {
		let mut g = KeyframeGate::default();
		let t0 = Instant::now();
		assert!(g.should_request(t0));
		assert!(!g.should_request(t0 + Duration::from_millis(100)), "one is pending");
		assert!(!g.should_request(t0 + Duration::from_millis(499)));
		// The encoder never delivered: ask again after the pending time.
		assert!(g.should_request(t0 + Duration::from_millis(500)));
		// The keyframe arrives: a request right behind it is the client not having seen it yet.
		g.on_keyframe(t0 + Duration::from_millis(550));
		assert!(!g.should_request(t0 + Duration::from_millis(600)));
		assert!(g.should_request(t0 + Duration::from_millis(801)));
	}

	fn frame(no: u64) -> FrameInfo {
		FrameInfo { frame_no: no, capture_micros: 0, keyframe: false, recovery: false, encode_micros: 0 }
	}

	#[test]
	fn a_loss_in_reach_is_invalidated_once_and_the_next_frame_is_tagged() {
		let mut p = RfiPlanner::default();
		// Frame 100 lost, frame 103 is the newest read: 4 frames + the one being encoded.
		assert_eq!(p.on_report(100, 103, 7), RfiAction::Invalidate(100));
		p.accepted(100, RecoveryTag::Engine { after_frames: 0 });
		// More packets of the same loss, and a later frame that depended on it.
		assert_eq!(p.on_report(100, 103, 7), RfiAction::Covered);
		assert_eq!(p.on_report(102, 103, 7), RfiAction::Covered);
		// An older loss shows up: it needs its own (deeper) invalidation.
		assert_eq!(p.on_report(99, 103, 7), RfiAction::Invalidate(99));
		p.accepted(99, RecoveryTag::Engine { after_frames: 0 });
		assert!(p.on_frame(&frame(104), false), "the next frame read is the recovery frame");
		assert!(!p.on_frame(&frame(105), false));
		// Late reports for frames the recovery frame does not predict from.
		assert_eq!(p.on_report(101, 105, 7), RfiAction::Covered);
		// A loss after the recovery frame is a new one.
		assert_eq!(p.on_report(104, 105, 7), RfiAction::Invalidate(104));
	}

	#[test]
	fn a_loss_out_of_reach_is_left_to_the_clients_keyframe_request() {
		let p = RfiPlanner::default();
		assert_eq!(p.on_report(100, 105, 7), RfiAction::Invalidate(100), "6 frames + 1 fit 7");
		assert_eq!(p.on_report(100, 106, 7), RfiAction::Invalidate(100));
		assert_eq!(p.on_report(100, 107, 7), RfiAction::TooOld);
	}

	#[test]
	fn the_recovery_frame_can_be_delayed_or_named_by_the_backend() {
		let mut p = RfiPlanner::default();
		p.accepted(10, RecoveryTag::Engine { after_frames: 1 });
		assert!(!p.on_frame(&frame(12), false), "one frame was already in the encoder");
		assert!(p.on_frame(&frame(13), false));
		p.accepted(20, RecoveryTag::Backend);
		assert!(!p.on_frame(&frame(21), false));
		assert!(!p.on_frame(&frame(22), false));
		let mut rec = frame(23);
		rec.recovery = true;
		assert!(p.on_frame(&rec, false));
		// A keyframe ends a pending recovery without a tag.
		p.accepted(30, RecoveryTag::Engine { after_frames: 0 });
		assert!(!p.on_frame(&frame(31), true));
		assert!(!p.on_frame(&frame(32), false));
	}
}
