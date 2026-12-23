//! The PS5 app without a PS5: runs the payload's brain (user interface, client engine, terminal protocol) in this
//! process and plays the title against it from a script — controller presses in, pictures of the UI layer,
//! the access units and the sound out.
//!
//! ```text
//! pulsar-ps5-sim --script flow.txt --out out/ [--dir state/] [--port 47811] [--no-brain] [--host-stopped]
//! ```
//!
//! Script, one command per line (`#` starts a comment):
//! `wait <ms>` · `press <button> [ms]` · `hold <button>` · `release <button>` · `stick <lx> <ly>` (0..255) ·
//! `shot <name>` (writes `<out>/<name>.png`, the UI layer over grey where a stream would show) ·
//! `expect view <0|1|2>` · `expect video` (access units arrived since the last check) ·
//! `expect audio` · `id <digits>` (types on the Enter ID screen's digit pad, from its opening position) ·
//! `text <characters>` (types on the password keyboard, from its opening position).
//!
//! Buttons: cross circle square triangle up down left right l1 r1 l2 r2 l3 r3 options touchpad.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pulsar_console_ui::{HostSession, HostState};
use pulsar_ps5_host::app::{self, HostControl, Options};
use pulsar_ps5_host::protocol::{self, kind};
use pulsar_ps5_host::terminal;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const W: usize = 1920;
const H: usize = 1080;

/// A host that only exists on the home screen.
struct StubHost {
	running: Mutex<bool>,
	access: Mutex<(bool, Option<String>)>,
	incoming: Mutex<Option<pulsar_console_ui::IncomingRequest>>,
	session: bool,
	paired: Mutex<usize>,
	/// The first paired device's controls are blocked.
	paired_blocked: AtomicBool,
}

impl HostControl for StubHost {
	fn state(&self) -> HostState {
		if !*self.running.lock().unwrap() {
			return HostState::Stopped;
		}
		HostState::Running {
			id: Some("590374812".to_string()),
			name: "PS5".to_string(),
			relay_ok: true,
			session: self.session.then(|| HostSession { id: 1, peer: "Laptop".into(), codec: "H265".into(), width: 1920, height: 1080, fps: 60, kbps: 14000, rtt_ms: 4, view_only: false, blocked: false, watchers: 0, watching: Vec::new() }),
			// Unattended access shows no password.
			otp: if self.access.lock().unwrap().0 { None } else { Some("96r4-eruy".to_string()) },
			incoming: self.incoming.lock().unwrap().clone(),
			address: Some("192.168.1.50:58418".to_string()),
		}
	}

	fn start(&self) {
		*self.running.lock().unwrap() = true;
	}

	fn stop(&self) {
		*self.running.lock().unwrap() = false;
	}

	fn answer(&self, _id: u32, allow: bool, view_only: bool) {
		println!("host: incoming request {}", if !allow { "denied" } else if view_only { "allowed to watch" } else { "allowed" });
		*self.incoming.lock().unwrap() = None;
	}

	fn access(&self) -> (bool, Option<String>) {
		self.access.lock().unwrap().clone()
	}

	fn set_access(&self, unattended: bool, password: Option<String>) {
		println!("host: access unattended {unattended}, password {}", if password.is_some() { "set" } else { "none" });
		*self.access.lock().unwrap() = (unattended, password);
	}

	fn relay(&self) -> String {
		String::new()
	}

	fn set_relay(&self, relay: &str) {
		println!("host: relay {relay}");
	}

	fn paired_devices(&self) -> Vec<pulsar_console_ui::PairedDevice> {
		let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
		(0..*self.paired.lock().unwrap())
			.map(|i| pulsar_console_ui::PairedDevice {
				key: format!("{i:064x}"),
				name: ["Laptop", "Gaming PC", "Phone", "Tablet"][i % 4].to_string(),
				id: "214 365 870".to_string(),
				last_seen_unix: now - 3600 * (i as u64 * 7 + 1),
				blocked: i == 0 && self.paired_blocked.load(Ordering::SeqCst),
				left: false,
			})
			.collect()
	}

	fn relay_sign_in(&self, _password: &str, code: Option<&str>) {
		println!("host: relay sign-in, code {}", if code.is_some() { "given" } else { "none" });
	}

	fn relay_signed_in(&self) -> bool {
		false
	}

	fn set_device_name(&self, name: &str) {
		println!("host: device name {name:?}");
	}

	fn totp(&self) -> bool {
		false
	}

