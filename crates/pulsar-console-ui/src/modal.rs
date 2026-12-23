//! Layers over a screen: confirm dialogs, the host menu, the value picker, the keyboard for
//! settings and renaming, and the "allow this device?" prompt while hosting.

use crate::gfx::{round_i, R, SH, SW};
use crate::i18n::{tr, trf};
use crate::keyboard::{KbPurpose, KbResult, Keyboard};
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::settings::Row;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::ui::{Anim, FocusTarget, Ui};
use crate::widgets::{self, Btn, Glyph};

pub(crate) enum Modal {
	Dialog(Dialog),
	Picker(Picker),
	Keyboard(Keyboard),
	/// Settings › About › Open source licences.
	Licenses(Licenses),
	/// Files being copied.
	Copies(crate::copies::CopyList),
}

/// The open-source components: (name, version, licence), from `licenses.txt` (`tools/licenses.py`).
pub(crate) fn licenses() -> &'static [(&'static str, &'static str, &'static str)] {
	static LIST: std::sync::OnceLock<Vec<(&'static str, &'static str, &'static str)>> = std::sync::OnceLock::new();
	LIST.get_or_init(|| {
		include_str!("licenses.txt")
			.lines()
			.filter_map(|l| {
				let mut f = l.split('\t');
				Some((f.next()?, f.next()?, f.next()?))
			})
			.collect()
	})
}

const LIC_ROW_H: i32 = 52;
const LIC_VISIBLE: usize = 13;

/// The licence list: its first row shown.
#[derive(Default)]
pub(crate) struct Licenses {
	pub top: usize,
}

impl Licenses {
	fn max_top() -> usize {
		licenses().len().saturating_sub(LIC_VISIBLE)
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DialogKind {
	Exit,
	StopHosting,
	Forget {
		id: String,
	},
	/// Options on a saved host: Connect / Rename / Forget.
	HostMenu {
		id: String,
		name: String,
	},
	/// Turn the two-factor code off.
	TotpOff,
	/// Split screen from the home screen: the layout...
	SplitLayout,

	/// Hosting: what can be done with the connected device (`session`: one is connected).
	HostTools {
		session: bool,
		/// The session it is about ([`crate::types::HostSession::id`]).
		id: u64,
		blocked: bool,
		/// The devices that watch the shared stream: (session id, blocked), one row each after Disconnect.
		watching: Vec<(u64, bool)>,
		/// A row for the list of copies.
		files: bool,
	},
	/// One copy of the list; its rows' actions, `None` for Cancel.
	Copy {
		key: u64,
		actions: Vec<Option<CopyAction>>,
	},
	CancelCopy {
		key: u64,
	},
	/// A folder that is copied exists at the target: update it, make a new copy, or cancel.
	CopyQuestion {
		key: u64,
	},
	/// Keep a host seen on the network.
	SaveHost {
		id: String,
		name: String,
	},
	/// A saved host's tile: first the icon...
	HostIcon {
		id: String,
	},
	/// ...then the colour.
	HostColor {
		id: String,
		icon: crate::types::HostIcon,
	},
	/// The paired devices: one row each, then "Forget all".
	PairedList {
		keys: Vec<String>,
	},
	/// A paired device whose controls are blocked: keep, give them back, forget.
	BlockedPaired {
		key: String,
		name: String,
	},
	ForgetPaired {
		key: Option<String>,
	},
}

pub(crate) struct Dialog {
	pub kind: DialogKind,
	pub title: String,
	pub body: String,
	pub buttons: Vec<(String, Btn)>,
	pub focus: usize,
	/// A switch above the buttons (label, on): focus `buttons.len()` is on it, Cross flips it.
	pub check: Option<(String, bool)>,
}

impl Dialog {
	/// The first button is the safe choice and has the focus.
	pub fn new(kind: DialogKind, title: &str, body: &str, buttons: &[(&str, Btn)]) -> Dialog {
		Dialog {
			kind,
			title: title.to_string(),
			body: body.to_string(),
			buttons: buttons.iter().map(|(l, b)| (l.to_string(), *b)).collect(),
			focus: 0,
			check: None,
		}
	}

	pub fn exit(l: Language) -> Dialog {
		let mut d = Dialog::new(
			DialogKind::Exit,
			tr(l, "Close Pulsar?"),
			tr(l, "You will go back to the PS5 home screen."),
			&[(tr(l, "Stay"), Btn::Neutral), (tr(l, "Close"), Btn::Primary)],
		);
		d.check = Some((tr(l, "Also stop hosting: nobody can connect until Pulsar is opened again").to_string(), false));
		d
	}

	pub fn host_menu(l: Language, id: &str, name: &str) -> Dialog {
		Self::host_menu_for(l, id, name, false, false)
	}

	/// The saved host's menu; `favorite` / `password`: what it has now (the rows say what they do).
	pub fn host_menu_for(l: Language, id: &str, name: &str, favorite: bool, password: bool) -> Dialog {
		Dialog::new(
			DialogKind::HostMenu {
				id: id.to_string(),
				name: name.to_string(),
			},
			name,
			&widgets::group_id(id),
			&[
				(tr(l, "Connect"), Btn::Neutral),
				(tr(l, "Rename"), Btn::Neutral),
				(tr(l, "Edit look"), Btn::Neutral),
				(tr(l, if password { "Change password" } else { "Save a password" }), Btn::Neutral),
				(tr(l, if favorite { "Remove from favourites" } else { "Add to favourites" }), Btn::Neutral),
				(tr(l, "Forget"), Btn::Danger),
			],
		)
	}

	/// As the desktop app's split picker: a title, a line, three layouts side by side.
	pub fn split_layout(l: Language) -> Dialog {
		Dialog::split_layout_at(l, 0)
	}

	/// The layout picker with the layout in force (1..=3; 0: none) focused.
	pub fn split_layout_at(l: Language, current: u8) -> Dialog {
		let mut d = Dialog::new(
			DialogKind::SplitLayout,
			tr(l, "How should the screen split?"),
			tr(l, "Each pane is an independent game-stream session \u{2014} to the same or different hosts."),
			&[(tr(l, "2 side by side"), Btn::Neutral), (tr(l, "2 stacked"), Btn::Neutral), (tr(l, "2\u{00d7}2 (four)"), Btn::Neutral)],
		);
		d.focus = current.clamp(1, 3) as usize - 1;
		d
	}

	/// Hosting: the connected device (message, block, disconnect), the devices watching its stream (give or take
	/// each one's controls), the files being copied and a new one-time password.
	pub fn host_tools(l: Language, id: u64, peer: Option<&str>, blocked: bool, watching: &[crate::types::HostWatcher], files: bool) -> Dialog {
		let watcher_rows: Vec<String> = watching
			.iter()
			.map(|w| format!("{} \u{00b7} {}", w.peer, tr(l, if w.blocked { "Give the controls back" } else { "Block its controls" })))
			.collect();
		let mut rows: Vec<(&str, Btn)> = Vec::new();
		if peer.is_some() {
			rows.push((tr(l, "Send a message"), Btn::Neutral));
			rows.push((tr(l, if blocked { "Give the controls back" } else { "Block its controls" }), Btn::Neutral));
			rows.push((tr(l, "Disconnect"), Btn::Danger));
			rows.extend(watcher_rows.iter().map(|r| (r.as_str(), Btn::Neutral)));
		}
		if files {
			rows.push((tr(l, "Files"), Btn::Neutral));
		}
		rows.push((tr(l, "New one-time password"), Btn::Neutral));
		let title = match peer {
			Some(p) => p.to_string(),
			None => tr(l, "Hosting").to_string(),
		};
		let body = if peer.is_some() { tr(l, "Connected to this PS5") } else { tr(l, "Nobody is connected.") };
		let watching = if peer.is_some() { watching.iter().map(|w| (w.id, w.blocked)).collect() } else { Vec::new() };
		Dialog::new(DialogKind::HostTools { session: peer.is_some(), id, blocked, watching, files }, &title, body, &rows)
	}

	/// A host seen on the network: what is known of it, and Save.
	pub fn save_host(l: Language, id: &str, name: &str, address: &str) -> Dialog {
		let mut body = format!("ID {}", widgets::group_id(id));
		if !address.is_empty() {
			body.push_str(&format!(" \u{00b7} {} {address}", tr(l, "On this network")));
		}
		body.push_str(". ");
		body.push_str(tr(l, "Saved devices stay on the home screen, also when they are not on this network."));
		Dialog::new(
			DialogKind::SaveHost { id: id.to_string(), name: name.to_string() },
			&trf(l, "Save {}?", &[name]),
			&body,
			&[(tr(l, "Cancel"), Btn::Neutral), (tr(l, "Save"), Btn::Primary)],
		)
	}

	/// The icons for a saved host's tile, as a list.
	pub fn host_icon(l: Language, id: &str, name: &str) -> Dialog {
		let rows: Vec<(&str, Btn)> = crate::home::ICON_NAMES.iter().map(|n| (tr(l, n), Btn::Neutral)).collect();
		Dialog::new(DialogKind::HostIcon { id: id.to_string() }, name, tr(l, "The picture on its card"), &rows)
	}

	pub fn host_color(l: Language, id: &str, name: &str, icon: crate::types::HostIcon) -> Dialog {
		let rows: Vec<(&str, Btn)> = crate::home::COLOR_NAMES.iter().map(|n| (tr(l, n), Btn::Neutral)).collect();
		Dialog::new(DialogKind::HostColor { id: id.to_string(), icon }, name, tr(l, "The colour of its card"), &rows)
	}

	pub fn forget(l: Language, id: &str, name: &str) -> Dialog {
		Dialog::new(
			DialogKind::Forget { id: id.to_string() },
			&trf(l, "Forget {}?", &[name]),
			tr(l, "It is removed from this PS5. You can add it again with its ID."),
			&[(tr(l, "Keep"), Btn::Neutral), (tr(l, "Forget"), Btn::Danger)],
		)
	}

	/// Most paired devices listed (the ones seen last); "Forget all" covers the rest.
	pub const PAIRED_ROWS: usize = 6;

	pub fn paired_list(l: Language, devices: &[PairedDevice], now: u64) -> Dialog {
		// The blocked ones first: this is where their controls are given back.
		let mut shown: Vec<&PairedDevice> = devices.iter().collect();
		shown.sort_by_key(|d| !d.blocked);
		shown.truncate(Self::PAIRED_ROWS);
		let mut rows: Vec<(String, Btn)> = shown
			.iter()
			.map(|d| {
				let name = paired_name(d);
				if d.blocked {
					return (format!("{} \u{00b7} {name}", tr(l, "Controls blocked")), Btn::Neutral);
				}
				let when = crate::ui::ago(l, now, d.last_seen_unix);
				let label = if when.is_empty() { name } else { format!("{name} \u{00b7} {when}") };
				(label, Btn::Neutral)
			})
			.collect();
		rows.push((tr(l, "Forget all").to_string(), Btn::Danger));
		let more = devices.len() - shown.len();
		let body = if shown.iter().any(|d| d.blocked) {
			let text = tr(l, "Cross: forget a device or unblock it.");
			if more > 0 { format!("{text} (+{more})") } else { text.to_string() }
		} else if more > 0 {
			trf(l, "Cross on a device forgets it. {} more are not listed.", &[&more.to_string()])
		} else {
			tr(l, "Cross on a device forgets it.").to_string()
		};
		let mut d = Dialog::new(
			DialogKind::PairedList { keys: shown.iter().map(|d| d.key.clone()).collect() },
			tr(l, "Paired devices"),
			&body,
			&[],
		);
		d.buttons = rows;
		d
	}

	pub fn blocked_paired(l: Language, d: &PairedDevice) -> Dialog {
		let name = paired_name(d);
		Dialog::new(
			DialogKind::BlockedPaired { key: d.key.clone(), name: name.clone() },
			&name,
			tr(l, if d.left { "Controls blocked. It removed the pairing itself." } else { "Controls blocked until you give them back." }),
			&[
				(tr(l, "Keep"), Btn::Neutral),
				(tr(l, "Give the controls back"), Btn::Neutral),
				(tr(l, "Forget"), Btn::Danger),
			],
		)
	}

	pub fn forget_paired_one(l: Language, key: &str, name: &str) -> Dialog {
		Dialog::new(
			DialogKind::ForgetPaired { key: Some(key.to_string()) },
			&trf(l, "Forget {}?", &[name]),
			tr(l, "If it is connected now, its session ends. It needs the password again the next time it connects to this PS5."),
			&[(tr(l, "Keep"), Btn::Neutral), (tr(l, "Forget"), Btn::Danger)],
		)
	}

	pub fn forget_paired(l: Language, n: usize) -> Dialog {
		let title = if n == 1 {
			tr(l, "Forget the paired device?").to_string()
		} else {
			trf(l, "Forget all {} paired devices?", &[&n.to_string()])
		};
		Dialog::new(
			DialogKind::ForgetPaired { key: None },
			&title,
			tr(
				l,
				if n == 1 {
					"If it is connected now, its session ends. It needs the password again the next time it connects to this PS5."
				} else {
					"The sessions of those connected now end. They need the password again the next time they connect to this PS5."
				},
			),
			&[(tr(l, "Keep"), Btn::Neutral), (tr(l, "Forget"), Btn::Danger)],
		)
	}

	/// A list of actions instead of a question with buttons.
	fn is_list(&self) -> bool {
		matches!(
			self.kind,
			DialogKind::HostMenu { .. }
				| DialogKind::PairedList { .. }
				| DialogKind::BlockedPaired { .. }
				| DialogKind::HostIcon { .. }
				| DialogKind::HostColor { .. }
				| DialogKind::HostTools { .. }
				| DialogKind::Copy { .. }
				| DialogKind::CopyQuestion { .. }
		)
	}
}

fn paired_name(d: &PairedDevice) -> String {
	if d.name.trim().is_empty() {
		widgets::group_id(&d.id)
	} else {
		d.name.clone()
	}
}

const PICK_ROW_H: i32 = 72;
const PICK_VISIBLE: usize = 8;

/// A list of values for one setting.
pub(crate) struct Picker {
	pub row: Row,
	pub title: String,
	pub options: Vec<String>,
	/// The row under the focus.
	pub sel: usize,
	/// The value in effect.
	pub current: usize,
	pub scroll: Anim,
}

impl Picker {
	pub fn new(row: Row, title: &str, options: Vec<String>, current: usize) -> Picker {
		let mut p = Picker {
			row,
			title: title.to_string(),
			options,
			sel: current,
			current,
			scroll: Anim::new(0.0, 140),
		};
		let t = p.scroll_for(current, 0);
		p.scroll.jump(t as f32);
		p
	}

	/// First visible row that keeps `sel` in view, starting from `top`.
	fn scroll_for(&self, sel: usize, top: usize) -> usize {
		let max = self.options.len().saturating_sub(PICK_VISIBLE);
		let mut t = top;
		if sel < t {
			t = sel;
		}
		if sel >= t + PICK_VISIBLE {
			t = sel + 1 - PICK_VISIBLE;
		}
		t.min(max)
	}

	pub(crate) fn move_to(&mut self, sel: usize, now: u64) {
		self.sel = sel;
		let top = round_i(self.scroll.get(u64::MAX)) as usize / PICK_ROW_H as usize;
		let t = self.scroll_for(sel, top);
		self.scroll.set((t as i32 * PICK_ROW_H) as f32, now);
	}
}

const INCOMING_LABELS: [(&str, Btn); 3] = [
	("Deny", Btn::Neutral),
	("View only", Btn::Neutral),
	("Allow", Btn::Primary),
];
const PAIR_LABELS: [(&str, Btn); 2] = [("Deny", Btn::Neutral), ("Pair", Btn::Primary)];

impl Ui {
	pub(crate) fn modal_input(&mut self, ev: Ev) {
		let now = self.now;
		let l = self.lang();
		let Some(modal) = self.modal.as_mut() else {
			return;
		};
		match modal {
			Modal::Dialog(d) => {
				let n = d.buttons.len();
				let list = d.is_list();
				let on_check = d.check.is_some() && d.focus == n;
				match ev {
					// The switch above the buttons: up to it, down back to the safe button; Cross flips it.
					Ev::Nav(Dir::Up) if !list && d.check.is_some() => d.focus = n,
					Ev::Nav(Dir::Down) if on_check => d.focus = 0,
					Ev::Press(buttons::CROSS) if on_check => {
						if let Some((_, on)) = d.check.as_mut() {
							*on = !*on;
						}
					}
					Ev::Nav(Dir::Left | Dir::Right) if on_check => {}
					Ev::Nav(Dir::Left) if !list => d.focus = d.focus.saturating_sub(1),
					Ev::Nav(Dir::Right) if !list => d.focus = (d.focus + 1).min(n - 1),
					Ev::Nav(Dir::Up) if list => d.focus = d.focus.saturating_sub(1),
					Ev::Nav(Dir::Down) if list => d.focus = (d.focus + 1).min(n - 1),
					Ev::Press(buttons::CROSS) => {
						let (kind, focus) = (d.kind.clone(), d.focus);
						let checked = d.check.as_ref().is_some_and(|c| c.1);
						self.modal = None;
						if kind == DialogKind::Exit {
							if focus == 1 {
								self.act(Action::Exit { stop_host: checked });
							}
						} else {
							self.dialog_choice(kind, focus);
						}
					}
					Ev::Press(buttons::CIRCLE) => match d.kind {
						DialogKind::Copy { key, .. } | DialogKind::CancelCopy { key } | DialogKind::CopyQuestion { key } => self.back_to_copies(key),
						_ => self.modal = None,
					},
					_ => {}
				}
			}
			Modal::Copies(_) => self.copies_input(ev),
			// Up / down a row, left / right (and L1 / R1) a page; Circle or Cross closes.
			Modal::Licenses(v) => match ev {
				Ev::Nav(Dir::Up) => v.top = v.top.saturating_sub(1),
				Ev::Nav(Dir::Down) => v.top = (v.top + 1).min(Licenses::max_top()),
				Ev::Nav(Dir::Left) | Ev::Press(buttons::L1) => v.top = v.top.saturating_sub(LIC_VISIBLE),
				Ev::Nav(Dir::Right) | Ev::Press(buttons::R1) => v.top = (v.top + LIC_VISIBLE).min(Licenses::max_top()),
				Ev::Press(buttons::CIRCLE) | Ev::Press(buttons::CROSS) => self.modal = None,
				_ => {}
			},
			Modal::Picker(p) => match ev {
				Ev::Nav(Dir::Up) if p.sel > 0 => p.move_to(p.sel - 1, now),
				Ev::Nav(Dir::Down) if p.sel + 1 < p.options.len() => p.move_to(p.sel + 1, now),
				Ev::Press(buttons::CROSS) => {
					let (row, sel) = (p.row, p.sel);
					self.modal = None;
					self.set_row_index(row, sel);
				}
				Ev::Press(buttons::CIRCLE) => self.modal = None,
				_ => {}
			},
			Modal::Keyboard(kb) => match kb.input(ev) {
				KbResult::Submit(text) => {
					let purpose = kb.purpose.clone();
					// An address that cannot be one stays on the keyboard.
					if purpose == KbPurpose::Relay && crate::settings::tidy_relay(&text).is_none() {
						kb.error = Some(
							tr(l, "That is not an address. Example: relay.example.com:21116")
								.to_string(),
						);
						return;
					}
					self.modal = None;
					match purpose {
						KbPurpose::Relay => {
							if let Some(relay) = crate::settings::tidy_relay(&text) {
								if relay != self.settings.relay {
									self.apply_setting(SettingChange::Relay(relay));
								}
							}
						}
						KbPurpose::HostPassword => {
							let value = if text.is_empty() { None } else { Some(text) };
							self.apply_setting(SettingChange::HostPassword(value));
						}
						KbPurpose::Rename { id } => {
							self.act(Action::RenameHost {
								id,
								name: text.trim().to_string(),
							});
						}
						KbPurpose::TotpCode => self.act(Action::TotpConfirm(text)),
						KbPurpose::ConsoleName => self.act(Action::RenameConsole(text.trim().to_string())),
						KbPurpose::Search => self.home.search = text.trim().to_string(),
						KbPurpose::SettingsSearch => {
							self.setv.search = text.trim().to_string();
							self.setv.row = 0;
							self.setv.first = 0;
							self.setv.in_tabs = false;
						}
						KbPurpose::SplitPassword { pane } => {
							if !text.is_empty() {
								self.act(Action::SplitPassword { pane, password: text });
							}
						}
						KbPurpose::HostChat => {
							if !text.trim().is_empty() {
								self.act(Action::HostSendChat(text));
							}
						}
						KbPurpose::Chat => {
							if !text.trim().is_empty() {
								self.act(Action::SendChat(text));
							}
						}
						KbPurpose::Clipboard => {
							if !text.is_empty() {
								self.act(Action::SendClipboard(text));
							}
						}
						KbPurpose::HostPassword2 { id } => {
							let password = if text.is_empty() { None } else { Some(text) };
							self.act(Action::SetHostPassword { id, password });
						}
						KbPurpose::Address => {
							let t = text.trim().to_string();
							if crate::entry::is_address(&t) {
								let save = self.entry.save;
								match self.pick {
									Some(_) => self.picked(t),
									None => self.connect(&t, save),
								}
							} else {
								let l = self.lang();
								self.entry.notice = Some(
									tr(l, "That is not an address. Type an IP or a name, with its port when needed: 192.168.1.20:52310, pc.example.com.")
										.to_string(),
								);
							}
						}
						KbPurpose::LocalPort => match text.trim() {
							"" => self.apply_setting(SettingChange::LocalPort(0)),
							t => {
								if let Some(p) = t.parse::<u16>().ok().filter(|p| *p >= 1024) {
									self.apply_setting(SettingChange::LocalPort(p));
								}
							}
						},
						KbPurpose::RelayPassword => {
							let mut kb = Keyboard::new(
								KbPurpose::RelayCode { password: text },
								tr(l, "Relay two-factor code"),
								tr(l, "The 6-digit code, if the relay asks for one. Leave it empty if it does not."),
								"",
								false,
							);
							kb.allow_empty = true;
							kb.max_len = 6;
							self.modal = Some(Modal::Keyboard(kb));
						}
						KbPurpose::RelayCode { password } => {
							let code = text.trim().to_string();
							self.act(Action::RelaySignIn {
								password,
								code: (!code.is_empty()).then_some(code),
							});
						}
						KbPurpose::ConnectPassword => {}
					}
				}
				KbResult::Cancel => self.modal = None,
				KbResult::None => {}
			},
		}
	}

	fn dialog_choice(&mut self, kind: DialogKind, focus: usize) {
		let l = self.lang();
		match (kind, focus) {
			(DialogKind::StopHosting, 1) => self.act(Action::HostStop),
			(DialogKind::Forget { id }, 1) => self.act(Action::ForgetHost { id }),
			(DialogKind::ForgetPaired { key }, 1) => self.act(Action::ForgetPaired { key }),
			(DialogKind::TotpOff, 1) => self.apply_setting(SettingChange::HostTotpOff),
			(DialogKind::PairedList { keys }, i) => {
				self.modal = Some(Modal::Dialog(match keys.get(i) {
					Some(key) => match self.app.paired.iter().find(|d| &d.key == key) {
						Some(d) if d.blocked => Dialog::blocked_paired(l, d),
						d => Dialog::forget_paired_one(l, key, &d.map(paired_name).unwrap_or_default()),
					},
					None => Dialog::forget_paired(l, self.app.paired.len()),
				}));
			}
			(DialogKind::BlockedPaired { key, .. }, 1) => self.act(Action::GiveBackPaired { key }),
			(DialogKind::BlockedPaired { key, name }, 2) => {
				self.modal = Some(Modal::Dialog(Dialog::forget_paired_one(l, &key, &name)))
			}
			(DialogKind::HostMenu { id, .. }, 0) => self.connect(&id, true),
			(DialogKind::HostMenu { id, name }, 1) => {
				let mut kb = Keyboard::new(
					KbPurpose::Rename { id: id.clone() },
					tr(l, "Rename"),
					&trf(l, "A new name for {}.", &[&widgets::group_id(&id)]),
					&name,
					false,
				);
				kb.max_len = 32;
				self.modal = Some(Modal::Keyboard(kb));
			}
			(DialogKind::HostMenu { id, name }, 2) => {
				self.modal = Some(Modal::Dialog(Dialog::host_icon(l, &id, &name)))
			}
			(DialogKind::HostMenu { id, .. }, 3) => {
				let has = self.app.saved.iter().find(|h| h.id == id).and_then(|h| h.password.clone()).unwrap_or_default();
				let mut kb = Keyboard::new(
					KbPurpose::HostPassword2 { id },
					tr(l, "Password"),
					tr(l, "Sent when connecting, so the host does not ask. Leave it empty to forget it."),
					&has,
					true,
				);
				kb.allow_empty = true;
				self.modal = Some(Modal::Keyboard(kb));
			}
			(DialogKind::HostMenu { id, .. }, 4) => {
				let on = !self.app.saved.iter().any(|h| h.id == id && h.favorite);
				self.act(Action::SetFavorite { id, on });
			}
			(DialogKind::HostMenu { id, name }, 5) => {
				self.modal = Some(Modal::Dialog(Dialog::forget(l, &id, &name)))
			}
			(DialogKind::SaveHost { id, name }, 1) => self.act(Action::SaveHost { id, name }),
			(DialogKind::SplitLayout, i) => {
				self.act(Action::SplitOpen { layout: i as u8 + 1 });
				self.open_split();
			}
			(DialogKind::HostTools { session: true, .. }, 0) => {
				let mut kb = Keyboard::new(KbPurpose::HostChat, tr(l, "Message"), tr(l, "Sent to the connected device."), "", false);
				kb.max_len = 500;
				self.modal = Some(Modal::Keyboard(kb));
			}
			(DialogKind::HostTools { session: true, blocked, .. }, 1) => self.act(Action::HostBlock(!blocked)),
			(DialogKind::HostTools { session: true, .. }, 2) => self.act(Action::HostKick),
			(DialogKind::HostTools { session: true, watching, .. }, i) if (3..3 + watching.len()).contains(&i) => {
				let (id, blocked) = watching[i - 3];
				self.act(Action::HostBlockSession { id, blocked: !blocked });
			}
			(DialogKind::HostTools { session, watching, files: true, .. }, i) if i == if session { 3 + watching.len() } else { 0 } => self.open_copies(),
			(DialogKind::HostTools { .. }, _) => self.act(Action::HostNewPassword),
			(DialogKind::Copy { key, actions }, i) => {
				if let Some(action) = actions.get(i) {
					self.copy_choice(key, *action);
				}
			}
			(DialogKind::CopyQuestion { key }, i) => self.copy_answer(key, i),
			(DialogKind::CancelCopy { key }, i) => {
				self.back_to_copies(key);
				if i == 1 {
					self.act(Action::Copy { key, what: CopyAction::Cancel });
				}
			}
			(DialogKind::HostIcon { id }, i) => {
				let name = self.app.saved.iter().find(|h| h.id == id).map(|h| h.name.clone()).unwrap_or_default();
				let icon = crate::types::HostIcon::ALL[i.min(crate::types::HostIcon::ALL.len() - 1)];
				self.modal = Some(Modal::Dialog(Dialog::host_color(l, &id, &name, icon)));
			}
			(DialogKind::HostColor { id, icon }, i) => self.act(Action::SetHostLook { id, icon, color: i as u8 }),
			_ => {}
		}
	}

	/// The "allow this device?" prompt: Deny has the focus first, Circle denies.
	pub(crate) fn incoming_input(&mut self, ev: Ev) {
		let Some((id, pair)) = self.incoming().map(|r| (r.id, r.pair)) else {
			return;
		};
		let last = if pair { PAIR_LABELS.len() } else { INCOMING_LABELS.len() } - 1;
		let focus = self.flow.incoming_focus.min(last);
		let answer = match ev {
			Ev::Nav(Dir::Left) => {
				self.flow.incoming_focus = focus.saturating_sub(1);
				None
			}
			Ev::Nav(Dir::Right) => {
				self.flow.incoming_focus = (focus + 1).min(last);
				None
			}
			Ev::Press(_) if !self.incoming_armed() => None,
			Ev::Press(buttons::CROSS) => Some(match (pair, focus) {
				(_, 0) => Action::DenyIncoming(id),
				(false, 1) => Action::AllowIncomingViewOnly(id),
				_ => Action::AllowIncoming(id),
			}),
			Ev::Press(buttons::CIRCLE) => Some(Action::DenyIncoming(id)),
			_ => None,
		};
		if let Some(action) = answer {
			self.flow.answered = Some(id);
			self.flow.incoming_focus = 0;
			self.act(action);
		}
	}

	pub(crate) fn draw_modal(&self, s: &mut Scene) -> Option<FocusTarget> {
		let l = s.lang;
		if let Some(IncomingRequest { peer, pair, .. }) = self.incoming() {
			let labels: &[(&str, Btn)] = if *pair { &PAIR_LABELS } else { &INCOMING_LABELS };
			let sel = self.flow.incoming_focus.min(labels.len() - 1);
			let left = self.incoming_secs_left();
			// Deny shows its countdown, as on the desktop: "Deny (30)".
			let buttons: Vec<(String, Btn)> = labels
				.iter()
				.enumerate()
				.map(|(i, (t, b))| (if i == 0 { format!("{} ({left})", tr(l, t)) } else { tr(l, t).to_string() }, *b))
				.collect();
			let (title, body) = if *pair {
				(
					trf(l, "Pair with {}?", &[peer]),
					tr(l, "It will connect to this PS5 without a password and without asking. You can forget it in Settings \u{203a} Hosting."),
				)
			} else {
				(
					trf(l, "Allow {}?", &[peer]),
					tr(l, "This device wants to see and control this PS5. View only lets it watch without control."),
				)
			};
			let f = draw_question(s, &title, body, &buttons, sel, 0x62);
			widgets::hint_bar(s, &[(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Deny"))]);
			return f;
		}
		let Some(modal) = self.modal.as_ref() else {
			if let Some(setup) = self.totp_sheet() {
				return self.draw_totp(s, setup);
			}
			let which = self.notice()?;
			return self.draw_notice(s, which);
		};
		match modal {
			Modal::Dialog(d) if d.kind == DialogKind::SplitLayout => {
				let f = draw_split_layout(s, d);
				widgets::hint_bar(s, &[(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Close"))]);
				f
			}
			Modal::Dialog(d) if d.is_list() => draw_list(s, d),
			Modal::Dialog(d) => {
				let f = draw_question_check(s, &d.title, &d.body, &d.buttons, d.focus, 0x60, d.check.as_ref());
				widgets::hint_bar(s, &[(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Back"))]);
				f
			}
			Modal::Picker(p) => draw_picker(s, p, self.now),
			Modal::Licenses(v) => draw_licenses(s, v),
			Modal::Copies(v) => crate::copies::draw_copies(s, v, &self.app),
			Modal::Keyboard(kb) => {
				// The keyboard is a screen of its own, not a card over the previous one.
				s.background();
				kb.draw(s)
			}
		}
	}

	/// A modal animation is running.
	pub(crate) fn modal_animating(&self) -> bool {
		// An update under way: its bar creeps between the app's updates.
		self.app.update.busy()
			// The host card's ring (see `draw_host_self`), only while it can be seen.
			|| (matches!(self.app.host, HostState::Running { .. }) && self.route == crate::ui::Route::Home)
			|| match &self.modal {
				Some(Modal::Picker(p)) => p.scroll.active(self.now),
				_ => false,
			}
	}
}

pub(crate) fn panel(s: &mut Scene, r: R) {
	// The card itself: a click on it outside its buttons does nothing (a click beside it closes it).
	s.hit(r, crate::ui::Hit::Panel);
	s.glow(r, 28, 70, BLACK.a(150));
	s.rrect(r, 28, SURFACE2);
	s.stroke(r, 28, 2, BORDER_STRONG);
}

/// A question with buttons, centred.
pub(crate) fn draw_question(
	s: &mut Scene,
	title: &str,
	body: &str,
	buttons: &[(String, Btn)],
	focus: usize,
	scope: u32,
) -> Option<FocusTarget> {
	draw_question_check(s, title, body, buttons, focus, scope, None)
}

/// A question with buttons and, above them, a switch (focus `buttons.len()`).
pub(crate) fn draw_question_check(
	s: &mut Scene,
	title: &str,
	body: &str,
	buttons: &[(String, Btn)],
	focus: usize,
	scope: u32,
	check: Option<&(String, bool)>,
) -> Option<FocusTarget> {
	let w = 900;
	let pad = 56;
	let lines = s.fonts.wrap(Face::Body, T_BODY, body, w - 2 * pad, 4);
	let title_lines = s.fonts.wrap(Face::Display, T_HEAD, title, w - 2 * pad, 2);
	let check_lines = check.map(|(label, _)| s.fonts.wrap(Face::Body, T_BODY, label, w - 2 * pad - 72, 2)).unwrap_or_default();
	let check_h = if check.is_some() { check_lines.len().max(1) as i32 * 40 + 44 } else { 0 };
	let h = pad + title_lines.len() as i32 * 54 + 20 + lines.len() as i32 * 42 + 44 + check_h + 84 + pad;
	let r = R::new((SW - w) / 2, (SH - h) / 2, w, h);
	panel(s, r);
	let mut y = r.y + pad + 40;
	for l in &title_lines {
		s.text(r.x + pad, y, Face::Display, T_HEAD, TEXT, l);
		y += 54;
	}
	y += 20 - 8;
	for l in &lines {
		s.text(r.x + pad, y, Face::Body, T_BODY, MUTED, l);
		y += 42;
	}
	let mut out = None;
	if let Some((_, on)) = check {
		// A box with a tick, its label beside it; the whole row takes the pointer.
		let row = R::new(r.x + pad - 16, y - 8, w - 2 * pad + 32, check_h - 24);
		s.hit(row, crate::ui::Hit::Choice(buttons.len()));
		let bx = R::new(r.x + pad, row.y + (row.h - 40) / 2, 40, 40);
		s.rrect(bx, 10, if *on { ACCENT } else { SURFACE3 });
		s.stroke(bx, 10, 2, if *on { ACCENT } else { BORDER_STRONG });
		if *on {
			widgets::icon_check(s, bx.cx() as f32, bx.cy() as f32, 26.0, 4.0, WHITE);
		}
		let mut ty = row.y + (row.h - check_lines.len() as i32 * 40) / 2 + 30;
		for l in &check_lines {
			s.text(bx.right() + 24, ty, Face::Body, T_BODY, TEXT, l);
			ty += 40;
		}
		if focus == buttons.len() {
			out = Some(FocusTarget { r: row, rad: 16, scope });
		}
	}
	// Buttons, right-aligned.
	let widths: Vec<i32> = buttons
		.iter()
		.map(|(l, _)| (s.measure(Face::Strong, T_BODY, l) + 96).max(240))
		.collect();
	let total: i32 = widths.iter().sum::<i32>() + (buttons.len() as i32 - 1) * 24;
	let mut x = r.right() - pad - total;
	let by = r.bottom() - pad - 84;
	for (i, ((label, style), bw)) in buttons.iter().zip(widths.iter()).enumerate() {
		let b = R::new(x, by, *bw, 84);
		s.hit(b, crate::ui::Hit::Choice(i));
		widgets::button(s, b, label, *style, i == focus, true);
		if i == focus {
			out = Some(FocusTarget {
				r: b,
				rad: 18,
				scope,
			});
		}
		x += bw + 24;
	}
	out
}

/// The split layouts: three tiles, each a small diagram of its panes and a label (the desktop app's picker).
fn draw_split_layout(s: &mut Scene, d: &Dialog) -> Option<FocusTarget> {
	let pad = 56;
	let (tile_w, tile_h, gap) = (300, 250, 28);
	let w = 2 * pad + 3 * tile_w + 2 * gap;
	let lines = s.fonts.wrap(Face::Body, T_SMALL, &d.body, w - 2 * pad, 2);
	let h = pad + 50 + 16 + lines.len() as i32 * 38 + 36 + tile_h + pad;
	let r = R::new((SW - w) / 2, (SH - h) / 2, w, h);
	panel(s, r);
	s.text_fit(r.x + pad, r.y + pad + 40, Face::Display, T_HEAD, TEXT, &d.title, w - 2 * pad);
	let mut y = r.y + pad + 50 + 16 + 24;
	for line in &lines {
		s.text(r.x + pad, y, Face::Body, T_SMALL, MUTED, line);
		y += 38;
	}
	let ty = r.bottom() - pad - tile_h;
	let mut out = None;
	for (i, (label, _)) in d.buttons.iter().enumerate() {
		let t = R::new(r.x + pad + i as i32 * (tile_w + gap), ty, tile_w, tile_h);
		let on = i == d.focus;
		s.hit(t, crate::ui::Hit::Choice(i));
		s.rrect(t, RADIUS, if on { ACCENT_SOFT } else { SURFACE3 });
		s.stroke(t, RADIUS, 2, if on { ACCENT } else { BORDER });
		let ink = if on { ACCENT_FG } else { MUTED };
		// The diagram: 120 x 90, cells 6 px apart.
		let dg = R::new(t.x + (tile_w - 120) / 2, t.y + 48, 120, 90);
		let cells: Vec<R> = match i {
			0 => vec![R::new(dg.x, dg.y, 57, 90), R::new(dg.x + 63, dg.y, 57, 90)],
			1 => vec![R::new(dg.x, dg.y, 120, 42), R::new(dg.x, dg.y + 48, 120, 42)],
			_ => vec![
				R::new(dg.x, dg.y, 57, 42),
				R::new(dg.x + 63, dg.y, 57, 42),
				R::new(dg.x, dg.y + 48, 57, 42),
				R::new(dg.x + 63, dg.y + 48, 57, 42),
			],
		};
		for c in cells {
			s.rrect(c, 8, ink.a(150));
		}
		let lw = s.measure(Face::Strong, T_SMALL, label).min(tile_w - 32);
		s.text_fit(t.x + (tile_w - lw) / 2, t.bottom() - 52, Face::Strong, T_SMALL, if on { TEXT } else { MUTED }, label, tile_w - 32);
		if on {
			out = Some(FocusTarget { r: t, rad: RADIUS, scope: 0x63 });
		}
	}
	out
}

/// The host menu: a title and a short list of actions.
fn draw_licenses(s: &mut Scene, v: &Licenses) -> Option<FocusTarget> {
	let l = s.lang;
	let list = licenses();
	let (w, pad) = (1320, 48);
	let list_h = LIC_VISIBLE as i32 * LIC_ROW_H;
	let h = pad + 44 + 40 + 36 + 44 + list_h + pad;
	let r = R::new((SW - w) / 2, (SH - h) / 2 - 20, w, h);
	panel(s, r);
	s.text_fit(r.x + pad, r.y + pad + 38, Face::Display, T_HEAD, TEXT, tr(l, "Open source licences"), w - 2 * pad);
	let body = trf(l, "Pulsar is built with these {} components. Thank you to their authors.", &[&list.len().to_string()]);
	s.text_fit(r.x + pad, r.y + pad + 84, Face::Body, T_SMALL, MUTED, &body, w - 2 * pad);
	// Columns: name, version, licence.
	let (cx_name, cx_ver, cx_lic) = (r.x + pad + 20, r.x + pad + 560, r.x + pad + 760);
	let head_y = r.y + pad + 44 + 40 + 36 + 26;
	s.text(cx_name, head_y, Face::Strong, 24, MUTED, tr(l, "Component"));
	s.text(cx_ver, head_y, Face::Strong, 24, MUTED, tr(l, "Version"));
	s.text(cx_lic, head_y, Face::Strong, 24, MUTED, tr(l, "Licence"));
	let y0 = r.y + pad + 44 + 40 + 36 + 44;
	let top = v.top.min(Licenses::max_top());
	for (i, (name, version, licence)) in list.iter().enumerate().skip(top).take(LIC_VISIBLE) {
		let row = R::new(r.x + pad, y0 + (i - top) as i32 * LIC_ROW_H, w - 2 * pad - 24, LIC_ROW_H - 6);
		if (i - top) % 2 == 0 {
			s.rrect(row, 12, SURFACE);
		}
		let by = base(row.y, row.h, 26);
		s.text_fit(cx_name, by, Face::Strong, 26, TEXT, name, cx_ver - cx_name - 24);
		s.text_fit(cx_ver, by, Face::Body, 26, MUTED, version, cx_lic - cx_ver - 24);
		s.text_fit(cx_lic, by, Face::Body, 26, TEXT, licence, row.right() - cx_lic - 16);
	}
	if list.len() > LIC_VISIBLE {
		let track = R::new(r.right() - pad - 8, y0, 6, list_h);
		s.rrect(track, 3, SURFACE2);
		let th = (track.h * LIC_VISIBLE as i32 / list.len() as i32).max(40);
		let ty = track.y + (track.h - th) * top as i32 / Licenses::max_top().max(1) as i32;
		s.rrect(R::new(track.x, ty, track.w, th), 3, BORDER_STRONG);
	}
	widgets::hint_bar(s, &[(Glyph::Dpad, tr(l, "Scroll")), (Glyph::Circle, tr(l, "Close"))]);
	None
}

fn draw_list(s: &mut Scene, d: &Dialog) -> Option<FocusTarget> {
	// (That one has to be read in full before an answer.)
	let long = matches!(d.kind, DialogKind::CopyQuestion { .. });
	let w = if long { 960 } else { 720 };
	let pad = 48;
	let row_h = 84;
	let n = d.buttons.len() as i32;
	let body = if long { s.fonts.wrap(Face::Body, T_BODY, &d.body, w - 2 * pad, 5) } else { Vec::new() };
	let more = body.len() as i32 * 42 - if long { 26 } else { 0 };
	let h = pad + 44 + 46 + more + 36 + n * row_h + (n - 1) * 10 + pad;
	let r = R::new((SW - w) / 2, (SH - h) / 2, w, h);
	panel(s, r);
	s.text_fit(
		r.x + pad,
		r.y + pad + 38,
		Face::Display,
		T_HEAD,
		TEXT,
		&d.title,
		w - 2 * pad,
	);
	for (i, line) in body.iter().enumerate() {
		s.text(r.x + pad, r.y + pad + 92 + i as i32 * 42, Face::Body, T_BODY, TEXT, line);
	}
	if !long {
		s.text_fit(r.x + pad, r.y + pad + 84, Face::Body, T_SMALL, MUTED, &d.body, w - 2 * pad);
	}
	let mut y = r.y + pad + 44 + 46 + more + 36;
	let mut out = None;
	for (i, (label, style)) in d.buttons.iter().enumerate() {
		let row = R::new(r.x + pad, y, w - 2 * pad, row_h);
		let focused = i == d.focus;
		s.hit(row, crate::ui::Hit::Choice(i));
		s.rrect(row, 18, if focused { SURFACE3 } else { SURFACE });
		let ink = if *style == Btn::Danger {
			DANGER_FG
		} else {
			TEXT
		};
		s.text_fit(
			row.x + 28,
			base(row.y, row.h, T_BODY),
			Face::Strong,
			T_BODY,
			ink,
			label,
			row.w - 56,
		);
		if focused {
			out = Some(FocusTarget {
				r: row,
				rad: 18,
				scope: 0x61,
			});
		}
		y += row_h + 10;
	}
	let l = s.lang;
	widgets::hint_bar(s, &[(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Back"))]);
	out
}

fn draw_picker(s: &mut Scene, p: &Picker, now: u64) -> Option<FocusTarget> {
	let w = 680;
	let pad = 40;
	let visible = p.options.len().min(PICK_VISIBLE) as i32;
	let list_h = visible * PICK_ROW_H;
	let h = pad + 52 + 28 + list_h + pad;
	let r = R::new((SW - w) / 2, (SH - h) / 2, w, h);
	panel(s, r);
	s.text_fit(
		r.x + pad,
		r.y + pad + 38,
		Face::Display,
		40,
		TEXT,
		&p.title,
		w - 2 * pad,
	);
	let list = R::new(r.x + pad, r.y + pad + 52 + 28, w - 2 * pad, list_h);
	let scroll = round_i(p.scroll.get(now));
	s.push_clip(list);
	for (i, opt) in p.options.iter().enumerate() {
		let row = R::new(
			list.x,
			list.y + i as i32 * PICK_ROW_H - scroll,
			list.w,
			PICK_ROW_H - 8,
		);
		if row.bottom() < list.y || row.y > list.bottom() {
			continue;
		}
		s.hit(row, crate::ui::Hit::Pick(i));
		let focused = i == p.sel;
		if focused {
			s.rrect(row, 16, SURFACE3);
		}
		let ink = if i == p.current { ACCENT_FG } else { TEXT };
		let face = if i == p.current {
			Face::Strong
		} else {
			Face::Body
		};
		s.text_fit(
			row.x + 24,
			base(row.y, row.h, T_BODY),
			face,
			T_BODY,
			ink,
			opt,
			row.w - 96,
		);
		if i == p.current {
			widgets::icon_check(
				s,
				(row.right() - 40) as f32,
				row.cy() as f32,
				26.0,
				3.5,
				ACCENT_FG,
			);
		}
	}
	s.pop_clip();
	// A scroll bar when the list is longer than the card.
	let max_scroll = (p.options.len() as i32 - visible) * PICK_ROW_H;
	if max_scroll > 0 {
		let track = R::new(r.right() - 24, list.y, 6, list_h - 8);
		s.rrect(track, 3, BORDER);
		let thumb_h = (track.h * visible / p.options.len() as i32).max(40);
		let ty = track.y + (track.h - thumb_h) * scroll.clamp(0, max_scroll) / max_scroll;
		s.rrect(R::new(track.x, ty, 6, thumb_h), 3, MUTED);
	}
	let l = s.lang;
	widgets::hint_bar(s, &[(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Back"))]);
	let target = round_i(p.scroll.get(u64::MAX));
	let fr = R::new(
		list.x,
		list.y + p.sel as i32 * PICK_ROW_H - target,
		list.w,
		PICK_ROW_H - 8,
	);
	Some(FocusTarget {
		r: fr,
		rad: 16,
		scope: 0x63,
	})
}
