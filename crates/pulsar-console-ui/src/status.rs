//! One calm full-screen state: connecting, waiting for approval, failed, session ended.

use crate::gfx::{R, SW};
use crate::i18n::{tr, trf};
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::ui::{FocusTarget, Status, Ui};
use crate::widgets::{self, Btn, Glyph};

const BTN_W: i32 = 320;
const BTN_H: i32 = 84;
const BTN_GAP: i32 = 28;
const BTN_Y: i32 = 764;

impl Ui {
	/// A failed or ended attempt can be repeated when the UI knows what it was.
	fn can_retry(&self) -> bool {
		self.flow.target.is_some()
	}

	pub(crate) fn status_input(&mut self, st: &Status, ev: Ev) {
		match st {
			Status::Connecting | Status::Checking | Status::Waiting => {
				if ev == Ev::Press(buttons::CIRCLE) {
					self.cancel_connect();
				}
			}
			Status::Failed(_) | Status::Ended(_) => {
				let n = if self.can_retry() { 2 } else { 1 };
				match ev {
					Ev::Nav(Dir::Left) => {
						self.flow.status_focus = self.flow.status_focus.saturating_sub(1)
					}
					Ev::Nav(Dir::Right) => {
						self.flow.status_focus = (self.flow.status_focus + 1).min(n - 1)
					}
					Ev::Press(buttons::CROSS) => {
						if n == 2 && self.flow.status_focus == 0 {
							if let Some(t) = self.flow.target.clone() {
								self.connect(&t.id, t.save);
							}
						} else {
							self.flow.acked = true;
						}
					}
					Ev::Press(buttons::CIRCLE) => self.flow.acked = true,
					_ => {}
				}
			}
		}
	}

	/// The attempt's milestones as rows (as the desktop app shows them): done, under way, still to come.
	fn draw_connect_steps(&self, s: &mut Scene, waiting: bool) {
		let l = s.lang;
		let st = self.app.connect_steps;
		let mut rows: Vec<(String, u8)> = Vec::new(); // 2 done, 1 under way, 0 to come
		rows.push(match st.reached {
			Some(true) => (tr(l, "Connected via relay").to_string(), 2),
			Some(false) => (tr(l, "P2P established").to_string(), 2),
			None => (tr(l, "Connecting\u{2026}").to_string(), 1),
		});
		rows.push(if st.authorized {
			(tr(l, "Authorization complete").to_string(), 2)
		} else if waiting {
			(tr(l, "Waiting for approval\u{2026}").to_string(), 1)
		} else {
			(tr(l, "Authorization").to_string(), if st.reached.is_some() { 1 } else { 0 })
		});
		if let Some((kbps, at_least)) = st.probe {
			let mbit = if kbps < 10_000 { format!("{:.1}", kbps as f32 / 1000.0) } else { format!("{}", kbps / 1000) };
			let key = if at_least { "Link measured \u{00b7} {}+ Mbit/s" } else { "Link measured \u{00b7} {} Mbit/s" };
			rows.push((trf(l, key, &[&mbit]), 2));
		}
		rows.push((tr(l, "Preparing the stream\u{2026}").to_string(), if st.authorized { 1 } else { 0 }));
		let px = 32;
		let w = rows.iter().map(|(t, _)| s.measure(Face::Strong, px, t)).max().unwrap_or(0) + 56;
		let x = SW / 2 - w / 2;
		let mut y = 640;
		for (text, state) in &rows {
			let cy = y as f32 - 11.0;
			match state {
				2 => {
					s.circle(x as f32 + 14.0, cy, 16.0, OK_SOFT);
					widgets::icon_check(s, x as f32 + 14.0, cy, 16.0, 3.5, OK_FG);
				}
				1 => widgets::spinner(s, x as f32 + 14.0, cy, 13.0, 4.0, self.now, ACCENT_FG),
				_ => s.ring(x as f32 + 14.0, cy, 13.0, 3.0, FAINT),
			}
			let colour = match state {
				0 => FAINT,
				2 => MUTED,
				_ => TEXT,
			};
			s.text(x + 56, y, Face::Strong, px, colour, text);
			y += 54;
		}
		if waiting {
			s.text_c(
				SW / 2,
				y + 12,
				Face::Body,
				T_SMALL,
				MUTED,
				tr(l, "Someone at the other device has to allow this connection."),
			);
		}
	}

