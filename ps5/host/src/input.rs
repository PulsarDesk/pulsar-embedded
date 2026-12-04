//! The engine's input sink on the console's virtual devices (`ps5-input`). Every client that plays gets devices of
//! its own: a DualSense per remote pad, a keyboard and a mouse. What games send to a pad goes back to the client
//! whose pad it is.
//!
//! Players (`InputSink::players`): the stream's owner is player 0 and its devices belong to the user in front (its
//! pads seated there, so the console asks nothing). A device that watches the shared stream plays too, as player
//! 1, 2 or 3: its pads have no user, so the console asks "Who's using this controller?" and the person picks a
//! profile, as with a second controller in the room. The console takes 4 controllers in all (real ones included):
//! the console's pad slots go to whoever asks first, and a pad that finds none is told so (`PadUnavailable`).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ps5_input::from_pulsar::{self, Action, Mapper};
use ps5_input::kbm::{KeyboardState, MIN_HOLD};
use ps5_input::keymap::Key;
use ps5_input::{PadOutput, PadUser, VirtualKeyboard, VirtualMouse, VirtualPad};
use pulsar_host_engine::{Feedback, InputEvent, InputSink, MAX_PLAYERS};

/// Virtual pads the host makes at most (the console's own limit is 4 controllers, real ones included).
const CONSOLE_PADS: usize = 4;
/// Pad slots one client may use (`GamepadSlot` / `Ds5Input` slot numbers).
const CLIENT_PADS: usize = 4;
/// HID modifier bit of the left Shift key.
const LEFT_SHIFT: u8 = 0x02;
/// How often a pad's output (rumble, light bar, triggers) is read.
const OUTPUT_EVERY: Duration = Duration::from_millis(8);
/// The transport is lossy: a pad's output is sent again this often while it is not at rest.
const OUTPUT_REPEAT: Duration = Duration::from_millis(500);
/// How long the game's classic motors must rest before the haptics channel drives a non-DualSense pad's rumble (a
/// game with motor rumble keeps it, as on the PS5 Moonlight host).
const CLASSIC_QUIET: Duration = Duration::from_secs(5);
/// A seated pad's owner is checked this often, and put back at most `seat::MAX_REBINDS` times (spec 5.3).
const OWNER_EVERY: Duration = Duration::from_millis(100);
/// How long the owner is watched after the pad was made.
const OWNER_WATCH: Duration = Duration::from_secs(5);
/// How far a stick must leave the centre (of ±32767), or a trigger be pulled (of 255), to count as use.
const STICK_USE: i16 = 12_000;
const TRIGGER_USE: u8 = 40;

/// Whether a client pad's state is someone using it: a button, a pulled trigger, a stick well off centre or a finger
/// on the touchpad. A client pad gets its console pad only then (`Players::input`): a pad nobody touches (a second
/// copy of the same controller, a virtual pad of another program) sends neutral keepalives only, and a console pad
/// opened for it would take the seat of the controller the player holds, whose input the console then ignores.
fn in_use(state: &ps5_input::PadState) -> bool {
	state.buttons != 0
		|| state.l2 > TRIGGER_USE
		|| state.r2 > TRIGGER_USE
		|| [state.lx, state.ly, state.rx, state.ry].iter().any(|v| v.unsigned_abs() > STICK_USE as u16)
		|| state.touches.iter().any(Option::is_some)
}

/// One of the console's pad slots: a virtual DualSense and whose pad it is.
struct Pad {
	device: VirtualPad,
	/// The player and that client's own slot number.
	player: u8,
	slot: u8,
	last: Option<PadOutput>,
	sent_at: Instant,
	opened: Instant,
	/// Bound to the user in front on the bus (player 0's pads; else opened the old way).
	seated: bool,
	owner_at: Instant,
	rebinds: u32,
	/// The mute button was down in this pad's last state (a press toggles on the way down).
	mute_down: bool,
}

/// A character being typed: pressed on top of the held keys, released after the minimum hold.
struct Typing {
	release_at: Instant,
}

/// One playing client's own state and devices (its pads live in [`Ps5Input::pads`]).
struct Player {
	mapper: Mapper,
	pad_failed: [bool; CLIENT_PADS],
	keyboard: Option<VirtualKeyboard>,
	keyboard_failed: bool,
	/// What the client holds down, without a character being typed.
	held: KeyboardState,
	typing: Option<Typing>,
	to_type: VecDeque<(u8, bool)>,
	mouse: Option<VirtualMouse>,
	mouse_failed: bool,
	feedback: VecDeque<Feedback>,
	/// The client's Windows / Meta keys held: a press is the keyboard's Pause key (the control center).
	meta: u8,
	/// Events from the client since the last log line: pad, keys, mouse, other.
	counts: [u32; 4],
	counted_at: Instant,
}

