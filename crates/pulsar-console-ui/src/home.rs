//! Home: the Connect row (Enter ID, recent and nearby hosts), the hosting card and Settings.

use crate::gfx::Color;
use crate::keyboard::{KbPurpose, Keyboard};
use crate::entry::EntryState;
use crate::gfx::{round_i, R, SW};
use crate::i18n::{tr, trf};
use crate::modal::{Dialog, DialogKind, Modal};
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::ui::{ago, header, Anim, FocusTarget, Route, Ui};
use crate::widgets::{self, Btn, Glyph};

const CARD_W: i32 = 320;
const CARD_H: i32 = 288;
const GAP: i32 = 24;
const ROW1_Y: i32 = 244;
const ROW2_Y: i32 = 628;
const ROW2_H: i32 = 316;
const HOST_R: R = R::new(SAFE_X, ROW2_Y, 3 * CARD_W + 2 * GAP, ROW2_H);
const SET_R: R = R::new(
	SAFE_X + 3 * CARD_W + 3 * GAP,
	ROW2_Y,
	2 * CARD_W + GAP,
	ROW2_H,
);
/// Width of the window the Connect row scrolls in.
const WINDOW_W: i32 = SAFE_R - SAFE_X;
const SCROLL_MS: u64 = 160;

/// One host of the Connect row: a saved host, a host seen on the network, or both.
pub(crate) struct HostCard {
	pub id: String,
	pub name: String,
	pub saved: bool,
	pub lan: bool,
	pub online: Option<bool>,
	pub last_used: u64,
	pub icon: HostIcon,
	pub color: u8,
	/// Where it announced itself on this network (hosts seen there).
	pub address: String,
	pub favorite: bool,
}

/// A saved host's tile colours (fill, ink), by [`SavedHost::color`].
pub(crate) fn host_colors(i: u8) -> (Color, Color) {
	match i as usize % HOST_COLORS {
		0 => (ACCENT_SOFT, ACCENT_FG),
		1 => (CYAN_SOFT, CYAN_FG),
		2 => (OK_SOFT, OK_FG),
		3 => (WARN_SOFT, WARN_FG),
		4 => (DANGER_SOFT, DANGER_FG),
		_ => (Color::hex(0x35265a), Color::hex(0xc6a8ff)),
	}
}

/// The colours by name, in the order of [`host_colors`].
pub(crate) const COLOR_NAMES: [&str; HOST_COLORS] = ["Blue", "Cyan", "Green", "Orange", "Red", "Violet"];
pub(crate) const ICON_NAMES: [&str; 7] = ["Letter", "PC", "Laptop", "Console", "TV", "Phone", "Controller"];

/// The header's items in focus order (the update pill only while one is offered).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderItem {
	Update,
	/// Close Pulsar (asks first), left of the Split screen button.
	Quit,
	/// The small Split screen button left of the console's name.
	Split,
	Name,
	Relay,
}

/// `HomeState::row` of the header's update pill (above the Connect row while an update is offered).
pub(crate) const TOP: usize = 2;

pub(crate) struct HomeState {
	/// 0 = the Connect row, 1 = the row below, [`TOP`] = the update pill in the header.
	pub row: usize,
	/// The header item under the focus while `row` is [`TOP`] (index into `Ui::header_items`).
	pub top: HeaderItem,
	/// Words the hosts are filtered by (Triangle on the home screen); empty = all.
	pub search: String,
	/// Card of the Connect row; 0 is "Enter ID".
	pub col: usize,
	/// 0 = hosting card, 1 = Settings.
	pub low: usize,
	pub scroll: Anim,
	/// Host under the focus, so that it stays there when the list changes.
	pub focus_id: Option<String>,
	/// Cross went down on a saved host at this time: a short press connects on release, a
	/// long one opens the host menu.
	pub cross_down: Option<u64>,
}

impl HomeState {
	pub fn new() -> HomeState {
		HomeState {
			row: 0,
			top: HeaderItem::Relay,
			search: String::new(),
			col: 0,
			low: 0,
			scroll: Anim::new(0.0, SCROLL_MS),
			focus_id: None,
			cross_down: None,
		}
	}
}

/// The Connect row's cards before the hosts: Enter ID.
pub(crate) const FIXED: usize = 1;

fn card_x(col: usize) -> i32 {
	col as i32 * (CARD_W + GAP)
}

impl Ui {
	/// The keyboard for this console's name (home screen header, Settings › About › This PS5).
	pub(crate) fn rename_console(&mut self) {
		let l = self.lang();
		let mut kb = Keyboard::new(
			KbPurpose::ConsoleName,
			tr(l, "Name of this PS5"),
			tr(l, "Other devices see this PS5 by this name. Leave it empty to use your profile\u{2019}s name."),
			&self.app.console_name,
			false,
		);
		kb.allow_empty = true;
		kb.max_len = 32;
		self.modal = Some(Modal::Keyboard(kb));
	}

	/// The header's items, left to right.
	pub(crate) fn header_items(&self) -> Vec<HeaderItem> {
		let mut v = Vec::new();
		if self.app.update.version().is_some() {
			v.push(HeaderItem::Update);
		}
		v.push(HeaderItem::Quit);
		v.push(HeaderItem::Split);
		v.push(HeaderItem::Name);
		v.push(HeaderItem::Relay);
		v
	}

