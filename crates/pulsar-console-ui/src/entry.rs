//! The numeric keypad screen: the 9-digit Pulsar ID, and the 6-digit two-factor code.

use crate::gfx::R;
use crate::i18n::{tr, trf};
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::ui::{title_bar, FocusTarget, Pending, Route, Ui};
use crate::widgets::{self, Glyph};

const SLOT_W: i32 = 80;
const SLOT_H: i32 = 124;
const SLOT_GAP: i32 = 12;
/// Extra space between groups of three.
const GROUP_GAP: i32 = 28;
const SLOTS_Y: i32 = 292;
const KEY_W: i32 = 184;
const KEY_H: i32 = 124;
const KEY_GAP: i32 = 20;
const PAD_X: i32 = SAFE_R - 3 * KEY_W - 2 * KEY_GAP;
const PAD_Y: i32 = 268;
const SAVE_ROW: R = R::new(SAFE_X, 520, 9 * SLOT_W + 8 * SLOT_GAP + 2 * GROUP_GAP, 96);

pub(crate) struct EntryState {
	pub digits: String,
	pub max: usize,
	/// "Save this host".
	pub save: bool,
	pub row: usize,
	pub col: usize,
	/// The focus is on the save switch, not on the keypad.
	pub on_save: bool,
	pub notice: Option<String>,
}

impl EntryState {
	pub fn new(max: usize) -> EntryState {
		EntryState {
			digits: String::new(),
			max,
			save: true,
			row: 1,
			col: 1,
			on_save: false,
			notice: None,
		}
	}

