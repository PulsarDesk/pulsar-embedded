//! The list of files and folders being copied between this console and other devices: how far each one is, why it
//! stopped, and what can be done about it. Opened from the stream menu and from the hosting card's tools.

use crate::gfx::{R, SH, SW};
use crate::i18n::{tr, trf};
use crate::modal::{panel, Dialog, DialogKind, Modal};
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::ui::{FocusTarget, Hit, Ui};
use crate::widgets::{self, Btn, Glyph};

const ROW_H: i32 = 118;
const VISIBLE: usize = 6;

/// The open list. The focus stays on its copy when others come and go.
#[derive(Default)]
pub(crate) struct CopyList {
	pub key: Option<u64>,
	/// Where that copy was, for when it is gone.
	pub sel: usize,
}

impl CopyList {
	fn at(&self, copies: &[FileCopy]) -> usize {
		// Opened just now: on what waits for an answer, if anything does.
		let asks = || copies.iter().position(asks_here).filter(|_| self.key.is_none() && self.sel == 0);
		copies.iter().position(|c| Some(c.key) == self.key).or_else(asks).unwrap_or(self.sel).min(copies.len().saturating_sub(1))
	}

	pub fn focus(&mut self, copies: &[FileCopy], i: usize) {
		self.sel = i;
		self.key = copies.get(i).map(|c| c.key);
	}
}

/// "734 KB", "12.5 MB", "98.3 GB".
pub(crate) fn size(bytes: u64) -> String {
	let b = bytes as f64;
	match bytes {
		0..=999_999 => format!("{} KB", bytes.div_ceil(1000)),
		1_000_000..=999_949_999 => format!("{:.1} MB", b / 1e6),
		_ => format!("{:.1} GB", b / 1e9),
	}
}

impl FileCopy {
	/// 0..1, once the sender has counted.
	pub(crate) fn progress(&self) -> Option<f32> {
		match self.bytes_total {
			_ if self.state == CopyState::Done => Some(1.0),
			Some(0) => Some(0.0),
			Some(total) => Some((self.bytes as f64 / total as f64).clamp(0.0, 1.0) as f32),
			None => None,
		}
	}

	pub(crate) fn percent(&self) -> Option<String> {
		// Never 100 before it is done.
		self.progress().map(|p| format!("{} %", if self.state == CopyState::Done { 100 } else { (p * 100.0).min(99.0) as u32 }))
	}
}

/// A device sends it to this console's host, which has nothing of it yet (no folder either): only that device can go on
/// with it.
fn not_begun(c: &FileCopy) -> bool {
	c.hosting && !c.outgoing && c.folder.is_empty() && matches!(c.state, CopyState::Paused(_))
}

/// Why a copy stands, for the person at this console.
fn reason(l: Language, c: &FileCopy, r: CopyReason) -> &'static str {
	let began = !c.folder.is_empty() && matches!(c.state, CopyState::Paused(_));
	tr(
		l,
		match (r, c.outgoing) {
			(CopyReason::Cancelled, _) => "Cancelled",
			(CopyReason::User, _) => "Paused",
			(CopyReason::Connection, _) if not_begun(c) => "Connection lost.",
			(CopyReason::Connection, _) => "Connection lost. It goes on when the devices are connected again.",
			(CopyReason::NoControl, _) if c.hosting => "Stopped: the device has no control of this PS5.",
			(CopyReason::NoControl, _) => "Stopped: the host has not given this PS5 control.",
			(CopyReason::NoSpace, false) => "Not enough free space on this PS5. Make room, then continue.",
			(CopyReason::NoSpace, true) => "Not enough free space on the other device.",
			(CopyReason::Disk, false) => "This PS5 could not save the files.",
			(CopyReason::Disk, true) => "The other device could not save the files.",
			(CopyReason::ReadOnly, false) => "Nothing can be saved in this folder of the PS5.",
			(CopyReason::ReadOnly, true) => "Nothing can be saved in that folder of the other device.",
			(CopyReason::NoFolder, false) if began => "The folder is gone. Put it back, then continue.",
			(CopyReason::NoFolder, false) => "This PS5 has no such folder.",
			(CopyReason::NoFolder, true) => "The folder is not there on the other device.",
			(CopyReason::NoDrive, false) if not_begun(c) => "The drive is not connected. Connect it, then continue on the other device.",
			(CopyReason::NoDrive, false) => "The drive is not connected. Connect it again, then continue.",
			(CopyReason::NoDrive, true) => "The drive is not connected to the other device. Connect it again, then continue.",
			(CopyReason::Refused, _) => "The files were not accepted.",
			(CopyReason::Busy, _) => "Too many copies at once. Try again later.",
			(CopyReason::Gone, _) => "The files are not there any more.",
			(CopyReason::Damaged, _) => "A part arrived damaged. Continue to copy it again.",
			(CopyReason::Lost, _) => "Parts were lost on the way. Send it again.",
			(CopyReason::PeerTooOld, _) => "The other device needs a newer Pulsar for this.",
			(CopyReason::RelayLimit, _) => "The relay\u{2019}s data limit for copies is used up. Connect again, then continue.",
			(CopyReason::SourceLost, false) => "The other device cannot reach the files any more.",
			(CopyReason::SourceLost, true) => "The files cannot be reached any more. Choose them again.",
			(CopyReason::Other, _) => "Something went wrong with the copy.",
		},
	)
}

