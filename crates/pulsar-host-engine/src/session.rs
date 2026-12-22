//! One client session: the access gate, pulsar-core's serve loop, and the stream manager that
//! opens / reconfigures / closes the capture as the client's stream requests come in.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pulsar_core::adapt::fec_policy::{self, FecPolicy, HostFecControl};
use pulsar_core::audio::AudioQuality;
use pulsar_core::service::media::{self, MediaSendStats};
use pulsar_core::service::{self, ClientStats, DataHandlers, DataMsg, DisplayInfo, StreamCaps, StreamReq};
use pulsar_core::{Session, SessionSender, Transport};
use pulsar_rtp::Codec;
use tokio::sync::{mpsc, Notify, OwnedMutexGuard};

use crate::backend::{Feedback, VideoParams, VideoStream};
use crate::config::{BusyPolicy, HostEvent, PeerInfo, StreamInfo};
use crate::host::{Claim, HostShared};
use crate::throttle::Source;
use crate::stream::{
	forward_audio, forward_video, AudioRun, ForwardCfg, StreamCounters, TsClock, VideoRun, VideoShared, VideoStart,
	FEC_OFF, FEC_RS, FEC_XOR, RESTART_SEQ_JUMP,
};

/// Lowest bitrate a request is granted (kbit/s): pulsar-core's adaptive floor.
const MIN_KBPS: u32 = 300;
/// How long a session that takes the stream over waits for the previous capture to close.
const TAKEOVER_WAIT: Duration = Duration::from_secs(5);

/// The features every engine host has, whatever its backends (see the spec, section 6.1).
fn engine_features() -> Vec<String> {
	vec![
		media::FEAT_MOS.to_string(),
		media::FEAT_NACK.to_string(),
		media::FEAT_FEC.to_string(),
		media::FEAT_FEC_RS.to_string(),
		// The core serve loop answers ProbeReq on every platform.
		media::FEAT_PROBE.to_string(),
	]
}

/// The `QueryStreamCaps` answer.
pub(crate) fn stream_caps(host: &HostShared) -> StreamCaps {
	let caps = host.video.caps();
	let mut features = engine_features();
	if let Some(a) = &host.audio {
		features.push(media::FEAT_AUDIO_FEC.to_string());
		if a.has_raw() {
			features.push(media::FEAT_AUDIO_RAW.to_string());
		}
	}
	// Advertised for the whole host, as the desktop does: a stream whose codec cannot
	// invalidate ignores the report, and the client asks for the keyframe itself.
	if caps.codecs.iter().any(|c| c.rfi) {
		features.push(media::FEAT_RFI.to_string());
	}
	if caps.codecs.iter().any(|c| c.hdr) {
		features.push(media::FEAT_HDR.to_string());
	}
	for f in &host.input_features {
		if !features.contains(f) {
			features.push(f.clone());
		}
	}
	let best = caps.codecs.iter().max_by_key(|c| c.max_width as u64 * c.max_height as u64);
	let displays = best
		.map(|c| {
			vec![DisplayInfo {
				idx: 0,
				name: caps.display_name.clone(),
				width: c.max_width,
				height: c.max_height,
				primary: true,
				modes: Vec::new(),
				refresh_hz: c.fps.iter().copied().max().unwrap_or(60),
				hdr: false,
			}]
		})
		.unwrap_or_default();
	StreamCaps {
		codecs: caps.codecs.iter().map(|c| c.codec.wire().to_string()).collect(),
		encoders: vec![caps.encoder_label.clone()],
		features,
		displays,
	}
}

/// What decides whether a new request can be applied to the running capture.
#[derive(Clone, Debug, PartialEq, Eq)]
struct VideoKey {
	codec: Codec,
	width: u32,
	height: u32,
	fps: u32,
	rfi: bool,
	hdr: bool,
}

/// Turn a stream request into capture parameters, or say why not.
fn resolve(host: &HostShared, req: &StreamReq) -> Result<(VideoKey, VideoParams, u32), String> {
	let caps = host.video.caps();
	let opt = &host.options;
	let Some(want) = Codec::from_wire(&req.codec) else {
		return Err(format!("Unknown codec \"{}\"", req.codec));
	};
	// Never a codec the client did not say it decodes, and never another one than it asked
	// for: its decoder is armed for exactly this one.
	let decodes = req.decode_codecs.is_empty() || req.decode_codecs.iter().any(|d| Codec::from_wire(d) == Some(want));
	let Some(cc) = caps.codecs.iter().find(|c| c.codec == want).filter(|_| decodes) else {
		return Err(format!("This host cannot stream {}", want.wire()));
	};
	let even = |v: u32| (v & !1).max(2);
	let (mut w, mut h) = (req.width, req.height);
	if w == 0 || h == 0 {
		w = if opt.default_width == 0 { cc.max_width } else { opt.default_width };
		h = if opt.default_height == 0 { cc.max_height } else { opt.default_height };
	}
	let (w, h) = (even(w.min(cc.max_width)), even(h.min(cc.max_height)));
	// The highest rate the encoder offers that is not above the request; a request under
	// every choice gets the lowest.
	let top = cc.fps.iter().copied().max().unwrap_or(60);
	let fps = if req.fps == 0 {
		top
	} else {
		cc.fps
			.iter()
			.copied()
			.filter(|f| *f <= req.fps)
			.max()
			.or_else(|| cc.fps.iter().copied().min())
			.unwrap_or(top)
	};
	let ceiling = opt.max_kbps.max(MIN_KBPS);
	let kbps = if req.bitrate_kbps == 0 { opt.default_kbps } else { req.bitrate_kbps }.clamp(MIN_KBPS, ceiling);
	let rfi = req.rfi && cc.rfi;
	let hdr = req.hdr10 && cc.hdr;
	let key = VideoKey { codec: want, width: w, height: h, fps, rfi, hdr };
	let params = VideoParams { codec: want, width: w, height: h, fps, kbps, max_kbps: ceiling, rfi, hdr };
	Ok((key, params, cc.rfi_max_frames))
}

