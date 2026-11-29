//! Avcap2 hardware-encoder probe (see Cargo.toml).

use std::ffi::{c_char, c_int, c_void, CStr};
use std::fmt::Write as _;
use std::io::Write as _;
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
	fn ps_capture_open_or_fall_back(out: *mut *mut PsCapture) -> c_int;
	fn ps_capture_last_failure(step: *mut *const c_char) -> c_int;
	fn ps_capture_last_open_rc() -> c_int;
	fn ps_capture_video_resolution() -> u32;
	fn ps_capture_headers(s: *mut PsCapture, dst: *mut c_void, cap: usize) -> c_int;
	fn ps_capture_read(s: *mut PsCapture, dst: *mut c_void, cap: usize, desc: *mut u8) -> c_int;
	fn ps_capture_read2(s: *mut PsCapture, dst: *mut c_void, cap: usize, desc: *mut u8) -> c_int;
	fn ps_capture_request_keyframe(s: *mut PsCapture) -> c_int;
	fn ps_capture_set_bitrate(s: *mut PsCapture, average: u32, peak: u32) -> c_int;
	fn ps_capture_audio_open(s: *mut PsCapture, encoder: u32, bitrate: u32, frame_index: u32) -> c_int;
	fn ps_capture_audio_read(s: *mut PsCapture, dst: *mut c_void, cap: usize, header: *mut u8) -> c_int;
	fn ps_capture_close(s: *mut PsCapture) -> c_int;
	fn sceKernelGetTscFrequency() -> u64;
	fn pulsar_notify(msg: *const c_char);
}

const DIR: &str = "/data/pulsar-ps5";

fn log(text: &str) {
	let _ = std::fs::create_dir_all(DIR);
	if let Ok(mut f) = std::fs::File::create(format!("{DIR}/avcap.log")) {
		let _ = f.write_all(text.as_bytes());
	}
}

fn notify(msg: &str) {
	let c = std::ffi::CString::new(msg).unwrap_or_default();
	// SAFETY: NUL-terminated string, the C side copies it.
	unsafe { pulsar_notify(c.as_ptr()) };
}

fn tsc() -> u64 {
	// SAFETY: rdtsc has no preconditions on x86_64.
	unsafe { core::arch::x86_64::_rdtsc() }
}

fn u64_at(d: &[u8], off: usize) -> u64 {
	u64::from_le_bytes(d[off..off + 8].try_into().unwrap())
}

struct Stats {
	frames: u32,
	idr: u32,
	bytes: u64,
	lat_ms: Vec<f64>,
	gap_ms: Vec<f64>,
	max_frame: usize,
	dropped_counter: u32,
}

fn pct(v: &mut [f64], p: f64) -> f64 {
	if v.is_empty() {
		return 0.0;
	}
	v.sort_by(|a, b| a.partial_cmp(b).unwrap());
	v[((v.len() - 1) as f64 * p).round() as usize]
}

