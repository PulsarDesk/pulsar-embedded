//! The console's controller as a DualSense to hosts that present one (`FEAT_DS5`): the 63-byte input
//! state (buttons, sticks, triggers, touchpad, motion) out of the title's samples, and the host's
//! adaptive-trigger state back into the console's trigger parameter.
//!
//! Layouts: the USB input report 0x01 and SetStateData as pulsar-core's `input::ds5::report`
//! reads them (Linux `hid-playstation` offsets); the console's trigger parameter as
//! docs/spec/ps5-app-native.md 6.4 describes it. The trigger conversion is lossy: the console takes
//! fewer shapes than a DualSense, each kept as close as its zones allow.

use pulsar_console_ui::{buttons, PadState};

use crate::protocol::Pad;

/// Input state bytes (the USB report without its id).
pub const STATE_LEN: usize = 63;
/// The console's trigger parameter.
pub const TRIGGER_PARAM_LEN: usize = 120;

/// Gyro units per degree per second and accelerometer units per g, with the calibration this
/// console sends (pulsar-core `default_calibration`: speed ±540 over pitch ±8640, accel ±8192).
const GYRO_PER_DEG_S: f32 = 16.0;
const ACCEL_PER_G: f32 = 8192.0;

fn put16(b: &mut [u8], at: usize, v: i16) {
	b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn clamp16(v: f32) -> i16 {
	v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

/// The DualSense input state for one sample. `pad` is what the stream gets (the UI's filtering of
/// Options and of buttons that closed a menu applied); `raw` gives the touchpad and the motion
/// sensors. `seq` counts reports; `sensor_ts` is in the pad's 0.33 µs ticks.
pub fn input_state(pad: &PadState, raw: &Pad, seq: u8, sensor_ts: u32) -> [u8; STATE_LEN] {
	let mut s = [0u8; STATE_LEN];
	let b = pad.buttons;
	let axis = |v: i8| (v as i16 + 128).clamp(0, 255) as u8;
	s[0] = axis(pad.lx);
	s[1] = axis(pad.ly);
	s[2] = axis(pad.rx);
	s[3] = axis(pad.ry);
	s[4] = pad.l2;
	s[5] = pad.r2;
	s[6] = seq;
	let (up, down, left, right) = (b & buttons::UP != 0, b & buttons::DOWN != 0, b & buttons::LEFT != 0, b & buttons::RIGHT != 0);
	let hat = match (up, right, down, left) {
		(true, false, false, false) => 0,
		(true, true, false, false) => 1,
		(false, true, false, false) => 2,
		(false, true, true, false) => 3,
		(false, false, true, false) => 4,
		(false, false, true, true) => 5,
		(false, false, false, true) => 6,
		(true, false, false, true) => 7,
		_ => 8,
	};
	let bit = |mask: u32, v: u8| if b & mask != 0 { v } else { 0 };
	s[7] = hat | bit(buttons::SQUARE, 0x10) | bit(buttons::CROSS, 0x20) | bit(buttons::CIRCLE, 0x40) | bit(buttons::TRIANGLE, 0x80);
	s[8] = bit(buttons::L1, 0x01)
		| bit(buttons::R1, 0x02)
		| if pad.l2 > 0 || b & buttons::L2 != 0 { 0x04 } else { 0 }
		| if pad.r2 > 0 || b & buttons::R2 != 0 { 0x08 } else { 0 }
		| bit(buttons::OPTIONS, 0x20)
		| bit(buttons::L3, 0x40)
		| bit(buttons::R3, 0x80);
	s[9] = bit(buttons::TOUCHPAD, 0x02);
	// Motion: the console gives rad/s and g; the pad's axes are the same (x right, y up, z out).
	for i in 0..3 {
		put16(&mut s, 15 + i * 2, clamp16(raw.gyro[i].to_degrees() * GYRO_PER_DEG_S));
		put16(&mut s, 21 + i * 2, clamp16(raw.accel[i] * ACCEL_PER_G));
	}
	s[27..31].copy_from_slice(&sensor_ts.to_le_bytes());
	// Touches: contact byte (bit 7 set = no finger, low 7 bits the id), then 12-bit x and y.
	for (i, t) in raw.touches.iter().enumerate() {
		let at = 32 + i * 4;
		match t {
			Some((x, y, id)) if pad.connected => {
				let (x, y) = ((*x).min(1919), (*y).min(1079));
				s[at] = id & 0x7f;
				s[at + 1] = (x & 0xff) as u8;
				s[at + 2] = ((x >> 8) & 0x0f) as u8 | ((y & 0x0f) << 4) as u8;
				s[at + 3] = (y >> 4) as u8;
			}
			_ => s[at] = 0x80,
		}
	}
	s
}

/// SetStateData: the flags of byte 0 and where each trigger's block is.
const RIGHT_TRIGGER_FLAG: u8 = 1 << 2;
const LEFT_TRIGGER_FLAG: u8 = 1 << 3;
const RIGHT_BLOCK: usize = 10;
const LEFT_BLOCK: usize = 21;

/// One trigger in the console's terms: mode and data (spec 6.4).
fn console_trigger(block: &[u8]) -> (u32, [u8; 11]) {
	let mut d = [0u8; 11];
	let p = &block[1..11];
	let scale = |v: u8, max: u8| ((v as u32 * max as u32 + 127) / 255) as u8;
	match block[0] {
		// Feedback: resistance from a zone on, per-zone strength (3 bits each, strength - 1).
		0x21 => {
			let zones = u16::from_le_bytes([p[0], p[1]]);
			let strengths = u32::from_le_bytes([p[2], p[3], p[4], p[5]]);
			for (z, slot) in d.iter_mut().take(10).enumerate() {
				if zones >> z & 1 != 0 {
					*slot = ((strengths >> (3 * z)) & 7) as u8 + 1;
				}
			}
			(4, d)
		}
		// Weapon: a click between two zones.
		0x25 => {
			let zones = u16::from_le_bytes([p[0], p[1]]);
			let start = (zones.trailing_zeros() as u8).clamp(2, 7);
			let end = (15 - zones.leading_zeros() as u8).clamp(start + 1, 8);
			d[0] = start;
			d[1] = end;
			d[2] = (p[2] + 1).min(8);
			(2, d)
		}
		// Vibration: per-zone amplitude (3 bits each), a frequency.
		0x26 => {
			let zones = u16::from_le_bytes([p[0], p[1]]);
			let amplitudes = u32::from_le_bytes([p[2], p[3], p[4], p[5]]);
			d[0] = p[8];
			for z in 0..10 {
				if zones >> z & 1 != 0 {
					d[1 + z] = ((amplitudes >> (3 * z)) & 7) as u8 + 1;
				}
			}
			(6, d)
		}
		// The older simple shapes: continuous resistance from a position.
		0x01 => {
			d[0] = scale(p[0], 9);
			d[1] = scale(p[1], 8);
			(1, d)
		}
		// Resistance over a section: a weapon-like click at its end.
		0x02 => {
			d[0] = scale(p[0], 9).clamp(2, 7);
			d[1] = scale(p[1], 9).clamp(d[0] + 1, 8);
			d[2] = 8;
			(2, d)
		}
		// Vibration from a position: frequency, amplitude, start.
		0x06 => {
			d[0] = scale(p[2], 9);
			d[1] = scale(p[1], 8);
			d[2] = p[0];
			(3, d)
		}
		// Off (0x00, 0x05) and anything this cannot show.
		_ => (0, d),
	}
}

/// The console's trigger parameter for a host's SetStateData, or `None` when it sets no trigger.
pub fn trigger_param(set_state: &[u8]) -> Option<[u8; TRIGGER_PARAM_LEN]> {
	if set_state.len() < LEFT_BLOCK + 11 {
		return None;
	}
	let flags = set_state[0];
	let (left, right) = (flags & LEFT_TRIGGER_FLAG != 0, flags & RIGHT_TRIGGER_FLAG != 0);
	if !left && !right {
		return None;
	}
	let mut out = [0u8; TRIGGER_PARAM_LEN];
	out[0] = (left as u8) | (right as u8) << 1;
	// Two commands of 56 bytes after 8: L2 first. Each is u32 mode, 4 reserved, 48 data.
	for (i, (on, block)) in [(left, LEFT_BLOCK), (right, RIGHT_BLOCK)].into_iter().enumerate() {
		if !on {
			continue;
		}
		let (mode, data) = console_trigger(&set_state[block..block + 11]);
		let at = 8 + i * 56;
		out[at..at + 4].copy_from_slice(&mode.to_le_bytes());
		out[at + 8..at + 8 + data.len()].copy_from_slice(&data);
	}
	Some(out)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn raw() -> Pad {
		Pad { connected: true, ..Pad::default() }
	}

	#[test]
	fn buttons_sticks_and_the_hat() {
		let pad = PadState {
			buttons: buttons::CROSS | buttons::UP | buttons::RIGHT | buttons::L1 | buttons::TOUCHPAD,
			lx: -128,
			ly: 0,
			rx: 127,
			ry: 10,
			l2: 200,
			r2: 0,
			connected: true,
		};
		let s = input_state(&pad, &raw(), 7, 0);
		assert_eq!(&s[0..6], &[0, 128, 255, 138, 200, 0]);
		assert_eq!(s[6], 7);
		assert_eq!(s[7], 1 | 0x20, "hat up-right, cross");
		assert_eq!(s[8], 0x01 | 0x04, "L1, L2 pressed");
		assert_eq!(s[9], 0x02, "touchpad click");
		let idle = input_state(&PadState { connected: true, ..PadState::default() }, &raw(), 0, 0);
		assert_eq!(idle[7], 8, "hat neutral");
		assert_eq!(idle[32], 0x80, "no finger");
	}

	#[test]
	fn touches_and_motion() {
		let mut r = raw();
		r.touches = [Some((1000, 500, 3)), None];
		r.gyro = [1.0, 0.0, -0.5];
		r.accel = [0.0, -1.0, 0.25];
		let s = input_state(&PadState { connected: true, ..PadState::default() }, &r, 0, 1234);
		assert_eq!(s[32], 3);
		let x = s[33] as u16 | ((s[34] as u16 & 0x0f) << 8);
		let y = (s[34] as u16 >> 4) | ((s[35] as u16) << 4);
		assert_eq!((x, y), (1000, 500));
		assert_eq!(s[36], 0x80);
		let at = |o: usize| i16::from_le_bytes([s[o], s[o + 1]]);
		assert_eq!(at(15), (57.29578f32 * 16.0).round() as i16);
		assert_eq!(at(19), (-0.5f32.to_degrees() * 16.0).round() as i16);
		assert_eq!(at(23), -8192);
		assert_eq!(at(25), 2048);
		assert_eq!(u32::from_le_bytes([s[27], s[28], s[29], s[30]]), 1234);
	}

	#[test]
	fn trigger_shapes_become_console_modes() {
		let mut st = [0u8; 63];
		assert!(trigger_param(&st).is_none(), "no trigger set");
		// Right: weapon from zone 2 to 6, strength 5 (stored 4). Left: feedback on zones 0-2.
		st[0] = RIGHT_TRIGGER_FLAG | LEFT_TRIGGER_FLAG;
		st[RIGHT_BLOCK] = 0x25;
		st[RIGHT_BLOCK + 1..RIGHT_BLOCK + 3].copy_from_slice(&((1u16 << 2) | (1 << 6)).to_le_bytes());
		st[RIGHT_BLOCK + 3] = 4;
		st[LEFT_BLOCK] = 0x21;
		st[LEFT_BLOCK + 1..LEFT_BLOCK + 3].copy_from_slice(&0b111u16.to_le_bytes());
		st[LEFT_BLOCK + 3..LEFT_BLOCK + 7].copy_from_slice(&(7u32 | 3 << 3 | 0 << 6).to_le_bytes());
		let p = trigger_param(&st).unwrap();
		assert_eq!(p[0], 3);
		let mode = |at: usize| u32::from_le_bytes([p[at], p[at + 1], p[at + 2], p[at + 3]]);
		assert_eq!(mode(8), 4, "L2 multi-position feedback");
		assert_eq!(&p[16..20], &[8, 4, 1, 0]);
		assert_eq!(mode(64), 2, "R2 weapon");
		assert_eq!(&p[72..75], &[2, 6, 5]);
		// Off.
		st[0] = RIGHT_TRIGGER_FLAG;
		st[RIGHT_BLOCK] = 0x05;
		let p = trigger_param(&st).unwrap();
		assert_eq!(p[0], 2);
		assert_eq!(mode_at(&p, 64), 0);
	}

	fn mode_at(p: &[u8], at: usize) -> u32 {
		u32::from_le_bytes([p[at], p[at + 1], p[at + 2], p[at + 3]])
	}
}
