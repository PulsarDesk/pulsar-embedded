//! A real DualSense's input report → [`PadState`] (spec 10.2).
//!
//! Pulsar forwards a client's DualSense untouched (`InputEvent::Ds5Input`): the 63 bytes that follow report id 0x01
//! on USB. That report has everything the console's virtual pad takes, including the touchpad and the motion
//! sensors, so nothing is lost on the way.

use crate::pad::{buttons, stick_from_byte, PadState, Touch, TOUCH_MAX_X, TOUCH_MAX_Y};

/// Length of the state part of a DualSense input report (USB 0x01 without its id).
pub const REPORT_LEN: usize = 63;

/// The gyro's raw scale: 16 units per degree per second (the DualSense's ±2000 °/s range).
pub const GYRO_UNITS_PER_DEG_S: f32 = 16.0;
/// The accelerometer's raw scale: 8192 units per g.
pub const ACCEL_UNITS_PER_G: f32 = 8192.0;

const HAT: usize = 7;
const BUTTONS_B: usize = 8;
const BUTTONS_C: usize = 9;
const GYRO: usize = 15;
const ACCEL: usize = 21;
const TOUCH: usize = 32;

/// The D-pad bits of a hat value (0 = up, clockwise to 7 = up-left, anything else = released).
pub const fn hat_to_dpad(hat: u8) -> u32 {
	match hat {
		0 => buttons::UP,
		1 => buttons::UP | buttons::RIGHT,
		2 => buttons::RIGHT,
		3 => buttons::DOWN | buttons::RIGHT,
		4 => buttons::DOWN,
		5 => buttons::DOWN | buttons::LEFT,
		6 => buttons::LEFT,
		7 => buttons::UP | buttons::LEFT,
		_ => 0,
	}
}

fn i16_at(report: &[u8; REPORT_LEN], at: usize) -> i16 {
	i16::from_le_bytes([report[at], report[at + 1]])
}

fn touch_at(report: &[u8; REPORT_LEN], at: usize) -> Option<Touch> {
	let point = &report[at..at + 4];
	// Bit 7 set means the finger is NOT on the pad.
	if point[0] & 0x80 != 0 {
		return None;
	}
	let x = point[1] as u16 | (point[2] as u16 & 0x0F) << 8;
	let y = (point[2] as u16) >> 4 | (point[3] as u16) << 4;
	Some(Touch {
		id: point[0] & 0x7F,
		x: x.min(TOUCH_MAX_X) as f32 / TOUCH_MAX_X as f32,
		y: y.min(TOUCH_MAX_Y) as f32 / TOUCH_MAX_Y as f32,
	})
}