impl Player {
	fn new() -> Player {
		Player {
			mapper: Mapper::new(),
			pad_failed: [false; CLIENT_PADS],
			keyboard: None,
			keyboard_failed: false,
			held: KeyboardState::new(),
			typing: None,
			to_type: VecDeque::new(),
			mouse: None,
			mouse_failed: false,
			feedback: VecDeque::new(),
			meta: 0,
			counts: [0; 4],
			counted_at: Instant::now(),
		}
	}
}

/// Who a player's keyboard, mouse and (unseated) pads belong to: player 0's to the user in front, the others' to
/// nobody, so the console asks who uses them.
fn user_of(player: u8) -> PadUser {
	if player == 0 {
		PadUser::Foreground
	} else {
		PadUser::Ask
	}
}

pub struct Ps5Input {
	players: [Option<Player>; MAX_PLAYERS],
	/// The console's pad slots.
	pads: [Option<Pad>; CONSOLE_PADS],
	polled_at: Instant,
	/// Sequence of the haptics media slots sent to player 0.
	haptic_seq: u16,
	/// The haptics-as-rumble levels last sent to a non-DualSense pad 0 of player 0, and when the game last ran
	/// its classic motors (they win: the haptics stand in only after [`CLASSIC_QUIET`] of them at rest).
	haptic_rumble_sent: (u8, u8),
	classic_at: Option<Instant>,
	/// The console user's mic mute as the mute presses passed on have left it (assumed off at start; the console does
	/// not report it). Shown on every DualSense client's mute light.
	mic_muted: bool,
	/// The system bus, to seat player 0's new pads in the user in front at once: an unseated pad makes the console
	/// ask "Who's using this controller?" (and a PS press from it opens that question). Loaded once, on a thread of
	/// its own (its init has no time limit, see `Mbus::init`).
	mbus: &'static std::sync::OnceLock<ps5_input::Mbus>,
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
			players: Default::default(),
			pads: [None, None, None, None],
			polled_at: Instant::now(),
			mic_muted: false,
			haptic_seq: 0,
			haptic_rumble_sent: (0, 0),
			classic_at: None,
		}
	}

	fn player(&mut self, p: u8) -> Option<&mut Player> {
		let slot = self.players.get_mut(p as usize)?;
		Some(slot.get_or_insert_with(Player::new))
	}

	/// The console pad slot that holds player `p`'s pad `slot`.
	fn pad_index(&self, p: u8, slot: u8) -> Option<usize> {
		self.pads.iter().position(|pad| pad.as_ref().is_some_and(|pad| pad.player == p && pad.slot == slot))
	}

	/// Player `p`'s pad `slot`, made on first use in a free console slot.
	fn pad(&mut self, p: u8, slot: u8) -> Option<&mut Pad> {
		if let Some(i) = self.pad_index(p, slot) {
			return self.pads[i].as_mut();
		}
		let failed = self.players[p as usize].as_ref().is_none_or(|pl| pl.pad_failed[slot as usize]);
		if failed {
			return None;
		}
		let Some(free) = self.pads.iter().position(Option::is_none) else {
			log!("input: player {p} pad {slot}: every pad slot is taken");
			self.fail_pad(p, slot, "full");
			return None;
		};
		let opened_at = Instant::now();
		// Player 0's first pad is seated in the user in front when the bus is ready (no question). The console gives
		// a user one controller: a second pad seated in the same user would take the seat from the first, so player
		// 0's other pads and every other player's have no user, and the console asks who plays with them.
		let first = !self.pads.iter().flatten().any(|pad| pad.player == p);
		let seated = match (p, first, self.mbus.get(), ps5_input::user::foreground().ok().flatten()) {
			(0, true, Some(mbus), Some(user)) => match VirtualPad::open_seated(user, mbus) {
				Ok(pad) => Some(Ok(pad)),
				Err(e) => {
					log!("input: pad {slot}: seating failed ({e}); opened without a seat");
					None
				}
			},
			_ => None,
		};
		let is_seated = seated.is_some();
		let user = if first { user_of(p) } else { PadUser::Ask };
		match seated.unwrap_or_else(|| VirtualPad::open(user)) {
			Ok(device) => {
				crate::haptics::note_pad(device.handle(), device.user());
				log!(
					"input: player {p} pad {slot} on console slot {free} for user {:#x}, {} in {} ms",
					device.user(),
					if is_seated { "seated" } else if user == PadUser::Foreground { "not seated" } else { "the console asks who uses it" },
					opened_at.elapsed().as_millis()
				);
				let now = Instant::now();
				self.pads[free] = Some(Pad {
					device,
					player: p,
					slot,
					last: None,
					sent_at: now,
					opened: now,
					seated: is_seated,
					owner_at: now,
					rebinds: 0,
					mute_down: false,
				});
				self.pads[free].as_mut()
			}
			Err(e) => {
				log!("input: player {p} pad {slot}: {e}");
				self.fail_pad(p, slot, "unavailable");
				None
			}
		}
	}

	fn fail_pad(&mut self, p: u8, slot: u8, reason: &str) {
		if let Some(pl) = self.player(p) {
			pl.pad_failed[slot as usize] = true;
			pl.feedback.push_back(Feedback::PadUnavailable { slot, reason: reason.into() });
		}
	}

	fn close_pad(&mut self, p: u8, slot: u8) {
		if let Some(i) = self.pad_index(p, slot) {
			if let Some(pad) = self.pads[i].take() {
				let _ = pad.device.close();
			}
		}
		if let Some(pl) = self.players[p as usize].as_mut() {
			pl.pad_failed[slot as usize] = false;
		}
	}

	/// Typed characters go one at a time: press, hold, release, next.
	fn type_step(pl: &mut Player, p: u8) {
		let now = Instant::now();
		if let Some(t) = &pl.typing {
			if now < t.release_at {
				return;
			}
			pl.typing = None;
			let held = pl.held;
			send_keys(pl, p, held);
			return; // the release needs its own report before the next press
		}
		if let Some((usage, shift)) = pl.to_type.pop_front() {
			let mut state = pl.held;
			state.set(Key::Usage(usage), true);
			if shift {
				state.set(Key::Modifier(LEFT_SHIFT), true);
			}
			send_keys(pl, p, state);
			pl.typing = Some(Typing { release_at: now + MIN_HOLD });
		}
	}

	/// Player 0's seated pads stay their user's: someone may answer a question that slipped through (spec 5.3).
	fn keep_owners(&mut self) {
		let Some(mbus) = self.mbus.get() else { return };
		let now = Instant::now();
		for (i, pad) in self.pads.iter_mut().enumerate() {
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
					log!("input: pad on console slot {i} was given to someone else: bound back ({})", pad.rebinds);
				}
				Ok(false) => {}
				Err(e) => {
					pad.rebinds = ps5_input::seat::MAX_REBINDS;
					log!("input: pad on console slot {i} owner: {e}");
				}
			}
		}
	}

	/// Queue feedback for player `p`'s client (dropped when that player is gone).
	fn tell(&mut self, p: u8, fb: Feedback) {
		if let Some(Some(pl)) = self.players.get_mut(p as usize) {
			pl.feedback.push_back(fb);
		}
	}

	/// The console's haptics as rumble for player 0's pad 0 when it is not a DualSense, while the game leaves the
	/// classic motors alone (haptics.rs).
	fn haptic_rumble(&mut self) {
		if crate::haptics::mode() != crate::haptics::Mode::Rumble || self.pad_index(0, 0).is_none() {
			return;
		}
		let classic_busy = self.classic_at.is_some_and(|t| t.elapsed() < CLASSIC_QUIET);
		let want = if classic_busy { (0, 0) } else { crate::haptics::rumble_levels() };
		if classic_busy || want == self.haptic_rumble_sent {
			// The classic motors own the pad (their own messages go); ours resumes from zero later.
			if classic_busy {
				self.haptic_rumble_sent = (0, 0);
			}
			return;
		}
		self.haptic_rumble_sent = want;
		self.tell(0, Feedback::Rumble { slot: 0, large: want.0, small: want.1 });
	}

	fn poll_outputs(&mut self) {
		let now = Instant::now();
		if now.duration_since(self.polled_at) < OUTPUT_EVERY {
			return;
		}
		self.polled_at = now;
		let mut out = Vec::new();
		for pad in self.pads.iter_mut().flatten() {
			let Ok(output) = pad.device.read_output_now() else { continue };
			if pad.player == 0 && pad.slot == 0 && output.rumbling() {
				self.classic_at = Some(now);
			}
			let changed = pad.last.as_ref() != Some(&output);
			let repeat = output.rumbling() && now.duration_since(pad.sent_at) >= OUTPUT_REPEAT;
			if changed || repeat {
				if pad.last.as_ref().map(|l| (l.motor_large, l.motor_small)) != Some((output.motor_large, output.motor_small)) || repeat {
					out.push((pad.player, Feedback::Data(from_pulsar::rumble_msg(pad.slot, &output))));
				}
				if changed {
					out.push((pad.player, Feedback::Data(from_pulsar::ds5_output_msg(pad.slot, &output, self.mic_muted))));
				}
				pad.last = Some(output);
				pad.sent_at = now;
			}
		}
		for (p, fb) in out {
			self.tell(p, fb);
		}
	}

	/// What every player needs done between events: typing, seats, pad output, the console's haptics.
	fn upkeep(&mut self) {
		for (p, pl) in self.players.iter_mut().enumerate() {
			if let Some(pl) = pl.as_mut() {
				Self::type_step(pl, p as u8);
			}
		}
		self.keep_owners();
		self.poll_outputs();
		self.haptic_rumble();
		// The console's HD haptics (haptics.rs) for player 0 when its pad is a DualSense.
		while let Some(frame) = crate::haptics::pop() {
			use pulsar_client_engine::pulsar_core::input::ds5::wire::Ds5Media;
			let slot = Ds5Media::Slot { slot: 0, seq: self.haptic_seq, haptics: Some(frame), speaker: None };
			self.haptic_seq = self.haptic_seq.wrapping_add(1);
			self.tell(0, Feedback::Media(slot.encode()));
		}
	}

	fn input(&mut self, p: u8, ev: &InputEvent) {
		if self.player(p).is_none() {
			return;
		}
		let kind = match ev {
			InputEvent::Gamepad(_) | InputEvent::GamepadSlot { .. } | InputEvent::Ds5Input { .. } => 0,
			InputEvent::Key { .. } => 1,
			InputEvent::PointerRelative { .. } | InputEvent::PointerButton { .. } | InputEvent::Scroll { .. } => 2,
			_ => 3,
		};
		// The console's HD haptics go to player 0's first pad (haptics.rs): as the waveform to a DualSense, as rumble
		// to any other pad. The console has one haptics channel, the first player's.
		if p == 0 {
			match ev {
				InputEvent::Ds5Input { slot: 0, .. } => crate::haptics::set_mode(crate::haptics::Mode::Ds5),
				InputEvent::GamepadSlot { slot: 0, .. } | InputEvent::Gamepad(_) => {
					if crate::haptics::mode() != crate::haptics::Mode::Ds5 {
						crate::haptics::set_mode(crate::haptics::Mode::Rumble);
					}
				}
				InputEvent::GamepadDisconnect { slot: 0 } => crate::haptics::set_mode(crate::haptics::Mode::Off),
				_ => {}
			}
		}
		let pl = self.players[p as usize].as_mut().expect("made above");
		pl.counts[kind] += 1;
		if pl.counted_at.elapsed() >= Duration::from_secs(10) {
			let c = pl.counts;
			log!(
				"input from player {p}: {} pad, {} key, {} mouse, {} other; keyboard {}, mouse {}",
				c[0],
				c[1],
				c[2],
				c[3],
				if pl.keyboard.is_some() { "open" } else if pl.keyboard_failed { "FAILED" } else { "-" },
				if pl.mouse.is_some() { "open" } else if pl.mouse_failed { "FAILED" } else { "-" },
			);
			pl.counts = [0; 4];
			pl.counted_at = Instant::now();
		}
		// The Windows key opens the control center (its Home leads to the home screen) through the keyboard's Pause
		// key: the console's keyboard ignores the Windows key itself, and a PS press from an extra virtual pad makes
		// the console ask "Who's using this controller?" while the player already holds a controller (spec 5.2).
		if let InputEvent::Key { code: code @ (KEY_LEFTMETA | KEY_RIGHTMETA), down } = *ev {
			let bit = if code == KEY_LEFTMETA { 1 } else { 2 };
			let before = pl.meta != 0;
			pl.meta = if down { pl.meta | bit } else { pl.meta & !bit };
			if !before && pl.meta != 0 && pl.to_type.len() < 256 {
				pl.to_type.push_back((ps5_input::keymap::usage::PAUSE, false));
				Self::type_step(pl, p);
			}
			return;
		}
		// The Pulsar app is in front with its menus: player 0's keys go to them, not to the virtual keyboard
		// (remote_ui).
		if let InputEvent::Key { code, down } = *ev {
			if p == 0 && crate::remote_ui::takes_keys() {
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
		match pl.mapper.apply(ev) {
			Action::None => {}
			Action::Pad { slot, state } => {
				if (slot as usize) < CLIENT_PADS {
					let mut muted = None;
					// A pad not opened yet opens on its first real use (`in_use`).
					let open = self.pad_index(p, slot).is_some();
					if !open && !in_use(&state) {
						return;
					}
					if let Some(pad) = self.pad(p, slot) {
						if let Err(e) = pad.device.set_state(&state) {
							log!("input: player {p} pad {slot} state: {e}");
						}
						let down = state.buttons & ps5_input::buttons::MUTE != 0;
						let pressed = down && !pad.mute_down;
						pad.mute_down = down;
						if pressed {
							muted = Some(());
						}
					}
					if muted.is_some() {
						self.mic_muted = !self.mic_muted;
						log!("input: mute pressed on player {p} pad {slot}: mic {}", if self.mic_muted { "muted" } else { "on" });
						// Every pad's light follows (the mute is the console user's, not one pad's).
						let lights: Vec<(u8, Feedback)> = self
							.pads
							.iter()
							.flatten()
							.map(|pad| (pad.player, Feedback::Data(from_pulsar::ds5_output_msg(pad.slot, &pad.last.unwrap_or_default(), self.mic_muted))))
							.collect();
						for (to, fb) in lights {
							self.tell(to, fb);
						}
					}
				}
			}
			Action::PadGone { slot } => {
				if (slot as usize) < CLIENT_PADS {
					self.close_pad(p, slot);
				}
			}
			Action::Keyboard(state) => {
				pl.held = state;
				if pl.typing.is_none() {
					send_keys(pl, p, state);
				}
			}
			Action::Type { usage, shift } => {
				if pl.to_type.len() < 256 {
					pl.to_type.push_back((usage, shift));
				}
				Self::type_step(pl, p);
			}
			Action::Mouse(input) => {
				if let Some(m) = mouse(pl, p) {
					if let Err(e) = m.input(&input) {
						log!("input: player {p} mouse: {e}");
					}
				}
			}
		}
	}

	fn release(&mut self, p: u8) {
		if p == 0 {
			crate::haptics::set_mode(crate::haptics::Mode::Off);
		}
		for slot in 0..CLIENT_PADS as u8 {
			self.close_pad(p, slot);
		}
		if let Some(mut pl) = self.players.get_mut(p as usize).and_then(Option::take) {
			pl.mapper.reset();
			if let Some(k) = pl.keyboard.take() {
				let _ = k.close();
			}
			if let Some(m) = pl.mouse.take() {
				let _ = m.close();
			}
		}
	}
}

fn keyboard(pl: &mut Player, p: u8) -> Option<&mut VirtualKeyboard> {
	if pl.keyboard.is_none() && !pl.keyboard_failed {
		match VirtualKeyboard::open(user_of(p)).or_else(|_| VirtualKeyboard::open(PadUser::Foreground)) {
			Ok(k) => pl.keyboard = Some(k),
			Err(e) => {
				log!("input: player {p} keyboard: {e}");
				pl.keyboard_failed = true;
				pl.feedback.push_back(Feedback::InputUnavailable { reason: "unavailable".into() });
			}
		}
	}
	pl.keyboard.as_mut()
}

fn mouse(pl: &mut Player, p: u8) -> Option<&mut VirtualMouse> {
	if pl.mouse.is_none() && !pl.mouse_failed {
		match VirtualMouse::open(user_of(p)).or_else(|_| VirtualMouse::open(PadUser::Foreground)) {
			Ok(m) => pl.mouse = Some(m),
			Err(e) => {
				log!("input: player {p} mouse: {e}");
				pl.mouse_failed = true;
				pl.feedback.push_back(Feedback::InputUnavailable { reason: "unavailable".into() });
			}
		}
	}
	pl.mouse.as_mut()
}

fn send_keys(pl: &mut Player, p: u8, state: KeyboardState) {
	if let Some(k) = keyboard(pl, p) {
		if let Err(e) = k.set_keys(state.keys(), state.modifiers()) {
			log!("input: player {p} keys: {e}");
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
		self.input(0, ev);
	}

	fn feedback(&mut self) -> Option<Feedback> {
		self.feedback_for(0)
	}

	fn release_all(&mut self) {
		for p in 0..MAX_PLAYERS as u8 {
			self.release(p);
		}
	}

	fn players(&self) -> bool {
		true
	}

	fn handle_from(&mut self, player: u8, ev: &InputEvent) {
		self.input(player, ev);
	}

	fn feedback_for(&mut self, player: u8) -> Option<Feedback> {
		self.upkeep();
		self.players.get_mut(player as usize)?.as_mut()?.feedback.pop_front()
	}

	fn release_player(&mut self, player: u8) {
		self.release(player);
	}
}