/// One capture session: `secs` of frames; IDR request at 2 s, bitrate drop to half at 3 s.
fn run_video(out: &mut String, name: &str, codec: u32, res: u32, timing: u32, avg: u32, peak: u32, secs: u64, ticks_ms: f64) {
	let _ = writeln!(out, "== {name}: codec={codec} res={res} timing={timing} {} kbit/s", avg / 1000);
	log(out);
	// SAFETY: FFI into the capture layer; the session pointer is only used while open.
	unsafe {
		ps_capture_set_video_mode(res, timing);
		ps_capture_set_codec(codec);
		ps_capture_set_ten_bit(0);
		ps_capture_set_opening_bitrate(avg, peak);
		let mut s: *mut PsCapture = std::ptr::null_mut();
		let t_open = Instant::now();
		let rc = ps_capture_open_or_fall_back(&mut s);
		let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;
		if rc != 0 || s.is_null() {
			let mut step: *const c_char = std::ptr::null();
			let raw = ps_capture_last_failure(&mut step);
			let step = if step.is_null() { "?".into() } else { CStr::from_ptr(step).to_string_lossy().into_owned() };
			let _ = writeln!(out, "FAIL open rc={rc} step={step} raw={raw:#x} open_rc={:#x}", ps_capture_last_open_rc());
			log(out);
			return;
		}
		let _ = writeln!(out, "open {open_ms:.0} ms, resolution now {}", ps_capture_video_resolution());
		let mut buf = vec![0u8; 8 << 20];
		let hl = ps_capture_headers(s, buf.as_mut_ptr().cast(), buf.len());
		let mut dump = Vec::with_capacity(16 << 20);
		if hl > 0 {
			dump.extend_from_slice(&buf[..hl as usize]);
		}
		let _ = writeln!(out, "headers {hl} B");
		let mut st = Stats { frames: 0, idr: 0, bytes: 0, lat_ms: vec![], gap_ms: vec![], max_frame: 0, dropped_counter: 0 };
		let (mut desc70, mut desc88) = ([0u8; 0x70], [0u8; 0x88]);
		let start = Instant::now();
		let mut last_read: Option<Instant> = None;
		let mut last_counter = 0u64;
		let (mut kf_asked, mut kf_at, mut kf_frames) = (false, None::<Instant>, None::<(u32, f64)>);
		let mut br_done = false;
		let mut window_bytes = [0u64; 2]; // bytes in [1,3) s and [4,6) s
		let mut err = None;
		while start.elapsed() < Duration::from_secs(secs) {
			let el = start.elapsed();
			if !kf_asked && el >= Duration::from_millis(2000) {
				kf_asked = true;
				kf_at = Some(Instant::now());
				let r = ps_capture_request_keyframe(s);
				let _ = writeln!(out, "request_keyframe rc={r:#x}");
			}
			if !br_done && el >= Duration::from_millis(3000) {
				br_done = true;
				let r = ps_capture_set_bitrate(s, avg / 2, peak / 2);
				let _ = writeln!(out, "set_bitrate({}k) rc={r:#x}", avg / 2000);
			}
			// HEVC frames come only through ReadVideo2.
			let (n, d): (c_int, &[u8]) = if codec == 1 {
				(ps_capture_read2(s, buf.as_mut_ptr().cast(), buf.len(), desc88.as_mut_ptr()), &desc88[0x10..])
			} else {
				(ps_capture_read(s, buf.as_mut_ptr().cast(), buf.len(), desc70.as_mut_ptr()), &desc70[..])
			};
			if n < 0 {
				err = Some(n);
				break;
			}
			if n == 0 {
				std::thread::sleep(Duration::from_micros(500));
				continue;
			}
			let now_tsc = tsc();
			let now = Instant::now();
			let n = n as usize;
			let cap_tsc = u64_at(d, 0x48);
			if cap_tsc != 0 && cap_tsc <= now_tsc {
				st.lat_ms.push((now_tsc - cap_tsc) as f64 / ticks_ms);
			}
			if let Some(p) = last_read {
				st.gap_ms.push((now - p).as_secs_f64() * 1000.0);
			}
			last_read = Some(now);
			let counter = u64_at(d, 0x20);
			if last_counter != 0 && counter > last_counter + 1 {
				st.dropped_counter += (counter - last_counter - 1) as u32;
			}
			last_counter = counter;
			let is_idr = (u64_at(d, 0x18) >> 32) == 1;
			st.frames += 1;
			st.bytes += n as u64;
			st.max_frame = st.max_frame.max(n);
			if is_idr {
				st.idr += 1;
				if let (Some(at), None) = (kf_at, kf_frames) {
					kf_frames = Some((st.frames, at.elapsed().as_secs_f64() * 1000.0));
				}
			}
			let secs_f = el.as_secs_f64();
			if (1.0..3.0).contains(&secs_f) {
				window_bytes[0] += n as u64;
			} else if (4.0..6.0).contains(&secs_f) {
				window_bytes[1] += n as u64;
			}
			if dump.len() + n <= dump.capacity() {
				dump.extend_from_slice(&buf[..n]);
			}
		}
		let total = start.elapsed().as_secs_f64();
		let close_rc = ps_capture_close(s);
		let _ = writeln!(
			out,
			"frames {} in {total:.2}s = {:.2} fps, IDR {}, {:.1} Mbit/s avg, max frame {} B, counter gaps {}, err {:?}, close {close_rc:#x}",
			st.frames,
			st.frames as f64 / total,
			st.idr,
			st.bytes as f64 * 8.0 / total / 1e6,
			st.max_frame,
			st.dropped_counter,
			err
		);
		let _ = writeln!(
			out,
			"capture->read latency ms p50 {:.2} p95 {:.2} p99 {:.2} max {:.2} (n={})",
			pct(&mut st.lat_ms, 0.5),
			pct(&mut st.lat_ms, 0.95),
			pct(&mut st.lat_ms, 0.99),
			pct(&mut st.lat_ms, 1.0),
			st.lat_ms.len()
		);
		let _ = writeln!(out, "read gap ms p50 {:.2} p99 {:.2} max {:.2}", pct(&mut st.gap_ms, 0.5), pct(&mut st.gap_ms, 0.99), pct(&mut st.gap_ms, 1.0));
		let _ = writeln!(out, "IDR after request: {kf_frames:?} (frame#, ms)");
		let _ = writeln!(out, "rate 1-3s {:.1} Mbit/s, 4-6s {:.1} Mbit/s", window_bytes[0] as f64 * 4.0 / 1e6, window_bytes[1] as f64 * 4.0 / 1e6);
		let path = format!("{DIR}/{name}.{}", if codec == 1 { "h265" } else { "h264" });
		let _ = std::fs::write(&path, &dump);
		let _ = writeln!(out, "dump {} B -> {path}", dump.len());
		log(out);
	}
}