/// The stream summary for the client's stats panel, field for field as the desktop host writes it:
/// `codec · encoder · WxH · Nfps · N Mbit target[ · N.N ms encode]`. Clients read the fifth and
/// the sixth field as numbers.
fn stats_line(label: &str, kbps: u32, encode_ms: Option<f32>) -> String {
	let mbit = (kbps as f32 / 1000.0).round() as u32;
	match encode_ms {
		Some(ms) => format!("{label} · {mbit} Mbit target · {ms:.1} ms encode"),
		None => format!("{label} · {mbit} Mbit target"),
	}
}

fn codec_label(c: Codec) -> &'static str {
	match c {
		Codec::H264 => "H.264",
		Codec::H265 => "H.265",
		Codec::Av1 => "AV1",
	}
}

/// What the serve loop's handlers and the stream manager share.
struct Ctx {
	sid: u64,
	/// How to wake this host from rest (MAC, credential), for a trusted session only ([`sends_wake_info`]). Sent
	/// at each stream start: a client still busy with its connect handshake would drop it earlier.
	wake: Option<(String, u64)>,
	/// Its controls are blocked ([`crate::Host::set_blocked`]): no wake details then.
	blocked: Arc<AtomicBool>,
	pubkey: Option<[u8; 32]>,
	out: mpsc::Sender<DataMsg>,
	sender: SessionSender,
	kick: Arc<Notify>,
	cfg: Arc<ForwardCfg>,
	sent: Arc<MediaSendStats>,
	/// The open capture's shared state (keyframe requests, RFI) — `None` between streams.
	video: Mutex<Option<Arc<VideoShared>>>,
	nack_tx: Mutex<Option<mpsc::UnboundedSender<Vec<u16>>>>,
	/// This session has the stream (and so the input).
	owner: AtomicBool,
	/// Let in to watch only: its input is dropped, and it is told so with each stream.
	view_only: bool,
	/// Watching the stream another session runs (`BusyPolicy::Share`): with an input sink that takes
	/// several players it plays too.
	watching: AtomicBool,
	/// The player number this session got with its first input ([`NO_PLAYER`] before).
	player: AtomicU8,
	counters: Arc<StreamCounters>,
}

const NO_PLAYER: u8 = u8::MAX;

/// This session's player number, given with its first input: the owner of the stream takes 0 when it is free (the
/// console host seats player 0's devices in the user in front), any other session the lowest free one. `None` when
/// every number is taken.
fn player_for(host: &HostShared, ctx: &Ctx) -> Option<u8> {
	let p = ctx.player.load(Ordering::SeqCst);
	if p != NO_PLAYER {
		return Some(p);
	}
	let mut players = host.players.lock().unwrap();
	let i = if ctx.owner.load(Ordering::SeqCst) && players[0].is_none() { Some(0) } else { players.iter().position(Option::is_none) }?;
	players[i] = Some(ctx.sid);
	ctx.player.store(i as u8, Ordering::SeqCst);
	tracing::info!(session = ctx.sid, player = i, "a client plays");
	Some(i as u8)
}

/// Gives this session's player number back; the number it had.
fn free_player(host: &HostShared, ctx: &Ctx) -> Option<u8> {
	let p = ctx.player.swap(NO_PLAYER, Ordering::SeqCst);
	if p == NO_PLAYER {
		return None;
	}
	if let Some(slot) = host.players.lock().unwrap().get_mut(p as usize) {
		if *slot == Some(ctx.sid) {
			*slot = None;
		}
	}
	Some(p)
}

/// Feedback (rumble, DualSense output, haptics) for this session's player, while it owns or (with a sink that takes
/// several players) watches the stream.
fn spawn_feedback(host: &Arc<HostShared>, ctx: &Arc<Ctx>) -> tokio::task::JoinHandle<()> {
	let (h, c) = (host.clone(), ctx.clone());
	tokio::spawn(async move {
		let mut tick = tokio::time::interval(Duration::from_millis(h.options.feedback_poll_ms.max(1)));
		tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
		loop {
			let owner = c.owner.load(Ordering::SeqCst);
			if !owner && !c.watching.load(Ordering::SeqCst) {
				break;
			}
			tick.tick().await;
			// The owner drains even before its first input (a sink's early notices); a watcher once it played.
			let player = if owner { player_for(&h, &c) } else { Some(c.player.load(Ordering::SeqCst)).filter(|p| *p != NO_PLAYER) };
			let Some(player) = player else { continue };
			loop {
				let fb = h.input.lock().unwrap().feedback_for(player);
				match fb.map(Feedback::into_data) {
					Some(Ok(msg)) => c.say(msg),
					// Media (a DualSense's haptics): on the session like video and audio, dropped when it
					// cannot go now (late haptics are worse than missing ones).
					Some(Err(payload)) => {
						let _ = c.sender.send(&payload).await;
					}
					None => break,
				}
			}
		}
	})
}

impl Ctx {
	/// Queue a side-channel message for the client (dropped when the queue is full).
	fn say(&self, msg: DataMsg) {
		let _ = self.out.try_send(msg);
	}

	/// A stream error line on the client (`Stats("!…")`).
	fn say_error(&self, text: &str) {
		self.say(DataMsg::Stats(format!("!{text}")));
	}
}

/// The capture side of a session, owned by its manager task.
struct Streams {
	key: Option<VideoKey>,
	video: Option<VideoRun>,
	audio: Option<AudioRun>,
	/// The running audio is the uncompressed (L16) stream.
	audio_raw: bool,
	/// Held while this session has a capture open: there is one encoder.
	guard: Option<OwnedMutexGuard<()>>,
	tasks: Vec<tokio::task::JoinHandle<()>>,
	video_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
	audio_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
	ts: Arc<Mutex<TsClock>>,
	/// Where the last stream's sequence numbers ended.
	last_seq: Option<u16>,
	kbps: u32,
	info: Option<StreamInfo>,
	/// Watching another session's stream (BusyPolicy::Share).
	watching: bool,
	/// Woken when the owner this session watches leaves (see `Watcher::promote`).
	promote: Arc<tokio::sync::Notify>,
	/// This host's name and picture went to the client (once, with its first stream, as the desktop host does).
	introduced: bool,
}

