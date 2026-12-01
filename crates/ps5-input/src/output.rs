//! What the system and the game want from a virtual pad (spec chapter 4): the two classic motors, the light bar
//! and the adaptive trigger effects. Read with [`VirtualPad::read_output`](crate::VirtualPad::read_output).

use crate::hid::OutputFields;

/// Length of the trigger effect block.
pub const TRIGGER_BLOCK_LEN: usize = 24;
/// The DualSense's trigger effect modes, as the console passes them on.
pub mod trigger_mode {
	pub const OFF: u8 = 0x05;
	/// Resistance over zones.
	pub const FEEDBACK: u8 = 0x21;
	pub const BOW: u8 = 0x22;
	pub const WEAPON: u8 = 0x25;
	pub const VIBRATION: u8 = 0x26;
}

/// One trigger's effect: a mode and ten parameter bytes, exactly what a DualSense takes for one trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TriggerEffect {
	pub mode: u8,
	pub params: [u8; 10],
}

impl TriggerEffect {
	pub const OFF: Self = Self {
		mode: trigger_mode::OFF,
		params: [0; 10],
	};

	/// No effect on the trigger (mode off, or the all-zero block of a pad no title has touched).
	pub fn is_off(&self) -> bool {
		self.mode == trigger_mode::OFF || self.mode == 0
	}
}

/// The output state of one pad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PadOutput {
	/// The large (heavy, left) motor of the classic rumble, 0..=255.
	pub motor_large: u8,
	/// The small (light, right) motor, 0..=255.
	pub motor_small: u8,
	/// Light bar red, green, blue.
	pub lightbar: [u8; 3],
	/// The raw trigger effect block: mask, L2 mode + 10 bytes, R2 mode + 10 bytes, one spare byte.
	pub triggers: [u8; TRIGGER_BLOCK_LEN],
	/// 1 until a title switches the pad's vibration mode, then 2 (meaning assumed by the reference).
	pub vibration_mode: u32,
	/// Fields nobody has explained: number 1 (1 briefly after connecting), number 2, and numbers 7 to 12.
	pub unknown_first: u32,
	pub unknown_second: [u8; 2],
	pub unknown_tail: [u32; 6],
}

fn u32_of(field: &[u8]) -> u32 {
	u32::from_le_bytes([field[0], field[1], field[2], field[3]])
}

impl PadOutput {
	/// A pad no game has asked anything of: motors still, light bar dark, both triggers off.
	pub const IDLE: Self = Self {
		motor_large: 0,
		motor_small: 0,
		lightbar: [0; 3],
		triggers: [
			0x03, 0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
		],
		vibration_mode: 0,
		unknown_first: 0,
		unknown_second: [0; 2],
		unknown_tail: [0; 6],
	};

	/// Decodes the 12 fields the output request filled, in the request's order.
	pub fn from_fields(fields: &OutputFields) -> Self {
		let mut triggers = [0u8; TRIGGER_BLOCK_LEN];
		triggers.copy_from_slice(&fields[4][..TRIGGER_BLOCK_LEN]);
		let mut unknown_tail = [0u32; 6];
		for (value, field) in unknown_tail.iter_mut().zip(&fields[6..12]) {
			*value = u32_of(field);
		}
		Self {
			unknown_first: u32_of(&fields[0]),
			unknown_second: [fields[1][0], fields[1][1]],
			motor_large: fields[2][0],
			motor_small: fields[2][1],
			lightbar: [fields[3][0], fields[3][1], fields[3][2]],
			triggers,
			vibration_mode: u32_of(&fields[5]),
			unknown_tail,
		}
	}

	/// The effect on L2 (the block's first half).
	pub fn l2(&self) -> TriggerEffect {
		self.effect(1)
	}

	/// The effect on R2 (the block's second half).
	pub fn r2(&self) -> TriggerEffect {
		self.effect(12)
	}

	fn effect(&self, at: usize) -> TriggerEffect {
		let mut params = [0u8; 10];
		params.copy_from_slice(&self.triggers[at + 1..at + 11]);
		TriggerEffect {
			mode: self.triggers[at],
			params,
		}
	}

	/// Whether either motor is running.
	pub fn rumbling(&self) -> bool {
		self.motor_large != 0 || self.motor_small != 0
	}

	/// This state as a DualSense "set state" block (the 63 bytes after USB output report id 0x02), ready for a
	/// real DualSense on the other end: classic rumble, both trigger effects and the light bar colour.
	pub fn to_ds5_set_state(&self) -> [u8; DS5_SET_STATE_LEN] {
		// Flag bits of bytes 0 and 1 of the block.
		const RUMBLE_EMULATION: u8 = 0x01;
		const RUMBLE_NOT_HAPTICS: u8 = 0x02;
		const RIGHT_TRIGGER: u8 = 0x04;
		const LEFT_TRIGGER: u8 = 0x08;
		const LED_COLOR: u8 = 0x04;

		let mut block = [0u8; DS5_SET_STATE_LEN];
		// The motor values always (0 stops them); "rumble, not haptics" only while they run: it makes a DualSense
		// ignore its HD haptics stream, and the console's haptics go to the client's pad that way (haptics.rs in
		// the host).
		block[0] = RUMBLE_EMULATION | RIGHT_TRIGGER | LEFT_TRIGGER;
		if self.rumbling() {
			block[0] |= RUMBLE_NOT_HAPTICS;
		}
		block[1] = LED_COLOR;
		block[2] = self.motor_small;
		block[3] = self.motor_large;
		let (l2, r2) = (self.l2(), self.r2());
		// A block no title has written yet is all zero; a pad wants "off" spelled out.
		block[10] = if r2.mode == 0 {
			trigger_mode::OFF
		} else {
			r2.mode
		};
		block[11..21].copy_from_slice(&r2.params);
		block[21] = if l2.mode == 0 {
			trigger_mode::OFF
		} else {
			l2.mode
		};
		block[22..32].copy_from_slice(&l2.params);
		block[44..47].copy_from_slice(&self.lightbar);
		block
	}
}

