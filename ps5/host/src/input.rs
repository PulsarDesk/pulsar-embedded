//! The engine's input sink on the console's virtual devices (`ps5-input`): a DualSense per remote pad, one
//! keyboard and one mouse, all for the user in front. What games send to a pad goes back as feedback.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ps5_input::from_pulsar::{self, Action, Mapper};
use ps5_input::kbm::{KeyboardState, MIN_HOLD};
use ps5_input::keymap::Key;
use ps5_input::{PadOutput, PadUser, VirtualKeyboard, VirtualMouse, VirtualPad};
use pulsar_host_engine::{Feedback, InputEvent, InputSink};


const PADS: usize = 4;
/// HID modifier bit of the left Shift key.
const LEFT_SHIFT: u8 = 0x02;
/// How often a pad's output (rumble, light bar, triggers) is read.
const OUTPUT_EVERY: Duration = Duration::from_millis(8);
/// The transport is lossy: a pad's output is sent again this often while it is not at rest.
const OUTPUT_REPEAT: Duration = Duration::from_millis(500);
/// A seated pad's owner is checked this often, and put back at most `seat::MAX_REBINDS` times (spec 5.3).
const OWNER_EVERY: Duration = Duration::from_millis(100);
/// How long the owner is watched after the pad was made.
const OWNER_WATCH: Duration = Duration::from_secs(5);

struct Pad {
	device: VirtualPad,
	last: Option<PadOutput>,
	sent_at: Instant,
	opened: Instant,
	/// Bound to the user in front on the bus (else opened the old way).
	seated: bool,
	owner_at: Instant,
	rebinds: u32,
}

/// A character being typed: pressed on top of the held keys, released after the minimum hold.
struct Typing {
	release_at: Instant,
}

pub struct Ps5Input {
	mapper: Mapper,
	pads: [Option<Pad>; PADS],
	pad_failed: [bool; PADS],
	keyboard: Option<VirtualKeyboard>,
	keyboard_failed: bool,
	/// What the client holds down, without a character being typed.
	held: KeyboardState,
	typing: Option<Typing>,
	to_type: VecDeque<(u8, bool)>,
	mouse: Option<VirtualMouse>,
	mouse_failed: bool,
	feedback: VecDeque<Feedback>,
	polled_at: Instant,
	/// The client's Windows / Meta keys held: a press is the keyboard's Pause key (the control center).
	meta: u8,
	/// The system bus, to seat each new pad in the user in front at once: an unseated pad makes the console ask
	/// "Who's using this controller?" (and a PS press from it opens that question). Loaded once, on a thread of its
	/// own (its init has no time limit, see `Mbus::init`).
	mbus: &'static std::sync::OnceLock<ps5_input::Mbus>,
	/// Events from the client since the last log line: pad, keys, mouse, other.
	counts: [u32; 4],
	counted_at: Instant,
}

/// The system bus, shared by every input sink and [`go_home`]; loaded once (see `Ps5Input::new`).
static MBUS: std::sync::OnceLock<ps5_input::Mbus> = std::sync::OnceLock::new();

/// Bring the console's home screen to the front: a long PS press (1.5 s) from a pad of its own, seated in the user
/// in front so the console does not ask who uses it, removed afterwards. Whatever was in front stays open behind
/// the home screen. Blocks for about two seconds.
pub fn go_home() {
	let seated = match (MBUS.get(), ps5_input::user::foreground().ok().flatten()) {
		(Some(mbus), Some(user)) => VirtualPad::open_seated(user, mbus).ok(),
		_ => None,
	};
	let is_seated = seated.is_some();
	let pad = seated.map(Ok).unwrap_or_else(|| VirtualPad::open(PadUser::Foreground));
	let mut pad = match pad {
		Ok(p) => p,
		Err(e) => {
			log!("input: home: no pad ({e})");
			return;
		}
	};
	std::thread::sleep(Duration::from_millis(100));
	let mut held = ps5_input::PadState::NEUTRAL;
	held.buttons = ps5_input::pad::buttons::PS;
	let pressed = pad.set_state(&held);
	std::thread::sleep(Duration::from_millis(1500));
	let _ = pad.neutral();
	std::thread::sleep(Duration::from_millis(200));
	log!("input: home: long PS press from a {} pad: {:?}", if is_seated { "seated" } else { "new" }, pressed.err());
}

