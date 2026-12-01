//! A client's DualSense gets the console's HD haptics: what PS5 games drive a DualSense's voice coils with.
//!
//! Games do not send these to the pad as output fields: the console has one audio-like haptics channel
//! (`ps5_avcap::Capture::start_haptic`), 47 packets a second, each 64 frames of 3 kHz stereo f32 and padding
//! (docs/spec/virtual-input.md 4.3). 3 kHz stereo is exactly a Bluetooth DualSense's haptics format, so each packet
//! becomes two 10.667 ms pad frames (32 stereo samples, signed 8-bit) and goes to the client as `TAG_DS5`
//! `Ds5Media::Slot` media — the same stream a desktop host sends — which plays them on the real pad's voice coils.
//!
//! The channel is the console's, not one pad's: it carries the first player's haptics. It is read only while a
//! client's first pad is driven, and only the stream owner's input sink hands it out. A client that drives a
//! DualSense (`Ds5Input`) gets the waveform; any other pad (`GamepadSlot`: an Xbox pad, a DS4) gets it as two-motor
//! rumble instead ([`Envelope`]): what most PS5 games use in place of the classic motors.
//!
//! A wrong call shape for this channel killed a reference project's payload (signal 11, 9.60). The shape here is the
//! measured one, and a marker file guards the first open: a host that dies while opening it leaves
//! `haptic-opening`, and the next host turns it into `haptic-blocked` and never tries again (delete it to retry).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU16, AtomicU8, Ordering};
use std::sync::Mutex;

use pulsar_client_engine::pulsar_core::input::ds5::haptics::{Frame, FRAME_BYTES, FRAME_SAMPLES};

/// Stereo frames of samples at the start of a console packet (the rest is padding).
const PACKET_SAMPLES: usize = 64;
/// Frames held for the input sink before the oldest goes (≈ 170 ms).
#[cfg_attr(not(target_os = "freebsd"), allow(dead_code))]
const QUEUE_MAX: usize = 16;
/// Silent frames still sent after the last sound (a click's tail), then nothing until the next sound.
const HANGOVER: u32 = 24;

/// What the client's first pad takes: nothing, the waveform (a DualSense), or rumble (any other pad).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
	Off = 0,
	Ds5 = 1,
	Rumble = 2,
}

static MODE: AtomicU8 = AtomicU8::new(0);
/// The haptics as rumble (large << 8 | small), for a pad in [`Mode::Rumble`].
static LEVELS: AtomicU16 = AtomicU16::new(0);
/// The last virtual pad's handle and user, for the controller speaker probe.
static PAD: Mutex<(u32, u32)> = Mutex::new((0, 0));

/// A virtual pad was made (diagnostics).
pub fn note_pad(handle: u32, user: u32) {
	*PAD.lock().unwrap() = (handle, user);
}
static QUEUE: Mutex<VecDeque<Frame>> = Mutex::new(VecDeque::new());

/// What the client's first pad takes now.
pub fn set_mode(mode: Mode) {
	if MODE.swap(mode as u8, Ordering::SeqCst) != mode as u8 {
		QUEUE.lock().unwrap().clear();
		LEVELS.store(0, Ordering::SeqCst);
	}
}

pub fn mode() -> Mode {
	match MODE.load(Ordering::SeqCst) {
		1 => Mode::Ds5,
		2 => Mode::Rumble,
		_ => Mode::Off,
	}
}

pub fn wanted() -> bool {
	mode() != Mode::Off
}

/// The haptics as rumble now: (large, small), 0-255.
pub fn rumble_levels() -> (u8, u8) {
	let v = LEVELS.load(Ordering::SeqCst);
	((v >> 8) as u8, v as u8)
}