	pub(crate) fn draw_status(
		&self,
		s: &mut Scene,
		st: &Status,
		anim: &mut bool,
	) -> Option<FocusTarget> {
		let l = s.lang;
		let cx = SW / 2;
		let (name, id) = self.flow_names();
		crate::ui::brand_left(s);
		match st {
			Status::Connecting | Status::Checking | Status::Waiting => {
				widgets::spinner(s, cx as f32, 372.0, 46.0, 9.0, self.now, ACCENT_FG);
				*anim = true;
				s.text_c_fit(cx, 524, Face::Display, T_TITLE, TEXT, &name, 1400);
				if !id.is_empty() {
					s.text_c(cx, 578, Face::Body, 34, MUTED, &id);
				}
				if *st == Status::Checking {
					s.text_c(cx, 672, Face::Strong, T_BODY, TEXT, tr(l, "Checking\u{2026}"));
				} else {
					self.draw_connect_steps(s, *st == Status::Waiting);
				}
				widgets::hint_bar(s, &[(Glyph::Circle, tr(l, "Cancel"))]);
				None
			}
			Status::Failed(reason) | Status::Ended(reason) => {
				let failed = matches!(st, Status::Failed(_));
				if failed {
					widgets::icon_alert(s, cx as f32, 322.0, DANGER_FG, DANGER_SOFT);
				} else {
					widgets::icon_done(s, cx as f32, 322.0, ACCENT_FG, ACCENT_SOFT);
				}
				let title = tr(
					l,
					if failed {
						"Couldn\u{2019}t connect"
					} else {
						"Session ended"
					},
				);
				s.text_c(cx, 468, Face::Display, T_TITLE, TEXT, title);
				let who = if id.is_empty() {
					name
				} else {
					format!("{name} \u{00b7} {id}")
				};
				s.text_c_fit(cx, 522, Face::Body, T_BODY, MUTED, &who, 1400);
				// How long it streamed.
				let mut reason_y = 606;
				if let (false, Some(ms)) = (failed, self.last_session_ms) {
					let line = trf(l, "Session length: {}", &[&crate::ui::duration_label(l, ms)]);
					s.text_c(cx, 572, Face::Strong, T_BODY, TEXT, &line);
					reason_y = 640;
				}
				let reason = if reason.trim().is_empty() {
					tr(
						l,
						if failed {
							"The other device did not answer."
						} else {
							"The connection was closed."
						},
					)
				} else {
					reason.as_str()
				};
				s.text_wrap(cx, reason_y, Face::Body, 32, MUTED, reason, 1200, 46, 2, true);

				let retry = self.can_retry();
				let labels: &[(&str, Btn)] = match (retry, failed) {
					(true, true) => &[("Try again", Btn::Primary), ("Back", Btn::Neutral)],
					(true, false) => &[("Reconnect", Btn::Primary), ("Done", Btn::Neutral)],
					(false, true) => &[("Back", Btn::Neutral)],
					(false, false) => &[("Done", Btn::Neutral)],
				};
				let total = labels.len() as i32 * BTN_W + (labels.len() as i32 - 1) * BTN_GAP;
				let mut x = cx - total / 2;
				let sel = self.flow.status_focus.min(labels.len() - 1);
				let mut focus = None;
				for (i, (label, style)) in labels.iter().enumerate() {
					let r = R::new(x, BTN_Y, BTN_W, BTN_H);
					s.hit(r, crate::ui::Hit::Status(i));
					widgets::button(s, r, tr(l, label), *style, i == sel, true);
					if i == sel {
						focus = Some(FocusTarget {
							r,
							rad: 18,
							scope: 0x40,
						});
					}
					x += BTN_W + BTN_GAP;
				}
				widgets::hint_bar(s, &[(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Back"))]);
				focus
			}
		}
	}
}