/// Avcap2's own audio encoder: Opus 48 kHz stereo (encoder 2), 10 ms frames.
fn run_audio(out: &mut String, secs: u64) {
	let _ = writeln!(out, "== audio: Avcap2 Opus 128k 10ms (needs a video session)");
	log(out);
	// SAFETY: as in run_video.
	unsafe {
		ps_capture_set_video_mode(4, 1);
		ps_capture_set_codec(0);
		ps_capture_set_opening_bitrate(6_000_000, 0);
		let mut s: *mut PsCapture = std::ptr::null_mut();
		if ps_capture_open_or_fall_back(&mut s) != 0 || s.is_null() {
			let _ = writeln!(out, "FAIL video open for audio");
			return;
		}
		let rc = ps_capture_audio_open(s, 2, 128_000, 1);
		let _ = writeln!(out, "audio_open rc={rc:#x}");
		let mut buf = vec![0u8; 64 << 10];
		let mut hdr = [0u8; 0x10];
		let mut vbuf = vec![0u8; 4 << 20];
		let mut vd = [0u8; 0x70];
		let (mut pkts, mut bytes, mut sizes) = (0u32, 0u64, std::collections::BTreeMap::<usize, u32>::new());
		let mut gaps = Vec::new();
		let mut last = None::<Instant>;
		let start = Instant::now();
		while rc == 0 && start.elapsed() < Duration::from_secs(secs) {
			// Keep the video channel drained so the session stays healthy.
			let _ = ps_capture_read(s, vbuf.as_mut_ptr().cast(), vbuf.len(), vd.as_mut_ptr());
			let n = ps_capture_audio_read(s, buf.as_mut_ptr().cast(), buf.len(), hdr.as_mut_ptr());
			if n < 0 {
				let _ = writeln!(out, "audio_read err {n:#x}");
				break;
			}
			if n == 0 {
				std::thread::sleep(Duration::from_micros(500));
				continue;
			}
			let now = Instant::now();
			if let Some(p) = last {
				gaps.push((now - p).as_secs_f64() * 1000.0);
			}
			last = Some(now);
			pkts += 1;
			bytes += n as u64;
			*sizes.entry(n as usize).or_default() += 1;
		}
		let t = start.elapsed().as_secs_f64();
		let _ = writeln!(
			out,
			"audio pkts {pkts} ({:.1}/s), {:.1} kbit/s, gap p50 {:.2} max {:.2} ms, hdr {:02x?}, sizes(top) {:?}",
			pkts as f64 / t,
			bytes as f64 * 8.0 / t / 1000.0,
			pct(&mut gaps, 0.5),
			pct(&mut gaps, 1.0),
			hdr,
			sizes.iter().rev().take(4).collect::<Vec<_>>()
		);
		ps_capture_close(s);
		log(out);
	}
}

#[no_mangle]
pub extern "C" fn pulsar_main(summary: *mut c_char, cap: usize) -> i32 {
	notify("Pulsar avcap probe: starting");
	let mut out = String::from("pulsar-ps5 avcap probe\n");
	// SAFETY: plain FFI calls.
	let ticks_ms = unsafe {
		ps_diag_open(c"/data/pulsar-ps5/avcap-diag.log".as_ptr(), c"pulsar avcap probe".as_ptr());
		let f = sceKernelGetTscFrequency();
		let _ = writeln!(out, "tsc {f} Hz");
		let t = f as f64 / 1000.0;
		ps_capture_set_ticks_per_ms(t);
		t
	};
	log(&out);
	// Experimental switches (app/src/psapp/experimental_list.h order): HEVC, HDR, LARGE, BITRATE, SMALL.
	// With HEVC on, open_or_fall_back tries the `minimal` then the `full` record variant instead of
	// only `standard`, which 13.60 refuses at OpenVideo (0x81950001, the record validator).
	let switches: [c_int; 5] = [1, 0, 1, 0, 0];
	// SAFETY: 5 ints, as PS_EXP_SWITCH_COUNT; the marker path is NUL-terminated.
	unsafe { ps_capture_set_experimental(switches.as_ptr(), c"/data/pulsar-ps5/exp_attempt".as_ptr()) };
	let _ = std::fs::remove_file("/data/pulsar-ps5/exp_attempt");
	if std::env::var_os("PULSAR_H264").is_some() {
		run_video(&mut out, "h264-1080p60", 0, 4, 1, 20_000_000, 30_000_000, 7, ticks_ms);
	}
	// Latency split: if capture→read follows the frame period (30 fps ≈ 2×), the stamp marks the
	// frame's start and the encoder finishes ~1 ms after the last line (scan-in encode).
	run_video(&mut out, "h264-1080p30", 0, 4, 0, 20_000_000, 30_000_000, 5, ticks_ms);
	run_video(&mut out, "h264-720p60", 0, 3, 1, 10_000_000, 15_000_000, 5, ticks_ms);
	run_video(&mut out, "hevc-1080p60", 1, 4, 1, 20_000_000, 30_000_000, 5, ticks_ms);
	if std::env::var_os("PULSAR_AUDIO").is_some() {
		run_audio(&mut out, 3);
	}
	let _ = writeln!(out, "done");
	log(&out);
	let msg = b"Pulsar avcap probe: done\0";
	if !summary.is_null() && cap >= msg.len() {
		// SAFETY: caller's buffer holds `cap` bytes.
		unsafe { std::ptr::copy_nonoverlapping(msg.as_ptr(), summary as *mut u8, msg.len()) };
	}
	0
}
