//! The virtual DualSense (spec chapter 3).
//!
//! [`PadState`] is a controller in natural units; [`encode_state`] turns it into the console's 0xA8-byte block,
//! and [`VirtualPad`] is the device itself.

use crate::error::{Error, Result};
use crate::hid::{self, Device, DeviceKind};
use crate::output::PadOutput;
use crate::seat::Mbus;
use crate::user;

/// Length of the console's state block.
pub const STATE_LEN: usize = hid::BLOCK_LEN;

/// The console's button bits (`ScePadButton`): [`PadState::buttons`].
pub mod buttons {
	pub const CREATE: u32 = 0x0000_0001;
	pub const L3: u32 = 0x0000_0002;
	pub const R3: u32 = 0x0000_0004;
	pub const OPTIONS: u32 = 0x0000_0008;
	pub const UP: u32 = 0x0000_0010;
	pub const RIGHT: u32 = 0x0000_0020;
	pub const DOWN: u32 = 0x0000_0040;
	pub const LEFT: u32 = 0x0000_0080;
	/// The digital side of the left trigger. [`encode_state`](super::encode_state) adds it from the analog value.
	pub const L2: u32 = 0x0000_0100;
	pub const R2: u32 = 0x0000_0200;
	pub const L1: u32 = 0x0000_0400;
	pub const R1: u32 = 0x0000_0800;
	pub const TRIANGLE: u32 = 0x0000_1000;
	pub const CIRCLE: u32 = 0x0000_2000;
	pub const CROSS: u32 = 0x0000_4000;
	pub const SQUARE: u32 = 0x0000_8000;
	pub const PS: u32 = 0x0001_0000;
	/// The touchpad's click.
	pub const TOUCHPAD: u32 = 0x0010_0000;
	/// The mute (microphone) button: each press toggles the user's mic mute, with the console's mic icon. Found on
	/// 13.60 by pressing the free bits one by one (2026-12-01).
	pub const MUTE: u32 = 0x0020_0000;

	/// Every bit the console is known to take; anything else is dropped by the encoder.
	pub const ALL: u32 = 0x0031_FFFF;
	/// The buttons that leave the game: PS (home, control center, power) and Create (capture, broadcast). A host
	/// usually keeps them from guests: `state.buttons &= !buttons::MENU`.
	pub const MENU: u32 = PS | CREATE;
}

/// From this analog value on a trigger also counts as pressed (the digital L2 / R2 bit).
pub const TRIGGER_BUTTON_MIN: u8 = 8;
/// The touchpad's coordinate range in the block: x 0..=1919, y 0..=1079.
pub const TOUCH_MAX_X: u16 = 1919;
pub const TOUCH_MAX_Y: u16 = 1079;
/// How many fingers the touchpad reports.
pub const MAX_TOUCHES: usize = 2;

/// Where things sit in the state block.
pub mod offset {
	pub const BUTTONS: usize = 0x0C;
	/// Left x, left y, right x, right y: one byte each, 128 = centre, 0 = left / up.
	pub const STICKS: usize = 0x10;
	pub const L2: usize = 0x14;
	pub const R2: usize = 0x15;
	/// Which of the four touch sets is valid: always 1.
	pub const TOUCH_SET: usize = 0x17;
	pub const TOUCH_COUNT: usize = 0x1C;
	/// The first finger; each takes [`TOUCH_POINT_LEN`] bytes: id @0, x (u16) @4, y (u16) @6.
	pub const TOUCH_POINTS: usize = 0x20;
	pub const TOUCH_POINT_LEN: usize = 8;
	pub const TOUCH_X: usize = 4;
	pub const TOUCH_Y: usize = 6;
	/// Quaternion x, y, z, w (f32 each).
	pub const ORIENTATION: usize = 0x78;
	/// Angular velocity x, y, z in rad/s (f32 each).
	pub const GYRO: usize = 0x88;
	/// Acceleration x, y, z in g (f32 each).
	pub const ACCEL: usize = 0x94;
}

