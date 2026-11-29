//! `testhost` — a fake Pulsar host on the host engine: streams a recorded elementary stream.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pulsar_host_engine::pulsar_core::service::media;
use pulsar_host_engine::{Backends, BusyPolicy, Codec, Host, HostConfig, HostEvent, HostExtras};
use testhost::{FileVideoSource, LogInput, SilentAudio};

const HELP: &str = "\
testhost — a fake Pulsar host that loops an Annex-B elementary stream

USAGE:
    testhost --file <stream.h264|stream.h265> [options]

OPTIONS:
    --file <path>        The elementary stream to loop (must start with a keyframe)
    --codec h264|h265    Codec of the file (default: from the extension)
    --fps <n>            Frame rate to play it at (default 60)
    --size <WxH>         Picture size to report (default 1920x1080)
    --relay <host:port>  Relay to register with (default: the config's, relay.pulsardesk.com)
    --dir <path>         State directory: config.json, identity.key, host-engine.json
                         (default: ./testhost-state). The identity keeps the ID stable.
    --name <name>        Device name shown to clients
    --port <n>           Local UDP port (default: any); clients can also connect to ip:port
    --no-port-mapping    Do not ask the router for a port mapping (NAT-PMP / UPnP)
    --unattended         Let every client in (no password, no approval)
    --password <pw>      Persistent connect password (a one-time password is printed too)
    --takeover           A second client takes the stream over (default: it is refused)
    --tone <hz>          Uncompressed audio carries a sine: <hz> left, twice that right (default: silence)
    --opus-file <path>   Send these recorded Opus packets (testclient's audio.opus.bin, 10 ms each) in a loop
                         and offer no uncompressed audio: every client gets Opus
    --no-audio           No audio (default: silence — Opus, 100 packets/s, or uncompressed L16,
                         200 packets/s, for a client that asks for raw audio)
    --fake-rfi           Accept reference-frame invalidation (advertises `rfi`; the file is
                         not re-encoded: only the recovery tag is real)
    --keyframe-delay <n> Frames between a keyframe request and the IDR (default 2)
    --max-kbps <n>       Ceiling for the stream's bitrate (default 50000)
    --loss <percent>     Drop this share of outgoing media datagrams (fault injection)
    --seconds <n>        Exit after n seconds (default: run until killed)
    --verbose            Log input events and engine debug output
    --help               This text

The file is played as is: the bitrate cannot change (requests are logged), a keyframe
request jumps to the file's next IDR. Input events are logged, nothing is injected.";

struct Args {
	file: PathBuf,
	codec: Option<Codec>,
	fps: u32,
	size: (u32, u32),
	relay: Option<String>,
	dir: PathBuf,
	name: Option<String>,
	port: Option<u16>,
	port_mapping: bool,
	unattended: bool,
	password: Option<String>,
	takeover: bool,
	audio: bool,
	tone_hz: u32,
	opus_file: Option<std::path::PathBuf>,
	fake_rfi: bool,
	keyframe_delay: u32,
	max_kbps: Option<u32>,
	loss: f64,
	seconds: Option<u64>,
	verbose: bool,
}

fn parse_args() -> Result<Args, String> {
	let mut a = Args {
		file: PathBuf::new(),
		codec: None,
		fps: 60,
		size: (1920, 1080),
		relay: None,
		dir: PathBuf::from("testhost-state"),
		name: None,
		port: None,
		port_mapping: true,
		unattended: false,
		password: None,
		takeover: false,
		audio: true,
		tone_hz: 0,
		opus_file: None,
		fake_rfi: false,
		keyframe_delay: 2,
		max_kbps: None,
		loss: 0.0,
		seconds: None,
		verbose: false,
	};
	let mut it = std::env::args().skip(1);
	while let Some(arg) = it.next() {
		let mut val = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
		match arg.as_str() {
			"--help" | "-h" => {
				println!("{HELP}");
				std::process::exit(0);
			}
			"--file" => a.file = val("--file")?.into(),
			"--codec" => a.codec = Some(Codec::from_wire(&val("--codec")?).ok_or("--codec: h264 or h265")?),
			"--fps" => a.fps = val("--fps")?.parse().map_err(|_| "--fps: a number")?,
			"--size" => {
				let v = val("--size")?;
				let (w, h) = v.split_once(['x', 'X']).ok_or("--size: WxH")?;
				a.size = (w.parse().map_err(|_| "--size: WxH")?, h.parse().map_err(|_| "--size: WxH")?);
			}
			"--relay" => a.relay = Some(val("--relay")?),
			"--dir" => a.dir = val("--dir")?.into(),
			"--name" => a.name = Some(val("--name")?),
			"--port" => a.port = Some(val("--port")?.parse().map_err(|_| "--port: a number")?),
			"--no-port-mapping" => a.port_mapping = false,
			"--unattended" => a.unattended = true,
			"--password" => a.password = Some(val("--password")?),
			"--takeover" => a.takeover = true,
			"--no-audio" => a.audio = false,
			"--tone" => a.tone_hz = val("--tone")?.parse().map_err(|_| "--tone: a frequency in Hz")?,
			"--opus-file" => a.opus_file = Some(val("--opus-file")?.into()),
			"--fake-rfi" => a.fake_rfi = true,
			"--keyframe-delay" => a.keyframe_delay = val("--keyframe-delay")?.parse().map_err(|_| "--keyframe-delay: a number")?,
			"--max-kbps" => a.max_kbps = Some(val("--max-kbps")?.parse().map_err(|_| "--max-kbps: a number")?),
			"--loss" => a.loss = val("--loss")?.parse::<f64>().map_err(|_| "--loss: a percentage")? / 100.0,
			"--seconds" => a.seconds = Some(val("--seconds")?.parse().map_err(|_| "--seconds: a number")?),
			"--verbose" | "-v" => a.verbose = true,
			other => return Err(format!("unknown option {other} (see --help)")),
		}
	}
	if a.file.as_os_str().is_empty() {
		return Err("--file is required (see --help)".into());
	}
	Ok(a)
}

fn grouped(id: u32) -> String {
	let s = format!("{id:09}");
	format!("{} {} {}", &s[0..3], &s[3..6], &s[6..9])
}

#[tokio::main]
async fn main() {
	let args = match parse_args() {
		Ok(a) => a,
		Err(e) => {
			eprintln!("testhost: {e}");
			std::process::exit(2);
		}
	};
	let level = if args.verbose { "debug" } else { "info" };
	tracing_subscriber::fmt()
		.with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level)))
		.with_writer(std::io::stderr)
		.init();

	let codec = args.codec.or_else(|| match args.file.extension().and_then(|e| e.to_str()) {
		Some("h264") | Some("264") | Some("avc") => Some(Codec::H264),
		Some("h265") | Some("265") | Some("hevc") => Some(Codec::H265),
		_ => None,
	});
	let Some(codec) = codec else {
		eprintln!("testhost: cannot tell the codec from the file name: pass --codec");
		std::process::exit(2);
	};
	let stream = match std::fs::read(&args.file) {
		Ok(s) => s,
		Err(e) => {
			eprintln!("testhost: {}: {e}", args.file.display());
			std::process::exit(2);
		}
	};
	let source = match FileVideoSource::new(codec, &stream, args.fps, args.size.0, args.size.1) {
		Ok(s) => s.fake_rfi(args.fake_rfi).keyframe_delay(args.keyframe_delay),
		Err(e) => {
			eprintln!("testhost: {}: {e}", args.file.display());
			std::process::exit(2);
		}
	};
	println!("stream: {} · {} frames · {} fps · {}x{}", codec.wire(), source.frames().len(), args.fps, args.size.0, args.size.1);

	let mut config = HostConfig::load(&args.dir);
	if let Some(r) = args.relay {
		config.core.relay = r;
	}
	if let Some(n) = args.name {
		config.core.device_name = n;
	}
	if let Some(p) = args.port {
		config.core.node_port = p;
	}
	if !args.port_mapping {
		config.core.port_mapping = false;
	}
	if args.unattended {
		config.core.unattended_access = true;
	}
	if let Some(pw) = args.password {
		config.core.connect_password = pw;
	}
	if args.takeover {
		config.options.busy = BusyPolicy::Takeover;
	}
	if let Some(k) = args.max_kbps {
		config.options.max_kbps = k;
	}
	// No real display behind this host: do not announce it to the LAN's Pulsar apps.
	config.options.lan_discovery = false;

	let events = Arc::new(|ev: HostEvent| match ev {
		HostEvent::Listening { port } => println!("listening on UDP port {port}"),
		HostEvent::Registered { id } => println!("ID: {}", grouped(id)),
		HostEvent::OneTimePassword(pw) if !pw.is_empty() => println!("one-time password: {pw}"),
		HostEvent::OneTimePassword(_) => {}
		other => println!("{other:?}"),
	});
	// Recorded Opus to replay: u16 little-endian length + packet, repeated (testclient's audio.opus.bin).
	let opus_packets = match &args.opus_file {
		None => None,
		Some(path) => {
			let raw = match std::fs::read(path) {
				Ok(raw) => raw,
				Err(e) => {
					eprintln!("{}: {e}", path.display());
					std::process::exit(2);
				}
			};
			let (mut packets, mut at) = (Vec::new(), 0);
			while at + 2 <= raw.len() {
				let n = u16::from_le_bytes([raw[at], raw[at + 1]]) as usize;
				if at + 2 + n > raw.len() {
					break;
				}
				packets.push(raw[at + 2..at + 2 + n].to_vec());
				at += 2 + n;
			}
			println!("audio: {} recorded Opus packets, looped", packets.len());
			Some(Arc::new(packets))
		}
	};
	// Fault injection: drop a share of the outgoing media datagrams (video, parity,
	// retransmits; audio too), deterministically pseudo-random.
	let drop_filter = (args.loss > 0.0).then(|| {
		let state = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
		let threshold = (args.loss.clamp(0.0, 1.0) * u32::MAX as f64) as u32;
		Arc::new(move |dg: &[u8]| {
			if dg.first() == Some(&media::TAG_PROBE) {
				return false;
			}
			let mut x = state.load(Ordering::Relaxed);
			x ^= x << 13;
			x ^= x >> 7;
			x ^= x << 17;
			state.store(x, Ordering::Relaxed);
			((x >> 32) as u32) < threshold
		}) as pulsar_host_engine::DropFilter
	});
	let backends = Backends {
		video: Arc::new(source),
		audio: args.audio.then(|| Arc::new(SilentAudio { tone_hz: args.tone_hz, opus_packets: opus_packets.clone(), ..SilentAudio::new() }) as Arc<dyn pulsar_host_engine::AudioSource>),
		input: Box::new(LogInput::new(args.verbose)),
		input_features: vec![media::FEAT_MOUSE_X.to_string()],
	};
	let host = match Host::start(config, backends, events, HostExtras { approver: None, drop_filter, ..HostExtras::default() }).await {
		Ok(h) => h,
		Err(e) => {
			eprintln!("testhost: {e}");
			std::process::exit(1);
		}
	};
	if host.wait_registered(Duration::from_secs(10)).await.is_none() {
		eprintln!("testhost: not registered with the relay yet (still trying; direct connects work)");
	}
	match args.seconds {
		Some(s) => tokio::time::sleep(Duration::from_secs(s)).await,
		None => std::future::pending::<()>().await,
	}
	let c = host.counters();
	println!(
		"frames sent {} · keyframes {} · keyframe requests {} (+{} coalesced) · rfi invalidated {} / ignored {}",
		c.frames.load(Ordering::Relaxed),
		c.keyframes.load(Ordering::Relaxed),
		c.keyframe_requests.load(Ordering::Relaxed),
		c.keyframe_requests_coalesced.load(Ordering::Relaxed),
		c.rfi_invalidated.load(Ordering::Relaxed),
		c.rfi_ignored.load(Ordering::Relaxed),
	);
	host.stop().await;
}
