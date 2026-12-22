//! While streaming: the stats strip, the "hold for menu" indicator and the in-stream menu,
//! drawn as an overlay with straight alpha (alpha 0 = the stream shows through).

use crate::gfx::{round_i, Color, R, SH, SW};
use crate::home::mbit;
use crate::i18n::{tr, trf};
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::ui::{ease, FocusTarget, Ui};
use crate::widgets::{self, Glyph};

/// The menu: a large card in the middle of the screen over the dimmed stream.
const CARD: R = R::new((SW - 1280) / 2, 84, 1280, 912);
const CARD_BG: Color = Color::hex(0x0e1119);
const PAD: i32 = 56;
/// Where the page (the buttons, or a page's rows) starts inside the card.
const PAGE_Y: i32 = CARD.y + 196;
const ROW_H: i32 = 60;
const ROW_GAP: i32 = 8;
/// The page's rows end here (the hints sit below).
const LIST_BOTTOM: i32 = CARD.y + CARD.h - 112;
/// Rows that fit on a page; the rest scroll.
const LIST_ROWS: usize = ((LIST_BOTTOM - PAGE_Y + ROW_GAP) / (ROW_H + ROW_GAP)) as usize;
const TILE_H: i32 = 168;
const TILE_GAP: i32 = 20;
/// The first page's buttons per row.
const COLS: usize = 3;
const MENU_MS: u64 = 160;
/// How long the session's first hint (menu, leave) stays.
pub(crate) const HINT_MS: u64 = 7000;
/// How long a chat message from the host stays on the stream.
pub(crate) const TOAST_MS: u64 = 6000;

/// The menu's rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MRow {
	Stats,
	Audio,
	Mic,
	Disconnect,
	Close,
	Monitor,
	Resolution,
	Fps,
	Codec,
	Bitrate,
	Quality,
	Chat,
	Clipboard,
	Files,
	Detail,
	/// The touchpad moves the host's pointer.
	TouchMouse,
	/// "Only watch": this session sends its host no input.
	Watch,
	/// HDR10 asked of the host (the stream restarts).
	Hdr,
	/// One of Settings' own rows (its values, steps and switch).
	Opt(crate::settings::Row),
	/// Split screen: off / side by side / one above the other.
	Split,
	/// One of the host's games (index into its list).
	Game(usize),
	/// The first page's buttons to the pages behind them.
	SettingsPage,
	GamesPage,
}

/// The games tab shows this many of the host's games, as cover tiles three in a row.
const GAME_ROWS: usize = 48;
const GAMES: [MRow; GAME_ROWS] = {
	let mut a = [MRow::Close; GAME_ROWS];
	let mut i = 0;
	while i < GAME_ROWS {
		a[i] = MRow::Game(i);
		i += 1;
	}
	a
};
/// A game tile: its cover (16:9) and the name under it.
const GAME_NAME_H: i32 = 64;

/// A game tile's size on the card's page: (width, height).
fn game_tile() -> (i32, i32) {
	let tw = (CARD.w - 2 * PAD - (COLS as i32 - 1) * TILE_GAP) / COLS as i32;
	(tw, tw * 9 / 16 + GAME_NAME_H)
}

/// Rows of game tiles that fit on the page.
fn game_rows_visible() -> usize {
	let (_, th) = game_tile();
	(((LIST_BOTTOM - PAGE_Y + TILE_GAP) / (th + TILE_GAP)) as usize).max(1)
}

/// A game without a cover: the first letters of its first two words.
fn initials(title: &str) -> String {
	title.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric())).take(2).flat_map(|c| c.to_uppercase()).collect()
}

/// The menu's first page: big buttons, three in a row. (Pairing is automatic: a paired host shows a tick in the
/// header, there is no button for it.)
const HOME: [MRow; 8] = [
	MRow::Disconnect,
	MRow::Clipboard,
	MRow::Chat,
	MRow::Mic,
	MRow::Split,
	MRow::GamesPage,
	MRow::Stats,
	MRow::SettingsPage,
];
/// The settings page behind the first page's Settings button.
const SETTINGS: [MRow; 26] = [
	MRow::Monitor,
	MRow::Resolution,
	MRow::Fps,
	MRow::Codec,
	MRow::Bitrate,
	MRow::Quality,
	MRow::Hdr,
	MRow::Opt(crate::settings::Row::HdrBrightness),
	MRow::Opt(crate::settings::Row::Fit),
	MRow::Opt(crate::settings::Row::ScreenAdapt),
	MRow::Opt(crate::settings::Row::FramePacing),
	MRow::Opt(crate::settings::Row::Upscale),
	MRow::Opt(crate::settings::Row::Sharpness),
	MRow::Opt(crate::settings::Row::Adaptive),
	MRow::Audio,
	MRow::Opt(crate::settings::Row::AudioQuality),
	MRow::Opt(crate::settings::Row::Surround),
	MRow::Watch,
	MRow::TouchMouse,
	MRow::Opt(crate::settings::Row::MouseSpeed),
	MRow::Opt(crate::settings::Row::PadEmulation),
	MRow::Opt(crate::settings::Row::Vibration),
	MRow::Opt(crate::settings::Row::Ds5Haptics),
	MRow::Opt(crate::settings::Row::Ds5Triggers),
	MRow::Detail,
	MRow::Files,
];

/// Settings rows whose change needs the stream to start again (when the menu closes).
fn restarts(row: crate::settings::Row) -> bool {
	use crate::settings::Row;
	matches!(row, Row::Adaptive | Row::AudioQuality | Row::Surround | Row::PadEmulation | Row::ScreenAdapt)
}
/// `StreamUi::tab`: the first page, the settings page, the games page.
const PAGE_HOME: usize = 0;
const PAGE_SETTINGS: usize = 1;
const PAGE_GAMES: usize = 2;