/// Copies every packet of the owner's stream to the owner's forwarder and to every watcher's (video or audio).
fn tee(host: &Arc<HostShared>, owner: mpsc::UnboundedSender<Vec<u8>>, video: bool) -> mpsc::UnboundedSender<Vec<u8>> {
	let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
	let host = host.clone();
	tokio::spawn(async move {
		while let Some(p) = rx.recv().await {
			{
				let watchers = host.watchers.lock().unwrap();
				for w in watchers.values() {
					let _ = if video { w.video.send(p.clone()) } else { w.audio.send(p.clone()) };
				}
			}
			if owner.send(p).is_err() {
				break;
			}
		}
	});
	tx
}

impl Streams {
	fn new() -> Self {
		Self {
			key: None,
			video: None,
			audio: None,
			audio_raw: false,
			guard: None,
			tasks: Vec::new(),
			video_tx: None,
			audio_tx: None,
			ts: Arc::new(Mutex::new(TsClock::default())),
			last_seq: None,
			kbps: 0,
			info: None,
			watching: false,
			promote: Arc::new(tokio::sync::Notify::new()),
			introduced: false,
		}
	}

	/// Close the video capture and wait until it is closed.
	async fn stop_video(&mut self, host: &HostShared, ctx: &Ctx, reason: &str) {
		*ctx.video.lock().unwrap() = None;
		if ctx.owner.load(Ordering::SeqCst) {
			*host.live.lock().unwrap() = None;
		}
		self.key = None;
		if let Some(run) = self.video.take() {
			self.last_seq = Some(run.next_seq());
			let _ = tokio::task::spawn_blocking(move || run.stop_and_join()).await;
			if self.info.take().is_some() {
				(host.events)(HostEvent::StreamStopped { session: ctx.sid, reason: reason.to_string() });
			}
		}
	}

	async fn stop_audio(&mut self) {
		if let Some(run) = self.audio.take() {
			let _ = tokio::task::spawn_blocking(move || run.stop_and_join()).await;
		}
	}

	/// Make this session the stream's owner, taking it over or refusing as the policy says.
	async fn claim(&mut self, host: &Arc<HostShared>, ctx: &Arc<Ctx>) -> bool {
		if ctx.owner.load(Ordering::SeqCst) {
			return true;
		}
		match host.claim(ctx.sid, ctx.pubkey, ctx.kick.clone()) {
			Claim::Free => {}
			Claim::Busy => {
				if !host.options.busy.shares() {
					tracing::info!(session = ctx.sid, "stream request refused: another client is streaming");
					ctx.say_error("This host is streaming to another device");
				}
				return false;
			}
			Claim::TookOver(previous) => {
				tracing::info!(session = ctx.sid, "taking the stream over from the previous client");
				previous.notify_one();
			}
		}
		// The previous owner (if any) closes its capture first: one encoder.
		match tokio::time::timeout(TAKEOVER_WAIT, host.encoder.clone().lock_owned()).await {
			Ok(guard) => self.guard = Some(guard),
			Err(_) => {
				host.release(ctx.sid);
				ctx.say_error("The host's encoder is still busy");
				return false;
			}
		}
		ctx.owner.store(true, Ordering::SeqCst);
		// It watched before (the owner left): now it streams itself.
		if self.watching {
			host.watchers.lock().unwrap().remove(&ctx.sid);
			self.watching = false;
			ctx.watching.store(false, Ordering::SeqCst);
		}
		// Feedback (rumble, DualSense output) flows to the owner.
		self.tasks.push(spawn_feedback(host, ctx));
		true
	}

	/// Apply one stream request.
	async fn apply(&mut self, host: &Arc<HostShared>, ctx: &Arc<Ctx>, req: StreamReq) {
		// SECURITY: media goes only through the encrypted session. A request without it gets
		// no stream and an error line, never plaintext RTP (the desktop host's rule).
		if !req.media_over_session {
			tracing::warn!(session = ctx.sid, "stream request without media-over-session: refused");
			ctx.say_error("This host only streams inside the encrypted session; update the client");
			return;
		}
		let (key, params, rfi_max) = match resolve(host, &req) {
			Ok(r) => r,
			Err(why) => {
				tracing::warn!(session = ctx.sid, %why, "stream request refused");
				ctx.say_error(&why);
				return;
			}
		};
		if !self.claim(host, ctx).await {
			if host.options.busy.shares() {
				self.watch(host, ctx, &key);
			}
			return;
		}
		// Forwarder settings follow every request, also the live ones.
		let mode = if req.fec_rs {
			FEC_RS
		} else if req.fec {
			FEC_XOR
		} else {
			FEC_OFF
		};
		ctx.cfg.fec_mode.store(mode, Ordering::Relaxed);
		ctx.cfg.audio_fec.store(req.audio_fec, Ordering::Relaxed);

		let alive = self.video.as_ref().is_some_and(|v| !v.shared.finished());
		if alive && self.key.as_ref() == Some(&key) {
			// Only the rate (or something this host does not act on) changed: live, on the
			// same RTP stream.
			if params.kbps != self.kbps {
				let v = self.video.as_ref().expect("alive");
				if v.shared.set_bitrate(params.kbps) {
					self.kbps = params.kbps.min(v.shared.max_kbps);
					ctx.cfg.target_kbps.store(self.kbps, Ordering::Relaxed);
				} else {
					tracing::warn!(kbps = params.kbps, "the encoder refused the bitrate");
				}
			}
		} else {
			let audio = Self::audio_wanted(host, &req);
			self.restart_video(host, ctx, key, params, rfi_max, audio).await;
		}
		self.sync_audio(host, ctx, &req).await;
	}

