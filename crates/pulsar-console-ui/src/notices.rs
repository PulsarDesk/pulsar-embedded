//! Layers the app raises on its own: an update (offered, then downloaded, checked, installed and the app
//! started again, with its progress), a relay that asks for a password, and many wrong two-factor codes.
//!
//! The app owns the states ([`AppState::update`], [`AppState::relay_ask`], [`AppState::wrong_codes`]); the UI only shows them and reports
//! the user's choice. "Later" is remembered here for the version (or the relay) it was given for.

use crate::gfx::{R, SH, SW};
use crate::keyboard::{KbPurpose, Keyboard};
use crate::i18n::{tr, trf};
use crate::modal::Modal;
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::ui::{FocusTarget, Ui};
use crate::widgets::{self, Btn, Glyph};

const W: i32 = 1100;
const PAD: i32 = 56;

/// Which notice is up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
	Update,
	Relay,
	/// Somebody sends wrong two-factor codes. Stays until it is closed.
	WrongCodes,
	/// The relay's round trips (opened from the home screen's header).
	RelayDetails,
}

impl UpdateState {
	pub(crate) fn version(&self) -> Option<&str> {
		match self {
			UpdateState::None => None,
			UpdateState::Available { version, .. }
			| UpdateState::Downloading { version, .. }
			| UpdateState::Verifying { version }
			| UpdateState::Installing { version }
			| UpdateState::Restarting { version }
			| UpdateState::Failed { version, .. } => Some(version),
		}
	}

	/// Under way: the sheet stays up and only a download can be stopped.
	pub(crate) fn busy(&self) -> bool {
		matches!(
			self,
			UpdateState::Downloading { .. }
				| UpdateState::Verifying { .. }
				| UpdateState::Installing { .. }
				| UpdateState::Restarting { .. }
		)
	}
}

/// What the notice about wrong two-factor codes says first (the host's notification says it too).
pub fn wrong_codes_title(l: Language) -> &'static str {
	tr(l, "Someone is guessing two-factor codes")
}

/// The step under way: 0 download, 1 check, 2 install, 3 start again.
fn update_step(u: &UpdateState) -> Option<usize> {
	match u {
		UpdateState::Downloading { .. } => Some(0),
		UpdateState::Verifying { .. } => Some(1),
		UpdateState::Installing { .. } => Some(2),
		UpdateState::Restarting { .. } => Some(3),
		_ => None,
	}
}

/// "12 s", "3 min 05 s".
fn left_text(l: Language, secs: u64) -> String {
	if secs < 60 {
		trf(l, "{} s", &[&secs.to_string()])
	} else {
		trf(l, "{} min {} s", &[&(secs / 60).to_string(), &format!("{:02}", secs % 60)])
	}
}

fn mb(bytes: u64) -> String {
	let tenths = (bytes + 52_429) / 104_858;
	format!("{}.{} MB", tenths / 10, tenths % 10)
}

impl Ui {
	/// The notice in front, if any (an update under way first, then wrong two-factor codes, an offer, the relay).
	pub(crate) fn notice(&self) -> Option<Notice> {
		if self.flow.relay_details {
			return Some(Notice::RelayDetails);
		}
		let u = &self.app.update;
		if u.busy() || matches!(u, UpdateState::Failed { .. }) {
			return Some(Notice::Update);
		}
		if self.app.wrong_codes > 0 {
			return Some(Notice::WrongCodes);
		}
		if let UpdateState::Available { version, .. } = u {
			if self.flow.update_later.as_deref() != Some(version.as_str()) {
				return Some(Notice::Update);
			}
		}
		if let Some(ask) = &self.app.relay_ask {
			if self.flow.relay_later.as_deref() != Some(ask.relay.as_str()) {
				return Some(Notice::Relay);
			}
		}
		None
	}