/// Linux key codes of the left and right Windows / Meta keys.
const KEY_LEFTMETA: u32 = 125;
const KEY_RIGHTMETA: u32 = 126;

impl Ps5Input {
	pub fn new() -> Ps5Input {
		// Devices a killed predecessor left behind would keep their slots.
		match ps5_input::cleanup_leftovers() {
			Ok(c) if !c.removed.is_empty() || !c.failed.is_empty() => log!("input: leftovers removed {:?}, failed {:?}", c.removed, c.failed),
			Ok(_) => {}
			Err(e) => log!("input: leftover cleanup: {e}"),
		}
		let mbus = &MBUS;
		if mbus.get().is_none() {
			std::thread::spawn(move || {
				for _ in 0..10 {
					// SAFETY: once, on this thread of its own (a hang costs seating, not the stream).
					match unsafe { ps5_input::Mbus::init() } {
						Ok(m) => {
							let _ = mbus.set(m);
							log!("input: the system bus is ready (new pads are seated at once)");
							return;
						}
						Err(e) => {
							log!("input: system bus: {e}");
							std::thread::sleep(Duration::from_secs(1));
						}
					}
				}
			});
		}
		Ps5Input {
			mbus,
			mapper: Mapper::new(),
			pads: [None, None, None, None],
			pad_failed: [false; PADS],
			keyboard: None,
			keyboard_failed: false,
			held: KeyboardState::new(),
			typing: None,
			to_type: VecDeque::new(),
			mouse: None,
			mouse_failed: false,
			feedback: VecDeque::new(),
			polled_at: Instant::now(),
			meta: 0,
			counts: [0; 4],
			counted_at: Instant::now(),
		}
	}

	fn pad(&mut self, slot: usize) -> Option<&mut Pad> {
		if self.pads[slot].is_none() && !self.pad_failed[slot] {
			// Seated in the user in front when the bus is ready (no question), otherwise as before.
			let opened_at = Instant::now();
			let seated = match (self.mbus.get(), ps5_input::user::foreground().ok().flatten()) {
				(Some(mbus), Some(user)) => match VirtualPad::open_seated(user, mbus) {
					Ok(pad) => Some(Ok(pad)),
					Err(e) => {
						log!("input: pad {slot}: seating failed ({e}); opened without a seat");
						None
					}
				},
				_ => None,
			};
			let is_seated = seated.is_some();
			match seated.unwrap_or_else(|| VirtualPad::open(PadUser::Foreground)) {
				Ok(device) => {
					log!(
						"input: pad {slot} for user {:#x}, {} in {} ms",
						device.user(),
						if is_seated { "seated" } else { "not seated" },
						opened_at.elapsed().as_millis()
					);
					let now = Instant::now();
					self.pads[slot] = Some(Pad {
						device,
						last: None,
						sent_at: now,
						opened: now,
						seated: is_seated,
						owner_at: now,
						rebinds: 0,
					});
				}
				Err(e) => {
					log!("input: pad {slot}: {e}");
					self.pad_failed[slot] = true;
					self.feedback.push_back(Feedback::PadUnavailable { slot: slot as u8, reason: "unavailable".into() });
				}
			}
		}
		self.pads[slot].as_mut()
	}

	fn keyboard(&mut self) -> Option<&mut VirtualKeyboard> {
		if self.keyboard.is_none() && !self.keyboard_failed {
			match VirtualKeyboard::open(PadUser::Foreground) {
				Ok(k) => self.keyboard = Some(k),
				Err(e) => {
					log!("input: keyboard: {e}");
					self.keyboard_failed = true;
					self.feedback.push_back(Feedback::InputUnavailable { reason: "unavailable".into() });
				}
			}
		}
		self.keyboard.as_mut()
	}

