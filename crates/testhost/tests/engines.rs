//! End-to-end tests of the two engines against each other, in one process: a local relay, a
//! host engine streaming real PS5 encoder output from a file, and a client engine receiving
//! it — over real UDP sockets on loopback, through pulsar-core's encrypted sessions.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pulsar_client_engine::pulsar_core::service::media;
use pulsar_client_engine::pulsar_core::{self, transfer::{self, Existing, Reason, Source, State, Status, Transfers}};
use pulsar_client_engine::pulsar_core::service::InputEvent;
use pulsar_client_engine::pulsar_core::{Config, NetworkMode};
use pulsar_client_engine::{
	button, AudioFrame, AudioQuality, Client, ClientConfig, ClientError, ClientEvent, ConnectParams, EndReason, GamepadKind,
	GamepadState, MediaSink, Target, VideoFrame,
};
use pulsar_host_engine::{AudioSource, Backends, BusyPolicy, Codec, DropFilter, Feedback, Host, HostConfig, HostEvent, HostExtras};
use pulsar_rtp::annexb::{self, ParamSets};
use testhost::{FileVideoSource, LogInput, SilentAudio, SourceLog, OPUS_SILENCE_10MS_STEREO};

/// The PS5 recordings in `pulsar-rtp/tests/data/` (they show a real console's home screen, so they are not in the
/// public repository): `None` without them, and every test here then says so and passes.
fn recording(codec: Codec) -> Option<&'static [u8]> {
	let name = if codec == Codec::H264 { "ps5-1080p60.h264" } else { "ps5-1080p60.h265" };
	let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../pulsar-rtp/tests/data").join(name);
	match std::fs::read(path) {
		Ok(v) => Some(&*Box::leak(v.into_boxed_slice())),
		Err(_) => {
			eprintln!("skipped: no PS5 recording {name} (not in the public repository)");
			None
		}
	}
}

static NEXT_DIR: AtomicU32 = AtomicU32::new(0);

/// A fresh scratch directory for one test's identities.
fn scratch() -> PathBuf {
	let n = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
	let dir = std::env::temp_dir().join(format!("pulsar-engines-test-{}-{n}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).unwrap();
	dir
}

/// A running relay + host.
struct Rig {
	relay: String,
	host: Host,
	codec: Codec,
	frames: Arc<Vec<Vec<u8>>>,
	log: Arc<SourceLog>,
	input: LogInput,
	events: Arc<Mutex<Vec<HostEvent>>>,
	dir: PathBuf,
	/// The parameter sets the engine puts in front of bare keyframes.
	params: Vec<u8>,
}

struct RigOptions {
	codec: Codec,
	unattended: bool,
	password: &'static str,
	fake_rfi: bool,
	fec_from_start: Option<bool>,
	busy: BusyPolicy,
	drop_filter: Option<DropFilter>,
	fail_first_open: bool,
	/// The person at the host: answers every request with this.
	approve: Option<pulsar_host_engine::Approval>,
	/// `Config::start_view_only`.
	start_view_only: bool,
	/// The input sink takes several players (watchers of a shared stream play).
	players: bool,
	/// `HostExtras::wake_info`.
	wake: Option<(String, u64)>,
	/// `HostExtras::files`.
	files: Option<pulsar_host_engine::FsRoots>,
	/// `HostExtras::games`.
	games: Option<Arc<dyn pulsar_host_engine::GameLibrary>>,
	/// `HostExtras::copies`, into `Rig::dir` (see `HostCopies`).
	copies: Option<HostCopies>,
}

/// The host's transfers as an app sees them.
#[derive(Clone, Default)]
struct HostCopies {
	transfers: Arc<Mutex<HashMap<u64, Transfers>>>,
	status: Arc<Mutex<Vec<Status>>>,
	/// Every folder is on another file system while this is set.
	unplugged: Arc<AtomicBool>,
	drives: Vec<PathBuf>,
}

impl HostCopies {
	fn extras(&self, dir: &Path) -> pulsar_host_engine::Copies {
		let (transfers, status, unplugged) = (self.transfers.clone(), self.status.clone(), self.unplugged.clone());
		pulsar_host_engine::Copies {
			state_dir: dir.join("host-transfers"),
			received: dir.join("received"),
			file_mode: Some(0o755),
			on_start: Arc::new(move |s, _, t| drop(transfers.lock().unwrap().insert(s, t))),
			drives: self.drives.clone(),
			volume: Arc::new(move |p| if unplugged.load(Ordering::SeqCst) { None } else { pulsar_host_engine::volume_of(p) }),
			on_status: Arc::new(move |_, s| status.lock().unwrap().push(s)),
		}
	}

	fn has(&self, f: impl Fn(&Status) -> bool) -> bool {
		self.status.lock().unwrap().iter().any(f)
	}
}

/// The client's.
#[derive(Clone, Default)]
struct ClientCopies {
	transfers: Arc<Mutex<Option<Transfers>>>,
	status: Arc<Mutex<Vec<Status>>>,
}

impl ClientCopies {
	fn params(&self, dir: &Path) -> pulsar_client_engine::Copies {
		let (transfers, status, into) = (self.transfers.clone(), self.status.clone(), dir.join("client-received"));
		let mut config = pulsar_core::transfer::Config::new(dir.join("client-transfers"));
		config.accept = Arc::new(move |offer| Ok(offer.target_or(&into)));
		config.existing = Existing::Ask;
		config.on_status = Arc::new(move |s| status.lock().unwrap().push(s));
		pulsar_client_engine::Copies { config, on_session: Arc::new(move |s| *transfers.lock().unwrap() = s.map(|s| s.1)) }
	}

	fn get(&self) -> Transfers {
		self.transfers.lock().unwrap().clone().expect("a session with transfers")
	}

	fn has(&self, f: impl Fn(&Status) -> bool) -> bool {
		self.status.lock().unwrap().iter().any(f)
	}
}

/// A game folder: nested, an empty file and folder, names in other scripts, and `mb` MB in one file.
fn game(dir: &Path, mb: usize) -> PathBuf {
	let game = dir.join("Game");
	std::fs::create_dir_all(game.join("data/sub")).unwrap();
	std::fs::create_dir_all(game.join("empty")).unwrap();
	std::fs::write(game.join("zero"), b"").unwrap();
	std::fs::write(game.join("data/O\u{308}zel \u{442}\u{435}\u{441}\u{442}.txt"), b"names").unwrap();
	for i in 0..200 {
		std::fs::write(game.join(format!("data/sub/{i}.bin")), vec![i as u8; 1000 + i]).unwrap();
	}
	let big: Vec<u8> = (0..mb << 20).map(|i| (i / 7 + i / 4099) as u8).collect();
	std::fs::write(game.join("big.pak"), big).unwrap();
	game
}

/// Wait until the host has it all. A slow machine may take its time; only standing still for `limit` fails.
async fn done(host: &HostCopies, limit: Duration) {
	let (mut t0, mut before) = (Instant::now(), None);
	while !host.has(|s| s.state == State::Done) {
		let now = host.status.lock().unwrap().last().map(|s| (s.bytes, s.state));
		if now != before {
			(t0, before) = (Instant::now(), now);
		}
		assert!(t0.elapsed() < limit, "it stands still: {before:?}");
		tokio::time::sleep(Duration::from_millis(10)).await;
	}
}

/// Every path below a folder with its bytes (`None`: a folder).
fn tree(dir: &Path) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
	let mut out = std::collections::BTreeMap::new();
	let mut left = vec![dir.to_path_buf()];
	while let Some(d) = left.pop() {
		for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
			let p = e.path();
			let name = p.strip_prefix(dir).unwrap().to_path_buf();
			if p.is_dir() {
				left.push(p);
				out.insert(name, None);
			} else {
				out.insert(name, Some(std::fs::read(&p).unwrap()));
			}
		}
	}
	out
}

impl RigOptions {
	fn new(codec: Codec) -> Self {
		Self {
			codec,
			unattended: true,
			password: "",
			fake_rfi: false,
			fec_from_start: Some(false),
			busy: BusyPolicy::Refuse,
			drop_filter: None,
			fail_first_open: false,
			approve: None,
			start_view_only: false,
			players: false,
			wake: None,
			files: None,
			games: None,
			copies: None,
		}
	}
}

async fn rig(o: RigOptions) -> Option<Rig> {
	let relay = pulsar_relay::Relay::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
	let relay_addr = relay.local_addr().unwrap().to_string();
	tokio::spawn(relay.run());
	rig_in(o, relay_addr, scratch()).await
}

/// The host stops and starts again with the same relay and files.
async fn restart(rig: Rig, o: RigOptions) -> Rig {
	let Rig { host, relay, dir, .. } = rig;
	host.stop().await;
	rig_in(o, relay, dir).await.unwrap()
}

async fn rig_in(o: RigOptions, relay_addr: String, dir: PathBuf) -> Option<Rig> {
	let stream = recording(o.codec)?;
	let source = FileVideoSource::new(o.codec, stream, 60, 1920, 1080).unwrap().fake_rfi(o.fake_rfi);
	if o.fail_first_open {
		source.fail_next_open("the encoder is busy");
	}
	let (frames, log) = (source.frames(), source.log());
	let mut ps = ParamSets::new(o.codec);
	ps.apply(&mut frames[0].clone());
	let params = ps.annexb();
	assert!(!params.is_empty());

	let core = Config {
		relay: relay_addr.clone(),
		network_mode: NetworkMode::Auto,
		port_mapping: false,
		device_name: "Test Host".into(),
		unattended_access: o.unattended,
		connect_password: o.password.into(),
		start_view_only: o.start_view_only,
		..Config::default()
	};
	let mut config = HostConfig::in_memory(core, dir.join("host.key"));
	config.pairing_dir = Some(dir.clone());
	config.options.lan_discovery = false;
	config.options.fec_from_start = o.fec_from_start;
	config.options.busy = o.busy;

	let mut input = LogInput::new(false);
	input.players = o.players;
	let events = Arc::new(Mutex::new(Vec::new()));
	let sink = {
		let events = events.clone();
		Arc::new(move |ev: HostEvent| events.lock().unwrap().push(ev))
	};
	let backends = Backends {
		video: Arc::new(source),
		audio: Some(Arc::new(SilentAudio::numbered()) as Arc<dyn AudioSource>),
		input: Box::new(input.clone()),
		input_features: vec![media::FEAT_MOUSE_X.to_string()],
	};
	let approver = o.approve.map(|answer| -> pulsar_host_engine::Approver {
		Arc::new(move |_req| Box::pin(async move {
			tokio::time::sleep(Duration::from_millis(200)).await;
			answer
		}))
	});
	let wake_info = o.wake.map(|w| -> pulsar_host_engine::WakeInfoFn { Arc::new(move || Some(w.clone())) });
	let host = Host::start(config, backends, sink, HostExtras { approver, drop_filter: o.drop_filter, wake_info, files: o.files, games: o.games, copies: o.copies.map(|c| c.extras(&dir)), ..HostExtras::default() })
		.await
		.unwrap();
	host.wait_registered(Duration::from_secs(5)).await.expect("the host registers with the local relay");
	Some(Rig { relay: relay_addr, host, codec: o.codec, frames, log, input, events, dir, params })
}

impl Rig {
	fn client_config(&self, identity: &str) -> ClientConfig {
		ClientConfig {
			relay: self.relay.clone(),
			identity_path: Some(self.dir.join(identity)),
			name: "Test Client".into(),
			port_mapping: false,
			..ClientConfig::default()
		}
	}

	fn params(&self) -> ConnectParams {
		let mut p = ConnectParams::new(Target::Id(self.host.id().unwrap()));
		// No probe: it only costs a second per test.
		p.probe = false;
		p.connect_timeout = Duration::from_secs(10);
		// As the PS5 app connects: the host's games are asked for and one is started first.
		p.list_games = true;
		p.launch = Some(String::from("desktop"));
		p
	}

	/// Which file frame an access unit is (byte for byte), and whether it carried the RFI
	/// recovery tag. Panics when it is no frame of the file: nothing may arrive mangled.
	fn identify(&self, au: &[u8]) -> (usize, bool) {
		let index: HashMap<&[u8], usize> = self.frames.iter().enumerate().map(|(i, f)| (f.as_slice(), i)).collect();
		let tag = annexb::recovery_sei(self.codec);
		let (au, tagged) = match au.strip_prefix(tag.as_slice()) {
			Some(rest) => (rest, true),
			None => (au, false),
		};
		if let Some(i) = index.get(au) {
			return (*i, tagged);
		}
		// A keyframe the encoder wrote without parameter sets: the engine put them in front.
		let bare = au.strip_prefix(self.params.as_slice()).expect("an access unit that is not in the file");
		let i = *index.get(bare).expect("an access unit that is not in the file");
		assert!(annexb::au_has_irap(self.codec, bare), "parameter sets only go in front of keyframes");
		(i, tagged)
	}

	fn host_events(&self) -> Vec<HostEvent> {
		self.events.lock().unwrap().clone()
	}
}

/// Records what the client engine delivers.
#[derive(Clone, Default)]
struct Rec {
	video: Arc<Mutex<Vec<(VideoFrame, Instant)>>>,
	audio: Arc<Mutex<Vec<AudioFrame>>>,
	events: Arc<Mutex<Vec<ClientEvent>>>,
}

impl MediaSink for Rec {
	fn video(&mut self, frame: VideoFrame) {
		self.video.lock().unwrap().push((frame, Instant::now()));
	}
	fn audio(&mut self, frame: AudioFrame) {
		self.audio.lock().unwrap().push(frame);
	}
	fn event(&mut self, event: ClientEvent) {
		self.events.lock().unwrap().push(event);
	}
}

impl Rec {
	fn frames(&self) -> usize {
		self.video.lock().unwrap().len()
	}

	fn has_event(&self, f: impl Fn(&ClientEvent) -> bool) -> bool {
		self.events.lock().unwrap().iter().any(f)
	}
}

/// Wait until `cond` holds (polling), or panic with `what` after `limit`.
async fn until(what: &str, limit: Duration, cond: impl Fn() -> bool) {
	let t0 = Instant::now();
	while !cond() {
		assert!(t0.elapsed() < limit, "timed out waiting for: {what}");
		tokio::time::sleep(Duration::from_millis(10)).await;
	}
}

/// The received frames as file indices, checked to be byte-identical frames of the file.
fn indices(rig: &Rig, rec: &Rec) -> Vec<usize> {
	rec.video.lock().unwrap().iter().map(|(f, _)| rig.identify(&f.data).0).collect()
}

