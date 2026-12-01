//! Pulsar's input events → the console's devices (spec chapter 10). Cargo feature `pulsar`.
//!
//! [`Mapper`] holds what has to be remembered between events (held keys and buttons, fractions of a pixel, the last
//! absolute pointer position) and turns each [`InputEvent`] into one [`Action`] for the host to carry out on its
//! [`VirtualPad`](crate::VirtualPad)s, [`VirtualKeyboard`](crate::VirtualKeyboard) and
//! [`VirtualMouse`](crate::VirtualMouse). It never touches the console itself, so it runs anywhere.

use pulsar_core::input::{button, mouse_button as wire_button, GamepadState};
use pulsar_core::service::{DataMsg, InputEvent};

use crate::ds5;
use crate::kbm::{mouse_button, Carry, KeyboardState, MouseInput};
use crate::keymap::{char_to_key, evdev_to_hid};
use crate::output::PadOutput;
use crate::pad::{buttons, PadState};

/// The console takes four controllers; Pulsar's slots 0..=3 map onto them.
pub const MAX_PADS: u8 = 4;
/// Pulsar's scroll unit: 100 browser pixels are one wheel notch.
pub const SCROLL_PX_PER_NOTCH: f64 = 100.0;
/// The surface an absolute pointer (0..1) is spread over when it is turned into relative mouse movement.
pub const POINTER_AREA: (f64, f64) = (1920.0, 1080.0);

/// Pulsar's button bits as the console's.
pub fn pad_buttons(pulsar: u32) -> u32 {
	const TABLE: [(u32, u32); 15] = [
		(button::A, buttons::CROSS),
		(button::B, buttons::CIRCLE),
		(button::X, buttons::SQUARE),
		(button::Y, buttons::TRIANGLE),
		(button::LB, buttons::L1),
		(button::RB, buttons::R1),
		(button::BACK, buttons::CREATE),
		(button::START, buttons::OPTIONS),
		(button::GUIDE, buttons::PS),
		(button::L3, buttons::L3),
		(button::R3, buttons::R3),
		(button::DPAD_UP, buttons::UP),
		(button::DPAD_DOWN, buttons::DOWN),
		(button::DPAD_LEFT, buttons::LEFT),
		(button::DPAD_RIGHT, buttons::RIGHT),
	];
	TABLE
		.iter()
		.filter(|(from, _)| pulsar & from != 0)
		.fold(0, |bits, (_, to)| bits | to)
}

/// A Pulsar controller state as a [`PadState`]. Pulsar's sticks have +y up, the console's +y down. The touchpad
/// and motion stay at rest: a normalised state has neither.
pub fn pad_state(state: &GamepadState) -> PadState {
	PadState {
		buttons: pad_buttons(state.buttons),
		lx: state.left_x,
		ly: state.left_y.saturating_neg(),
		rx: state.right_x,
		ry: state.right_y.saturating_neg(),
		l2: state.left_trigger,
		r2: state.right_trigger,
		..PadState::NEUTRAL
	}
}

/// The console's bit for one of Pulsar's mouse button ids; `None` for ids it does not know.
pub fn mouse_button_bit(id: u8) -> Option<u8> {
	Some(match id {
		wire_button::LEFT => mouse_button::LEFT,
		wire_button::RIGHT => mouse_button::RIGHT,
		wire_button::MIDDLE => mouse_button::MIDDLE,
		wire_button::BACK => mouse_button::BACK,
		wire_button::FORWARD => mouse_button::FORWARD,
		_ => return None,
	})
}

/// What the host has to do for one event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
	/// Nothing: the event has no place on the console, or changed nothing.
	None,
	/// The whole state of the controller in `slot` (0..=3): `VirtualPad::set_state`, opening the pad first if the
	/// slot has none.
	Pad { slot: u8, state: PadState },
	/// The controller in `slot` is gone: drop its `VirtualPad`.
	PadGone { slot: u8 },
	/// The keyboard's whole state after a key went down or came up: `VirtualKeyboard::set_keys(keys(),
	/// modifiers())`. A release must not go out sooner than `kbm::MIN_HOLD` after its press.
	Keyboard(KeyboardState),
	/// Type one character: press `usage` (with left Shift when `shift`) on top of what is held, keep it down for
	/// `kbm::MIN_HOLD`, release it.
	Type { usage: u8, shift: bool },
	/// Mouse movement, wheel steps and the buttons held now: `VirtualMouse::input`.
	Mouse(MouseInput),
}

