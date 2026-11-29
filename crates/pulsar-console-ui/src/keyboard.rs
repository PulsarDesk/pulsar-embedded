//! The on-screen keyboard: letters, capitals and symbols, with a digit row that is always
//! there. Used for the connect password, the hosting password, renaming a host and the relay
//! address.

use crate::gfx::R;
use crate::i18n::tr;
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::buttons;
use crate::ui::{title_bar, FocusTarget};
use crate::widgets::{self, Glyph};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KbPage {
	Lower,
	Upper,
	Symbols,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KbPurpose {
	ConnectPassword,
	HostPassword,
	Rename { id: String },
	Relay,
	TotpCode,
	/// This console's name.
	ConsoleName,
	/// The host's UDP port.
	LocalPort,
	/// An address to connect to (`IP` or `IP:port`).
	Address,
	/// A saved host's password.
	HostPassword2 {
		id: String,
	},
	/// Words to look for among the hosts on the home screen.
	Search,
	/// Words to look for among the settings.
	SettingsSearch,
	/// The password a split screen's host asks for.
	SplitPassword {
		pane: u8,
	},
	/// A chat message to the streamed host.
	Chat,
	/// Text for the streamed host's clipboard.
	Clipboard,
	/// Hosting: a chat message to the connected device.
	HostChat,
	RelayPassword,
	/// The relay's two-factor code, after its password.
	RelayCode { password: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fk {
	Shift,
	Symbols,
	Space,
	Backspace,
	Show,
	Done,
}

pub(crate) enum KbResult {
	None,
	Submit(String),
	Cancel,
}

const ROWS_LOWER: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl@", "zxcvbnm.-_"];
const ROWS_UPPER: [&str; 4] = ["1234567890", "QWERTYUIOP", "ASDFGHJKL@", "ZXCVBNM.-_"];
const ROWS_SYMBOLS: [&str; 4] = ["1234567890", "!@#$%^&*()", "+=/\\|[]{}~", "'\"`:;,?<>."];

const COLS: usize = 10;
const CHAR_ROWS: usize = 4;
const KW: i32 = 128;
const KH: i32 = 86;
const KG: i32 = 12;
const KB_W: i32 = COLS as i32 * KW + (COLS as i32 - 1) * KG;
const KX: i32 = (crate::gfx::SW - KB_W) / 2;
const KY: i32 = 418;
const FIELD: R = R::new(KX, 232, KB_W, 104);

pub(crate) struct Keyboard {
	pub purpose: KbPurpose,
	pub title: String,
	pub hint: String,
	pub error: Option<String>,
	pub text: String,
	pub masked: bool,
	pub reveal: bool,
	pub page: KbPage,
	pub row: usize,
	pub col: usize,
	/// Column to return to when coming back up from the function row.
	last_col: usize,
	pub max_len: usize,
	pub allow_empty: bool,
}

impl Keyboard {
	pub fn new(
		purpose: KbPurpose,
		title: &str,
		hint: &str,
		initial: &str,
		masked: bool,
	) -> Keyboard {
		Keyboard {
			purpose,
			title: title.to_string(),
			hint: hint.to_string(),
			error: None,
			text: initial.to_string(),
			masked,
			reveal: false,
			page: KbPage::Lower,
			row: 1,
			col: 4,
			last_col: 4,
			max_len: 64,
			allow_empty: false,
		}
	}

	fn rows(&self) -> &'static [&'static str; 4] {
		match self.page {
			KbPage::Lower => &ROWS_LOWER,
			KbPage::Upper => &ROWS_UPPER,
			KbPage::Symbols => &ROWS_SYMBOLS,
		}
	}

	fn key_rect(row: usize, col: usize) -> R {
		R::new(
			KX + col as i32 * (KW + KG),
			KY + row as i32 * (KH + KG),
			KW,
			KH,
		)
	}

	/// The function row: keys and their rectangles.
	fn fn_keys(&self) -> Vec<(Fk, R)> {
		let y = KY + CHAR_ROWS as i32 * (KH + KG);
		let mut keys: Vec<(Fk, i32)> = vec![(Fk::Shift, 180), (Fk::Symbols, 180)];
		if self.masked {
			keys.extend([
				(Fk::Space, 456),
				(Fk::Backspace, 180),
				(Fk::Show, 152),
				(Fk::Done, 180),
			]);
		} else {
			keys.extend([(Fk::Space, 620), (Fk::Backspace, 180), (Fk::Done, 180)]);
		}
		let mut x = KX;
		keys.into_iter()
			.map(|(k, w)| {
				let r = R::new(x, y, w, KH);
				x += w + KG;
				(k, r)
			})
			.collect()
	}

	fn char_at(&self, row: usize, col: usize) -> char {
		self.rows()[row].chars().nth(col).unwrap_or(' ')
	}

	pub(crate) fn type_char(&mut self, ch: char) {
		if self.text.chars().count() < self.max_len {
			self.text.push(ch);
			self.error = None;
		}
		if self.page == KbPage::Upper && ch.is_alphabetic() {
			self.page = KbPage::Lower;
		}
	}

	pub(crate) fn backspace(&mut self) {
		self.text.pop();
		self.error = None;
	}

	fn shift(&mut self) {
		self.page = if self.page == KbPage::Upper {
			KbPage::Lower
		} else {
			KbPage::Upper
		};
	}

	fn symbols(&mut self) {
		self.page = if self.page == KbPage::Symbols {
			KbPage::Lower
		} else {
			KbPage::Symbols
		};
	}

	pub(crate) fn submit(&mut self) -> KbResult {
		if self.text.is_empty() && !self.allow_empty {
			self.error = Some(String::from(match self.purpose {
				KbPurpose::Rename { .. } => "Type a name first.",
				_ => "Type the password first.",
			}));
			return KbResult::None;
		}
		KbResult::Submit(self.text.clone())
	}

	pub fn input(&mut self, ev: Ev) -> KbResult {
		match ev {
			Ev::Nav(dir) => {
				self.nav(dir);
				KbResult::None
			}
			Ev::Press(buttons::CROSS) => {
				if self.row < CHAR_ROWS {
					let ch = self.char_at(self.row, self.col);
					self.type_char(ch);
					return KbResult::None;
				}
				let keys = self.fn_keys();
				match keys.get(self.col).map(|k| k.0) {
					Some(Fk::Shift) => self.shift(),
					Some(Fk::Symbols) => self.symbols(),
					Some(Fk::Space) => self.type_char(' '),
					Some(Fk::Backspace) => self.backspace(),
					Some(Fk::Show) => self.reveal = !self.reveal,
					Some(Fk::Done) => return self.submit(),
					None => {}
				}
				KbResult::None
			}
			Ev::Press(buttons::SQUARE) => {
				self.backspace();
				KbResult::None
			}
			Ev::Press(buttons::TRIANGLE) => self.submit(),
			Ev::Press(buttons::L2) => {
				self.shift();
				KbResult::None
			}
			Ev::Press(buttons::R2) => {
				self.symbols();
				KbResult::None
			}
			Ev::Press(buttons::CIRCLE) => KbResult::Cancel,
			_ => KbResult::None,
		}
	}

	fn nav(&mut self, dir: Dir) {
		let keys = self.fn_keys();
		if self.row < CHAR_ROWS {
			match dir {
				Dir::Left => self.col = (self.col + COLS - 1) % COLS,
				Dir::Right => self.col = (self.col + 1) % COLS,
				Dir::Up => self.row = self.row.saturating_sub(1),
				Dir::Down => {
					if self.row + 1 < CHAR_ROWS {
						self.row += 1;
					} else {
						// Into the function row: the key under this column.
						self.last_col = self.col;
						let cx = Self::key_rect(0, self.col).cx();
						self.col = keys
							.iter()
							.position(|(_, r)| cx >= r.x && cx < r.right() + KG)
							.unwrap_or(0);
						self.row = CHAR_ROWS;
					}
				}
			}
			if self.row < CHAR_ROWS {
				self.last_col = self.col;
			}
		} else {
			match dir {
				Dir::Left => self.col = (self.col + keys.len() - 1) % keys.len(),
				Dir::Right => self.col = (self.col + 1) % keys.len(),
				Dir::Up => {
					let span = keys[self.col.min(keys.len() - 1)].1;
					let back = Self::key_rect(0, self.last_col).cx();
					self.col = if back >= span.x && back < span.right() {
						self.last_col
					} else {
						(((span.cx() - KX) / (KW + KG)) as usize).min(COLS - 1)
					};
					self.row = CHAR_ROWS - 1;
				}
				Dir::Down => {}
			}
		}
	}

	pub fn draw(&self, s: &mut Scene) -> Option<FocusTarget> {
		let l = s.lang;
		title_bar(s, &self.title, &self.hint);

		// The text field.
		s.rrect(FIELD, 20, SURFACE);
		s.stroke(FIELD, 20, 3, ACCENT_FG);
		let pad = 36;
		let inner_w = FIELD.w - 2 * pad;
		let cy = FIELD.cy();
		let mut caret_x = FIELD.x + pad;
		if self.masked && !self.reveal {
			let step = 30;
			let n = self.text.chars().count() as i32;
			let fit = (inner_w / step).max(1);
			let shown = n.min(fit);
			for i in 0..shown {
				s.circle((FIELD.x + pad + i * step + 9) as f32, cy as f32, 9.0, TEXT);
			}
			caret_x += shown * step + 4;
		} else if !self.text.is_empty() {
			// Show the tail when the text is longer than the field.
			let chars: Vec<char> = self.text.chars().collect();
			let mut start = 0;
			let mut shown: String = chars.iter().collect();
			while start < chars.len() && s.measure(Face::Display, T_HEAD, &shown) > inner_w {
				start += 1;
				shown = chars[start..].iter().collect();
			}
			let w = s.text(
				FIELD.x + pad,
				base(FIELD.y, FIELD.h, T_HEAD),
				Face::Display,
				T_HEAD,
				TEXT,
				&shown,
			);
			caret_x += w + 6;
		}
		s.fill(R::new(caret_x, cy - 28, 3, 56), ACCENT_FG);
		if self.text.is_empty() {
			let ph = tr(
				l,
				match self.purpose {
					KbPurpose::Rename { .. } | KbPurpose::ConsoleName => "Name",
					KbPurpose::Address => "IP address or name",
					KbPurpose::Relay => "Address",
					KbPurpose::LocalPort => "Port",
					KbPurpose::TotpCode | KbPurpose::RelayCode { .. } => "Code",
					KbPurpose::Search | KbPurpose::SettingsSearch => "Search",
					KbPurpose::Chat | KbPurpose::HostChat => "Message",
					KbPurpose::Clipboard => "Text",
					_ => "Password",
				},
			);
			s.text(
				caret_x + 16,
				base(FIELD.y, FIELD.h, T_BODY),
				Face::Body,
				T_BODY,
				FAINT,
				ph,
			);
		}
		if let Some(err) = &self.error {
			s.text_fit(
				FIELD.x + 4,
				FIELD.bottom() + 46,
				Face::Strong,
				T_SMALL,
				DANGER_FG,
				// Set in English here (an empty field) or already in the UI language.
				tr(l, err),
				FIELD.w,
			);
		}

		// Character keys.
		let rows = self.rows();
		let mut focus = None;
		for (ri, row) in rows.iter().enumerate() {
			for (ci, ch) in row.chars().enumerate() {
				let r = Self::key_rect(ri, ci);
				s.hit(r, crate::ui::Hit::Key(ri, ci));
				let focused = self.row == ri && self.col == ci;
				s.rrect(r, 14, if focused { SURFACE3 } else { SURFACE2 });
				let mut buf = [0u8; 4];
				s.text_c(
					r.cx(),
					base(r.y, r.h, 38),
					Face::Strong,
					38,
					TEXT,
					ch.encode_utf8(&mut buf),
				);
				if focused {
					focus = Some(r);
				}
			}
		}

		// Function row.
		for (i, (k, r)) in self.fn_keys().into_iter().enumerate() {
			s.hit(r, crate::ui::Hit::Key(CHAR_ROWS, i));
			let focused = self.row == CHAR_ROWS && self.col == i;
			let active = match k {
				Fk::Shift => self.page == KbPage::Upper,
				Fk::Symbols => self.page == KbPage::Symbols,
				Fk::Show => self.reveal,
				_ => false,
			};
			let fill = match (k, focused, active) {
				(Fk::Done, false, _) => ACCENT,
				(Fk::Done, true, _) => ACCENT_HI,
				(_, _, true) => ACCENT_SOFT,
				(_, true, _) => SURFACE3,
				_ => SURFACE,
			};
			s.rrect(r, 14, fill);
			if k != Fk::Done {
				s.stroke(r, 14, 2, if active { ACCENT } else { BORDER });
			}
			let (cx, cyk) = (r.cx() as f32, r.cy() as f32);
			let by = base(r.y, r.h, T_SMALL);
			match k {
				Fk::Shift => {
					widgets::icon_shift(s, cx, cyk, if active { ACCENT_FG } else { TEXT }, active)
				}
				Fk::Symbols => {
					let label = if self.page == KbPage::Symbols {
						"abc"
					} else {
						"#+="
					};
					s.text_c(r.cx(), by, Face::Strong, T_SMALL, TEXT, label);
				}
				Fk::Space => {
					// A space bar symbol: an open bracket lying down.
					s.line(cx - 34.0, cyk - 2.0, cx - 34.0, cyk + 8.0, 3.0, MUTED);
					s.line(cx - 34.0, cyk + 8.0, cx + 34.0, cyk + 8.0, 3.0, MUTED);
					s.line(cx + 34.0, cyk + 8.0, cx + 34.0, cyk - 2.0, 3.0, MUTED);
				}
				Fk::Backspace => widgets::icon_backspace(s, cx, cyk, TEXT),
				Fk::Show => {
					s.text_c(
						r.cx(),
						by,
						Face::Strong,
						T_SMALL,
						TEXT,
						tr(l, if self.reveal { "Hide" } else { "Show" }),
					);
				}
				Fk::Done => {
					s.text_c(r.cx(), by, Face::Strong, T_SMALL, ON_ACCENT, tr(l, "Done"));
				}
			}
			if focused {
				focus = Some(r);
			}
		}

		let shift = if self.page == KbPage::Upper {
			"Lower case"
		} else {
			"Shift"
		};
		let sym = if self.page == KbPage::Symbols {
			"Letters"
		} else {
			"Symbols"
		};
		widgets::hint_bar(
			s,
			&[
				(Glyph::L2, tr(l, shift)),
				(Glyph::R2, tr(l, sym)),
				(Glyph::Square, tr(l, "Delete")),
				(Glyph::Triangle, tr(l, "Done")),
				(Glyph::Circle, tr(l, "Back")),
			],
		);
		focus.map(|r| FocusTarget {
			r,
			rad: 14,
			scope: 0x30,
		})
	}
}