async fn clean_stream(codec: Codec) {
	let Some(rig) = rig(RigOptions::new(codec)).await else { return };
	let rec = Rec::default();
	let client = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(rec.clone())).await.unwrap();
	assert_eq!(client.info().codec, codec);
	assert!(client.info().host_caps.features.iter().any(|f| f == "mos"));
	until("180 frames", Duration::from_secs(10), || rec.frames() >= 180).await;
	let stats = client.stats();
	client.disconnect().await;

	// Every access unit is a frame of the file, byte for byte, in the order the source
	// produced them, starting with its first frame (a keyframe with parameter sets).
	let got = indices(&rig, &rec);
	let emitted = rig.log.emitted.lock().unwrap().clone();
	assert_eq!(got[0], 0);
	assert_eq!(got[..], emitted[..got.len()], "{codec:?}: order and content");
	{
		let v = rec.video.lock().unwrap();
		assert!(v[0].0.keyframe && v[0].0.discontinuity);
		assert!(v[0].0.data.starts_with(&rig.params), "the first frame carries its parameter sets");
		assert!(v.iter().skip(1).all(|(f, _)| !f.discontinuity), "no frame was dropped");
		assert!(v.windows(2).all(|w| w[1].0.rtp_ts.wrapping_sub(w[0].0.rtp_ts) as i32 > 0), "timestamps increase");
		// The engine asks for a keyframe at stream start: the file source jumps to its next IDR
		// two frames later. A keyframe the encoder wrote bare got the parameter sets.
		let later_key = v.iter().skip(1).find(|(f, _)| f.keyframe).expect("the requested keyframe");
		assert!(later_key.0.data.starts_with(&rig.params));
		// 60 fps pacing: 180 frames take about 3 s.
		let span = v[179].1.duration_since(v[0].1);
		assert!(span > Duration::from_millis(2500) && span < Duration::from_millis(4500), "{span:?}");
	}
	assert_eq!((stats.lost_packets, stats.keyframe_requests, stats.frames_dropped, stats.gaps), (0, 0, 0, 0));
	assert!(stats.time_to_first_frame_ms.is_some());
	assert_eq!(stats.codec, codec.wire());

	// Audio: the numbered packets arrive whole and in order.
	let audio = rec.audio.lock().unwrap();
	assert!(audio.len() > 200, "100 packets a second: {}", audio.len());
	let nums: Vec<u32> = audio
		.iter()
		.map(|a| {
			assert_eq!(a.payload_type, 97);
			assert_eq!(&a.data[..3], &OPUS_SILENCE_10MS_STEREO);
			assert_eq!(a.lost_before, 0);
			u32::from_be_bytes(a.data[3..7].try_into().unwrap())
		})
		.collect();
	assert!(nums.windows(2).all(|w| w[1] == w[0] + 1), "audio order");
	assert!(audio.windows(2).all(|w| w[1].rtp_ts.wrapping_sub(w[0].rtp_ts) == 480), "10 ms per packet at 48 kHz");
	drop(audio);

	// The host saw one session, one capture, and closed it when the client left.
	until("the capture closes", Duration::from_secs(5), || rig.log.open_now.load(Ordering::SeqCst) == 0).await;
	assert_eq!(rig.log.opens.load(Ordering::SeqCst), 1);
	until("input released", Duration::from_secs(5), || rig.input.releases.load(Ordering::SeqCst) == 1).await;
	let ev = rig.host_events();
	assert!(ev.iter().any(|e| matches!(e, HostEvent::SessionStarted { .. })));
	assert!(ev.iter().any(|e| matches!(e, HostEvent::StreamStarted { stream, .. } if stream.codec == codec && stream.audio)));
	until("session end event", Duration::from_secs(5), || {
		rig.host_events().iter().any(|e| matches!(e, HostEvent::SessionEnded { reason: "client left", .. }))
	})
	.await;
	assert!(rec.has_event(|e| matches!(e, ClientEvent::StreamLabel(l) if l.contains("1920x1080"))));
	assert!(rec.has_event(|e| *e == ClientEvent::Ended(EndReason::Local)));
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h264_arrives_byte_identical() {
	clean_stream(Codec::H264).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h265_arrives_byte_identical() {
	clean_stream(Codec::H265).await;
}

/// A deterministic pseudo-random drop of `permille` ‰ of the video-path datagrams.
fn random_video_loss(permille: u32) -> DropFilter {
	let state = AtomicU64::new(0x2545_F491_4F6C_DD1D);
	Arc::new(move |dg: &[u8]| {
		if !matches!(dg.first(), Some(&media::TAG_VIDEO) | Some(&media::TAG_FEC_RS) | Some(&media::TAG_FEC)) {
			return false;
		}
		let mut x = state.load(Ordering::Relaxed);
		x ^= x << 13;
		x ^= x >> 7;
		x ^= x << 17;
		state.store(x, Ordering::Relaxed);
		(x >> 40) % 1000 < permille as u64
	})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn random_loss_is_repaired_by_fec_and_nack() {
	let mut o = RigOptions::new(Codec::H264);
	o.fec_from_start = Some(true); // parity from the first frame, as on a WAN path
	o.drop_filter = Some(random_video_loss(30));
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	// A fixed rate: this test is about repair, not about the controller's reaction to loss.
	p.adaptive = false;
	p.bitrate_kbps = 8000;
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("300 frames", Duration::from_secs(15), || rec.frames() >= 300).await;
	// Let the last 2 s window close so its repairs are counted.
	tokio::time::sleep(Duration::from_millis(2100)).await;
	let stats = client.stats();
	client.disconnect().await;

	let got = indices(&rig, &rec);
	let emitted = rig.log.emitted.lock().unwrap().clone();
	// 3 % of the packets were dropped on the wire…
	assert!(stats.fec_recovered > 0, "parity rebuilt nothing: {stats:?}");
	assert!(stats.fec_recovered + stats.nack_recovered >= 20, "{stats:?}");
	// …and repair got (nearly) all of them back: the client saw the stream the source produced.
	let delivered = got.len() as f64 / (emitted.len() as f64).max(1.0);
	assert!(delivered > 0.9, "only {delivered:.2} of the frames arrived: {stats:?}");
	assert!(stats.keyframe_requests <= 2, "repair should not need keyframes: {stats:?}");
	rig.host.stop().await;
}

/// Drops every video-path datagram while `on` is set — and every later copy of the frames
/// that fell into the dark, so a retransmit cannot bring them back (on a real path a burst
/// longer than the client's repair window is gone for good; on loopback, with a 0.3 ms round
/// trip, NACK would otherwise repair even a 400 ms hole from the host's retransmit ring).
fn blackout(on: Arc<AtomicBool>) -> DropFilter {
	let lost: Mutex<std::collections::HashSet<u32>> = Mutex::new(Default::default());
	Arc::new(move |dg: &[u8]| match dg.first() {
		Some(&media::TAG_VIDEO) if dg.len() >= 13 => {
			let ts = u32::from_be_bytes([dg[5], dg[6], dg[7], dg[8]]);
			let mut lost = lost.lock().unwrap();
			if on.load(Ordering::Relaxed) {
				lost.insert(ts);
			}
			lost.contains(&ts)
		}
		Some(&media::TAG_FEC_RS) | Some(&media::TAG_FEC) => on.load(Ordering::Relaxed),
		_ => false,
	})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_burst_gets_a_keyframe_and_the_stream_goes_on() {
	let dark = Arc::new(AtomicBool::new(false));
	let mut o = RigOptions::new(Codec::H264);
	o.drop_filter = Some(blackout(dark.clone()));
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	p.adaptive = false;
	p.bitrate_kbps = 8000;
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("60 frames", Duration::from_secs(10), || rec.frames() >= 60).await;
	let key_requests_before = rig.log.keyframe_requests.load(Ordering::SeqCst);

	// 400 ms without a single video packet: far beyond what NACK or parity can repair.
	dark.store(true, Ordering::Relaxed);
	tokio::time::sleep(Duration::from_millis(400)).await;
	dark.store(false, Ordering::Relaxed);
	let at_light = rec.frames();

	// The client asks for a keyframe, the host's source produces one, the stream resumes.
	until("the stream resumes", Duration::from_secs(10), || rec.frames() >= at_light + 120).await;
	let stats = client.stats();
	client.disconnect().await;
	assert!(stats.keyframe_requests >= 1, "{stats:?}");
	assert!(stats.lost_packets > 0 && stats.gaps >= 1, "{stats:?}");
	assert!(rig.log.keyframe_requests.load(Ordering::SeqCst) > key_requests_before, "the encoder was asked for a keyframe");
	// What arrived is still the file's frames, byte for byte, and the first frame after the
	// blackout is a keyframe with its parameter sets.
	indices(&rig, &rec);
	let v = rec.video.lock().unwrap();
	let resume = v.iter().skip(60).find(|(f, _)| f.discontinuity).expect("a discontinuity after the burst");
	assert!(resume.0.keyframe && resume.0.data.starts_with(&rig.params));
	assert_eq!(v.iter().filter(|(f, _)| f.discontinuity).count(), 2, "stream start + one resume");
	drop(v);
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rfi_heals_a_lost_frame_without_a_keyframe() {
	// The filter drops every copy (first send and retransmits) of ONE frame: the one whose
	// timestamp it sees first after `arm` is set.
	let arm = Arc::new(AtomicBool::new(false));
	let victim: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
	let filter: DropFilter = {
		let (arm, victim) = (arm.clone(), victim.clone());
		Arc::new(move |dg: &[u8]| {
			if dg.first() != Some(&media::TAG_VIDEO) || dg.len() < 13 {
				return false;
			}
			let ts = u32::from_be_bytes([dg[5], dg[6], dg[7], dg[8]]);
			let mut v = victim.lock().unwrap();
			if v.is_none() && arm.swap(false, Ordering::SeqCst) {
				*v = Some(ts);
			}
			*v == Some(ts)
		})
	};
	let mut o = RigOptions::new(Codec::H265);
	o.fake_rfi = true;
	o.drop_filter = Some(filter);
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	p.adaptive = false;
	p.bitrate_kbps = 8000;
	p.fec = false; // parity would simply rebuild the frame
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	assert!(client.info().rfi, "the host advertises rfi and the client uses it");
	until("90 frames", Duration::from_secs(10), || rec.frames() >= 90).await;
	let key_requests_before = rig.log.keyframe_requests.load(Ordering::SeqCst);
	arm.store(true, Ordering::SeqCst);
	until("a frame is lost", Duration::from_secs(5), || victim.lock().unwrap().is_some()).await;
	let at_loss = rec.frames();
	until("the stream goes on", Duration::from_secs(10), || rec.frames() >= at_loss + 120).await;
	let stats = client.stats();
	client.disconnect().await;

	// The client reported the hole, the host invalidated the lost frame and tagged the next
	// one; the client resumed there — no keyframe was asked for.
	assert!(stats.rfi_requests >= 1, "{stats:?}");
	assert_eq!(stats.keyframe_requests, 0, "{stats:?}");
	assert_eq!(rig.log.keyframe_requests.load(Ordering::SeqCst), key_requests_before);
	assert!(!rig.log.invalidations.lock().unwrap().is_empty());
	let counters = rig.host.counters();
	assert!(counters.rfi_invalidated.load(Ordering::Relaxed) >= 1);
	assert_eq!(counters.rfi_tagged.load(Ordering::Relaxed), 1);
	{
		let v = rec.video.lock().unwrap();
		let tagged: Vec<&VideoFrame> = v.iter().map(|(f, _)| f).filter(|f| f.recovery_point).collect();
		assert_eq!(tagged.len(), 1);
		assert!(tagged[0].discontinuity && !tagged[0].keyframe);
		let (_, was_tagged) = rig.identify(&tagged[0].data);
		assert!(was_tagged);
	}
	// Only a couple of frames are missing around the lost one.
	assert!(stats.frames_dropped <= 6, "{stats:?}");
	indices(&rig, &rec);
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_reaches_the_sink_and_feedback_comes_back() {
	let Some(rig) = rig(RigOptions::new(Codec::H265)).await else { return };
	let rec = Rec::default();
	let client = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(rec.clone())).await.unwrap();
	// Input belongs to the client that has the stream.
	until("the stream starts", Duration::from_secs(10), || rec.frames() >= 5).await;

	let mut pad = GamepadState::default();
	pad.set(button::A, true);
	pad.left_x = 12_345;
	pad.right_trigger = 200;
	client.send_gamepad(0, GamepadKind::Ds5, pad);
	client.send_input(InputEvent::Key { code: 30, down: true });
	client.send_input(InputEvent::Key { code: 30, down: false });
	client.send_input(InputEvent::PointerRelative { dx: 3.5, dy: -1.0 });
	client.send_input(InputEvent::PointerButton { button: 0, down: true });
	client.send_input(InputEvent::Scroll { dx: 0.0, dy: 100.0 });
	until("the input arrives", Duration::from_secs(5), || rig.input.events.lock().unwrap().len() >= 6).await;
	{
		let got = rig.input.events.lock().unwrap();
		assert!(got.iter().any(|e| matches!(e, InputEvent::GamepadSlot { slot: 0, kind: GamepadKind::Ds5, state, .. } if *state == pad)));
		let keys: Vec<bool> = got.iter().filter_map(|e| if let InputEvent::Key { code: 30, down } = e { Some(*down) } else { None }).collect();
		assert_eq!(keys, vec![true, false], "key edges in order");
		assert!(got.contains(&InputEvent::PointerRelative { dx: 3.5, dy: -1.0 }));
		assert!(got.contains(&InputEvent::PointerButton { button: 0, down: true }));
		assert!(got.contains(&InputEvent::Scroll { dx: 0.0, dy: 100.0 }));
	}
	// The pad's state is repeated about once a second (hosts hold the last state).
	let pads = || rig.input.events.lock().unwrap().iter().filter(|e| matches!(e, InputEvent::GamepadSlot { .. })).count();
	until("the pad state is repeated", Duration::from_secs(4), || pads() >= 2).await;

	// Feedback: the game rumbles the pad.
	rig.input.feedback.lock().unwrap().push(Feedback::Rumble { slot: 0, large: 255, small: 64 });
	until("rumble reaches the client", Duration::from_secs(5), || {
		rec.has_event(|e| *e == ClientEvent::Rumble { slot: 0, large: 255, small: 64 })
	})
	.await;

	// The host kicks the client: it is told at once, and the input is released.
	rig.host.kick_all();
	until("the client sees the host's Bye", Duration::from_secs(5), || rec.has_event(|e| *e == ClientEvent::Ended(EndReason::HostBye))).await;
	until("input released", Duration::from_secs(5), || rig.input.releases.load(Ordering::SeqCst) == 1).await;
	assert!(!client.is_running());
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raw_audio_arrives_as_l16_in_play_order_and_losses_are_counted() {
	// Lose one audio packet for good: number 300 of the uncompressed stream, and all parity
	// (which would otherwise rebuild it).
	let filter: DropFilter = Arc::new(|dg: &[u8]| match dg.first() {
		Some(&media::TAG_AUDIO_FEC) => true,
		Some(&media::TAG_AUDIO) => dg.len() == 1 + 12 + 960 && dg[13..17] == 300u32.to_be_bytes(),
		_ => false,
	});
	let mut o = RigOptions::new(Codec::H265);
	o.drop_filter = Some(filter);
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	p.audio_quality = AudioQuality::Raw;
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	assert!(client.info().host_caps.features.iter().any(|f| f == "audio_raw"));
	assert_eq!(client.info().audio_quality, AudioQuality::Raw);
	until("500 audio packets", Duration::from_secs(10), || rec.audio.lock().unwrap().len() >= 500).await;
	let stats = client.stats();
	client.disconnect().await;

	let audio = rec.audio.lock().unwrap();
	// Uncompressed L16: payload type 98, 5 ms = 240 samples per channel = 960 bytes.
	assert!(audio.iter().all(|a| a.payload_type == 98 && a.data.len() == 960));
	let n = |a: &AudioFrame| u32::from_be_bytes(a.data[..4].try_into().unwrap());
	assert_eq!(n(&audio[0]), 0, "from the stream's first packet");
	// In play order, nothing twice; exactly packet 300 is missing and reported as one lost
	// packet in front of 301, whose timestamp is two packets after 299's.
	let at = audio.iter().position(|a| n(a) == 301).expect("packet 301");
	for (i, w) in audio.windows(2).enumerate() {
		let (step, lost) = if i + 1 == at { (2, 1) } else { (1, 0) };
		assert_eq!(n(&w[1]), n(&w[0]) + step, "order at {i}");
		assert_eq!(w[1].lost_before, lost, "lost_before at {i}");
		assert_eq!(w[1].rtp_ts.wrapping_sub(w[0].rtp_ts), 240 * step, "5 ms per packet");
		assert!(!w[1].restart);
	}
	assert_eq!(stats.audio_lost, 1);
	drop(audio);
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn passwords_gate_the_host() {
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.password = "correct horse";
	let Some(rig) = rig(o).await else { return };
	let otp = rig.host.one_time_password();
	assert_eq!(otp.len(), 9);

	// No password: the host says one is needed (nobody is there to approve).
	let rec = Rec::default();
	let err = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(rec.clone())).await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");

	// A wrong one.
	let mut p = rig.params();
	p.password = "wrong".into();
	let err = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.err().expect("refused");
	assert!(matches!(err, ClientError::WrongPassword), "{err:?}");
	assert_eq!(rec.frames(), 0);

	// The connect password (proven by PAKE: it never travels).
	let mut p = rig.params();
	p.password = "correct horse".into();
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("frames after the password", Duration::from_secs(10), || rec.frames() >= 10).await;
	client.disconnect().await;
	until("the capture closes", Duration::from_secs(5), || rig.log.open_now.load(Ordering::SeqCst) == 0).await;

	// The one-time password, typed without its dash and in capitals; it is used up.
	let rec2 = Rec::default();
	let mut p = rig.params();
	p.password = otp.replace('-', "").to_uppercase();
	let client = Client::connect(&rig.client_config("b.key"), p.clone(), Box::new(rec2.clone())).await.unwrap();
	until("frames after the one-time password", Duration::from_secs(10), || rec2.frames() >= 10).await;
	client.disconnect().await;
	assert_ne!(rig.host.one_time_password(), otp, "rotated after use");
	let err = Client::connect(&rig.client_config("c.key"), p, Box::new(Rec::default())).await.err().expect("refused");
	assert!(matches!(err, ClientError::WrongPassword), "{err:?}");

	// Two clients got in, by the two credentials. (The refused ones are still in the host's
	// 60 s approval race: a client that gives up just goes away, as the apps' clients do.)
	let ev = rig.host_events();
	assert!(ev.iter().any(|e| matches!(e, HostEvent::SessionStarted { via: pulsar_host_engine::AuthVia::Password, .. })));
	assert!(ev.iter().any(|e| matches!(e, HostEvent::SessionStarted { via: pulsar_host_engine::AuthVia::OneTime, .. })));
	assert_eq!(ev.iter().filter(|e| matches!(e, HostEvent::SessionStarted { .. })).count(), 2);
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_prompt_takes_the_password_typed_and_a_cancel_says_goodbye() {
	use std::sync::atomic::AtomicU8;
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.password = "correct horse";
	let Some(rig) = rig(o).await else { return };
	let prompt = |asks: &Arc<AtomicU8>| {
		let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
		(tx, pulsar_client_engine::PasswordPrompt { asks: asks.clone(), passwords: Arc::new(tokio::sync::Mutex::new(rx)) })
	};

	// No password: the attempt says one is needed and waits; a wrong one is "wrong"; the right one gets in.
	let asks = Arc::new(AtomicU8::new(0));
	let (typed, pr) = prompt(&asks);
	let mut p = rig.params();
	p.prompt = Some(pr);
	p.approval_wait = Duration::from_secs(30);
	let rec = Rec::default();
	let (config, sink) = (rig.client_config("a.key"), Box::new(rec.clone()));
	let attempt = tokio::spawn(async move { Client::connect(&config, p, sink).await });
	until("the password is asked for", Duration::from_secs(10), || asks.load(Ordering::SeqCst) == pulsar_client_engine::PROMPT_NEEDED).await;
	asks.store(0, Ordering::SeqCst);
	typed.send("wrong".into()).unwrap();
	until("a wrong password is said to be wrong", Duration::from_secs(10), || asks.load(Ordering::SeqCst) == pulsar_client_engine::PROMPT_WRONG).await;
	typed.send("correct horse".into()).unwrap();
	let client = attempt.await.unwrap().expect("in with the password typed");
	until("frames", Duration::from_secs(10), || rec.frames() >= 10).await;
	client.disconnect().await;

	// Cancelled while asked: it ends at once, as cancelled.
	let asks = Arc::new(AtomicU8::new(0));
	let (_typed, pr) = prompt(&asks);
	let cancel = Arc::new(tokio::sync::Notify::new());
	let mut p = rig.params();
	p.prompt = Some(pr);
	p.cancel = Some(cancel.clone());
	p.approval_wait = Duration::from_secs(30);
	let config = rig.client_config("b.key");
	let attempt = tokio::spawn(async move { Client::connect(&config, p, Box::new(Rec::default())).await });
	until("asked", Duration::from_secs(10), || asks.load(Ordering::SeqCst) == pulsar_client_engine::PROMPT_NEEDED).await;
	let t = std::time::Instant::now();
	cancel.notify_one();
	let err = attempt.await.unwrap().err().expect("cancelled");
	assert!(matches!(err, ClientError::Cancelled), "{err:?}");
	assert!(t.elapsed() < Duration::from_secs(2));
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_connects_without_a_password() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	let Some(rig) = rig(o).await else { return };
	let paired = |rec: &Rec| {
		rec.events.lock().unwrap().iter().find_map(|e| match e {
			ClientEvent::Data(DataMsg::PairResult { paired, reason }) => Some((*paired, reason.clone())),
			_ => None,
		})
	};

	// In by the one-time password, then the pairing request.
	let rec = Rec::default();
	let mut p = rig.params();
	p.password = rig.host.one_time_password();
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	client.send_data(DataMsg::PairRequest { name: "Laptop".into() });
	until("the pairing answer", Duration::from_secs(5), || paired(&rec).is_some()).await;
	assert_eq!(paired(&rec), Some((true, String::new())));
	client.disconnect().await;
	let list = pulsar_host_engine::pairing::paired_devices(&rig.dir);
	assert_eq!(list.len(), 1);
	assert_eq!(list[0].name, "Laptop");
	// Past the reconnect grace (it would let the device in first).
	until("the session ends", Duration::from_secs(5), || rig.host_events().iter().any(|e| matches!(e, HostEvent::SessionEnded { .. }))).await;
	rig.host.forget_grace();

	// The same device again: no password, it streams.
	let rec = Rec::default();
	let client = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(rec.clone())).await.unwrap();
	until("frames without a password", Duration::from_secs(10), || rec.frames() >= 10).await;
	client.disconnect().await;
	assert!(rig.host_events().iter().any(|e| matches!(e, HostEvent::SessionStarted { via: pulsar_host_engine::AuthVia::Paired, .. })));
	assert!(pulsar_host_engine::pairing::paired_devices(&rig.dir)[0].last_seen > 0);

	// Another device still needs one.
	let err = Client::connect(&rig.client_config("b.key"), rig.params(), Box::new(Rec::default())).await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");

	// Forgotten on the console: the paired device needs a password again.
	assert_eq!(pulsar_host_engine::pairing::forget_all(&rig.dir), 1);
	until("the session ends", Duration::from_secs(5), || rig.host_events().iter().filter(|e| matches!(e, HostEvent::SessionEnded { .. })).count() >= 2).await;
	rig.host.forget_grace();
	let err = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(Rec::default())).await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_let_in_moments_ago_reconnects_without_the_password() {
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	let Some(rig) = rig(o).await else { return };
	let mut p = rig.params();
	p.password = rig.host.one_time_password();
	let rec = Rec::default();
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("frames", Duration::from_secs(10), || rec.frames() >= 5).await;
	client.disconnect().await;

	// The same device again (the one-time password is used up): let in by the grace.
	let rec = Rec::default();
	let client = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(rec.clone())).await.unwrap();
	until("frames again", Duration::from_secs(10), || rec.frames() >= 5).await;
	client.disconnect().await;
	assert!(rig.host_events().iter().any(|e| matches!(e, HostEvent::SessionStarted { via: pulsar_host_engine::AuthVia::PreAuth, .. })));

	// Another device has no grace; and new access rules end the grace.
	let err = Client::connect(&rig.client_config("b.key"), rig.params(), Box::new(Rec::default())).await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");
	rig.host.set_access(false, "secret", "");
	let err = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(Rec::default())).await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");

	// Connected while the password is removed: its session goes on, but leaves no grace.
	let mut p = rig.params();
	p.password = String::from("secret");
	let rec = Rec::default();
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	rig.host.set_access(false, "", "");
	let before = rec.frames();
	until("it still streams", Duration::from_secs(10), || rec.frames() >= before + 30).await;
	client.disconnect().await;
	until("the session ends", Duration::from_secs(5), || rig.host.sessions() == 0).await;
	let err = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(Rec::default())).await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_only_device_watches_and_its_input_is_dropped() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.approve = Some(pulsar_host_engine::Approval::ViewOnly);
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	p.approval_wait = Duration::from_secs(10);
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("it watches", Duration::from_secs(10), || rec.frames() >= 10).await;
	until("it is told", Duration::from_secs(5), || {
		rec.has_event(|e| matches!(e, ClientEvent::Data(DataMsg::InputUnavailable { reason }) if reason == "view_only"))
	})
	.await;
	let mut pad = GamepadState::default();
	pad.set(button::A, true);
	client.send_gamepad(0, GamepadKind::Ds5, pad);
	client.send_input(InputEvent::Key { code: 30, down: true });
	tokio::time::sleep(Duration::from_millis(800)).await;
	assert!(rig.input.events.lock().unwrap().is_empty(), "a watcher's input reached the console");

	// It cannot pair, and it gives no grace: the next connect is asked again.
	client.send_data(DataMsg::PairRequest { name: "watcher".into() });
	until("the pairing answer", Duration::from_secs(5), || {
		rec.has_event(|e| matches!(e, ClientEvent::Data(DataMsg::PairResult { paired: false, .. })))
	})
	.await;
	client.disconnect().await;
	assert!(rig.host_events().iter().any(|e| matches!(e, HostEvent::SessionStarted { peer, via: pulsar_host_engine::AuthVia::Operator } if peer.view_only)));
	let mut p = rig.params();
	p.approval_wait = Duration::from_secs(10);
	let rec = Rec::default();
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	client.disconnect().await;
	let started: Vec<_> = rig
		.host_events()
		.into_iter()
		.filter_map(|e| if let HostEvent::SessionStarted { via, .. } = e { Some(via) } else { None })
		.collect();
	assert_eq!(started, vec![pulsar_host_engine::AuthVia::Operator; 2]);
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_connection_starts_without_control_until_the_host_gives_it() {
	let mut o = RigOptions::new(Codec::H264);
	o.start_view_only = true;
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let client = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(rec.clone())).await.unwrap();
	until("it watches", Duration::from_secs(10), || rec.frames() >= 10).await;
	let session = rig
		.host_events()
		.into_iter()
		.find_map(|e| match e {
			HostEvent::SessionStarted { peer, .. } => Some(peer),
			_ => None,
		})
		.expect("a session");
	assert!(session.blocked && !session.view_only, "{session:?}");
	let mut pad = GamepadState::default();
	pad.set(button::A, true);
	client.send_gamepad(0, GamepadKind::Ds5, pad);
	client.send_input(InputEvent::Key { code: 30, down: true });
	tokio::time::sleep(Duration::from_millis(800)).await;
	assert!(rig.input.events.lock().unwrap().is_empty(), "input reached the console before control was given");

	// Control given: its input arrives.
	rig.host.set_blocked(session.session, false);
	client.send_input(InputEvent::Key { code: 31, down: true });
	until("the key arrives", Duration::from_secs(5), || {
		rig.input.events.lock().unwrap().iter().any(|e| matches!(e, InputEvent::Key { code: 31, down: true }))
	})
	.await;

	// Taken again: what it held is released, and its input is dropped again.
	let releases = rig.input.releases.load(Ordering::SeqCst);
	rig.host.set_blocked(session.session, true);
	assert_eq!(rig.input.releases.load(Ordering::SeqCst), releases + 1, "held input released on block");
	let seen = rig.input.events.lock().unwrap().len();
	client.send_input(InputEvent::Key { code: 32, down: true });
	tokio::time::sleep(Duration::from_millis(500)).await;
	assert!(!rig.input.events.lock().unwrap()[seen..].iter().any(|e| matches!(e, InputEvent::Key { code: 32, .. })));
	client.disconnect().await;
	rig.host.stop().await;
}

/// Notes the games it is told to start.
#[derive(Default)]
struct LogGames(Mutex<Vec<String>>);

impl pulsar_host_engine::GameLibrary for LogGames {
	fn list(&self) -> Vec<pulsar_client_engine::pulsar_core::GameInfo> {
		Vec::new()
	}
	fn launch(&self, id: &str) {
		self.0.lock().unwrap().push(id.into());
	}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_control_there_are_no_files_clipboard_launches_or_silent_pairing() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	let folder = scratch();
	std::fs::write(folder.join("save.bin"), b"data").unwrap();
	let games = Arc::new(LogGames::default());
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.start_view_only = true;
	o.files = Some(pulsar_host_engine::FsRoots(vec![(String::from("d"), folder.clone())], Vec::new()));
	o.games = Some(games.clone());
	o.copies = Some(HostCopies::default());
	let Some(rig) = rig(o).await else { return };
	let upload = rig.dir.join("received/up");
	let rec = Rec::default();
	let mut p = rig.params();
	p.password = rig.host.one_time_password();
	p.launch = Some(String::from("CUSA00001"));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("it watches", Duration::from_secs(10), || rec.frames() >= 10).await;
	let ask = |id: u32| {
		client.send_data(DataMsg::Clipboard("text".into()));
		client.send_data(DataMsg::FsList { path: "d".into() });
		client.send_data(DataMsg::FsGet { path: "d/save.bin".into() });
		client.send_data(DataMsg::FileBegin { id, name: "up".into(), size: 2, chunks: 1 });
	};
	let finish = |id: u32| {
		client.send_data(DataMsg::FileChunk { id, index: 0, data: vec![1, 2] });
		client.send_data(DataMsg::FileEnd { id });
	};
	let listed = |e: &ClientEvent| matches!(e, ClientEvent::Data(DataMsg::FsEntries { entries, .. }) if entries.iter().any(|e| e.name == "save.bin"));
	let refused = |e: &ClientEvent| matches!(e, ClientEvent::Data(DataMsg::FsEntries { entries, .. }) if entries.iter().any(|e| e.sentinel));
	let content = |e: &ClientEvent| matches!(e, ClientEvent::Data(DataMsg::FileChunk { .. }));
	let took = || rig.host_events().iter().any(|e| matches!(e, HostEvent::Clipboard { .. })) || upload.exists();

	ask(1);
	tokio::time::sleep(Duration::from_millis(300)).await;
	finish(1);
	client.send_data(DataMsg::PairRequest { name: "Laptop".into() });
	until("the refusals", Duration::from_secs(5), || {
		rec.has_event(refused) && rec.has_event(|e| matches!(e, ClientEvent::Data(DataMsg::PairResult { paired: false, .. })))
	})
	.await;
	tokio::time::sleep(Duration::from_millis(500)).await;
	assert!(!rec.has_event(listed) && !rec.has_event(content), "files without control");
	assert!(!took(), "clipboard or upload without control");
	assert!(games.0.lock().unwrap().is_empty(), "a launch without control");
	assert!(pulsar_host_engine::pairing::paired_devices(&rig.dir).is_empty());

	// Control given: all of it works.
	let session = started(&rig)[0].session;
	rig.host.set_blocked(session, false);
	ask(2);
	tokio::time::sleep(Duration::from_millis(300)).await;
	finish(2);
	until("the files", Duration::from_secs(5), || rec.has_event(listed) && rec.has_event(content)).await;
	until("the upload and the clipboard", Duration::from_secs(5), || {
		rig.host_events().iter().any(|e| matches!(e, HostEvent::Clipboard { .. })) && std::fs::read(&upload).is_ok_and(|d| d == [1, 2])
	})
	.await;
	client.disconnect().await;
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&folder);
}

/// A folder comes in next to a stream: the picture does not suffer. `COPY_MB`: the size (16).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_stream_goes_on_while_a_folder_comes_in() {
	let mb: usize = std::env::var("COPY_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(16);
	let mut o = RigOptions::new(Codec::H264);
	o.copies = Some(HostCopies::default());
	let Some(rig) = rig(o).await else { return };
	let from = game(&rig.dir.join("from"), mb);
	let (rec, copies) = (Rec::default(), ClientCopies::default());
	let mut p = rig.params();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("frames", Duration::from_secs(10), || rec.frames() >= 60).await;
	let handles = || std::fs::read_dir("/proc/self/fd").map(|d| d.count()).unwrap_or(0);

	let (t0, before, open) = (Instant::now(), rec.frames(), handles());
	copies.get().send(vec![Source::path(&from)], "");
	let mut most = 0;
	while !copies.has(|s| s.state == State::Done) {
		assert!(t0.elapsed() < Duration::from_secs(300), "the copy does not end: {:?}", copies.status.lock().unwrap().last());
		most = most.max(handles());
		tokio::time::sleep(Duration::from_millis(5)).await;
	}
	let copied = t0.elapsed();
	tokio::time::sleep(Duration::from_secs(2).saturating_sub(t0.elapsed())).await;
	let (took, frames, stats) = (t0.elapsed(), rec.frames() - before, client.stats());
	client.disconnect().await;
	let fps = frames as f64 / took.as_secs_f64();
	println!("{mb} MB in {:.1} s next to {fps:.1} frames a second, {} more handles", copied.as_secs_f64(), most.saturating_sub(open));
	assert!(fps > 45.0 && stats.frames_dropped == 0, "{fps:.1} of 60 frames a second: {stats:?}");
	// (Both ends are in this process.)
	assert!(most <= open + 40, "{open} open files grew to {most}");
	assert!(tree(&from) == tree(&rig.dir.join("received/Game")), "the folder arrived as it is");
	rig.host.stop().await;
}

/// The console slept, or the app went: the host is new, the client connects again, and the copy goes on from where it
/// was, into the same folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_goes_on_after_the_host_went_away() {
	let host = HostCopies::default();
	let options = || {
		let mut o = RigOptions::new(Codec::H264);
		o.copies = Some(host.clone());
		o
	};
	let Some(mut rig) = rig(options()).await else { return };
	let from = game(&rig.dir.join("from"), 60);
	let copies = ClientCopies::default();
	let mut id = String::new();
	for round in 0..2 {
		let mut p = rig.params();
		p.copies = Some(copies.params(&rig.dir));
		let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
		if round == 0 {
			id = copies.get().send(vec![Source::path(&from)], "");
			until("some of it", Duration::from_secs(60), || host.has(|s| s.bytes > 20 << 20)).await;
			host.transfers.lock().unwrap().clear();
			rig = restart(rig, options()).await;
			until("it says so", Duration::from_secs(20), || {
				host.status.lock().unwrap().last().is_some_and(|s| s.state == State::Paused(Reason::Disconnected))
			})
			.await;
			client.disconnect().await;
			assert_eq!(transfer::stored(&rig.dir.join("host-transfers")).len(), 1);
			host.status.lock().unwrap().clear();
			copies.status.lock().unwrap().clear();
		} else {
			// By itself.
			until("the rest", Duration::from_secs(120), || host.has(|s| s.state == State::Done)).await;
			let first = host.status.lock().unwrap().iter().find(|s| s.state == State::Running && s.bytes > 0).cloned().unwrap();
			assert!(first.bytes > 10 << 20, "it started over: {first:?}");
			assert_eq!(first.id, id);
			client.disconnect().await;
		}
	}
	assert!(tree(&from) == tree(&rig.dir.join("received/Game")));
	assert_eq!(std::fs::read_dir(rig.dir.join("received")).unwrap().count(), 1, "no second folder, no rest");
	rig.host.stop().await;
}

