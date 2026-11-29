//! Console test of `ps5-input`: a virtual DualSense presses buttons while the capture takes a picture before
//! and after each, so the effect can be seen without anyone at the console.
//! Script: `/data/pulsar-ps5/inputtest.script`, one step per line — `press <button> [ms]`, `wait <ms>`,
//! `shot <name>`, `stick <lx> <ly> <ms>` (−1..1), `keys <hid usage> [ms]` (virtual keyboard). Default: Cross.
//! Log: `/data/pulsar-ps5/inputtest.log`; pictures: `/data/pulsar-ps5/shot-<name>.h264` (one keyframe each).
#![cfg(target_os = "freebsd")]

use std::ffi::c_char;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use ps5_avcap::{Capture, Codec, Size, VideoConfig};
use ps5_input::{buttons, user, PadState, PadUser, VirtualKeyboard, VirtualPad};

const DIR: &str = "/data/pulsar-ps5";

fn save(text: &str) {
	let _ = std::fs::create_dir_all(DIR);
	let _ = std::fs::write(format!("{DIR}/inputtest.log"), text);
}

/// One keyframe of the screen as it is now.
fn shot(out: &mut String, name: &str) {
	let cfg = VideoConfig { codec: Codec::H264, size: Size::P1080, fps60: true, average_bps: 20_000_000, peak_bps: 30_000_000, ten_bit: false };
	ps5_avcap::set_start_research(0, false);
	match Capture::open(&cfg) {
		Ok(cap) => {
			let mut buf = Vec::new();
			let start = Instant::now();
			while start.elapsed() < Duration::from_secs(2) {
				if let Ok(Some(f)) = cap.read(&mut buf, Duration::from_millis(100)) {
					if f.keyframe {
						let _ = std::fs::write(format!("{DIR}/shot-{name}.h264"), &buf);
						let _ = writeln!(out, "shot {name}: {} B", buf.len());
						break;
					}
				}
			}
		}
		Err(e) => {
			let _ = writeln!(out, "shot {name}: capture failed: {e}");
		}
	}
	save(out);
}

fn button(name: &str) -> Option<u32> {
	Some(match name {
		"cross" => buttons::CROSS,
		"circle" => buttons::CIRCLE,
		"square" => buttons::SQUARE,
		"triangle" => buttons::TRIANGLE,
		"up" => buttons::UP,
		"down" => buttons::DOWN,
		"left" => buttons::LEFT,
		"right" => buttons::RIGHT,
		"l1" => buttons::L1,
		"r1" => buttons::R1,
		"l2" => buttons::L2,
		"r2" => buttons::R2,
		"l3" => buttons::L3,
		"r3" => buttons::R3,
		"options" => buttons::OPTIONS,
		"create" => buttons::CREATE,
		"ps" => buttons::PS,
		"touchpad" => buttons::TOUCHPAD,
		_ => return None,
	})
}

fn run(out: &mut String) -> Result<(), String> {
	let _ = writeln!(out, "foreground user {:?}, signed in {:?}", user::foreground(), user::signed_in());
	if let Ok(Some(u)) = user::foreground() {
		let _ = writeln!(out, "name {:?}", user::name(u));
	}
	let _ = writeln!(out, "leftovers: {:?}", ps5_input::cleanup_leftovers().map(|c| format!("{c:?}")));
	save(out);
	let script = std::fs::read_to_string(format!("{DIR}/inputtest.script")).unwrap_or_else(|_| "shot before\npress cross 120\nwait 2500\nshot after\n".into());
	let t = Instant::now();
	let mut pad = VirtualPad::open(PadUser::Foreground).map_err(|e| format!("pad open: {e}"))?;
	let _ = writeln!(out, "pad open in {:.1} ms: handle {:#x}, bus id {:#x}, user {:#x}", t.elapsed().as_secs_f64() * 1000.0, pad.handle(), pad.bus_id(), pad.user());
	save(out);
	std::thread::sleep(Duration::from_millis(1500));
	let mut keyboard: Option<VirtualKeyboard> = None;
	for line in script.lines() {
		let w: Vec<&str> = line.split_whitespace().collect();
		let num = |i: usize, d: f64| w.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(d);
		match w.first().copied() {
			Some("shot") => shot(out, w.get(1).copied().unwrap_or("x")),
			Some("wait") => std::thread::sleep(Duration::from_millis(num(1, 500.0) as u64)),
			Some("press") => {
				// Several buttons at once: options+circle.
				let Some(b) = w.get(1).and_then(|n| n.split('+').map(button).try_fold(0, |all, b| b.map(|b| all | b))) else {
					let _ = writeln!(out, "unknown button in: {line}");
					continue;
				};
				let hold = num(2, 120.0) as u64;
				let mut state = PadState { buttons: b, ..PadState::default() };
				if b & buttons::L2 != 0 {
					state.l2 = 255;
				}
				if b & buttons::R2 != 0 {
					state.r2 = 255;
				}
				let t = Instant::now();
				let r = pad.set_state(&state);
				let took = t.elapsed();
				std::thread::sleep(Duration::from_millis(hold));
				let r2 = pad.neutral();
				let _ = writeln!(out, "press {} {hold} ms: {r:?} ({:.0} us), release {r2:?}", w[1], took.as_secs_f64() * 1e6);
			}
			Some("stick") => {
				let (lx, ly, hold) = (num(1, 0.0), num(2, 0.0), num(3, 300.0) as u64);
				let state = PadState { lx: (lx * 32767.0) as i16, ly: (ly * 32767.0) as i16, ..PadState::default() };
				let r = pad.set_state(&state);
				std::thread::sleep(Duration::from_millis(hold));
				let _ = writeln!(out, "stick {lx} {ly} {hold} ms: {r:?}, release {:?}", pad.neutral());
			}
			Some("keys") => {
				if keyboard.is_none() {
					match VirtualKeyboard::open(PadUser::Foreground) {
						Ok(k) => {
							k.wait_settled();
							let _ = writeln!(out, "keyboard open: handle {:#x}", k.handle());
							keyboard = Some(k);
						}
						Err(e) => {
							let _ = writeln!(out, "keyboard open: {e}");
						}
					}
				}
				if let Some(k) = keyboard.as_mut() {
					let usage = num(1, 0x4f as f64) as u16;
					let hold = num(2, 80.0) as u64;
					let r = k.set_keys(&[usage], 0);
					std::thread::sleep(Duration::from_millis(hold));
					let _ = writeln!(out, "key {usage:#x} {hold} ms: {r:?}, release {:?}", k.release_all());
				}
			}
			Some("output") => {
				let _ = writeln!(out, "output: {:?}", pad.read_output_now().map(|o| (o.motor_large, o.motor_small, o.lightbar)));
			}
			_ => {}
		}
		save(out);
	}
	let _ = writeln!(out, "pad close: {:?}", pad.close());
	if let Some(k) = keyboard {
		let _ = writeln!(out, "keyboard close: {:?}", k.close());
	}
	Ok(())
}

#[no_mangle]
pub extern "C" fn pulsar_main(summary: *mut c_char, cap: usize) -> i32 {
	let mut out = String::from("ps5-input console test\n");
	if let Err(e) = run(&mut out) {
		let _ = writeln!(out, "FAIL: {e}");
	}
	let _ = writeln!(out, "done");
	save(&out);
	let msg = b"Pulsar input test: done\0";
	if !summary.is_null() && cap >= msg.len() {
		// SAFETY: the caller's buffer holds `cap` bytes.
		unsafe { std::ptr::copy_nonoverlapping(msg.as_ptr(), summary as *mut u8, msg.len()) };
	}
	0
}
