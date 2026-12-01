//! `testclient` — a headless Pulsar client on the client engine: connects to a host, records
//! the stream and its statistics, optionally plays an input script.

// The stats object below is one long `json!` literal.
#![recursion_limit = "256"]

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use pulsar_client_engine::pulsar_core::service::InputEvent;
use pulsar_client_engine::pulsar_core::NetworkMode;
use pulsar_client_engine::{
	button, AudioQuality, ChannelSink, Client, ClientConfig, ClientEvent, Codec, ConnectParams, EndReason, GamepadKind,
	GamepadState, MediaQueue, Stats, Target,
};

const HELP: &str = "\
testclient — a headless Pulsar client that records what a host streams

USAGE:
    testclient --id <9 digits> [options]
    testclient --direct <ip[:port]> [options]

OPTIONS:
    --id <id>            The host's 9-digit ID (spaces allowed: \"123 456 789\")
    --direct <ip:port>   Connect to an address instead (no relay rendezvous; port 21118 implied)
    --relay <host:port>  Relay to register with (default relay.pulsardesk.com:21116)
    --relay-only         Never try a direct path (media goes through the relay)
    --no-port-mapping    Do not ask the router for a port mapping (NAT-PMP / UPnP)
    --password <pw>      The host's one-time or connect password
    --totp <code>        The host's 2FA code, if it asks for one
    --wait-approval <s>  Without a password: wait this long for the host's user to allow us
    --codec h264|h265    Codec to ask for (default: the host's best)
    --size <WxH>         Picture size to ask for (default: the host's)
    --fps <n>            Frame rate to ask for (default: the host's)
    --bitrate <kbps>     Fixed bitrate (default: automatic, pulsar-core's adaptive controller)
    --max-bitrate <kbps> Ceiling for the automatic bitrate
    --no-adaptive        Keep the starting bitrate (no controller decisions)
    --no-probe           Skip the session-start bandwidth probe
    --no-audio           Do not ask for audio
    --audio-quality <q>  standard (Opus 128k, default) | high (Opus 320k) | raw (uncompressed
                         L16; only from hosts that advertise audio_raw, else Opus high)
    --no-fec             Do not ask for parity
    --no-rfi             Recover losses with keyframes only
    --hdr                Ask for HDR10 (HEVC Main 10) when the host offers it
    --seconds <n>        How long to record (default 10)
    --out <dir>          Where to write (default: ./testclient-out)
    --input <script>     Input script to play (see below)
    --identity <file>    Identity file (keeps this client's ID; default: a fresh one per run)
    --pair / --unpair    Ask the host to pair with this identity / to forget it (use with --identity)
    --name <name>        Device name shown on the host
    --quiet              No progress line every 2 s
    --verbose            Engine debug output on stderr
    --help               This text

OUTPUT (in --out):
    video.h264 | video.h265   the access units as received (Annex-B; plays in ffplay / mpv)
    audio.opus.bin            Opus audio: u16 little-endian length + one Opus packet, repeated
    audio.s16be.pcm           raw audio (--audio-quality raw): 48 kHz stereo big-endian PCM,
                              silence inserted for lost packets
                              (ffplay -f s16be -ar 48000 -ch_layout stereo audio.s16be.pcm)
    stats.json                frames, fps, bytes, keyframes, lost / FEC-recovered / NACK-recovered
                              packets, keyframe + RFI requests sent, stream requests sent, RTT,
                              time to first frame, frame inter-arrival p50 / p99 / max (ms) and
                              the longest burst (frames delivered within 2 ms of each other), …
    A progress line every 2 s and one verdict line (OK: … / FAIL: …) on stdout.
    Exit code 0 only if video frames arrived.

INPUT SCRIPT: one action per line, `<ms from the first frame> <kind> <args…>`; `#` starts a comment.
    1000 button cross 100          press a pad button for 100 ms. Buttons: cross circle square
                                   triangle l1 r1 l3 r3 create options ps up down left right
                                   (also dpad_up …, and the Xbox names a b x y lb rb back start guide)
    1500 stick left 1.0 0.0 300    hold a stick at x y (-1..1, +y = up) for 300 ms, then centre
    1800 trigger right 1.0 200     hold a trigger (0..1) for 200 ms
    2000 key 4 50                  press a key (Linux evdev key code) for 50 ms
    2500 mouse move 40 -10         relative mouse motion (counts)
    2600 mouse abs 0.5 0.5         absolute pointer position (0..1 of the picture)
    2700 mouse button 0 80         press a mouse button (0 left, 1 right, 2 middle) for 80 ms
    2900 scroll 0 100              scroll (100 = one wheel notch, +y = down)
The pad is slot 0, sent as a DualSense; its state is repeated once a second by the engine.";

struct Args {
	target: Option<Target>,
	relay: Option<String>,
	relay_only: bool,
	port_mapping: bool,
	password: String,
	totp: String,
	wait_approval: u64,
	codec: Option<Codec>,
	size: (u32, u32),
	fps: u32,
	bitrate: u32,
	max_bitrate: u32,
	adaptive: bool,
	probe: bool,
	audio: bool,
	audio_quality: AudioQuality,
	fec: bool,
	rfi: bool,
	/// Ask for HDR10 (HEVC Main 10) when the host offers it.
	hdr: bool,
	seconds: u64,
	out: PathBuf,
	input: Option<PathBuf>,
	identity: Option<PathBuf>,
	/// Ask the host to pair with this client (`Some(true)`) or to forget it (`Some(false)`).
	pair: Option<bool>,
	/// Ask for the host's games (printed), and start one before the stream.
	games: bool,
	launch: Option<String>,
	/// File manager: list this folder of the host's (printed by the recorder).
	ls: Option<String>,
	name: Option<String>,
	quiet: bool,
	verbose: bool,
}

fn parse_args() -> Result<Args, String> {
	let mut a = Args {
		target: None,
		relay: None,
		relay_only: false,
		port_mapping: true,
		password: String::new(),
		totp: String::new(),
		wait_approval: 0,
		codec: None,
		size: (0, 0),
		fps: 0,
		bitrate: 0,
		max_bitrate: 0,
		adaptive: true,
		probe: true,
		audio: true,
		audio_quality: AudioQuality::Standard,
		fec: true,
		rfi: true,
		hdr: false,
		seconds: 10,
		out: PathBuf::from("testclient-out"),
		input: None,
		identity: None,
		pair: None,
		games: false,
		launch: None,
		ls: None,
		name: None,
		quiet: false,
		verbose: false,
	};
	let num = |name: &str, v: String| v.parse::<u64>().map_err(|_| format!("{name}: a number"));
	let mut it = std::env::args().skip(1);
	while let Some(arg) = it.next() {
		let mut val = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
		match arg.as_str() {
			"--help" | "-h" => {
				println!("{HELP}");
				std::process::exit(0);
			}
			"--id" => {
				let v = val("--id")?;
				a.target = Some(Target::parse(&v).filter(|t| matches!(t, Target::Id(_))).ok_or("--id: 9 digits")?);
			}
			"--direct" => {
				let v = val("--direct")?;
				a.target = Some(Target::parse(&v).filter(|t| matches!(t, Target::Addr(_))).ok_or("--direct: ip[:port]")?);
			}
			"--relay" => a.relay = Some(val("--relay")?),
			"--relay-only" => a.relay_only = true,
			"--no-port-mapping" => a.port_mapping = false,
			"--password" => a.password = val("--password")?,
			"--totp" => a.totp = val("--totp")?,
			"--wait-approval" => a.wait_approval = num("--wait-approval", val("--wait-approval")?)?,
			"--codec" => a.codec = Some(Codec::from_wire(&val("--codec")?).ok_or("--codec: h264 or h265")?),
			"--size" => {
				let v = val("--size")?;
				let (w, h) = v.split_once(['x', 'X']).ok_or("--size: WxH")?;
				a.size = (w.parse().map_err(|_| "--size: WxH")?, h.parse().map_err(|_| "--size: WxH")?);
			}
			"--fps" => a.fps = num("--fps", val("--fps")?)? as u32,
			"--bitrate" => a.bitrate = num("--bitrate", val("--bitrate")?)? as u32,
			"--max-bitrate" => a.max_bitrate = num("--max-bitrate", val("--max-bitrate")?)? as u32,
			"--no-adaptive" => a.adaptive = false,
			"--no-probe" => a.probe = false,
			"--no-audio" => a.audio = false,
			"--audio-quality" => {
				a.audio_quality = match val("--audio-quality")?.to_ascii_lowercase().as_str() {
					"standard" => AudioQuality::Standard,
					"high" => AudioQuality::High,
					"raw" => AudioQuality::Raw,
					_ => return Err("--audio-quality: standard, high or raw".into()),
				}
			}
			"--no-fec" => a.fec = false,
			"--no-rfi" => a.rfi = false,
			"--hdr" => a.hdr = true,
			"--seconds" => a.seconds = num("--seconds", val("--seconds")?)?,
			"--out" => a.out = val("--out")?.into(),
			"--input" => a.input = Some(val("--input")?.into()),
			"--identity" => a.identity = Some(val("--identity")?.into()),
			"--pair" => a.pair = Some(true),
			"--games" => a.games = true,
			"--ls" => a.ls = Some(val("--ls")?),
			"--launch" => a.launch = Some(val("--launch")?),
			"--unpair" => a.pair = Some(false),
			"--name" => a.name = Some(val("--name")?),
			"--quiet" | "-q" => a.quiet = true,
			"--verbose" | "-v" => a.verbose = true,
			other => return Err(format!("unknown option {other} (see --help)")),
		}
	}
	if a.target.is_none() {
		return Err("--id or --direct is required (see --help)".into());
	}
	Ok(a)
}

/// One timed input event of a script.
#[derive(Clone, Debug, PartialEq)]
enum Step {
	/// Set / clear pad buttons.
	Buttons { mask: u32, down: bool },
	/// Stick position (`left` = the left stick).
	Stick { left: bool, x: f32, y: f32 },
	Trigger { left: bool, value: f32 },
	Event(InputEvent),
}

fn button_mask(name: &str) -> Option<u32> {
	Some(match name.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
		"cross" | "a" => button::A,
		"circle" | "b" => button::B,
		"square" | "x" => button::X,
		"triangle" | "y" => button::Y,
		"l1" | "lb" => button::LB,
		"r1" | "rb" => button::RB,
		"create" | "share" | "select" | "back" => button::BACK,
		"options" | "start" => button::START,
		"ps" | "home" | "guide" => button::GUIDE,
		"l3" => button::L3,
		"r3" => button::R3,
		"up" | "dpadup" => button::DPAD_UP,
		"down" | "dpaddown" => button::DPAD_DOWN,
		"left" | "dpadleft" => button::DPAD_LEFT,
		"right" | "dpadright" => button::DPAD_RIGHT,
		_ => return None,
	})
}

/// Parse an input script into `(ms, step)` pairs sorted by time.
fn parse_script(text: &str) -> Result<Vec<(u64, Step)>, String> {
	let mut out: Vec<(u64, Step)> = Vec::new();
	for (n, line) in text.lines().enumerate() {
		let line = line.split('#').next().unwrap_or("").trim();
		if line.is_empty() {
			continue;
		}
		let err = |what: &str| format!("line {}: {what}: \"{line}\"", n + 1);
		let w: Vec<&str> = line.split_whitespace().collect();
		let at: u64 = w[0].parse().map_err(|_| err("the first field is the time in ms"))?;
		let f = |i: usize| w.get(i).and_then(|s| s.parse::<f64>().ok()).ok_or_else(|| err("a number is missing"));
		let side = |i: usize| match w.get(i).copied() {
			Some("left") => Ok(true),
			Some("right") => Ok(false),
			_ => Err(err("left or right")),
		};
		match w.get(1).copied() {
			Some("button") => {
				let mask = w.get(2).and_then(|b| button_mask(b)).ok_or_else(|| err("unknown button"))?;
				let hold = f(3)? as u64;
				out.push((at, Step::Buttons { mask, down: true }));
				out.push((at + hold, Step::Buttons { mask, down: false }));
			}
			Some("stick") => {
				let left = side(2)?;
				let (x, y, hold) = (f(3)? as f32, f(4)? as f32, f(5)? as u64);
				out.push((at, Step::Stick { left, x, y }));
				out.push((at + hold, Step::Stick { left, x: 0.0, y: 0.0 }));
			}
			Some("trigger") => {
				let left = side(2)?;
				let (value, hold) = (f(3)? as f32, f(4)? as u64);
				out.push((at, Step::Trigger { left, value }));
				out.push((at + hold, Step::Trigger { left, value: 0.0 }));
			}
			Some("key") => {
				let (code, hold) = (f(2)? as u32, f(3)? as u64);
				out.push((at, Step::Event(InputEvent::Key { code, down: true })));
				out.push((at + hold, Step::Event(InputEvent::Key { code, down: false })));
			}
			Some("scroll") => out.push((at, Step::Event(InputEvent::Scroll { dx: f(2)?, dy: f(3)? }))),
			Some("mouse") => match w.get(2).copied() {
				Some("move") => out.push((at, Step::Event(InputEvent::PointerRelative { dx: f(3)?, dy: f(4)? }))),
				Some("abs") => out.push((at, Step::Event(InputEvent::PointerMotion { x: f(3)?, y: f(4)? }))),
				Some("button") => {
					let (b, hold) = (f(3)? as u8, f(4)? as u64);
					out.push((at, Step::Event(InputEvent::PointerButton { button: b, down: true })));
					out.push((at + hold, Step::Event(InputEvent::PointerButton { button: b, down: false })));
				}
				_ => return Err(err("mouse move | abs | button")),
			},
			_ => return Err(err("unknown action")),
		}
	}
	out.sort_by_key(|(t, _)| *t);
	Ok(out)
}

/// Play a script against a client, starting now.
async fn play_script(client: &Client, steps: Vec<(u64, Step)>) {
	let t0 = Instant::now();
	let mut pad = GamepadState::default();
	let axis = |v: f32| (v.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
	for (at, step) in steps {
		tokio::time::sleep(Duration::from_millis(at).saturating_sub(t0.elapsed())).await;
		match step {
			Step::Event(ev) => {
				client.send_input(ev);
				continue;
			}
			Step::Buttons { mask, down } => pad.set(mask, down),
			Step::Stick { left: true, x, y } => (pad.left_x, pad.left_y) = (axis(x), axis(y)),
			Step::Stick { left: false, x, y } => (pad.right_x, pad.right_y) = (axis(x), axis(y)),
			Step::Trigger { left, value } => {
				let v = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
				if left {
					pad.left_trigger = v;
				} else {
					pad.right_trigger = v;
				}
			}
		}
		client.send_gamepad(0, GamepadKind::Ds5, pad);
	}
}

/// How evenly the access units arrived.
#[derive(Debug, Default, PartialEq)]
struct Arrival {
	/// Inter-arrival times of consecutive access units (ms).
	p50_ms: f64,
	p99_ms: f64,
	max_ms: f64,
	/// The longest run of frames that came within 2 ms of the one before (a burst: frames
	/// that were held somewhere and released together). 1 = no two frames came that close.
	longest_burst: usize,
	/// How many such runs of at least 3 frames there were.
	bursts: usize,
}

fn arrival_stats(at: &[Instant]) -> Arrival {
	if at.len() < 2 {
		return Arrival { longest_burst: at.len(), ..Arrival::default() };
	}
	let gaps: Vec<f64> = at.windows(2).map(|w| w[1].saturating_duration_since(w[0]).as_secs_f64() * 1000.0).collect();
	let mut sorted = gaps.clone();
	sorted.sort_by(|a, b| a.total_cmp(b));
	let pct = |p: f64| sorted[((sorted.len() - 1) as f64 * p).round() as usize];
	let (mut run, mut longest, mut bursts) = (1usize, 1usize, 0usize);
	for g in &gaps {
		if *g <= 2.0 {
			run += 1;
		} else {
			bursts += (run >= 3) as usize;
			run = 1;
		}
		longest = longest.max(run);
	}
	bursts += (run >= 3) as usize;
	Arrival { p50_ms: pct(0.5), p99_ms: pct(0.99), max_ms: sorted[sorted.len() - 1], longest_burst: longest, bursts }
}

/// What the recorder thread saw.
#[derive(Default)]
struct Recorded {
	arrivals: Vec<Instant>,
	label: String,
	host_error: String,
	ended: Option<EndReason>,
	rumbles: u64,
	recovery_frames: u64,
	discontinuities: u64,
	keyframes_without_parameter_sets: u64,
	opus_packets: u64,
	raw_packets: u64,
	raw_silence_packets: u64,
}

/// Write everything the session delivers to the output files until `seconds` passed or the
/// session ended.
fn record(media: MediaQueue, out: PathBuf, codec: Codec, seconds: u64) -> std::io::Result<Recorded> {
	let mut r = Recorded::default();
	let mut video = std::io::BufWriter::new(std::fs::File::create(out.join(format!("video.{}", codec.wire())))?);
	// Created on the first packet of their kind.
	let mut opus: Option<std::io::BufWriter<std::fs::File>> = None;
	let mut pcm: Option<std::io::BufWriter<std::fs::File>> = None;
	let deadline = Instant::now() + Duration::from_secs(seconds);
	while Instant::now() < deadline {
		if let Some(f) = media.pop_video(Duration::from_millis(5)) {
			r.arrivals.push(f.delivered_at);
			r.recovery_frames += f.recovery_point as u64;
			r.discontinuities += f.discontinuity as u64;
			if f.keyframe && !has_parameter_sets(f.codec, &f.data) {
				r.keyframes_without_parameter_sets += 1;
			}
			video.write_all(&f.data)?;
		}
		while let Some(a) = media.pop_audio(Duration::ZERO) {
			if a.payload_type == 98 {
				if pcm.is_none() {
					pcm = Some(std::io::BufWriter::new(std::fs::File::create(out.join("audio.s16be.pcm"))?));
				}
				let w = pcm.as_mut().expect("just created");
				// Silence for what was lost: as many packets, each as long as this one.
				for _ in 0..a.lost_before {
					w.write_all(&vec![0u8; a.data.len()])?;
				}
				r.raw_silence_packets += a.lost_before as u64;
				r.raw_packets += 1;
				w.write_all(&a.data)?;
			} else {
				if opus.is_none() {
					opus = Some(std::io::BufWriter::new(std::fs::File::create(out.join("audio.opus.bin"))?));
				}
				let w = opus.as_mut().expect("just created");
				r.opus_packets += 1;
				w.write_all(&(a.data.len() as u16).to_le_bytes())?;
				w.write_all(&a.data)?;
			}
		}
		while let Some(ev) = media.pop_event() {
			match ev {
				ClientEvent::StreamLabel(l) => r.label = l,
				ClientEvent::HostError(e) => {
					eprintln!("host: {e}");
					r.host_error = e;
				}
				ClientEvent::Rumble { .. } => r.rumbles += 1,
				ClientEvent::Data(pulsar_client_engine::pulsar_core::service::DataMsg::FsEntries { path, entries }) => {
					for e in entries {
						println!("fs {path}/{}{} {}", e.name, if e.dir { "/" } else { "" }, e.size);
					}
				}
				ClientEvent::Data(pulsar_client_engine::pulsar_core::service::DataMsg::WakeInfo { mac, credential, port }) => {
					println!("wake: mac {mac}, credential {credential}, port {port}");
				}
				ClientEvent::Ended(reason) => r.ended = Some(reason),
				_ => {}
			}
		}
		if r.ended.is_some() && media.len().0 == 0 {
			break;
		}
	}
	video.flush()?;
	if let Some(w) = &mut opus {
		w.flush()?;
	}
	if let Some(w) = &mut pcm {
		w.flush()?;
	}
	Ok(r)
}

/// Whether a keyframe starts with its parameter sets (SPS for H.264, VPS / SPS for H.265).
fn has_parameter_sets(codec: Codec, au: &[u8]) -> bool {
	match (codec, au.get(4)) {
		(Codec::H264, Some(b)) => b & 0x1F == 7,
		(Codec::H265, Some(b)) => matches!((b >> 1) & 0x3F, 32 | 33),
		_ => true,
	}
}

fn progress_line(t: Duration, s: &Stats) -> String {
	format!(
		"[{:5.1}s] {} frames, {:.1} fps, {:.2} Mbit/s, {} keyframes, lost {} / fec {} / nack {}, kf-req {}, rfi-req {}, rtt {:.1} ms, target {} kbps, {}",
		t.as_secs_f64(),
		s.frames,
		s.fps,
		s.kbps / 1000.0,
		s.keyframes,
		s.lost_packets,
		s.fec_recovered,
		s.nack_recovered,
		s.keyframe_requests,
		s.rfi_requests,
		s.rtt_avg_ms,
		s.target_kbps,
		s.transport,
	)
}

fn fail(msg: &str) -> ! {
	println!("FAIL: {msg}");
	std::process::exit(1);
}

#[tokio::main]
async fn main() {
	let args = match parse_args() {
		Ok(a) => a,
		Err(e) => {
			eprintln!("testclient: {e}");
			std::process::exit(2);
		}
	};
	let level = if args.verbose { "debug" } else { "warn" };
	tracing_subscriber::fmt()
		.with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level)))
		.with_writer(std::io::stderr)
		.init();
	let script = match &args.input {
		Some(path) => match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| parse_script(&t)) {
			Ok(s) => s,
			Err(e) => {
				eprintln!("testclient: {}: {e}", path.display());
				std::process::exit(2);
			}
		},
		None => Vec::new(),
	};
	if let Err(e) = std::fs::create_dir_all(&args.out) {
		eprintln!("testclient: {}: {e}", args.out.display());
		std::process::exit(2);
	}

	let mut config = ClientConfig { name: args.name.clone().unwrap_or_else(|| "Pulsar testclient".into()), ..ClientConfig::default() };
	if let Some(r) = &args.relay {
		config.relay = r.clone();
	}
	config.identity_path = args.identity.clone();
	config.port_mapping = args.port_mapping;
	if args.relay_only {
		config.network_mode = NetworkMode::RelayOnly;
	}
	let mut params = ConnectParams::new(args.target.expect("checked"));
	params.password = args.password.clone();
	params.totp = args.totp.clone();
	params.approval_wait = Duration::from_secs(args.wait_approval);
	params.codec = args.codec;
	(params.width, params.height) = args.size;
	params.fps = args.fps;
	params.bitrate_kbps = args.bitrate;
	params.max_kbps = args.max_bitrate;
	params.adaptive = args.adaptive;
	params.probe = args.probe;
	params.audio = args.audio;
	params.audio_quality = args.audio_quality;
	params.fec = args.fec;
	params.rfi = args.rfi;
	params.hdr10 = args.hdr;
	params.list_games = args.games;
	params.launch = args.launch.clone();

	let (sink, media) = ChannelSink::new(600, 4000);
	let client = match Client::connect(&config, params, Box::new(sink)).await {
		Ok(c) => c,
		Err(e) => fail(&format!("connect: {e}")),
	};
	let info = client.info().clone();
	for (id, title) in &info.games {
		println!("game {id}: {title}");
	}
	eprintln!(
		"connected: codec {} · {} · rfi {} · audio {:?} · probe {:?} kbps · host features {:?}",
		info.codec.wire(),
		info.transport,
		info.rfi,
		info.audio_quality,
		info.probe_kbps,
		info.host_caps.features
	);

	if let Some(path) = args.ls.clone() {
		client.send_data(pulsar_client_engine::pulsar_core::service::DataMsg::FsList { path });
	}

	if let Some(pair) = args.pair {
		use pulsar_client_engine::pulsar_core::service::DataMsg;
		let name = args.name.clone().unwrap_or_default();
		client.send_data(if pair { DataMsg::PairRequest { name } } else { DataMsg::Unpair });
		eprintln!("{} sent (the host's answer is in its log)", if pair { "pair request" } else { "unpair" });
	}

	// Record on a plain thread (file writes), until the time is up or the session ends.
	let seconds = args.seconds;
	let recorder = {
		let (media, out, codec) = (media.clone(), args.out.clone(), info.codec);
		std::thread::spawn(move || record(media, out, codec, seconds))
	};

	// The input script runs from the first frame on; a progress line every 2 s meanwhile.
	let t0 = Instant::now();
	let deadline = t0 + Duration::from_secs(seconds);
	let script_len = script.len();
	let scripted = async {
		while client.stats().frames == 0 && client.is_running() && Instant::now() < deadline {
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
		play_script(&client, script).await;
	};
	let progress = async {
		let mut tick = tokio::time::interval(Duration::from_secs(2));
		tick.tick().await;
		loop {
			tick.tick().await;
			if !args.quiet {
				println!("{}", progress_line(t0.elapsed(), &client.stats()));
			}
			if !client.is_running() {
				break;
			}
		}
	};
	tokio::select! {
		_ = async { tokio::join!(scripted, progress) } => {}
		_ = tokio::time::sleep_until(deadline.into()) => {}
	}
	let stats = client.stats();
	client.disconnect().await;
	let rec = match tokio::task::spawn_blocking(move || recorder.join().expect("recorder thread")).await.expect("join") {
		Ok(r) => r,
		Err(e) => fail(&format!("writing the output: {e}")),
	};

	let recorded_s = match (rec.arrivals.first(), rec.arrivals.last()) {
		(Some(a), Some(b)) if b > a => b.duration_since(*a).as_secs_f64(),
		_ => 0.0,
	};
	let avg_fps = if recorded_s > 0.0 { (rec.arrivals.len() - 1) as f64 / recorded_s } else { 0.0 };
	let avg_kbps = if recorded_s > 0.0 { stats.video_bytes as f64 * 8.0 / 1000.0 / recorded_s } else { 0.0 };
	let arrival = arrival_stats(&rec.arrivals);
	let json = serde_json::json!({
		"ok": stats.frames > 0,
		"codec": info.codec.wire(),
		"transport_at_connect": info.transport,
		"transport": stats.transport,
		"rfi": info.rfi,
		"audio_quality": format!("{:?}", info.audio_quality).to_lowercase(),
		"host_features": info.host_caps.features,
		"host_codecs": info.host_caps.codecs,
		"host_label": rec.label,
		"host_error": rec.host_error,
		"ended": rec.ended.as_ref().map(|r| format!("{r:?}")),
		"seconds": seconds,
		"frames": stats.frames,
		"fps": avg_fps,
		"bytes": stats.video_bytes,
		"kbps": avg_kbps,
		"keyframes": stats.keyframes,
		"keyframes_without_parameter_sets": rec.keyframes_without_parameter_sets,
		"recovery_frames": rec.recovery_frames,
		"discontinuities": rec.discontinuities,
		"frame_interarrival_ms": { "p50": arrival.p50_ms, "p99": arrival.p99_ms, "max": arrival.max_ms },
		"longest_burst_frames": arrival.longest_burst,
		"bursts": arrival.bursts,
		"video_packets": stats.video_packets,
		"lost_packets": stats.lost_packets,
		"fec_recovered_packets": stats.fec_recovered,
		"nack_recovered_packets": stats.nack_recovered,
		"nacks_sent": stats.nacks_sent,
		"keyframe_requests": stats.keyframe_requests,
		"rfi_requests": stats.rfi_requests,
		"frames_dropped": stats.frames_dropped,
		"gaps": stats.gaps,
		"stream_restarts": stats.restarts,
		"stream_requests": stats.stream_requests,
		"audio_packets": stats.audio_packets,
		"audio_lost": stats.audio_lost,
		"audio_opus_packets": rec.opus_packets,
		"audio_raw_packets": rec.raw_packets,
		"audio_raw_silence_packets": rec.raw_silence_packets,
		"rtt_ms": stats.rtt_avg_ms,
		"rtt_last_ms": stats.rtt_ms,
		"jitter_ms": stats.jitter_ms,
		"time_to_first_frame_ms": stats.time_to_first_frame_ms,
		"request_to_first_frame_ms": stats.request_to_first_frame_ms,
		"target_kbps": stats.target_kbps,
		"encoder_kbps": stats.encoder_kbps,
		"probe_kbps": info.probe_kbps,
		"input_steps": script_len,
		"rumble_events": rec.rumbles,
	});
	let stats_path = args.out.join("stats.json");
	if let Err(e) = std::fs::write(&stats_path, serde_json::to_string_pretty(&json).expect("json")) {
		eprintln!("testclient: {}: {e}", stats_path.display());
	}
	if stats.frames == 0 {
		let why = if !rec.host_error.is_empty() {
			rec.host_error
		} else {
			format!("no video frame in {seconds} s (ended: {:?})", rec.ended)
		};
		fail(&why);
	}
	println!(
		"OK: {} frames in {:.1} s ({:.1} fps), {:.2} Mbit/s, {} keyframes, lost {} / fec {} / nack {} packets, kf-req {}, rfi-req {}, stream-req {}, rtt {:.1} ms, first frame {} ms, arrival p50 {:.1} / p99 {:.1} / max {:.1} ms, longest burst {}, {} audio packets, {}, {}",
		stats.frames,
		recorded_s,
		avg_fps,
		avg_kbps / 1000.0,
		stats.keyframes,
		stats.lost_packets,
		stats.fec_recovered,
		stats.nack_recovered,
		stats.keyframe_requests,
		stats.rfi_requests,
		stats.stream_requests,
		stats.rtt_avg_ms,
		stats.time_to_first_frame_ms.unwrap_or(0),
		arrival.p50_ms,
		arrival.p99_ms,
		arrival.max_ms,
		arrival.longest_burst,
		stats.audio_packets,
		stats.transport,
		info.codec.wire(),
	);
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_documented_script_parses() {
		let script = "\
			# a comment\n\
			1000 button cross 100\n\
			1500 stick left 1.0 0.0 300   # trailing comment\n\
			1800 trigger right 1.0 200\n\
			2000 key 4 50\n\
			2500 mouse move 40 -10\n\
			2600 mouse abs 0.5 0.5\n\
			2700 mouse button 0 80\n\
			2900 scroll 0 100\n";
		let s = parse_script(script).unwrap();
		assert_eq!(s.len(), 13);
		assert_eq!(s[0], (1000, Step::Buttons { mask: button::A, down: true }));
		assert_eq!(s[1], (1100, Step::Buttons { mask: button::A, down: false }));
		assert_eq!(s[2], (1500, Step::Stick { left: true, x: 1.0, y: 0.0 }));
		assert!(s.contains(&(1800, Step::Stick { left: true, x: 0.0, y: 0.0 })));
		assert!(s.contains(&(2000, Step::Event(InputEvent::Key { code: 4, down: true }))));
		assert!(s.contains(&(2050, Step::Event(InputEvent::Key { code: 4, down: false }))));
		assert!(s.contains(&(2780, Step::Event(InputEvent::PointerButton { button: 0, down: false }))));
		assert!(s.windows(2).all(|w| w[0].0 <= w[1].0), "sorted by time");
	}

	#[test]
	fn bad_lines_are_reported_with_their_number() {
		assert!(parse_script("abc button cross 1").unwrap_err().contains("line 1"));
		assert!(parse_script("\n10 button nose 1").unwrap_err().contains("line 2"));
		assert!(parse_script("10 stick up 1 1 1").is_err());
		assert!(parse_script("10 dance").is_err());
		assert!(parse_script("10 key").is_err());
	}

	#[test]
	fn button_names() {
		assert_eq!(button_mask("Cross"), Some(button::A));
		assert_eq!(button_mask("circle"), Some(button::B));
		assert_eq!(button_mask("options"), Some(button::START));
		assert_eq!(button_mask("dpad_up"), Some(button::DPAD_UP));
		assert_eq!(button_mask("DPAD-LEFT"), Some(button::DPAD_LEFT));
		assert_eq!(button_mask("up"), Some(button::DPAD_UP));
		assert_eq!(button_mask("nose"), None);
	}

	#[test]
	fn arrival_statistics() {
		let t0 = Instant::now();
		let at = |ms: &[u64]| ms.iter().map(|m| t0 + Duration::from_millis(*m)).collect::<Vec<_>>();
		// Even 16 ms spacing: no burst.
		let even = arrival_stats(&at(&[0, 16, 32, 48, 64]));
		assert!((even.p50_ms - 16.0).abs() < 0.01 && (even.max_ms - 16.0).abs() < 0.01);
		assert_eq!((even.longest_burst, even.bursts), (1, 0));
		// A 100 ms stall, then four frames at once.
		let burst = arrival_stats(&at(&[0, 16, 116, 117, 118, 119, 135]));
		assert!((burst.max_ms - 100.0).abs() < 0.01);
		assert_eq!((burst.longest_burst, burst.bursts), (4, 1));
		assert_eq!(arrival_stats(&[]).longest_burst, 0);
		assert_eq!(arrival_stats(&at(&[5])).longest_burst, 1);
	}

	#[test]
	fn parameter_set_check() {
		assert!(has_parameter_sets(Codec::H264, &[0, 0, 0, 1, 0x67, 1]));
		assert!(!has_parameter_sets(Codec::H264, &[0, 0, 0, 1, 0x65, 1]));
		assert!(has_parameter_sets(Codec::H265, &[0, 0, 0, 1, 32 << 1, 1]));
		assert!(!has_parameter_sets(Codec::H265, &[0, 0, 0, 1, 20 << 1, 1]));
	}
}
