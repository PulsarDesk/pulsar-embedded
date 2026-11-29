//! When to call OpenVideo and Start. Pure code on TSC ticks, tested on any system.
//!
//! Measured on firmware 13.60 (docs/agents/latency-fps.md, "Start timing"): every session keeps one latency
//! step for its whole life, and the step follows from two moments of its open.
//!
//! * The console delivers frames on one fixed 59.94 Hz tick, the same for every session.
//! * At a **60 Hz** output a session whose Start returned less than about 4 ms before a vsync carries one
//!   refresh (16.68 ms) more than the others.
//! * At a **120 Hz** output only every second refresh is captured. Which half ("parity") a session gets is
//!   settled around the time OpenVideo returns; the half whose frames end their scan-out just before the tick
//!   is 8.34 ms fresher. On top of that, Start has to return within 4 ms after a vsync of that half, or the
//!   session carries a whole frame period more. Four steps result, 8.34 ms apart (with a game in front: 14.5,
//!   22.9, 31.2 and 39.6 ms); an untimed open lands on the best one in about one of eight tries.
//!
//! The capture therefore times both calls from what earlier frames showed, checks the step from the first
//! frames, and opens again when it is not the best one.

use crate::record::out_mode;

/// One refresh at 59.94 Hz, ms.
pub const REFRESH_60_MS: f64 = 16.683585;
/// Where Start should return after a vsync of the good half at 120 Hz, ms (window: 0 to 4).
const START_120_MS: f64 = 2.0;
/// Where OpenVideo should return after a vsync of the good half at 120 Hz, ms (band: about 5 to 14.5): the
/// first guess; a session that got the other half tries half a frame period away from where it returned.
pub const OPEN_120_MS: f64 = 10.0;
/// What Start itself takes, ms (measured 0.4, at most 2.6).
const START_COST_MS: f64 = 0.4;

/// The output's refresh period in ms, when the mode names one this module knows.
pub fn vsync_ms(mode: u32) -> Option<f64> {
	if mode & out_mode::HZ120 != 0 {
		Some(REFRESH_60_MS / 2.0)
	} else if mode & out_mode::HZ60 != 0 {
		Some(REFRESH_60_MS)
	} else {
		None
	}
}

/// Whether a session whose frames are `age_ms` old when they become readable sits on the best step.
pub fn acceptable(mode: u32, age_ms: f64) -> bool {
	match vsync_ms(mode) {
		// Readable less than two refreshes after the vsync: 14.5 ms at 1080p, 12.8 at 720p; the next step
		// is one refresh more.
		Some(v) if mode & out_mode::HZ120 != 0 => age_ms < 2.0 * v,
		// Best is 17.5 (home screen) or 23.6 (game); the late step is 16.68 more.
		Some(v) => age_ms < v + 12.0,
		None => true,
	}
}

/// What the frames read so far say about the output's timing.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
	mode: u32,
	/// First and latest stamp of the current run, and the refreshes between them.
	first: u64,
	last: u64,
	vsyncs: u64,
	/// 120 Hz: a vsync of the good half (the refreshes whose frames are readable less than two refreshes
	/// later); 60 Hz: the latest stamp. 0: none.
	good: u64,
	/// The lowest age seen in the current run, ticks: single frames come later than the session's step (a
	/// game that misses a refresh), and only frames near the lowest say where the step is.
	min_age: u64,
}

impl Timing {
	/// Nothing known yet.
	pub const NEW: Timing = Timing { mode: 0, first: 0, last: 0, vsyncs: 0, good: 0, min_age: 0 };

	/// A frame read from a session opened at output `mode`: its capture stamp and its age when readable.
	pub fn feed(&mut self, stamp: u64, ready_age_ticks: u64, mode: u32, ticks_ms: f64) {
		let Some(v) = vsync_ms(mode) else { return };
		if stamp == 0 {
			return;
		}
		let nominal = v * ticks_ms;
		if self.mode != mode || self.first == 0 {
			*self = Timing { mode, first: stamp, last: stamp, vsyncs: 0, good: 0, min_age: 0 };
		} else if stamp > self.last {
			let period = if self.vsyncs >= 120 { (self.last - self.first) as f64 / self.vsyncs as f64 } else { nominal };
			let since = (stamp - self.first) as f64;
			let n = (since / period).round();
			// Off the grid, or a pause the line cannot count across: a new run starts here.
			if (since - n * period).abs() > 0.5 * ticks_ms || (stamp - self.last) as f64 > 5000.0 * ticks_ms {
				*self = Timing { mode, first: stamp, last: stamp, vsyncs: 0, good: 0, min_age: 0 };
			} else {
				self.vsyncs = n as u64;
				self.last = stamp;
			}
		} else {
			return;
		}
		if self.min_age == 0 || ready_age_ticks < self.min_age {
			self.min_age = ready_age_ticks;
		}
		if ready_age_ticks as f64 > self.min_age as f64 + 1.5 * ticks_ms && self.good != 0 {
			return;
		}
		// Whatever step this session sits on, the delivery tick is the same for all: the good half's vsync
		// is the one between one and two refreshes before it.
		self.good = if mode & out_mode::HZ120 != 0 {
			let behind = (ready_age_ticks as f64 / nominal).floor() - 1.0;
			stamp + (behind.max(0.0) * nominal) as u64
		} else {
			stamp
		};
	}