	/// Who this host is, for the client's lists: its name and picture, once per session.
	fn introduce(&mut self, host: &HostShared, ctx: &Ctx) {
		if std::mem::replace(&mut self.introduced, true) {
			return;
		}
		ctx.say(DataMsg::PeerName(host.name.clone()));
		if let Some(picture) = &host.avatar {
			ctx.say(DataMsg::Avatar(picture.clone()));
		}
	}

	/// BusyPolicy::Share: this session watches the owner's stream (no capture of its own, no controls).
	fn watch(&mut self, host: &Arc<HostShared>, ctx: &Arc<Ctx>, key: &VideoKey) {
		let Some(live) = host.live.lock().unwrap().clone() else {
			ctx.say_error("The host's stream is starting; try again in a moment");
			return;
		};
		if live.codec != key.codec {
			ctx.say_error("Another device streams this host in another codec: choose automatic or the same codec to watch");
			return;
		}
		self.ensure_forwarders(host, ctx);
		host.watchers.lock().unwrap().insert(
			ctx.sid,
			crate::host::Watcher {
				video: self.video_tx.clone().expect("forwarders started"),
				audio: self.audio_tx.clone().expect("forwarders started"),
				promote: self.promote.clone(),
			},
		);
		// Its keyframe requests and loss reports go to the shared encoder; its pacer runs at the owner's rate.
		*ctx.video.lock().unwrap() = Some(live.video.clone());
		ctx.cfg.target_kbps.store(live.kbps, Ordering::Relaxed);
		live.video.request_keyframe();
		ctx.say(DataMsg::Stats(stats_line(&live.label, live.kbps, None)));
		self.introduce(host, ctx);
		// A sink that takes several players: the watcher plays on devices of its own (player 2, 3, ...).
		let plays = host.input.lock().unwrap().players();
		if !plays {
			ctx.say(DataMsg::InputUnavailable { reason: "view_only".into() });
		}
		ctx.say(DataMsg::DisplayRotation(0));
		if !self.watching {
			self.watching = true;
			ctx.watching.store(true, Ordering::SeqCst);
			if plays {
				self.tasks.push(spawn_feedback(host, ctx));
			}
			tracing::info!(session = ctx.sid, "watching the stream another device runs");
			(host.events)(HostEvent::StreamStarted { session: ctx.sid, stream: live.info.clone() });
		}
	}

	/// Whether this request gets audio: the client asked (`audio_port > 0` and
	/// `transmit_audio`, the desktop host's rule), the host has a source and transmits.
	fn audio_wanted(host: &HostShared, req: &StreamReq) -> bool {
		req.audio_port > 0 && req.transmit_audio && host.transmit_audio && host.audio.is_some()
	}

	async fn restart_video(
		&mut self,
		host: &Arc<HostShared>,
		ctx: &Arc<Ctx>,
		key: VideoKey,
		params: VideoParams,
		rfi_max: u32,
		audio: bool,
	) {
		self.stop_video(host, ctx, "restarting").await;
		let source = host.video.clone();
		let p = params.clone();
		let opened = tokio::task::spawn_blocking(move || source.open(&p)).await;
		let VideoStream { actual, reader, control, recovery_tag } = match opened {
			Ok(Ok(s)) => s,
			Ok(Err(e)) => {
				tracing::error!(session = ctx.sid, error = %e, "capture failed to open");
				ctx.say_error(&format!("The host could not start its capture: {e}"));
				(host.events)(HostEvent::Error(format!("capture failed to open: {e}")));
				return;
			}
			Err(_) => {
				ctx.say_error("The host's capture crashed while opening");
				return;
			}
		};
		if actual.codec != params.codec {
			tracing::error!(asked = ?params.codec, got = ?actual.codec, "the video source opened another codec");
			ctx.say_error("The host opened another codec than requested");
			drop(reader);
			return;
		}
		self.ensure_forwarders(host, ctx);
		let (err_ctx, err_host) = (ctx.clone(), host.clone());
		let start = VideoStart {
			reader,
			control,
			codec: actual.codec,
			rfi: key.rfi && actual.rfi,
			rfi_max_frames: rfi_max,
			recovery_tag,
			max_kbps: actual.max_kbps.max(1),
			// Far from the previous stream in sequence space: clients resync on the jump.
			first_seq: self.last_seq.map(|s| s.wrapping_add(RESTART_SEQ_JUMP)),
			ts: self.ts.clone(),
			out: if host.options.busy.shares() {
				tee(host, self.video_tx.clone().expect("forwarders started"), true)
			} else {
				self.video_tx.clone().expect("forwarders started")
			},
			counters: ctx.counters.clone(),
			on_error: Box::new(move |e| {
				tracing::error!(session = err_ctx.sid, error = %e, "capture failed");
				err_ctx.say_error(&format!("The host's capture stopped: {e}"));
				(err_host.events)(HostEvent::StreamStopped { session: err_ctx.sid, reason: e });
			}),
		};
		let run = match VideoRun::start(start) {
			Ok(r) => r,
			Err(e) => {
				ctx.say_error(&format!("The host could not start its read thread: {e}"));
				return;
			}
		};
		self.kbps = actual.kbps.min(actual.max_kbps.max(1));
		ctx.cfg.target_kbps.store(self.kbps, Ordering::Relaxed);
		*ctx.video.lock().unwrap() = Some(run.shared.clone());
		self.video = Some(run);
		self.key = Some(key);
		let caps = host.video.caps();
		// The encode summary for the client's stats panel, as the desktop host sends it.
		let label = format!("{} · {} · {}x{} · {}fps", codec_label(actual.codec), caps.encoder_label, actual.width, actual.height, actual.fps);
		ctx.say(DataMsg::Stats(stats_line(&label, self.kbps, None)));
		self.introduce(host, ctx);
		let live_label = label.clone();
		if ctx.view_only {
			// With the stream, when the client listens: why its controller does nothing (an
			// unknown reason reads "input unavailable").
			ctx.say(DataMsg::InputUnavailable { reason: "view_only".into() });
		}
		// The same line once a second with the bitrate of the moment and the encode time, while the
		// backend measures one. Ends with this stream.
		if let Some(run) = &self.video {
			let (shared, ctx) = (Arc::downgrade(&run.shared), ctx.clone());
			tokio::spawn(async move {
				let mut tick = tokio::time::interval(Duration::from_secs(1));
				tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
				loop {
					tick.tick().await;
					let Some(shared) = shared.upgrade().filter(|s| !s.ended()) else { break };
					if let Some(ms) = shared.take_encode_ms() {
						ctx.say(DataMsg::Stats(stats_line(&label, ctx.cfg.target_kbps.load(Ordering::Relaxed), Some(ms))));
					}
				}
			});
		}
		// The stream is upright.
		ctx.say(DataMsg::DisplayRotation(0));
		// HDR10: a source that gives no mastering metadata (the console's encoder does not) gets the HDR10 reference
		// levels, so the client maps the picture as it would a desktop host's.
		if actual.hdr {
			ctx.say(DataMsg::HdrMeta { sdr_white_nits: 203, peak_nits: 1000 });
		}
		if let Some((mac, credential)) = ctx.wake.as_ref().filter(|_| !ctx.blocked.load(Ordering::SeqCst)) {
			ctx.say(DataMsg::WakeInfo { mac: mac.clone(), credential: *credential, port: pulsar_core::wake::PS5_DDP_PORT });
		}
		if host.options.relative_mouse {
			ctx.say(DataMsg::PointerLock(true));
		}
		let info = StreamInfo {
			codec: actual.codec,
			width: actual.width,
			height: actual.height,
			fps: actual.fps,
			kbps: self.kbps,
			rfi: actual.rfi,
			audio,
		};
		tracing::info!(session = ctx.sid, ?info, "stream started");
		self.info = Some(info.clone());
		if host.options.busy.shares() {
			*host.live.lock().unwrap() = Some(crate::host::LiveStream {
				video: self.video.as_ref().expect("started").shared.clone(),
				codec: actual.codec,
				kbps: self.kbps,
				label: live_label,
				info: info.clone(),
			});
			// The watchers that were there: a keyframe to start the new stream on.
			if !host.watchers.lock().unwrap().is_empty() {
				if let Some(v) = &self.video {
					v.shared.request_keyframe();
				}
			}
		}
		(host.events)(HostEvent::StreamStarted { session: ctx.sid, stream: info });
	}