/// Reads a DualSense input report into a [`PadState`]: buttons, sticks, triggers, both touch points and motion.
///
/// Motion uses the pad's nominal scales, not its own calibration, so a small constant gyro offset can remain. The
/// mute button has no known place on the console's virtual pad and is dropped; orientation stays at rest.
pub fn pad_state_from_report(report: &[u8; REPORT_LEN]) -> PadState {
	let mut pressed = hat_to_dpad(report[HAT] & 0x0F);
	let table: [(usize, u8, u32); 15] = [
		(HAT, 0x10, buttons::SQUARE),
		(HAT, 0x20, buttons::CROSS),
		(HAT, 0x40, buttons::CIRCLE),
		(HAT, 0x80, buttons::TRIANGLE),
		(BUTTONS_B, 0x01, buttons::L1),
		(BUTTONS_B, 0x02, buttons::R1),
		(BUTTONS_B, 0x04, buttons::L2),
		(BUTTONS_B, 0x08, buttons::R2),
		(BUTTONS_B, 0x10, buttons::CREATE),
		(BUTTONS_B, 0x20, buttons::OPTIONS),
		(BUTTONS_B, 0x40, buttons::L3),
		(BUTTONS_B, 0x80, buttons::R3),
		(BUTTONS_C, 0x01, buttons::PS),
		(BUTTONS_C, 0x02, buttons::TOUCHPAD),
		(BUTTONS_C, 0x04, 0), // mute
	];
	for (byte, mask, bit) in table {
		if report[byte] & mask != 0 {
			pressed |= bit;
		}
	}
	let to_rad = std::f32::consts::PI / 180.0 / GYRO_UNITS_PER_DEG_S;
	let gyro = [0, 2, 4].map(|i| i16_at(report, GYRO + i) as f32 * to_rad);
	let accel = [0, 2, 4].map(|i| i16_at(report, ACCEL + i) as f32 / ACCEL_UNITS_PER_G);
	PadState {
		buttons: pressed,
		lx: stick_from_byte(report[0]),
		ly: stick_from_byte(report[1]),
		rx: stick_from_byte(report[2]),
		ry: stick_from_byte(report[3]),
		l2: report[4],
		r2: report[5],
		touches: [touch_at(report, TOUCH), touch_at(report, TOUCH + 4)],
		gyro: Some(gyro),
		accel: Some(accel),
		orientation: None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::pad::{encode_state, STATE_LEN};

	/// A pad lying on a table: sticks centred, hat released, both touch points lifted, 1 g on y.
	fn idle() -> [u8; REPORT_LEN] {
		let mut report = [0u8; REPORT_LEN];
		report[..4].fill(0x80);
		report[HAT] = 0x08;
		report[TOUCH] = 0x80;
		report[TOUCH + 4] = 0x80;
		report[ACCEL + 2..ACCEL + 4].copy_from_slice(&8192i16.to_le_bytes());
		report
	}

	#[test]
	fn an_idle_pad_is_the_neutral_block() {
		let state = pad_state_from_report(&idle());
		assert_eq!(state.buttons, 0);
		assert_eq!((state.lx, state.ly, state.rx, state.ry), (0, 0, 0, 0));
		assert_eq!(state.touches, [None, None]);
		assert_eq!(state.gyro, Some([0.0; 3]));
		assert_eq!(state.accel, Some([0.0, 1.0, 0.0]));
		let (mut from_report, mut neutral) = ([0u8; STATE_LEN], [0u8; STATE_LEN]);
		encode_state(&state, &mut from_report);
		encode_state(&PadState::NEUTRAL, &mut neutral);
		assert_eq!(from_report, neutral);
	}

	#[test]
	fn buttons_and_hat() {
		let cases: [(usize, u8, u32); 14] = [
			(HAT, 0x18, buttons::SQUARE),
			(HAT, 0x28, buttons::CROSS),
			(HAT, 0x48, buttons::CIRCLE),
			(HAT, 0x88, buttons::TRIANGLE),
			(BUTTONS_B, 0x01, buttons::L1),
			(BUTTONS_B, 0x02, buttons::R1),
			(BUTTONS_B, 0x04, buttons::L2),
			(BUTTONS_B, 0x08, buttons::R2),
			(BUTTONS_B, 0x10, buttons::CREATE),
			(BUTTONS_B, 0x20, buttons::OPTIONS),
			(BUTTONS_B, 0x40, buttons::L3),
			(BUTTONS_B, 0x80, buttons::R3),
			(BUTTONS_C, 0x01, buttons::PS),
			(BUTTONS_C, 0x02, buttons::TOUCHPAD),
		];
		for (byte, value, bit) in cases {
			let mut report = idle();
			report[byte] = value;
			assert_eq!(
				pad_state_from_report(&report).buttons,
				bit,
				"byte {byte} = {value:#04x}"
			);
		}
		let hats = [
			(0u8, buttons::UP),
			(1, buttons::UP | buttons::RIGHT),
			(2, buttons::RIGHT),
			(3, buttons::DOWN | buttons::RIGHT),
			(4, buttons::DOWN),
			(5, buttons::DOWN | buttons::LEFT),
			(6, buttons::LEFT),
			(7, buttons::UP | buttons::LEFT),
			(8, 0),
			(15, 0),
		];
		for (hat, bits) in hats {
			let mut report = idle();
			report[HAT] = hat;
			assert_eq!(pad_state_from_report(&report).buttons, bits, "hat {hat}");
		}
		// The mute button goes nowhere.
		let mut report = idle();
		report[BUTTONS_C] = 0x04;
		assert_eq!(pad_state_from_report(&report).buttons, 0);
	}

	#[test]
	fn sticks_and_triggers_survive_unchanged() {
		let mut report = idle();
		report[..6].copy_from_slice(&[0, 255, 127, 129, 9, 250]);
		let state = pad_state_from_report(&report);
		assert_eq!((state.l2, state.r2), (9, 250));
		let mut block = [0u8; STATE_LEN];
		encode_state(&state, &mut block);
		assert_eq!(&block[0x10..0x16], &[0, 255, 127, 129, 9, 250]);
	}

	#[test]
	fn touch_points() {
		let mut report = idle();
		// Finger 5 at x = 960, y = 540: x low byte, x high nibble | y low nibble << 4, y high byte.
		report[TOUCH..TOUCH + 4].copy_from_slice(&[0x05, 0xC0, 0xC3, 0x21]);
		// Finger 0x7F at the far corner.
		report[TOUCH + 4..TOUCH + 8].copy_from_slice(&[0x7F, 0x7F, 0x77, 0x43]);
		let state = pad_state_from_report(&report);
		let mut block = [0u8; STATE_LEN];
		encode_state(&state, &mut block);
		assert_eq!(block[0x1C], 2);
		assert_eq!(block[0x20], 0x05);
		assert_eq!(u16::from_le_bytes([block[0x24], block[0x25]]), 960);
		assert_eq!(u16::from_le_bytes([block[0x26], block[0x27]]), 540);
		assert_eq!(block[0x28], 0x7F);
		assert_eq!(u16::from_le_bytes([block[0x2C], block[0x2D]]), 1919);
		assert_eq!(u16::from_le_bytes([block[0x2E], block[0x2F]]), 1079);
		// Every coordinate of the pad comes back out as the same number.
		for (x, y) in [(0u16, 0u16), (1, 1), (777, 333), (1918, 1078), (1919, 1079)] {
			let mut report = idle();
			report[TOUCH] = 0;
			report[TOUCH + 1] = x as u8;
			report[TOUCH + 2] = (x >> 8) as u8 | ((y & 0x0F) as u8) << 4;
			report[TOUCH + 3] = (y >> 4) as u8;
			encode_state(&pad_state_from_report(&report), &mut block);
			assert_eq!(u16::from_le_bytes([block[0x24], block[0x25]]), x);
			assert_eq!(u16::from_le_bytes([block[0x26], block[0x27]]), y);
		}
	}

	#[test]
	fn motion_scales() {
		let mut report = idle();
		// 16 raw units are one degree per second: 10, -20 and 30 degrees per second.
		report[GYRO..GYRO + 2].copy_from_slice(&160i16.to_le_bytes());
		report[GYRO + 2..GYRO + 4].copy_from_slice(&(-320i16).to_le_bytes());
		report[GYRO + 4..GYRO + 6].copy_from_slice(&480i16.to_le_bytes());
		report[ACCEL..ACCEL + 2].copy_from_slice(&(-4096i16).to_le_bytes());
		report[ACCEL + 4..ACCEL + 6].copy_from_slice(&16384i16.to_le_bytes());
		let state = pad_state_from_report(&report);
		let gyro = state.gyro.unwrap();
		for (value, degrees) in gyro.iter().zip([10.0f32, -20.0, 30.0]) {
			assert!((value - degrees.to_radians()).abs() < 1e-5, "{gyro:?}");
		}
		// The reference read 10 degrees per second back from a title as 0.175 rad/s.
		assert!((gyro[0] - 0.175).abs() < 1e-3);
		assert_eq!(state.accel, Some([-0.5, 1.0, 2.0]));
	}
}