/// Its question is for the user of this console.
fn asks_here(c: &FileCopy) -> bool {
	c.question.as_ref().is_some_and(|q| q.answer_here)
}

/// One line about how a copy is going.
pub(crate) fn status(l: Language, c: &FileCopy) -> String {
	let files = |n: u64| trf(l, "{} files", &[&n.to_string()]);
	let mut parts = Vec::new();
	match c.state {
		CopyState::Waiting => parts.push(
			tr(
				l,
				match &c.question {
					Some(q) if !q.answer_here => "The folder is already there. The other device is asked what to do.",
					Some(_) if c.outgoing => "The folder is already on the other device. Choose what to do.",
					Some(_) => "The folder is already on this PS5. Choose what to do.",
					None => "Waiting for its turn",
				},
			)
			.to_string(),
		),
		CopyState::Running => {
			parts.push(match c.bytes_total {
				Some(total) => trf(l, "{} of {}", &[&size(c.bytes), &size(total)]),
				None => size(c.bytes),
			});
			match c.files_total {
				Some(total) if total > 1 => parts.push(files(total)),
				None if c.files > 1 => parts.push(files(c.files)),
				_ => {}
			}
			if c.bytes_per_s > 0 {
				parts.push(format!("{}/s", size(c.bytes_per_s)));
			}
		}
		CopyState::Paused(r) | CopyState::Failed(r) => parts.push(reason(l, c, r).to_string()),
		CopyState::Done => {
			parts.push(tr(l, "Finished").to_string());
			parts.push(size(c.bytes));
			if c.files > 1 {
				parts.push(files(c.files));
			}
		}
	}
	if c.left_out > 0 {
		parts.push(trf(l, "Left out: {}", &[&c.left_out.to_string()]));
	}
	parts.join(" \u{00b7} ")
}

/// What to tell the user when a copy has just got into its state; `None`: nothing worth it. For the console's
/// notifications (the app is not on screen) and the note over a stream.
pub fn copy_notice(l: Language, c: &FileCopy) -> Option<String> {
	match c.state {
		CopyState::Waiting if asks_here(c) => Some(format!("{}: {}", c.name, status(l, c))),
		CopyState::Running if !c.outgoing => Some(trf(l, "Receiving {}", &[&c.name])),
		CopyState::Done if c.left_out > 0 => {
			Some(format!("{} \u{00b7} {}", c.name, status(l, c)))
		}
		CopyState::Done if !c.outgoing => Some(trf(l, "Received {}", &[&c.name])),
		CopyState::Done => Some(trf(l, "Sent {}", &[&c.name])),
		CopyState::Paused(CopyReason::User) | CopyState::Failed(CopyReason::Cancelled) => None,
		CopyState::Paused(r) | CopyState::Failed(r) => Some(format!("{}: {}", c.name, reason(l, c, r))),
		_ => None,
	}
}

