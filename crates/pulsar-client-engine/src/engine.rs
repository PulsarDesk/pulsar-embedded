//! Connect, authenticate, request the stream, and the session's receive loop.
//!
//! The flow and the loop are the Pulsar mobile client's (`pulsar-mobile/mobile/src/client.rs`
//! `connect_host`), which shares its repair and adaptation logic with the desktop client
//! through pulsar-core: `adapt::repair::RepairTracker` (gaps → reorder / FEC wait → NACK →
//! re-NACK → write-off, the FEC decoders, the window the controller runs on),
//! `adapt::pong::PongMatcher` (RTT from id-less Pongs), `adapt::Controller` (the bitrate) and
//! `audio::AudioRepair`. Nothing of that is re-implemented here; this module is the wiring,
//! minus the app's UI and decoder plumbing.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pulsar_core::adapt::caps::{auto_cap_kbps, path_cap_kbps};
use pulsar_core::adapt::hdr::hdr_possible;
use pulsar_core::adapt::pong::PongMatcher;
use pulsar_core::adapt::recovery::{flip_recovery, rfi_reach};
use pulsar_core::adapt::repair::{rtp_timestamp, FrameClock, KeyframePacer, RepairTracker, KF_GAP_MAX, KF_GAP_MAX_FROZEN, REPAIR_SWEEP_MS};
use pulsar_core::adapt::{self, Controller};
use pulsar_core::audio::{AudioRepair, Repaired};
use pulsar_core::proto::{DeviceId, DEFAULT_RELAY_PORT};
use pulsar_core::service::{self, media, ClientStats, DataMsg, HostAuth, InputEvent, QualityPref, StreamReq};
use pulsar_core::transfer::Transfers;
use pulsar_core::{ConnError, Identity, Node, RelayCreds, Session, SessionSender, Transport};
use pulsar_rtp::{parse_audio, Codec, VideoReceiver};
use tokio::sync::mpsc;

use crate::types::{
	AudioFrame, ClientConfig, ClientError, ClientEvent, ConnectParams, EndReason, MediaSink, SessionInfo, Stats, Target,
	VideoFrame,
};

/// How long the host may take for a verdict after an attempt was (re)sent.
const AUTH_TIMEOUT: Duration = Duration::from_secs(30);
/// The access request is one datagram: say it again this often until the host answers
/// (the desktop client's cadence: fast for the empty probe, slower for a password offer).
const PROBE_RESEND: Duration = Duration::from_millis(800);
const OFFER_RESEND: Duration = Duration::from_secs(3);
/// The capability query's limit.
const CAPS_TIMEOUT: Duration = Duration::from_secs(5);
/// The adaptive controller's window.
const ABR_TICK: Duration = Duration::from_millis(2000);
/// After a re-request that rebuilds the host's encoder the next windows are not judged.
const SWITCH_QUIET: Duration = Duration::from_millis(2500);
/// Nothing from the host for this long = it is gone (its own limit for us is 6 s).
const HOST_SILENCE_TIMEOUT: Duration = Duration::from_secs(8);
/// How long an audio hole waits for a reordered packet or its parity.
const AUDIO_HOLD: Duration = Duration::from_millis(20);
/// Pad state is repeated this often: hosts hold the last state, so a lost datagram must heal.
const PAD_RESEND: Duration = Duration::from_secs(1);

/// What the app can tell a running session.
pub(crate) enum Cmd {
	/// Leave (send `Bye`).
	Stop,
	/// The decoder lost its state: drop until a keyframe and ask for one.
	Keyframe,
	/// Fixed bitrate from now on (0 = back to automatic).
	Bitrate(u32),
	/// A side-channel message for the host.
	Data(DataMsg),
	/// Another of the host's displays, on the same session (the host restreams; no reconnect).
	Display(u32),
	/// New picture / sound settings, on the same session (the host restreams; no reconnect).
	Restream(crate::types::Restream),
}

/// Resolve `host[:port]` (the default relay port is implied), IPv4 first.
pub async fn resolve_relay(relay: &str) -> Option<SocketAddr> {
	let s = relay.trim();
	if s.is_empty() {
		return None;
	}
	let with_port = if pulsar_core::config::split_relay_port(s).is_some() {
		s.to_string()
	} else {
		format!("{s}:{DEFAULT_RELAY_PORT}")
	};
	if let Ok(addr) = with_port.parse::<SocketAddr>() {
		return Some(addr);
	}
	let resolved: Vec<SocketAddr> = tokio::net::lookup_host(&with_port).await.ok()?.collect();
	resolved.iter().copied().find(SocketAddr::is_ipv4).or_else(|| resolved.first().copied())
}

fn transport_str(t: Transport) -> &'static str {
	match t {
		Transport::Direct => "direct",
		Transport::Relay => "relay",
	}
}

/// The access handshake (spec section 4.1). An attempt that ends without access says goodbye: a prompt
/// the host shows for it (Allow / Deny) closes at once instead of waiting for nobody.
async fn authenticate(sess: &mut Session, p: &ConnectParams) -> Result<(), ClientError> {
	let result = auth_exchange(sess, p).await;
	if result.is_err() {
		let _ = service::send_bye(sess).await;
	}
	result
}

/// What came while waiting in [`auth_exchange`].
enum AuthWake {
	Host(Result<HostAuth, tokio::time::error::Elapsed>),
	Typed(Option<String>),
	Cancelled,
}