	/// Spawn the session's two forwarders on the first stream.
	fn ensure_forwarders(&mut self, host: &Arc<HostShared>, ctx: &Arc<Ctx>) {
		if self.video_tx.is_some() {
			return;
		}
		let (vtx, vrx) = mpsc::unbounded_channel();
		let (ntx, nrx) = mpsc::unbounded_channel();
		let (atx, arx) = mpsc::unbounded_channel();
		*ctx.nack_tx.lock().unwrap() = Some(ntx);
		self.tasks.push(tokio::spawn(forward_video(
			ctx.sender.clone(),
			vrx,
			nrx,
			ctx.cfg.clone(),
			ctx.sent.clone(),
			host.options.pacing,
			host.drop_filter.clone(),
		)));
		self.tasks.push(tokio::spawn(forward_audio(ctx.sender.clone(), arx, ctx.cfg.clone(), host.drop_filter.clone())));
		self.video_tx = Some(vtx);
		self.audio_tx = Some(atx);
	}

	/// Start or stop the audio as the request and the host's settings say.
	async fn sync_audio(&mut self, host: &Arc<HostShared>, ctx: &Arc<Ctx>, req: &StreamReq) {
		let wanted = Self::audio_wanted(host, req) && self.video.is_some();
		// Uncompressed audio for a client that asked, from a source that has it; Opus otherwise
		// (the desktop host's rule: a host that cannot send raw sends Opus).
		let raw = req.audio_quality == AudioQuality::Raw && host.audio.as_ref().is_some_and(|a| a.has_raw());
		if self.audio.is_some() && (!wanted || raw != self.audio_raw) {
			self.stop_audio().await;
		}
		let Some(src) = host.audio.as_ref().filter(|_| wanted && self.audio.is_none()) else { return };
		let src = src.clone();
		match tokio::task::spawn_blocking(move || if raw { src.open_raw() } else { src.open() }).await {
			Ok(Ok(reader)) => {
				self.ensure_forwarders(host, ctx);
				let out = self.audio_tx.clone().expect("forwarders started");
				let out = if host.options.busy.shares() { tee(host, out, false) } else { out };
				match AudioRun::start(reader, raw, out) {
					Ok(run) => {
						self.audio = Some(run);
						self.audio_raw = raw;
					}
					Err(e) => tracing::warn!(error = %e, "audio read thread failed to start"),
				}
			}
			Ok(Err(e)) => tracing::warn!(error = %e, "audio source failed to open: streaming without audio"),
			Err(_) => {}
		}
	}

	/// The session is over: close everything, give the stream and the input back.
	async fn shutdown(&mut self, host: &Arc<HostShared>, ctx: &Arc<Ctx>) {
		host.watchers.lock().unwrap().remove(&ctx.sid);
		if ctx.owner.load(Ordering::SeqCst) {
			*host.live.lock().unwrap() = None;
		}
		let was_owner = ctx.owner.swap(false, Ordering::SeqCst);
		ctx.watching.store(false, Ordering::SeqCst);
		self.stop_video(host, ctx, "session ended").await;
		self.stop_audio().await;
		for t in self.tasks.drain(..) {
			t.abort();
		}
		*ctx.nack_tx.lock().unwrap() = None;
		// Its devices go (a sink with one player: the owner's, as before).
		let player = free_player(host, ctx);
		{
			let mut input = host.input.lock().unwrap();
			match player {
				Some(p) if was_owner || input.players() => input.release_player(p),
				None if was_owner => input.release_all(),
				_ => {}
			}
		}
		if was_owner {
			host.release(ctx.sid);
		}
		// Last: the next owner may open the encoder now.
		self.guard = None;
		// A device that watched takes the stream over (the oldest session first), instead of being left
		// without a picture until it asks again.
		if was_owner {
			let next = host.watchers.lock().unwrap().iter().min_by_key(|(sid, _)| **sid).map(|(sid, w)| (*sid, w.promote.clone()));
			if let Some((sid, promote)) = next {
				tracing::info!(session = sid, "the owner left: a watching device takes the stream over");
				promote.notify_one();
			}
		}
	}
}