	fn mouse(&mut self) -> Option<&mut VirtualMouse> {
		if self.mouse.is_none() && !self.mouse_failed {
			match VirtualMouse::open(PadUser::Foreground) {
				Ok(m) => self.mouse = Some(m),
				Err(e) => {
					log!("input: mouse: {e}");
					self.mouse_failed = true;
					self.feedback.push_back(Feedback::InputUnavailable { reason: "unavailable".into() });
				}
			}
		}
		self.mouse.as_mut()
	}

	fn send_keys(&mut self, state: KeyboardState) {
		if let Some(k) = self.keyboard() {
			if let Err(e) = k.set_keys(state.keys(), state.modifiers()) {
				log!("input: keys: {e}");
			}
		}
	}

	/// Typed characters go one at a time: press, hold, release, next.
	fn type_step(&mut self) {
		let now = Instant::now();
		if let Some(t) = &self.typing {
			if now < t.release_at {
				return;
			}
			self.typing = None;
			let held = self.held;
			self.send_keys(held);
			return; // the release needs its own report before the next press
		}
		if let Some((usage, shift)) = self.to_type.pop_front() {
			let mut state = self.held;
			state.set(Key::Usage(usage), true);
			if shift {
				state.set(Key::Modifier(LEFT_SHIFT), true);
			}
			self.send_keys(state);
			self.typing = Some(Typing { release_at: now + MIN_HOLD });
		}
	}

	/// Seated pads stay their user's: someone may answer a question that slipped through (spec 5.3).
	fn keep_owners(&mut self) {
		let Some(mbus) = self.mbus.get() else { return };
		let now = Instant::now();
		for (slot, pad) in self.pads.iter_mut().enumerate() {
			let Some(pad) = pad.as_mut() else { continue };
			if !pad.seated || pad.rebinds >= ps5_input::seat::MAX_REBINDS || now.duration_since(pad.opened) > OWNER_WATCH {
				continue;
			}
			if now.duration_since(pad.owner_at) < OWNER_EVERY {
				continue;
			}
			pad.owner_at = now;
			match mbus.keep_owner(pad.device.bus_id(), pad.device.user()) {
				Ok(true) => {
					pad.rebinds += 1;
					log!("input: pad {slot} was given to someone else: bound back ({})", pad.rebinds);
				}
				Ok(false) => {}
				Err(e) => {
					pad.rebinds = ps5_input::seat::MAX_REBINDS;
					log!("input: pad {slot} owner: {e}");
				}
			}
		}
	}

	fn poll_outputs(&mut self) {
		let now = Instant::now();
		if now.duration_since(self.polled_at) < OUTPUT_EVERY {
			return;
		}
		self.polled_at = now;
		for slot in 0..PADS {
			let Some(pad) = self.pads[slot].as_mut() else { continue };
			let Ok(output) = pad.device.read_output_now() else { continue };
			let changed = pad.last.as_ref() != Some(&output);
			let repeat = output.rumbling() && now.duration_since(pad.sent_at) >= OUTPUT_REPEAT;
			if changed || repeat {
				if pad.last.as_ref().map(|l| (l.motor_large, l.motor_small)) != Some((output.motor_large, output.motor_small)) || repeat {
					self.feedback.push_back(Feedback::Data(from_pulsar::rumble_msg(slot as u8, &output)));
				}
				if changed {
					self.feedback.push_back(Feedback::Data(from_pulsar::ds5_output_msg(slot as u8, &output)));
				}
				pad.last = Some(output);
				pad.sent_at = now;
			}
		}
	}
}

impl Default for Ps5Input {
	fn default() -> Self {
		Self::new()
	}
}