async fn auth_exchange(sess: &mut Session, p: &ConnectParams) -> Result<(), ClientError> {
	let send = |e: ConnError| match e {
		ConnError::PeerOutdated => ClientError::HostOutdated,
		e => ClientError::Connect(e),
	};
	service::send_auth(sess, &p.password).await.map_err(send)?;
	let resend = if p.password.is_empty() { PROBE_RESEND } else { OFFER_RESEND };
	let mut deadline = Instant::now() + AUTH_TIMEOUT;
	// Set once the host said "password needed" to a client without one: wait for its user.
	let mut approval_until: Option<Instant> = None;
	let mut answered = false;
	let mut totp_sent = false;
	// With a live prompt: a real password is on its way (its refusal is "wrong"), the user was asked.
	let mut password_sent = !p.password.is_empty();
	let mut asked = false;
	// Empty probes sent while waiting whose answers have not come yet: such an answer is no verdict on a
	// password typed meanwhile (every attempt gets one answer, in order).
	let mut probes: u32 = 0;
	loop {
		let limit = approval_until.unwrap_or(deadline);
		let now = Instant::now();
		if now >= limit {
			return Err(if approval_until.is_some() { ClientError::PasswordRequired } else { ClientError::Timeout("authentication") });
		}
		// Until the host answered at all, the request (or its answer) may simply be lost.
		let step = if answered { OFFER_RESEND } else { resend };
		let wait = step.min(limit.saturating_duration_since(now));
		let wake = {
			let typed = async {
				match &p.prompt {
					Some(pr) => pr.passwords.lock().await.recv().await,
					None => std::future::pending().await,
				}
			};
			let cancelled = async {
				match &p.cancel {
					Some(c) => c.notified().await,
					None => std::future::pending().await,
				}
			};
			tokio::select! {
				r = tokio::time::timeout(wait, service::recv_host_auth(sess)) => AuthWake::Host(r),
				pw = typed => AuthWake::Typed(pw),
				_ = cancelled => AuthWake::Cancelled,
			}
		};
		let reply = match wake {
			AuthWake::Cancelled => return Err(ClientError::Cancelled),
			AuthWake::Typed(None) => continue,
			AuthWake::Typed(Some(pw)) => {
				service::send_auth(sess, &pw).await.map_err(send)?;
				password_sent = true;
				continue;
			}
			AuthWake::Host(r) => r,
		};
		match reply {
			Err(_) => {
				if !totp_sent {
					// Still waiting (for the host, or for its user): say it again. While a
					// prompt is open on the host the empty probe keeps the request alive.
					let again = if approval_until.is_some() { "" } else { p.password.as_str() };
					service::send_auth(sess, again).await.map_err(send)?;
					if again.is_empty() && p.prompt.is_some() {
						probes += 1;
					}
				}
			}
			Ok(HostAuth::Ok) => return Ok(()),
			Ok(HostAuth::Denied) | Ok(HostAuth::Gone) => return Err(ClientError::Denied),
			Ok(HostAuth::Other) => {}
			Ok(HostAuth::NeedPassword) if p.prompt.is_some() => {
				answered = true;
				// The password sent was refused, or the host asks for the first time: say so once; the empty
				// probes that keep the request alive meanwhile are asked again and again, and say nothing new.
				let wrong = if probes > 0 {
					probes -= 1;
					false
				} else {
					std::mem::take(&mut password_sent)
				};
				if wrong || !asked {
					let what = if wrong { crate::types::PROMPT_WRONG } else { crate::types::PROMPT_NEEDED };
					if let Some(pr) = &p.prompt {
						pr.asks.store(what, std::sync::atomic::Ordering::SeqCst);
					}
					asked = true;
					approval_until = Some(Instant::now() + p.approval_wait.max(Duration::from_secs(5)));
				}
			}
			Ok(HostAuth::NeedPassword) => {
				answered = true;
				if !p.password.is_empty() {
					return Err(ClientError::WrongPassword);
				}
				if p.approval_wait.is_zero() {
					return Err(ClientError::PasswordRequired);
				}
				if approval_until.is_none() {
					approval_until = Some(Instant::now() + p.approval_wait);
				}
			}
			Ok(HostAuth::NeedTotp(retry)) => {
				answered = true;
				if p.totp.is_empty() {
					return Err(ClientError::TotpRequired);
				}
				if retry && totp_sent {
					return Err(ClientError::WrongTotp);
				}
				service::send_totp(sess, &p.totp).await.map_err(send)?;
				totp_sent = true;
				approval_until = None;
				deadline = Instant::now() + AUTH_TIMEOUT;
			}
		}
	}
}

/// The codec to ask for: the caller's pick when the host has it, else the host's best one the
/// caller decodes.
fn pick_codec(host: &[String], want: Option<Codec>, decode: &[Codec]) -> Option<Codec> {
	let host: Vec<Codec> = host.iter().filter_map(|c| Codec::from_wire(c)).collect();
	let decodes = |c: Codec| decode.is_empty() || decode.contains(&c);
	match want {
		Some(c) => (host.contains(&c) && decodes(c)).then_some(c),
		None => host.into_iter().find(|c| decodes(*c)),
	}
}

fn has(features: &[String], f: &str) -> bool {
	features.iter().any(|x| x == f)
}

/// A session's transfers; the app is told when they are over, however the session ends.
struct CopySession {
	transfers: Transfers,
	on_session: crate::types::OnCopySession,
}

impl Drop for CopySession {
	fn drop(&mut self) {
		(self.on_session)(None);
	}
}

/// Everything the receive loop owns.
pub(crate) struct Running {
	sess: Session,
	// Keeps the node (its socket, receive loop and relay registration) alive.
	_node: Arc<Node>,
	sender: SessionSender,
	/// Copying files, next to the stream.
	transfers: Option<CopySession>,
	sink: Box<dyn MediaSink>,
	cmds: mpsc::UnboundedReceiver<Cmd>,
	stats_out: Arc<Mutex<Stats>>,
	stats: Stats,
	started: Instant,
	requested_at: Instant,
	params: ConnectParams,
	req: StreamReq,
	codec: Codec,
	/// The host's codecs and whether it does HDR10 (for a codec / HDR change on the session).
	host_codecs: Vec<String>,
	host_hdr: bool,
	host_raw: bool,
	host_nack: bool,
	ctl: Controller,
	direct_cap: u32,
	on_relay: bool,
}