/// The settings row behind a picture row (its values and steps).
fn setting_row(r: MRow) -> Option<crate::settings::Row> {
	use crate::settings::Row;
	Some(match r {
		MRow::Resolution => Row::Resolution,
		MRow::Fps => Row::Fps,
		MRow::Codec => Row::Codec,
		MRow::Bitrate => Row::Bitrate,
		MRow::Quality => Row::Quality,
		_ => return None,
	})
}

#[derive(Default)]
pub(crate) struct StreamUi {
	pub menu_open: bool,
	pub focus: usize,
	/// When Options went down (menu closed), until it is released or the menu opens.
	pub opt_down: Option<u64>,
	/// The replayed short Options press lasts until this time.
	pub tap_until: u64,
	/// Buttons hidden from the remote host until they are released.
	pub suppress: u32,
	/// Disconnect was chosen; waiting for the app.
	pub disconnecting: bool,
	menu_t0: u64,
	/// The menu's tab.
	pub tab: usize,
	/// The first row shown of a page longer than the card.
	pub scroll: usize,
	/// A picture change waits for the menu to close (the stream then starts again with it).
	pub restart: bool,
	/// Chat messages seen; the latest one from the host and until when it shows.
	pub chat_seen: usize,
	pub toast: Option<(String, u64)>,
	/// It is a message from the host, not a note of this app.
	pub toast_from_host: bool,
}

impl StreamUi {
	/// The hold indicator is on screen.
	pub fn hold_visible(&self, now: u64) -> bool {
		!self.menu_open && self.opt_down.is_some_and(|t| now >= t + OPTIONS_HINT_MS)
	}

	/// Options is down and undecided.
	pub fn hold_pending(&self) -> bool {
		!self.menu_open && self.opt_down.is_some()
	}
}

impl Ui {
	pub(crate) fn stream_input(&mut self, events: &[Ev]) {
		let now = self.now;
		// A new message from the host: shown on the stream for a while.
		if self.app.chat.len() < self.stream.chat_seen {
			self.stream.chat_seen = 0;
		}
		if self.app.chat.len() > self.stream.chat_seen {
			if let Some(line) = self.app.chat.last().filter(|l| !l.mine) {
				self.stream.toast = Some((line.text.clone(), now + TOAST_MS));
				self.stream.toast_from_host = true;
			}
			self.stream.chat_seen = self.app.chat.len();
		}
		if self.stream.toast.as_ref().is_some_and(|(_, until)| now >= *until) {
			self.stream.toast = None;
			self.touched = true;
		}
		// The keyboard of the menu (chat, clipboard) has the controller.
		if self.modal.is_some() {
			for ev in events {
				self.touched = true;
				self.modal_input(*ev);
			}
			return;
		}
		self.stream.suppress &= self.pad.held;
		if !self.stream.menu_open {
			if self.pad.pressed & buttons::OPTIONS != 0 {
				self.stream.opt_down = Some(now);
			}
			// The shortcut: L1 + R1 + Options opens the menu at once.
			let combo = buttons::L1 | buttons::R1 | buttons::OPTIONS;
			if self.pad.held & combo == combo && self.pad.pressed & combo != 0 {
				self.stream.opt_down = None;
				self.stream.menu_open = true;
				self.settings = self.menu_settings();
				self.stream.menu_t0 = now;
				self.stream.focus = 0;
				self.stream.tab = 0;
				self.stream.suppress = self.pad.held;
				self.touched = true;
				return;
			}
			if let Some(t0) = self.stream.opt_down {
				self.touched = true;
				if self.pad.held & buttons::OPTIONS == 0 {
					// A short press: it belongs to the remote host.
					self.stream.opt_down = None;
					self.stream.tap_until = now + OPTIONS_TAP_MS;
				} else if now >= t0 + OPTIONS_HOLD_MS {
					self.stream.opt_down = None;
					self.stream.menu_open = true;
					self.settings = self.menu_settings();
					self.stream.menu_t0 = now;
					self.stream.focus = 0;
					self.stream.tab = 0;
				}
			}
			return;
		}
		for ev in events {
			self.touched = true;
			let rows = self.menu_rows();
			let row = rows[self.stream.focus.min(rows.len() - 1)];
			let f = self.stream.focus.min(rows.len() - 1);
			match *ev {
				// The first page and the games: a grid of tiles.
				Ev::Nav(dir) if self.stream.tab == PAGE_HOME || self.stream.tab == PAGE_GAMES => {
					let (c, r) = (f % COLS, f / COLS);
					self.stream.focus = match dir {
						Dir::Left if c > 0 => f - 1,
						Dir::Right if c + 1 < COLS && f + 1 < rows.len() => f + 1,
						Dir::Up if r > 0 => f - COLS,
						Dir::Down if f + COLS < rows.len() => f + COLS,
						_ => f,
					};
				}
				Ev::Nav(Dir::Up) => self.stream.focus = self.stream.focus.saturating_sub(1),
				Ev::Nav(Dir::Down) => self.stream.focus = (self.stream.focus + 1).min(rows.len() - 1),
				Ev::Nav(dir) => {
					let on = dir == Dir::Right;
					match row {
						MRow::Stats if self.settings.show_stats != on => self.set_show_stats(on),
						MRow::Audio if self.settings.audio != on => self.set_audio(on),
						MRow::Hdr if self.settings.hdr != on => self.set_hdr(on),
						MRow::TouchMouse if self.settings.touchpad_mouse != on => {
							self.apply_setting(SettingChange::TouchpadMouse(on))
						}
						MRow::Mic if self.stream_mic() != on => self.act(Action::SetMic(on)),
						MRow::Watch if self.stream_watch() != on => self.act(Action::SetWatchOnly(on)),
						MRow::Detail if self.settings.stats_detail != on => {
							self.apply_setting(SettingChange::StatsDetail(on))
						}
						MRow::Monitor => self.step_display(if on { 1 } else { -1 }),
						MRow::Opt(r) => self.step_option(r, if on { 1 } else { -1 }, false),
						MRow::Split => {}
						r => {
							if let Some(sr) = setting_row(r) {
								self.step_picture(sr, if on { 1 } else { -1 }, false);
							}
						}
					}
				}
				Ev::Press(buttons::CROSS) => match row {
					MRow::SettingsPage => {
						self.stream.tab = PAGE_SETTINGS;
						self.stream.focus = 0;
					}
					MRow::GamesPage => {
						self.stream.tab = PAGE_GAMES;
						self.stream.focus = 0;
					}
					MRow::Stats => self.set_show_stats(!self.settings.show_stats),
					MRow::Audio => self.set_audio(!self.settings.audio),
					MRow::TouchMouse => self.apply_setting(SettingChange::TouchpadMouse(!self.settings.touchpad_mouse)),
					MRow::Hdr => self.set_hdr(!self.settings.hdr),
					MRow::Mic => self.act(Action::SetMic(!self.stream_mic())),
					MRow::Watch => self.act(Action::SetWatchOnly(!self.stream_watch())),
					MRow::Detail => self.apply_setting(SettingChange::StatsDetail(!self.settings.stats_detail)),
					// On a split screen only the menu's screen ends, and the set-up comes back.
					MRow::Disconnect if self.app.split.layout != 0 && self.menu_pane() > 0 => {
						self.act(Action::SplitStopPane(self.menu_pane()));
						self.close_menu();
						self.open_split();
					}
					MRow::Disconnect => {
						if !self.stream.disconnecting {
							self.stream.disconnecting = true;
							self.flow.user_disconnect = true;
							if self.app.split.layout != 0 {
								self.split_open = true;
								self.route = crate::ui::Route::Split;
							}
							self.act(Action::Disconnect);
						}
					}
					MRow::Chat | MRow::Clipboard => {
						let l = self.lang();
						let (purpose, title, help) = if row == MRow::Chat {
							(crate::keyboard::KbPurpose::Chat, "Message", "Sent to the person at the host.")
						} else {
							(crate::keyboard::KbPurpose::Clipboard, "Send text", "Goes to the host\u{2019}s clipboard, ready to paste.")
						};
						let mut kb = crate::keyboard::Keyboard::new(purpose, tr(l, title), tr(l, help), "", false);
						kb.max_len = 500;
						self.modal = Some(crate::modal::Modal::Keyboard(kb));
					}
					MRow::Files => self.open_copies(),
					// The split screen set-up (the layout first when it is off).
					MRow::Split => {
						if self.app.split.layout == 0 {
							self.modal = Some(crate::modal::Modal::Dialog(crate::modal::Dialog::split_layout(self.lang())));
						} else {
							self.open_split();
						}
					}
					MRow::Game(i) => {
						if let ClientState::Streaming(st) = &self.app.client {
							if let Some((id, _)) = st.games.get(i) {
								let id = id.clone();
								self.stream.restart = false;
								self.act(Action::LaunchGame(id));
								self.close_menu();
							}
						}
					}
					MRow::Monitor => self.step_display(1),
					MRow::Opt(r) => self.step_option(r, 1, true),
					MRow::Close => self.close_menu(),
					r => {
						if let Some(sr) = setting_row(r) {
							self.step_picture(sr, 1, true);
						}
					}
				},
				// Circle: a page back to the first one, then the menu closes.
				Ev::Press(buttons::CIRCLE) if self.stream.tab != PAGE_HOME => {
					let from = if self.stream.tab == PAGE_GAMES { MRow::GamesPage } else { MRow::SettingsPage };
					self.stream.tab = PAGE_HOME;
					self.stream.focus = HOME.iter().position(|r| *r == from).unwrap_or(0);
				}
				Ev::Press(buttons::CIRCLE) | Ev::Press(buttons::OPTIONS) => self.close_menu(),
				_ => {}
			}
			self.keep_menu_focus_visible();
			if !self.stream.menu_open || self.modal.is_some() {
				break;
			}
		}
	}

