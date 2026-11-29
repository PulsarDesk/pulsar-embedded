//! Split screen set-up: the screens of the layout, the device each one shows, and the controllers that play it.
//! Each screen is connected from here (Cross on it); every player moves their own controller between the screens
//! with L1 / R1. Play shows the screens; the stream menu's Split screen row comes back here.

use crate::gfx::{Color, R};
use crate::i18n::{tr, trf};
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::modal::{Dialog, Modal};
use crate::ui::{FocusTarget, Hit, Route, Ui};
use crate::widgets::{self, Btn, Glyph};

const AREA: R = R::new(SAFE_X, 236, SAFE_R - SAFE_X, 560);
const GAP: i32 = 24;
const BTN_Y: i32 = 836;
const BTN_H: i32 = 84;
const BTN_W: i32 = 360;

/// The players' colours, as the console's light bar: blue, red, green, pink.
const PLAYER_INK: [(Color, Color); 4] = [
	(ACCENT_FG, ACCENT_SOFT),
	(DANGER_FG, DANGER_SOFT),
	(OK_FG, OK_SOFT),
	(WARN_FG, WARN_SOFT),
];

/// The number of screens of a layout (1 side by side, 2 stacked, 3 two by two).
pub(crate) fn screens(layout: u8) -> usize {
	if layout == 3 {
		4
	} else {
		2
	}
}

/// Where screen `i` of a layout is drawn, and its place in the grid (column, row).
fn tile(layout: u8, i: usize) -> (R, usize, usize) {
	let (cols, rows) = match layout {
		2 => (1, 2),
		3 => (2, 2),
		_ => (2, 1),
	};
	let (c, r) = (i % cols, i / cols);
	let w = (AREA.w - (cols as i32 - 1) * GAP) / cols as i32;
	let h = (AREA.h - (rows as i32 - 1) * GAP) / rows as i32;
	(R::new(AREA.x + c as i32 * (w + GAP), AREA.y + r as i32 * (h + GAP), w, h), c, r)
}

impl Ui {
	/// The set-up opens (after the layout was chosen, or from the stream menu).
	pub(crate) fn open_split(&mut self) {
		self.split_open = true;
		self.split_focus = 0;
		self.split_note = None;
		self.route = Route::Split;
		self.stream.menu_open = false;
	}

	/// The set-up closes: the screens show (`play`), or split screen ends.
	fn close_split(&mut self, play: bool) {
		self.split_open = false;
		self.route = Route::Home;
		if !play {
			self.act(Action::StopSplit);
		}
	}

	fn main_live(&self) -> bool {
		matches!(self.app.client, ClientState::Streaming(_))
	}

	/// The screen whose connecting view shows (as the first screen's): chosen just now and not yet playing or failed.
	pub(crate) fn split_connecting_pane(&self) -> Option<(u8, SplitPaneInfo)> {
		let p = self.split_connecting?;
		let pane = self.app.split.panes.get(p as usize)?.clone();
		let busy = !pane.live && !pane.id.is_empty() && (pane.password.is_some() || matches!(pane.state.as_str(), "Connecting" | "Checking" | ""));
		busy.then_some((p, pane))
	}