	/// Saved hosts (most recently used first), then hosts that are only on the network.
	pub(crate) fn cards(&self) -> Vec<HostCard> {
		let mut saved: Vec<&SavedHost> = self.app.saved.iter().collect();
		// Favourites first, then the most recently used.
		saved.sort_by_key(|h| (std::cmp::Reverse(h.favorite), std::cmp::Reverse(h.last_used_unix)));
		let mut out: Vec<HostCard> = saved
			.into_iter()
			.map(|h| {
				let lan = self.app.discovered.iter().any(|d| d.id == h.id);
				HostCard {
					id: h.id.clone(),
					name: if h.name.trim().is_empty() {
						widgets::group_id(&h.id)
					} else {
						h.name.clone()
					},
					saved: true,
					lan,
					online: if lan { Some(true) } else { h.online },
					last_used: h.last_used_unix,
					icon: h.icon,
					color: h.color,
					favorite: h.favorite,
					address: self.app.discovered.iter().find(|d| d.id == h.id).map(|d| d.address.clone()).unwrap_or_default(),
				}
			})
			.collect();
		for d in &self.app.discovered {
			if !out.iter().any(|c| c.id == d.id) {
				out.push(HostCard {
					id: d.id.clone(),
					name: if d.name.trim().is_empty() {
						widgets::group_id(&d.id)
					} else {
						d.name.clone()
					},
					saved: false,
					lan: true,
					online: Some(true),
					last_used: 0,
					icon: HostIcon::Letter,
					color: 1,
					address: d.address.clone(),
					favorite: false,
				});
			}
		}
		// Search: every word in the name or the ID.
		let words: Vec<String> = self.home.search.split_whitespace().map(|w| w.to_lowercase()).collect();
		if !words.is_empty() {
			out.retain(|c| {
				let hay = format!("{} {} {}", c.name.to_lowercase(), c.id, c.address);
				words.iter().all(|w| hay.contains(w.as_str()))
			});
		}
		out
	}

	/// The Connect row picks a device (Enter ID, a card, or search); Circle goes back to where the pick began.
	/// For Connect at start, Square turns it off.
	fn pick_input(&mut self, pick: crate::ui::Pick, ev: Ev) {
		let cards = self.cards();
		self.home.row = 0;
		match ev {
			Ev::Nav(Dir::Left) => self.home_focus_card(self.home.col.saturating_sub(1)),
			Ev::Nav(Dir::Right) => self.home_focus_card(self.home.col + 1),
			Ev::Press(buttons::CROSS) if self.home.col == 0 => {
				self.entry = EntryState::new(ID_DIGITS);
				self.route = Route::EnterId;
			}
			Ev::Press(buttons::CROSS) => {
				if let Some(card) = cards.get(self.home.col - FIXED) {
					let id = card.id.clone();
					self.picked(id);
				}
			}
			Ev::Press(buttons::SQUARE) if pick == crate::ui::Pick::Autoconnect => self.picked(String::new()),
			Ev::Press(buttons::TRIANGLE) => {
				let l = self.lang();
				let mut kb = Keyboard::new(
					KbPurpose::Search,
					tr(l, "Search"),
					tr(l, "A name, an ID or an address. Leave it empty to see all."),
					&self.home.search,
					false,
				);
				kb.allow_empty = true;
				self.modal = Some(Modal::Keyboard(kb));
			}
			Ev::Press(buttons::CIRCLE) => {
				self.pick = None;
				self.route = if pick == crate::ui::Pick::Autoconnect { Route::Settings } else { Route::Split };
			}
			_ => {}
		}
	}

	/// A device was picked (a card, an ID, an address; empty: none): a split screen connects to it and the set-up
	/// shows again; Connect at start takes it and Settings show again.
	pub(crate) fn picked(&mut self, id: String) {
		match self.pick.take() {
			Some(crate::ui::Pick::Split(pane)) => {
				self.route = Route::Split;
				if !id.is_empty() {
					self.split_connect(pane, id);
				}
			}
			Some(crate::ui::Pick::Autoconnect) => {
				self.route = Route::Settings;
				self.apply_setting(SettingChange::Autoconnect(id));
			}
			None => {}
		}
	}

	/// The home screen's Connect row picks a device for `pick`.
	pub(crate) fn start_pick(&mut self, pick: crate::ui::Pick) {
		self.pick = Some(pick);
		self.route = Route::Home;
		self.home.row = 0;
		self.home_focus_card(0);
	}

	/// The pointer over a card of the Connect row: the focus goes there (the row scrolls to show it).
	pub(crate) fn home_focus_card(&mut self, col: usize) {
		let cards = self.cards();
		self.home.row = 0;
		self.home.col = col.min(cards.len() + FIXED - 1);
		self.home_focus_changed(cards.len());
		self.home.focus_id = self.home.col.checked_sub(FIXED).and_then(|i| cards.get(i)).map(|c| c.id.clone());
	}

	/// After the host lists changed: keep the focus on the same host and in range.
	pub(crate) fn home_sync(&mut self) {
		let cards = self.cards();
		if self.home.col >= FIXED {
			let same = self
				.home
				.focus_id
				.as_ref()
				.and_then(|id| cards.iter().position(|c| &c.id == id));
			self.home.col = match same {
				Some(i) => i + FIXED,
				None => self.home.col.min(cards.len() + FIXED - 1),
			};
		}
		self.home_focus_changed(cards.len());
		self.home.focus_id = self
			.home
			.col
			.checked_sub(FIXED)
			.and_then(|i| cards.get(i))
			.map(|c| c.id.clone());
	}