/// The haptics waveform turned into two motor levels, one packet (21.3 ms) at a time, the way the PS5 Moonlight host
/// measured it works (ProsperoSunshine `haptics.md`, M 9.60 and 13.00): peaks rather than averages; below ~120 Hz to
/// the large motor, the rest to the small one; linear, at most 128 of 255 (more was far too strong); each level falls
/// to 0.36× per packet unless the next packet holds it up.
#[derive(Default)]
pub struct Envelope {
	/// One-pole low-pass state, per channel.
	lp: [f32; 2],
	large: f32,
	small: f32,
}

/// Low-pass coefficient for ~120 Hz at 3 kHz (1 - e^(-2π·120/3000)).
const LP_ALPHA: f32 = 0.222;
/// Packet-to-packet fall.
const DECAY: f32 = 0.36;
/// Level for a full-scale peak, and the cap.
const RUMBLE_SCALE: f32 = 160.0;
const RUMBLE_MAX: f32 = 128.0;

impl Envelope {
	/// Takes one console packet (f32le stereo); returns (large, small).
	pub fn push(&mut self, packet: &[u8]) -> (u8, u8) {
		let (mut low, mut high) = (0f32, 0f32);
		for i in 0..PACKET_SAMPLES.min(packet.len() / 8) {
			for c in 0..2 {
				let at = (i * 2 + c) * 4;
				let x = f32::from_le_bytes([packet[at], packet[at + 1], packet[at + 2], packet[at + 3]]);
				let x = if x.is_finite() { x } else { 0.0 };
				self.lp[c] += LP_ALPHA * (x - self.lp[c]);
				low = low.max(self.lp[c].abs());
				high = high.max((x - self.lp[c]).abs());
			}
		}
		self.large = (self.large * DECAY).max(low);
		self.small = (self.small * DECAY).max(high);
		let level = |v: f32| (v * RUMBLE_SCALE).round().min(RUMBLE_MAX) as u8;
		let out = (level(self.large), level(self.small));
		// Specks below 4/255 are noise in a silent packet: off.
		(if out.0 < 4 { 0 } else { out.0 }, if out.1 < 4 { 0 } else { out.1 })
	}
}

#[cfg_attr(not(target_os = "freebsd"), allow(dead_code))]
fn store_levels((large, small): (u8, u8)) {
	LEVELS.store((large as u16) << 8 | small as u16, Ordering::SeqCst);
}

/// The next pad frame for the client, oldest first.
pub fn pop() -> Option<Frame> {
	QUEUE.lock().unwrap().pop_front()
}

#[cfg_attr(not(target_os = "freebsd"), allow(dead_code))]
fn push(frames: &[Frame]) {
	let mut q = QUEUE.lock().unwrap();
	for f in frames {
		if q.len() >= QUEUE_MAX {
			q.pop_front();
		}
		q.push_back(*f);
	}
}

fn to_s8(x: f32) -> u8 {
	((x * 127.0).round().clamp(-128.0, 127.0) as i8) as u8
}

/// One console packet (f32le stereo, interleaved) → its two pad frames; `None` for a packet too short to hold the
/// 64 sample frames.
pub fn frames_of(packet: &[u8]) -> Option<[Frame; 2]> {
	if packet.len() < PACKET_SAMPLES * 2 * 4 {
		return None;
	}
	let mut out = [[0u8; FRAME_BYTES]; 2];
	for i in 0..PACKET_SAMPLES * 2 {
		let b = &packet[i * 4..i * 4 + 4];
		let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
		let v = if v.is_finite() { v } else { 0.0 };
		out[i / (FRAME_SAMPLES * 2)][i % (FRAME_SAMPLES * 2)] = to_s8(v);
	}
	Some(out)
}

/// Whether a frame carries anything (int8 zero is silence).
fn audible(f: &Frame) -> bool {
	f.iter().any(|&b| b != 0)
}

/// Tracks silence so a quiet channel sends nothing (the pad then plays no slots).
#[derive(Default)]
pub struct Gate {
	quiet: u32,
}