	fn complete(&self) -> bool {
		self.digits.len() == self.max
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
	Digit(char),
	Delete,
	Go,
}

fn key_at(row: usize, col: usize) -> Key {
	match (row, col) {
		(3, 0) => Key::Delete,
		(3, 1) => Key::Digit('0'),
		(3, _) => Key::Go,
		(r, c) => Key::Digit((b'1' + (r * 3 + c) as u8) as char),
	}
}

fn key_rect(row: usize, col: usize) -> R {
	R::new(
		PAD_X + col as i32 * (KEY_W + KEY_GAP),
		PAD_Y + row as i32 * (KEY_H + KEY_GAP),
		KEY_W,
		KEY_H,
	)
}

/// An IP address or a host name, with or without its port (what the client can connect to without the relay).
pub(crate) fn is_address(t: &str) -> bool {
	let t = t.trim();
	if t.parse::<std::net::SocketAddr>().is_ok() || t.parse::<std::net::IpAddr>().is_ok() {
		return true;
	}
	// A name: letters, digits, dashes, dots between labels; a port after a colon.
	let (name, port) = match t.rsplit_once(':') {
		Some((n, p)) => (n, Some(p)),
		None => (t, None),
	};
	port.is_none_or(|p| p.parse::<u16>().is_ok_and(|p| p > 0))
		&& name.chars().any(|c| c.is_ascii_alphabetic())
		&& name.split('.').all(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

/// The keyboard for an address (`start`: what is typed so far).
pub(crate) fn address_keyboard(lang: Language, start: &str) -> crate::keyboard::Keyboard {
	let mut kb = crate::keyboard::Keyboard::new(
		crate::keyboard::KbPurpose::Address,
		tr(lang, "Connect by address"),
		tr(lang, "An IP address or a name, with its port when it is not the usual one: 192.168.1.20, 192.168.1.20:52310, pc.example.com:21118."),
		start,
		false,
	);
	kb.max_len = 64;
	kb
}

enum Outcome {
	None,
	Submit,
	Back,
}

impl Ui {
	pub(crate) fn entry_input(&mut self, ev: Ev) {
		self.keypad_input(ev, false);
	}

	pub(crate) fn pin_input(&mut self, ev: Ev) {
		self.keypad_input(ev, true);
	}

	fn keypad_input(&mut self, ev: Ev, pin: bool) {
		let lang = self.lang();
		let st = if pin { &mut self.pin } else { &mut self.entry };
		let mut outcome = Outcome::None;
		let mut key = None;
		match ev {
			Ev::Nav(dir) => {
				if st.on_save {
					if dir == Dir::Right {
						st.on_save = false;
					}
				} else {
					match dir {
						Dir::Left if st.col > 0 => st.col -= 1,
						Dir::Left if !pin => st.on_save = true,
						Dir::Right if st.col < 2 => st.col += 1,
						Dir::Up => st.row = st.row.saturating_sub(1),
						Dir::Down if st.row < 3 => st.row += 1,
						_ => {}
					}
				}
			}
			Ev::Press(buttons::CROSS) => {
				if st.on_save {
					st.save = !st.save;
				} else {
					key = Some(key_at(st.row, st.col));
				}
			}
			Ev::Press(buttons::SQUARE) => key = Some(Key::Delete),
			Ev::Press(buttons::TRIANGLE) => key = Some(Key::Go),
			Ev::Press(buttons::CIRCLE) => outcome = Outcome::Back,
			Ev::Press(buttons::OPTIONS) if !pin => {
				self.modal = Some(crate::modal::Modal::Keyboard(address_keyboard(lang, "")));
				return;
			}
			_ => {}
		}
		match key {
			Some(Key::Digit(d)) => {
				if st.digits.len() < st.max {
					st.digits.push(d);
					st.notice = None;
					if st.complete() {
						// All digits in: the next Cross connects.
						st.row = 3;
						st.col = 2;
						st.on_save = false;
					}
				}
			}
			Some(Key::Delete) => {
				st.digits.pop();
				st.notice = None;
			}
			Some(Key::Go) => {
				if st.complete() {
					outcome = Outcome::Submit;
				} else {
					st.notice = Some(trf(lang, "Enter all {} digits first.", &[&st.max.to_string()]));
				}
			}
			None => {}
		}
		match outcome {
			Outcome::None => {}
			Outcome::Submit if pin => {
				let code = self.pin.digits.clone();
				self.flow.pending = Some(Pending::Pin);
				self.flow.snapshot = self.app.client.clone();
				self.act(Action::SubmitPin(code));
			}
			Outcome::Submit => {
				let (id, save) = (self.entry.digits.clone(), self.entry.save);
				match self.pick {
					Some(_) => self.picked(id),
					None => self.connect(&id, save),
				}
			}
			Outcome::Back if pin => self.cancel_connect(),
			Outcome::Back => self.route = Route::Home,
		}
	}

	pub(crate) fn draw_entry(&self, s: &mut Scene, pin: bool) -> Option<FocusTarget> {
		let l = s.lang;
		let st = if pin { &self.pin } else { &self.entry };
		if pin {
			let (name, _) = self.flow_names();
			title_bar(
				s,
				tr(l, "Two-factor code"),
				&trf(l, "Enter the {}-digit code for {}.", &[&st.max.to_string(), &name]),
			);
		} else {
			title_bar(
				s,
				tr(l, "Enter ID"),
				tr(l, "Type the 9-digit ID shown on the other device."),
			);
		}

		// The digits typed so far, one slot each.
		let len = st.digits.len();
		let mut x = SAFE_X;
		for (i, ch) in (0..st.max).map(|i| (i, st.digits.chars().nth(i))) {
			if i > 0 && i % 3 == 0 {
				x += GROUP_GAP;
			}
			let r = R::new(x, SLOTS_Y, SLOT_W, SLOT_H);
			let current = i == len;
			s.rrect(r, 16, if ch.is_some() { SURFACE3 } else { SURFACE });
			s.stroke(
				r,
				16,
				if current { 3 } else { 2 },
				if current { ACCENT_FG } else { BORDER },
			);
			if let Some(c) = ch {
				let mut buf = [0u8; 4];
				s.text_c(
					r.cx(),
					base(r.y, r.h, 72),
					Face::Display,
					72,
					TEXT,
					c.encode_utf8(&mut buf),
				);
			} else if current {
				s.rrect(R::new(r.cx() - 16, r.bottom() - 26, 32, 5), 2, ACCENT_FG);
			}
			x += SLOT_W + SLOT_GAP;
		}

		// One line under the slots: a problem, or the name of a known host.
		let info_y = SLOTS_Y + SLOT_H + 56;
		if let Some(n) = &st.notice {
			s.text_fit(
				SAFE_X,
				info_y,
				Face::Strong,
				T_BODY,
				DANGER_FG,
				n,
				SAVE_ROW.w,
			);
		} else if !pin && st.complete() {
			if let Some(name) = self.host_name(&st.digits) {
				s.circle(SAFE_X as f32 + 9.0, info_y as f32 - 10.0, 7.0, ACCENT_FG);
				s.text_fit(
					SAFE_X + 30,
					info_y,
					Face::Body,
					T_BODY,
					TEXT,
					&name,
					SAVE_ROW.w - 30,
				);
			}
		}

		let mut focus = None;
		if !pin {
			widgets::card(s, SAVE_ROW, st.on_save);
			s.hit(SAVE_ROW, crate::ui::Hit::PadSave);
			s.text(
				SAVE_ROW.x + 32,
				base(SAVE_ROW.y, SAVE_ROW.h, T_BODY),
				Face::Strong,
				T_BODY,
				TEXT,
				tr(l, "Save this host"),
			);
			widgets::switch(
				s,
				SAVE_ROW.right() - 32 - widgets::SWITCH_W,
				SAVE_ROW.cy() - widgets::SWITCH_H / 2,
				st.save,
				true,
			);
			if st.on_save {
				focus = Some(FocusTarget {
					r: SAVE_ROW,
					rad: RADIUS,
					scope: 0x20,
				});
			}
		}

		// The keypad.
		for row in 0..4 {
			for col in 0..3 {
				let r = key_rect(row, col);
				s.hit(r, crate::ui::Hit::Pad(row, col));
				let focused = !st.on_save && st.row == row && st.col == col;
				let key = key_at(row, col);
				match key {
					Key::Go => {
						let ready = st.complete();
						let fill = match (ready, focused) {
							(true, true) => ACCENT_HI,
							(true, false) => ACCENT,
							(false, true) => SURFACE3,
							(false, false) => SURFACE,
						};
						s.rrect(r, 18, fill);
						if !ready {
							s.stroke(r, 18, 2, BORDER);
						}
						let label = tr(l, if pin { "Submit" } else { "Connect" });
						let ink = if ready { ON_ACCENT } else { FAINT };
						s.text_c(
							r.cx(),
							base(r.y, r.h, T_BODY),
							Face::Strong,
							T_BODY,
							ink,
							label,
						);
					}
					Key::Delete => {
						s.rrect(r, 18, if focused { SURFACE3 } else { SURFACE });
						s.stroke(r, 18, 2, BORDER);
						widgets::icon_backspace(s, r.cx() as f32, r.cy() as f32, TEXT);
					}
					Key::Digit(d) => {
						s.rrect(r, 18, if focused { SURFACE3 } else { SURFACE2 });
						let mut buf = [0u8; 4];
						s.text_c(
							r.cx(),
							base(r.y, r.h, 52),
							Face::Display,
							52,
							TEXT,
							d.encode_utf8(&mut buf),
						);
					}
				}
				if focused {
					focus = Some(FocusTarget {
						r,
						rad: 18,
						scope: if pin { 0x21 } else { 0x20 },
					});
				}
			}
		}

		let go = tr(l, if pin { "Submit" } else { "Connect" });
		let back = tr(l, if pin { "Cancel" } else { "Back" });
		let mut hints = vec![
			(Glyph::Cross, tr(l, "Select")),
			(Glyph::Square, tr(l, "Delete")),
			(Glyph::Triangle, go),
		];
		if !pin {
			hints.push((Glyph::Options, tr(l, "IP address or name")));
		}
		hints.push((Glyph::Circle, back));
		widgets::hint_bar(s, &hints);
		focus
	}
}