	/// Scrolls the Connect row so that the focused card is inside the safe area.
	fn home_focus_changed(&mut self, n_cards: usize) {
		let x = card_x(self.home.col);
		let total = card_x(n_cards + FIXED - 1) + CARD_W;
		let max = (total - WINDOW_W).max(0);
		let mut t = round_i(self.home.scroll_target());
		if x < t {
			t = x;
		}
		if x + CARD_W > t + WINDOW_W {
			t = x + CARD_W - WINDOW_W;
		}
		let t = t.clamp(0, max);
		self.home.scroll.set(t as f32, self.now);
	}

	/// Resolves a Cross press on a saved host: called on every input sample.
	pub(crate) fn home_tick(&mut self) {
		let Some(t0) = self.home.cross_down else {
			return;
		};
		let on_home = self.view() == crate::ui::View::Browse
			&& self.route == Route::Home
			&& self.modal.is_none()
			&& self.incoming().is_none();
		let card = self
			.home
			.col
			.checked_sub(FIXED)
			.and_then(|i| self.cards().into_iter().nth(i));
		let (true, 0, Some(card)) = (on_home, self.home.row, card) else {
			self.home.cross_down = None;
			return;
		};
		if self.pad.held & buttons::CROSS == 0 {
			self.home.cross_down = None;
			self.touched = true;
			self.connect(&card.id, true);
		} else if self.now >= t0 + LONG_PRESS_MS {
			self.home.cross_down = None;
			self.touched = true;
			self.modal = Some(Modal::Dialog(Dialog::host_menu(self.lang(), &card.id, &card.name)));
		}
	}

	pub(crate) fn home_input(&mut self, ev: Ev) {
		if let Some(pick) = self.pick {
			self.pick_input(pick, ev);
			return;
		}
		let cards = self.cards();
		// Anything else while Cross is held on a host drops that press.
		if ev != Ev::Press(buttons::CROSS) {
			self.home.cross_down = None;
		}
		let items = self.header_items();
		// The pill went away under the focus (no update any more): back to the cards.
		if self.home.row == TOP && !items.contains(&self.home.top) {
			self.home.row = 0;
			self.home.top = HeaderItem::Relay;
			// This press only brings the focus back where it can be seen.
			return;
		}
		match ev {
			Ev::Nav(dir) => {
				match (self.home.row, dir) {
					// Up from the cards: the update pill when one is offered, else the console's name.
					(0, Dir::Up) => {
						self.home.row = TOP;
						self.home.top = if items.contains(&HeaderItem::Update) { HeaderItem::Update } else { HeaderItem::Name };
					}
					(TOP, dir) => {
						// The name sits above the relay status at the right; the update pill is at the left.
						let at = |it: HeaderItem| items.contains(&it).then_some(it);
						let next = match (self.home.top, dir) {
							(HeaderItem::Relay, Dir::Up) => at(HeaderItem::Name),
							(HeaderItem::Name, Dir::Down) => at(HeaderItem::Relay),
							// Left of the name: the Split screen button, then the update pill.
							(HeaderItem::Name, Dir::Left) => at(HeaderItem::Split),
							(HeaderItem::Split, Dir::Left) => at(HeaderItem::Quit),
							(HeaderItem::Quit | HeaderItem::Relay, Dir::Left) => at(HeaderItem::Update),
							(HeaderItem::Update, Dir::Right) => at(HeaderItem::Quit),
							(HeaderItem::Quit, Dir::Right) => at(HeaderItem::Split),
							(HeaderItem::Split, Dir::Right) => at(HeaderItem::Name),
							(HeaderItem::Update | HeaderItem::Quit | HeaderItem::Split | HeaderItem::Relay, Dir::Down) => {
								self.home.row = 0;
								None
							}
							_ => None,
						};
						if let Some(i) = next {
							self.home.top = i;
						}
					}
					(0, Dir::Left) => self.home.col = self.home.col.saturating_sub(1),
					(0, Dir::Right) => self.home.col = (self.home.col + 1).min(cards.len() + FIXED - 1),
					(0, Dir::Down) => {
						// The card below the focused one.
						let cx = SAFE_X + card_x(self.home.col)
							- round_i(self.home.scroll_target())
							+ CARD_W / 2;
						self.home.low = if cx < HOST_R.right() + GAP / 2 { 0 } else { 1 };
						self.home.row = 1;
					}
					(1, Dir::Left) => self.home.low = 0,
					(1, Dir::Right) => self.home.low = 1,
					(1, Dir::Up) => self.home.row = 0,
					_ => {}
				}
				self.home_focus_changed(cards.len());
				self.home.focus_id = self
					.home
					.col
					.checked_sub(FIXED)
					.and_then(|i| cards.get(i))
					.map(|c| c.id.clone());
			}
			Ev::Press(buttons::TRIANGLE) => {
				let l = self.lang();
				let mut kb = Keyboard::new(
					KbPurpose::Search,
					tr(l, "Search"),
					tr(l, "A name, an ID or an address. Leave it empty to see all."),
					&self.home.search,
					false,
				);
				kb.allow_empty = true;
				self.modal = Some(Modal::Keyboard(kb));
			}
			Ev::Press(buttons::CROSS) if self.home.row == TOP => match self.home.top {
				HeaderItem::Update => self.show_update(),
				HeaderItem::Quit => self.modal = Some(Modal::Dialog(Dialog::exit(self.lang()))),
				HeaderItem::Split if self.app.split.layout != 0 => self.open_split(),
				HeaderItem::Split => self.modal = Some(Modal::Dialog(Dialog::split_layout(self.lang()))),
				HeaderItem::Name => self.rename_console(),
				HeaderItem::Relay => self.flow.relay_details = true,
			},
			Ev::Press(buttons::CROSS) => match (self.home.row, self.home.col, self.home.low) {
				(0, 0, _) => {
					self.entry = EntryState::new(ID_DIGITS);
					self.route = Route::EnterId;
				}
				(0, c, _) => {
					if let Some(card) = cards.get(c - FIXED) {
						if card.saved {
							// Decided on release or after the long-press time.
							self.home.cross_down = Some(self.now);
						} else {
							let id = card.id.clone();
							self.connect(&id, true);
						}
					}
				}
				(_, _, 0) => self.host_toggle(),
				_ => {
					self.setv.enter();
					self.route = Route::Settings;
				}
			},
			Ev::Press(buttons::OPTIONS) if self.home.row == 1 && self.home.low == 0 => {
				if let HostState::Running { session, .. } = &self.app.host {
					let peer = session.as_ref().map(|s| s.peer.clone());
					let blocked = session.as_ref().is_some_and(|s| s.blocked);
					let watching = session.as_ref().map(|s| s.watching.clone()).unwrap_or_default();
					let id = session.as_ref().map_or(0, |s| s.id);
					self.modal = Some(Modal::Dialog(Dialog::host_tools(self.lang(), id, peer.as_deref(), blocked, &watching, !self.app.copies.is_empty())));
				}
			}
			Ev::Press(buttons::OPTIONS) => {
				if self.home.row == 0 && self.home.col >= FIXED {
					if let Some(card) = cards.get(self.home.col - FIXED) {
						let l = self.lang();
						let password = self.app.saved.iter().any(|h| h.id == card.id && h.password.is_some());
						self.modal = Some(Modal::Dialog(if card.saved {
							Dialog::host_menu_for(l, &card.id, &card.name, card.favorite, password)
						} else {
							Dialog::save_host(l, &card.id, &card.name, &card.address)
						}));
					}
				}
			}
			Ev::Press(buttons::SQUARE) if self.home.row == 0 && self.home.col >= FIXED => {
				if let Some(card) = cards.get(self.home.col - FIXED).filter(|c| c.saved) {
					self.modal = Some(Modal::Dialog(Dialog::forget(self.lang(), &card.id, &card.name)));
				}
			}
			Ev::Press(buttons::CIRCLE) => self.modal = Some(Modal::Dialog(Dialog::exit(self.lang()))),
			_ => {}
		}
	}