	/// A first-page button: its label, the state under it (and its colour), a switch for an on / off.
	fn menu_tile(&self, row: MRow, st: &StreamStats) -> (&'static str, String, Color, Option<bool>) {
		let l = self.lang();
		match row {
			MRow::Disconnect => (
				if self.stream.disconnecting { "Disconnecting\u{2026}" } else { "Disconnect" },
				tr(l, "Ends the session").to_string(),
				MUTED,
				None,
			),
			MRow::Clipboard => ("Send text", tr(l, "To the host\u{2019}s clipboard").to_string(), MUTED, None),
			MRow::Chat => ("Chat", self.app.chat.last().map(|c| c.text.clone()).unwrap_or_default(), MUTED, None),
			MRow::Mic => ("Microphone", String::new(), MUTED, Some(st.mic)),
			MRow::Stats => ("Stats", String::new(), MUTED, Some(self.settings.show_stats)),
			MRow::Split => (
				"Split screen",
				tr(l, match st.split {
					0 => "Off",
					1 => "Side by side",
					2 => "One above the other",
					_ => "Two by two",
				})
				.to_string(),
				if st.split != 0 { OK_FG } else { MUTED },
				None,
			),
			MRow::GamesPage => (
				"Games",
				if st.games.is_empty() { tr(l, "None listed").to_string() } else { trf(l, "{} games", &[&st.games.len().to_string()]) },
				MUTED,
				None,
			),
			MRow::SettingsPage => ("Settings", tr(l, "Picture, sound, monitor").to_string(), MUTED, None),
			_ => ("", String::new(), MUTED, None),
		}
	}