/// The pad lying still on a table: no rotation, not turning, gravity along +y.
pub const REST_ORIENTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
pub const REST_GYRO: [f32; 3] = [0.0, 0.0, 0.0];
pub const REST_ACCEL: [f32; 3] = [0.0, 1.0, 0.0];

/// One finger on the touchpad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
	/// Stays the same while the finger is down; 7 bits.
	pub id: u8,
	/// 0.0 = left edge, 1.0 = right edge.
	pub x: f32,
	/// 0.0 = top edge, 1.0 = bottom edge.
	pub y: f32,
}

/// A whole controller state. Every [`VirtualPad::set_state`] replaces the previous one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PadState {
	/// [`buttons`] bits.
	pub buttons: u32,
	/// Left stick: -32768 = full left, 32767 = full right.
	pub lx: i16,
	/// Left stick: -32768 = full **up**, 32767 = full **down** (the console's sense; Pulsar's is the other way).
	pub ly: i16,
	pub rx: i16,
	pub ry: i16,
	/// Triggers, 0 = released, 255 = fully pulled.
	pub l2: u8,
	pub r2: u8,
	/// The fingers that are down. A lifted finger is simply `None`.
	pub touches: [Option<Touch>; MAX_TOUCHES],
	/// Angular velocity x, y, z in rad/s (the DualSense's axes); `None` = not turning.
	pub gyro: Option<[f32; 3]>,
	/// Acceleration x, y, z in g; `None` = at rest, gravity on +y.
	pub accel: Option<[f32; 3]>,
	/// Orientation as a unit quaternion x, y, z, w; `None` = level.
	pub orientation: Option<[f32; 4]>,
}

impl PadState {
	/// Nothing pressed, sticks centred, no finger, at rest.
	pub const NEUTRAL: Self = Self {
		buttons: 0,
		lx: 0,
		ly: 0,
		rx: 0,
		ry: 0,
		l2: 0,
		r2: 0,
		touches: [None; MAX_TOUCHES],
		gyro: None,
		accel: None,
		orientation: None,
	};
}

impl Default for PadState {
	fn default() -> Self {
		Self::NEUTRAL
	}
}

/// A stick axis as the console's byte: -32768 → 0, 0 → 128, 32767 → 255.
pub const fn stick_byte(value: i16) -> u8 {
	((value as i32 + 32768) >> 8) as u8
}

/// The inverse of [`stick_byte`] for a byte that came from a real pad: 128 → 0, and the byte survives a round trip.
pub const fn stick_from_byte(value: u8) -> i16 {
	((value as i32 - 128) * 256) as i16
}

/// A normalised 0..1 touch coordinate on the pad's scale. Written so that anything off the network, NaN included,
/// ends up in range.
fn touch_axis(value: f32, max: u16) -> u16 {
	if value.is_nan() || value <= 0.0 {
		return 0;
	}
	if value >= 1.0 {
		return max;
	}
	(value * max as f32 + 0.5) as u16
}