	/// Cross on the hosting card.
	fn host_toggle(&mut self) {
		match &self.app.host {
			HostState::Stopped | HostState::Failed(_) => self.act(Action::HostStart),
			HostState::Starting => self.act(Action::HostStop),
			HostState::Running {
				session: Some(sess),
				..
			} => {
				let peer = sess.peer.clone();
				let l = self.lang();
				self.modal = Some(Modal::Dialog(Dialog::new(
					DialogKind::StopHosting,
					tr(l, "Stop hosting?"),
					&trf(l, "{} is connected and will be disconnected.", &[&peer]),
					&[
						(tr(l, "Keep hosting"), Btn::Neutral),
						(tr(l, "Stop hosting"), Btn::Danger),
					],
				)));
			}
			HostState::Running { .. } => self.act(Action::HostStop),
		}
	}

	pub(crate) fn draw_home(&self, s: &mut Scene, anim: &mut bool) -> Option<FocusTarget> {
		let l = s.lang;
		let picking = self.pick;
		match picking {
			Some(crate::ui::Pick::Split(pane)) => crate::ui::title_bar(
				s,
				&trf(l, "Screen {}", &[&(pane + 1).to_string()]),
				tr(l, "Choose the device this part of the screen shows."),
			),
			Some(crate::ui::Pick::Autoconnect) => crate::ui::title_bar(
				s,
				tr(l, "Connect at start"),
				tr(l, "When Pulsar opens, it connects to this device at once."),
			),
			None => {}
		}
		let head = if picking.is_none() {
			let head = header(
				s,
				&self.app.console_name,
				&self.app.app_version,
				self.app.relay_health,
				&self.app.update,
				self.app.split.layout != 0,
				self.app.user_avatar.as_ref(),
				self.app.refresh_hz,
				self.app.output_lines,
			);
			if let Some(u) = head.update {
				s.hit(u, crate::ui::Hit::Header(HeaderItem::Update));
			}
			s.hit(head.quit, crate::ui::Hit::Header(HeaderItem::Quit));
			s.hit(head.split, crate::ui::Hit::Header(HeaderItem::Split));
			s.hit(head.name, crate::ui::Hit::Header(HeaderItem::Name));
			s.hit(head.relay, crate::ui::Hit::Header(HeaderItem::Relay));
			Some(head)
		} else {
			None
		};
		let cards = self.cards();
		let scroll = round_i(self.home.scroll.get(self.now));
		*anim |= self.home.scroll.active(self.now);
		let mut hints: Vec<(Glyph, &str)> = Vec::new();

		// Row 1: Connect (under the title while a split screen's device is picked).
		let tw = if picking.is_some() { 0 } else { s.text(SAFE_X, 212, Face::Display, T_SECTION, TEXT, tr(l, "Connect")) };
		// The search in force, as a pill after the heading.
		if !self.home.search.is_empty() {
			let label = trf(l, "Search: {}", &[&self.home.search]);
			widgets::pill(s, SAFE_X + tw + 24, 184, &label, ACCENT_FG, ACCENT_SOFT, None);
		}
		s.push_clip(R::new(0, ROW1_Y - 4, SW, CARD_H + 8));
		for i in 0..cards.len() + FIXED {
			let r = R::new(SAFE_X + card_x(i) - scroll, ROW1_Y, CARD_W, CARD_H);
			if r.right() < 0 || r.x > SW {
				continue;
			}
			let focused = self.home.row == 0 && self.home.col == i;
			s.hit(r, crate::ui::Hit::Card(i));
			match i {
				0 => self.draw_enter_card(s, r, focused),
				_ => self.draw_host_card(s, r, &cards[i - FIXED], focused),
			}
		}
		s.pop_clip();
		// Cards beyond the safe area are dimmed: they are a hint, not content.
		let max_scroll = (card_x(cards.len() + FIXED - 1) + CARD_W - WINDOW_W).max(0);
		let shade = R::new(0, ROW1_Y, SAFE_X - GAP, CARD_H);
		if scroll > 0 {
			s.grad_h(shade, BLACK.a(210), BLACK.a(0));
		}
		if scroll < max_scroll {
			s.grad_h(
				R::new(SW - shade.w, shade.y, shade.w, shade.h),
				BLACK.a(0),
				BLACK.a(210),
			);
		}
		if cards.is_empty() {
			let r = R::new(SAFE_X + card_x(FIXED), ROW1_Y, WINDOW_W - card_x(FIXED), CARD_H);
			s.rrect(r, RADIUS, SURFACE.a(120));
			s.stroke(r, RADIUS, 2, BORDER);
			widgets::mark(s, (r.x + 110) as f32, r.cy() as f32, 104.0, FAINT);
			let tx = r.x + 208;
			s.text(tx, r.y + 112, Face::Display, T_CARD, TEXT, tr(l, "No devices yet"));
			s.text_wrap(
				tx,
				r.y + 160,
				Face::Body,
				T_SMALL,
				MUTED,
				tr(l, "Devices you connect to are kept here. Pulsar devices on your network show up on their own."),
				r.w - 208 - 56,
				40,
				3,
				false,
			);
		}

		// Picking a split screen's device: the Connect row only.
		if picking.is_some() {
			let x = SAFE_X + card_x(self.home.col) - round_i(self.home.scroll_target());
			hints.push((Glyph::Cross, tr(l, if self.home.col == 0 { "Enter ID" } else { "Connect" })));
			hints.push((Glyph::Triangle, tr(l, "Search")));
			if picking == Some(crate::ui::Pick::Autoconnect) && !self.settings.autoconnect.is_empty() {
				hints.push((Glyph::Square, tr(l, "Off")));
			}
			hints.push((Glyph::Circle, tr(l, "Back")));
			widgets::hint_bar(s, &hints);
			return Some(FocusTarget { r: R::new(x, ROW1_Y, CARD_W, CARD_H), rad: RADIUS, scope: 0x10 });
		}
		let head = head.expect("drawn");

		// Row 2: this console.
		s.text(SAFE_X, 596, Face::Display, T_SECTION, TEXT, tr(l, "This PS5"));
		let host_focused = self.home.row == 1 && self.home.low == 0;
		let set_focused = self.home.row == 1 && self.home.low == 1;
		self.draw_host_tile(s, HOST_R, host_focused, anim);
		s.hit(HOST_R, crate::ui::Hit::Low(0));
		s.hit(SET_R, crate::ui::Hit::Low(1));
		widgets::card(s, SET_R, set_focused);
		let tile = R::new(SET_R.x + 36, SET_R.y + 36, 84, 84);
		widgets::icon_tile(s, tile, if set_focused { BORDER_STRONG } else { SURFACE3 });
		widgets::icon_gear(s, tile.cx() as f32, tile.cy() as f32, TEXT);
		s.text(
			SET_R.x + 36,
			SET_R.y + 186,
			Face::Display,
			T_CARD,
			TEXT,
			tr(l, "Settings"),
		);
		s.text_fit(
			SET_R.x + 36,
			SET_R.y + 228,
			Face::Body,
			T_SMALL,
			MUTED,
			tr(l, "Stream quality, hosting, network"),
			SET_R.w - 72,
		);

		// Hints follow the focus.
		if self.home.row == TOP {
			let items = self.header_items();
			let item = if items.contains(&self.home.top) { self.home.top } else { HeaderItem::Relay };
			let (r, label) = match item {
				HeaderItem::Update => (head.update.unwrap_or(head.relay), "Update"),
				HeaderItem::Quit => (head.quit, "Close Pulsar"),
				HeaderItem::Split => (head.split, "Split screen"),
				HeaderItem::Name => (head.name, "Rename"),
				HeaderItem::Relay => (head.relay, "Details"),
			};
			hints.push((Glyph::Cross, tr(l, label)));
			hints.push((Glyph::Circle, tr(l, "Exit")));
			widgets::hint_bar(s, &hints);
			return Some(FocusTarget { r, rad: 14, scope: 0x11 });
		}
		let focus = if self.home.row == 0 {
			if self.home.col == 0 {
				hints.push((Glyph::Cross, tr(l, "Enter ID")));
			} else {
				hints.push((Glyph::Cross, tr(l, "Connect")));
				match cards.get(self.home.col - FIXED) {
					Some(c) if c.saved => {
						hints.push((Glyph::Options, tr(l, "Options")));
						hints.push((Glyph::Square, tr(l, "Forget")));
					}
					Some(_) => hints.push((Glyph::Options, tr(l, "Save"))),
					None => {}
				}
			}
			hints.push((Glyph::Triangle, tr(l, "Search")));
			// The ring aims at where the card will be once the row has scrolled.
			let x = SAFE_X + card_x(self.home.col) - round_i(self.home.scroll_target());
			R::new(x, ROW1_Y, CARD_W, CARD_H)
		} else if self.home.low == 0 {
			hints.push((
				Glyph::Cross,
				tr(
					l,
					match &self.app.host {
						HostState::Stopped => "Start hosting",
						HostState::Failed(_) => "Try again",
						HostState::Starting => "Cancel",
						HostState::Running { .. } => "Stop hosting",
					},
				),
			));
			if matches!(self.app.host, HostState::Running { .. }) {
				hints.push((Glyph::Options, tr(l, "Options")));
			}
			HOST_R
		} else {
			hints.push((Glyph::Cross, tr(l, "Open")));
			SET_R
		};
		hints.push((Glyph::Circle, tr(l, "Exit")));
		widgets::hint_bar(s, &hints);
		Some(FocusTarget {
			r: focus,
			rad: RADIUS,
			scope: 0x10,
		})
	}