/// The handles [`crate::Client`] keeps.
pub(crate) struct Connected {
	pub info: SessionInfo,
	pub cmds: mpsc::UnboundedSender<Cmd>,
	pub sender: SessionSender,
	pub stats: Arc<Mutex<Stats>>,
	pub task: tokio::task::JoinHandle<()>,
	pub input: mpsc::UnboundedSender<InputEvent>,
}

/// Connect and start the session. Returns once the stream was requested.
pub(crate) async fn connect(cfg: &ClientConfig, p: ConnectParams, sink: Box<dyn MediaSink>) -> Result<Connected, ClientError> {
	let started = Instant::now();
	let relay = resolve_relay(&cfg.relay).await.ok_or_else(|| ClientError::BadRelay(cfg.relay.clone()))?;
	let identity = match &cfg.identity_path {
		Some(path) => Identity::load_or_create(path),
		None => Identity::generate(),
	};
	let creds = RelayCreds { key: cfg.relay_key.clone(), password: cfg.relay_password.clone(), totp: cfg.relay_totp.clone() };
	let local: SocketAddr = ([0, 0, 0, 0], cfg.node_port).into();
	let node = Node::bind_with_identity_creds(local, relay, cfg.network_mode, cfg.name.clone(), identity, creds)
		.await
		.map_err(ClientError::Bind)?;
	node.set_port_mapping(cfg.port_mapping);

	// An ID needs the relay; a direct address does not (registering is then only for our
	// own ID, which the host shows).
	let my_id = match p.target {
		Target::Id(_) => Some(node.register().await.map_err(ClientError::Connect)?.0),
		Target::Addr(_) => node.register().await.ok().map(|d| d.0),
	};
	let relay_key = node.issued_relay_key().await;
	let reach = async {
		match p.target {
			Target::Id(id) => {
				let id = DeviceId::new(id).ok_or(ClientError::BadTarget)?;
				node.connect_pinned(id, p.expected_host_key).await.map_err(ClientError::Connect)
			}
			Target::Addr(addr) => node.connect_direct(addr, p.expected_host_key).await.map_err(ClientError::Connect),
		}
	};
	let mut sess = tokio::time::timeout(p.connect_timeout, reach).await.map_err(|_| ClientError::Timeout("reaching the host"))??;
	let transport = sess.transport();
	let host_key = sess.peer_pubkey().await;
	let stage = |s: u8| {
		if let Some(pr) = &p.progress {
			pr.stage.store(s, std::sync::atomic::Ordering::Relaxed);
		}
	};
	if let Some(pr) = &p.progress {
		pr.relay.store(matches!(transport, Transport::Relay), std::sync::atomic::Ordering::Relaxed);
	}
	stage(crate::types::STAGE_AUTHORIZING);

	authenticate(&mut sess, &p).await?;
	stage(crate::types::STAGE_PREPARING);

	// SECURITY: no answer is not "empty caps", and a host without media-over-session would
	// stream plain RTP. Refuse both (as the apps do).
	let caps = match tokio::time::timeout(CAPS_TIMEOUT, service::query_stream_caps(&mut sess)).await {
		Ok(Ok(caps)) => caps,
		_ => return Err(ClientError::NoCaps),
	};
	if !media::encrypted_media(&caps.features) {
		return Err(ClientError::NoEncryptedMedia);
	}
	// The host's games, and the one to start (before the stream, as the desktop app does).
	let (games, game_images): (Vec<(String, String)>, Vec<String>) = if p.list_games {
		match tokio::time::timeout(Duration::from_secs(4), service::request_games(&mut sess)).await {
			Ok(Ok(games)) => games.into_iter().map(|g| ((g.id, g.title), g.image)).unzip(),
			_ => (Vec::new(), Vec::new()),
		}
	} else {
		(Vec::new(), Vec::new())
	};
	if let Some(id) = &p.launch {
		if tokio::time::timeout(Duration::from_secs(4), service::request_launch(&mut sess, id)).await.is_err() {
			tracing::warn!(id, "the host did not answer the launch");
		}
	}
	let host_nack = has(&caps.features, media::FEAT_NACK);
	let codec = pick_codec(&caps.codecs, p.codec, &p.decode).ok_or(ClientError::NoCodec)?;
	// Reference-frame invalidation needs the NACK path and a codec with a recovery tag.
	let rfi = p.rfi && host_nack && rfi_reach(has(&caps.features, media::FEAT_RFI), codec.wire());

	// ── The adaptive controller (pulsar-core) ────────────────────────────────────────
	let auto_rate = p.bitrate_kbps == 0;
	let direct_cap = if !auto_rate {
		p.bitrate_kbps
	} else if p.max_kbps > 0 {
		p.max_kbps
	} else {
		auto_cap_kbps(codec.wire(), (p.width, p.height, p.fps), p.game_mode)
	};
	let on_relay = matches!(transport, Transport::Relay);
	let cap = path_cap_kbps(on_relay, sess.rate_cap_kbps(), direct_cap);
	let mut acfg = adapt::Config::new(adapt::codec_from_wire(codec.wire()), cap);
	acfg.native = (p.width, p.height, p.fps);
	// Session-start bandwidth probe: ~1 s of packet trains, so an automatic session opens at
	// what the path carries now.
	let mut probe_kbps = None;
	if auto_rate && p.adaptive && p.probe && has(&caps.features, media::FEAT_PROBE) {
		let rtt = match sess.path_latency().await {
			Some((d, r)) => match transport {
				Transport::Direct => d.or(r),
				Transport::Relay => r.or(d),
			},
			None => None,
		}
		.unwrap_or(100.0);
		let rates = adapt::probe::plan_rates(cap);
		if let Ok(Some(e)) = service::run_probe(&mut sess, rates, adapt::probe::TRAIN_MS, rtt).await {
			tracing::info!(kbps = e.kbps, at_least = e.at_least, "bandwidth probe");
			probe_kbps = Some(e.kbps);
			if let Some(pr) = &p.progress {
				pr.probe_at_least.store(e.at_least, std::sync::atomic::Ordering::Relaxed);
				pr.probe_kbps.store(e.kbps, std::sync::atomic::Ordering::Relaxed);
			}
		}
	}
	let probed = probe_kbps.map(|k| (k as u64 * 4 / 5).clamp(adapt::FLOOR_KBPS as u64, cap as u64) as u32);
	let hint = (p.start_kbps > 0).then(|| p.start_kbps.clamp(adapt::FLOOR_KBPS, cap));
	acfg.start_kbps = if auto_rate { probed.or(hint).unwrap_or(0) } else { p.bitrate_kbps };
	if probed.is_some() {
		// The probe did the startup ramp's job.
		acfg.startup_windows = 0;
	}
	acfg.ir_capable = false;
	acfg.ladder = p.ladder;
	if p.ladder {
		// The desktop client's floors: a game trades resolution before smoothness, a remote
		// desktop the other way round.
		if p.game_mode {
			acfg.min_fps = 60;
			acfg.min_height = 720;
		} else {
			acfg.min_height = 1080;
			acfg.min_kbps_scale = 0.5;
		}
		acfg.last_resort = Some((720, 30));
	}
	let mut ctl = Controller::new(acfg);
	if !p.adaptive {
		ctl.set_adaptive(false);
	}
	let (w, h, fps) = if p.ladder {
		let pt = ctl.point();
		(pt.width, pt.height, pt.fps)
	} else {
		(p.width, p.height, p.fps)
	};
	let bitrate = if !auto_rate {
		p.bitrate_kbps
	} else if p.adaptive {
		ctl.encoder_kbps()
	} else {
		ctl.fixed_rate_kbps()
	};
	let req = StreamReq {
		port: 0, // unused with media-over-session
		codec: codec.wire().to_string(),
		encoder: "auto".into(),
		width: w,
		height: h,
		fps,
		// Hosts start audio iff `audio_port > 0`; the number itself means nothing over the session.
		audio_port: if p.audio { 1 } else { 0 },
		transmit_audio: p.audio,
		mute_host: p.game_mode,
		game_mode: p.game_mode,
		bitrate_kbps: bitrate.max(1),
		quality: if p.game_mode { QualityPref::Latency } else { QualityPref::Quality },
		hdr: false,
		// This client decodes every 10-bit stream it asks for (`client_ten_bit`).
		hdr10: p.hdr10 && hdr_possible(has(&caps.features, media::FEAT_HDR), codec.wire(), true),
		yuv444: false,
		decode_yuv444: Vec::new(),
		decode_codecs: vec![codec.wire().to_string()],
		media_over_session: true,
		cursor_external: false,
		display_idx: p.display,
		window_hwnd: None,
		adapt: p.adapt,
		audio_layout: p.audio_layout,
		loss_recovery: ctl.recovery(),
		fec: p.fec,
		fec_rs: p.fec,
		rfi,
		// Raw only to a host that advertises it, and only in stereo; the desktop client's fallback is High.
		audio_quality: audio_quality_for(p.audio_quality, p.audio_layout, has(&caps.features, media::FEAT_AUDIO_RAW)),
		audio_fec: p.audio && p.fec,
		// The decoder is fixed before the stream starts: the host's error, not another codec.
		follows_codec: false,
	};
	service::request_stream(&mut sess, &req).await.map_err(ClientError::Connect)?;
	let requested_at = Instant::now();

	let sender = sess.sender();
	// Tell the host who we are (its connections list), best effort.
	{
		let (sender, name, avatar) = (sender.clone(), cfg.name.clone(), cfg.avatar.clone());
		tokio::spawn(async move {
			let _ = service::send_data_via(&sender, &DataMsg::PeerName(name)).await;
			if let Some(picture) = avatar {
				let _ = service::send_data_via(&sender, &DataMsg::Avatar(picture)).await;
			}
			if let Some(id) = my_id.and_then(DeviceId::new) {
				let _ = service::send_data_via(&sender, &DataMsg::PeerId(id.grouped())).await;
			}
		});
	}

	let (host_codecs, host_hdr, host_raw) =
		(caps.codecs.clone(), has(&caps.features, media::FEAT_HDR), has(&caps.features, media::FEAT_AUDIO_RAW));
	let info = SessionInfo {
		my_id,
		codec,
		transport: transport_str(transport),
		host_caps: caps,
		host_key,
		rfi,
		audio_quality: req.audio_quality,
		probe_kbps,
		relay_key,
		games,
		game_images,
	};
	let stats_out = Arc::new(Mutex::new(Stats {
		running: true,
		transport: transport_str(transport).to_string(),
		codec: codec.wire().to_string(),
		target_kbps: ctl.target_kbps(),
		encoder_kbps: req.bitrate_kbps,
		stream_requests: 1,
		..Stats::default()
	}));
	let transfers = match &p.copies {
		Some(c) => {
			let t = Transfers::start(&sess, c.config.clone()).await;
			let key = sess.peer_pubkey().await.map(|k| k.iter().map(|b| format!("{b:02x}")).collect()).unwrap_or_default();
			(c.on_session)(Some((key, t.clone())));
			Some(CopySession { transfers: t, on_session: c.on_session.clone() })
		}
		None => None,
	};
	let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
	let (input_tx, input_rx) = mpsc::unbounded_channel();
	tokio::spawn(forward_input(sender.clone(), input_rx));
	let running = Running {
		sess,
		_node: node,
		sender: sender.clone(),
		transfers,
		sink,
		cmds: cmd_rx,
		stats: stats_out.lock().unwrap().clone(),
		stats_out: stats_out.clone(),
		started,
		requested_at,
		params: p,
		req,
		codec,
		host_codecs,
		host_hdr,
		host_raw,
		host_nack,
		ctl,
		direct_cap,
		on_relay,
	};
	let task = tokio::spawn(running.run());
	Ok(Connected { info, cmds: cmd_tx, sender, stats: stats_out, task, input: input_tx })
}