async fn manage_streams(host: Arc<HostShared>, ctx: Arc<Ctx>, mut requests: mpsc::UnboundedReceiver<StreamReq>) {
	let mut streams = Streams::new();
	let promote = streams.promote.clone();
	// The client's last request: asked again when the owner this session watches leaves.
	let mut last: Option<StreamReq> = None;
	loop {
		tokio::select! {
			next = requests.recv() => {
				let Some(mut req) = next else { break };
				// Only the newest queued request matters (a controller's steps can pile up behind a
				// slow capture open).
				while let Ok(newer) = requests.try_recv() {
					req = newer;
				}
				last = Some(req.clone());
				streams.apply(&host, &ctx, req).await;
			}
			_ = promote.notified() => {
				if let (true, Some(req)) = (streams.watching, last.clone()) {
					streams.apply(&host, &ctx, req).await;
				}
			}
		}
	}
	streams.shutdown(&host, &ctx).await;
}

/// The client's stats window → the parity ratio and the pacer's loss signal (the desktop
/// host's `on_stats`).
fn make_on_stats(ctx: Arc<Ctx>, policy: FecPolicy) -> Box<dyn FnMut(ClientStats) + Send> {
	let mut control = HostFecControl::new(policy, &ctx.sent, Instant::now());
	ctx.cfg.fec_milli.store(fec_policy::ratio_milli(control.policy().ratio()), Ordering::Relaxed);
	Box::new(move |cs: ClientStats| {
		let step = control.on_stats(&cs, &ctx.sent, Instant::now());
		let (sent, ratio) = (step.sent, step.ratio);
		let policy = control.policy();
		// The pacer learns from it whether its boosted drains are being dropped.
		let word =
			pulsar_core::adapt::pacer::next_loss_word(ctx.cfg.pace_loss.load(Ordering::Relaxed), step.raw_loss_permille);
		ctx.cfg.pace_loss.store(word, Ordering::Relaxed);
		ctx.cfg.fec_milli.store(step.ratio_milli, Ordering::Relaxed);
		tracing::debug!(
			session = ctx.sid,
			loss_pct = cs.loss * 100.0,
			raw_loss_pct = policy.last_raw_loss() * 100.0,
			rtt = cs.rtt_ms,
			kbps = cs.kbps,
			nack_sent = cs.nack_sent,
			nack_ok = cs.nack_ok,
			fec_ok = cs.fec_ok,
			fec_pct = ratio * 100.0,
			video_pkts = sent.video_pkts,
			parity_pkts = sent.parity_pkts,
			rtx_pkts = sent.rtx_pkts,
			"client stats"
		);
	})
}

/// The peer as the events name it (its relay ID, else its address), and its address.
async fn peer_label(session: &Session) -> (String, Option<IpAddr>) {
	let addr = session.peer_addr().await;
	let label = if session.peer().0 != 0 {
		session.peer().grouped()
	} else {
		addr.map(|a| a.to_string()).unwrap_or_else(|| "?".into())
	};
	(label, addr.map(|a| a.ip()))
}

/// Whether a session gets the host's wake details ([`crate::HostExtras::wake_info`]): a device that proved itself
/// (paired, the password, the one-time password) and may control the host. Not one let in by unattended access, an
/// approval on the host's screen or a reconnect grace, and never a view-only one.
fn sends_wake_info(via: crate::config::AuthVia, view_only: bool) -> bool {
	use crate::config::AuthVia;
	!view_only && matches!(via, AuthVia::Paired | AuthVia::Password | AuthVia::OneTime)
}