/// A client's download goes on after a restart of the host: the path is looked up again, with the checks it had at first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_download_goes_on_after_the_host_went_away() {
	let host = HostCopies::default();
	let shared = scratch();
	let from = game(&shared, 60);
	std::fs::create_dir_all(from.join("secret")).unwrap();
	std::fs::write(from.join("secret/key"), b"key").unwrap();
	let options = || {
		let mut o = RigOptions::new(Codec::H264);
		o.files = Some(pulsar_host_engine::FsRoots(vec![("d".into(), shared.clone())], vec!["secret".into()]));
		o.copies = Some(host.clone());
		o
	};
	let Some(mut rig) = rig(options()).await else { return };
	let (copies, into) = (ClientCopies::default(), rig.dir.join("fetched"));
	std::fs::create_dir_all(&into).unwrap();
	for round in 0..2 {
		let mut p = rig.params();
		p.copies = Some(copies.params(&rig.dir));
		let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
		if round == 0 {
			copies.get().fetch("d/Game", true, &into);
			until("some of it", Duration::from_secs(60), || copies.has(|s| s.bytes > 20 << 20)).await;
			host.transfers.lock().unwrap().clear();
			rig = restart(rig, options()).await;
			client.disconnect().await;
			assert!(!copies.has(|s| s.state == State::Done), "too fast for this test");
			copies.status.lock().unwrap().clear();
		} else {
			until("the rest", Duration::from_secs(120), || copies.has(|s| s.state == State::Done)).await;
			let first = copies.status.lock().unwrap().iter().find(|s| s.state == State::Running && s.bytes > 0).cloned().unwrap();
			assert!(first.bytes > 10 << 20, "it started over: {first:?}");
			client.disconnect().await;
		}
	}
	let mut want = tree(&from);
	want.retain(|p, _| !p.starts_with("secret"));
	assert!(tree(&into.join("Game")) == want, "all but what is hidden");
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&shared);
}