impl Gate {
	/// The frames of one packet worth sending.
	pub fn pass(&mut self, frames: [Frame; 2]) -> Vec<Frame> {
		let mut out = Vec::new();
		for f in frames {
			if audible(&f) {
				self.quiet = 0;
			} else {
				self.quiet = self.quiet.saturating_add(1);
			}
			if self.quiet <= HANGOVER {
				out.push(f);
			}
		}
		out
	}
}

#[cfg(target_os = "freebsd")]
pub(crate) use run::spawn;

#[cfg(target_os = "freebsd")]
mod run {
	use super::*;
	use std::path::Path;
	use std::time::Duration;

	const OPENING: &str = "/data/pulsar-ps5/haptic-opening";
	const BLOCKED: &str = "/data/pulsar-ps5/haptic-blocked";
	/// Diagnostics: this file appearing sends a 1 s test buzz (150 Hz) to the client's DualSense, the same way the
	/// console's haptics go — the whole path without a game. The host deletes it.
	const TEST: &str = "/data/pulsar-ps5/haptic-test";
	/// Diagnostics: the controller speaker channel, opened for 3 s per encoder number listed in this file (e.g. `2 0`),
	/// with what it gives logged. Never measured before; a crash here leaves `padspk-opening`.
	const PADSPK_PROBE: &str = "/data/pulsar-ps5/padspk-probe";
	const PADSPK_OPENING: &str = "/data/pulsar-ps5/padspk-opening";

	fn hex(b: &[u8]) -> String {
		b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
	}

	fn probe_pad_speaker(cap: &ps5_avcap::Capture, encoders: &str) {
		if Path::new(PADSPK_OPENING).exists() {
			log!("padspk: the last probe died in the call; not trying again (delete {PADSPK_OPENING})");
			return;
		}
		// `scan2`: each of the four config words in turn set to 0..4, the user id, the pad handle or the RA id (the
		// others at kind 0, purpose 2, encoder 2, RA id), with the third argument 0 and 1.
		if encoders.trim() == "scan2" {
			let (pad, user) = *PAD.lock().unwrap();
			let ra = cap.resource();
			let values = [0u32, 1, 2, 3, 4, user, pad, ra];
			let mut tried = 0;
			for flag in [0u8, 1] {
				for field in 0..4 {
					for v in values {
						let mut words = [0u32, 2, 2, ra];
						words[field] = v;
						tried += 1;
						let _ = std::fs::write(PADSPK_OPENING, format!("{words:?} {flag}"));
						let r = cap.start_pad_speaker_raw(words, flag);
						if let Ok(()) = r {
							log!("padspk: OPENED with words {words:x?} flag {flag}");
							cap.stop_pad_speaker();
						}
					}
				}
			}
			let _ = std::fs::remove_file(PADSPK_OPENING);
			log!("padspk: scan2 done, {tried} tried (pad {pad:#x}, user {user:#x}, ra {ra})");
			return;
		}
		// `scan`: every kind 0..4 × purpose 0..8 × encoder 0..5, logging only what opens.
		let combos: Vec<(u32, u32, u32)> = if encoders.trim() == "scan" {
			(0..4).flat_map(|k| (0..8).flat_map(move |p| (0..5).map(move |e| (k, p, e)))).collect()
		} else {
			encoders.split_whitespace().filter_map(|e| e.parse::<u32>().ok()).map(|e| (0, 2, e)).collect()
		};
		let scan = combos.len() > 8;
		for (kind, purpose, enc) in combos {
			let _ = std::fs::write(PADSPK_OPENING, format!("{kind} {purpose} {enc}"));
			let r = cap.start_pad_speaker_with(kind, purpose, enc);
			if scan && r.is_err() {
				// It answered: no crash, so the guard goes.
				let _ = std::fs::remove_file(PADSPK_OPENING);
				continue;
			}
			log!("padspk: kind {kind} purpose {purpose} encoder {enc}: open {r:?}");
			if r.is_ok() {
				let (mut out, mut header) = (Vec::new(), [0u8; 0x20]);
				let start = std::time::Instant::now();
				let (mut n, mut bytes, mut loud) = (0u32, 0usize, 0u32);
				while start.elapsed() < Duration::from_secs(3) {
					match cap.read_pad_speaker(&mut out, &mut header, Duration::from_millis(100)) {
						Ok(true) => {
							n += 1;
							bytes += out.len();
							if out.iter().any(|&b| b != 0) {
								loud += 1;
							}
							if n <= 3 {
								log!("padspk: packet {n}: {} bytes, header {}, first {}", out.len(), hex(&header), hex(&out[..out.len().min(32)]));
							}
						}
						Ok(false) => {}
						Err(e) => {
							log!("padspk: read: {e}");
							break;
						}
					}
				}
				log!("padspk: kind {kind} purpose {purpose} encoder {enc}: {n} packets, {bytes} bytes in 3 s, {loud} not all zero");
				cap.stop_pad_speaker();
			}
			let _ = std::fs::remove_file(PADSPK_OPENING);
		}
		log!("padspk: probe done");
	}