fn put_f32s(out: &mut [u8], values: &[f32]) {
	for (i, value) in values.iter().enumerate() {
		out[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
	}
}

fn all_finite(values: &[f32]) -> bool {
	values.iter().all(|v| v.is_finite())
}

/// Builds the console's state block from `state`.
///
/// - Button bits outside [`buttons::ALL`] are dropped; the digital L2 / R2 bits are added when the analog value is
///   at least [`TRIGGER_BUTTON_MIN`].
/// - Fingers are listed in order without gaps (the console knows a finger only by being listed).
/// - Motion that is missing or not finite becomes the rest value. A quaternion with negative `w` is negated (the
///   same rotation), as the console's reader may take the sign of `w` as a flag.
pub fn encode_state(state: &PadState, out: &mut [u8; STATE_LEN]) {
	out.fill(0);

	let mut pressed = state.buttons & buttons::ALL;
	if state.l2 >= TRIGGER_BUTTON_MIN {
		pressed |= buttons::L2;
	}
	if state.r2 >= TRIGGER_BUTTON_MIN {
		pressed |= buttons::R2;
	}
	out[offset::BUTTONS..offset::BUTTONS + 4].copy_from_slice(&pressed.to_le_bytes());

	out[offset::STICKS] = stick_byte(state.lx);
	out[offset::STICKS + 1] = stick_byte(state.ly);
	out[offset::STICKS + 2] = stick_byte(state.rx);
	out[offset::STICKS + 3] = stick_byte(state.ry);
	out[offset::L2] = state.l2;
	out[offset::R2] = state.r2;
	out[offset::TOUCH_SET] = 1;

	let mut count = 0usize;
	for touch in state.touches.iter().flatten() {
		let at = offset::TOUCH_POINTS + count * offset::TOUCH_POINT_LEN;
		out[at] = touch.id & 0x7F;
		out[at + offset::TOUCH_X..at + offset::TOUCH_X + 2]
			.copy_from_slice(&touch_axis(touch.x, TOUCH_MAX_X).to_le_bytes());
		out[at + offset::TOUCH_Y..at + offset::TOUCH_Y + 2]
			.copy_from_slice(&touch_axis(touch.y, TOUCH_MAX_Y).to_le_bytes());
		count += 1;
	}
	out[offset::TOUCH_COUNT] = count as u8;

	let orientation = match state.orientation {
		Some(q) if all_finite(&q) && q.iter().any(|v| *v != 0.0) => {
			if q[3] < 0.0 {
				[-q[0], -q[1], -q[2], -q[3]]
			} else {
				q
			}
		}
		_ => REST_ORIENTATION,
	};
	let gyro = state.gyro.filter(|v| all_finite(v)).unwrap_or(REST_GYRO);
	let accel = state.accel.filter(|v| all_finite(v)).unwrap_or(REST_ACCEL);
	put_f32s(
		&mut out[offset::ORIENTATION..offset::ORIENTATION + 16],
		&orientation,
	);
	put_f32s(&mut out[offset::GYRO..offset::GYRO + 12], &gyro);
	put_f32s(&mut out[offset::ACCEL..offset::ACCEL + 12], &accel);
}

/// Whom a new device is made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadUser {
	/// The profile in front on the console, else the first profile on it ([`user::default_user`]).
	Foreground,
	/// This user id. The console may still ask who uses the controller (spec 5.2); to seat a pad in a profile
	/// for certain, use [`VirtualPad::open_seated`].
	Id(u32),
	/// Nobody: the console shows "Who's using this controller?" for this device, to be answered from it.
	Ask,
}

impl PadUser {
	/// The user id that goes into the device's descriptor.
	pub fn resolve(self) -> Result<u32> {
		match self {
			Self::Foreground => user::default_user().ok_or(Error::NoUser),
			Self::Id(0) | Self::Id(hid::NO_USER) => Err(Error::Invalid("not a user id")),
			Self::Id(id) => Ok(id),
			Self::Ask => Ok(hid::NO_USER),
		}
	}
}

/// A DualSense the console believes is connected. Dropping it releases everything and removes it.
///
/// No timer is needed: a state stays in effect until the next one.
#[derive(Debug)]
pub struct VirtualPad {
	device: Device,
	user: u32,
	block: [u8; STATE_LEN],
	last_output: Option<PadOutput>,
}

impl VirtualPad {
	/// Adds the controller and puts it at rest. Depending on who else holds a controller, the console may ask
	/// "Who's using this controller?" and give games nothing from it until that is answered (spec 5.2).
	pub fn open(user: PadUser) -> Result<Self> {
		Self::add(user.resolve()?)
	}