	/// The whole update's progress, 0..1: the download fills 0-70 %, the check 70-80 %, installing 80-95 %
	/// and starting again 95-100 %. A step without a figure of its own creeps through its part while it lasts
	/// (fast at first, slower later, never past 90 % of it), so the bar keeps moving but never claims the end.
	pub(crate) fn update_share(&self) -> f32 {
		const PARTS: [(f32, f32); 4] = [(0.0, 0.70), (0.70, 0.80), (0.80, 0.95), (0.95, 1.0)];
		let Some(step) = update_step(&self.app.update) else { return 0.0 };
		let (lo, hi) = PARTS[step];
		let within = match &self.app.update {
			UpdateState::Downloading { done, total, .. } if *total > 0 => (*done as f32 / *total as f32).clamp(0.0, 1.0),
			_ => {
				// `update_tick` keeps when this step began; about 57 % of the part after 2 s.
				let (kept, since) = self.flow.update_step;
				let t = if kept as usize == step { self.now.saturating_sub(since) as f32 / 1000.0 } else { 0.0 };
				0.9 * (1.0 - (-t / 2.0).exp())
			}
		};
		lo + (hi - lo) * within
	}

	/// The update bar's share (for tests and logs).
	pub fn update_progress(&self) -> f32 {
		self.update_share()
	}

	/// Keeps when the current step began (for the bar's creep); called once per input.
	pub(crate) fn update_tick(&mut self) {
		let step = update_step(&self.app.update).map(|s| s as u8).unwrap_or(u8::MAX);
		if self.flow.update_step.0 != step {
			self.flow.update_step = (step, self.now);
			self.flow.update_rate = (self.now, 0, 0.0);
		}
		// The speed: bytes since the last sample over at least half a second, smoothed.
		if let UpdateState::Downloading { done, .. } = &self.app.update {
			let (at, bytes, rate) = self.flow.update_rate;
			let dt = self.now.saturating_sub(at);
			if *done < bytes {
				self.flow.update_rate = (self.now, *done, 0.0);
			} else if dt >= 500 {
				let now_rate = (*done - bytes) as f32 * 1000.0 / dt as f32;
				let rate = if rate <= 0.0 { now_rate } else { rate * 0.7 + now_rate * 0.3 };
				self.flow.update_rate = (self.now, *done, rate);
			}
		}
	}

	/// The download's speed in bytes/s, once known.
	pub fn update_speed(&self) -> Option<f32> {
		let rate = self.flow.update_rate.2;
		(matches!(self.app.update, UpdateState::Downloading { .. }) && rate > 0.0).then_some(rate)
	}

	/// About › Version: the update offer again after "Later".
	pub(crate) fn show_update(&mut self) {
		self.flow.update_later = None;
		self.flow.notice_on_later = false;
	}

	pub(crate) fn notice_input(&mut self, ev: Ev) {
		let Some(which) = self.notice() else { return };
		if which == Notice::RelayDetails {
			if matches!(ev, Ev::Press(buttons::CROSS) | Ev::Press(buttons::CIRCLE)) {
				self.flow.relay_details = false;
			}
			return;
		}
		match ev {
			Ev::Nav(Dir::Left) => self.flow.notice_on_later = true,
			Ev::Nav(Dir::Right) => self.flow.notice_on_later = false,
			_ => {}
		}
		let cross = ev == Ev::Press(buttons::CROSS);
		let circle = ev == Ev::Press(buttons::CIRCLE);
		if !cross && !circle {
			return;
		}
		let yes = cross && !self.flow.notice_on_later;
		match which {
			Notice::Update => match &self.app.update {
				UpdateState::Available { version, .. } => {
					if yes {
						self.act(Action::UpdateStart);
					} else {
						self.flow.update_later = Some(version.clone());
					}
				}
				// Under way: only a download can be stopped; checking, installing and starting again run to the end.
				UpdateState::Downloading { .. } if circle || cross => {
					self.act(Action::UpdateCancel)
				}
				UpdateState::Failed { version, .. } => {
					if yes {
						self.act(Action::UpdateStart);
					} else {
						self.flow.update_later = Some(version.clone());
						self.act(Action::UpdateCancel);
					}
				}
				_ => {}
			},
			Notice::RelayDetails => {}
			Notice::WrongCodes => self.act(Action::WrongCodesSeen),
			Notice::Relay => {
				let relay = self.app.relay_ask.as_ref().map(|a| a.relay.clone()).unwrap_or_default();
				self.flow.relay_later = Some(relay.clone());
				if yes {
					let l = self.lang();
					self.modal = Some(Modal::Keyboard(Keyboard::new(
						KbPurpose::RelayPassword,
						tr(l, "Relay password"),
						&trf(l, "The password of {}.", &[&relay]),
						"",
						true,
					)));
				}
			}
		}
		self.flow.notice_on_later = false;
	}