	pub(crate) fn split_input(&mut self, ev: Ev) {
		// A screen connecting: Circle gives it up, Cross types the password its host asks for.
		if let Some((p, pane)) = self.split_connecting_pane() {
			match ev {
				Ev::Press(buttons::CIRCLE) => {
					self.split_connecting = None;
					self.act(Action::SplitStopPane(p));
				}
				Ev::Press(buttons::CROSS) if pane.password.is_some() => self.split_password_keyboard(p as usize),
				_ => {}
			}
			return;
		}
		self.split_connecting = None;
		let layout = self.app.split.layout.max(1);
		let n = screens(layout);
		// Focus: the screens, then Play (n), Leave (n + 1), the layout button (n + 2, top right).
		let f = self.split_focus.min(n + 2);
		match ev {
			Ev::Nav(Dir::Down) if f == n + 2 => self.split_focus = 0,
			Ev::Nav(Dir::Left) if f == n + 2 => self.split_focus = 0,
			Ev::Nav(_) if f == n + 2 => {}
			Ev::Press(buttons::CROSS) if f == n + 2 => {
				self.modal = Some(Modal::Dialog(Dialog::split_layout_at(self.lang(), layout)));
			}
			Ev::Nav(Dir::Up) if f < n && tile(layout, f).2 == 0 => self.split_focus = n + 2,
			Ev::Press(buttons::TRIANGLE) => self.act(Action::SplitHighlight(0)),
			Ev::Nav(dir) if f < n => {
				let (_, c, r) = tile(layout, f);
				let cols = if layout == 2 { 1 } else { 2 };
				let rows = if layout == 1 { 1 } else { 2 };
				let at = |c: usize, r: usize| r * cols + c;
				self.split_focus = match dir {
					Dir::Left if c > 0 => at(c - 1, r),
					Dir::Right if c + 1 < cols => at(c + 1, r),
					Dir::Up if r > 0 => at(c, r - 1),
					Dir::Down if r + 1 < rows => at(c, r + 1),
					Dir::Down => n,
					_ => f,
				};
			}
			Ev::Nav(Dir::Left) => self.split_focus = n,
			Ev::Nav(Dir::Right) => self.split_focus = n + 1,
			Ev::Nav(Dir::Up) => self.split_focus = 0,
			Ev::Nav(_) => {}
			// A screen whose host asks for a password: Cross types it (the host's Allow works as well meanwhile).
			Ev::Press(buttons::CROSS) if f < n && self.app.split.panes.get(f).is_some_and(|p| p.password.is_some()) => {
				self.split_password_keyboard(f);
			}
			Ev::Press(buttons::CROSS) if f < n => {
				self.start_pick(crate::ui::Pick::Split(f as u8));
			}
			Ev::Press(buttons::SQUARE) if f < n && self.app.split.panes.get(f).is_some_and(|p| !p.id.is_empty()) => {
				if f == 0 {
					self.flow.user_disconnect = true;
					self.act(Action::Disconnect);
				} else {
					self.act(Action::SplitStopPane(f as u8));
				}
			}
			Ev::Press(buttons::CROSS) if f == n => {
				if self.main_live() {
					self.close_split(true);
				} else {
					self.split_note = Some("Choose the device of screen 1 first.");
				}
			}
			Ev::Press(buttons::CROSS) => self.close_split(false),
			Ev::Press(buttons::OPTIONS) if self.main_live() => self.close_split(true),
			Ev::Press(buttons::L1) => self.act(Action::SplitMovePlayer { player: 0, forward: false }),
			Ev::Press(buttons::R1) => self.act(Action::SplitMovePlayer { player: 0, forward: true }),
			Ev::Press(buttons::CIRCLE) => {
				let play = self.main_live();
				self.close_split(play);
			}
			_ => {}
		}
	}

	/// The keyboard for the password screen `f`'s host asks for.
	fn split_password_keyboard(&mut self, f: usize) {
		let l = self.lang();
		let wrong = self.app.split.panes.get(f).and_then(|p| p.password) == Some(true);
		let mut kb = crate::keyboard::Keyboard::new(
			crate::keyboard::KbPurpose::SplitPassword { pane: f as u8 },
			tr(l, "Enter password"),
			tr(l, if wrong { "That password was not accepted. Try again, or allow it on the other device." } else { "The other device asks for its password. Someone there can allow it instead." }),
			"",
			true,
		);
		kb.max_len = 64;
		self.modal = Some(Modal::Keyboard(kb));
	}

	/// A device chosen for a screen: the first is the main session, the others split sessions (with the same
	/// connecting view as the first).
	pub(crate) fn split_connect(&mut self, pane: u8, id: String) {
		self.modal = None;
		self.split_note = None;
		if pane == 0 {
			self.connect(&id, false);
		} else {
			self.split_connecting = Some(pane);
			self.act(Action::SplitPane { pane, id });
		}
	}