	/// The reader thread: while a DualSense client is driven and a capture runs, the haptics channel is open on it and
	/// its packets become pad frames.
	pub(crate) fn spawn(media: crate::media::Ps5Media) {
		if Path::new(OPENING).exists() {
			// The last host died while it opened the channel.
			let _ = std::fs::rename(OPENING, BLOCKED);
			log!("haptics: the last host died opening the haptics channel; turned off (delete {BLOCKED} to retry)");
		}
		let _ = std::thread::Builder::new().name("haptics".into()).spawn(move || run(media));
	}

	fn run(media: crate::media::Ps5Media) {
		let mut started_for: Option<u32> = None;
		let mut failed_for: Option<u32> = None;
		let mut gate = Gate::default();
		let mut envelope = Envelope::default();
		let mut packet = Vec::new();
		let mut packets = 0u64;
		loop {
			if mode() == Mode::Ds5 && Path::new(TEST).exists() {
				let _ = std::fs::remove_file(TEST);
				let frames = test_buzz();
				log!("haptics: test buzz, {} frames", frames.len());
				for chunk in frames.chunks(2) {
					push(chunk);
					std::thread::sleep(Duration::from_micros(21_333));
				}
			}
			if let Ok(encoders) = std::fs::read_to_string(PADSPK_PROBE) {
				let _ = std::fs::remove_file(PADSPK_PROBE);
				match media.capture_now() {
					Some((cap, _)) => probe_pad_speaker(&cap, &encoders),
					None => log!("padspk: no capture running (start a stream first)"),
				}
			}
			if !wanted() || Path::new(BLOCKED).exists() {
				std::thread::sleep(Duration::from_millis(100));
				continue;
			}
			let Some((cap, epoch)) = media.capture_now() else {
				std::thread::sleep(Duration::from_millis(100));
				continue;
			};
			if started_for != Some(epoch) {
				if failed_for == Some(epoch) {
					std::thread::sleep(Duration::from_millis(200));
					continue;
				}
				let _ = std::fs::write(OPENING, b"");
				match cap.start_haptic() {
					Ok(()) => {
						log!("haptics: channel open");
						started_for = Some(epoch);
						packets = 0;
					}
					Err(e) => {
						let _ = std::fs::remove_file(OPENING);
						log!("haptics: {e}");
						failed_for = Some(epoch);
						continue;
					}
				}
			}
			match cap.read_haptic(&mut packet, Duration::from_millis(100)) {
				Ok(true) => {
					packets += 1;
					if packets == 1 {
						// The read works: the guard is done.
						let _ = std::fs::remove_file(OPENING);
						log!("haptics: first packet, {} bytes", packet.len());
					}
					match mode() {
						Mode::Ds5 => {
							if let Some(frames) = frames_of(&packet) {
								let send = gate.pass(frames);
								if !send.is_empty() {
									push(&send);
								}
							}
						}
						Mode::Rumble => store_levels(envelope.push(&packet)),
						Mode::Off => {}
					}
				}
				Ok(false) => {}
				Err(e) => {
					log!("haptics: {e}");
					started_for = None;
					std::thread::sleep(Duration::from_millis(100));
				}
			}
		}
	}
}