/// The notification for files that came one by one.
pub fn received_notice(l: Language, files: usize, last: &str) -> String {
	match files {
		0 | 1 => trf(l, "Received {}", &[last]),
		n => trf(l, "Received {} files, last: {}", &[&n.to_string(), last]),
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
	Do(CopyAction),
	/// Asks first.
	Cancel,
}

fn choices(c: &FileCopy) -> Vec<(Choice, &'static str, Btn)> {
	let cancel = (Choice::Cancel, "Cancel the copy", Btn::Danger);
	match c.state {
		// (One for this user has a dialog of its own.)
		CopyState::Waiting if c.question.is_some() => vec![cancel],
		CopyState::Waiting | CopyState::Running if c.can_pause => vec![(Choice::Do(CopyAction::Pause), "Pause", Btn::Neutral), cancel],
		CopyState::Waiting | CopyState::Running => vec![cancel],
		// Without a connection it can only be given up.
		CopyState::Paused(_) if !c.can_pause || not_begun(c) => vec![cancel],
		CopyState::Paused(_) => vec![(Choice::Do(CopyAction::Resume), "Continue", Btn::Neutral), cancel],
		CopyState::Failed(_) | CopyState::Done => vec![(Choice::Do(CopyAction::Remove), "Remove from the list", Btn::Neutral)],
	}
}

impl Ui {
	pub(crate) fn open_copies(&mut self) {
		self.modal = Some(Modal::Copies(CopyList::default()));
	}

	/// The list again, on this copy.
	pub(crate) fn back_to_copies(&mut self, key: u64) {
		self.modal = Some(Modal::Copies(CopyList { key: Some(key), sel: 0 }));
	}

	pub(crate) fn copies_input(&mut self, ev: Ev) {
		let l = self.lang();
		let copies = self.app.copies.clone();
		let Some(Modal::Copies(list)) = self.modal.as_mut() else { return };
		let at = list.at(&copies);
		match ev {
			Ev::Nav(Dir::Up) => list.focus(&copies, at.saturating_sub(1)),
			Ev::Nav(Dir::Down) => list.focus(&copies, (at + 1).min(copies.len().saturating_sub(1))),
			Ev::Press(buttons::CROSS) => {
				if let Some(c) = copies.get(at).filter(|c| asks_here(c)) {
					self.modal = Some(Modal::Dialog(question(l, c)));
				} else if let Some(c) = copies.get(at) {
					let rows: Vec<(&str, Btn)> = choices(c).iter().map(|(_, label, b)| (tr(l, label), *b)).collect();
					let choices = choices(c).iter().map(|(c, ..)| *c).collect::<Vec<_>>();
					let actions = choices
						.iter()
						.map(|c| match c {
							Choice::Do(a) => Some(*a),
							Choice::Cancel => None,
						})
						.collect();
					let title = c.name.clone();
					self.modal = Some(Modal::Dialog(Dialog::new(DialogKind::Copy { key: c.key, actions }, &title, &peer(l, c), &rows)));
				}
			}
			Ev::Press(buttons::CIRCLE) => self.modal = None,
			_ => {}
		}
	}

	/// The row's menu: `None` in `actions` is the cancel, which asks first.
	pub(crate) fn copy_choice(&mut self, key: u64, action: Option<CopyAction>) {
		let l = self.lang();
		self.back_to_copies(key);
		match action {
			Some(what) => self.act(Action::Copy { key, what }),
			None => {
				let Some(c) = self.app.copies.iter().find(|c| c.key == key) else { return };
				self.modal = Some(Modal::Dialog(Dialog::new(
					DialogKind::CancelCopy { key },
					&trf(l, "Stop copying {}?", &[&c.name]),
					tr(l, "Files that are complete stay. The rest is not copied."),
					&[(tr(l, "Keep copying"), Btn::Neutral), (tr(l, "Cancel the copy"), Btn::Danger)],
				)));
			}
		}
	}

	/// Somebody has to say what happens to a folder that exists: on the home screen the question comes by itself, once.
	/// (Never over a stream or another screen: the buttons are in use there. The list has it as long as it waits.)
	pub(crate) fn ask_about_copies(&mut self) {
		let copies = self.app.copies.clone();
		let asks = |key: u64| copies.iter().any(|c| c.key == key && asks_here(c));
		self.flow.asked.retain(|key| asks(*key));
		// Answered or given up meanwhile.
		if let Some(Modal::Dialog(d)) = &self.modal {
			if matches!(d.kind, DialogKind::CopyQuestion { key } if !asks(key)) {
				self.modal = None;
				self.touched = true;
			}
		}
		if self.screen() != Screen::Home {
			return;
		}
		if let Some(c) = copies.iter().find(|c| asks_here(c) && !self.flow.asked.contains(&c.key)) {
			self.flow.asked.push(c.key);
			self.modal = Some(Modal::Dialog(question(self.lang(), c)));
			self.touched = true;
		}
	}

	/// The question's answer; its rows are those of [`question`].
	pub(crate) fn copy_answer(&mut self, key: u64, row: usize) {
		self.back_to_copies(key);
		if let Some(what) = [CopyAction::Update, CopyAction::NewCopy, CopyAction::Cancel].get(row) {
			self.act(Action::Copy { key, what: *what });
		}
	}

	/// Copies with the streamed host that just ended or stopped show a note over the stream, as its messages do.
	pub(crate) fn copies_changed(&mut self, old: &[FileCopy]) {
		if !matches!(self.app.client, ClientState::Streaming(_)) {
			return;
		}
		let l = self.lang();
		let asked = |c: &FileCopy| asks_here(c) && !old.iter().any(|o| o.key == c.key && asks_here(o));
		let stands = |c: &FileCopy| !c.hosting && matches!(c.state, CopyState::Done | CopyState::Failed(_) | CopyState::Paused(_));
		let news = self.app.copies.iter().filter(|c| asked(c) || stands(c) && old.iter().any(|o| o.key == c.key && o.state != c.state));
		if let Some(text) = news.filter_map(|c| copy_notice(l, c)).next_back() {
			self.stream.toast = Some((text, self.now + crate::stream::TOAST_MS));
			self.stream.toast_from_host = false;
			self.touched = true;
		}
	}
}

/// "The folder is there already": what updating does is said in full, as it cannot be undone. The focus is on the
/// answer that changes nothing that is there.
fn question(l: Language, c: &FileCopy) -> Dialog {
	let folders = c.question.as_ref().map(|q| &q.folders[..]).unwrap_or_default();
	let name = match folders {
		[] => c.name.clone(),
		[one] => one.clone(),
		[first, more @ ..] => format!("{first} (+{})", more.len()),
	};
	let body = if c.outgoing {
		"Updating replaces files on the other device that differ, also ones that are newer there (for example game saves). It deletes nothing."
	} else {
		"Updating replaces files on this PS5 that differ, also ones that are newer here (for example game saves). It deletes nothing."
	};
	let rows = [(tr(l, "Update the folder"), Btn::Neutral), (tr(l, "Make a new copy"), Btn::Neutral), (tr(l, "Cancel"), Btn::Neutral)];
	let mut d = Dialog::new(DialogKind::CopyQuestion { key: c.key }, &trf(l, "{} is already there", &[&name]), tr(l, body), &rows);
	d.focus = 1;
	d
}

fn peer(l: Language, c: &FileCopy) -> String {
	if !c.folder.is_empty() {
		return trf(l, "From {} to {}", &[&c.peer, &ending(&c.folder)]);
	}
	trf(l, if c.outgoing { "To {}" } else { "From {}" }, &[&c.peer])
}

/// The end of a long path says more than its start.
fn ending(path: &str) -> String {
	const MOST: usize = 28;
	let n = path.chars().count();
	if n <= MOST {
		return path.into();
	}
	let end: String = path.chars().skip(n - MOST).collect();
	// From a folder on, when there is one.
	format!("\u{2026}{}", end.find('/').map_or(&end[..], |i| &end[i..]))
}

pub(crate) fn draw_copies(s: &mut Scene, list: &CopyList, app: &AppState) -> Option<FocusTarget> {
	let l = s.lang;
	let copies = &app.copies;
	let (w, pad) = (1320, 48);
	let shown = copies.len().clamp(1, VISIBLE);
	let list_h = shown as i32 * ROW_H;
	let h = pad + 44 + 46 + 30 + list_h + pad;
	let r = R::new((SW - w) / 2, (SH - h) / 2 - 20, w, h);
	panel(s, r);
	s.text_fit(r.x + pad, r.y + pad + 38, Face::Display, T_HEAD, TEXT, tr(l, "Files"), w - 2 * pad);
	let body = trf(l, "Without a chosen folder, files are saved in {}.", &[&app.received_dir]);
	s.text_fit(r.x + pad, r.y + pad + 84, Face::Body, T_SMALL, MUTED, &body, w - 2 * pad);
	let y0 = r.y + pad + 44 + 46 + 30;
	if copies.is_empty() {
		s.text(r.x + pad, base(y0, ROW_H, T_BODY), Face::Body, T_BODY, TEXT, tr(l, "Nothing is being copied."));
		widgets::hint_bar(s, &[(Glyph::Circle, tr(l, "Close"))]);
		return None;
	}
	let sel = list.at(copies);
	let top = (sel + 1).saturating_sub(VISIBLE);
	let mut out = None;
	for (i, c) in copies.iter().enumerate().skip(top).take(VISIBLE) {
		let row = R::new(r.x + pad, y0 + (i - top) as i32 * ROW_H, w - 2 * pad - 24, ROW_H - 10);
		s.hit(row, Hit::Pick(i));
		s.rrect(row, 18, if i == sel { SURFACE3 } else { SURFACE });
		let (x, tw) = (row.x + 28, row.w - 56);
		// The name and, at the right, whose it is.
		let who = s.fonts.fit(Face::Body, T_SMALL, &peer(l, c), if c.folder.is_empty() { tw / 3 } else { tw * 3 / 5 });
		let ww = s.measure(Face::Body, T_SMALL, &who);
		s.text(row.right() - 28 - ww, row.y + 42, Face::Body, T_SMALL, MUTED, &who);
		s.text_fit(x, row.y + 42, Face::Strong, T_BODY, TEXT, &c.name, tw - ww - 32);
		let ink = match c.state {
			CopyState::Failed(CopyReason::Cancelled) => MUTED,
			CopyState::Failed(_) => DANGER_FG,
			CopyState::Paused(CopyReason::User) => MUTED,
			CopyState::Paused(_) => WARN_FG,
			_ if asks_here(c) => WARN_FG,
			_ => MUTED,
		};
		let active = !matches!(c.state, CopyState::Done | CopyState::Failed(_));
		let pct = c.percent().filter(|_| active).unwrap_or_default();
		let pw = s.measure(Face::Strong, T_SMALL, &pct);
		s.text(row.right() - 28 - pw, row.y + 78, Face::Strong, T_SMALL, TEXT, &pct);
		s.text_fit(x, row.y + 78, Face::Body, T_SMALL, ink, &status(l, c), tw - pw - 32);
		if active {
			let track = R::new(x, row.bottom() - 18, tw, 6);
			s.rrect(track, 3, BORDER_STRONG);
			let done = (tw as f32 * c.progress().unwrap_or(0.0)) as i32;
			if done >= 6 {
				s.rrect(R::new(track.x, track.y, done, track.h), 3, ACCENT);
			}
		}
		if i == sel {
			out = Some(FocusTarget { r: row, rad: 18, scope: 0x64 });
		}
	}
	if copies.len() > VISIBLE {
		let track = R::new(r.right() - pad - 8, y0, 6, list_h - 10);
		s.rrect(track, 3, SURFACE2);
		let th = (track.h * VISIBLE as i32 / copies.len() as i32).max(40);
		let ty = track.y + (track.h - th) * top as i32 / (copies.len() - VISIBLE) as i32;
		s.rrect(R::new(track.x, ty, track.w, th), 3, BORDER_STRONG);
	}
	widgets::hint_bar(s, &[(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Close"))]);
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn sizes_and_progress_read_well() {
		assert_eq!(size(0), "0 KB");
		assert_eq!(size(1), "1 KB");
		assert_eq!(size(12_540_000), "12.5 MB");
		assert_eq!(size(98_300_000_000), "98.3 GB");
		let mut c = FileCopy { bytes: 999, bytes_total: Some(1000), state: CopyState::Running, ..Default::default() };
		assert_eq!(c.percent().as_deref(), Some("99 %"));
		c.bytes = 1000;
		assert_eq!(c.percent().as_deref(), Some("99 %"), "checked, not done yet");
		c.state = CopyState::Done;
		assert_eq!(c.percent().as_deref(), Some("100 %"));
		(c.state, c.bytes_total) = (CopyState::Running, None);
		assert_eq!(c.percent(), None, "the sender still counts");
	}

	#[test]
	fn a_long_folder_keeps_its_end() {
		assert_eq!(ending("/data/homebrew"), "/data/homebrew");
		let long = ending("/mnt/usb0/a folder with a long name/another folder/homebrew");
		assert_eq!(long, "\u{2026}/another folder/homebrew");
		assert!(ending(&"\u{448}".repeat(200)).chars().count() <= 29);
		let c = FileCopy { peer: "Laptop".into(), folder: "/mnt/usb0".into(), ..Default::default() };
		assert_eq!(peer(Language::English, &c), "From Laptop to /mnt/usb0");
	}

	#[test]
	fn what_the_user_did_is_no_news() {
		let c = |state| FileCopy { name: "Game".into(), state, ..Default::default() };
		assert_eq!(copy_notice(Language::English, &c(CopyState::Paused(CopyReason::User))), None);
		assert_eq!(copy_notice(Language::English, &c(CopyState::Failed(CopyReason::Cancelled))), None);
		assert_eq!(copy_notice(Language::English, &c(CopyState::Done)).as_deref(), Some("Received Game"));
		assert!(copy_notice(Language::English, &c(CopyState::Paused(CopyReason::NoSpace))).is_some_and(|t| t.contains("Make room")));
	}
}