impl Default for PadOutput {
	fn default() -> Self {
		Self::IDLE
	}
}

/// Length of a DualSense "set state" block.
pub const DS5_SET_STATE_LEN: usize = 63;

#[cfg(test)]
mod tests {
	use super::*;
	use crate::hid::{OUTPUT_FIELDS, OUTPUT_FIELD_ROOM};

	fn fields() -> OutputFields {
		[[0u8; OUTPUT_FIELD_ROOM]; OUTPUT_FIELDS]
	}

	#[test]
	fn decodes_the_fields_in_order() {
		let mut f = fields();
		f[0][..4].copy_from_slice(&1u32.to_le_bytes());
		f[1][..2].copy_from_slice(&[9, 8]);
		f[2][..2].copy_from_slice(&[0, 63]); // the reference's measured pulse: large 0, small 0.25 * 255
		f[3][..3].copy_from_slice(&[127, 240, 216]);
		// Teardown's tool on R2: the second block changes.
		let block: [u8; 24] = [
			0x03, 0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x21, 0xFE, 0x03, 0x48, 0x92, 0x24, 0x09, 0,
			0, 0, 0, 0,
		];
		f[4][..24].copy_from_slice(&block);
		f[5][..4].copy_from_slice(&2u32.to_le_bytes());
		for (i, field) in f[6..12].iter_mut().enumerate() {
			field[..4].copy_from_slice(&(10 + i as u32).to_le_bytes());
		}
		let out = PadOutput::from_fields(&f);
		assert_eq!(out.unknown_first, 1);
		assert_eq!(out.unknown_second, [9, 8]);
		assert_eq!((out.motor_large, out.motor_small), (0, 63));
		assert!(out.rumbling());
		assert_eq!(out.lightbar, [127, 240, 216]);
		assert_eq!(out.triggers, block);
		assert_eq!(out.vibration_mode, 2);
		assert_eq!(out.unknown_tail, [10, 11, 12, 13, 14, 15]);
		assert!(out.l2().is_off());
		assert_eq!(out.r2().mode, trigger_mode::FEEDBACK);
		assert_eq!(
			out.r2().params,
			[0xFE, 0x03, 0x48, 0x92, 0x24, 0x09, 0, 0, 0, 0]
		);
	}

	#[test]
	fn idle_is_the_measured_rest_block() {
		let rest = "030500000000000000000000050000000000000000000000";
		let hex: String = PadOutput::IDLE
			.triggers
			.iter()
			.map(|b| format!("{b:02x}"))
			.collect();
		assert_eq!(hex, rest);
		assert_eq!(PadOutput::IDLE.l2(), TriggerEffect::OFF);
		assert_eq!(PadOutput::IDLE.r2(), TriggerEffect::OFF);
		assert!(!PadOutput::IDLE.rumbling());
	}

	#[test]
	fn all_zero_fields_are_a_quiet_pad() {
		let out = PadOutput::from_fields(&fields());
		assert!(!out.rumbling());
		assert!(out.l2().is_off() && out.r2().is_off());
		assert_ne!(
			out,
			PadOutput::IDLE,
			"the rest block differs from a block never written"
		);
	}

	#[test]
	fn set_state_block_for_a_real_dualsense() {
		let mut out = PadOutput::IDLE;
		out.motor_large = 200;
		out.motor_small = 80;
		out.lightbar = [1, 2, 3];
		out.triggers[1] = trigger_mode::WEAPON;
		out.triggers[2..12].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
		out.triggers[12] = trigger_mode::FEEDBACK;
		out.triggers[13..23].copy_from_slice(&[11, 12, 13, 14, 15, 16, 17, 18, 19, 20]);
		let block = out.to_ds5_set_state();
		assert_eq!(block.len(), 63);
		assert_eq!(block[0], 0x0F);
		assert_eq!(block[1], 0x04);
		// Motors still: their values (0) go, but not "rumble, not haptics" — the pad keeps playing HD haptics.
		assert_eq!(PadOutput::IDLE.to_ds5_set_state()[0], 0x0D);
		assert_eq!(
			(block[2], block[3]),
			(80, 200),
			"right = small, left = large"
		);
		assert_eq!(
			block[10],
			trigger_mode::FEEDBACK,
			"the right trigger comes first in the pad's report"
		);
		assert_eq!(&block[11..21], &[11, 12, 13, 14, 15, 16, 17, 18, 19, 20]);
		assert_eq!(block[21], trigger_mode::WEAPON);
		assert_eq!(&block[22..32], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
		assert_eq!(&block[44..47], &[1, 2, 3]);
		assert!(block[4..10]
			.iter()
			.chain(&block[32..44])
			.chain(&block[47..])
			.all(|&b| b == 0));
	}

	#[test]
	fn an_unwritten_trigger_block_turns_the_triggers_off() {
		let block = PadOutput::from_fields(&fields()).to_ds5_set_state();
		assert_eq!(
			(block[10], block[21]),
			(trigger_mode::OFF, trigger_mode::OFF)
		);
	}
}