/// One second of a 150 Hz sine at 80 % on both coils, as pad frames (the test buzz).
#[cfg_attr(not(target_os = "freebsd"), allow(dead_code))]
fn test_buzz() -> Vec<Frame> {
	let n = (3000 / FRAME_SAMPLES) as usize; // ≈ 1 s of 10.667 ms frames
	(0..n)
		.map(|k| {
			let mut f = [0u8; FRAME_BYTES];
			for i in 0..FRAME_SAMPLES {
				let t = (k * FRAME_SAMPLES + i) as f32 / 3000.0;
				let v = to_s8(0.8 * (2.0 * std::f32::consts::PI * 150.0 * t).sin());
				f[i * 2] = v;
				f[i * 2 + 1] = v;
			}
			f
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn packet(f: impl Fn(usize) -> f32) -> Vec<u8> {
		// 256 stereo frames like the console's 2048-byte packets: 64 of samples, then padding.
		(0..512).flat_map(|i| if i < 128 { f(i) } else { 0.0 }.to_le_bytes()).collect()
	}

	#[test]
	fn a_packet_becomes_two_pad_frames() {
		let p = packet(|i| if i % 2 == 0 { 1.0 } else { -1.0 });
		let [a, b] = frames_of(&p).unwrap();
		assert_eq!((a[0], a[1]), (127, (-127i8) as u8), "L then R, signed 8-bit");
		assert_eq!(a, b);
		// Sample 32 (the second frame's first) comes from packet frame 32.
		let p = packet(|i| if i == 64 { 0.5 } else { 0.0 });
		let [a, b] = frames_of(&p).unwrap();
		assert!(a.iter().all(|&x| x == 0));
		assert_eq!(b[0], 64);
		assert!(frames_of(&[0u8; 100]).is_none());
	}

	#[test]
	fn silence_is_sent_for_a_tail_then_not() {
		let mut g = Gate::default();
		let loud = frames_of(&packet(|_| 0.5)).unwrap();
		let quiet = frames_of(&packet(|_| 0.0)).unwrap();
		assert_eq!(g.pass(loud).len(), 2);
		let mut sent = 0;
		for _ in 0..40 {
			sent += g.pass(quiet).len();
		}
		assert_eq!(sent, HANGOVER as usize);
		assert_eq!(g.pass(loud).len(), 2, "sound again: sent at once");
	}

	#[test]
	fn haptics_become_rumble_that_falls_off() {
		let mut e = Envelope::default();
		// A 50 Hz thump goes to the large motor, a 1 kHz buzz to the small one.
		let low = packet(|i| 0.8 * (2.0 * std::f32::consts::PI * 50.0 * (i / 2) as f32 / 3000.0).sin());
		let (l, s) = e.push(&low);
		assert!(l > s, "thump: large {l} > small {s}");
		let mut e = Envelope::default();
		let high = packet(|i| 0.8 * (2.0 * std::f32::consts::PI * 1000.0 * (i / 2) as f32 / 3000.0).sin());
		let (l, s) = e.push(&high);
		assert!(s > l && s <= 128, "buzz: small {s} > large {l}, capped");
		// Silence afterwards: falls to off within a few packets.
		let quiet = packet(|_| 0.0);
		let mut last = (l, s);
		for _ in 0..6 {
			last = e.push(&quiet);
		}
		assert_eq!(last, (0, 0));
	}

	#[test]
	fn the_test_buzz_is_one_second_and_loud() {
		let b = test_buzz();
		assert_eq!(b.len(), 93);
		assert!(b.iter().all(audible));
		assert!(b.iter().flatten().any(|&x| (x as i8) > 90));
	}
}