/// Sends the app's input in order, and repeats every pad's last state about once a second
/// (hosts hold the last state and have no staleness timer: only a resend heals a lost
/// datagram).
async fn forward_input(sender: SessionSender, mut rx: mpsc::UnboundedReceiver<InputEvent>) {
	let mut pads: HashMap<u8, InputEvent> = HashMap::new();
	let mut tick = tokio::time::interval(PAD_RESEND);
	tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
	loop {
		tokio::select! {
			ev = rx.recv() => {
				let Some(ev) = ev else { break };
				match ev {
					InputEvent::GamepadSlot { slot, .. } | InputEvent::Ds5Input { slot, .. } => {
						pads.insert(slot, ev);
					}
					InputEvent::Gamepad(_) => {
						pads.insert(0, ev);
					}
					InputEvent::GamepadDisconnect { slot } => {
						pads.remove(&slot);
					}
					_ => {}
				}
				if service::send_input_via(&sender, &ev).await.is_err() {
					break;
				}
			}
			_ = tick.tick() => {
				for ev in pads.values() {
					if service::send_input_via(&sender, ev).await.is_err() {
						return;
					}
				}
			}
		}
	}
}

// The audio quality to ask for: uncompressed (`Raw`) is stereo only and needs a host that advertises it; otherwise
// the best Opus (`High`) is asked for instead (shared with the other clients).
use pulsar_core::audio::raw_guard as audio_quality_for;