	/// The refresh period in ticks: fitted once the run is long enough.
	fn period(&self, ticks_ms: f64) -> Option<f64> {
		let v = vsync_ms(self.mode)? * ticks_ms;
		Some(if self.vsyncs >= 120 { (self.last - self.first) as f64 / self.vsyncs as f64 } else { v })
	}

	/// Whether the grid can time an open at `now` for output `mode`: same mode, a tick seen, and recent enough
	/// that the line has not drifted (a short run only reaches 3 s; a fitted one half an hour).
	fn usable(&self, mode: u32, now: u64, ticks_ms: f64) -> bool {
		if self.mode != mode || self.good == 0 || now < self.last {
			return false;
		}
		let age_ms = (now - self.last) as f64 / ticks_ms;
		age_ms < 30.0 * 60.0 * 1000.0 && (self.vsyncs >= 120 || age_ms < 3000.0)
	}

	/// Ticks to wait before calling OpenVideo so that it returns `target_ms` after a vsync of the good half,
	/// when the call takes `cost` ticks (0: no wish, or nothing known). 120 Hz only.
	pub fn wait_before_open(&self, mode: u32, now: u64, cost: u64, target_ms: f64, ticks_ms: f64) -> u64 {
		if mode & out_mode::HZ120 == 0 || !self.usable(mode, now, ticks_ms) || cost == 0 {
			return 0;
		}
		let frame = 2.0 * self.period(ticks_ms).unwrap();
		let good = self.good as f64;
		let returns = (now + cost) as f64;
		wait_for_phase(returns - good, target_ms * ticks_ms, frame)
	}

	/// Ticks to wait before calling Start (0: now is fine, or nothing is known).
	pub fn wait_before_start(&self, mode: u32, now: u64, ticks_ms: f64) -> u64 {
		if !self.usable(mode, now, ticks_ms) {
			return 0;
		}
		let period = self.period(ticks_ms).unwrap();
		let returns = now as f64 + START_COST_MS * ticks_ms;
		if mode & out_mode::HZ120 != 0 {
			let good = self.good as f64;
			let phase = (returns - good).rem_euclid(2.0 * period);
			// Inside the window with room on both sides: go.
			if phase > 0.5 * ticks_ms && phase < 3.0 * ticks_ms {
				return 0;
			}
			return wait_for_phase(returns - good, START_120_MS * ticks_ms, 2.0 * period);
		}
		// 60 Hz: late when Start returns less than 7 ms before the next vsync or within 0.5 ms after one.
		let phase = (returns - self.last as f64).rem_euclid(period);
		let to_next = period - phase;
		if to_next >= 7.0 * ticks_ms && phase >= 0.5 * ticks_ms {
			return 0;
		}
		wait_for_phase(returns - self.last as f64, period - 10.0 * ticks_ms, period)
	}

	/// For the log: where a moment sits after the last vsync of the good half (120 Hz) or the last vsync, ms.
	pub fn phase_ms(&self, at: u64, ticks_ms: f64) -> Option<f64> {
		let period = self.period(ticks_ms)?;
		if self.good == 0 {
			return None;
		}
		let frame = if self.mode & out_mode::HZ120 != 0 { 2.0 * period } else { period };
		Some((at as f64 - self.good as f64).rem_euclid(frame) / ticks_ms)
	}
}

/// Which half of a frame period a phase lies in, for comparing two opens at 120 Hz.
pub fn other_half(phase_ms: f64) -> f64 {
	(phase_ms + REFRESH_60_MS / 2.0).rem_euclid(REFRESH_60_MS)
}

/// How long until `since` (ticks after a reference) has the phase `target` inside `period`.
fn wait_for_phase(since: f64, target: f64, period: f64) -> u64 {
	(target - since.rem_euclid(period)).rem_euclid(period) as u64
}

#[cfg(test)]
mod tests {
	use super::*;

	const TICKS_MS: f64 = 1_596_300.196;

	fn ms(v: f64) -> u64 {
		(v * TICKS_MS) as u64
	}