	/// Adds the controller and seats it in `profile` at once, so the console never asks. `profile` must be signed
	/// in. If the bind fails the pad is removed again and the error returned: left alone it would get the question.
	pub fn open_seated(profile: u32, mbus: &Mbus) -> Result<Self> {
		if profile == 0 || profile == hid::NO_USER {
			return Err(Error::Invalid("not a user id"));
		}
		// The bus is still busy right after a removal, and a bind that loses that race leaves the question up.
		hid::settle_after_removal();
		let mut pad = Self::add_bare(profile)?;
		// At once, before the first state: the console decides about a new pad about 10 ms after the bus announces
		// it (spec order: add, bind, insert neutral).
		let bound = mbus.bind(pad.bus_id(), profile);
		// The first state goes in either way (an all-zero block is not neutral); a failed bind closes the pad.
		pad.set_state(&PadState::NEUTRAL)?;
		bound?;
		Ok(pad)
	}

	fn add(user: u32) -> Result<Self> {
		let mut pad = Self::add_bare(user)?;
		// An all-zero block is not neutral (sticks up-left, no gravity), so the first state goes in right away.
		pad.set_state(&PadState::NEUTRAL)?;
		Ok(pad)
	}

	fn add_bare(user: u32) -> Result<Self> {
		let device = Device::add(DeviceKind::Pad, user)?;
		Ok(Self {
			device,
			user,
			block: [0; STATE_LEN],
			last_output: None,
		})
	}

	/// The handle the console gave the device.
	pub fn handle(&self) -> u32 {
		self.device.handle()
	}

	/// The device's id on the system bus ([`Mbus`]): for a pad, its handle.
	pub fn bus_id(&self) -> u64 {
		self.device.handle() as u64
	}

	/// The user id in the pad's descriptor (`0xFFFF_FFFF` for [`PadUser::Ask`]).
	pub fn user(&self) -> u32 {
		self.user
	}

	/// Replaces the pad's whole state. One ioctl.
	pub fn set_state(&mut self, state: &PadState) -> Result<()> {
		encode_state(state, &mut self.block);
		self.device.insert_pad(&self.block)
	}

	/// Like [`set_state`](Self::set_state), but `raw_buttons` are ORed into the button word as is, past the
	/// [`buttons::ALL`] filter, and each `(offset, value)` of `bytes` overwrites that byte of the block: for console
	/// tests that look for the bits and fields nobody has mapped yet.
	pub fn set_state_probe(&mut self, state: &PadState, raw_buttons: u32, bytes: &[(usize, u8)]) -> Result<()> {
		encode_state(state, &mut self.block);
		let at = offset::BUTTONS;
		let word = u32::from_le_bytes(self.block[at..at + 4].try_into().unwrap()) | raw_buttons;
		self.block[at..at + 4].copy_from_slice(&word.to_le_bytes());
		for &(off, v) in bytes {
			if let Some(b) = self.block.get_mut(off) {
				*b = v;
			}
		}
		self.device.insert_pad(&self.block)
	}

	/// Releases every button, centres the sticks, lifts the fingers and puts motion at rest.
	pub fn neutral(&mut self) -> Result<()> {
		self.set_state(&PadState::NEUTRAL)
	}

	/// What the system and the game want from this controller right now. One ioctl.
	pub fn read_output_now(&self) -> Result<PadOutput> {
		Ok(PadOutput::from_fields(&self.device.read_output()?))
	}

	/// [`read_output_now`](Self::read_output_now), but `None` while nothing changed since the last call. Meant to be
	/// polled every 10 ms, as the console's own Remote Play does.
	pub fn read_output(&mut self) -> Result<Option<PadOutput>> {
		let now = self.read_output_now()?;
		if self.last_output == Some(now) {
			return Ok(None);
		}
		self.last_output = Some(now);
		Ok(Some(now))
	}

	/// The kernel's info block for the pad (0xA8 bytes): vendor / product id at 0x10 / 0x12, capabilities at 0x84
	/// (bit 0 = motion), touch resolution at 0xA0 / 0xA2.
	///
	/// # Safety
	///
	/// The request and the block's size are known from a disassembly of firmware 13.00 only; no reference project
	/// ever ran it. The kernel gets 0x400 bytes of room, but what it does with the request on another firmware is
	/// unknown. Diagnostic use in a throwaway payload only.
	pub unsafe fn read_info(&self) -> Result<[u8; STATE_LEN]> {
		self.device.read_info()
	}