/// Turns Pulsar's events into [`Action`]s. One per client session.
#[derive(Clone, Debug)]
pub struct Mapper {
	keyboard: KeyboardState,
	buttons: u8,
	x: Carry,
	y: Carry,
	wheel: Carry,
	tilt: Carry,
	pointer: Option<(f64, f64)>,
	area: (f64, f64),
}

impl Default for Mapper {
	fn default() -> Self {
		Self::new()
	}
}

impl Mapper {
	pub fn new() -> Self {
		Self::with_pointer_area(POINTER_AREA.0, POINTER_AREA.1)
	}

	/// A mapper whose absolute pointer covers `width` × `height` mouse units instead of [`POINTER_AREA`].
	pub fn with_pointer_area(width: f64, height: f64) -> Self {
		Self {
			keyboard: KeyboardState::new(),
			buttons: 0,
			x: Carry::default(),
			y: Carry::default(),
			wheel: Carry::default(),
			tilt: Carry::default(),
			pointer: None,
			area: (width, height),
		}
	}

	/// The keys the client holds.
	pub fn keyboard(&self) -> &KeyboardState {
		&self.keyboard
	}

	/// The mouse buttons the client holds.
	pub fn mouse_buttons(&self) -> u8 {
		self.buttons
	}

	/// Forgets everything held (the session ended, or the client let go of control). The host releases the
	/// devices itself: `release_all`, `set_buttons(0)`, `neutral`.
	pub fn reset(&mut self) {
		*self = Self::with_pointer_area(self.area.0, self.area.1);
	}

	fn moved(&mut self, dx: f64, dy: f64) -> Action {
		let (dx, dy) = (self.x.take(dx), self.y.take(dy));
		if dx == 0 && dy == 0 {
			return Action::None;
		}
		Action::Mouse(MouseInput {
			dx,
			dy,
			buttons: self.buttons,
			wheel: 0,
			tilt: 0,
		})
	}

	/// The action for one event.
	pub fn apply(&mut self, event: &InputEvent) -> Action {
		match *event {
			InputEvent::Gamepad(state) => Action::Pad {
				slot: 0,
				state: pad_state(&state),
			},
			InputEvent::GamepadSlot { slot, state, .. } if slot < MAX_PADS => Action::Pad {
				slot,
				state: pad_state(&state),
			},
			InputEvent::Ds5Input { slot, report } if slot < MAX_PADS => Action::Pad {
				slot,
				state: ds5::pad_state_from_report(&report.0),
			},
			InputEvent::GamepadDisconnect { slot } if slot < MAX_PADS => Action::PadGone { slot },
			InputEvent::Key { code, down } => match evdev_to_hid(code) {
				Some(key) if self.keyboard.set(key, down) => Action::Keyboard(self.keyboard),
				_ => Action::None,
			},
			InputEvent::Char(c) => match char_to_key(c) {
				Some((usage, shift)) => Action::Type { usage, shift },
				None => Action::None,
			},
			InputEvent::PointerRelative { dx, dy } => {
				// A stale absolute position would turn the next absolute event into a jump.
				self.pointer = None;
				self.moved(dx, dy)
			}
			InputEvent::PointerMotion { x, y } => {
				if !x.is_finite() || !y.is_finite() {
					return Action::None;
				}
				let now = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
				// The console's mouse is relative only: the first position is just where the pointer starts.
				match self.pointer.replace(now) {
					Some(last) => self.moved(
						(now.0 - last.0) * self.area.0,
						(now.1 - last.1) * self.area.1,
					),
					None => Action::None,
				}
			}
			InputEvent::PointerButton { button, down } => {
				let Some(bit) = mouse_button_bit(button) else {
					return Action::None;
				};
				let held = if down {
					self.buttons | bit
				} else {
					self.buttons & !bit
				};
				if held == self.buttons {
					return Action::None;
				}
				self.buttons = held;
				Action::Mouse(MouseInput {
					buttons: held,
					..MouseInput::default()
				})
			}
			InputEvent::Scroll { dx, dy } => {
				// Pulsar: +dy scrolls down. The console's wheel: +1 is up.
				let wheel = self.wheel.take(-dy / SCROLL_PX_PER_NOTCH);
				let tilt = self.tilt.take(dx / SCROLL_PX_PER_NOTCH);
				if wheel == 0 && tilt == 0 {
					return Action::None;
				}
				Action::Mouse(MouseInput {
					dx: 0,
					dy: 0,
					buttons: self.buttons,
					wheel,
					tilt,
				})
			}
			// Pads beyond the fourth, and what the console has no device for: pinch, pen, screen touch,
			// touchpad gestures.
			_ => Action::None,
		}
	}
}