/// Serve one incoming session from the gate to its teardown.
pub(crate) async fn run(host: Arc<HostShared>, mut session: Session) {
	let sid = session.id();
	let began = Instant::now();
	let (peer, peer_ip) = peer_label(&session).await;
	let pubkey = session.peer_pubkey().await;
	let first = match crate::auth::Gate::first_message(&mut session).await {
		Ok(first) => first,
		Err(reason) => {
			tracing::info!(%peer, reason, "client not let in");
			(host.events)(HostEvent::SessionRejected { peer, reason });
			return;
		}
	};
	// Known from the first message on, not before.
	let peer_pq = session.peer_pq_key().await;
	let device = pubkey.map(|k| (k, peer_pq));
	let paired = match (&host.pairing, &device) {
		(Some(path), Some(d)) => crate::pairing::is_paired(path, d),
		_ => false,
	};
	// Whom its wrong guesses count against: a device this host knows by its key, else its ID or address.
	let known = device.filter(|d| host.pairing.as_ref().is_some_and(|path| crate::pairing::is_known(path, d)));
	let src = Source::new(known.map(|(k, _)| k), session.peer().0, peer_ip);
	let judged = host.judge(device.as_ref());
	let policy = &judged.policy;
	let (via, view_only) = match host.gate.admit(first, &mut session, &peer, &src, policy, paired, judged.preauthorized).await {
		Ok(v) => v,
		Err(reason) => {
			tracing::info!(%peer, reason, "client not let in");
			(host.events)(HostEvent::SessionRejected { peer, reason });
			return;
		}
	};
	// It proved a lasting secret: from now on it has a guess budget of its own.
	if let (Some(path), Some(key)) = (&host.pairing, &pubkey) {
		if via == crate::config::AuthVia::Password || policy.needs_totp(via) {
			crate::pairing::note_known(path, key);
		}
	}
	let relayed = !matches!(session.live_transport().await, Transport::Direct);
	// "Start new connections without control": its controls start blocked until the host's user gives them
	// (`Host::set_blocked`). So does a device whose controls are blocked when it connects again unasked, and a
	// paired one however it came in.
	let unasked = matches!(via, crate::config::AuthVia::PreAuth | crate::config::AuthVia::Unattended | crate::config::AuthVia::Paired);
	let wake = if sends_wake_info(via, view_only) { host.wake_info.as_ref().and_then(|f| f()) } else { None };
	let wake_msg = wake.as_ref().map(|(mac, credential)| DataMsg::WakeInfo {
		mac: mac.clone(),
		credential: *credential,
		port: pulsar_core::wake::PS5_DDP_PORT,
	});
	let (out_tx, out_rx) = mpsc::channel::<DataMsg>(256);
	let kick = Arc::new(Notify::new());
	// A watcher proved nothing: it gives no grace to the next connect.
	let graced = device.filter(|_| !view_only);
	let listed = crate::pairing::list_session(host.pairing.as_deref(), pubkey.as_ref(), |by_user| {
		// Taken off the paired list while it was being let in.
		if pubkey.is_some_and(|k| host.revoked_since(&k, began)) {
			return Err("its pairing was removed");
		}
		if !host.enter(sid, graced, via, &judged) {
			return Err("its access ended meanwhile");
		}
		let inherited = by_user || (unasked && pubkey.is_some_and(|k| host.keeps_blocked(&k)));
		if let Some(k) = pubkey.filter(|_| !unasked && !view_only) {
			host.note_blocked(&k, false);
		}
		let blocked = Arc::new(AtomicBool::new(!view_only && (host.start_view_only.load(Ordering::SeqCst) || inherited)));
		host.links.lock().unwrap().insert(sid, crate::host::Link { out: out_tx.clone(), key: pubkey, blocked: blocked.clone(), wake: wake_msg });
		host.sessions.lock().unwrap().insert(sid, kick.clone());
		Ok(blocked)
	});
	let blocked = match listed {
		Ok(b) => b,
		Err(reason) => {
			tracing::info!(%peer, reason, "client not let in");
			let _ = service::send_bye_via(&session.sender()).await;
			(host.events)(HostEvent::SessionRejected { peer, reason });
			return;
		}
	};
	let info = PeerInfo {
		session: sid,
		peer: peer.clone(),
		name: String::new(),
		transport: if relayed { "relay" } else { "direct" },
		view_only,
		blocked: blocked.load(Ordering::SeqCst),
	};
	tracing::info!(%peer, ?via, view_only, transport = info.transport, "client connected");
	if via == crate::config::AuthVia::Paired {
		if let (Some(path), Some(d)) = (&host.pairing, &device) {
			crate::pairing::touch(path, d);
		}
	}
	(host.events)(HostEvent::SessionStarted { peer: info, via });

	let ctx = Arc::new(Ctx {
		sid,
		wake,
		blocked: blocked.clone(),
		pubkey,
		out: out_tx,
		sender: session.sender(),
		kick: kick.clone(),
		cfg: Arc::new(ForwardCfg::default()),
		sent: Arc::new(MediaSendStats::default()),
		video: Mutex::new(None),
		nack_tx: Mutex::new(None),
		owner: AtomicBool::new(false),
		view_only,
		watching: AtomicBool::new(false),
		player: AtomicU8::new(NO_PLAYER),
		counters: host.counters.clone(),
	});
	// A session that crosses the internet starts WITH parity: its first losses would
	// otherwise cost a keyframe before the first stats window could turn parity on.
	let policy = FecPolicy::new(host.options.fec_from_start.unwrap_or(fec_policy::starts_on_wan(relayed, peer_ip)));

	let (req_tx, req_rx) = mpsc::unbounded_channel::<StreamReq>();
	let manager = tokio::spawn(manage_streams(host.clone(), ctx.clone(), req_rx));

	let reason = {
		// Files, the clipboard, launching and pairing unasked need control, like input does. Read per message.
		let allowed = {
			let blocked = blocked.clone();
			move || !view_only && !blocked.load(Ordering::SeqCst)
		};
		let handlers = DataHandlers {
			outbound: Some(out_rx),
			game_art: Box::new({
				let games = host.games.clone();
				move |id: &str| games.as_ref().map(|g| g.art(id)).unwrap_or_default()
			}),
			stream_caps: Box::new({
				let host = host.clone();
				move || stream_caps(&host)
			}),
			on_nack: Box::new({
				let ctx = ctx.clone();
				move |seqs: Vec<u16>| {
					// MediaNack([0]) is the keyframe request.
					if seqs.contains(&0) {
						if let Some(v) = ctx.video.lock().unwrap().as_ref() {
							v.request_keyframe();
						}
					}
					if let Some(tx) = ctx.nack_tx.lock().unwrap().as_ref() {
						let _ = tx.send(seqs);
					}
				}
			}),
			// Never a keyframe for a hole report: the client asks itself when its repair failed.
			on_rfi: Some(Box::new({
				let ctx = ctx.clone();
				move |first: u16, last: u16| {
					if let Some(v) = ctx.video.lock().unwrap().as_ref() {
						v.on_rfi(first, last);
					}
				}
			})),
			on_stats: make_on_stats(ctx.clone(), policy),
			on_pair: crate::pairing::on_pair(
				host.pairing.clone(),
				peer.clone(),
				device,
				if view_only { None } else { Some(via) },
				allowed.clone(),
				{
					let host = host.clone();
					move || pubkey.is_some_and(|k| host.take_noted(&k))
				},
				ctx.out.clone(),
				{
					let (host, peer) = (host.clone(), peer.clone());
					Box::new(move |name| {
						host.gate.ask(crate::config::ApprovalRequest {
							peer: peer.clone(),
							source: src.clone(),
							tried_password: false,
							pairing: Some(name),
						})
					})
				},
			),
			on_peer_name: Box::new({
				let host = host.clone();
				move |name: String| (host.events)(HostEvent::PeerName { session: sid, name })
			}),
			on_chat: Box::new({
				let host = host.clone();
				move |text: String| (host.events)(HostEvent::Chat { session: sid, text })
			}),
			on_clipboard: Box::new({
				let (host, allowed) = (host.clone(), allowed.clone());
				move |text: String| {
					if allowed() {
						(host.events)(HostEvent::Clipboard { session: sid, text });
					}
				}
			}),
			on_file: Box::new({
				let (host, ctx, allowed) = (host.clone(), ctx.clone(), allowed.clone());
				// Read per message: a file that loses control half way lacks pieces, and one without a start is none.
				// Not checked here that a piece has a start: datagrams change places, so it may come right behind.
				move |msg: DataMsg| {
					if allowed() {
						(host.events)(HostEvent::File { session: sid, msg });
					} else if matches!(msg, DataMsg::FileBegin { .. }) {
						tracing::info!(session = sid, "file refused: this client has no control");
						crate::files::refuse_upload(&ctx.out);
					}
				}
			}),
			on_fs: match host.files.clone() {
				Some(roots) => Box::new(crate::files::on_fs(roots, ctx.out.clone(), allowed.clone())),
				None => Box::new(|_| {}),
			},
			..DataHandlers::default()
		};
		let on_stream = move |req: StreamReq, _addr| {
			let _ = req_tx.send(req);
		};
		let on_input = {
			let (host, ctx) = (host.clone(), ctx.clone());
			move |ev| {
				// Input belongs to the client that has the stream, unless it was let in to watch; with a sink that
				// takes several players also to the sessions that watch it, each on devices of its own.
				if view_only || blocked.load(Ordering::SeqCst) {
					return;
				}
				let owner = ctx.owner.load(Ordering::SeqCst);
				if !owner && !(ctx.watching.load(Ordering::SeqCst) && host.input.lock().unwrap().players()) {
					return;
				}
				if let Some(p) = player_for(&host, &ctx) {
					let mut input = host.input.lock().unwrap();
					// Blocked meanwhile: `Host::set_blocked` released this player's input under this lock.
					if blocked.load(Ordering::SeqCst) {
						return;
					}
					input.handle_from(p, &ev);
				}
			}
		};
		let launcher = host.games.clone();
		// A client asking for the game list has not streamed yet: tell it who this host is (name and
		// picture) right away, so its launcher shows the host's picture before any stream.
		let list_games = {
			let (host, ctx) = (host.clone(), ctx.clone());
			move || {
				ctx.say(DataMsg::PeerName(host.name.clone()));
				if let Some(picture) = &host.avatar {
					ctx.say(DataMsg::Avatar(picture.clone()));
				}
				host.games.as_ref().map(|g| g.list()).unwrap_or_default()
			}
		};
		let on_launch = move |id: String| {
			if !allowed() {
				tracing::info!(session = sid, "launch refused: this client has no control");
				return;
			}
			if let Some(g) = &launcher {
				g.launch(&id);
			}
		};
		let serve = service::serve_with(session, list_games, on_launch, on_stream, on_input, handlers);
		tokio::pin!(serve);
		tokio::select! {
			_ = &mut serve => "client left",
			_ = kick.notified() => {
				// Told while the session is still alive (over a relay the client would
				// otherwise only notice through its silence watchdog).
				let _ = service::send_bye_via(&ctx.sender).await;
				"disconnected by the host"
			}
		}
		// The serve future (and with it the session and the request channel) drops here.
	};
	host.sessions.lock().unwrap().remove(&sid);
	host.links.lock().unwrap().remove(&sid);
	if let Some(d) = graced {
		host.leave(sid, &d);
	}
	// The manager sees its channel close, closes the capture and releases the input.
	if tokio::time::timeout(Duration::from_secs(10), manager).await.is_err() {
		tracing::warn!(session = sid, "stream teardown timed out");
	}
	tracing::info!(%peer, reason, "client disconnected");
	(host.events)(HostEvent::SessionEnded { session: sid, reason });
}