	fn set_totp(&self, secret: Option<String>) {
		println!("host: two-factor {}", if secret.is_some() { "on" } else { "off" });
	}

	fn give_back_paired(&self, key: &str) {
		println!("host: controls given back to paired device {key}");
		self.paired_blocked.store(false, Ordering::SeqCst);
	}

	fn forget_paired(&self, key: Option<&str>) {
		let mut n = self.paired.lock().unwrap();
		match key {
			Some(k) => {
				println!("host: forget paired device {k}");
				*n = n.saturating_sub(1);
			}
			None => {
				println!("host: forget {} paired devices", *n);
				*n = 0;
			}
		}
	}
}

/// What the stand-in title has seen.
struct Seen {
	ui: Mutex<Vec<u8>>,
	view: AtomicU8,
	units: AtomicU64,
	keyframes: AtomicU64,
	video_bytes: AtomicU64,
	audio_frames: AtomicU64,
	rects: AtomicU64,
	rect_bytes: AtomicU64,
	config: Mutex<Option<Vec<u8>>>,
	rumble: AtomicU32,
}

fn button_bit(name: &str) -> Option<u32> {
	Some(match name {
		"l3" => 0x2,
		"r3" => 0x4,
		"options" => 0x8,
		"up" => 0x10,
		"right" => 0x20,
		"down" => 0x40,
		"left" => 0x80,
		"l2" => 0x100,
		"r2" => 0x200,
		"l1" => 0x400,
		"r1" => 0x800,
		"triangle" => 0x1000,
		"circle" => 0x2000,
		"cross" => 0x4000,
		"square" => 0x8000,
		"touchpad" => 0x10_0000,
		_ => return None,
	})
}

fn pad_message(buttons: u32, lx: u8, ly: u8) -> Vec<u8> {
	let mut p = [0u8; protocol::Pad::LEN];
	p[1] = 1;
	p[4..8].copy_from_slice(&buttons.to_le_bytes());
	(p[8], p[9], p[10], p[11]) = (lx, ly, 128, 128);
	if buttons & 0x100 != 0 {
		p[12] = 255;
	}
	if buttons & 0x200 != 0 {
		p[13] = 255;
	}
	p[68..72].copy_from_slice(&1.0f32.to_le_bytes());
	protocol::message(kind::PAD, &p)
}

fn write_png(path: &std::path::Path, rgba: &[u8]) -> std::io::Result<()> {
	let file = std::io::BufWriter::new(std::fs::File::create(path)?);
	let mut encoder = png::Encoder::new(file, W as u32, H as u32);
	encoder.set_color(png::ColorType::Rgba);
	encoder.set_depth(png::BitDepth::Eight);
	encoder.set_compression(png::Compression::Fast);
	let mut writer = encoder.write_header().map_err(std::io::Error::other)?;
	writer.write_image_data(rgba).map_err(std::io::Error::other)
}

/// The screen as the title would show it: the UI layer, over a grey "stream" in the stream views.
fn compose(seen: &Seen) -> Vec<u8> {
	let ui = seen.ui.lock().unwrap();
	let view = seen.view.load(Ordering::Relaxed);
	let mut out = vec![0u8; W * H * 4];
	for (i, (o, u)) in out.chunks_exact_mut(4).zip(ui.chunks_exact(4)).enumerate() {
		let (x, y) = (i % W, i / W);
		let stream = if (x / 64 + y / 64) % 2 == 0 { [70, 74, 82] } else { [58, 62, 70] };
		let a = match view {
			0 => 255,
			1 => u[3] as u32,
			_ => 0,
		};
		for c in 0..3 {
			o[c] = ((u[c] as u32 * a + stream[c] as u32 * (255 - a)) / 255) as u8;
		}
		o[3] = 255;
	}
	out
}

