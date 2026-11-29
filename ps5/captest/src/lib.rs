//! Smoke test of `ps5-avcap` on a console. Log: /data/pulsar-ps5/captest.log, streams next to it.
#![cfg(target_os = "freebsd")]

use std::ffi::c_char;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use ps5_avcap::{Capture, Codec, Size, VideoConfig};

const DIR: &str = "/data/pulsar-ps5";

fn save(text: &str) {
	let _ = std::fs::create_dir_all(DIR);
	let _ = std::fs::write(format!("{DIR}/captest.log"), text);
}

fn pct(v: &mut [f64], p: f64) -> f64 {
	if v.is_empty() {
		return f64::NAN;
	}
	v.sort_by(|a, b| a.partial_cmp(b).unwrap());
	v[((v.len() - 1) as f64 * p).round() as usize]
}

fn run(out: &mut String, name: &str, codec: Codec, size: Size, average: u32, with_audio: bool) {
	let _ = writeln!(out, "== {name}");
	save(out);
	let cfg = VideoConfig { codec, size, fps60: true, average_bps: average, peak_bps: average / 2 * 3, ten_bit: false };
	let t = Instant::now();
	let cap = match Capture::open(&cfg) {
		Ok(c) => c,
		Err(e) => {
			let _ = writeln!(out, "FAIL open: {e}");
			save(out);
			return;
		}
	};
	let _ = writeln!(out, "open {:.0} ms, output mode {:#x}, headers {} B", t.elapsed().as_secs_f64() * 1000.0, cap.output_mode(), cap.headers().len());
	if with_audio {
		let _ = writeln!(out, "audio: {:?}", cap.start_audio(128_000));
	}
	let mut buf = Vec::new();
	let mut abuf = Vec::new();
	let mut dump = Vec::new();
	let (mut frames, mut keys, mut bytes, mut gaps, mut apkts, mut abytes) = (0u32, 0u32, 0u64, 0u32, 0u32, 0u64);
	let (mut age, mut ready) = (vec![], vec![]);
	let mut last = 0u32;
	let start = Instant::now();
	let (mut asked_key, mut asked_rfi, mut lowered) = (false, false, false);
	let mut key_after = None;
	let mut key_at = None;
	while start.elapsed() < Duration::from_secs(5) {
		let el = start.elapsed();
		if !asked_key && el > Duration::from_millis(1500) {
			asked_key = true;
			key_at = Some(Instant::now());
			let _ = writeln!(out, "request_keyframe -> {}", cap.request_keyframe());
		}
		if !asked_rfi && el > Duration::from_millis(2500) {
			asked_rfi = true;
			let _ = writeln!(out, "invalidate_from({}) -> {}", last.saturating_sub(1), cap.invalidate_from(last.saturating_sub(1)));
		}
		if !lowered && el > Duration::from_millis(3500) {
			lowered = true;
			let _ = writeln!(out, "set_bitrate(half) -> {}, set_bitrate(above peak, clamped) -> {}", cap.set_bitrate(average / 2), cap.set_bitrate(average * 4));
		}
		match cap.read(&mut buf, Duration::from_millis(100)) {
			Ok(Some(f)) => {
				frames += 1;
				bytes += buf.len() as u64;
				age.push(f.age().as_secs_f64() * 1000.0);
				ready.push(f.ready_age_us as f64 / 1000.0);
				if last != 0 && f.counter > last + 1 {
					gaps += f.counter - last - 1;
				}
				last = f.counter;
				if f.keyframe {
					keys += 1;
					if let (Some(at), None) = (key_at, key_after) {
						key_after = Some(at.elapsed().as_secs_f64() * 1000.0);
					}
				}
				if dump.len() < (12 << 20) {
					if dump.is_empty() && !f.keyframe {
						dump.extend_from_slice(cap.headers());
					}
					dump.extend_from_slice(&buf);
				}
			}
			Ok(None) => {}
			Err(e) => {
				let _ = writeln!(out, "read error: {e}");
				break;
			}
		}
		if with_audio {
			while let Ok(true) = cap.read_audio(&mut abuf, Duration::ZERO) {
				apkts += 1;
				abytes += abuf.len() as u64;
			}
		}
	}
	let secs = start.elapsed().as_secs_f64();
	let _ = writeln!(
		out,
		"frames {frames} = {:.2} fps, keyframes {keys} (after request: {key_after:.1?} ms), counter gaps {gaps}, {:.1} Mbit/s, age at read p50 {:.2} p99 {:.2} max {:.2} ms, ready p50 {:.2} ms",
		frames as f64 / secs,
		bytes as f64 * 8.0 / secs / 1e6,
		pct(&mut age, 0.5),
		pct(&mut age, 0.99),
		pct(&mut age, 1.0),
		pct(&mut ready, 0.5),
	);
	if with_audio {
		let _ = writeln!(out, "audio packets {apkts} = {:.1}/s, {:.1} kbit/s", apkts as f64 / secs, abytes as f64 * 8.0 / secs / 1000.0);
	}
	let t = Instant::now();
	drop(cap);
	let _ = writeln!(out, "close {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
	let ext = if codec == Codec::Hevc { "h265" } else { "h264" };
	let _ = std::fs::write(format!("{DIR}/captest-{name}.{ext}"), &dump);
	save(out);
}

/// With a game in front: the frame's age per open (an unaligned first open may carry one refresh more than the
/// aligned ones after it), counter gaps, and how late this payload's threads wake (starvation by the game).
fn game(out: &mut String) {
	use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
	use std::sync::Arc;
	let stop = Arc::new(AtomicBool::new(false));
	let worst = Arc::new(AtomicU64::new(0));
	let late_1ms = Arc::new(AtomicU64::new(0));
	let wakes = Arc::new(AtomicU64::new(0));
	let (s2, w2, l2, k2) = (stop.clone(), worst.clone(), late_1ms.clone(), wakes.clone());
	let monitor = std::thread::spawn(move || {
		while !s2.load(Ordering::Relaxed) {
			let t = Instant::now();
			std::thread::sleep(Duration::from_millis(1));
			let over = t.elapsed().as_micros() as u64 - 1000;
			k2.fetch_add(1, Ordering::Relaxed);
			if over > 1000 {
				l2.fetch_add(1, Ordering::Relaxed);
			}
			w2.fetch_max(over, Ordering::Relaxed);
		}
	});
	let sessions = [
		("hevc-1080p-1", Codec::Hevc, Size::P1080, 20_000_000u32),
		("hevc-1080p-2", Codec::Hevc, Size::P1080, 20_000_000),
		("h264-1080p-1", Codec::H264, Size::P1080, 20_000_000),
		("h264-1080p-2", Codec::H264, Size::P1080, 20_000_000),
		("hevc-1080p-3", Codec::Hevc, Size::P1080, 20_000_000),
		("h264-720p", Codec::H264, Size::P720, 10_000_000),
		("hevc-2160p", Codec::Hevc, Size::P2160, 50_000_000),
	];
	for (name, codec, size, average) in sessions {
		let _ = writeln!(out, "== game: {name}");
		save(out);
		let cfg = VideoConfig { codec, size, fps60: true, average_bps: average, peak_bps: average / 2 * 3, ten_bit: false };
		let t = Instant::now();
		let cap = match Capture::open(&cfg) {
			Ok(c) => c,
			Err(e) => {
				let _ = writeln!(out, "FAIL open: {e}");
				save(out);
				continue;
			}
		};
		let _ = writeln!(out, "open {:.0} ms, output mode {:#x}, {:?}", t.elapsed().as_secs_f64() * 1000.0, cap.output_mode(), cap.report());
		let mut buf = Vec::new();
		let (mut frames, mut bytes, mut gaps, mut keys) = (0u32, 0u64, 0u32, 0u32);
		let (mut age, mut ready, mut step) = (vec![], vec![], vec![]);
		let (mut last, mut last_tsc) = (0u32, 0u64);
		let mut max_frame = 0usize;
		let start = Instant::now();
		let mut err = None;
		while start.elapsed() < Duration::from_secs(3) {
			match cap.read(&mut buf, Duration::from_millis(100)) {
				Ok(Some(f)) => {
					frames += 1;
					bytes += buf.len() as u64;
					max_frame = max_frame.max(buf.len());
					keys += f.keyframe as u32;
					age.push(f.age().as_secs_f64() * 1000.0);
					ready.push(f.ready_age_us as f64 / 1000.0);
					if last != 0 && f.counter > last + 1 {
						gaps += f.counter - last - 1;
					}
					if last_tsc != 0 && f.capture_tsc > last_tsc {
						step.push((f.capture_tsc - last_tsc) as f64 * 1000.0 / ps5_avcap::tsc_hz() as f64);
					}
					last = f.counter;
					last_tsc = f.capture_tsc;
				}
				Ok(None) => {}
				Err(e) => {
					err = Some(e.to_string());
					break;
				}
			}
		}
		let secs = start.elapsed().as_secs_f64();
		let _ = writeln!(
			out,
			"frames {frames} = {:.2} fps, keyframes {keys}, counter gaps {gaps}, {:.1} Mbit/s, largest frame {} kB, stamp step p50 {:.3} max {:.3} ms",
			frames as f64 / secs,
			bytes as f64 * 8.0 / secs / 1e6,
			max_frame / 1000,
			pct(&mut step, 0.5),
			pct(&mut step, 1.0),
		);
		let _ = writeln!(
			out,
			"ready age p50 {:.2} p99 {:.2} max {:.2} ms | age at read p50 {:.2} p99 {:.2} max {:.2} ms | err {err:?}",
			pct(&mut ready, 0.5),
			pct(&mut ready, 0.99),
			pct(&mut ready, 1.0),
			pct(&mut age, 0.5),
			pct(&mut age, 0.99),
			pct(&mut age, 1.0),
		);
		drop(cap);
		let _ = writeln!(
			out,
			"sleep(1 ms) monitor so far: {} wakes, {} more than 1 ms late, worst {:.2} ms late",
			wakes.load(Ordering::Relaxed),
			late_1ms.load(Ordering::Relaxed),
			worst.load(Ordering::Relaxed) as f64 / 1000.0
		);
		save(out);
	}
	stop.store(true, Ordering::Relaxed);
	let _ = monitor.join();
}

/// Where Start returns against the output's vsync decides the session's latency step. Opens 40 short sessions,
/// each with Start delayed a little more, and logs: the phase of Start's return against the frames' stamp grid
/// (in ms, within one 16.68 ms frame period) and the age at which frames became ready.
fn phase(out: &mut String) {
	let hz = {
		let _ = ps5_avcap::supported();
		0u64
	};
	let _ = hz;
	let _ = writeln!(out, "== phase scan (H.264 1080p60, alignment off): i, delay ms, phase ms, ready p50 ms, output mode");
	save(out);
	const PERIOD_MS: f64 = 16.683585;
	let mut shot: Vec<u8> = Vec::new();
	for i in 0..64u32 {
		// 64 delays spread over two frame periods, in a shuffled order.
		let slot = (i * 27) % 64;
		let delay_us = (slot as f64 * 2.0 * PERIOD_MS * 1000.0 / 64.0) as u32;
		ps5_avcap::set_start_research(delay_us, false);
		let cfg = VideoConfig { codec: Codec::H264, size: Size::P1080, fps60: true, average_bps: 10_000_000, peak_bps: 15_000_000, ten_bit: false };
		let cap = match Capture::open(&cfg) {
			Ok(c) => c,
			Err(e) => {
				let _ = writeln!(out, "{i} FAIL open: {e}");
				save(out);
				std::thread::sleep(Duration::from_millis(300));
				continue;
			}
		};
		let ticks_ms = ps5_avcap::tsc_hz() as f64 / 1000.0;
		let mut buf = Vec::new();
		let mut ready = vec![];
		let mut stamp = 0u64;
		let start = Instant::now();
		while ready.len() < 20 && start.elapsed() < Duration::from_millis(1500) {
			if let Ok(Some(f)) = cap.read(&mut buf, Duration::from_millis(100)) {
				ready.push(f.ready_age_us as f64 / 1000.0);
				stamp = f.capture_tsc;
				if f.keyframe && i == 63 {
					shot = buf.clone();
				}
			}
		}
		// Start's return against the grid of this session's stamps: 0 = on a captured frame's vsync.
		let period = PERIOD_MS * ticks_ms;
		let before = (stamp as f64 - cap.start_tsc() as f64) % period;
		let phase_ms = (period - before) % period / ticks_ms;
		let _ = writeln!(out, "{i:2} {:6.2} {phase_ms:6.2} {:6.2} {:#x} start={} stamp={}", delay_us as f64 / 1000.0, pct(&mut ready, 0.5), cap.output_mode(), cap.start_tsc(), stamp);
		drop(cap);
		save(out);
	}
	ps5_avcap::set_start_research(0, true);
	let _ = std::fs::write(format!("{DIR}/shot.h264"), &shot);
}

fn log_line(line: &str) {
	use std::io::Write;
	if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{DIR}/captest-avcap.log")) {
		let _ = writeln!(f, "{line}");
	}
}

