//! Avcap2 latency lab (see Cargo.toml). Every step flushes its lines to the log first, so a
//! hang or crash leaves the steps before it on disk.

#![allow(dead_code)]

use std::ffi::{c_char, c_int, c_void, CStr};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

#[repr(C)]
struct PsCapture {
	_p: [u8; 0],
}

extern "C" {
	fn ps_diag_open(path: *const c_char, header: *const c_char);
	fn ps_capture_set_experimental(switches: *const c_int, marker: *const c_char);
	fn ps_capture_set_ticks_per_ms(t: f64);
	fn ps_capture_set_video_mode(resolution: u32, timing: u32) -> c_int;
	fn ps_capture_set_codec(codec: u32) -> c_int;
	fn ps_capture_set_ten_bit(ten: u32);
	fn ps_capture_set_opening_bitrate(average: u32, peak: u32);
	fn ps_capture_override_config(field: usize, value: u32);
	fn ps_capture_open_or_fall_back(out: *mut *mut PsCapture) -> c_int;
	fn ps_capture_last_failure(step: *mut *const c_char) -> c_int;
	fn ps_capture_headers(s: *mut PsCapture, dst: *mut c_void, cap: usize) -> c_int;
	fn ps_capture_read(s: *mut PsCapture, dst: *mut c_void, cap: usize, desc: *mut u8) -> c_int;
	fn ps_capture_read2(s: *mut PsCapture, dst: *mut c_void, cap: usize, desc: *mut u8) -> c_int;
	fn pulsar_capture_read_blocking(s: *mut PsCapture, dst: *mut c_void, cap: usize, desc: *mut u8) -> c_int;
	fn ps_capture_request_keyframe(s: *mut PsCapture) -> c_int;
	fn ps_capture_invalidate_frame(s: *mut PsCapture, frame: u32) -> c_int;
	fn ps_capture_set_bitrate(s: *mut PsCapture, average: u32, peak: u32) -> c_int;
	fn ps_capture_close(s: *mut PsCapture) -> c_int;
	fn pulsar_capture_force_variant(variant: c_int);
	fn pulsar_capture_hook_move_188(on: c_int);
	fn ps_capture_open(out: *mut *mut PsCapture) -> c_int;
	fn ps_capture_slot_set_video_mode(slot: c_int, resolution: u32, timing: u32) -> c_int;
	fn ps_capture_slot_set_codec(slot: c_int, codec: u32) -> c_int;
	fn ps_capture_slot_set_ten_bit(slot: c_int, ten: u32);
	fn ps_capture_slot_set_opening_bitrate(slot: c_int, average: u32, peak: u32);
	fn ps_capture_slot_open(slot: c_int, out: *mut *mut PsCapture) -> c_int;
	fn sceKernelGetTscFrequency() -> u64;
	fn pulsar_notify(msg: *const c_char);
}

const DIR: &str = "/data/pulsar-ps5";

fn log(text: &str) {
	let _ = std::fs::create_dir_all(DIR);
	let _ = std::fs::write(format!("{DIR}/latency.log"), text);
}

fn notify(msg: &str) {
	let c = std::ffi::CString::new(msg).unwrap_or_default();
	// SAFETY: NUL-terminated; the C side copies it.
	unsafe { pulsar_notify(c.as_ptr()) };
}

fn tsc() -> u64 {
	// SAFETY: rdtsc has no preconditions on x86_64.
	unsafe { core::arch::x86_64::_rdtsc() }
}

fn u64_at(d: &[u8], off: usize) -> u64 {
	u64::from_le_bytes(d[off..off + 8].try_into().unwrap())
}

fn pct(v: &mut [f64], p: f64) -> f64 {
	if v.is_empty() {
		return f64::NAN;
	}
	v.sort_by(|a, b| a.partial_cmp(b).unwrap());
	v[((v.len() - 1) as f64 * p).round() as usize]
}

struct Open {
	s: *mut PsCapture,
	codec: u32,
}