impl Running {
	fn publish(&mut self) {
		self.stats.uptime_ms = self.started.elapsed().as_millis() as u64;
		*self.stats_out.lock().unwrap() = self.stats.clone();
	}

	async fn send(&mut self, msg: DataMsg) {
		let _ = service::send_data_via(&self.sender, &msg).await;
	}

	/// Takes new settings into the stream request; a new receiver when the codec changes.
	fn apply_restream(&mut self, r: crate::types::Restream, rfi: bool) -> Option<VideoReceiver> {
		(self.params.width, self.params.height, self.params.fps) = (r.width, r.height, r.fps);
		(self.req.width, self.req.height, self.req.fps) = (r.width, r.height, r.fps);
		self.req.game_mode = r.game_mode;
		self.req.mute_host = r.game_mode;
		self.req.quality = if r.game_mode { QualityPref::Latency } else { QualityPref::Quality };
		self.params.audio_layout = r.audio_layout;
		self.req.audio_layout = r.audio_layout;
		self.req.audio_quality = audio_quality_for(r.audio_quality, r.audio_layout, self.host_raw);
		self.params.adaptive = r.adaptive;
		self.ctl.set_adaptive(r.adaptive && self.params.bitrate_kbps == 0);
		self.req.adapt = r.adapt;
		let mut new_rx = None;
		if let Some(codec) = pick_codec(&self.host_codecs, r.codec, &self.params.decode) {
			if codec != self.codec {
				tracing::info!(from = ?self.codec, to = ?codec, "codec change on the session");
				self.codec = codec;
				self.req.codec = codec.wire().to_string();
				self.req.decode_codecs = vec![codec.wire().to_string()];
				self.stats.codec = codec.wire().to_string();
				new_rx = Some(VideoReceiver::new(codec, rfi && codec != Codec::Av1));
			}
		}
		self.req.hdr10 = r.hdr10 && hdr_possible(self.host_hdr, self.codec.wire(), true);
		new_rx
	}

	/// Re-send the stream request (a controller step, a manual bitrate).
	async fn rerequest(&mut self) -> bool {
		self.stats.stream_requests += 1;
		self.stats.encoder_kbps = self.req.bitrate_kbps;
		service::request_stream(&mut self.sess, &self.req).await.is_ok()
	}

	async fn run(mut self) {
		let reason = self.receive().await;
		if reason == EndReason::Local {
			// So the host tears down at once instead of waiting out its 6 s timeout.
			let _ = service::send_bye(&mut self.sess).await;
		}
		tracing::info!(?reason, frames = self.stats.frames, "session ended");
		self.stats.running = false;
		self.stats.ended = Some(reason.clone());
		self.publish();
		self.sink.event(ClientEvent::Ended(reason));
	}