async fn reader(mut stream: tokio::net::tcp::OwnedReadHalf, seen: Arc<Seen>, tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>, out: PathBuf) {
	let mut video: Option<std::fs::File> = None;
	let mut audio: Option<std::fs::File> = None;
	let mut payload = Vec::new();
	loop {
		let mut head = [0u8; protocol::HEADER];
		if stream.read_exact(&mut head).await.is_err() {
			break;
		}
		let (kind, len) = protocol::parse_header(&head);
		payload.resize(len, 0);
		if stream.read_exact(&mut payload).await.is_err() {
			break;
		}
		match kind {
			kind::UI_RECT if len >= 12 => {
				let v = |at: usize| u16::from_le_bytes([payload[at], payload[at + 1]]) as usize;
				let (x, y, w, h) = (v(0), v(2), v(4), v(6));
				if x + w > W || y + h > H {
					println!("title: UI_RECT outside the screen: {x},{y} {w}x{h}");
					continue;
				}
				seen.rects.fetch_add(1, Ordering::Relaxed);
				seen.rect_bytes.fetch_add(len as u64, Ordering::Relaxed);
				let mut ui = seen.ui.lock().unwrap();
				if payload[8] == 0 {
					for row in 0..h {
						ui[((y + row) * W + x) * 4..((y + row) * W + x + w) * 4].copy_from_slice(&payload[12 + row * w * 4..12 + (row + 1) * w * 4]);
					}
				} else {
					let (mut cx, mut cy) = (0, 0);
					for run in payload[12..].chunks_exact(6) {
						for _ in 0..u16::from_le_bytes([run[0], run[1]]) {
							if cy >= h {
								break;
							}
							let at = ((y + cy) * W + x + cx) * 4;
							ui[at..at + 4].copy_from_slice(&run[2..6]);
							cx += 1;
							if cx == w {
								cx = 0;
								cy += 1;
							}
						}
					}
					if (cx, cy) != (0, h) {
						println!("title: UI_RECT runs cover {cy} rows + {cx} of {w}x{h}");
					}
				}
			}
			kind::VIEW if len >= 1 => {
				println!("title: view {}", payload[0]);
				seen.view.store(payload[0], Ordering::Relaxed);
			}
			kind::VIDEO_CONFIG if len >= 16 => {
				let v = |at: usize| u16::from_le_bytes([payload[at], payload[at + 1]]);
				println!("title: video config codec {} profile {} level {} dpb {} coded {}x{} visible {}x{} fps {}", payload[0], payload[1], payload[2], payload[3], v(4), v(6), v(8), v(10), v(12));
				if payload[0] != 0 {
					let name = if payload[0] == 2 { "video.h265" } else { "video.h264" };
					video = std::fs::File::create(out.join(name)).ok();
				} else {
					video = None;
				}
				*seen.config.lock().unwrap() = Some(payload.clone());
			}
			kind::VIDEO_AU if len > 16 => {
				seen.units.fetch_add(1, Ordering::Relaxed);
				seen.video_bytes.fetch_add(len as u64 - 16, Ordering::Relaxed);
				if payload[8] & 1 != 0 {
					seen.keyframes.fetch_add(1, Ordering::Relaxed);
				}
				if let Some(f) = &mut video {
					let _ = f.write_all(&payload[16..]);
				}
				// What a title that decodes in 2 ms and flips in 5 would report.
				let mut shown = payload[..8].to_vec();
				for v in [2000u32, 5000, 0, 0] {
					shown.extend_from_slice(&v.to_le_bytes());
				}
				let _ = tx.send(protocol::message(kind::FRAME_SHOWN, &shown));
			}
			kind::AUDIO => {
				seen.audio_frames.fetch_add(len as u64 / 4, Ordering::Relaxed);
				if audio.is_none() {
					audio = std::fs::File::create(out.join("audio.s16")).ok();
				}
				if let Some(f) = &mut audio {
					let _ = f.write_all(&payload);
				}
			}
			kind::RUMBLE if len >= 3 => {
				seen.rumble.fetch_add(1, Ordering::Relaxed);
				println!("title: rumble {} {}", payload[1], payload[2]);
			}
			kind::DISPLAY if len >= 1 => println!("title: asked for {} Hz", if payload[0] != 0 { 120 } else { 60 }),
			kind::EXIT => {
				println!("title: asked to close");
				std::process::exit(0);
			}
			_ => {}
		}
	}
	println!("title: the payload closed the connection");
}