/// Opens a session; `None` (with the failure in `out`) when the console refuses.
unsafe fn open(out: &mut String, codec: u32, res: u32, timing: u32, avg: u32, peak: u32) -> Option<Open> {
	ps_capture_set_video_mode(res, timing);
	ps_capture_set_codec(codec);
	ps_capture_set_ten_bit(0);
	ps_capture_set_opening_bitrate(avg, peak);
	let mut s: *mut PsCapture = std::ptr::null_mut();
	let t = Instant::now();
	let rc = ps_capture_open_or_fall_back(&mut s);
	if rc != 0 || s.is_null() {
		let mut step: *const c_char = std::ptr::null();
		let raw = ps_capture_last_failure(&mut step);
		let step = if step.is_null() { "?".into() } else { CStr::from_ptr(step).to_string_lossy().into_owned() };
		let _ = writeln!(out, "FAIL open rc={rc} step={step} raw={raw:#x}");
		log(out);
		return None;
	}
	let _ = writeln!(out, "open {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
	Some(Open { s, codec })
}

/// One non-blocking read; the descriptor view starts at ReadVideo's layout for both codecs.
unsafe fn read_nb<'a>(o: &Open, buf: &mut [u8], d70: &'a mut [u8; 0x70], d88: &'a mut [u8; 0x88]) -> (c_int, &'a [u8]) {
	if o.codec == 1 {
		(ps_capture_read2(o.s, buf.as_mut_ptr().cast(), buf.len(), d88.as_mut_ptr()), &d88[0x10..])
	} else {
		(ps_capture_read(o.s, buf.as_mut_ptr().cast(), buf.len(), d70.as_mut_ptr()), &d70[..])
	}
}

#[derive(Clone, Copy, PartialEq)]
enum Strategy {
	/// Non-blocking read, 1 ms sleep when empty (ProsperoSunshine's capture_session.cpp).
	Poll1ms,
	/// Non-blocking read in a spin loop: the floor.
	Spin,
	/// ReadVideo with flags = 0: sleeps on the ring's event flag.
	Blocking,
	/// Sleep until 0.7 ms before the frame is due (last arrival + the frame period), then spin.
	Predict,
}

/// E1: the age of each frame when it is read (now − capture stamp), next to the service's own
/// word for it (descriptor +0x50), per read strategy, inside one H.264 1080p60 session.
unsafe fn e1_read_strategies(out: &mut String, ticks_ms: f64) {
	let _ = writeln!(out, "== E1 read strategies, H.264 1080p60");
	log(out);
	let Some(o) = open(out, 0, 4, 1, 20_000_000, 30_000_000) else { return };
	let mut buf = vec![0u8; 4 << 20];
	let (mut d70, mut d88) = ([0u8; 0x70], [0u8; 0x88]);
	let mut first = true;
	for (name, strat) in [("poll-1ms", Strategy::Poll1ms), ("spin", Strategy::Spin), ("blocking", Strategy::Blocking), ("predict", Strategy::Predict), ("poll-1ms#2", Strategy::Poll1ms)] {
		let (mut age, mut svc, mut over, mut gap) = (vec![], vec![], vec![], vec![]);
		let start = Instant::now();
		let mut last_arrival: Option<u64> = None;
		let mut spins = 0u64;
		let mut wakeups = 0u64;
		let mut err = None;
		while start.elapsed() < Duration::from_secs(3) {
			let n = match strat {
				Strategy::Blocking => {
					wakeups += 1;
					pulsar_capture_read_blocking(o.s, buf.as_mut_ptr().cast(), buf.len(), d70.as_mut_ptr())
				}
				_ => {
					if strat == Strategy::Predict {
						if let Some(last) = last_arrival {
							// Frames arrive one period apart (measured p99 jitter < 1 ms).
							let due = last + ((16.6836 - 0.7) * ticks_ms) as u64;
							let now = tsc();
							if now < due {
								std::thread::sleep(Duration::from_nanos(((due - now) as f64 / ticks_ms * 1e6) as u64));
								wakeups += 1;
							}
						}
					}
					loop {
						let (n, _) = read_nb(&o, &mut buf, &mut d70, &mut d88);
						if n != 0 {
							break n;
						}
						if start.elapsed() > Duration::from_secs(4) {
							break 0;
						}
						match strat {
							Strategy::Poll1ms => {
								std::thread::sleep(Duration::from_millis(1));
								wakeups += 1;
							}
							_ => {
								spins += 1;
								std::hint::spin_loop();
							}
						}
					}
				}
			};
			if n < 0 {
				err = Some(n);
				break;
			}
			if n == 0 {
				continue;
			}
			let now = tsc();
			let d = &d70[..];
			let stamp = u64_at(d, 0x48);
			if first {
				first = false;
				let words: Vec<String> = (0..14).map(|i| format!("{:02x}:{:016x}", i * 8, u64_at(d, i * 8))).collect();
				let _ = writeln!(out, "descriptor {}", words.join(" "));
			}
			if stamp != 0 && stamp <= now {
				let a = (now - stamp) as f64 / ticks_ms;
				age.push(a);
				// The service's word: µs in the low half (ProsperoSunshine: "the age minus 0.55–0.64 ms").
				let w = u64_at(d, 0x50);
				let s_ms = (w & 0xffff_ffff) as f64 / 1000.0;
				svc.push(s_ms);
				over.push(a - s_ms);
			}
			if let Some(l) = last_arrival {
				gap.push((now - l) as f64 / ticks_ms);
			}
			last_arrival = Some(now);
		}
		let _ = writeln!(
			out,
			"{name:11} n={:3} age p50 {:.3} p99 {:.3} max {:.3} | service word p50 {:.3} | read overhead p50 {:.3} p99 {:.3} | arrival gap p50 {:.3} p99 {:.3} | wakeups/frame {:.1} spins/frame {:.0} err {err:?}",
			age.len(),
			pct(&mut age, 0.5),
			pct(&mut age, 0.99),
			pct(&mut age, 1.0),
			pct(&mut svc, 0.5),
			pct(&mut over, 0.5),
			pct(&mut over, 0.99),
			pct(&mut gap, 0.5),
			pct(&mut gap, 0.99),
			wakeups as f64 / age.len().max(1) as f64,
			spins as f64 / age.len().max(1) as f64,
		);
		log(out);
	}
	let _ = writeln!(out, "close {:#x}", ps_capture_close(o.s));
	log(out);
}