	async fn receive(&mut self) -> EndReason {
		let epoch = Instant::now();
		let mono_ms = move || epoch.elapsed().as_secs_f64() * 1000.0;
		let fps_hint = |req: &StreamReq| if req.fps == 0 { 60 } else { req.fps };
		let rfi = self.req.rfi;
		let mut rx = VideoReceiver::new(self.codec, rfi);
		let mut repair = RepairTracker::new();
		let mut audio = AudioRepair::new();
		let mut audio_lost: u16 = 0;
		let mut audio_restart = false;
		let mut pings = PongMatcher::new();
		let mut frame_clock = FrameClock::default();
		let kf_max = if self.params.freezes_until_keyframe { KF_GAP_MAX_FROZEN } else { KF_GAP_MAX };
		let mut kf_pacer = KeyframePacer::with_max(Instant::now(), kf_max);
		let mut nack_seqs: Vec<u16> = Vec::new();
		// The first Ping goes out at once; then uneven 350–650 ms gaps.
		if service::send_keepalive(&mut self.sess).await.is_err() {
			return EndReason::Error("keepalive send failed".into());
		}
		let mut next_ping = Instant::now() + pings.on_ping(Instant::now());
		let mut last_sweep = Instant::now();
		let mut last_abr = Instant::now();
		let mut last_inbound = Instant::now();
		let mut last_switch: Option<Instant> = None;
		let mut last_second = Instant::now();
		let (mut sec_frames, mut sec_bytes) = (0u64, 0u64);
		let adaptive = self.params.adaptive;

		loop {
			// Wake for the repair sweep, an RFI hole report that falls due, an audio hole.
			let now = Instant::now();
			let mut wait = Duration::from_millis(REPAIR_SWEEP_MS);
			if let Some(d) = rx.next_wake(now) {
				wait = wait.min(d.max(Duration::from_millis(1)));
			}
			if let Some(t) = audio.deadline(AUDIO_HOLD) {
				wait = wait.min(t.saturating_duration_since(now).max(Duration::from_millis(1)));
			}
			let first = tokio::select! {
				biased;
				cmd = self.cmds.recv() => {
					match cmd {
						None | Some(Cmd::Stop) => return EndReason::Local,
						Some(Cmd::Keyframe) => rx.decoder_lost_sync(),
						Some(Cmd::Data(msg)) => self.send(msg).await,
						Some(Cmd::Restream(r)) => {
							if let Some(new_rx) = self.apply_restream(r, rfi) {
								rx = new_rx;
							}
							rx.decoder_lost_sync();
							if !self.rerequest().await {
								return EndReason::Error("stream request failed".into());
							}
						}
						Some(Cmd::Display(idx)) => {
							self.req.display_idx = idx;
							// The new display's stream starts with a keyframe (and maybe another size).
							rx.decoder_lost_sync();
							if !self.rerequest().await {
								return EndReason::Error("stream request failed".into());
							}
						}
						Some(Cmd::Bitrate(kbps)) => {
							if kbps > 0 {
								// A manual pick pins the rate.
								self.ctl.set_adaptive(false);
								self.req.bitrate_kbps = kbps;
							} else if adaptive {
								self.ctl.set_adaptive(true);
								self.ctl.set_target(self.req.bitrate_kbps);
							}
							if !self.rerequest().await {
								return EndReason::Error("stream request failed".into());
							}
						}
					}
					continue;
				}
				r = tokio::time::timeout(wait, self.sess.recv()) => match r {
					Ok(Some(first)) => Some(first),
					Ok(None) => return EndReason::Closed,
					Err(_) => None,
				},
			};
			let now = Instant::now();
			if let Some(first) = first {
				last_inbound = now;
				// Drain what is already queued so a burst cannot build a backlog.
				let mut batch = Vec::with_capacity(8);
				batch.push(first);
				while batch.len() < 512 {
					match self.sess.try_recv() {
						Some(m) => batch.push(m),
						None => break,
					}
				}
				for bytes in &batch {
					if self.transfers.as_ref().is_some_and(|t| t.transfers.on_payload(bytes)) {
						continue;
					}
					let Some((tag, body)) = media::parse(bytes) else {
						if service::is_pong(bytes) {
							// Keepalive Pong → round-trip time: the HUD, the delay-aware
							// controller, the repair window and the receiver's hold.
							if let Some(rtt) = pings.on_pong(Instant::now()) {
								repair.on_rtt(rtt);
								self.ctl.on_rtt(rtt, mono_ms());
								rx.set_max_delay_ms(repair.renderer_wait_ms(now, fps_hint(&self.req), false));
								self.stats.rtt_ms = rtt;
								self.stats.rtt_avg_ms = repair.rtt().ema();
								self.stats.jitter_ms = repair.rtt().jitter();
							}
						} else if service::is_bye(bytes) {
							return EndReason::HostBye;
						} else if let Some(msg) = service::decode_data(bytes) {
							self.on_data(msg);
						}
						continue;
					};
					match tag {
						media::TAG_VIDEO => {
							self.stats.video_packets += 1;
							sec_bytes += bytes.len() as u64;
							let Some(seq) = media::rtp_seq(body) else { continue };
							if let Some(ts) = rtp_timestamp(body) {
								if let Some((prev, arrival)) = frame_clock.on_packet(ts, mono_ms()) {
									self.ctl.on_frame(prev, arrival);
								}
							}
							let vo = repair.on_video(seq, body, now, self.host_nack, fps_hint(&self.req));
							if vo.restart {
								// A fresh RTP base: the host rebuilt its encoder.
								self.ctl.on_stream_restart();
								frame_clock.reset();
							}
							nack_seqs.extend(vo.nacks);
							rx.push(body, now);
						}
						media::TAG_FEC_RS | media::TAG_FEC => {
							// Parity rebuilds a frame's missing packets with zero round trips;
							// they are fed like late arrivals. What it cannot rebuild is NACKed.
							let po = if tag == media::TAG_FEC_RS {
								repair.on_rs_parity(body, now, self.host_nack)
							} else {
								repair.on_xor_parity(body, now, self.host_nack)
							};
							for (_, pkt) in &po.rebuilt {
								rx.push(pkt, now);
							}
							nack_seqs.extend(po.nacks);
						}
						media::TAG_AUDIO => {
							if self.params.audio && parse_audio(body).is_some() {
								audio.push(body.to_vec(), now);
							}
						}
						media::TAG_AUDIO_FEC if self.params.audio => audio.push_parity(body, now),
						pulsar_core::input::ds5::wire::TAG_DS5 => {
							if let Some(pulsar_core::input::ds5::wire::Ds5Media::Slot { slot, haptics: Some(frame), .. }) =
								pulsar_core::input::ds5::wire::Ds5Media::decode(bytes)
							{
								self.sink.event(ClientEvent::Ds5Haptics { slot, frame });
							}
						}
						// Probe trains only come before the stream.
						_ => {}
					}
				}
				self.send_nacks(&mut nack_seqs).await;
			}

			// ── Audio in play order ──────────────────────────────────────────────────
			while let Some(step) = audio.pop(now, AUDIO_HOLD) {
				match step {
					Repaired::Packet(pkt) => {
						if let Some(a) = parse_audio(&pkt) {
							self.stats.audio_packets += 1;
							self.sink.audio(AudioFrame {
								data: a.payload.to_vec(),
								payload_type: a.payload_type,
								rtp_ts: a.timestamp,
								seq: a.seq,
								lost_before: std::mem::take(&mut audio_lost),
								restart: std::mem::take(&mut audio_restart),
							});
						}
					}
					Repaired::Lost(n) => {
						audio_lost = audio_lost.saturating_add(n);
						self.stats.audio_lost += n as u64;
					}
					Repaired::Restart => audio_restart = true,
				}
			}

			// ── Video: reorder → depacketize → gate → deliver ────────────────────────
			rx.set_rtt(Some(repair.rtt().ema()).filter(|ms| *ms > 0.0).map(|ms| Duration::from_secs_f32(ms / 1000.0)));
			while let Some(au) = rx.poll(now) {
				self.stats.frames += 1;
				self.stats.video_bytes += au.data.len() as u64;
				sec_frames += 1;
				if au.keyframe {
					self.stats.keyframes += 1;
				}
				if self.stats.time_to_first_frame_ms.is_none() {
					self.stats.time_to_first_frame_ms = Some(self.started.elapsed().as_millis() as u64);
					self.stats.request_to_first_frame_ms = Some(self.requested_at.elapsed().as_millis() as u64);
				}
				self.sink.video(VideoFrame {
					data: au.data,
					codec: self.codec,
					rtp_ts: au.rtp_ts,
					keyframe: au.keyframe,
					recovery_point: au.recovery_point,
					discontinuity: au.discontinuity,
					delivered_at: Instant::now(),
				});
			}
			let ev = rx.take_events();
			self.stats.gaps += ev.gaps as u64;
			self.stats.frames_dropped += ev.dropped as u64;
			self.stats.restarts += ev.resyncs as u64;
			// RFI: tell the host about the lost packets at once, while it can still reach the
			// lost frame. The NACK repair keeps running.
			if let Some((first, last)) = rx.take_rfi_request() {
				self.stats.rfi_requests += 1;
				self.send(DataMsg::MediaRfi { first, last }).await;
			}

			// ── Repair sweep ─────────────────────────────────────────────────────────
			// Held-back NACKs whose wait ran out, one re-NACK ~1 RTT after a NACK, and the
			// write-offs: a written-off packet is a failed repair. Without RFI that is a
			// keyframe request (paced); with RFI the hole was reported and the receiver
			// resumes at the recovery frame, or wants a keyframe itself when none comes.
			if now.saturating_duration_since(last_sweep) >= Duration::from_millis(REPAIR_SWEEP_MS) {
				last_sweep = now;
				let sw = repair.sweep(now, fps_hint(&self.req), false, self.host_nack);
				self.stats.lost_packets += sw.expired as u64;
				nack_seqs.extend(sw.nacks);
				if sw.expired > 0
					&& self.host_nack
					&& !rx.rfi()
					&& kf_pacer.try_request(now, Duration::from_secs(1), repair.rtt().ema())
				{
					rx.keyframe_requested();
					self.stats.keyframe_requests += 1;
					self.send(DataMsg::MediaNack(vec![0])).await;
				}
				self.send_nacks(&mut nack_seqs).await;
			}
			// A keyframe is wanted (the receiver dropped a torn / reference-less frame, the
			// decoder lost sync): ask when the pacing allows.
			if rx.wants_keyframe() {
				if !self.host_nack {
					rx.keyframe_requested();
				} else if kf_pacer.try_request(now, Duration::ZERO, repair.rtt().ema()) {
					rx.keyframe_requested();
					self.stats.keyframe_requests += 1;
					self.send(DataMsg::MediaNack(vec![0])).await;
				}
			}

			// ── Once a second: gauges, and the media path ────────────────────────────
			let sec = now.saturating_duration_since(last_second);
			if sec >= Duration::from_secs(1) {
				self.stats.fps = sec_frames as f32 / sec.as_secs_f32();
				self.stats.kbps = sec_bytes as f32 * 8.0 / 1000.0 / sec.as_secs_f32();
				(sec_frames, sec_bytes) = (0, 0);
				last_second = now;
				let live = self.sess.live_transport().await;
				let now_relay = matches!(live, Transport::Relay);
				if now_relay != self.on_relay {
					// What the controller learned on the old path does not describe the new
					// one: it starts over under the new path's cap (the relay's while relayed).
					self.on_relay = now_relay;
					self.ctl.path_changed(path_cap_kbps(now_relay, self.sess.rate_cap_kbps(), self.direct_cap));
					self.stats.transport = transport_str(live).to_string();
					self.sink.event(ClientEvent::Transport(transport_str(live)));
					let under = self.ctl.encoder_kbps();
					if now_relay && adaptive && under < self.req.bitrate_kbps {
						self.req.bitrate_kbps = under;
						if !self.rerequest().await {
							return EndReason::Error("stream request failed".into());
						}
					}
				}
			}

			// ── Fast reflex: a queue that keeps filling cuts the rate between windows ─
			if adaptive {
				if let Some(d) = self.ctl.poll_fast(mono_ms()) {
					if self.apply(d, now, &mut last_switch) && !self.rerequest().await {
						return EndReason::Error("stream request failed".into());
					}
				}
			}

			// ── The controller's window ──────────────────────────────────────────────
			if now.saturating_duration_since(last_abr) >= ABR_TICK {
				let window_ms = now.saturating_duration_since(last_abr).as_millis().min(u32::MAX as u128) as u32;
				last_abr = now;
				let win = repair.take_window();
				self.stats.fec_recovered += win.fec_ok as u64;
				self.stats.nack_recovered += win.nack_ok as u64;
				self.stats.nacks_sent += win.nack_sent as u64;
				repair.update_fec_share(&mut self.ctl, now, &win);
				let sample = win.sample(window_ms);
				// A re-request rebuilt the host's encoder: that gap is not congestion.
				let quiet = last_switch.is_some_and(|t| now.saturating_duration_since(t) < SWITCH_QUIET);
				let d = if quiet { adapt::Decision::default() } else { self.ctl.tick(&sample) };
				let sig = self.ctl.last();
				self.stats.loss = sig.loss;
				self.stats.target_kbps = self.ctl.target_kbps();
				let changed = self.apply(d, now, &mut last_switch);
				// Client → host feedback: the host sizes its parity from it.
				let stats = ClientStats {
					v: ClientStats::VERSION,
					loss: sig.loss,
					rtt_ms: sig.rtt_ms,
					jitter_ms: sig.jitter_ms,
					kbps: self.req.bitrate_kbps,
					recovery: self.req.loss_recovery,
					nack_sent: sample.nack_sent,
					nack_ok: sample.nack_ok,
					fec_ok: sample.fec_ok,
					point: if self.params.ladder { self.ctl.point().label() } else { String::new() },
				};
				self.send(DataMsg::Stats(stats.to_json())).await;
				if changed && !self.rerequest().await {
					return EndReason::Error("stream request failed".into());
				}
			}

			if now >= next_ping {
				if service::send_keepalive(&mut self.sess).await.is_err() {
					return EndReason::Error("keepalive send failed".into());
				}
				next_ping = now + pings.on_ping(now);
			}
			// Over a relay `recv` never ends when the host vanishes: silence is the signal.
			if now.saturating_duration_since(last_inbound) >= HOST_SILENCE_TIMEOUT {
				return EndReason::HostSilent;
			}
			self.publish();
		}
	}