	fn draw_enter_card(&self, s: &mut Scene, r: R, focused: bool) {
		let l = s.lang;
		widgets::card(s, r, focused);
		let tile = R::new(r.x + 28, r.y + 28, 84, 84);
		widgets::icon_tile(s, tile, ACCENT);
		widgets::icon_keypad(s, tile.cx() as f32, tile.cy() as f32, ON_ACCENT);
		s.text(r.x + 28, r.y + 172, Face::Display, T_CARD, TEXT, tr(l, "Enter ID"));
		s.text_wrap(
			r.x + 28,
			r.y + 214,
			Face::Body,
			T_SMALL,
			MUTED,
			tr(l, "Connect to a device with its 9-digit ID"),
			r.w - 56,
			38,
			2,
			false,
		);
	}

	fn draw_host_card(&self, s: &mut Scene, r: R, c: &HostCard, focused: bool) {
		let l = s.lang;
		widgets::card(s, r, focused);
		let tile = R::new(r.x + 28, r.y + 28, 84, 84);
		let (tile_fill, tile_ink) = host_colors(c.color);
		// The host's own picture, unless an icon was chosen for it here.
		let picture = (c.icon == HostIcon::Letter).then(|| self.app.avatars.iter().find(|(id, _)| *id == c.id).map(|(_, a)| a)).flatten();
		match picture {
			Some(img) => s.image(tile, 18, img),
			None => widgets::icon_tile(s, tile, tile_fill),
		}
		// A favourite: a star at the card's top right (under the Nearby pill when both).
		if c.favorite {
			let (sx, sy) = ((r.right() - 46) as f32, (r.y + if c.lan { 112 } else { 52 }) as f32);
			widgets::icon_star(s, sx, sy, 15.0, WARN_FG);
		}
		// Saved: a small badge on the tile's corner.
		if c.saved {
			let (bx, by) = ((tile.right() - 4) as f32, (tile.bottom() - 4) as f32);
			s.circle(bx, by, 17.0, SURFACE);
			s.circle(bx, by, 14.0, ACCENT);
			widgets::icon_bookmark(s, bx, by, ON_ACCENT);
		}
		if picture.is_some() {
		} else if c.icon == HostIcon::Letter {
			s.text_c(
				tile.cx(),
				base(tile.y, tile.h, 46),
				Face::Display,
				46,
				tile_ink,
				&widgets::monogram(&c.name),
			);
		} else {
			widgets::host_icon(s, c.icon, tile.cx(), tile.cy(), tile_ink, tile_fill);
		}
		if c.lan {
			let nearby = tr(l, "Nearby");
			let pw = widgets::pill_width(s, nearby, false);
			widgets::pill(
				s,
				r.right() - 28 - pw,
				r.y + 28 + 19,
				nearby,
				CYAN_FG,
				CYAN_SOFT,
				None,
			);
		}
		let w = r.w - 56;
		// The name above, the ID (or the address it was reached at) under it, as the desktop app shows them.
		let id_line = if c.id.chars().all(|ch| ch.is_ascii_digit() || ch == ' ') { widgets::group_id(&c.id) } else { c.id.clone() };
		let unnamed = c.name.trim().is_empty() || c.name == widgets::group_id(&c.id) || c.name == c.id;
		let title = if unnamed { tr(l, "Pulsar device").to_string() } else { c.name.clone() };
		s.text_fit(r.x + 28, r.y + 172, Face::Display, T_CARD, if unnamed { MUTED } else { TEXT }, &title, w);
		s.text_fit(r.x + 28, r.y + 212, Face::Body, T_SMALL, MUTED, &id_line, w);
		// Status line: a dot with the state, then when it was last used.
		let (dot, label) = match c.online {
			Some(true) => (Some(OK_FG), tr(l, "Online")),
			Some(false) => (Some(FAINT), tr(l, "Offline")),
			None => (None, ""),
		};
		let when = ago(l, self.app.now_unix, c.last_used);
		let line = match (label.is_empty(), when.is_empty()) {
			(false, false) => format!("{label} \u{00b7} {when}"),
			(false, true) => label.to_string(),
			(true, false) => trf(l, "Used {}", &[&when]),
			(true, true) => tr(l, "Saved").to_string(),
		};
		let mut tx = r.x + 28;
		if let Some(d) = dot {
			s.circle(tx as f32 + 8.0, r.y as f32 + 244.0, 7.0, d);
			tx += 26;
		}
		let ink = if c.online == Some(true) { TEXT } else { MUTED };
		// A cut-off time says nothing: when both do not fit, the state alone.
		let room = r.right() - 28 - tx;
		let line = if !label.is_empty() && s.measure(Face::Body, T_SMALL, &line) > room {
			label.to_string()
		} else {
			line
		};
		s.text_fit(
			tx,
			r.y + 254,
			Face::Body,
			T_SMALL,
			ink,
			&line,
			r.right() - 28 - tx,
		);
	}