	pub(crate) fn draw_notice(&self, s: &mut Scene, which: Notice) -> Option<FocusTarget> {
		match which {
			Notice::Relay => {
				let ask = self.app.relay_ask.as_ref()?;
				let l = s.lang;
				let body = if ask.wrong {
					trf(l, "{} did not take the password or the code. Sign in again to use it.", &[&ask.relay])
				} else if ask.code {
					trf(l, "{} asks for a password and a two-factor code before this PS5 can use it.", &[&ask.relay])
				} else {
					trf(l, "{} asks for a password before this PS5 can use it.", &[&ask.relay])
				};
				let buttons = vec![
					(tr(l, "Later").to_string(), Btn::Neutral),
					(tr(l, "Sign in").to_string(), Btn::Primary),
				];
				let f = crate::modal::draw_question(s, tr(l, "Sign in to the relay"), &body, &buttons, (!self.flow.notice_on_later) as usize, 0x66);
				widgets::hint_bar(s, &[(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Later"))]);
				f
			}
			Notice::WrongCodes => {
				let l = s.lang;
				let body = trf(
					l,
					"{} wrong codes within a day. Nobody got in with them, and Pulsar limits how many can be tried.",
					&[&self.app.wrong_codes.to_string()],
				);
				let buttons = vec![(tr(l, "Close").to_string(), Btn::Neutral)];
				let f = crate::modal::draw_question(s, wrong_codes_title(l), &body, &buttons, 0, 0x6a);
				widgets::hint_bar(s, &[(Glyph::Circle, tr(l, "Close"))]);
				f
			}
			Notice::Update => self.draw_update(s),
			Notice::RelayDetails => self.draw_relay_details(s),
		}
	}

	fn draw_relay_details(&self, s: &mut Scene) -> Option<FocusTarget> {
		let l = s.lang;
		let h = 680;
		let r = R::new((SW - W) / 2, (SH - h) / 2, W, h);
		crate::modal::panel(s, r);
		let x = r.x + PAD;
		let w = r.w - 2 * PAD;
		s.text(x, r.y + PAD + 30, Face::Display, T_HEAD, TEXT, tr(l, "Relay"));
		s.text_fit(x, r.y + PAD + 72, Face::Body, T_BODY, MUTED, &self.settings.relay, w);
		let (ink, now) = match self.app.relay_health {
			RelayHealth::Online(ms) => (OK_FG, format!("{} \u{00b7} {ms} ms", tr(l, "Online"))),
			RelayHealth::Offline => (DANGER_FG, tr(l, "Offline").to_string()),
			RelayHealth::Checking => (FAINT, tr(l, "Checking\u{2026}").to_string()),
		};
		let nw = s.text_r(r.right() - PAD, r.y + PAD + 30, Face::Strong, T_BODY, TEXT, &now);
		s.circle((r.right() - PAD - nw - 18) as f32, (r.y + PAD + 21) as f32, 7.0, ink);

		// Figures over what is kept.
		let hist = &self.app.relay_history;
		let ok: Vec<u32> = hist.iter().filter_map(|p| p.ms).collect();
		let lost = hist.len() - ok.len();
		let avg = if ok.is_empty() { 0 } else { ok.iter().sum::<u32>() / ok.len() as u32 };
		let figures = [
			(tr(l, "Average"), if ok.is_empty() { String::from("\u{2014}") } else { format!("{avg} ms") }),
			(tr(l, "Best"), ok.iter().min().map(|v| format!("{v} ms")).unwrap_or_else(|| String::from("\u{2014}"))),
			(tr(l, "Worst"), ok.iter().max().map(|v| format!("{v} ms")).unwrap_or_else(|| String::from("\u{2014}"))),
			(tr(l, "No answer"), format!("{lost} / {}", hist.len())),
		];
		let col = w / figures.len() as i32;
		for (i, (label, value)) in figures.iter().enumerate() {
			let fx = x + i as i32 * col;
			s.text(fx, r.y + PAD + 140, Face::Body, T_SMALL, MUTED, label);
			s.text(fx, r.y + PAD + 186, Face::Display, T_HEAD, TEXT, value);
		}

		// The graph: one bar per check, oldest at the left; a check without an answer is a red stub.
		let g = R::new(x, r.y + PAD + 236, w, 250);
		s.rrect(g, 12, SURFACE);
		let top = ok.iter().copied().max().unwrap_or(0).max(50) as f32 * 1.15;
		let slots = 30usize;
		let bw = (g.w - 32) / slots as i32;
		let shown = &hist[hist.len().saturating_sub(slots)..];
		let x0 = g.right() - 16 - bw * shown.len() as i32;
		for (i, p) in shown.iter().enumerate() {
			let bx = x0 + i as i32 * bw;
			match p.ms {
				Some(ms) => {
					let bh = ((ms as f32 / top) * (g.h - 40) as f32).max(4.0) as i32;
					s.rrect(R::new(bx + 3, g.bottom() - 16 - bh, bw - 6, bh), 4, ACCENT);
				}
				None => s.rrect(R::new(bx + 3, g.bottom() - 26, bw - 6, 10), 4, DANGER),
			}
		}
		s.text(g.x + 16, g.y + 34, Face::Body, T_SMALL, FAINT, &format!("{:.0} ms", top));
		if let (Some(first), Some(last)) = (shown.first(), shown.last()) {
			let span = last.at_unix.saturating_sub(first.at_unix);
			let ago = if span >= 60 { trf(l, "{} min ago", &[&(span / 60).to_string()]) } else { trf(l, "{} s ago", &[&span.to_string()]) };
			s.text(g.x + 16, g.bottom() + 40, Face::Body, T_SMALL, FAINT, &ago);
			s.text_r(g.right() - 16, g.bottom() + 40, Face::Body, T_SMALL, FAINT, tr(l, "now"));
		} else {
			s.text_c(g.cx(), g.cy(), Face::Body, T_BODY, FAINT, tr(l, "Checking\u{2026}"));
		}
		let note = tr(l, "Checked every 20 seconds: the time for one small message to the relay and back.");
		s.text_fit(x, r.bottom() - PAD + 8, Face::Body, T_SMALL, MUTED, note, w);
		widgets::hint_bar(s, &[(Glyph::Circle, tr(l, "Close"))]);
		None
	}

	fn draw_update(&self, s: &mut Scene) -> Option<FocusTarget> {
		let l = s.lang;
		let u = &self.app.update;
		let version = u.version()?.to_string();
		let h = 640;
		let r = R::new((SW - W) / 2, (SH - h) / 2, W, h);
		crate::modal::panel(s, r);
		widgets::mark(s, (r.x + PAD + 30) as f32, (r.y + PAD + 30) as f32, 60.0, MARK);
		let tx = r.x + PAD + 84;
		s.text(tx, r.y + PAD + 26, Face::Display, T_HEAD, TEXT, &format!("Pulsar {version}"));
		let sub = match u {
			UpdateState::Available { .. } => tr(l, "An update is available."),
			UpdateState::Failed { .. } => tr(l, "The update did not go through."),
			UpdateState::Restarting { .. } => tr(l, "Starting the new version\u{2026}"),
			_ => tr(l, "Updating\u{2026}"),
		};
		s.text(tx, r.y + PAD + 66, Face::Body, T_BODY, MUTED, sub);
		let x = r.x + PAD;
		let w = r.w - 2 * PAD;
		let mut y = r.y + PAD + 150;

		match u {
			UpdateState::Available { notes, size_bytes, .. } => {
				s.text(x, y, Face::Strong, T_BODY, TEXT, tr(l, "What is new"));
				y += 48;
				for note in notes.iter().take(5) {
					for (i, line) in s.fonts.wrap(Face::Body, T_BODY, note, w - 40, 2).into_iter().enumerate() {
						if i == 0 {
							s.circle((x + 8) as f32, (y - 10) as f32, 5.0, ACCENT_FG);
						}
						s.text(x + 32, y, Face::Body, T_BODY, MUTED, &line);
						y += 40;
					}
				}
				let mut line = String::new();
				if *size_bytes > 0 {
					line = trf(l, "Download: {}", &[&mb(*size_bytes)]);
					line.push_str(" \u{00b7} ");
				}
				line.push_str(tr(l, "A stream or a connected device is cut off while it installs."));
				s.text_fit(x, r.bottom() - PAD - 112, Face::Body, T_SMALL, FAINT, &line, w);
			}
			UpdateState::Failed { reason, .. } => {
				s.text_wrap(x, y, Face::Body, T_BODY, DANGER_FG, reason, w, 42, 3, false);
			}
			_ => {
				// The steps, the one under way highlighted, the finished ones ticked.
				let step = match u {
					UpdateState::Downloading { .. } => 0,
					UpdateState::Verifying { .. } => 1,
					UpdateState::Installing { .. } => 2,
					_ => 3,
				};
				let names = ["Download", "Check", "Install", "Start again"];
				for (i, name) in names.iter().enumerate() {
					let cy = y - 10;
					let (ink, fill) = if i < step {
						(OK_FG, OK_SOFT)
					} else if i == step {
						(ACCENT_FG, ACCENT_SOFT)
					} else {
						(FAINT, SURFACE3)
					};
					s.circle((x + 14) as f32, cy as f32, 14.0, fill);
					if i < step {
						widgets::icon_check(s, (x + 14) as f32, cy as f32, 20.0, 3.0, ink);
					} else {
						s.circle((x + 14) as f32, cy as f32, 5.0, ink);
					}
					s.text(x + 48, y, Face::Strong, T_BODY, if i <= step { TEXT } else { FAINT }, tr(l, name));
					y += 52;
				}
				// One bar for the whole update (see `update_share`).
				let share = self.update_share();
				// While downloading: how much is in, the speed and the time left.
				let (label, detail) = match u {
					UpdateState::Downloading { done, total, .. } if *total > 0 => {
						let detail = match self.update_speed() {
							Some(rate) => {
								let left = ((total.saturating_sub(*done)) as f32 / rate).ceil() as u64;
								format!(
									" \u{00b7} {}/s \u{00b7} {}",
									mb(rate as u64),
									trf(l, "{} left", &[&left_text(l, left)])
								)
							}
							None => String::new(),
						};
						(format!("{} / {}", mb(*done), mb(*total)), detail)
					}
					_ => (String::new(), String::new()),
				};
				let bar = R::new(x, r.bottom() - PAD - 196, w, 16);
				s.rrect(bar, 8, SURFACE3);
				s.rrect(R::new(bar.x, bar.y, ((bar.w as f32) * share).round() as i32, bar.h), 8, ACCENT);
				s.text(x, bar.y + 50, Face::Body, T_SMALL, MUTED, &format!("{:.0} %{detail}", share * 100.0));
				if !label.is_empty() {
					s.text_r(bar.right(), bar.y + 50, Face::Body, T_SMALL, MUTED, &label);
				}
			}
		}

		// Buttons.
		let (labels, hints): (Vec<(String, Btn)>, Vec<(Glyph, &str)>) = match u {
			UpdateState::Available { .. } => (
				vec![(tr(l, "Later").to_string(), Btn::Neutral), (tr(l, "Update now").to_string(), Btn::Primary)],
				vec![(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Later"))],
			),
			UpdateState::Failed { .. } => (
				vec![(tr(l, "Close").to_string(), Btn::Neutral), (tr(l, "Try again").to_string(), Btn::Primary)],
				vec![(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Close"))],
			),
			UpdateState::Downloading { .. } => (
				vec![(tr(l, "Stop").to_string(), Btn::Neutral)],
				vec![(Glyph::Circle, tr(l, "Stop"))],
			),
			_ => (Vec::new(), Vec::new()),
		};
		let mut out = None;
		let mut bx = r.right() - PAD;
		let by = r.bottom() - PAD - 84;
		let focus = if labels.len() == 1 { 0 } else { (!self.flow.notice_on_later) as usize };
		for (i, (label, style)) in labels.iter().enumerate().rev() {
			let bw = (s.measure(Face::Strong, T_BODY, label) + 96).max(240);
			bx -= bw;
			let b = R::new(bx, by, bw, 84);
			widgets::button(s, b, label, *style, i == focus, true);
			// The mouse: pointing at a button focuses it, a click presses it.
			s.hit(b, crate::ui::Hit::Choice(i));
			if i == focus {
				out = Some(FocusTarget { r: b, rad: 18, scope: 0x68 });
			}
			bx -= 24;
		}
		if !hints.is_empty() {
			widgets::hint_bar(s, &hints);
		}
		out
	}
}