/// The classic rumble of a pad's output as Pulsar's message to the client that owns `slot`.
pub fn rumble_msg(slot: u8, output: &PadOutput) -> DataMsg {
	DataMsg::Rumble {
		slot,
		large: output.motor_large,
		small: output.motor_small,
	}
}

/// A pad's whole output (rumble, trigger effects, light bar) for a client whose controller is a DualSense, with the
/// mute button's light on while `mic_muted`. The console does not put its mic mute in the virtual pad's output
/// (none of the 12 fields changes when it toggles, 13.60): the host tracks it from the mute presses it passes on.
pub fn ds5_output_msg(slot: u8, output: &PadOutput, mic_muted: bool) -> DataMsg {
	/// Set-state byte 1, bit 0: the mute light field is valid; byte 8: the mute light (0 off, 1 on).
	const MUTE_LIGHT_VALID: u8 = 0x01;
	const MUTE_LIGHT: usize = 8;
	let mut report = output.to_ds5_set_state();
	report[1] |= MUTE_LIGHT_VALID;
	report[MUTE_LIGHT] = u8::from(mic_muted);
	DataMsg::Ds5Output {
		slot,
		report: report.to_vec(),
	}
}

#[cfg(test)]
mod tests {
	use pulsar_core::input::ds5::report::SetState;
	use pulsar_core::input::ds5::virtual_pad::usb_input_from_state;
	use pulsar_core::input::ds5::wire::Ds5Report;
	use pulsar_core::input::keytables::CLIENT_KEYS;
	use pulsar_core::input::{EmulationTarget, GamepadKind};

	use super::*;
	use crate::keymap::{modifier, Key};
	use crate::output::trigger_mode;
	use crate::pad::{encode_state, STATE_LEN};

	fn block(state: &PadState) -> [u8; STATE_LEN] {
		let mut out = [0u8; STATE_LEN];
		encode_state(state, &mut out);
		out
	}

	#[test]
	fn every_pulsar_button() {
		let table = [
			(button::A, 0x4000u32),
			(button::B, 0x2000),
			(button::X, 0x8000),
			(button::Y, 0x1000),
			(button::LB, 0x400),
			(button::RB, 0x800),
			(button::BACK, 0x1),
			(button::START, 0x8),
			(button::GUIDE, 0x1_0000),
			(button::L3, 0x2),
			(button::R3, 0x4),
			(button::DPAD_UP, 0x10),
			(button::DPAD_DOWN, 0x40),
			(button::DPAD_LEFT, 0x80),
			(button::DPAD_RIGHT, 0x20),
		];
		let mut all = 0;
		for (from, to) in table {
			assert_eq!(pad_buttons(from), to, "{from:#x}");
			all |= from;
		}
		assert_eq!(all, 0x7FFF, "every bit Pulsar defines");
		assert_eq!(
			pad_buttons(all),
			buttons::ALL & !(buttons::L2 | buttons::R2 | buttons::TOUCHPAD | buttons::MUTE)
		);
		assert_eq!(pad_buttons(0xFFFF_8000), 0, "bits Pulsar does not define");
	}

	#[test]
	fn sticks_flip_y_and_triggers_pass() {
		let state = GamepadState {
			buttons: button::A,
			left_x: i16::MIN,
			left_y: i16::MAX, // full up
			right_x: i16::MAX,
			right_y: i16::MIN, // full down
			left_trigger: 255,
			right_trigger: 3,
		};
		let out = block(&pad_state(&state));
		assert_eq!(&out[0x10..0x14], &[0, 0, 255, 255]);
		assert_eq!((out[0x14], out[0x15]), (255, 3));
		// Cross, plus the digital L2 the pulled trigger implies.
		assert_eq!(
			u32::from_le_bytes(out[0x0C..0x10].try_into().unwrap()),
			0x4000 | 0x100
		);
		assert_eq!(
			block(&pad_state(&GamepadState::default())),
			block(&PadState::NEUTRAL)
		);
	}