	fn draw_host_tile(&self, s: &mut Scene, r: R, focused: bool, anim: &mut bool) {
		let l = s.lang;
		widgets::card(s, r, focused);
		let pad = 36;
		let bx = r.x + pad;
		let inner_w = r.w - 2 * pad;
		// State colours and the pill.
		let (ink, soft, label, dot) = match &self.app.host {
			HostState::Stopped => (MUTED, SURFACE3, "Off", false),
			HostState::Starting => (WARN_FG, WARN_SOFT, "Starting", true),
			HostState::Failed(_) => (DANGER_FG, DANGER_SOFT, "Error", true),
			HostState::Running {
				session: Some(_), ..
			} => (CYAN_FG, CYAN_SOFT, "Streaming", true),
			HostState::Running { id: None, .. } => (WARN_FG, WARN_SOFT, "Registering", true),
			HostState::Running {
				relay_ok: false, ..
			} => (WARN_FG, WARN_SOFT, "Relay offline", true),
			HostState::Running { .. } => (OK_FG, OK_SOFT, "Ready", true),
		};
		let label = tr(l, label);
		let tile = R::new(bx, r.y + pad, 84, 84);
		let _ = soft;
		// Hosting: the mark sends out waves, as the Pulsar logo does (no tile behind it).
		if matches!(self.app.host, HostState::Running { .. }) {
			// The waves run on their own: the next frame is wanted even when nothing else changes.
			*anim = true;
			widgets::mark_waves(s, tile.cx() as f32, tile.cy() as f32, 84.0, ink, self.now, 4500);
		} else {
			widgets::mark(s, tile.cx() as f32, tile.cy() as f32, 72.0, ink);
		}
		let pw = widgets::pill_width(s, label, dot);
		widgets::pill(
			s,
			r.right() - pad - pw,
			r.y + pad + 19,
			label,
			ink,
			soft,
			dot.then_some(ink),
		);

		let tx = tile.right() + 24;
		let text_w = r.right() - pad - pw - 24 - tx;
		s.text(
			tx,
			r.y + pad + 36,
			Face::Display,
			T_CARD,
			TEXT,
			tr(l, "Host this PS5"),
		);
		let sub = match &self.app.host {
			HostState::Stopped => tr(l, "Play this PS5 from your other devices.").to_string(),
			HostState::Starting => tr(l, "Connecting to the relay\u{2026}").to_string(),
			HostState::Failed(_) => tr(l, "Hosting could not start.").to_string(),
			HostState::Running {
				session: Some(sess),
				id: Some(id),
				..
			} if sess.watchers > 0 => format!("ID {} \u{00b7} {}", widgets::group_id(id), trf(l, "+{} watching", &[&sess.watchers.to_string()])),
			HostState::Running {
				session: Some(_),
				id: Some(id),
				..
			} => format!("ID {}", widgets::group_id(id)),
			HostState::Running {
				session: Some(_), ..
			} => tr(l, "A device is connected.").to_string(),
			HostState::Running { id: None, .. } => {
				let why = self.app.relay_trouble.map_or("Waiting for an ID from the relay\u{2026}", RelayTrouble::text);
				tr(l, why).to_string()
			}
			HostState::Running { .. } => tr(l, "Enter this ID on the other device.").to_string(),
		};
		// What is being copied, the connected device's latest message, or the files it sent, instead.
		let copy = self.app.copies.iter().find(|c| c.hosting && c.state == CopyState::Running);
		let from_peer = matches!(&self.app.host, HostState::Running { session: Some(_), .. });
		let sub = match (copy, sub) {
			(Some(c), _) if from_peer => {
				let what = trf(l, if c.outgoing { "Sending {}" } else { "Receiving {}" }, &[&c.name]);
				match c.percent() {
					Some(p) => format!("{p} \u{00b7} {what}"),
					None => what,
				}
			}
			(_, sub) => sub,
		};
		let sub = match (self.app.host_chat.last().filter(|c| !c.mine), &self.app.host_received.last) {
			(Some(c), _) if from_peer && copy.is_none() => format!("\u{201c}{}\u{201d}", c.text),
			(None, Some(f)) if from_peer && copy.is_none() => trf(l, "Received {}", &[f]),
			_ => sub,
		};
		s.text_fit(tx, r.y + pad + 76, Face::Body, T_SMALL, MUTED, &sub, text_w);

		match &self.app.host {
			HostState::Stopped => {
				let b = R::new(bx, r.y + 160, 300, 76);
				widgets::button(s, b, tr(l, "Start hosting"), Btn::Primary, focused, true);
			}
			HostState::Starting
			| HostState::Running {
				id: None,
				session: None,
				..
			} => {
				widgets::spinner(
					s,
					bx as f32 + 26.0,
					r.y as f32 + 198.0,
					20.0,
					5.0,
					self.now,
					ink,
				);
				let label = tr(
					l,
					if self.app.host == HostState::Starting {
						"Starting\u{2026}"
					} else {
						"Getting an ID\u{2026}"
					},
				);
				s.text(bx + 68, r.y + 213, Face::Display, T_HEAD, MUTED, label);
				*anim = true;
			}
			HostState::Failed(reason) => {
				s.text_wrap(
					bx,
					r.y + 182,
					Face::Body,
					T_BODY,
					DANGER_FG,
					reason,
					inner_w,
					40,
					2,
					false,
				);
			}
			HostState::Running {
				session: Some(sess),
				..
			} => {
				s.text_fit(
					bx,
					r.y + 194,
					Face::Display,
					T_HEAD,
					TEXT,
					&sess.peer,
					inner_w,
				);
				let mut line = format!(
					"{} \u{00b7} {}\u{00d7}{} \u{00b7} {} fps \u{00b7} {} \u{00b7} {} ms",
					sess.codec,
					sess.width,
					sess.height,
					sess.fps,
					mbit(sess.kbps),
					sess.rtt_ms
				);
				if sess.view_only {
					line.push_str(" \u{00b7} ");
					line.push_str(tr(l, "view only"));
				} else if sess.blocked {
					// Its controls are blocked (taken, or "Start new connections without control"): Options gives them.
					line.push_str(" \u{00b7} ");
					line.push_str(tr(l, "no control"));
				}
				s.text_fit(bx, r.y + 238, Face::Body, T_SMALL, MUTED, &line, inner_w);
			}
			HostState::Running {
				id: Some(id), otp, ..
			} => {
				let idw = s.text(
					bx,
					r.y + 236,
					Face::Display,
					T_HUGE,
					TEXT,
					&widgets::group_id(id),
				);
				let ox = bx + idw + 64;
				let room = r.right() - pad - ox;
				// Under the ID and the password: the local address, for devices on this network.
				if let HostState::Running { address: Some(addr), .. } = &self.app.host {
					let line = format!("{} \u{00b7} {addr}", tr(l, "On this network"));
					s.text_fit(bx, r.y + 284, Face::Body, T_SMALL, FAINT, &line, inner_w);
				}
				if self.settings.host_unattended {
					// No password with unattended access: a warning in its place.
					s.text(ox, r.y + 186, Face::Body, T_SMALL, WARN_FG, tr(l, "Unattended access"));
					s.text_wrap(
						ox,
						r.y + 222,
						Face::Body,
						T_SMALL,
						WARN_FG,
						tr(l, "Anyone with this ID can connect, without a password."),
						room,
						34,
						2,
						false,
					);
				} else if let Some(otp) = otp.as_ref().filter(|o| !o.is_empty()) {
					s.text(ox, r.y + 186, Face::Body, T_SMALL, MUTED, tr(l, "Password"));
					s.text_fit(ox, r.y + 236, Face::Display, T_HEAD, TEXT, otp, room);
				} else if false {
					s.text(ox, r.y + 186, Face::Body, T_SMALL, MUTED, tr(l, "Access"));
					s.text_fit(
						ox,
						r.y + 236,
						Face::Display,
						T_HEAD,
						TEXT,
						tr(l, "Unattended"),
						room,
					);
				}
			}
		}
	}
}

impl HomeState {
	/// Where the Connect row is scrolling to.
	pub fn scroll_target(&self) -> f32 {
		// Far in the future every glide has arrived.
		self.scroll.get(u64::MAX)
	}
}

/// `24500` kbit/s as `24.5 Mbit/s`.
pub(crate) fn mbit(kbps: u32) -> String {
	let tenths = (kbps + 50) / 100;
	format!("{}.{} Mbit/s", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn mbit_rounds_to_tenths() {
		assert_eq!(mbit(24_500), "24.5 Mbit/s");
		assert_eq!(mbit(960), "1.0 Mbit/s");
		assert_eq!(mbit(0), "0.0 Mbit/s");
	}
}