/// E2: HEVC reference-frame invalidation. From the first IDR on, 400 frames go to `rfi-full.h265`;
/// `rfi-lossy.h265` leaves out three runs of frames: 1 frame with SetInvalidFrame called, 3 frames
/// with it, 3 frames without (the control). `rfi.csv` lists every frame.
unsafe fn e2_rfi(out: &mut String, name: &str, variant: c_int, move_188: bool) {
	let _ = writeln!(out, "== E2 HEVC RFI (SetInvalidFrame), 1080p60 16 Mbit/s, record variant {name}");
	log(out);
	pulsar_capture_force_variant(variant);
	pulsar_capture_hook_move_188(move_188 as c_int);
	// One plain open: no fallback to another variant, so the result belongs to this record.
	ps_capture_set_video_mode(4, 1);
	ps_capture_set_codec(1);
	ps_capture_set_ten_bit(0);
	ps_capture_set_opening_bitrate(16_000_000, 24_000_000);
	let mut s: *mut PsCapture = std::ptr::null_mut();
	let rc = ps_capture_open(&mut s);
	pulsar_capture_hook_move_188(0);
	if rc != 0 || s.is_null() {
		let mut step: *const c_char = std::ptr::null();
		let raw = ps_capture_last_failure(&mut step);
		let step = if step.is_null() { "?".into() } else { CStr::from_ptr(step).to_string_lossy().into_owned() };
		let _ = writeln!(out, "FAIL open rc={rc} step={step} raw={raw:#x}");
		log(out);
		return;
	}
	let o = Open { s, codec: 1 };
	let mut buf = vec![0u8; 4 << 20];
	let (mut d70, mut d88) = ([0u8; 0x70], [0u8; 0x88]);
	let hl = ps_capture_headers(o.s, buf.as_mut_ptr().cast(), buf.len());
	let headers = if hl > 0 { buf[..hl as usize].to_vec() } else { vec![] };
	let _ = writeln!(out, "headers {hl} B, request_keyframe rc={:#x}", ps_capture_request_keyframe(o.s));
	let (mut full, mut lossy) = (headers.clone(), headers);
	let mut csv = String::from("idx,counter,bytes,type,lost,call\n");
	// (first lost index, how many, tell the encoder)
	let losses = [(100usize, 1usize, true), (200, 3, true), (300, 3, false)];
	let mut idx = 0usize; // frames since the IDR; 0 = not started
	let mut started = false;
	let start = Instant::now();
	let mut first_lost_counter = 0u32;
	while idx < 400 && start.elapsed() < Duration::from_secs(12) {
		let (n, d) = read_nb(&o, &mut buf, &mut d70, &mut d88);
		if n < 0 {
			let _ = writeln!(out, "read err {n:#x} at idx {idx}");
			break;
		}
		if n == 0 {
			std::thread::sleep(Duration::from_micros(300));
			continue;
		}
		let n = n as usize;
		let typ = (u64_at(d, 0x18) >> 32) as u32;
		let counter = u64_at(d, 0x20) as u32;
		if !started {
			if typ != 1 {
				continue;
			}
			started = true;
		}
		full.extend_from_slice(&buf[..n]);
		let mut lost = false;
		let mut call = String::new();
		for &(at, count, tell) in &losses {
			if idx >= at && idx < at + count {
				lost = true;
				if idx == at {
					first_lost_counter = counter;
				}
				// Right after the last lost frame was read, as a client's report would arrive.
				if tell && idx == at + count - 1 {
					let rc = ps_capture_invalidate_frame(o.s, first_lost_counter);
					call = format!("SetInvalidFrame({first_lost_counter})={rc:#x}");
					let _ = writeln!(out, "idx {idx}: {call}");
				}
			}
		}
		if !lost {
			lossy.extend_from_slice(&buf[..n]);
		}
		let _ = writeln!(csv, "{idx},{counter},{n},{typ},{},{call}", lost as u8);
		idx += 1;
	}
	let _ = writeln!(out, "frames {idx}, close {:#x}", ps_capture_close(o.s));
	let _ = std::fs::write(format!("{DIR}/rfi-{name}-full.h265"), &full);
	let _ = std::fs::write(format!("{DIR}/rfi-{name}-lossy.h265"), &lossy);
	let _ = std::fs::write(format!("{DIR}/rfi-{name}.csv"), csv);
	let _ = writeln!(out, "wrote rfi-{name}-full.h265 {} B, lossy {} B", full.len(), lossy.len());
	log(out);
}