	#[test]
	fn agrees_with_pulsars_own_dualsense_report() {
		// pulsar-core builds a DualSense report from a normalised state for its Windows host; read back through
		// this crate's report parser it has to give the same buttons, sticks and triggers as the direct mapping.
		let mut state = GamepadState::default();
		for (buttons, lx, ly, lt) in [
			(
				button::A | button::DPAD_UP | button::DPAD_RIGHT,
				1234i16,
				-4321i16,
				0u8,
			),
			(
				button::B | button::X | button::Y | button::LB | button::RB,
				i16::MIN,
				i16::MAX,
				255,
			),
			(
				button::BACK | button::START | button::GUIDE | button::L3 | button::R3,
				i16::MAX,
				i16::MIN,
				200,
			),
			(button::DPAD_DOWN | button::DPAD_LEFT, 0, 0, 0),
			(button::DPAD_LEFT, -1, 1, 9),
		] {
			state.buttons = buttons;
			state.left_x = lx;
			state.left_y = ly;
			state.right_x = ly;
			state.right_y = lx;
			state.left_trigger = lt;
			state.right_trigger = lt;
			let usb = usb_input_from_state(&state, 0, 0);
			let report = Ds5Report::from_usb_input(&usb).unwrap();
			let direct = block(&pad_state(&state));
			let via_report = block(&ds5::pad_state_from_report(&report.0));
			assert_eq!(direct[..0x78], via_report[..0x78], "{state:?}");
		}
	}

	#[test]
	fn gamepad_events() {
		let mut mapper = Mapper::new();
		let state = GamepadState {
			buttons: button::GUIDE,
			..Default::default()
		};
		let expected = pad_state(&state);
		assert_eq!(expected.buttons, buttons::PS);
		assert_eq!(
			mapper.apply(&InputEvent::Gamepad(state)),
			Action::Pad {
				slot: 0,
				state: expected
			}
		);
		let slotted = |slot| InputEvent::GamepadSlot {
			slot,
			kind: GamepadKind::Xbox,
			target: EmulationTarget::Auto,
			state,
		};
		assert_eq!(
			mapper.apply(&slotted(3)),
			Action::Pad {
				slot: 3,
				state: expected
			}
		);
		assert_eq!(
			mapper.apply(&slotted(4)),
			Action::None,
			"the console has four controllers"
		);
		assert_eq!(
			mapper.apply(&InputEvent::GamepadDisconnect { slot: 2 }),
			Action::PadGone { slot: 2 }
		);
		assert_eq!(
			mapper.apply(&InputEvent::GamepadDisconnect { slot: 9 }),
			Action::None
		);
	}

	#[test]
	fn raw_dualsense_events() {
		let mut usb = [0u8; 64];
		usb[0] = 0x01;
		usb[1..5].fill(0x80);
		usb[8] = 0x28; // hat released, Cross
		usb[10] = 0x03; // PS + touchpad click
		usb[33] = 0x01; // finger 1 down at 0, 0
		usb[37] = 0x80;
		let report = Ds5Report::from_usb_input(&usb).unwrap();
		let mut mapper = Mapper::new();
		let Action::Pad { slot: 1, state } =
			mapper.apply(&InputEvent::Ds5Input { slot: 1, report })
		else {
			panic!("not a pad action")
		};
		assert_eq!(
			state.buttons,
			buttons::CROSS | buttons::PS | buttons::TOUCHPAD
		);
		assert_eq!(state.touches[0].map(|t| t.id), Some(1));
		assert_eq!(state.touches[1], None);
		assert_eq!(
			mapper.apply(&InputEvent::Ds5Input { slot: 4, report }),
			Action::None
		);
	}

	#[test]
	fn every_key_a_client_can_send_reaches_the_keyboard() {
		let mut mapper = Mapper::new();
		for &code in CLIENT_KEYS {
			let down = mapper.apply(&InputEvent::Key {
				code: code as u32,
				down: true,
			});
			assert!(
				matches!(down, Action::Keyboard(_)),
				"evdev {code} down: {down:?}"
			);
			let up = mapper.apply(&InputEvent::Key {
				code: code as u32,
				down: false,
			});
			assert!(
				matches!(up, Action::Keyboard(state) if state.is_empty()),
				"evdev {code} up: {up:?}"
			);
		}
	}