#[tokio::main]
async fn main() {
	let args: Vec<String> = std::env::args().skip(1).collect();
	let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
	let flag = |name: &str| args.iter().any(|a| a == name);
	let port: u16 = value("--port").and_then(|p| p.parse().ok()).unwrap_or(47811);
	let out = PathBuf::from(value("--out").unwrap_or_else(|| "sim-out".to_string()));
	let dir = PathBuf::from(value("--dir").unwrap_or_else(|| out.join("state").to_string_lossy().into_owned()));
	std::fs::create_dir_all(&out).expect("output directory");
	std::fs::create_dir_all(&dir).expect("state directory");
	let script = value("--script").map(|p| std::fs::read_to_string(p).expect("script")).unwrap_or_else(|| "wait 1500\nshot home\n".to_string());

	if !flag("--no-brain") {
		pulsar_ps5_host::logging::start(&out.join("brain.log").to_string_lossy());
		let listener = TcpListener::bind(("127.0.0.1", port)).await.expect("loopback port");
		let current: terminal::Current = Arc::new(Mutex::new(None));
		let (events_tx, events_rx) = tokio::sync::mpsc::channel(256);
		let quit = Arc::new(tokio::sync::Notify::new());
		tokio::spawn(terminal::serve(listener, current.clone(), events_tx, quit));
		let host = Arc::new(StubHost {
			running: Mutex::new(!flag("--host-stopped")),
			access: Mutex::new((false, None)),
			incoming: Mutex::new(value("--incoming").map(|peer| pulsar_console_ui::IncomingRequest { id: 1, peer, pair: flag("--incoming-pair") })),
			session: flag("--host-session"),
			paired: Mutex::new(value("--paired").and_then(|n| n.parse().ok()).unwrap_or(0)),
			paired_blocked: AtomicBool::new(true),
		});
		let copies = pulsar_ps5_host::copies::Copies::new(&dir);
		let options = Options { copies, dir, console_name: "PS5 (simulated)".to_string(), version: env!("CARGO_PKG_VERSION").to_string() };
		tokio::spawn(app::run(current, events_rx, host, options));
	}

	let stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect to the brain");
	let _ = stream.set_nodelay(true);
	let (read, mut write) = stream.into_split();
	let seen = Arc::new(Seen {
		ui: Mutex::new(vec![0u8; W * H * 4]),
		view: AtomicU8::new(0),
		units: AtomicU64::new(0),
		keyframes: AtomicU64::new(0),
		video_bytes: AtomicU64::new(0),
		audio_frames: AtomicU64::new(0),
		rects: AtomicU64::new(0),
		rect_bytes: AtomicU64::new(0),
		config: Mutex::new(None),
		rumble: AtomicU32::new(0),
	});
	let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
	tokio::spawn(async move {
		while let Some(m) = rx.recv().await {
			if write.write_all(&m).await.is_err() {
				break;
			}
		}
	});
	let mut hello = Vec::new();
	hello.extend_from_slice(&protocol::VERSION.to_le_bytes());
	hello.extend_from_slice(&(W as u16).to_le_bytes());
	hello.extend_from_slice(&(H as u16).to_le_bytes());
	hello.extend_from_slice(&13u32.to_le_bytes());
	hello.extend_from_slice(&3u32.to_le_bytes()); // decoder + audio
	let _ = tx.send(protocol::message(kind::HELLO, &hello));
	tokio::spawn(reader(read, seen.clone(), tx.clone(), out.clone()));

	let (mut buttons, mut lx, mut ly) = (0u32, 128u8, 128u8);
	let (mut units_before, mut audio_before) = (0u64, 0u64);
	let mut failed = 0;
	let mut keypad = (1usize, 1usize);
	let mut keyboard = (1usize, 4usize);
	// The title repeats the pad state; the brain's timers do not depend on it, but be a faithful stand-in.
	let _ = tx.send(pad_message(buttons, lx, ly));
	for (number, line) in script.lines().enumerate() {
		let line = line.split('#').next().unwrap_or("").trim();
		let words: Vec<&str> = line.split_whitespace().collect();
		let Some(&command) = words.first() else { continue };
		let ms = |i: usize, default: u64| words.get(i).and_then(|w| w.parse::<u64>().ok()).unwrap_or(default);
		match command {
			"wait" => tokio::time::sleep(Duration::from_millis(ms(1, 100))).await,
			"press" | "hold" | "release" => {
				let Some(bit) = words.get(1).and_then(|b| button_bit(b)) else {
					println!("line {}: unknown button", number + 1);
					failed += 1;
					continue;
				};
				if command != "release" {
					buttons |= bit;
					let _ = tx.send(pad_message(buttons, lx, ly));
				}
				if command == "press" {
					tokio::time::sleep(Duration::from_millis(ms(2, 60))).await;
				}
				if command != "hold" {
					buttons &= !bit;
					let _ = tx.send(pad_message(buttons, lx, ly));
					tokio::time::sleep(Duration::from_millis(40)).await;
				}
			}
			"id" => {
				// The digit pad: 1 2 3 / 4 5 6 / 7 8 9 / delete 0 connect; the focus starts on 5 and stays where it was.
				for digit in words.get(1).copied().unwrap_or("").chars().filter(|c| c.is_ascii_digit()) {
					let d = digit as usize - '0' as usize;
					let (row, col) = if d == 0 { (3, 1) } else { ((d - 1) / 3, (d - 1) % 3) };
					let mut steps: Vec<u32> = Vec::new();
					steps.extend(std::iter::repeat(0x40).take(row.saturating_sub(keypad.0)));
					steps.extend(std::iter::repeat(0x10).take(keypad.0.saturating_sub(row)));
					steps.extend(std::iter::repeat(0x20).take(col.saturating_sub(keypad.1)));
					steps.extend(std::iter::repeat(0x80).take(keypad.1.saturating_sub(col)));
					steps.push(0x4000);
					for bit in steps {
						let _ = tx.send(pad_message(bit, 128, 128));
						tokio::time::sleep(Duration::from_millis(50)).await;
						let _ = tx.send(pad_message(0, 128, 128));
						tokio::time::sleep(Duration::from_millis(50)).await;
					}
					keypad = (row, col);
				}
			}
			"text" => {
				// The password keyboard: four rows of ten keys; the focus starts on "t" and stays where it was.
				const ROWS: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl@", "zxcvbnm.-_"];
				for c in words.get(1).copied().unwrap_or("").chars() {
					let Some((row, col)) = ROWS.iter().enumerate().find_map(|(r, keys)| keys.find(c).map(|col| (r, col))) else {
						println!("line {}: no key for {c:?}", number + 1);
						failed += 1;
						continue;
					};
					let mut steps: Vec<u32> = Vec::new();
					steps.extend(std::iter::repeat(0x40).take(row.saturating_sub(keyboard.0)));
					steps.extend(std::iter::repeat(0x10).take(keyboard.0.saturating_sub(row)));
					steps.extend(std::iter::repeat(0x20).take(col.saturating_sub(keyboard.1)));
					steps.extend(std::iter::repeat(0x80).take(keyboard.1.saturating_sub(col)));
					steps.push(0x4000);
					for bit in steps {
						let _ = tx.send(pad_message(bit, 128, 128));
						tokio::time::sleep(Duration::from_millis(50)).await;
						let _ = tx.send(pad_message(0, 128, 128));
						tokio::time::sleep(Duration::from_millis(50)).await;
					}
					keyboard = (row, col);
				}
			}
			"stick" => {
				(lx, ly) = (ms(1, 128) as u8, ms(2, 128) as u8);
				let _ = tx.send(pad_message(buttons, lx, ly));
			}
			"shot" => {
				let name = words.get(1).copied().unwrap_or("shot");
				let path = out.join(format!("{name}.png"));
				match write_png(&path, &compose(&seen)) {
					Ok(()) => println!("shot {} (view {})", path.display(), seen.view.load(Ordering::Relaxed)),
					Err(e) => println!("shot {name}: {e}"),
				}
			}
			"expect" => {
				let ok = match words.get(1).copied() {
					Some("view") => seen.view.load(Ordering::Relaxed) as u64 == ms(2, 0),
					Some("video") => {
						let now = seen.units.load(Ordering::Relaxed);
						let ok = now > units_before;
						units_before = now;
						ok
					}
					Some("audio") => {
						let now = seen.audio_frames.load(Ordering::Relaxed);
						let ok = now > audio_before;
						audio_before = now;
						ok
					}
					_ => false,
				};
				println!("line {}: {line}: {}", number + 1, if ok { "ok" } else { "FAILED" });
				failed += !ok as i32;
			}
			other => {
				println!("line {}: unknown command {other}", number + 1);
				failed += 1;
			}
		}
	}
	println!(
		"summary: {} UI rectangles ({} kB), {} access units ({} keyframes, {} kB), {:.1} s of sound, {} rumble messages, {} failed checks",
		seen.rects.load(Ordering::Relaxed),
		seen.rect_bytes.load(Ordering::Relaxed) / 1000,
		seen.units.load(Ordering::Relaxed),
		seen.keyframes.load(Ordering::Relaxed),
		seen.video_bytes.load(Ordering::Relaxed) / 1000,
		seen.audio_frames.load(Ordering::Relaxed) as f64 / 48000.0,
		seen.rumble.load(Ordering::Relaxed),
		failed
	);
	let _ = tx.send(protocol::message(kind::BYE, &[]));
	tokio::time::sleep(Duration::from_millis(200)).await;
	std::process::exit(if failed == 0 { 0 } else { 1 });
}