/// E3: raising the bitrate above the opening rate at run time (ProsperoSunshine on 13.00: the
/// next read fails with 0x80c78000). Last experiment per codec: the channel may die.
unsafe fn e3_bitrate_up(out: &mut String, codec: u32) {
	let _ = writeln!(out, "== E3 bitrate above the opening rate, codec={codec} (open 10/15 Mbit/s -> set 20/30)");
	log(out);
	let Some(o) = open(out, codec, 4, 1, 10_000_000, 15_000_000) else { return };
	let mut buf = vec![0u8; 4 << 20];
	let (mut d70, mut d88) = ([0u8; 0x70], [0u8; 0x88]);
	let start = Instant::now();
	let (mut before, mut after) = (0u32, 0u32);
	let mut set = false;
	let mut err = None;
	while start.elapsed() < Duration::from_millis(3000) {
		if !set && start.elapsed() >= Duration::from_millis(1000) {
			set = true;
			let _ = writeln!(out, "set_bitrate(20M,30M) rc={:#x}", ps_capture_set_bitrate(o.s, 20_000_000, 30_000_000));
			log(out);
		}
		let (n, _) = read_nb(&o, &mut buf, &mut d70, &mut d88);
		if n < 0 {
			err = Some(n);
			break;
		}
		if n == 0 {
			std::thread::sleep(Duration::from_micros(500));
			continue;
		}
		if set {
			after += 1;
		} else {
			before += 1;
		}
	}
	let _ = writeln!(out, "frames before {before}, after {after}, read err {:x?}, close {:#x}", err, ps_capture_close(o.s));
	log(out);
}