	/// Put a controller decision into the request. `true` = it changed.
	fn apply(&mut self, d: adapt::Decision, now: Instant, last_switch: &mut Option<Instant>) -> bool {
		let mut changed = false;
		if let Some(r) = d.recovery {
			// Kept in the request for hosts that act on it; this client never resumes on a
			// partial intra refresh, so anything but Normal means "short GOP".
			let r = flip_recovery(r, self.req.rfi, self.codec.wire(), true);
			if r != self.req.loss_recovery {
				self.req.loss_recovery = r;
				changed = true;
			}
		}
		if let Some(kbps) = d.bitrate {
			if kbps != self.req.bitrate_kbps {
				self.req.bitrate_kbps = kbps;
				changed = true;
			}
		}
		if let Some(p) = d.point.filter(|_| self.params.ladder) {
			if (p.width, p.height, p.fps) != (self.req.width, self.req.height, self.req.fps) {
				self.req.width = p.width;
				self.req.height = p.height;
				self.req.fps = p.fps;
				// The host rebuilds its encoder for a size / fps change.
				*last_switch = Some(now);
				changed = true;
			}
		}
		if changed {
			tracing::debug!(kbps = self.req.bitrate_kbps, target = self.ctl.target_kbps(), reason = d.reason, "adaptive step");
		}
		changed
	}