/// A copy into a folder that is not there leaves nothing on the host, so only the device that sends it can go on with it
/// (the console's list offers no "Continue" then).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_could_not_begin_goes_on_from_the_other_side() {
	let host = HostCopies::default();
	let mut o = RigOptions::new(Codec::H264);
	let shared = scratch();
	o.files = Some(pulsar_host_engine::FsRoots(vec![("d".into(), shared.clone())], vec![]));
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	let one = rig.dir.join("one.txt");
	std::fs::write(&one, b"1").unwrap();
	let copies = ClientCopies::default();
	let mut p = rig.params();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
	let id = copies.get().send(vec![Source::path(&one)], "d/later");
	let stands = |s: &Status| s.id == id && s.state == State::Paused(Reason::NoFolder);
	until("it stands", Duration::from_secs(20), || host.has(stands) && copies.has(stands)).await;
	assert!(host.status.lock().unwrap().iter().all(|s| s.folder.is_none()), "the list knows it by that");
	std::fs::create_dir_all(shared.join("later")).unwrap();
	let here = host.transfers.lock().unwrap().values().next().cloned().unwrap();
	here.resume(&id);
	tokio::time::sleep(Duration::from_secs(3)).await;
	assert!(!host.has(|s| matches!(s.state, State::Running | State::Done)));
	copies.get().resume(&id);
	until("the copy", Duration::from_secs(20), || host.has(|s| s.id == id && s.state == State::Done)).await;
	assert_eq!(std::fs::read(shared.join("later/one.txt")).unwrap(), b"1");
	client.disconnect().await;
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&shared);
}

/// Sent again at once after a cancel, it is another copy, with an id of its own. The host hears of the end of the first
/// one when it had begun; of one that could not begin it hears nothing more, which its list has to allow for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_sent_again_after_a_cancel_is_a_new_one() {
	let host = HostCopies::default();
	let mut o = RigOptions::new(Codec::H264);
	let shared = scratch();
	o.files = Some(pulsar_host_engine::FsRoots(vec![("d".into(), shared.clone())], vec![]));
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	let big = rig.dir.join("big.pkg");
	std::fs::write(&big, vec![7u8; 60 << 20]).unwrap();
	let copies = ClientCopies::default();
	let mut p = rig.params();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
	let send = |dest: &str| copies.get().send(vec![Source::path(&big)], dest);

	let first = send("d");
	until("some of it", Duration::from_secs(30), || host.has(|s| s.id == first && s.bytes > 0)).await;
	copies.get().cancel(&first);
	let second = send("d");
	assert_ne!(first, second);
	until("the second one", Duration::from_secs(180), || host.has(|s| s.id == second && s.state == State::Done)).await;
	until("the end of the first", Duration::from_secs(10), || host.has(|s| s.id == first && s.state == State::Failed(Reason::Cancelled))).await;
	assert_eq!(tree(&shared).into_keys().collect::<Vec<_>>(), [PathBuf::from("big.pkg")], "no half file");

	let first = send("d/later");
	let stands = |id: &str| host.has(|s| s.id == id && s.state == State::Paused(Reason::NoFolder));
	until("it stands", Duration::from_secs(20), || stands(&first)).await;
	copies.get().cancel(&first);
	let second = send("d/later");
	assert_ne!(first, second);
	until("the second one stands", Duration::from_secs(20), || stands(&second)).await;
	tokio::time::sleep(Duration::from_secs(1)).await;
	assert!(!host.has(|s| s.id == first && matches!(s.state, State::Failed(_))));
	client.disconnect().await;
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&shared);
}