	#[test]
	fn key_events() {
		let mut mapper = Mapper::new();
		let key = |code, down| InputEvent::Key { code, down };
		let Action::Keyboard(state) = mapper.apply(&key(42, true)) else {
			panic!()
		}; // left Shift
		assert_eq!(
			(state.modifiers(), state.keys()),
			(modifier::LEFT_SHIFT, &[][..])
		);
		let Action::Keyboard(state) = mapper.apply(&key(30, true)) else {
			panic!()
		}; // A
		assert_eq!(
			(state.modifiers(), state.keys()),
			(modifier::LEFT_SHIFT, &[0x04u16][..])
		);
		assert_eq!(
			mapper.apply(&key(30, true)),
			Action::None,
			"the client's key repeat"
		);
		assert_eq!(
			mapper.apply(&key(0x110, true)),
			Action::None,
			"a mouse button's code is no key"
		);
		let Action::Keyboard(state) = mapper.apply(&key(42, false)) else {
			panic!()
		};
		assert_eq!((state.modifiers(), state.keys()), (0, &[0x04u16][..]));
		assert_eq!(mapper.keyboard().keys(), &[0x04]);
		mapper.reset();
		assert!(mapper.keyboard().is_empty());
		assert_eq!(evdev_to_hid(30), Some(Key::Usage(0x04)));
	}

	#[test]
	fn characters_are_typed() {
		let mut mapper = Mapper::new();
		assert_eq!(
			mapper.apply(&InputEvent::Char('a')),
			Action::Type {
				usage: 0x04,
				shift: false
			}
		);
		assert_eq!(
			mapper.apply(&InputEvent::Char('A')),
			Action::Type {
				usage: 0x04,
				shift: true
			}
		);
		assert_eq!(mapper.apply(&InputEvent::Char('ş')), Action::None);
	}

	#[test]
	fn relative_motion_keeps_fractions() {
		let mut mapper = Mapper::new();
		let rel = |dx, dy| InputEvent::PointerRelative { dx, dy };
		assert_eq!(mapper.apply(&rel(0.4, 0.0)), Action::None);
		assert_eq!(mapper.apply(&rel(0.4, 0.0)), Action::None);
		assert_eq!(
			mapper.apply(&rel(0.4, -3.0)),
			Action::Mouse(MouseInput {
				dx: 1,
				dy: -3,
				..Default::default()
			})
		);
		assert_eq!(
			mapper.apply(&rel(f64::NAN, 2.0)),
			Action::Mouse(MouseInput {
				dy: 2,
				..Default::default()
			})
		);
	}

	#[test]
	fn an_absolute_pointer_becomes_relative() {
		let mut mapper = Mapper::new();
		let abs = |x, y| InputEvent::PointerMotion { x, y };
		assert_eq!(
			mapper.apply(&abs(0.5, 0.5)),
			Action::None,
			"the first position is only the start"
		);
		assert_eq!(
			mapper.apply(&abs(0.75, 0.25)),
			Action::Mouse(MouseInput {
				dx: 480,
				dy: -270,
				..Default::default()
			})
		);
		assert_eq!(mapper.apply(&abs(0.75, 0.25)), Action::None);
		assert_eq!(
			mapper.apply(&abs(2.0, -1.0)),
			Action::Mouse(MouseInput {
				dx: 480,
				dy: -270,
				..Default::default()
			})
		);
		assert_eq!(mapper.apply(&abs(f64::NAN, 0.0)), Action::None);
		// Relative motion in between makes the next absolute position a new start.
		assert!(matches!(
			mapper.apply(&InputEvent::PointerRelative { dx: 5.0, dy: 0.0 }),
			Action::Mouse(_)
		));
		assert_eq!(mapper.apply(&abs(0.0, 0.0)), Action::None);
		let mut small = Mapper::with_pointer_area(100.0, 50.0);
		small.apply(&abs(0.0, 0.0));
		assert_eq!(
			small.apply(&abs(1.0, 1.0)),
			Action::Mouse(MouseInput {
				dx: 100,
				dy: 50,
				..Default::default()
			})
		);
	}