	/// The rows of the open page (the games page: one per game, or a Close row without games).
	fn menu_rows(&self) -> &'static [MRow] {
		match self.stream.tab {
			// (Another screen of a split: the monitor row works on the first screen's session, so it is left out.)
			PAGE_SETTINGS if self.menu_pane() > 0 => &SETTINGS[1..],
			PAGE_SETTINGS => &SETTINGS,
			PAGE_GAMES => {
				let n = match &self.app.client {
					ClientState::Streaming(st) => st.games.len().min(GAME_ROWS),
					_ => 0,
				};
				if n == 0 {
					&[MRow::Close]
				} else {
					&GAMES[..n]
				}
			}
			_ => &HOME,
		}
	}

	/// One step of a picture setting; `wrap` goes round at the end (Cross). The bitrate changes at once,
	/// the rest when the menu closes.
	fn step_picture(&mut self, row: crate::settings::Row, delta: i32, wrap: bool) {
		let n = self.row_options(row).len() as i32;
		if n == 0 {
			return;
		}
		let i = self.row_index(row) as i32 + delta;
		let i = if wrap { i.rem_euclid(n) } else { i.clamp(0, n - 1) };
		if i as usize == self.row_index(row) {
			return;
		}
		self.set_row_index(row, i as usize);
		if row != crate::settings::Row::Bitrate {
			self.stream.restart = true;
		}
	}

	fn step_display(&mut self, delta: i32) {
		let ClientState::Streaming(st) = &self.app.client else { return };
		let n = st.displays.len() as i32;
		if n < 2 {
			return;
		}
		let i = (st.display as i32 + delta).rem_euclid(n) as usize;
		// The host switches on the same session: the stream goes on.
		self.act(Action::SetDisplay(i));
	}

	fn stream_mic(&self) -> bool {
		matches!(&self.app.client, ClientState::Streaming(st) if st.mic)
	}

	fn stream_watch(&self) -> bool {
		matches!(&self.app.client, ClientState::Streaming(st) if st.watch)
	}

	fn set_show_stats(&mut self, on: bool) {
		self.apply_setting(SettingChange::ShowStats(on));
	}

	/// One of Settings' rows from the menu: a switch flips (left off, right on), a list steps.
	fn step_option(&mut self, row: crate::settings::Row, delta: i32, wrap: bool) {
		if crate::settings::kind(row) == crate::settings::Kind::Toggle {
			let on = if wrap { !self.row_toggle(row) } else { delta > 0 };
			if self.row_toggle(row) != on {
				self.set_row_toggle(row, on);
				if restarts(row) {
					self.stream.restart = true;
				}
			}
			return;
		}
		let n = self.row_options(row).len() as i32;
		if n == 0 {
			return;
		}
		let i = self.row_index(row) as i32 + delta;
		let i = if wrap { i.rem_euclid(n) } else { i.clamp(0, n - 1) };
		if i as usize != self.row_index(row) {
			self.set_row_index(row, i as usize);
			if restarts(row) {
				self.stream.restart = true;
			}
		}
	}

	/// The focused row stays on the page (a long page scrolls).
	fn keep_menu_focus_visible(&mut self) {
		if self.stream.tab == PAGE_HOME {
			self.stream.scroll = 0;
			return;
		}
		if self.stream.tab == PAGE_GAMES {
			// In rows of tiles.
			let rows = self.menu_rows().len().div_ceil(COLS);
			let r = self.stream.focus / COLS;
			let vis = game_rows_visible();
			if r < self.stream.scroll {
				self.stream.scroll = r;
			} else if r >= self.stream.scroll + vis {
				self.stream.scroll = r + 1 - vis;
			}
			self.stream.scroll = self.stream.scroll.min(rows.saturating_sub(vis));
			return;
		}
		let n = self.menu_rows().len();
		let f = self.stream.focus.min(n.saturating_sub(1));
		if f < self.stream.scroll {
			self.stream.scroll = f;
		} else if f >= self.stream.scroll + LIST_ROWS {
			self.stream.scroll = f + 1 - LIST_ROWS;
		}
		self.stream.scroll = self.stream.scroll.min(n.saturating_sub(LIST_ROWS));
	}

	/// HDR10 on or off: the stream starts again when the menu closes.
	fn set_hdr(&mut self, on: bool) {
		self.apply_setting(SettingChange::Hdr(on));
		self.stream.restart = true;
	}

	fn set_audio(&mut self, on: bool) {
		self.apply_setting(SettingChange::Audio(on));
	}

	fn close_menu(&mut self) {
		if std::mem::take(&mut self.stream.restart) {
			self.act(Action::RestartStream);
		}
		self.stream.menu_open = false;
		self.settings = self.menu_settings();
		self.stream.opt_down = None;
		// Whatever is still held closed the menu; the remote host must not see it.
		self.stream.suppress = self.pad.held;
	}

	/// Name of the host being streamed.
	/// The screen the stream menu works on: on a split screen the one controller 1 plays (0 = the first).
	pub(crate) fn menu_pane(&self) -> u8 {
		if self.app.split.layout == 0 {
			return 0;
		}
		self.app.split.players.iter().find(|(p, _)| *p == 0).map(|(_, s)| *s).unwrap_or(0)
	}

	fn stream_names(&self) -> (String, String) {
		let l = self.lang();
		// Another screen of a split: its own device.
		let pane = self.menu_pane();
		if pane > 0 {
			if let Some(p) = self.app.split.panes.get(pane as usize).filter(|p| !p.id.is_empty()) {
				let name = self.host_name(&p.id).unwrap_or_else(|| widgets::group_id(&p.id));
				return (name, trf(l, "Screen {}", &[&(pane + 1).to_string()]));
			}
		}
		let connected = || tr(l, "Connected").to_string();
		match &self.flow.target {
			Some(t) => match self.host_name(&t.id) {
				Some(name) => (name, format!("ID {}", widgets::group_id(&t.id))),
				None => (widgets::group_id(&t.id), connected()),
			},
			None => (tr(l, "Remote device").to_string(), connected()),
		}
	}

	pub(crate) fn draw_stream(&self, s: &mut Scene, anim: &mut bool) -> Option<FocusTarget> {
		// (`split_pane_rect` below: where the title draws each screen.)
		let ClientState::Streaming(st) = &self.app.client else {
			return None;
		};
		let now = self.now;
		let l = s.lang;

		// Split screen: each screen's own numbers, in its corner, at its size.
		if self.settings.show_stats && self.app.split.layout != 0 {
			for (i, pane) in self.app.split.panes.iter().enumerate() {
				let Some(ps) = &pane.stats else { continue };
				let area = split_pane_rect(self.app.split.layout, i);
				let px = ((26.0 * (area.w as f32 / SW as f32).sqrt()).round() as u32).max(16);
				let mut line = String::new();
				if ps.width > 0 {
					line.push_str(&format!("{}\u{00d7}{} \u{00b7} ", ps.width, ps.height));
				}
				line.push_str(&format!(
					"{:.0} fps \u{00b7} {} \u{00b7} {} \u{00b7} {} ms \u{00b7} {}",
					ps.fps,
					ps.codec,
					mbit(ps.kbps),
					ps.rtt_ms,
					trf(l, "{} % loss", &[&format!("{:.1}", ps.loss_pct)]),
				));
				let line = s.fonts.fit(Face::Strong, px, &line, area.w - 48);
				let w = s.measure(Face::Strong, px, &line);
				let h = px as i32 * 2;
				let r = R::new(area.x + 12, area.y + 12, w + px as i32 + 8, h);
				s.rrect(r, h / 4, BLACK.a(150));
				s.text(r.x + px as i32 / 2 + 4, base(r.y, r.h, px), Face::Strong, px, TEXT, &line);
			}
		} else if self.settings.show_stats {
			let mut line = format!(
				"{}\u{00d7}{} \u{00b7} {:.0} fps \u{00b7} {} {} \u{00b7} {} \u{00b7} {} ms \u{00b7} {} \u{00b7} {}",
				st.width,
				st.height,
				st.fps,
				st.codec,
				if st.hdr { "HDR" } else { "SDR" },
				mbit(st.kbps),
				st.rtt_ms,
				trf(l, "{} % loss", &[&format!("{:.1}", st.loss_pct)]),
				if st.relayed { "Relay" } else { "P2P" },
			);
			if self.settings.stats_detail {
				line.push_str(&format!(" \u{00b7} {} {:.1} ms \u{00b7} {} {:.1} ms", tr(l, "jitter"), st.jitter_ms, tr(l, "decode"), st.decode_ms));
				if let Some(e) = st.encode_ms {
					line.push_str(&format!(" \u{00b7} {} {e:.1} ms", tr(l, "encode")));
				}
				line.push_str(&format!(" \u{00b7} {} {}", tr(l, "repaired"), st.repaired));
			}
			let line = s.fonts.fit(Face::Strong, 26, &line, SW - 240);
			let w = s.measure(Face::Strong, 26, &line);
			let r = R::new(SW - 96 - w - 44, 54, w + 44, 52);
			s.rrect(r, 14, BLACK.a(150));
			s.text(r.x + 22, base(r.y, r.h, 26), Face::Strong, 26, TEXT, &line);
		}

		// The session's first seconds: how to reach the menu and how to leave (as the desktop app's hint).
		if let Some(since) = self.stream_since {
			let age = now.saturating_sub(since);
			if age < HINT_MS && !self.stream.menu_open && self.app.split.layout == 0 {
				let fade = if age > HINT_MS - 600 { (HINT_MS - age) as f32 / 600.0 } else { (age as f32 / 250.0).min(1.0) };
				let a = (fade * 255.0) as u8;
				let rows = [
					(Glyph::Options, tr(l, "Menu: hold Options, or press L1 + R1 + Options")),
					(Glyph::Circle, tr(l, "Leave: Menu \u{203a} Disconnect")),
				];
				let px = 28;
				let w = rows.iter().map(|(_, t)| s.measure(Face::Strong, px, t)).max().unwrap_or(0) + 72 + 56;
				let h = 132;
				let r = R::new((SW - w) / 2, SH - h - 72, w, h);
				s.rrect(r, 22, BLACK.a((a as u32 * 190 / 255) as u8));
				for (i, (glyph, text)) in rows.iter().enumerate() {
					let y = r.y + 22 + i as i32 * 46;
					widgets::glyph(s, *glyph, r.x + 28, y + 19, TEXT.a(a));
					s.text(r.x + 28 + 72, base(y, 38, px), Face::Strong, px, TEXT.a(a), text);
				}
				*anim = true;
			}
		}

		// A weak link: a note at the bottom while packets are lost (the stats strip says how many).
		if st.loss_pct >= 5.0 && !self.stream.menu_open {
			let label = tr(l, "The link is losing packets. A cable or a closer Wi-Fi access point helps.");
			let w = s.measure(Face::Body, 24, label);
			let r = R::new((SW - w - 56) / 2, SH - 120, w + 56, 52);
			s.rrect(r, 16, BLACK.a(170));
			s.text_c(r.cx(), base(r.y, r.h, 24), Face::Body, 24, WARN_FG, label);
		}

		// A message from the host, or a note about a copy, at the top.
		if let Some((text, _)) = &self.stream.toast {
			let label = if self.stream.toast_from_host { format!("{}: {}", tr(l, "Host"), text) } else { text.clone() };
			let label = s.fonts.fit(Face::Strong, 28, &label, SW - 400);
			let w = s.measure(Face::Strong, 28, &label);
			let r = R::new((SW - w - 64) / 2, 130, w + 64, 64);
			s.rrect(r, 20, BLACK.a(190));
			s.text_c(r.cx(), base(r.y, r.h, 28), Face::Strong, 28, TEXT, &label);
			*anim = true;
		}

		if self.stream.hold_visible(now) {
			if let Some(t0) = self.stream.opt_down {
				let label = tr(l, "Keep holding for the menu");
				let w = s.measure(Face::Strong, 26, label);
				let r = R::new(SW - 96 - (w + 88), 54, w + 88, 52);
				s.rrect(r, 26, BLACK.a(170));
				let p = (now.saturating_sub(t0)) as f32 / OPTIONS_HOLD_MS as f32;
				let (cx, cy) = (r.x as f32 + 30.0, r.cy() as f32);
				s.ring(cx, cy, 13.0, 4.0, TEXT.a(60));
				s.arc(cx, cy, 13.0, 4.0, 0.75, p, TEXT);
				s.text(r.x + 60, base(r.y, r.h, 26), Face::Strong, 26, TEXT, label);
				*anim = true;
			}
		}

		if !self.stream.menu_open {
			return None;
		}

		// The card fades in over the dimmed stream.
		let t = if now >= self.stream.menu_t0 + MENU_MS {
			1.0
		} else {
			ease(now.saturating_sub(self.stream.menu_t0) as f32 / MENU_MS as f32)
		};
		*anim |= t < 1.0;
		s.alpha = t;
		s.fill(R::new(0, 0, SW, SH), BLACK.a(150));
		let card = R::new(CARD.x, CARD.y + round_i((1.0 - t) * 40.0), CARD.w, CARD.h);
		s.glow(card, 28, 60, BLACK.a(160));
		s.rrect(card, 28, CARD_BG.a(248));
		s.stroke(card, 28, 2, BORDER_STRONG);
		let x0 = card.x + PAD;
		let w = card.w - 2 * PAD;
		let x1 = x0 + w;

		// The device, and its stream in one line at the right.
		let (name, sub) = self.stream_names();
		let pane_stats = match self.menu_pane() {
			0 => None,
			p => self.app.split.panes.get(p as usize).and_then(|p| p.stats.clone()),
		};
		let live = match &pane_stats {
			// Another screen of a split: its own stream's numbers.
			Some(ps) => format!(
				"{}\u{00d7}{} \u{00b7} {:.0} fps \u{00b7} {} \u{00b7} {} \u{00b7} {} ms",
				ps.width,
				ps.height,
				ps.fps,
				ps.codec,
				mbit(ps.kbps),
				ps.rtt_ms
			),
			None if self.menu_pane() > 0 => String::new(),
			None => format!(
				"{} \u{00b7} {}\u{00d7}{} \u{00b7} {:.0} fps \u{00b7} {} {} \u{00b7} {} \u{00b7} {} ms",
				if st.relayed { "Relay" } else { "P2P" },
				st.width,
				st.height,
				st.fps,
				st.codec,
				if st.hdr { "HDR" } else { "SDR" },
				mbit(st.kbps),
				st.rtt_ms,
			),
		};
		// The numbers get what the name leaves (the name takes at most two fifths).
		let nw = s.measure(Face::Display, T_HEAD, &name).max(s.measure(Face::Body, T_SMALL, &sub)).min(w * 2 / 5);
		let room = w - nw - 40;
		let lw = s.measure(Face::Strong, T_SMALL, &live).min(room);
		let live = s.fonts.fit(Face::Strong, T_SMALL, &live, room);
		s.text_r(x1, card.y + 84, Face::Strong, T_SMALL, MUTED, &live);
		s.text_fit(x0, card.y + 88, Face::Display, T_HEAD, TEXT, &name, w - lw - 40);
		let sw = s.text_fit(x0, card.y + 132, Face::Body, T_SMALL, MUTED, &sub, w - lw - 40);
		// Paired with this host (it happens on its own): a green tick after the ID.
		if st.pair == PairStatus::Paired {
			widgets::icon_check(s, (x0 + sw + 38) as f32, (card.y + 123) as f32, 22.0, 3.0, OK_FG);
			s.text(x0 + sw + 58, card.y + 132, Face::Strong, T_SMALL, OK_FG, tr(l, "Paired"));
		}
		// A page behind the first one: its name, with the way back.
		let page = match self.stream.tab {
			PAGE_SETTINGS => Some("Settings"),
			PAGE_GAMES => Some("Games"),
			_ => None,
		};
		if let Some(p) = page {
			s.text_r(x1, card.y + 132, Face::Strong, T_SMALL, ACCENT_FG, &format!("{} \u{203a} {}", tr(l, "Menu"), tr(l, p)));
		}
		s.fill(R::new(x0, card.y + 160, w, 2), BORDER);

		let mut focus = None;
		let rows = self.menu_rows();
		if self.stream.tab == PAGE_HOME {
			// The first page: big buttons, a word or two of state under each.
			let tw = (w - (COLS as i32 - 1) * TILE_GAP) / COLS as i32;
			for (i, row) in rows.iter().enumerate() {
				let (c, r) = ((i % COLS) as i32, (i / COLS) as i32);
				let tile = R::new(x0 + c * (tw + TILE_GAP), PAGE_Y + r * (TILE_H + TILE_GAP), tw, TILE_H);
				let focused = self.stream.focus == i;
				s.hit(tile, crate::ui::Hit::Menu(i));
				s.rrect(tile, 22, if focused { SURFACE3 } else { SURFACE });
				if focused {
					s.stroke(tile, 22, 2, BORDER_STRONG);
				}
				let (label, state, ink, on) = self.menu_tile(*row, st);
				s.text_fit(tile.x + 32, tile.y + 70, Face::Display, T_CARD, if *row == MRow::Disconnect { DANGER_FG } else { TEXT }, tr(l, label), tile.w - 64);
				if !state.is_empty() {
					s.text_fit(tile.x + 32, tile.y + 122, Face::Body, T_SMALL, ink, &state, tile.w - 64);
				}
				if let Some(on) = on {
					widgets::switch(s, tile.right() - 32 - widgets::SWITCH_W, tile.y + 32, on, true);
				}
				if focused {
					focus = Some(FocusTarget { r: tile, rad: 22, scope: 0x50 });
				}
			}
		}
		let grid = self.stream.tab == PAGE_GAMES && rows.first() != Some(&MRow::Close);
		if grid {
			// The host's games: covers three in a row, the name under each; the page scrolls in rows.
			let (tw, th) = game_tile();
			let ih = th - GAME_NAME_H;
			let vis = game_rows_visible();
			let all_rows = rows.len().div_ceil(COLS);
			let first = self.stream.scroll.min(all_rows.saturating_sub(vis));
			if all_rows > vis {
				let track = R::new(card.right() - 26, PAGE_Y, 6, LIST_BOTTOM - PAGE_Y);
				s.rrect(track, 3, SURFACE2);
				let bh = (track.h * vis as i32 / all_rows as i32).max(40);
				let by = track.y + (track.h - bh) * first as i32 / (all_rows - vis) as i32;
				s.rrect(R::new(track.x, by, track.w, bh), 3, BORDER_STRONG);
			}
			for (i, row) in rows.iter().enumerate().skip(first * COLS).take(vis * COLS) {
				let MRow::Game(g) = *row else { continue };
				let (c, r) = ((i % COLS) as i32, (i / COLS - first) as i32);
				let tile = R::new(x0 + c * (tw + TILE_GAP), PAGE_Y + r * (th + TILE_GAP), tw, th);
				let focused = self.stream.focus == i;
				s.hit(tile, crate::ui::Hit::Menu(i));
				s.rrect(tile, 18, if focused { SURFACE3 } else { SURFACE });
				let art = R::new(tile.x, tile.y, tile.w, ih);
				// The host's own desktop: named in this app's language (a host names it in its own).
				let title = match st.games.get(g) {
					Some((id, _)) if id == "desktop" => tr(l, "Desktop").to_string(),
					Some((_, t)) => t.clone(),
					None => String::new(),
				};
				match st.covers.get(g).and_then(|c| c.as_ref()) {
					Some(pic) => s.picture(art, 18, pic),
					None => {
						s.rrect(art, 18, SURFACE2);
						let ini = initials(&title);
						let iw = s.measure(Face::Display, T_HEAD, &ini);
						s.text(art.cx() - iw / 2, base(art.y, art.h, T_HEAD), Face::Display, T_HEAD, MUTED, &ini);
					}
				}
				let t = s.fonts.fit(Face::Strong, T_BODY, &title, tile.w - 40);
				s.text(tile.x + 20, base(tile.y + ih, GAME_NAME_H, T_BODY), Face::Strong, T_BODY, TEXT, &t);
				if focused {
					s.stroke(tile, 18, 2, BORDER_STRONG);
					focus = Some(FocusTarget { r: tile, rad: 18, scope: 0x50 });
				}
			}
		}
		let list = if self.stream.tab == PAGE_HOME || grid { &[][..] } else { rows };
		let first = self.stream.scroll.min(list.len().saturating_sub(LIST_ROWS));
		if list.len() > LIST_ROWS {
			// Where the page is: a thin bar at the card's right edge.
			let track = R::new(card.right() - 26, PAGE_Y, 6, LIST_BOTTOM - PAGE_Y);
			s.rrect(track, 3, SURFACE2);
			let th = (track.h * LIST_ROWS as i32 / list.len() as i32).max(40);
			let ty = track.y + (track.h - th) * first as i32 / (list.len() - LIST_ROWS) as i32;
			s.rrect(R::new(track.x, ty, track.w, th), 3, BORDER_STRONG);
		}
		for (i, row) in list.iter().enumerate().skip(first).take(LIST_ROWS) {
			let r = R::new(x0, PAGE_Y + (i - first) as i32 * (ROW_H + ROW_GAP), w, ROW_H);
			let focused = self.stream.focus == i;
			s.hit(r, crate::ui::Hit::Menu(i));
			s.rrect(r, 18, if focused { SURFACE3 } else { SURFACE });
			let by = base(r.y, r.h, T_BODY);
			// A row with a value at its right.
			let value_row = |s: &mut Scene, label: &str, value: &str, ink| {
				let lw = s.text(r.x + 28, by, Face::Strong, T_BODY, TEXT, tr(l, label));
				let v = s.fonts.fit(Face::Body, T_SMALL, value, r.w - lw - 80);
				s.text_r(r.right() - 24, by, Face::Body, T_SMALL, ink, &v);
			};
			match *row {
				MRow::Opt(o) => {
					let label = crate::settings::label(o);
					if crate::settings::kind(o) == crate::settings::Kind::Toggle {
						s.text(r.x + 28, by, Face::Strong, T_BODY, TEXT, tr(l, label));
						widgets::switch(s, r.right() - 24 - widgets::SWITCH_W, r.cy() - widgets::SWITCH_H / 2, self.row_toggle(o), true);
					} else {
						value_row(s, label, &self.row_value(o), TEXT);
					}
				}
				MRow::Hdr => {
					let lw = s.text(r.x + 28, by, Face::Strong, T_BODY, TEXT, "HDR");
					// What the stream is now, next to what is asked (or that this host has no HDR to give).
					let (now_is, ink) = if st.hdr {
						(tr(l, "On now"), OK_FG)
					} else if !st.hdr_offered {
						(tr(l, "This host does not offer HDR"), WARN_FG)
					} else {
						(tr(l, "Off now"), MUTED)
					};
					s.text(r.x + 28 + lw + 24, by, Face::Body, T_SMALL, ink, now_is);
					widgets::switch(s, r.right() - 24 - widgets::SWITCH_W, r.cy() - widgets::SWITCH_H / 2, self.settings.hdr, true);
				}
				MRow::Stats | MRow::Audio | MRow::Mic | MRow::Detail | MRow::TouchMouse | MRow::Watch => {
					let (label, on) = match row {
						MRow::Stats => ("Stats", self.settings.show_stats),
						MRow::Audio => ("Audio", self.settings.audio),
						MRow::TouchMouse => ("Touchpad as mouse", self.settings.touchpad_mouse),
						MRow::Watch => ("Only watch", st.watch),
						MRow::Detail => ("Detailed stats", self.settings.stats_detail),
						_ => ("Microphone", st.mic),
					};
					s.text(r.x + 28, by, Face::Strong, T_BODY, TEXT, tr(l, label));
					widgets::switch(
						s,
						r.right() - 24 - widgets::SWITCH_W,
						r.cy() - widgets::SWITCH_H / 2,
						on,
						true,
					);
				}
				MRow::Monitor => {
					let value = st.displays.get(st.display).cloned().unwrap_or_else(|| tr(l, "Main").to_string());
					value_row(s, "Monitor", &value, if st.displays.len() > 1 { TEXT } else { MUTED });
				}
				MRow::Resolution | MRow::Fps | MRow::Codec | MRow::Bitrate | MRow::Quality => {
					let sr = setting_row(*row).unwrap();
					let label = match row {
						MRow::Resolution => "Resolution",
						MRow::Fps => "Frame rate",
						MRow::Codec => "Codec",
						MRow::Bitrate => "Bitrate",
						_ => "Picture",
					};
					value_row(s, label, &self.row_value(sr), TEXT);
				}
				MRow::Chat => {
					let last = self.app.chat.last().map(|c| c.text.clone()).unwrap_or_default();
					value_row(s, "Chat", &last, MUTED);
				}
				MRow::Clipboard => value_row(s, "Send text", "", MUTED),
				MRow::Split => {
					let value = match st.split {
						0 => tr(l, "Off").to_string(),
						n => {
							let how = tr(l, match n {
								1 => "Side by side",
								2 => "One above the other",
								_ => "Two by two",
							});
							let who = if st.split_state.is_empty() { st.split_peer.clone() } else { format!("{} \u{00b7} {}", st.split_peer, tr(l, &st.split_state)) };
							format!("{how} \u{00b7} {who}")
						}
					};
					value_row(s, "Split screen", &value, if st.split != 0 { TEXT } else { MUTED });
				}
				MRow::Files => {
					// The one on its way, else the last that came.
					let going = self.app.copies.iter().find(|c| !c.hosting && c.state == CopyState::Running);
					let value = match (going, &self.app.received.last) {
						(Some(c), _) => format!("{} \u{00b7} {}", c.name, c.percent().unwrap_or_else(|| crate::copies::size(c.bytes))),
						(None, Some(name)) => format!("{} \u{00b7} {}", self.app.received.count, name),
						(None, None) => tr(l, "None").to_string(),
					};
					value_row(s, "Files", &value, MUTED);
				}
				MRow::Game(g) => {
					let title = st.games.get(g).map(|(_, t)| t.clone()).unwrap_or_default();
					let t = s.fonts.fit(Face::Strong, T_BODY, &title, r.w - 56);
					s.text(r.x + 28, by, Face::Strong, T_BODY, TEXT, &t);
				}
				MRow::Disconnect => {
					let label = tr(
						l,
						if self.stream.disconnecting {
							"Disconnecting\u{2026}"
						} else {
							"Disconnect"
						},
					);
					s.text(r.x + 28, by, Face::Strong, T_BODY, DANGER_FG, label);
				}
				MRow::Close => {
					s.text(r.x + 28, by, Face::Strong, T_BODY, TEXT, tr(l, "Close menu"));
				}
				MRow::SettingsPage | MRow::GamesPage => {}
			}
			if focused {
				focus = Some(FocusTarget {
					r,
					rad: 18,
					scope: 0x50,
				});
			}
		}
		let games_tab = self.stream.tab == PAGE_GAMES;
		let note = if self.stream.restart {
			tr(l, "Applied when the menu closes")
		} else if games_tab && st.games.is_empty() {
			tr(l, "This host lists no games.")
		} else if games_tab {
			tr(l, "Starts the game on the host and streams it.")
		} else {
			""
		};
		if !note.is_empty() {
			// At the bottom right, on the line of the hints.
			let nw = s.measure(Face::Body, 24, note).min(w / 2);
			s.text_fit(x1 - nw, card.bottom() - 40, Face::Body, 24, WARN_FG, note, w / 2);
		}
		let back = if self.stream.tab == PAGE_HOME { "Close" } else { "Back" };
		let mut hints = vec![(Glyph::Cross, tr(l, "Select"))];
		if self.stream.tab == PAGE_SETTINGS {
			hints.push((Glyph::Dpad, tr(l, "Change")));
		}
		hints.push((Glyph::Circle, tr(l, back)));
		widgets::hints_at(s, &hints, x0, card.bottom() - 52);
		s.alpha = 1.0;
		// The ring waits for the panel to arrive.
		if t < 1.0 {
			None
		} else {
			focus
		}
	}
}

/// Where the title composes split screen `i` of `layout` on the 1920 x 1080 screen (as `split_rects` in the title's
/// convert.c: half the width and height, 16:9 kept, on 8-pixel steps).
pub(crate) fn split_pane_rect(layout: u8, i: usize) -> R {
	let (w, h) = ((SW / 2) & !7, (SH / 2) & !7);
	let (x2, y2) = ((SW / 2 + 7) & !7, (SH / 2 + 7) & !7);
	match (layout, i) {
		(3, 0) => R::new(0, 0, w, h),
		(3, 1) => R::new(x2, 0, w, h),
		(3, 2) => R::new(0, y2, w, h),
		(3, _) => R::new(x2, y2, w, h),
		(2, 0) => R::new(0, 0, SW, h),
		(2, _) => R::new(0, y2, SW, h),
		(_, 0) => R::new(0, 0, w, SH),
		(_, _) => R::new(x2, 0, w, SH),
	}
}