/// The device that is asked goes away without an answer: the host's list does not say for ever that it is being asked.
/// It still asks its user when it is back (the host hears of that with the answer), and only the first answer counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_nobody_answered_comes_back_with_the_device() {
	let host = HostCopies::default();
	let mut o = RigOptions::new(Codec::H264);
	let shared = scratch();
	o.files = Some(pulsar_host_engine::FsRoots(vec![("d".into(), shared.clone())], vec![]));
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	let from = rig.dir.join("from/Game");
	for (d, text) in [(&from, "a longer one from there"), (&shared.join("Game"), "here")] {
		std::fs::create_dir_all(d).unwrap();
		std::fs::write(d.join("save"), text).unwrap();
	}
	let mut id = String::new();
	for round in 0..2 {
		let copies = ClientCopies::default();
		let mut p = rig.params();
		p.copies = Some(copies.params(&rig.dir));
		let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
		if round == 0 {
			id = copies.get().send(vec![Source::path(&from)], "d");
		}
		let asked = |l: &Mutex<Vec<Status>>, here| l.lock().unwrap().iter().any(|s| s.id == id && s.question.as_ref().is_some_and(|q| q.answer_here == here));
		until("the question", Duration::from_secs(20), || asked(&copies.status, true) && (round == 1 || asked(&host.status, false))).await;
		if round == 0 {
			host.status.lock().unwrap().clear();
			client.disconnect().await;
			until("nobody is asked", Duration::from_secs(20), || host.has(|s| s.id == id && s.question.is_none() && matches!(s.state, State::Paused(_)))).await;
			host.status.lock().unwrap().clear();
		} else {
			assert!(copies.get().answer(&id, Existing::Update));
			assert!(!copies.get().answer(&id, Existing::NewCopy), "answered already");
			until("the update", Duration::from_secs(20), || host.has(|s| s.id == id && s.state == State::Done)).await;
			client.disconnect().await;
		}
	}
	assert_eq!(tree(&shared).len(), tree(&from).len() + 1, "one folder");
	assert_eq!(std::fs::read_to_string(shared.join("Game/save")).unwrap(), "a longer one from there");
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&shared);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn taking_control_or_the_pairing_away_stops_a_copy() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	let host = HostCopies::default();
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	let from = game(&rig.dir.join("from"), 400);
	let (rec, copies) = (Rec::default(), ClientCopies::default());
	let mut p = rig.params();
	p.password = rig.host.one_time_password();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	client.send_data(DataMsg::PairRequest { name: "Laptop".into() });
	until("paired", Duration::from_secs(5), || rec.has_event(|e| matches!(e, ClientEvent::Data(DataMsg::PairResult { paired: true, .. })))).await;
	let session = started(&rig)[0].session;
	let id = copies.get().send(vec![Source::path(&from)], "");
	let received = || host.status.lock().unwrap().last().map_or(0, |s| s.bytes);
	until("it runs", Duration::from_secs(60), || received() > 5 << 20).await;

	rig.host.set_blocked(session, true);
	until("it stops", Duration::from_secs(3), || host.has(|s| s.state == State::Paused(Reason::NoControl))).await;
	let at = received();
	tokio::time::sleep(Duration::from_secs(1)).await;
	assert_eq!(received(), at, "nothing comes without control");
	until("its user hears why", Duration::from_secs(5), || copies.has(|s| s.state == State::Paused(Reason::NoControl))).await;

	host.status.lock().unwrap().clear();
	rig.host.set_blocked(session, false);
	copies.get().resume(&id);
	until("it goes on", Duration::from_secs(10), || host.has(|s| s.state == State::Running && s.bytes > at)).await;

	let state = rig.dir.join("host-transfers");
	assert_eq!(transfer::stored(&state).len(), 1);
	assert_eq!(rig.host.forget_paired(None), 1);
	until("the state is gone", Duration::from_secs(15), || transfer::stored(&state).is_empty()).await;
	let rest: Vec<_> = std::fs::read_dir(rig.dir.join("received")).unwrap().flatten().map(|e| e.file_name()).collect();
	assert_eq!(rest, ["Game"], "no half file is left");
	client.disconnect().await;
	rig.host.stop().await;
}

/// What a client may fetch, where it may write, and a host that sends a folder on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copies_keep_to_the_shared_folders() {
	let host = HostCopies::default();
	let mut o = RigOptions::new(Codec::H264);
	let shared = scratch();
	game(&shared, 1);
	std::fs::create_dir_all(shared.join("Game/secret")).unwrap();
	std::fs::write(shared.join("Game/secret/key"), b"key").unwrap();
	std::fs::create_dir_all(shared.join("other")).unwrap();
	o.files = Some(pulsar_host_engine::FsRoots(vec![("d".into(), shared.clone())], vec!["secret".into()]));
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	let copies = ClientCopies::default();
	let mut p = rig.params();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
	let into = rig.dir.join("fetched");
	let t = copies.get();
	let over = |id: &str| copies.status.lock().unwrap().iter().rev().find(|s| s.id == id && matches!(s.state, State::Done | State::Failed(_))).cloned();

	let id = t.fetch("d/Game", true, &into);
	until("the folder", Duration::from_secs(60), || over(&id).is_some()).await;
	assert_eq!(over(&id).unwrap().state, State::Done);
	let mut want = tree(&shared.join("Game"));
	want.retain(|p, _| !p.starts_with("secret"));
	assert!(tree(&into.join("Game")) == want, "all but what is hidden");
	for path in ["d/Game/secret", "d/Game/secret/key", "d/../Game", "/etc/passwd", "x/Game", ""] {
		let id = t.fetch(path, false, &into);
		until(path, Duration::from_secs(20), || over(&id).is_some()).await;
		assert_eq!(over(&id).unwrap().state, State::Failed(Reason::NotFound), "{path}");
	}

	// Into any folder that is shared, never over what is there; nowhere else, and not into the received files instead.
	let one = rig.dir.join("one.txt");
	std::fs::write(&one, b"1").unwrap();
	std::fs::write(shared.join("other/one.txt"), b"before").unwrap();
	for dest in ["d/other", "../..", "/tmp", "d/Game/secret", "d/none", ""] {
		let id = t.send(vec![Source::path(&one)], dest);
		let (state, folder) = match dest {
			"d/other" => (State::Done, Some(shared.join("other"))),
			"" => (State::Done, Some(rig.dir.join("received"))),
			// (A hidden one looks like one that is not there.)
			_ => (State::Paused(Reason::NoFolder), None),
		};
		until(dest, Duration::from_secs(20), || [&copies.status, &host.status].iter().all(|l| l.lock().unwrap().iter().any(|s| s.id == id && s.state == state))).await;
		let at = host.status.lock().unwrap().iter().rev().find(|s| s.id == id).and_then(|s| s.folder.clone());
		assert_eq!(folder.and_then(|f| f.canonicalize().ok()), at.and_then(|f| f.canonicalize().ok()), "{dest}");
	}
	assert_eq!(tree(&rig.dir.join("received")).len(), 1);
	let other = tree(&shared.join("other"));
	assert_eq!(other.len(), 2);
	assert_eq!(other[Path::new("one.txt")].as_deref(), Some(&b"before"[..]));
	assert_eq!(other[Path::new("one (1).txt")].as_deref(), Some(&b"1"[..]));

	// The other way round: this is what a PS5 in the client's place gets.
	let session = started(&rig)[0].session;
	let sender = host.transfers.lock().unwrap()[&session].clone();
	let id = sender.send(vec![Source::path(shared.join("Game"))], "");
	until("the host's folder", Duration::from_secs(60), || over(&id).is_some()).await;
	assert!(tree(&shared.join("Game")) == tree(&rig.dir.join("client-received/Game")));
	drop((t, sender));
	client.disconnect().await;
	until("the transfers are let go", Duration::from_secs(5), || copies.transfers.lock().unwrap().is_none()).await;
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&shared);
}

/// Everything a copy saved can be started, and what was there before is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_copy_saved_can_be_started() {
	let host = HostCopies::default();
	let mut o = RigOptions::new(Codec::H264);
	let shared = scratch();
	o.files = Some(pulsar_host_engine::FsRoots(vec![("d".into(), shared.clone())], vec![]));
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	let from = rig.dir.join("from");
	let game = game(&from, 1);
	for f in ["a.elf", "b.elf", "\u{443}.elf"] {
		std::fs::write(from.join(f), f).unwrap();
	}
	for f in ["a.elf", "other.elf"] {
		std::fs::write(shared.join(f), b"mine").unwrap();
	}
	let copies = ClientCopies::default();
	let mut p = rig.params();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
	let sources = [from.join("a.elf"), game, from.join("b.elf"), from.join("\u{443}.elf")].map(Source::path).to_vec();
	copies.get().send(sources, "d");
	until("the copy", Duration::from_secs(60), || host.has(|s| s.state == State::Done)).await;
	let done = host.status.lock().unwrap().last().cloned().unwrap();
	let mut top = done.saved;
	top.sort();
	let mut want = ["Game", "a (1).elf", "b.elf", "\u{443}.elf"].map(|n| shared.canonicalize().unwrap().join(n)).to_vec();
	want.sort();
	assert_eq!(top, want);
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		let mode = |f: &str| std::fs::metadata(shared.join(f)).unwrap().permissions().mode() & 0o777;
		for f in ["a (1).elf", "b.elf", "\u{443}.elf", "Game/big.pak", "Game/data/sub/7.bin"] {
			assert_eq!(mode(f), 0o755, "{f}");
		}
		assert_ne!(mode("a.elf"), 0o755);
	}
	client.disconnect().await;
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&shared);
}

/// A folder that is there: nothing happens until its user says so; an update replaces what differs and deletes nothing,
/// and what is private stays as it is, whatever the client calls it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_existing_folder_is_updated_when_its_user_says_so() {
	let host = HostCopies::default();
	let mut o = RigOptions::new(Codec::H264);
	let shared = scratch();
	o.files = Some(pulsar_host_engine::FsRoots(vec![("d".into(), shared.clone())], vec!["secret".into()]));
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	let there = shared.join("Game");
	std::fs::create_dir_all(there.join("secret")).unwrap();
	for (f, text) in [("save", "this one is newer"), ("same", "same"), ("mine", "only here"), ("secret/key", "key")] {
		std::fs::write(there.join(f), text).unwrap();
	}
	let from = rig.dir.join("from/Game");
	for d in ["SECRET", "new"] {
		std::fs::create_dir_all(from.join(d)).unwrap();
	}
	std::fs::create_dir_all(from.join("secret")).unwrap();
	for (f, text) in [("save", "from there"), ("same", "same"), ("new/file", "new"), ("secret/key", "stolen"), ("secret/more", "planted"), ("SECRET/more", "planted")] {
		std::fs::write(from.join(f), text).unwrap();
	}
	let copies = ClientCopies::default();
	let mut p = rig.params();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
	let before = tree(&shared);
	let send = || copies.get().send(vec![Source::path(&from)], "d");
	let asked = |list: &Mutex<Vec<Status>>, id: &str, here: bool| {
		list.lock().unwrap().iter().any(|s| s.id == id && s.question.as_ref().is_some_and(|q| q.answer_here == here && q.folders == ["Game"]))
	};
	let done = |id: &str| host.has(|s| s.id == id && s.state == State::Done) && copies.has(|s| s.id == id && s.state == State::Done);

	let id = send();
	until("the question, on both sides", Duration::from_secs(20), || asked(&copies.status, &id, true) && asked(&host.status, &id, false)).await;
	assert!(tree(&shared) == before, "nothing was written");
	copies.get().cancel(&id);
	until("cancelled", Duration::from_secs(10), || copies.has(|s| s.id == id && s.state == State::Failed(Reason::Cancelled))).await;
	assert!(tree(&shared) == before);

	let id = send();
	until("the question", Duration::from_secs(20), || asked(&copies.status, &id, true)).await;
	assert!(copies.get().answer(&id, Existing::NewCopy));
	until("the new copy", Duration::from_secs(20), || done(&id)).await;
	assert!(tree(&there) == before.iter().filter_map(|(p, d)| Some((p.strip_prefix("Game").ok()?.to_path_buf(), d.clone()))).filter(|(p, _)| p != Path::new("")).collect());
	assert_eq!(std::fs::read(shared.join("Game (1)/save")).unwrap(), b"from there");

	let id = send();
	until("the question", Duration::from_secs(20), || asked(&copies.status, &id, true)).await;
	assert!(copies.get().answer(&id, Existing::Update));
	until("the update", Duration::from_secs(20), || done(&id)).await;
	let now = |f: &str| std::fs::read_to_string(there.join(f)).ok();
	for (f, text) in [("save", "from there"), ("same", "same"), ("mine", "only here"), ("new/file", "new"), ("secret/key", "key")] {
		assert_eq!(now(f).as_deref(), Some(text), "{f}");
	}
	assert_eq!((now("secret/more"), now("SECRET/more")), (None, None), "nothing gets into the private folder");
	assert!(host.has(|s| s.id == id && s.state == State::Done && s.problem_count > 0));

	// The private folder itself: no question that would tell of it, and no way in.
	let secret = rig.dir.join("from/secret");
	std::fs::create_dir_all(&secret).unwrap();
	std::fs::write(secret.join("key"), b"stolen").unwrap();
	std::fs::create_dir_all(shared.join("secret")).unwrap();
	std::fs::write(shared.join("secret/key"), b"key").unwrap();
	let id = copies.get().send(vec![Source::path(&secret)], "d");
	until("beside it", Duration::from_secs(20), || done(&id)).await;
	assert!(!asked(&copies.status, &id, true));
	assert_eq!(std::fs::read(shared.join("secret/key")).unwrap(), b"key");
	client.disconnect().await;
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&shared);
}

/// The target's file system counts for the free space, and a copy that does not fit writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn free_space_is_that_of_the_target() {
	let target = PathBuf::from(format!("/dev/shm/pulsar-target-{}", std::process::id()));
	if std::fs::create_dir_all(&target).is_err() {
		return;
	}
	let host = HostCopies::default();
	let mut o = RigOptions::new(Codec::H264);
	o.files = Some(pulsar_host_engine::FsRoots(vec![("d".into(), target.clone())], vec![]));
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	// A file with nothing in it takes no room here.
	let big = rig.dir.join("big.pkg");
	let size = transfer::free_space(&target).unwrap() + (1 << 30);
	std::fs::File::create(&big).unwrap().set_len(size).unwrap();
	let copies = ClientCopies::default();
	let mut p = rig.params();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
	copies.get().send(vec![Source::path(&big)], "d");
	until("it does not fit", Duration::from_secs(20), || copies.has(|s| s.state == State::Paused(Reason::NoSpace))).await;
	assert!(tree(&target).is_empty());
	client.disconnect().await;
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&target);
}