/// E6: where the run-time bitrate limit sits. Opened at 20/30 Mbit/s (average/peak), then one
/// SetVideoBitrate per second; the first step after which reads fail is the limit.
unsafe fn e6_bitrate_steps(out: &mut String) {
	let _ = writeln!(out, "== E6 bitrate steps, H.264 1080p60 opened at 20/30 Mbit/s");
	log(out);
	let Some(o) = open(out, 0, 4, 1, 20_000_000, 30_000_000) else { return };
	let mut buf = vec![0u8; 4 << 20];
	let (mut d70, mut d88) = ([0u8; 0x70], [0u8; 0x88]);
	let steps: [(u32, u32); 5] = [(5, 7), (20, 30), (25, 30), (30, 30), (30, 45)];
	let mut frames = 0u32;
	'outer: for (i, &(avg, peak)) in steps.iter().enumerate() {
		let rc = ps_capture_set_bitrate(o.s, avg * 1_000_000, peak * 1_000_000 + if peak == 7 { 500_000 } else { 0 });
		let t = Instant::now();
		let mut got = 0u32;
		while t.elapsed() < Duration::from_millis(1000) {
			let (n, _) = read_nb(&o, &mut buf, &mut d70, &mut d88);
			if n < 0 {
				let _ = writeln!(out, "step {i} set({avg},{peak}) rc={rc:#x}: read err {n:#x} after {got} frames -> channel dead");
				break 'outer;
			}
			if n == 0 {
				std::thread::sleep(Duration::from_micros(500));
				continue;
			}
			got += 1;
		}
		frames += got;
		let _ = writeln!(out, "step {i} set({avg},{peak}) rc={rc:#x}: {got} frames ok");
		log(out);
	}
	let _ = writeln!(out, "frames {frames}, close {:#x}", ps_capture_close(o.s));
	log(out);
}