	#[test]
	fn steps() {
		assert!(acceptable(0x44, 14.53));
		assert!(!acceptable(0x44, 22.9));
		assert!(acceptable(0x13c, 17.5));
		assert!(acceptable(0x138, 23.6));
		assert!(!acceptable(0x138, 40.3));
		assert!(acceptable(0, 99.0));
	}

	#[test]
	fn start_at_120_hz_lands_two_ms_after_a_good_vsync() {
		let mut t = Timing::default();
		let base = ms(1000.0);
		// A session on the good half: stamps every 16.68 ms, ready 14.53 ms later.
		for k in 0..200u64 {
			t.feed(base + ms(k as f64 * REFRESH_60_MS), ms(14.53), 0x44, TICKS_MS);
		}
		let last = base + ms(199.0 * REFRESH_60_MS);
		for offset in [0.0, 1.0, 3.5, 5.0, 9.0, 12.0, 16.0] {
			let now = last + ms(100.0 * REFRESH_60_MS + offset);
			let wait = t.wait_before_start(0x44, now, TICKS_MS);
			let returns = now + wait + ms(START_COST_MS);
			let phase = (returns - base) as f64 / TICKS_MS % REFRESH_60_MS;
			assert!(phase > 0.4 && phase < 3.1, "offset {offset}: Start returns {phase:.2} ms after the good vsync");
		}
	}

	#[test]
	fn start_at_60_hz_avoids_the_late_window() {
		let mut t = Timing::default();
		let base = ms(500.0);
		for k in 0..200u64 {
			t.feed(base + ms(k as f64 * REFRESH_60_MS), ms(17.5), 0x13c, TICKS_MS);
		}
		let last = base + ms(199.0 * REFRESH_60_MS);
		for offset in [0.1, 2.0, 8.0, 10.5, 13.0, 16.5] {
			let now = last + ms(50.0 * REFRESH_60_MS + offset);
			let wait = t.wait_before_start(0x13c, now, TICKS_MS);
			let returns = now + wait + ms(START_COST_MS);
			let phase = (returns - base) as f64 / TICKS_MS % REFRESH_60_MS;
			assert!(phase >= 0.45 && REFRESH_60_MS - phase >= 6.9, "offset {offset}: phase {phase:.2}");
		}
	}

	#[test]
	fn open_at_120_hz_returns_mid_band() {
		let mut t = Timing::default();
		let base = ms(1000.0);
		for k in 0..10u64 {
			t.feed(base + ms(k as f64 * REFRESH_60_MS), ms(14.53), 0x44, TICKS_MS);
		}
		let now = base + ms(9.0 * REFRESH_60_MS + 40.0);
		let wait = t.wait_before_open(0x44, now, ms(47.0), OPEN_120_MS, TICKS_MS);
		let returns = now + wait + ms(47.0);
		let phase = (returns - base) as f64 / TICKS_MS % REFRESH_60_MS;
		assert!((phase - 10.0).abs() < 0.1, "OpenVideo returns {phase:.2} ms after the good vsync");
		// Nothing is timed without a grid.
		assert_eq!(Timing::default().wait_before_open(0x44, now, ms(47.0), OPEN_120_MS, TICKS_MS), 0);
		assert_eq!(t.wait_before_open(0x44, now, 0, OPEN_120_MS, TICKS_MS), 0);
	}

	#[test]
	fn the_good_half_is_found_from_any_step() {
		// Sessions on each of the four steps see the same good vsync (mod one frame period).
		let base = ms(2000.0);
		let v = REFRESH_60_MS / 2.0;
		for (stamp_offset, age) in [(0.0, 14.53), (-v, 14.53 + v), (-2.0 * v, 14.53 + 2.0 * v), (-3.0 * v, 14.53 + 3.0 * v), (0.0, 12.84)] {
			let mut t = Timing::default();
			t.feed((base as f64 + stamp_offset * TICKS_MS) as u64, ms(age), 0x44, TICKS_MS);
			let phase = t.phase_ms(base + ms(1.0), TICKS_MS).unwrap();
			assert!((phase - 1.0).abs() < 0.01, "stamp {stamp_offset} age {age}: phase {phase}");
		}
	}

	#[test]
	fn a_new_mode_forgets_the_grid() {
		let mut t = Timing::default();
		t.feed(ms(100.0), ms(17.5), 0x13c, TICKS_MS);
		t.feed(ms(100.0 + REFRESH_60_MS), ms(17.5), 0x13c, TICKS_MS);
		assert!(t.usable(0x13c, ms(200.0), TICKS_MS));
		t.feed(ms(300.0), ms(14.5), 0x44, TICKS_MS);
		assert!(!t.usable(0x13c, ms(310.0), TICKS_MS));
		assert!(t.usable(0x44, ms(310.0), TICKS_MS));
	}
}