/// The drive is pulled out in the middle: the copy stops and says why, does not go on beside it, and goes on when it is
/// back, also after a restart. What had not reached the drive is sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_waits_for_its_drive() {
	let host = HostCopies::default();
	let shared = scratch();
	let options = || {
		let mut o = RigOptions::new(Codec::H264);
		o.files = Some(pulsar_host_engine::FsRoots(vec![("d".into(), shared.clone())], vec![]));
		o.copies = Some(host.clone());
		o
	};
	let Some(mut rig) = rig(options()).await else { return };
	let from = game(&rig.dir.join("from"), 150);
	let connect = |rig: &Rig, copies: &ClientCopies| {
		let mut p = rig.params();
		p.copies = Some(copies.params(&rig.dir));
		(rig.client_config("a.key"), p)
	};
	let copies = ClientCopies::default();
	let (c, p) = connect(&rig, &copies);
	let client = Client::connect(&c, p, Box::new(Rec::default())).await.unwrap();
	let id = copies.get().send(vec![Source::path(&from)], "d");
	let bytes = || host.status.lock().unwrap().last().map_or(0, |s| s.bytes);
	until("some of it", Duration::from_secs(60), || bytes() > 30 << 20).await;
	let stands = |s: &Status| matches!(s.state, State::Paused(_));

	host.unplugged.store(true, Ordering::SeqCst);
	until("it stops", Duration::from_secs(5), || host.has(stands)).await;
	let last = host.status.lock().unwrap().last().cloned().unwrap();
	assert_eq!((last.folder, last.state), (Some(shared.canonicalize().unwrap()), State::Paused(Reason::NoDrive)));
	until("its user hears why", Duration::from_secs(5), || copies.has(|s| s.state == State::Paused(Reason::NoDrive))).await;
	// The last megabytes never reached the drive, though the journal has them.
	let part = std::fs::read_dir(&shared).unwrap().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "part")).expect("a half file next to its target");
	let len = std::fs::metadata(&part).unwrap().len();
	std::fs::File::options().write(true).open(&part).unwrap().set_len(len - (10 << 20)).unwrap();

	// Continue without the drive, twice: it stands again, nothing is written.
	// (While it still runs over there, "continue" does nothing: both sides have to know.)
	for _ in 0..2 {
		host.status.lock().unwrap().clear();
		copies.status.lock().unwrap().clear();
		copies.get().resume(&id);
		until("it stands again", Duration::from_secs(10), || host.has(stands) && copies.has(stands)).await;
		assert!(!host.has(|s| s.state == State::Running));
		assert!(host.has(|s| s.state == State::Paused(Reason::NoDrive)));
		assert_eq!(std::fs::metadata(&part).unwrap().len(), len - (10 << 20));
	}
	// The app restarts: the target is still known.
	client.disconnect().await;
	host.transfers.lock().unwrap().clear();
	rig = restart(rig, options()).await;
	let state = rig.dir.join("host-transfers");
	let kept = transfer::stored(&state).remove(0);
	assert_eq!((kept.reason, kept.target.map(|t| t.folder)), (Some(Reason::NoDrive), Some(shared.canonicalize().unwrap())));
	let copies = ClientCopies::default();
	host.status.lock().unwrap().clear();
	let (c, p) = connect(&rig, &copies);
	let client = Client::connect(&c, p, Box::new(Rec::default())).await.unwrap();
	// (Both sides first tell what was left; that is not yet the answer to "continue".)
	until("both know of it", Duration::from_secs(20), || host.has(stands) && copies.has(stands)).await;
	host.status.lock().unwrap().clear();
	copies.status.lock().unwrap().clear();
	copies.get().resume(&id);
	until("it stands after the restart", Duration::from_secs(20), || host.has(stands) && copies.has(stands)).await;

	host.unplugged.store(false, Ordering::SeqCst);
	host.status.lock().unwrap().clear();
	copies.get().resume(&id);
	done(&host, Duration::from_secs(30)).await;
	assert!(tree(&from) == tree(&shared.join("Game")), "whole, without a hole where the lost part was");
	assert_eq!(std::fs::read_dir(&shared).unwrap().count(), 1, "one folder, no rest");
	assert!(tree(&rig.dir.join("received")).is_empty());
	assert!(transfer::stored(&state).is_empty(), "forgotten when it is over");
	client.disconnect().await;
	rig.host.stop().await;
	let _ = std::fs::remove_dir_all(&shared);
}

/// The same with a real mount that goes and leaves its empty, writable mount point:
/// `unshare -rm cargo test -p testhost --test engines -- --ignored a_real_drive`.
#[cfg(target_os = "linux")]
#[ignore = "needs the right to mount"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_real_drive_is_pulled_out() {
	let run = |cmd: &str, args: &[&str]| assert!(std::process::Command::new(cmd).args(args).status().unwrap().success(), "{cmd} {args:?}");
	let mnt = scratch();
	let (drive, usb) = (mnt.join("drive"), mnt.join("usb0"));
	let (d, u) = (drive.display().to_string(), usb.display().to_string());
	std::fs::create_dir_all(&drive).unwrap();
	std::fs::create_dir_all(&usb).unwrap();
	run("mount", &["-t", "tmpfs", "-o", "size=900m", "none", &d]);
	run("mount", &["--bind", &d, &u]);
	let host = HostCopies { drives: vec![mnt.join("usb")], ..HostCopies::default() };
	let mut o = RigOptions::new(Codec::H264);
	o.files = Some(pulsar_host_engine::FsRoots(vec![("mnt".into(), mnt.clone())], vec![]));
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	let from = rig.dir.join("from/Game");
	// Small files: each would be made anew in the mount point.
	std::fs::create_dir_all(&from).unwrap();
	for i in 0..6000 {
		std::fs::write(from.join(format!("{i}.bin")), vec![i as u8; 40_000]).unwrap();
	}
	let copies = ClientCopies::default();
	let mut p = rig.params();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
	let id = copies.get().send(vec![Source::path(&from)], "mnt/usb0");
	until("some of it", Duration::from_secs(60), || host.status.lock().unwrap().last().is_some_and(|s| s.bytes > 20 << 20)).await;
	run("umount", &["-l", &u]);
	until("it stops", Duration::from_secs(5), || host.has(|s| matches!(s.state, State::Paused(_)))).await;
	assert!(host.has(|s| s.id == id && s.state == State::Paused(Reason::NoDrive)));
	assert!(tree(&usb).is_empty(), "nothing beside the drive, not even an empty file");
	// (While it still runs over there, "continue" does nothing.)
	until("its user hears it", Duration::from_secs(5), || copies.has(|s| matches!(s.state, State::Paused(_)))).await;
	host.status.lock().unwrap().clear();
	copies.status.lock().unwrap().clear();
	copies.get().resume(&id);
	let stands = |s: &Status| matches!(s.state, State::Paused(_));
	until("it stands again", Duration::from_secs(10), || host.has(stands) && copies.has(stands)).await;
	assert!(tree(&usb).is_empty(), "{:?}", tree(&usb).keys().collect::<Vec<_>>());
	// Another one is refused at once.
	let other = copies.get().send(vec![Source::path(from.join("0.bin"))], "mnt/usb0");
	until("refused", Duration::from_secs(10), || copies.has(|s| s.id == other && s.state == State::Paused(Reason::NoDrive))).await;
	copies.get().cancel(&other);

	run("mount", &["--bind", &d, &u]);
	host.status.lock().unwrap().clear();
	copies.get().resume(&id);
	until("the rest", Duration::from_secs(120), || host.has(|s| s.state == State::Done)).await;
	assert!(tree(&from) == tree(&usb.join("Game")));
	run("mount", &["-o", "remount,bind,ro", &u]);
	let other = copies.get().send(vec![Source::path(from.join("1.bin"))], "mnt/usb0");
	until("read-only", Duration::from_secs(10), || copies.has(|s| s.id == other && s.state == State::Paused(Reason::ReadOnly))).await;
	client.disconnect().await;
	rig.host.stop().await;
	run("umount", &["-l", &u]);
	run("umount", &["-l", &d]);
	let _ = std::fs::remove_dir_all(&mnt);
}

/// Cancelled while the drive is out: nothing of the copy is on it once it is back and somebody copies again.
/// `unshare -rm cargo test -p testhost --test engines -- --ignored a_copy_cancelled`.
#[cfg(target_os = "linux")]
#[ignore = "needs the right to mount"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_cancelled_without_its_drive_leaves_nothing_on_it() {
	let run = |cmd: &str, args: &[&str]| assert!(std::process::Command::new(cmd).args(args).status().unwrap().success(), "{cmd} {args:?}");
	let mnt = scratch();
	let (drive, usb) = (mnt.join("drive"), mnt.join("usb0"));
	let (d, u) = (drive.display().to_string(), usb.display().to_string());
	std::fs::create_dir_all(&drive).unwrap();
	std::fs::create_dir_all(&usb).unwrap();
	run("mount", &["-t", "tmpfs", "-o", "size=900m", "none", &d]);
	run("mount", &["--bind", &d, &u]);
	let host = HostCopies { drives: vec![mnt.join("usb")], ..HostCopies::default() };
	let mut o = RigOptions::new(Codec::H264);
	o.files = Some(pulsar_host_engine::FsRoots(vec![("mnt".into(), mnt.clone())], vec![]));
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { panic!("no recordings") };
	let big = rig.dir.join("big.pkg");
	std::fs::write(&big, vec![7u8; 400 << 20]).unwrap();
	let copies = ClientCopies::default();
	let mut p = rig.params();
	p.copies = Some(copies.params(&rig.dir));
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
	let id = copies.get().send(vec![Source::path(&big)], "mnt/usb0");
	until("some of it", Duration::from_secs(60), || host.status.lock().unwrap().last().is_some_and(|s| s.bytes > 20 << 20)).await;
	run("umount", &["-l", &u]);
	let stands = |s: &Status| matches!(s.state, State::Paused(_));
	until("it stops", Duration::from_secs(5), || host.has(stands) && copies.has(stands)).await;
	copies.get().cancel(&id);
	let given_up = || transfer::stored(&rig.dir.join("host-transfers")).is_empty();
	until("given up", Duration::from_secs(10), given_up).await;
	let half = |ending: &str| std::fs::read_dir(&drive).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(ending));
	assert!(half(".part"), "the half file cannot be reached");
	run("mount", &["--bind", &d, &u]);
	let one = rig.dir.join("one.txt");
	std::fs::write(&one, b"1").unwrap();
	copies.get().send(vec![Source::path(&one)], "mnt/usb0");
	until("the next one", Duration::from_secs(20), || host.has(|s| s.state == State::Done)).await;
	assert_eq!(tree(&drive).into_keys().collect::<Vec<_>>(), [PathBuf::from("one.txt")]);

	// The same with small files. (It takes some tries to pull the drive out in the middle of one.)
	let small = rig.dir.join("small");
	std::fs::create_dir_all(&small).unwrap();
	for i in 0..100 {
		std::fs::write(small.join(format!("{i}.bin")), vec![i as u8; 4 << 20]).unwrap();
	}
	let mut caught = false;
	for _ in 0..30 {
		let id = copies.get().send(vec![Source::path(&small)], "mnt/usb0");
		until("a small file", Duration::from_secs(60), || half(".tmp")).await;
		run("umount", &["-l", &u]);
		until("it stops", Duration::from_secs(5), || host.has(|s| s.id == id && stands(s)) && copies.has(|s| s.id == id && stands(s))).await;
		copies.get().cancel(&id);
		until("given up", Duration::from_secs(10), given_up).await;
		caught = half(".tmp");
		run("mount", &["--bind", &d, &u]);
		if caught {
			break;
		}
		std::fs::remove_dir_all(drive.join("small")).unwrap();
	}
	assert!(caught, "no half file was left in any try");
	let two = rig.dir.join("two.txt");
	std::fs::write(&two, b"2").unwrap();
	let id = copies.get().send(vec![Source::path(&two)], "mnt/usb0");
	until("the next one", Duration::from_secs(20), || host.has(|s| s.id == id && s.state == State::Done)).await;
	assert!(!half(".tmp") && !half(".part"));
	client.disconnect().await;
	rig.host.stop().await;
	run("umount", &["-l", &u]);
	run("umount", &["-l", &d]);
	let _ = std::fs::remove_dir_all(&mnt);
}