	/// Screen `p`'s connecting view: as the first screen's (spinner, the device, where it is), over the set-up.
	fn draw_split_connecting(&self, s: &mut Scene, anim: &mut bool, p: u8, pane: &SplitPaneInfo) -> Option<FocusTarget> {
		let l = s.lang;
		let cx = crate::gfx::SW / 2;
		crate::ui::brand_left(s);
		widgets::spinner(s, cx as f32, 372.0, 46.0, 9.0, self.now, ACCENT_FG);
		*anim = true;
		let name = self.device_name(&pane.id);
		let id = widgets::group_id(&pane.id);
		s.text_c_fit(cx, 524, Face::Display, T_TITLE, TEXT, &name, 1400);
		if id != name {
			s.text_c(cx, 578, Face::Body, 34, MUTED, &id);
		}
		let what = trf(l, "Connecting screen {}\u{2026}", &[&(p + 1).to_string()]);
		s.text_c(cx, 672, Face::Strong, T_BODY, TEXT, &what);
		let mut hints = Vec::new();
		match pane.password {
			Some(wrong) => {
				let msg = if wrong { "That password was not accepted. Try again, or allow it on the other device." } else { "The other device asks for its password. Someone there can allow it instead." };
				s.text_c(cx, 740, Face::Body, T_SMALL, WARN_FG, tr(l, msg));
				hints.push((Glyph::Cross, tr(l, "Enter password")));
			}
			None if pane.state == "Checking" => {
				s.text_c(cx, 740, Face::Body, T_SMALL, MUTED, tr(l, "Checking\u{2026}"));
			}
			None => {}
		}
		hints.push((Glyph::Circle, tr(l, "Cancel")));
		widgets::hint_bar(s, &hints);
		None
	}

	/// The name of a device as the home screen shows it.
	fn device_name(&self, id: &str) -> String {
		self.cards().into_iter().find(|c| c.id == id).map(|c| c.name).unwrap_or_else(|| widgets::group_id(id))
	}