impl BusyPolicy {
	pub(crate) fn takes_over(self) -> bool {
		matches!(self, BusyPolicy::Takeover)
	}

	pub(crate) fn shares(self) -> bool {
		matches!(self, BusyPolicy::Share)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_stats_line_has_the_desktop_hosts_fields() {
		assert_eq!(stats_line("H.265 · ps5 · 1920x1080 · 60fps", 29_600, None), "H.265 · ps5 · 1920x1080 · 60fps · 30 Mbit target");
		let line = stats_line("H.265 · ps5 · 1920x1080 · 60fps", 14_000, Some(11.74));
		assert_eq!(line, "H.265 · ps5 · 1920x1080 · 60fps · 14 Mbit target · 11.7 ms encode");
		// What the desktop client's overlay does with it.
		let parts: Vec<&str> = line.split(" · ").collect();
		assert_eq!(parts[4].split_whitespace().next().unwrap().parse::<f32>().unwrap(), 14.0);
		assert_eq!(parts[5].split_whitespace().next().unwrap().parse::<f32>().unwrap(), 11.7);
	}

	#[test]
	fn wake_details_go_to_trusted_controllers_only() {
		use crate::config::AuthVia;
		for via in [AuthVia::Paired, AuthVia::Password, AuthVia::OneTime] {
			assert!(sends_wake_info(via, false), "{via:?}");
			assert!(!sends_wake_info(via, true), "{via:?} view-only");
		}
		for via in [AuthVia::Unattended, AuthVia::Operator, AuthVia::PreAuth] {
			assert!(!sends_wake_info(via, false), "{via:?}");
		}
	}

	#[test]
	fn the_engine_features_keep_the_encrypted_path() {
		let f = engine_features();
		assert!(media::encrypted_media(&f), "clients refuse a host without mos");
		assert!(f.iter().any(|x| x == media::FEAT_NACK), "without nack clients cannot ask for a keyframe");
	}
}