/// A client without the transfers (`ConnectParams::copies`), as every Pulsar before them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_client_still_copies_single_files() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	let host = HostCopies::default();
	let mut o = RigOptions::new(Codec::H264);
	o.copies = Some(host.clone());
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let client = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(rec.clone())).await.unwrap();
	for (id, name) in [(1, "../../up.bin"), (2, "up.bin")] {
		client.send_data(DataMsg::FileBegin { id, name: name.into(), size: 5000, chunks: 3 });
		for (i, len) in [(0, 2048), (1, 2048), (2, 904)] {
			client.send_data(DataMsg::FileChunk { id, index: i, data: vec![id as u8; len] });
		}
		client.send_data(DataMsg::FileEnd { id });
	}
	// One that lacks a piece.
	client.send_data(DataMsg::FileBegin { id: 3, name: "hole".into(), size: 5000, chunks: 3 });
	client.send_data(DataMsg::FileEnd { id: 3 });
	until("the files", Duration::from_secs(10), || tree(&rig.dir.join("received")).values().filter(|d| d.as_ref().is_some_and(|d| d.len() == 5000)).count() == 2).await;
	until("the hole", Duration::from_secs(20), || host.has(|s| s.name == "hole" && s.state == State::Failed(Reason::Incomplete))).await;
	assert_eq!(tree(&rig.dir.join("received")).len(), 2);

	// And gets one.
	let one = rig.dir.join("one.txt");
	std::fs::write(&one, b"one").unwrap();
	let sender = host.transfers.lock().unwrap().values().next().unwrap().clone();
	sender.send(vec![Source::path(&one)], "");
	until("the host's file", Duration::from_secs(20), || rec.has_event(|e| matches!(e, ClientEvent::Data(DataMsg::FileChunk { data, .. }) if data == b"one"))).await;
	let id = sender.send(vec![Source::path(&rig.dir)], "");
	until("a folder cannot", Duration::from_secs(20), || host.has(|s| s.id == id && s.state == State::Failed(Reason::PeerTooOld))).await;
	drop(sender);
	client.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connecting_again_does_not_give_blocked_controls_back() {
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	p.password = rig.host.one_time_password();
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("frames", Duration::from_secs(10), || rec.frames() >= 5).await;
	assert!(!started(&rig)[0].blocked);
	client.send_data(pulsar_client_engine::pulsar_core::service::DataMsg::PairRequest { name: "Laptop".into() });
	until("the pairing", Duration::from_secs(5), || pulsar_host_engine::pairing::paired_devices(&rig.dir).len() == 1).await;
	rig.host.set_blocked(started(&rig)[0].session, true);
	client.disconnect().await;
	until("the session ends", Duration::from_secs(5), || rig.host_events().iter().any(|e| matches!(e, HostEvent::SessionEnded { .. }))).await;

	// In by the pairing: still blocked.
	rig.host.forget_grace();
	let client = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(Rec::default())).await.unwrap();
	until("the second session", Duration::from_secs(5), || started(&rig).len() == 2).await;
	assert!(started(&rig)[1].blocked);
	rig.host.set_blocked(started(&rig)[1].session, false);
	client.disconnect().await;
	until("the session ends", Duration::from_secs(5), || rig.host_events().iter().filter(|e| matches!(e, HostEvent::SessionEnded { .. })).count() >= 2).await;

	// The controls were given back: so they stay.
	let client = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(Rec::default())).await.unwrap();
	until("the third session", Duration::from_secs(5), || started(&rig).len() == 3).await;
	assert!(!started(&rig)[2].blocked);
	client.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_stays_blocked_until_the_controls_are_given_back() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	use pulsar_host_engine::{pairing, AuthVia};
	let options = || {
		let mut o = RigOptions::new(Codec::H264);
		o.unattended = false;
		o.password = "secret";
		o
	};
	let ended = |rig: &Rig| rig.host_events().iter().filter(|e| matches!(e, HostEvent::SessionEnded { .. })).count();
	let last_via = |rig: &Rig| rig.host_events().iter().rev().find_map(|e| match e {
		HostEvent::SessionStarted { via, .. } => Some(*via),
		_ => None,
	});
	let Some(rig) = rig(options()).await else { return };
	let with_password = |rig: &Rig| {
		let mut p = rig.params();
		p.password = String::from("secret");
		p
	};
	let client = Client::connect(&rig.client_config("a.key"), with_password(&rig), Box::new(Rec::default())).await.unwrap();
	until("the first session", Duration::from_secs(5), || started(&rig).len() == 1).await;
	client.send_data(DataMsg::PairRequest { name: "Laptop".into() });
	until("the pairing", Duration::from_secs(5), || pairing::paired_devices(&rig.dir).len() == 1).await;
	assert_eq!(rig.host.set_blocked(started(&rig)[0].session, true).len(), 1);
	assert!(pairing::paired_devices(&rig.dir)[0].blocked);
	client.disconnect().await;

	// The host starts again: still blocked, in by the pairing.
	let rig = restart(rig, options()).await;
	let client = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(Rec::default())).await.unwrap();
	until("the session after the restart", Duration::from_secs(5), || started(&rig).len() == 1).await;
	assert_eq!(last_via(&rig), Some(AuthVia::Paired));
	assert!(started(&rig)[0].blocked);
	// It unpairs itself: no longer trusted, still blocked.
	client.send_data(DataMsg::Unpair);
	until("the pairing is gone", Duration::from_secs(5), || pairing::paired_devices(&rig.dir).is_empty()).await;
	assert_eq!(pairing::left_blocked(&rig.dir).len(), 1);
	client.disconnect().await;
	until("the session ends", Duration::from_secs(5), || ended(&rig) == 1).await;
	rig.host.forget_grace();

	// In by the password: blocked too. Another device is not.
	let client = Client::connect(&rig.client_config("a.key"), with_password(&rig), Box::new(Rec::default())).await.unwrap();
	until("the session with the password", Duration::from_secs(5), || started(&rig).len() == 2).await;
	assert_eq!(last_via(&rig), Some(AuthVia::Password));
	assert!(started(&rig)[1].blocked);
	// Given back from the list: the live session has the controls at once, and nothing is left of the block.
	let key = pairing::left_blocked(&rig.dir)[0].key.clone();
	assert_eq!(rig.host.give_back(&key), vec![started(&rig)[1].session]);
	assert!(pairing::left_blocked(&rig.dir).is_empty());
	client.disconnect().await;
	until("the session ends", Duration::from_secs(5), || ended(&rig) == 2).await;
	rig.host.forget_grace();
	let client = Client::connect(&rig.client_config("a.key"), with_password(&rig), Box::new(Rec::default())).await.unwrap();
	until("the last session", Duration::from_secs(5), || started(&rig).len() == 3).await;
	assert!(!started(&rig)[2].blocked);
	client.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_a_pairing_ends_its_sessions_and_its_grace() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	use pulsar_host_engine::pairing;
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.password = "secret";
	o.busy = BusyPolicy::Share;
	let Some(rig) = rig(o).await else { return };
	let ended = |rig: &Rig| -> Vec<u64> {
		rig.host_events().iter().filter_map(|e| match e {
			HostEvent::SessionEnded { session, .. } => Some(*session),
			_ => None,
		}).collect()
	};
	let mut clients = Vec::new();
	for (i, (key, password)) in [("a.key", true), ("a.key", false), ("b.key", true), ("c.key", true)].into_iter().enumerate() {
		let mut p = rig.params();
		if password {
			p.password = String::from("secret");
		}
		let client = Client::connect(&rig.client_config(key), p, Box::new(Rec::default())).await.unwrap();
		until("the session", Duration::from_secs(5), || started(&rig).len() == i + 1).await;
		if password && key != "c.key" {
			let n = pairing::paired_devices(&rig.dir).len();
			client.send_data(DataMsg::PairRequest { name: key.into() });
			until("the pairing", Duration::from_secs(5), || pairing::paired_devices(&rig.dir).len() == n + 1).await;
		}
		clients.push(client);
	}
	let sids: Vec<u64> = started(&rig).iter().map(|p| p.session).collect();

	// Unpairing itself ends nothing.
	clients[2].send_data(DataMsg::Unpair);
	until("B is off the list", Duration::from_secs(5), || pairing::paired_devices(&rig.dir).len() == 1).await;

	// Both sessions of A end; B and C stay.
	let key = pairing::paired_devices(&rig.dir)[0].key.clone();
	assert_eq!(rig.host.forget_paired(Some(&key)), 1);
	assert_eq!(rig.host.forget_paired(Some(&key)), 0);
	until("A's sessions end", Duration::from_secs(5), || ended(&rig).len() >= 2).await;
	tokio::time::sleep(Duration::from_millis(500)).await;
	let mut gone = ended(&rig);
	gone.sort_unstable();
	let mut expected = sids[..2].to_vec();
	expected.sort_unstable();
	assert_eq!(gone, expected);
	assert_eq!(rig.host.sessions(), 2);

	// No grace: the password is asked again. With it the device is in, with control.
	let err = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(Rec::default())).await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");
	let mut p = rig.params();
	p.password = String::from("secret");
	let again = Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.unwrap();
	until("A again", Duration::from_secs(5), || started(&rig).len() == 5).await;
	assert!(!started(&rig)[4].blocked);

	// All at once: A pairs again and is removed with "Forget all"; C was never paired and stays.
	again.send_data(DataMsg::PairRequest { name: "A".into() });
	until("the pairing", Duration::from_secs(5), || pairing::paired_devices(&rig.dir).len() == 1).await;
	assert_eq!(rig.host.forget_paired(None), 1);
	until("A's session ends", Duration::from_secs(5), || ended(&rig).len() == 3).await;
	assert_eq!(rig.host.sessions(), 2);
	drop(clients);
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_disconnected_device_needs_the_password_and_the_others_keep_their_grace() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	use pulsar_host_engine::{pairing, AuthVia};
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.password = "secret";
	o.busy = BusyPolicy::Share;
	let Some(rig) = rig(o).await else { return };
	let ended = || rig.host_events().iter().filter(|e| matches!(e, HostEvent::SessionEnded { .. })).count();
	let vias = || -> Vec<AuthVia> {
		rig.host_events().iter().filter_map(|e| if let HostEvent::SessionStarted { via, .. } = e { Some(*via) } else { None }).collect()
	};
	let connect = |key: &'static str, password: &str| {
		let mut p = rig.params();
		p.password = password.into();
		let config = rig.client_config(key);
		async move { Client::connect(&config, p, Box::new(Rec::default())).await }
	};

	// A and B (which leaves by itself), and C, paired.
	let a1 = connect("a.key", "secret").await.unwrap();
	let b = connect("b.key", "secret").await.unwrap();
	let c = connect("c.key", "secret").await.unwrap();
	until("the sessions", Duration::from_secs(5), || started(&rig).len() == 3).await;
	c.send_data(DataMsg::PairRequest { name: "C".into() });
	until("the pairing", Duration::from_secs(5), || pairing::paired_devices(&rig.dir).len() == 1).await;
	b.disconnect().await;
	until("B leaves", Duration::from_secs(5), || ended() == 1).await;

	// Disconnected: only that session ends, and the device has to prove itself.
	rig.host.kick(started(&rig)[0].session);
	until("the session ends", Duration::from_secs(5), || ended() == 2).await;
	assert_eq!(rig.host.sessions(), 1);
	let err = connect("a.key", "").await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");

	// Neither that nor the removal of C's pairing touched B.
	let key = pairing::paired_devices(&rig.dir)[0].key.clone();
	assert_eq!(rig.host.forget_paired(Some(&key)), 1);
	until("C's session ends", Duration::from_secs(5), || ended() == 3).await;
	let b = connect("b.key", "").await.expect("B is within its grace");
	until("B again", Duration::from_secs(5), || started(&rig).len() == 4).await;
	assert_eq!(vias()[3], AuthVia::PreAuth);

	// With the password A is back, and a session it ends itself leaves the grace as before.
	let a = connect("a.key", "secret").await.unwrap();
	a.disconnect().await;
	until("A leaves", Duration::from_secs(5), || ended() == 4).await;
	let a = connect("a.key", "").await.expect("within the grace");
	until("A again", Duration::from_secs(5), || started(&rig).len() == 6).await;

	// "Disconnect" pressed while a session that ended by itself is still shown: it counts all the same.
	let last = started(&rig)[5].session;
	a.disconnect().await;
	until("A leaves again", Duration::from_secs(5), || rig.host.sessions() == 1).await;
	rig.host.kick(last);
	let err = connect("a.key", "").await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");
	drop((a1, b, c));
	rig.host.stop().await;
}

/// A 2FA code works once, so the device that sent it needs none for a quick reconnect, with unattended access too,
/// until the host's user disconnects it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_two_factor_code_lets_one_session_in() {
	use pulsar_client_engine::pulsar_core::totp::code_valid;
	const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
	let Some(rig) = rig(RigOptions::new(Codec::H264)).await else { return };
	rig.host.set_access(true, "", SECRET);
	let connect = |key: &'static str, code: &str| {
		let mut p = rig.params();
		p.totp = code.into();
		let config = rig.client_config(key);
		async move { Client::connect(&config, p, Box::new(Rec::default())).await }
	};
	let ended = || rig.host_events().iter().filter(|e| matches!(e, HostEvent::SessionEnded { .. })).count();
	let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
	let code = (0..1_000_000).map(|n| format!("{n:06}")).find(|c| code_valid(SECRET, c, now) && code_valid(SECRET, c, now + 30)).unwrap();

	let client = connect("a.key", &code).await.unwrap();
	client.disconnect().await;
	until("the session ends", Duration::from_secs(5), || ended() == 1).await;
	let err = connect("b.key", &code).await.err().expect("used");
	assert!(matches!(err, ClientError::WrongTotp), "{err:?}");
	let client = connect("a.key", "").await.expect("let in moments ago");
	until("the second session", Duration::from_secs(5), || started(&rig).len() == 2).await;
	rig.host.kick(started(&rig)[1].session);
	until("it is disconnected", Duration::from_secs(5), || ended() == 2).await;
	let err = connect("a.key", "").await.err().expect("asked again");
	assert!(matches!(err, ClientError::TotpRequired), "{err:?}");
	drop(client);
	rig.host.stop().await;
}

/// A pairing is bound to the client's post-quantum identity at its first connection; one of before goes on working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_is_bound_to_the_post_quantum_identity() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	use pulsar_host_engine::{pairing, AuthVia};
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.password = "secret";
	let Some(rig) = rig(o).await else { return };
	let connect = |password: &str| {
		let mut p = rig.params();
		p.password = password.into();
		let config = rig.client_config("a.key");
		async move { Client::connect(&config, p, Box::new(Rec::default())).await }
	};
	let leave = |client: Client| async {
		client.disconnect().await;
		until("the session ends", Duration::from_secs(5), || rig.host.sessions() == 0).await;
		rig.host.forget_grace();
	};
	let bound = || pairing::paired_devices(&rig.dir).first().map(|d| d.pq.clone()).unwrap_or_default();
	let last_via = || rig.host_events().iter().rev().find_map(|e| if let HostEvent::SessionStarted { via, .. } = e { Some(*via) } else { None });

	let client = connect("secret").await.unwrap();
	client.send_data(DataMsg::PairRequest { name: "Laptop".into() });
	until("the pairing", Duration::from_secs(5), || !pairing::paired_devices(&rig.dir).is_empty()).await;
	let first = bound();
	assert_eq!(first.len(), 64);
	leave(client).await;

	// As an older version wrote it: no prompt, and it is bound now.
	let file = rig.dir.join(pairing::FILE);
	let mut list: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
	list["devices"][0].as_object_mut().unwrap().remove("pq").expect("bound");
	std::fs::write(&file, list.to_string()).unwrap();
	let client = connect("").await.expect("paired before");
	until("it is bound", Duration::from_secs(5), || bound() == first).await;
	assert_eq!(last_via(), Some(AuthVia::Paired));
	leave(client).await;
	let client = connect("").await.expect("the same device");
	leave(client).await;

	// The static key with another post-quantum identity is not that device.
	std::fs::remove_file(rig.dir.join("a.key.mldsa")).unwrap();
	let err = connect("").await.err().expect("refused");
	assert!(matches!(err, ClientError::PasswordRequired), "{err:?}");
	// With the password it is in, and pairs as it is now.
	let client = connect("secret").await.unwrap();
	assert_eq!(bound(), first);
	client.send_data(DataMsg::PairRequest { name: "Laptop".into() });
	until("the new identity", Duration::from_secs(5), || bound() != first).await;
	leave(client).await;
	let client = connect("").await.expect("paired again");
	leave(client).await;
	assert_eq!(pairing::paired_devices(&rig.dir).len(), 1);
	rig.host.stop().await;
}