	pub(crate) fn draw_split(&self, s: &mut Scene, anim: &mut bool) -> Option<FocusTarget> {
		if let Some((p, pane)) = self.split_connecting_pane() {
			return self.draw_split_connecting(s, anim, p, &pane);
		}
		let l = s.lang;
		let layout = self.app.split.layout.max(1);
		let n = screens(layout);
		let sub = match layout {
			2 => "2 stacked",
			3 => "2\u{00d7}2 (four)",
			_ => "2 side by side",
		};
		s.text_fit(SAFE_X, 128, Face::Display, T_TITLE, TEXT, tr(l, "Split screen"), 1100);
		s.text_fit(SAFE_X, 180, Face::Body, T_BODY, MUTED, tr(l, "L1 / R1 move your controller to another screen, Triangle finds it."), 1150);
		let f = self.split_focus.min(n + 2);
		let mut focus = None;
		// The layout in force, as the home screen's button (lit): Cross changes it.
		{
			let label = tr(l, sub);
			let lw = s.measure(Face::Strong, T_SMALL, label);
			let b = R::new(SAFE_R - lw - 112, 80, lw + 112, 64);
			s.hit(b, Hit::SplitTile(n + 2));
			s.rrect(b, 16, ACCENT_SOFT);
			s.stroke(b, 16, 2, ACCENT);
			let ic = R::new(b.x + 22, b.y + 14, 44, 36);
			let cells: Vec<R> = match layout {
				1 => vec![R::new(ic.x, ic.y, 20, 36), R::new(ic.x + 24, ic.y, 20, 36)],
				2 => vec![R::new(ic.x, ic.y, 44, 16), R::new(ic.x, ic.y + 20, 44, 16)],
				_ => vec![R::new(ic.x, ic.y, 20, 16), R::new(ic.x + 24, ic.y, 20, 16), R::new(ic.x, ic.y + 20, 20, 16), R::new(ic.x + 24, ic.y + 20, 20, 16)],
			};
			for c in cells {
				s.rrect(c, 4, ACCENT_FG);
			}
			s.text(b.x + 84, base(b.y, b.h, T_SMALL), Face::Strong, T_SMALL, TEXT, label);
			if f == n + 2 {
				focus = Some(FocusTarget { r: b, rad: 16, scope: 0x80 });
			}
		}
		for i in 0..n {
			let (r, _, _) = tile(layout, i);
			let on = f == i;
			s.hit(r, Hit::SplitTile(i));
			widgets::card(s, r, on);
			let pane = self.app.split.panes.get(i).cloned().unwrap_or_default();
			let mut y = r.y + 64;
			s.text(r.x + 32, y, Face::Strong, T_SMALL, MUTED, &trf(l, "Screen {}", &[&(i + 1).to_string()]));
			y += 64;
			if pane.id.is_empty() {
				s.text_fit(r.x + 32, y, Face::Display, T_CARD, ACCENT_FG, tr(l, "Choose a device"), r.w - 64);
			} else {
				s.text_fit(r.x + 32, y, Face::Display, T_CARD, TEXT, &self.device_name(&pane.id), r.w - 64);
				let (state, ink) = if pane.live {
					(tr(l, "Connected").to_string(), OK_FG)
				} else if let Some(wrong) = pane.password {
					(tr(l, if wrong { "Wrong password: Cross to try again" } else { "Password needed: Cross, or allow it there" }).to_string(), WARN_FG)
				} else if pane.state.is_empty() {
					(String::new(), MUTED)
				} else {
					(tr(l, &pane.state).to_string(), MUTED)
				};
				if !state.is_empty() {
					s.text_fit(r.x + 32, y + 48, Face::Body, T_SMALL, ink, &state, r.w - 64);
				}
			}
			// The controllers that play this screen.
			let mut x = r.x + 32;
			let py = r.bottom() - 32 - widgets::PILL_H;
			let mut any = false;
			for &(player, p) in &self.app.split.players {
				if p as usize != i {
					continue;
				}
				any = true;
				let (fg, bg) = PLAYER_INK[player as usize % 4];
				let label = trf(l, "Controller {}", &[&(player + 1).to_string()]);
				// "Here I am": the chip of a controller that asked pulses with a glow.
				if self.app.split.flash.contains(&player) {
					*anim = true;
					let w = widgets::pill_width(s, &label, false);
					let p = (self.now % 600) as f32 / 600.0;
					let k = 1.0 - (p * 2.0 - 1.0).abs();
					let chip = R::new(x, py, w, widgets::PILL_H);
					s.glow(chip, widgets::PILL_H / 2, 10 + (14.0 * k) as i32, fg.fade(0.35 + 0.5 * k));
					s.stroke(R::new(x - 4, py - 4, w + 8, widgets::PILL_H + 8), widgets::PILL_H / 2 + 4, 3, fg.fade(0.5 + 0.5 * k));
				}
				x += widgets::pill(s, x, py, &label, fg, bg, None) + 12;
			}
			if !any {
				s.text(r.x + 32, py + 36, Face::Body, T_SMALL, FAINT, tr(l, "No controller"));
			}
			if on {
				focus = Some(FocusTarget { r, rad: RADIUS, scope: 0x80 });
			}
		}
		// Play, Leave split screen.
		let play = R::new(SAFE_X, BTN_Y, BTN_W, BTN_H);
		let leave = R::new(SAFE_X + BTN_W + 24, BTN_Y, BTN_W + 80, BTN_H);
		s.hit(play, Hit::SplitTile(n));
		s.hit(leave, Hit::SplitTile(n + 1));
		widgets::button(s, play, tr(l, "Play"), Btn::Primary, f == n, self.main_live());
		widgets::button(s, leave, tr(l, "Leave split screen"), Btn::Neutral, f == n + 1, true);
		if f == n {
			focus = Some(FocusTarget { r: play, rad: 18, scope: 0x80 });
		} else if f == n + 1 {
			focus = Some(FocusTarget { r: leave, rad: 18, scope: 0x80 });
		}
		if let Some(note) = self.split_note {
			s.text_fit(leave.right() + 40, BTN_Y + 52, Face::Body, T_SMALL, WARN_FG, tr(l, note), SAFE_R - leave.right() - 40);
		}
		let mut hints = vec![(Glyph::Cross, tr(l, if f < n { "Choose device" } else { "Select" }))];
		if f < n && self.app.split.panes.get(f).is_some_and(|p| !p.id.is_empty()) {
			hints.push((Glyph::Square, tr(l, "Disconnect")));
		}
		hints.push((Glyph::L1, tr(l, "Move my controller")));
		hints.push((Glyph::Triangle, tr(l, "Find my controller")));
		hints.push((Glyph::Circle, tr(l, "Back")));
		widgets::hint_bar(s, &hints);
		focus
	}
}