	/// The info block of another device by its handle (a real controller, to compare with this one).
	///
	/// # Safety
	///
	/// As [`read_info`](Self::read_info), with a handle that may name nothing (the kernel then refuses).
	pub unsafe fn read_info_of(&self, handle: u32) -> Result<[u8; STATE_LEN]> {
		self.device.read_info_of(handle)
	}

	/// Puts the pad at rest and removes it, reporting what the console said. Dropping does the same silently.
	pub fn close(mut self) -> Result<()> {
		let rested = self.neutral();
		let removed = self.device.delete();
		rested.and(removed)
	}
}

impl Drop for VirtualPad {
	fn drop(&mut self) {
		// Nothing may stay held when the pad goes; the device removes itself after this.
		let _ = self.neutral();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn encoded(state: &PadState) -> [u8; STATE_LEN] {
		// Start from garbage: the encoder has to clear what it does not write.
		let mut block = [0xEE; STATE_LEN];
		encode_state(state, &mut block);
		block
	}

	fn f32_at(block: &[u8], at: usize) -> f32 {
		f32::from_le_bytes(block[at..at + 4].try_into().unwrap())
	}

	fn u16_at(block: &[u8], at: usize) -> u16 {
		u16::from_le_bytes(block[at..at + 2].try_into().unwrap())
	}

	#[test]
	fn block_is_a8_bytes() {
		assert_eq!(STATE_LEN, 0xA8);
	}

	#[test]
	fn neutral_block() {
		let block = encoded(&PadState::NEUTRAL);
		let mut expected = [0u8; STATE_LEN];
		expected[0x10..0x14].fill(128);
		expected[0x17] = 1;
		expected[0x84..0x88].copy_from_slice(&1.0f32.to_le_bytes()); // quaternion w
		expected[0x98..0x9C].copy_from_slice(&1.0f32.to_le_bytes()); // gravity on y
		assert_eq!(block, expected);
	}

	#[test]
	fn buttons_sticks_triggers_offsets() {
		let state = PadState {
			buttons: buttons::CROSS | buttons::UP | buttons::PS | buttons::TOUCHPAD,
			lx: -32768,
			ly: 32767,
			rx: 0,
			ry: 256,
			l2: 7,
			r2: 200,
			..PadState::NEUTRAL
		};
		let block = encoded(&state);
		assert!(block[..0x0C].iter().all(|&b| b == 0), "header stays zero");
		// R2 is pulled far enough for its digital bit, L2 (7) is not.
		assert_eq!(
			u32::from_le_bytes(block[0x0C..0x10].try_into().unwrap()),
			0x0000_4000 | 0x0000_0010 | 0x0001_0000 | 0x0010_0000 | 0x0000_0200
		);
		assert_eq!(&block[0x10..0x14], &[0, 255, 128, 129]);
		assert_eq!(block[0x14], 7);
		assert_eq!(block[0x15], 200);
		assert_eq!(block[0x16], 0);
		assert_eq!(block[0x17], 1);
	}

	#[test]
	fn every_button_bit() {
		let table = [
			(buttons::CREATE, 0x1u32),
			(buttons::L3, 0x2),
			(buttons::R3, 0x4),
			(buttons::OPTIONS, 0x8),
			(buttons::UP, 0x10),
			(buttons::RIGHT, 0x20),
			(buttons::DOWN, 0x40),
			(buttons::LEFT, 0x80),
			(buttons::L2, 0x100),
			(buttons::R2, 0x200),
			(buttons::L1, 0x400),
			(buttons::R1, 0x800),
			(buttons::TRIANGLE, 0x1000),
			(buttons::CIRCLE, 0x2000),
			(buttons::CROSS, 0x4000),
			(buttons::SQUARE, 0x8000),
			(buttons::PS, 0x1_0000),
			(buttons::TOUCHPAD, 0x10_0000),
			(buttons::MUTE, 0x20_0000),
		];
		let mut all = 0;
		for (bit, value) in table {
			assert_eq!(bit, value);
			let block = encoded(&PadState {
				buttons: bit,
				..PadState::NEUTRAL
			});
			assert_eq!(
				u32::from_le_bytes(block[0x0C..0x10].try_into().unwrap()),
				value
			);
			all |= bit;
		}
		assert_eq!(all, buttons::ALL);
		assert_eq!(buttons::MENU, 0x1_0001);
	}

	#[test]
	fn unknown_button_bits_are_dropped() {
		let block = encoded(&PadState {
			buttons: 0x8000_0000 | 0x0002_0000 | buttons::SQUARE,
			..PadState::NEUTRAL
		});
		assert_eq!(
			u32::from_le_bytes(block[0x0C..0x10].try_into().unwrap()),
			buttons::SQUARE
		);
	}

	#[test]
	fn trigger_digital_bits_follow_the_analog_value() {
		for (value, pressed) in [(0u8, false), (7, false), (8, true), (255, true)] {
			let block = encoded(&PadState {
				l2: value,
				r2: value,
				..PadState::NEUTRAL
			});
			let bits = u32::from_le_bytes(block[0x0C..0x10].try_into().unwrap());
			assert_eq!(bits & buttons::L2 != 0, pressed, "L2 at {value}");
			assert_eq!(bits & buttons::R2 != 0, pressed, "R2 at {value}");
		}
		// A client that only has the digital bit keeps it.
		let block = encoded(&PadState {
			buttons: buttons::L2,
			..PadState::NEUTRAL
		});
		assert_eq!(
			u32::from_le_bytes(block[0x0C..0x10].try_into().unwrap()),
			buttons::L2
		);
	}

	#[test]
	fn stick_bytes() {
		assert_eq!(stick_byte(i16::MIN), 0);
		assert_eq!(stick_byte(-1), 127);
		assert_eq!(stick_byte(0), 128);
		assert_eq!(stick_byte(255), 128);
		assert_eq!(stick_byte(256), 129);
		assert_eq!(stick_byte(i16::MAX), 255);
		for byte in 0..=255u8 {
			assert_eq!(stick_byte(stick_from_byte(byte)), byte);
		}
		assert_eq!(stick_from_byte(128), 0);
	}

	#[test]
	fn touch_points() {
		let state = PadState {
			touches: [
				Some(Touch {
					id: 0x11,
					x: 0.5,
					y: 0.5,
				}),
				Some(Touch {
					id: 0x92,
					x: 0.75,
					y: 0.25,
				}),
			],
			..PadState::NEUTRAL
		};
		let block = encoded(&state);
		assert_eq!(block[0x1C], 2);
		assert_eq!(block[0x20], 0x11);
		// The spec's read-back on a console: 0.5/0.5 -> 960/540, 0.75/0.25 -> 1439/270.
		assert_eq!((u16_at(&block, 0x24), u16_at(&block, 0x26)), (960, 540));
		assert_eq!(block[0x28], 0x12, "the id is 7 bits");
		assert_eq!((u16_at(&block, 0x2C), u16_at(&block, 0x2E)), (1439, 270));
		assert!(
			block[0x30..0x78].iter().all(|&b| b == 0),
			"touch sets 2 to 4 are never written"
		);
		assert_eq!(block[0x18..0x1C], [0; 4]);

		let quarter = encoded(&PadState {
			touches: [
				Some(Touch {
					id: 1,
					x: 0.25,
					y: 0.75,
				}),
				None,
			],
			..PadState::NEUTRAL
		});
		assert_eq!((u16_at(&quarter, 0x24), u16_at(&quarter, 0x26)), (480, 809));
	}

	#[test]
	fn a_lifted_first_finger_leaves_no_gap() {
		let state = PadState {
			touches: [
				None,
				Some(Touch {
					id: 5,
					x: 1.0,
					y: 1.0,
				}),
			],
			..PadState::NEUTRAL
		};
		let block = encoded(&state);
		assert_eq!(block[0x1C], 1);
		assert_eq!(block[0x20], 5);
		assert_eq!((u16_at(&block, 0x24), u16_at(&block, 0x26)), (1919, 1079));
		assert_eq!(&block[0x28..0x30], &[0; 8]);
	}

	#[test]
	fn touch_coordinates_stay_in_range() {
		for (value, x, y) in [
			(-1.0f32, 0u16, 0u16),
			(0.0, 0, 0),
			(1.0, 1919, 1079),
			(7.5, 1919, 1079),
			(f32::NAN, 0, 0),
			(f32::INFINITY, 1919, 1079),
			(f32::NEG_INFINITY, 0, 0),
		] {
			let block = encoded(&PadState {
				touches: [
					Some(Touch {
						id: 0,
						x: value,
						y: value,
					}),
					None,
				],
				..PadState::NEUTRAL
			});
			assert_eq!(
				(u16_at(&block, 0x24), u16_at(&block, 0x26)),
				(x, y),
				"{value}"
			);
		}
	}

	#[test]
	fn motion_offsets_and_order() {
		let state = PadState {
			gyro: Some([1.0, 2.0, 3.0]),
			accel: Some([0.1, 0.9, 0.2]),
			orientation: Some([0.5, 0.5, 0.5, 0.5]),
			..PadState::NEUTRAL
		};
		let block = encoded(&state);
		// Orientation, then angular velocity, then acceleration (not the order of the public ScePadData).
		assert_eq!(
			[0x78, 0x7C, 0x80, 0x84].map(|at| f32_at(&block, at)),
			[0.5, 0.5, 0.5, 0.5]
		);
		assert_eq!(
			[0x88, 0x8C, 0x90].map(|at| f32_at(&block, at)),
			[1.0, 2.0, 3.0]
		);
		assert_eq!(
			[0x94, 0x98, 0x9C].map(|at| f32_at(&block, at)),
			[0.1, 0.9, 0.2]
		);
		assert_eq!(&block[0xA0..0xA8], &[0; 8]);
	}

	#[test]
	fn bad_motion_falls_back_to_rest() {
		let state = PadState {
			gyro: Some([f32::NAN, 0.0, 0.0]),
			accel: Some([0.0, f32::INFINITY, 0.0]),
			orientation: Some([0.0, 0.0, 0.0, 0.0]),
			..PadState::NEUTRAL
		};
		assert_eq!(encoded(&state), encoded(&PadState::NEUTRAL));
		let nan = PadState {
			orientation: Some([f32::NAN, 0.0, 0.0, 1.0]),
			..PadState::NEUTRAL
		};
		assert_eq!(encoded(&nan), encoded(&PadState::NEUTRAL));
	}

	#[test]
	fn quaternion_keeps_w_positive() {
		let block = encoded(&PadState {
			orientation: Some([0.1, -0.2, 0.3, -0.9]),
			..PadState::NEUTRAL
		});
		assert_eq!(
			[0x78, 0x7C, 0x80, 0x84].map(|at| f32_at(&block, at)),
			[-0.1, 0.2, -0.3, 0.9]
		);
	}

	#[test]
	fn users() {
		assert_eq!(PadUser::Ask.resolve(), Ok(0xFFFF_FFFF));
		assert_eq!(PadUser::Id(0x1000_0001).resolve(), Ok(0x1000_0001));
		assert!(PadUser::Id(0).resolve().is_err());
		assert!(PadUser::Id(0xFFFF_FFFF).resolve().is_err());
	}

	#[test]
	fn no_console_here() {
		if cfg!(not(target_os = "freebsd")) {
			assert_eq!(VirtualPad::open(PadUser::Ask).unwrap_err(), Error::NotPs5);
			assert_eq!(
				VirtualPad::open(PadUser::Foreground).unwrap_err(),
				Error::NoUser
			);
		}
	}
}