/// Not paired: a block lasts until the device proves a password (or the host stops). "Start new connections
/// without control" is not such a block and is never stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_block_by_hand_on_a_paired_device_is_stored() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	use pulsar_host_engine::pairing;
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.password = "secret";
	o.approve = Some(pulsar_host_engine::Approval::Allow);
	let Some(rig) = rig(o).await else { return };
	let ended = |n: usize| {
		let rig = &rig;
		until("the session ends", Duration::from_secs(5), move || {
			rig.host_events().iter().filter(|e| matches!(e, HostEvent::SessionEnded { .. })).count() == n
		})
	};
	let connect = |key: &'static str| {
		let mut p = rig.params();
		p.password = String::from("secret");
		let config = rig.client_config(key);
		async move { Client::connect(&config, p, Box::new(Rec::default())).await.unwrap() }
	};
	let client = connect("a.key").await;
	until("the first session", Duration::from_secs(5), || started(&rig).len() == 1).await;
	rig.host.set_blocked(started(&rig)[0].session, true);
	assert!(!rig.dir.join(pairing::FILE).exists());
	client.disconnect().await;
	ended(1).await;
	rig.host.forget_grace();
	let client = connect("a.key").await;
	until("the second session", Duration::from_secs(5), || started(&rig).len() == 2).await;
	assert!(!started(&rig)[1].blocked, "in by the password again");

	// Blocked by hand, then paired by the person at the host: the pairing keeps the block.
	rig.host.set_blocked(started(&rig)[1].session, true);
	client.send_data(DataMsg::PairRequest { name: "Laptop".into() });
	until("the pairing", Duration::from_secs(5), || pairing::paired_devices(&rig.dir).len() == 1).await;
	assert!(pairing::paired_devices(&rig.dir)[0].blocked);
	client.disconnect().await;
	ended(2).await;

	// Started without control by the setting: the pairing holds no block.
	rig.host.set_start_view_only(true);
	let client = connect("b.key").await;
	until("the third session", Duration::from_secs(5), || started(&rig).len() == 3).await;
	assert!(started(&rig)[2].blocked);
	client.send_data(DataMsg::PairRequest { name: "Tablet".into() });
	until("the pairing", Duration::from_secs(5), || pairing::paired_devices(&rig.dir).len() == 2).await;
	assert!(!pairing::paired_devices(&rig.dir)[1].blocked);
	client.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wake_details_wait_until_the_session_has_control() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.password = "secret";
	o.start_view_only = true;
	o.wake = Some((String::from("aa:bb:cc:dd:ee:ff"), 42));
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	p.password = String::from("secret");
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("frames", Duration::from_secs(10), || rec.frames() >= 20).await;
	tokio::time::sleep(Duration::from_millis(300)).await;
	let wake = |e: &ClientEvent| matches!(e, ClientEvent::Data(DataMsg::WakeInfo { credential: 42, .. }));
	assert!(!rec.has_event(wake), "a session without control got the wake details");
	let session = started(&rig)[0].session;
	rig.host.set_blocked(session, false);
	until("the wake details", Duration::from_secs(5), || rec.has_event(wake)).await;
	client.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watcher_given_control_plays_on_devices_of_its_own() {
	let mut o = RigOptions::new(Codec::H265);
	o.busy = BusyPolicy::Share;
	o.players = true;
	o.start_view_only = true;
	let Some(rig) = rig(o).await else { return };
	let a = Rec::default();
	let client_a = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(a.clone())).await.unwrap();
	until("A streams", Duration::from_secs(10), || a.frames() >= 20).await;
	let b = Rec::default();
	let client_b = Client::connect(&rig.client_config("b.key"), rig.params(), Box::new(b.clone())).await.unwrap();
	until("B watches", Duration::from_secs(10), || b.frames() >= 20).await;
	let sessions = started(&rig);
	assert_eq!(sessions.len(), 2);
	assert!(sessions.iter().all(|s| s.blocked), "{sessions:?}");
	client_b.send_input(InputEvent::Key { code: 7, down: true });
	tokio::time::sleep(Duration::from_millis(300)).await;
	assert!(rig.input.events.lock().unwrap().is_empty(), "a blocked watcher's input arrived");
	// The watcher (not the owner) gets the controls: its input arrives, the owner's still does not.
	rig.host.set_blocked(sessions[1].session, false);
	client_b.send_input(InputEvent::Key { code: 8, down: true });
	client_a.send_input(InputEvent::Key { code: 9, down: true });
	until("B's key arrives", Duration::from_secs(3), || {
		rig.input.events.lock().unwrap().iter().any(|e| matches!(e, InputEvent::Key { code: 8, down: true }))
	})
	.await;
	tokio::time::sleep(Duration::from_millis(300)).await;
	assert!(!rig.input.events.lock().unwrap().iter().any(|e| matches!(e, InputEvent::Key { code: 9, .. })));
	client_b.disconnect().await;
	client_a.disconnect().await;
	rig.host.stop().await;
}

/// The sessions let in so far, in order.
fn started(rig: &Rig) -> Vec<pulsar_host_engine::PeerInfo> {
	rig.host_events()
		.into_iter()
		.filter_map(|e| match e {
			HostEvent::SessionStarted { peer, .. } => Some(peer),
			_ => None,
		})
		.collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_let_in_by_allow_pairs_after_the_host_says_yes() {
	use pulsar_client_engine::pulsar_core::service::DataMsg;
	let mut o = RigOptions::new(Codec::H264);
	o.unattended = false;
	o.approve = Some(pulsar_host_engine::Approval::Allow);
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	p.approval_wait = Duration::from_secs(10);
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	client.send_data(DataMsg::PairRequest { name: "Tablet".into() });
	until("the pairing answer", Duration::from_secs(5), || {
		rec.has_event(|e| matches!(e, ClientEvent::Data(DataMsg::PairResult { paired: true, .. })))
	})
	.await;
	client.disconnect().await;
	assert_eq!(pulsar_host_engine::pairing::paired_devices(&rig.dir)[0].name, "Tablet");
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_device_is_refused_and_a_reconnect_takes_over() {
	let Some(rig) = rig(RigOptions::new(Codec::H264)).await else { return };
	let a = Rec::default();
	let client_a = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(a.clone())).await.unwrap();
	until("A streams", Duration::from_secs(10), || a.frames() >= 30).await;

	// Another device: let in, but its stream request is refused with an error line.
	let b = Rec::default();
	let client_b = Client::connect(&rig.client_config("b.key"), rig.params(), Box::new(b.clone())).await.unwrap();
	until("B is told the host is busy", Duration::from_secs(5), || {
		b.has_event(|e| matches!(e, ClientEvent::HostError(m) if m.contains("another device")))
	})
	.await;
	let before = a.frames();
	tokio::time::sleep(Duration::from_millis(500)).await;
	assert_eq!(b.frames(), 0, "B gets no picture");
	assert!(a.frames() > before + 15, "A is not disturbed");
	assert_eq!(rig.log.opens.load(Ordering::SeqCst), 1);
	// B's input goes nowhere.
	client_b.send_input(InputEvent::Key { code: 1, down: true });
	tokio::time::sleep(Duration::from_millis(200)).await;
	assert!(rig.input.events.lock().unwrap().is_empty());
	client_b.disconnect().await;

	// The SAME device connecting again (same identity, a second node): it takes the stream
	// over; the old session is told to go.
	let a2 = Rec::default();
	let client_a2 = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(a2.clone())).await.unwrap();
	until("the reconnect streams", Duration::from_secs(10), || a2.frames() >= 30).await;
	until("the old session is told", Duration::from_secs(5), || a.has_event(|e| *e == ClientEvent::Ended(EndReason::HostBye))).await;
	assert!(!client_a.is_running());
	assert_eq!(rig.log.opens.load(Ordering::SeqCst), 2);
	assert_eq!(rig.log.open_now.load(Ordering::SeqCst), 1, "never two captures at once");
	indices(&rig, &a2);
	client_a2.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_takeover_policy_lets_the_newcomer_in() {
	let mut o = RigOptions::new(Codec::H265);
	o.busy = BusyPolicy::Takeover;
	let Some(rig) = rig(o).await else { return };
	let a = Rec::default();
	let client_a = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(a.clone())).await.unwrap();
	until("A streams", Duration::from_secs(10), || a.frames() >= 20).await;
	let b = Rec::default();
	let client_b = Client::connect(&rig.client_config("b.key"), rig.params(), Box::new(b.clone())).await.unwrap();
	until("B streams", Duration::from_secs(10), || b.frames() >= 20).await;
	until("A is told", Duration::from_secs(5), || a.has_event(|e| *e == ClientEvent::Ended(EndReason::HostBye))).await;
	assert!(!client_a.is_running());
	assert_eq!(rig.log.open_now.load(Ordering::SeqCst), 1);
	client_b.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watcher_takes_the_stream_over_when_the_owner_leaves() {
	let mut o = RigOptions::new(Codec::H265);
	o.busy = BusyPolicy::Share;
	let Some(rig) = rig(o).await else { return };
	let a = Rec::default();
	let client_a = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(a.clone())).await.unwrap();
	until("A streams", Duration::from_secs(10), || a.frames() >= 20).await;
	let b = Rec::default();
	// A fixed bitrate: no adaptive step re-asks for the stream, so only the host's hand-over can bring it back
	// (the Android app, for one, does not ask again by itself).
	let mut pb = rig.params();
	pb.bitrate_kbps = 8000;
	let client_b = Client::connect(&rig.client_config("b.key"), pb, Box::new(b.clone())).await.unwrap();
	until("B watches", Duration::from_secs(10), || b.frames() >= 20).await;
	// The owner leaves: B keeps getting pictures (its own capture now) and gets the controls.
	client_a.disconnect().await;
	let before = b.frames();
	until("B streams on its own", Duration::from_secs(3), || b.frames() >= before + 60).await;
	assert_eq!(rig.log.opens.load(Ordering::SeqCst), 2, "B opened the capture again");
	client_b.send_input(InputEvent::Key { code: 9, down: true });
	until("B's key arrives", Duration::from_secs(3), || !rig.input.events.lock().unwrap().is_empty()).await;
	client_b.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_share_policy_lets_many_devices_watch_one_encode() {
	let mut o = RigOptions::new(Codec::H265);
	o.busy = BusyPolicy::Share;
	let Some(rig) = rig(o).await else { return };
	let a = Rec::default();
	let client_a = Client::connect(&rig.client_config("a.key"), rig.params(), Box::new(a.clone())).await.unwrap();
	until("A streams", Duration::from_secs(10), || a.frames() >= 20).await;
	// Four more devices: each watches the same stream, nobody is told the host is busy.
	let mut watchers = Vec::new();
	for name in ["b.key", "c.key", "d.key", "e.key"] {
		let rec = Rec::default();
		let client = Client::connect(&rig.client_config(name), rig.params(), Box::new(rec.clone())).await.unwrap();
		watchers.push((client, rec));
	}
	for (i, (_, rec)) in watchers.iter().enumerate() {
		until(&format!("watcher {i} gets pictures"), Duration::from_secs(10), || rec.frames() >= 20).await;
		assert!(!rec.has_event(|e| matches!(e, ClientEvent::HostError(m) if m.contains("another device"))));
		indices(&rig, rec);
	}
	assert_eq!(rig.log.opens.load(Ordering::SeqCst), 1, "one capture, one encode for everybody");
	assert_eq!(rig.log.open_now.load(Ordering::SeqCst), 1);
	// A watcher's input goes nowhere; the owner's does.
	watchers[0].0.send_input(InputEvent::Key { code: 7, down: true });
	tokio::time::sleep(Duration::from_millis(200)).await;
	assert!(rig.input.events.lock().unwrap().is_empty(), "watchers have no controls");
	client_a.send_input(InputEvent::Key { code: 9, down: true });
	until("the owner's key arrives", Duration::from_secs(3), || !rig.input.events.lock().unwrap().is_empty()).await;
	let before = a.frames();
	tokio::time::sleep(Duration::from_millis(1000)).await;
	assert!(a.frames() > before + 20, "the owner is not disturbed");
	for (client, _) in watchers {
		client.disconnect().await;
	}
	client_a.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bitrate_step_is_applied_to_the_running_encoder() {
	let Some(rig) = rig(RigOptions::new(Codec::H264)).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	p.adaptive = false;
	p.bitrate_kbps = 6000;
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("frames", Duration::from_secs(10), || rec.frames() >= 30).await;
	let opened = rig.log.opened.lock().unwrap()[0].clone();
	assert_eq!(opened.kbps, 6000);
	assert_eq!(opened.max_kbps, 50_000, "the peak the encoder is opened with is the host's ceiling");

	// A rate step: applied to the running encoder, the RTP stream goes on.
	client.set_bitrate_kbps(3000);
	until("the encoder gets the new rate", Duration::from_secs(5), || rig.log.bitrates.lock().unwrap().contains(&3000)).await;
	// Above the ceiling: clamped to it.
	client.set_bitrate_kbps(90_000);
	until("clamped to the peak", Duration::from_secs(5), || rig.log.bitrates.lock().unwrap().contains(&50_000)).await;
	let n = rec.frames();
	until("frames go on", Duration::from_secs(5), || rec.frames() >= n + 30).await;
	assert_eq!(rig.log.opens.load(Ordering::SeqCst), 1, "no reopen for a bitrate step");
	let stats = client.stats();
	assert_eq!((stats.restarts, stats.frames_dropped), (0, 0), "{stats:?}");
	client.disconnect().await;
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_direct_address_needs_no_relay_id() {
	let Some(rig) = rig(RigOptions::new(Codec::H265)).await else { return };
	let port = rig.host.local_addr().unwrap().port();
	let rec = Rec::default();
	let mut p = rig.params();
	p.target = Target::Addr(([127, 0, 0, 1], port).into());
	p.expected_host_key = Some(rig.host.public_key());
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	assert_eq!(client.info().transport, "direct");
	assert_eq!(client.info().host_key, Some(rig.host.public_key()));
	until("frames", Duration::from_secs(10), || rec.frames() >= 30).await;
	indices(&rig, &rec);
	client.disconnect().await;

	// The wrong pinned key: refused before anything is sent to it.
	let mut p = rig.params();
	p.target = Target::Addr(([127, 0, 0, 1], port).into());
	p.expected_host_key = Some([7u8; 32]);
	p.connect_timeout = Duration::from_secs(3);
	assert!(Client::connect(&rig.client_config("a.key"), p, Box::new(Rec::default())).await.is_err());
	rig.host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capture_that_fails_to_open_is_reported_and_the_next_request_works() {
	let mut o = RigOptions::new(Codec::H264);
	o.fail_first_open = true;
	let Some(rig) = rig(o).await else { return };
	let rec = Rec::default();
	let mut p = rig.params();
	p.adaptive = false;
	p.bitrate_kbps = 5000;
	let client = Client::connect(&rig.client_config("a.key"), p, Box::new(rec.clone())).await.unwrap();
	until("the error line", Duration::from_secs(5), || {
		rec.has_event(|e| matches!(e, ClientEvent::HostError(m) if m.contains("the encoder is busy")))
	})
	.await;
	assert_eq!(rec.frames(), 0);
	// The client asks again (here: a bitrate step re-sends the request).
	client.set_bitrate_kbps(4000);
	until("frames after the retry", Duration::from_secs(10), || rec.frames() >= 20).await;
	client.disconnect().await;
	rig.host.stop().await;
}