impl InputSink for Ps5Input {
	fn handle(&mut self, ev: &InputEvent) {
		let kind = match ev {
			InputEvent::Gamepad(_) | InputEvent::GamepadSlot { .. } | InputEvent::Ds5Input { .. } => 0,
			InputEvent::Key { .. } => 1,
			InputEvent::PointerRelative { .. } | InputEvent::PointerButton { .. } | InputEvent::Scroll { .. } => 2,
			_ => 3,
		};
		self.counts[kind] += 1;
		if self.counted_at.elapsed() >= Duration::from_secs(10) {
			let c = self.counts;
			log!(
				"input from the client: {} pad, {} key, {} mouse, {} other; keyboard {}, mouse {}",
				c[0],
				c[1],
				c[2],
				c[3],
				if self.keyboard.is_some() { "open" } else if self.keyboard_failed { "FAILED" } else { "-" },
				if self.mouse.is_some() { "open" } else if self.mouse_failed { "FAILED" } else { "-" },
			);
			self.counts = [0; 4];
			self.counted_at = Instant::now();
		}
		// The Windows key opens the control center (its Home leads to the home screen) through the keyboard's Pause
		// key: the console's keyboard ignores the Windows key itself, and a PS press from an extra virtual pad makes
		// the console ask "Who's using this controller?" while the player already holds a controller (spec 5.2).
		if let InputEvent::Key { code: code @ (KEY_LEFTMETA | KEY_RIGHTMETA), down } = *ev {
			let bit = if code == KEY_LEFTMETA { 1 } else { 2 };
			let before = self.meta != 0;
			self.meta = if down { self.meta | bit } else { self.meta & !bit };
			if !before && self.meta != 0 && self.to_type.len() < 256 {
				self.to_type.push_back((ps5_input::keymap::usage::PAUSE, false));
				self.type_step();
			}
			return;
		}
		// The Pulsar app is in front with its menus: the key goes to them, not to the virtual keyboard (remote_ui).
		if let InputEvent::Key { code, down } = *ev {
			if crate::remote_ui::takes_keys() {
				let usage = match ps5_input::keymap::evdev_to_hid(code) {
					Some(ps5_input::keymap::Key::Usage(u)) => Some(u),
					Some(ps5_input::keymap::Key::Modifier(bit)) => Some(0xE0 + bit.trailing_zeros() as u8),
					None => None,
				};
				if let Some(u) = usage {
					crate::remote_ui::push(u, down);
				}
				return;
			}
		}
		match self.mapper.apply(ev) {
			Action::None => {}
			Action::Pad { slot, state } => {
				let slot = slot as usize;
				if slot < PADS {
					if let Some(pad) = self.pad(slot) {
						if let Err(e) = pad.device.set_state(&state) {
							log!("input: pad {slot} state: {e}");
						}
					}
				}
			}
			Action::PadGone { slot } => {
				if let Some(pad) = self.pads.get_mut(slot as usize).and_then(Option::take) {
					let _ = pad.device.close();
				}
				if let Some(f) = self.pad_failed.get_mut(slot as usize) {
					*f = false;
				}
			}
			Action::Keyboard(state) => {
				self.held = state;
				if self.typing.is_none() {
					self.send_keys(state);
				}
			}
			Action::Type { usage, shift } => {
				if self.to_type.len() < 256 {
					self.to_type.push_back((usage, shift));
				}
				self.type_step();
			}
			Action::Mouse(input) => {
				if let Some(m) = self.mouse() {
					if let Err(e) = m.input(&input) {
						log!("input: mouse: {e}");
					}
				}
			}
		}
	}

	fn feedback(&mut self) -> Option<Feedback> {
		self.type_step();
		self.keep_owners();
		self.poll_outputs();
		self.feedback.pop_front()
	}

	fn release_all(&mut self) {
		self.mapper.reset();
		for pad in self.pads.iter_mut() {
			if let Some(p) = pad.take() {
				let _ = p.device.close();
			}
		}
		self.pad_failed = [false; PADS];
		self.held = KeyboardState::new();
		self.typing = None;
		self.to_type.clear();
		if let Some(k) = self.keyboard.take() {
			let _ = k.close();
		}
		if let Some(m) = self.mouse.take() {
			let _ = m.close();
		}
		self.keyboard_failed = false;
		self.mouse_failed = false;
		self.meta = 0;
		self.feedback.clear();
	}
}