	/// One coalesced retransmit request. Sequence 0 is the keyframe sentinel and never rides
	/// in a retransmit list.
	async fn send_nacks(&mut self, seqs: &mut Vec<u16>) {
		if self.host_nack {
			seqs.retain(|&s| s != 0);
			if !seqs.is_empty() {
				self.send(DataMsg::MediaNack(std::mem::take(seqs))).await;
			}
		}
		seqs.clear();
	}

	fn on_data(&mut self, msg: DataMsg) {
		if let (Some(t), DataMsg::FileBegin { .. } | DataMsg::FileChunk { .. } | DataMsg::FileEnd { .. }) = (&self.transfers, &msg) {
			// A host from before the transfers.
			return t.transfers.on_legacy(msg);
		}
		let ev = match msg {
			DataMsg::Stats(s) => match s.strip_prefix('!') {
				Some(err) => ClientEvent::HostError(err.to_string()),
				None => ClientEvent::StreamLabel(s),
			},
			DataMsg::Rumble { slot, large, small } => ClientEvent::Rumble { slot, large, small },
			DataMsg::Ds5Output { slot, report } => ClientEvent::Ds5Output { slot, report },
			DataMsg::PointerLock(on) => ClientEvent::PointerLock(on),
			other => ClientEvent::Data(other),
		};
		self.sink.event(ev);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn v(s: &[&str]) -> Vec<String> {
		s.iter().map(|x| x.to_string()).collect()
	}

	#[test]
	fn the_codec_is_the_hosts_best_that_the_client_decodes() {
		let host = v(&["h265", "h264"]);
		assert_eq!(pick_codec(&host, None, &[Codec::H265, Codec::H264]), Some(Codec::H265));
		assert_eq!(pick_codec(&host, None, &[Codec::H264]), Some(Codec::H264));
		assert_eq!(pick_codec(&host, Some(Codec::H264), &[Codec::H265, Codec::H264]), Some(Codec::H264));
		assert_eq!(pick_codec(&host, Some(Codec::Av1), &[Codec::Av1]), None, "the host lacks it");
		assert_eq!(pick_codec(&host, Some(Codec::H265), &[Codec::H264]), None, "the client cannot decode it");
		assert_eq!(pick_codec(&v(&["av1"]), None, &[Codec::H264]), None);
		assert_eq!(pick_codec(&v(&["hevc", "bogus"]), None, &[]), Some(Codec::H265));
	}

	#[tokio::test]
	async fn relay_addresses_get_the_default_port() {
		assert_eq!(resolve_relay("127.0.0.1").await, Some("127.0.0.1:21116".parse().unwrap()));
		assert_eq!(resolve_relay("127.0.0.1:9000").await, Some("127.0.0.1:9000".parse().unwrap()));
		assert_eq!(resolve_relay("  ").await, None);
	}
}