#[no_mangle]
pub extern "C" fn pulsar_main(summary: *mut c_char, cap: usize) -> i32 {
	let _ = std::fs::remove_file(format!("{DIR}/captest-avcap.log"));
	ps5_avcap::set_logger(log_line);
	let mut out = format!("ps5-avcap smoke test, firmware {:#x}, supported {}\n", ps5_avcap::firmware(), ps5_avcap::supported());
	let mode = std::fs::read_to_string(format!("{DIR}/captest.mode")).unwrap_or_default();
	if mode.trim() == "phase" {
		phase(&mut out);
		let _ = writeln!(out, "done");
		save(&out);
		return 0;
	}
	if mode.trim() == "game" {
		game(&mut out);
		let _ = writeln!(out, "done");
		save(&out);
		return 0;
	}
	run(&mut out, "h264-1080p", Codec::H264, Size::P1080, 20_000_000, false);
	run(&mut out, "hevc-1080p", Codec::Hevc, Size::P1080, 20_000_000, true);
	run(&mut out, "hevc-2160p", Codec::Hevc, Size::P2160, 50_000_000, false);
	let _ = writeln!(out, "done");
	save(&out);
	let msg = b"Pulsar capture test: done\0";
	if !summary.is_null() && cap >= msg.len() {
		// SAFETY: the caller's buffer holds `cap` bytes.
		unsafe { std::ptr::copy_nonoverlapping(msg.as_ptr(), summary as *mut u8, msg.len()) };
	}
	0
}
