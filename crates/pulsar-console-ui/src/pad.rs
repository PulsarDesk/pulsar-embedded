//! Controller sampling: button edges, and directions (D-pad or left stick) with key repeat.

use crate::types::{
	buttons, PadState, REPEAT_INITIAL_MS, REPEAT_INTERVAL_MS, STICK_THRESHOLD, TRIGGER_THRESHOLD,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dir {
	Up,
	Down,
	Left,
	Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ev {
	/// A direction step (first press or a repeat).
	Nav(Dir),
	/// A button went down (one bit of `buttons`).
	Press(u32),
}

const DPAD: u32 = buttons::UP | buttons::DOWN | buttons::LEFT | buttons::RIGHT;

/// Buttons reported as presses, in dispatch order.
const PRESS_ORDER: [u32; 12] = [
	buttons::CROSS,
	buttons::CIRCLE,
	buttons::SQUARE,
	buttons::TRIANGLE,
	buttons::L1,
	buttons::R1,
	buttons::L2,
	buttons::R2,
	buttons::OPTIONS,
	buttons::TOUCHPAD,
	buttons::L3,
	buttons::R3,
];

/// The stick lets go of a direction below this deflection (hysteresis against chatter).
const STICK_RELEASE: i32 = 40;

fn dpad_dir(bits: u32) -> Option<Dir> {
	if bits & buttons::UP != 0 {
		Some(Dir::Up)
	} else if bits & buttons::DOWN != 0 {
		Some(Dir::Down)
	} else if bits & buttons::LEFT != 0 {
		Some(Dir::Left)
	} else if bits & buttons::RIGHT != 0 {
		Some(Dir::Right)
	} else {
		None
	}
}

fn dir_bit(d: Dir) -> u32 {
	match d {
		Dir::Up => buttons::UP,
		Dir::Down => buttons::DOWN,
		Dir::Left => buttons::LEFT,
		Dir::Right => buttons::RIGHT,
	}
}

#[derive(Default)]
pub(crate) struct PadTracker {
	/// Effective buttons of the latest sample (triggers folded in, neutral when the pad is
	/// away or the system owns the input).
	pub held: u32,
	/// Buttons that went down / up with the latest sample.
	pub pressed: u32,
	pub released: u32,
	/// The latest sample, neutralised like `held`.
	pub last: PadState,
	dir: Option<Dir>,
	dir_from_stick: bool,
	next_repeat: u64,
}

impl PadTracker {
	/// Takes one sample and appends the resulting events.
	pub fn sample(&mut self, pad: &PadState, now: u64, out: &mut Vec<Ev>) {
		let neutral = !pad.connected || pad.buttons & buttons::INTERCEPTED != 0;
		let p = if neutral {
			PadState {
				connected: pad.connected,
				..PadState::default()
			}
		} else {
			*pad
		};
		let mut b = p.buttons & !buttons::INTERCEPTED;
		if p.l2 > TRIGGER_THRESHOLD {
			b |= buttons::L2;
		}
		if p.r2 > TRIGGER_THRESHOLD {
			b |= buttons::R2;
		}
		let prev = self.held;
		self.pressed = b & !prev;
		self.released = prev & !b;
		self.held = b;
		self.last = p;

		// Direction: a freshly pressed D-pad button wins, then the held one, then the stick.
		let d = b & DPAD;
		let fresh = self.pressed & DPAD;
		let (cand, from_stick) = if fresh != 0 {
			(dpad_dir(fresh), false)
		} else if let (Some(cur), false) = (self.dir, self.dir_from_stick) {
			if d & dir_bit(cur) != 0 {
				(Some(cur), false)
			} else if d != 0 {
				(dpad_dir(d), false)
			} else {
				(self.stick_dir(&p), true)
			}
		} else if d != 0 {
			(dpad_dir(d), false)
		} else {
			(self.stick_dir(&p), true)
		};

		let changed = cand != self.dir || fresh != 0;
		self.dir = cand;
		self.dir_from_stick = cand.is_some() && from_stick;
		if let Some(dir) = cand {
			if changed {
				out.push(Ev::Nav(dir));
				self.next_repeat = now + REPEAT_INITIAL_MS;
			} else if now >= self.next_repeat {
				out.push(Ev::Nav(dir));
				// Keep the cadence, but never fire a burst after a stall.
				self.next_repeat = if now - self.next_repeat > REPEAT_INTERVAL_MS {
					now + REPEAT_INTERVAL_MS
				} else {
					self.next_repeat + REPEAT_INTERVAL_MS
				};
			}
		}

		for bit in PRESS_ORDER {
			if self.pressed & bit != 0 {
				out.push(Ev::Press(bit));
			}
		}
	}

	fn stick_dir(&self, p: &PadState) -> Option<Dir> {
		let (x, y) = (p.lx as i32, p.ly as i32);
		let (ax, ay) = (x.abs(), y.abs());
		let held = self.dir_from_stick && self.dir.is_some();
		let limit = if held {
			STICK_RELEASE
		} else {
			STICK_THRESHOLD as i32
		};
		if ax.max(ay) < limit {
			return None;
		}
		// Stay on the held axis until the other one clearly dominates.
		let horizontal = match self.dir {
			Some(Dir::Left | Dir::Right) if held => ax * 3 >= ay * 2,
			Some(Dir::Up | Dir::Down) if held => ax * 2 > ay * 3,
			_ => ax > ay,
		};
		Some(if horizontal {
			if x < 0 {
				Dir::Left
			} else {
				Dir::Right
			}
		} else if y < 0 {
			Dir::Up
		} else {
			Dir::Down
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn pad(b: u32) -> PadState {
		PadState {
			buttons: b,
			connected: true,
			..PadState::default()
		}
	}

	#[test]
	fn dpad_repeats_after_the_initial_delay() {
		let mut t = PadTracker::default();
		let mut ev = Vec::new();
		t.sample(&pad(buttons::RIGHT), 0, &mut ev);
		assert_eq!(ev, vec![Ev::Nav(Dir::Right)]);
		ev.clear();
		for now in (16..REPEAT_INITIAL_MS).step_by(16) {
			t.sample(&pad(buttons::RIGHT), now, &mut ev);
		}
		assert!(ev.is_empty(), "no repeat before the initial delay");
		t.sample(&pad(buttons::RIGHT), REPEAT_INITIAL_MS, &mut ev);
		assert_eq!(ev.len(), 1);
		ev.clear();
		// One second of holding at 60 Hz gives about 1000 / 90 repeats.
		let mut now = REPEAT_INITIAL_MS;
		while now < REPEAT_INITIAL_MS + 1000 {
			now += 16;
			t.sample(&pad(buttons::RIGHT), now, &mut ev);
		}
		assert!((10..=12).contains(&ev.len()), "{} repeats", ev.len());
	}

	#[test]
	fn stick_mirrors_the_dpad() {
		let mut t = PadTracker::default();
		let mut ev = Vec::new();
		let stick = |lx: i8, ly: i8| PadState {
			lx,
			ly,
			connected: true,
			..PadState::default()
		};
		t.sample(&stick(20, 0), 0, &mut ev);
		assert!(ev.is_empty(), "inside the dead zone");
		t.sample(&stick(0, -100), 10, &mut ev);
		assert_eq!(ev, vec![Ev::Nav(Dir::Up)]);
		ev.clear();
		t.sample(&stick(0, -50), 20, &mut ev);
		assert!(ev.is_empty(), "still held above the release limit");
		t.sample(&stick(0, 0), 30, &mut ev);
		t.sample(&stick(100, 10), 40, &mut ev);
		assert_eq!(ev, vec![Ev::Nav(Dir::Right)]);
		ev.clear();
		t.sample(&stick(100, 10), 40 + REPEAT_INITIAL_MS, &mut ev);
		assert_eq!(ev, vec![Ev::Nav(Dir::Right)]);
	}

	#[test]
	fn presses_are_edges_and_triggers_count_as_buttons() {
		let mut t = PadTracker::default();
		let mut ev = Vec::new();
		t.sample(&pad(buttons::CROSS), 0, &mut ev);
		t.sample(&pad(buttons::CROSS), 16, &mut ev);
		assert_eq!(ev, vec![Ev::Press(buttons::CROSS)]);
		ev.clear();
		t.sample(
			&PadState {
				l2: 200,
				connected: true,
				..PadState::default()
			},
			32,
			&mut ev,
		);
		assert_eq!(ev, vec![Ev::Press(buttons::L2)]);
		ev.clear();
		// A disconnected or intercepted sample releases everything and fires nothing.
		t.sample(
			&PadState {
				buttons: buttons::CIRCLE,
				connected: false,
				..PadState::default()
			},
			48,
			&mut ev,
		);
		t.sample(&pad(buttons::CIRCLE | buttons::INTERCEPTED), 64, &mut ev);
		assert!(ev.is_empty());
		assert_eq!(t.held, 0);
	}
}