	#[test]
	fn mouse_buttons() {
		let mut mapper = Mapper::new();
		let press = |button, down| InputEvent::PointerButton { button, down };
		for (id, bit) in [(0u8, 0x01u8), (1, 0x02), (2, 0x04), (3, 0x08), (4, 0x10)] {
			assert_eq!(mouse_button_bit(id), Some(bit));
		}
		assert_eq!(mouse_button_bit(5), None);
		assert_eq!(
			mapper.apply(&press(0, true)),
			Action::Mouse(MouseInput {
				buttons: 0x01,
				..Default::default()
			})
		);
		assert_eq!(mapper.apply(&press(0, true)), Action::None);
		assert_eq!(
			mapper.apply(&press(1, true)),
			Action::Mouse(MouseInput {
				buttons: 0x03,
				..Default::default()
			})
		);
		assert_eq!(
			mapper.apply(&press(9, true)),
			Action::None,
			"an id the console has no button for"
		);
		// A drag carries the held buttons.
		assert_eq!(
			mapper.apply(&InputEvent::PointerRelative { dx: 2.0, dy: 2.0 }),
			Action::Mouse(MouseInput {
				dx: 2,
				dy: 2,
				buttons: 0x03,
				..Default::default()
			})
		);
		assert_eq!(
			mapper.apply(&press(0, false)),
			Action::Mouse(MouseInput {
				buttons: 0x02,
				..Default::default()
			})
		);
		assert_eq!(
			mapper.apply(&press(4, false)),
			Action::None,
			"a release of a button that is not held"
		);
		assert_eq!(mapper.mouse_buttons(), 0x02);
	}

	#[test]
	fn scrolling() {
		let mut mapper = Mapper::new();
		let scroll = |dx, dy| InputEvent::Scroll { dx, dy };
		// One notch down in Pulsar's unit is one step down on the console's wheel, where up is positive.
		assert_eq!(
			mapper.apply(&scroll(0.0, 100.0)),
			Action::Mouse(MouseInput {
				wheel: -1,
				..Default::default()
			})
		);
		assert_eq!(
			mapper.apply(&scroll(0.0, -250.0)),
			Action::Mouse(MouseInput {
				wheel: 2,
				..Default::default()
			})
		);
		assert_eq!(
			mapper.apply(&scroll(0.0, -50.0)),
			Action::Mouse(MouseInput {
				wheel: 1,
				..Default::default()
			})
		);
		assert_eq!(
			mapper.apply(&scroll(30.0, 0.0)),
			Action::None,
			"a touchpad's small steps add up first"
		);
		assert_eq!(mapper.apply(&scroll(30.0, 0.0)), Action::None);
		assert_eq!(
			mapper.apply(&scroll(40.0, 0.0)),
			Action::Mouse(MouseInput {
				tilt: 1,
				..Default::default()
			})
		);
	}

	#[test]
	fn events_without_a_device_do_nothing() {
		let mut mapper = Mapper::new();
		assert_eq!(
			mapper.apply(&InputEvent::Pinch {
				phase: 1,
				scale: 1.5
			}),
			Action::None
		);
		assert_eq!(
			mapper.apply(&InputEvent::Pen(Default::default())),
			Action::None
		);
		assert_eq!(
			mapper.apply(&InputEvent::Touch(Default::default())),
			Action::None
		);
	}

	#[test]
	fn output_messages() {
		let mut output = PadOutput::IDLE;
		output.motor_large = 200;
		output.motor_small = 80;
		output.lightbar = [0, 0, 255];
		output.triggers[12] = trigger_mode::FEEDBACK;
		assert!(matches!(
			rumble_msg(2, &output),
			DataMsg::Rumble {
				slot: 2,
				large: 200,
				small: 80
			}
		));
		let DataMsg::Ds5Output { slot: 1, report } = ds5_output_msg(1, &output, true) else {
			panic!("not a DualSense output")
		};
		// pulsar-core's own reader of that block sees the same rumble and that triggers are set.
		let set = SetState::from_bytes(&report).unwrap();
		assert_eq!(set.rumble(), Some((200, 80)));
		assert!(set.has_triggers());
		assert_eq!(set.usb_report()[1 + 10], trigger_mode::FEEDBACK);
		assert_eq!(&set.usb_report()[1 + 44..1 + 47], &[0, 0, 255]);
		assert_eq!((report[1] & 0x01, report[8]), (0x01, 1), "mute light on");
		let DataMsg::Ds5Output { report, .. } = ds5_output_msg(1, &output, false) else { unreachable!() };
		assert_eq!((report[1] & 0x01, report[8]), (0x01, 0), "mute light off");
	}
}