/// E7: the `full` HEVC record (multi-reference, RFI) per mode: does it open, how old is a frame
/// when it is ready, and the stream's first second for an SPS check (`full-<name>.h265`).
unsafe fn e7_full_mode(out: &mut String, name: &str, res: u32, avg: u32, peak: u32, ticks_ms: f64) {
	let _ = writeln!(out, "== E7 HEVC `full` record, {name}, {} Mbit/s", avg / 1_000_000);
	log(out);
	pulsar_capture_force_variant(2);
	ps_capture_set_video_mode(res, 1);
	ps_capture_set_codec(1);
	ps_capture_set_ten_bit(0);
	ps_capture_set_opening_bitrate(avg, peak);
	let mut s: *mut PsCapture = std::ptr::null_mut();
	let t = Instant::now();
	let rc = ps_capture_open(&mut s);
	if rc != 0 || s.is_null() {
		let mut step: *const c_char = std::ptr::null();
		let raw = ps_capture_last_failure(&mut step);
		let step = if step.is_null() { "?".into() } else { CStr::from_ptr(step).to_string_lossy().into_owned() };
		let _ = writeln!(out, "FAIL open rc={rc} step={step} raw={raw:#x}");
		log(out);
		return;
	}
	let _ = writeln!(out, "open {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
	let o = Open { s, codec: 1 };
	let mut buf = vec![0u8; 8 << 20];
	let (mut d70, mut d88) = ([0u8; 0x70], [0u8; 0x88]);
	let hl = ps_capture_headers(o.s, buf.as_mut_ptr().cast(), buf.len());
	let mut dump = if hl > 0 { buf[..hl as usize].to_vec() } else { vec![] };
	let _ = ps_capture_request_keyframe(o.s);
	let (mut age, mut svc) = (vec![], vec![]);
	let mut started = false;
	let mut frames = 0u32;
	let mut err = None;
	let start = Instant::now();
	while start.elapsed() < Duration::from_secs(3) {
		let (n, d) = read_nb(&o, &mut buf, &mut d70, &mut d88);
		if n < 0 {
			err = Some(n);
			break;
		}
		if n == 0 {
			std::hint::spin_loop();
			continue;
		}
		let now = tsc();
		frames += 1;
		let stamp = u64_at(d, 0x48);
		if stamp != 0 && stamp <= now {
			age.push((now - stamp) as f64 / ticks_ms);
			svc.push((u64_at(d, 0x50) & 0xffff_ffff) as f64 / 1000.0);
		}
		started |= (u64_at(d, 0x18) >> 32) == 1;
		if started && dump.len() < (6 << 20) {
			dump.extend_from_slice(&buf[..n as usize]);
		}
	}
	let _ = writeln!(
		out,
		"frames {frames} = {:.2} fps, age p50 {:.3} p99 {:.3} max {:.3}, service word p50 {:.3}, err {:x?}, close {:#x}",
		frames as f64 / 3.0,
		pct(&mut age, 0.5),
		pct(&mut age, 0.99),
		pct(&mut age, 1.0),
		pct(&mut svc, 0.5),
		err,
		ps_capture_close(o.s)
	);
	let _ = std::fs::write(format!("{DIR}/full-{name}.h265"), &dump);
	log(out);
}

/// E8: the encoder's total throughput, with two channels open at once (slot 0 + slot 1, the way
/// ProsperoSunshine serves a second device). Two 1080p60 channels are the pixel rate of one
/// 1080p120 stream. Per channel: frames per second, frame-counter gaps, age of a frame when read.
unsafe fn e8_dual(out: &mut String, name: &str, res0: u32, codec0: u32, avg0: u32, codec1: u32, ticks_ms: f64) {
	let _ = writeln!(out, "== E8 two channels at once: {name}");
	log(out);
	pulsar_capture_force_variant(2);
	ps_capture_slot_set_video_mode(0, res0, 1);
	ps_capture_slot_set_codec(0, codec0);
	ps_capture_slot_set_ten_bit(0, 0);
	ps_capture_slot_set_opening_bitrate(0, avg0, avg0 / 2 * 3);
	let mut s0: *mut PsCapture = std::ptr::null_mut();
	let rc0 = ps_capture_slot_open(0, &mut s0);
	if rc0 != 0 || s0.is_null() {
		let _ = writeln!(out, "FAIL slot 0 open rc={rc0}");
		log(out);
		return;
	}
	ps_capture_slot_set_video_mode(1, 4, 1);
	ps_capture_slot_set_codec(1, codec1);
	ps_capture_slot_set_ten_bit(1, 0);
	ps_capture_slot_set_opening_bitrate(1, 20_000_000, 30_000_000);
	let mut s1: *mut PsCapture = std::ptr::null_mut();
	let rc1 = ps_capture_slot_open(1, &mut s1);
	if rc1 != 0 || s1.is_null() {
		let _ = writeln!(out, "FAIL slot 1 open rc={rc1}, slot 0 close {:#x}", ps_capture_close(s0));
		log(out);
		return;
	}
	let opens = [Open { s: s0, codec: codec0 }, Open { s: s1, codec: codec1 }];
	let mut bufs = [vec![0u8; 8 << 20], vec![0u8; 4 << 20]];
	let (mut d70, mut d88) = ([0u8; 0x70], [0u8; 0x88]);
	let mut age = [vec![], vec![]];
	let mut frames = [0u32; 2];
	let mut gaps = [0u32; 2];
	let mut last = [0u64; 2];
	let mut bytes = [0u64; 2];
	let mut err = [None, None];
	let start = Instant::now();
	while start.elapsed() < Duration::from_secs(4) {
		for i in 0..2 {
			if err[i].is_some() {
				continue;
			}
			let (n, d) = read_nb(&opens[i], &mut bufs[i], &mut d70, &mut d88);
			if n < 0 {
				err[i] = Some(n);
				continue;
			}
			if n == 0 {
				continue;
			}
			let now = tsc();
			frames[i] += 1;
			bytes[i] += n as u64;
			let stamp = u64_at(d, 0x48);
			if stamp != 0 && stamp <= now {
				age[i].push((now - stamp) as f64 / ticks_ms);
			}
			let counter = u64_at(d, 0x20);
			if last[i] != 0 && counter > last[i] + 1 {
				gaps[i] += (counter - last[i] - 1) as u32;
			}
			last[i] = counter;
		}
		std::hint::spin_loop();
	}
	let t = start.elapsed().as_secs_f64();
	for i in 0..2 {
		let _ = writeln!(
			out,
			"slot {i}: {} frames = {:.2} fps, counter gaps {}, age p50 {:.3} p99 {:.3} max {:.3} ms, {:.1} Mbit/s, err {:x?}",
			frames[i],
			frames[i] as f64 / t,
			gaps[i],
			pct(&mut age[i], 0.5),
			pct(&mut age[i], 0.99),
			pct(&mut age[i], 1.0),
			bytes[i] as f64 * 8.0 / t / 1e6,
			err[i]
		);
	}
	let _ = writeln!(out, "close slot 1 {:#x}, slot 0 {:#x}", ps_capture_close(s1), ps_capture_close(s0));
	log(out);
}

/// E4: timing 2 ("take the output's rate") at a 60 Hz output: 13.00 delivered 29.97 fps.
unsafe fn e4_timing2(out: &mut String, ticks_ms: f64) {
	let _ = writeln!(out, "== E4 timing 2 (cfg+0x1c = 2), H.264 1080p");
	log(out);
	ps_capture_override_config(0x1c, 2);
	let o = open(out, 0, 4, 1, 10_000_000, 15_000_000);
	ps_capture_override_config(0, 0);
	let Some(o) = o else { return };
	let mut buf = vec![0u8; 4 << 20];
	let (mut d70, mut d88) = ([0u8; 0x70], [0u8; 0x88]);
	let start = Instant::now();
	let mut steps = vec![];
	let mut last = 0u64;
	let mut frames = 0u32;
	while start.elapsed() < Duration::from_secs(3) {
		let (n, d) = read_nb(&o, &mut buf, &mut d70, &mut d88);
		if n < 0 {
			let _ = writeln!(out, "read err {n:#x}");
			break;
		}
		if n == 0 {
			std::thread::sleep(Duration::from_micros(500));
			continue;
		}
		frames += 1;
		let stamp = u64_at(d, 0x48);
		if last != 0 && stamp > last {
			steps.push((stamp - last) as f64 / ticks_ms);
		}
		last = stamp;
	}
	let _ = writeln!(out, "frames {frames} in 3 s = {:.2} fps, stamp step p50 {:.3} ms, close {:#x}", frames as f64 / 3.0, pct(&mut steps, 0.5), ps_capture_close(o.s));
	log(out);
}

#[no_mangle]
pub extern "C" fn pulsar_main(summary: *mut c_char, cap: usize) -> i32 {
	notify("Pulsar latency probe: starting");
	// A blocking read never returns if the channel dies: end the process rather than hang.
	std::thread::spawn(|| {
		std::thread::sleep(Duration::from_secs(90));
		let _ = std::fs::write(format!("{DIR}/latency.watchdog"), "watchdog fired after 90 s\n");
		std::process::exit(2);
	});
	let mut out = String::from("pulsar-ps5 latency probe\n");
	// SAFETY: FFI into the capture layer, one thread, sessions closed before the next opens.
	unsafe {
		ps_diag_open(c"/data/pulsar-ps5/latency-diag.log".as_ptr(), c"pulsar latency probe".as_ptr());
		let f = sceKernelGetTscFrequency();
		let ticks_ms = f as f64 / 1000.0;
		let _ = writeln!(out, "tsc {f} Hz");
		ps_capture_set_ticks_per_ms(ticks_ms);
		// HEVC + LARGE on: 13.60 opens HEVC with the `minimal` record only.
		let switches: [c_int; 5] = [1, 0, 1, 0, 0];
		ps_capture_set_experimental(switches.as_ptr(), c"/data/pulsar-ps5/exp_attempt".as_ptr());
		let _ = std::fs::remove_file("/data/pulsar-ps5/exp_attempt");
		let _ = (e1_read_strategies as unsafe fn(&mut String, f64), e4_timing2 as unsafe fn(&mut String, f64), e3_bitrate_up as unsafe fn(&mut String, u32));
		e8_dual(&mut out, "1080p60 HEVC + 1080p60 H.264", 4, 1, 20_000_000, 0, ticks_ms);
		e8_dual(&mut out, "2160p60 HEVC + 1080p60 H.264", 6, 1, 50_000_000, 0, ticks_ms);
		e8_dual(&mut out, "2160p60 HEVC + 1080p60 HEVC", 6, 1, 50_000_000, 1, ticks_ms);
	}
	let _ = writeln!(out, "done");
	log(&out);
	let msg = b"Pulsar latency probe: done\0";
	if !summary.is_null() && cap >= msg.len() {
		// SAFETY: caller's buffer holds `cap` bytes.
		unsafe { std::ptr::copy_nonoverlapping(msg.as_ptr(), summary as *mut u8, msg.len()) };
	}
	0
}
