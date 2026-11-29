//! Turning on the host's two-factor code: a sheet with the QR code of the new secret (and the
//! secret to type by hand), then the keyboard for the first code, which the app checks.
//!
//! The app owns the secret: it mints one on [`Action::TotpBegin`], shows it through
//! [`AppState::totp_setup`], keeps it only once [`Action::TotpConfirm`] carried a valid code, and
//! drops it on [`Action::TotpCancel`].

use crate::gfx::{R, SH, SW};
use crate::i18n::tr;
use crate::keyboard::{KbPurpose, Keyboard};
use crate::modal::Modal;
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::ui::{FocusTarget, Ui};
use crate::widgets::{self, Btn, Glyph};

const W: i32 = 1240;
const H: i32 = 700;
const PAD: i32 = 56;
/// The QR code's square, white margin included.
const QR: i32 = 420;

/// The QR modules of `text`: (side, dark modules row-major). `None` when it does not fit a code.
pub(crate) fn qr_modules(text: &str) -> Option<(usize, Vec<bool>)> {
	let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).ok()?;
	let side = code.width();
	let dark = code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect();
	Some((side, dark))
}

impl Ui {
	/// The sheet is up: the app has a setup and no keyboard is open over it.
	pub(crate) fn totp_sheet(&self) -> Option<&TotpSetup> {
		self.app.totp_setup.as_ref()
	}

	fn code_keyboard(&self) -> Keyboard {
		let l = self.lang();
		let mut kb = Keyboard::new(
			KbPurpose::TotpCode,
			tr(l, "Two-factor code"),
			tr(l, "The 6-digit code your authenticator app shows for Pulsar."),
			"",
			false,
		);
		kb.max_len = 6;
		kb
	}

	pub(crate) fn totp_input(&mut self, ev: Ev) {
		match ev {
			Ev::Nav(Dir::Left) => self.flow.totp_focus = 0,
			Ev::Nav(Dir::Right) => self.flow.totp_focus = 1,
			Ev::Press(buttons::CROSS) if self.flow.totp_focus == 1 => {
				self.modal = Some(Modal::Keyboard(self.code_keyboard()));
			}
			Ev::Press(buttons::CROSS) | Ev::Press(buttons::CIRCLE) => {
				self.flow.totp_focus = 1;
				self.act(Action::TotpCancel);
			}
			_ => {}
		}
	}

	pub(crate) fn draw_totp(&self, s: &mut Scene, setup: &TotpSetup) -> Option<FocusTarget> {
		let l = s.lang;
		let r = R::new((SW - W) / 2, (SH - H) / 2, W, H);
		s.glow(r, 28, 70, BLACK.a(150));
		s.rrect(r, 28, SURFACE2);
		s.stroke(r, 28, 2, BORDER_STRONG);

		// The code, black on white with its quiet zone.
		let qr = R::new(r.x + PAD, r.y + PAD, QR, QR);
		s.rrect(qr, 16, WHITE);
		if let Some((side, dark)) = qr_modules(&setup.uri) {
			let quiet = 4;
			let m = (QR / (side as i32 + 2 * quiet)).max(1);
			let x0 = qr.x + (QR - m * side as i32) / 2;
			let y0 = qr.y + (QR - m * side as i32) / 2;
			// One rectangle per run of dark modules in a row.
			for y in 0..side {
				let mut x = 0;
				while x < side {
					if dark[y * side + x] {
						let start = x;
						while x < side && dark[y * side + x] {
							x += 1;
						}
						s.fill(
							R::new(x0 + start as i32 * m, y0 + y as i32 * m, (x - start) as i32 * m, m),
							BLACK,
						);
					} else {
						x += 1;
					}
				}
			}
		}

		let tx = qr.right() + 56;
		let tw = r.right() - PAD - tx;
		let mut y = r.y + PAD + 40;
		s.text_fit(tx, y, Face::Display, T_HEAD, TEXT, tr(l, "Two-factor code"), tw);
		y += 64;
		for line in s.fonts.wrap(
			Face::Body,
			T_BODY,
			tr(l, "Scan the code with an authenticator app (Google Authenticator, Microsoft Authenticator, 1Password, \u{2026}), or type this key into it:"),
			tw,
			4,
		) {
			s.text(tx, y, Face::Body, T_BODY, MUTED, &line);
			y += 42;
		}
		y += 16;
		s.text_fit(tx, y, Face::Strong, T_BODY, TEXT, &setup.secret_grouped, tw);
		y += 64;
		let after = tr(l, "Then enter the 6-digit code it shows. Every device that connects will be asked for the code of the moment.");
		for line in s.fonts.wrap(Face::Body, T_BODY, after, tw, 3) {
			s.text(tx, y, Face::Body, T_BODY, MUTED, &line);
			y += 42;
		}
		if let Some(err) = &setup.error {
			y += 8;
			s.text_fit(tx, y, Face::Strong, T_BODY, DANGER_FG, err, tw);
		}

		let labels = [(tr(l, "Cancel"), Btn::Neutral), (tr(l, "Enter code"), Btn::Primary)];
		let mut x = r.right() - PAD;
		let by = r.bottom() - PAD - 84;
		let mut out = None;
		for (i, (label, style)) in labels.iter().enumerate().rev() {
			let bw = (s.measure(Face::Strong, T_BODY, label) + 96).max(240);
			x -= bw;
			let b = R::new(x, by, bw, 84);
			let focused = i == self.flow.totp_focus;
			widgets::button(s, b, label, *style, focused, true);
			if focused {
				out = Some(FocusTarget { r: b, rad: 18, scope: 0x64 });
			}
			x -= 24;
		}
		widgets::hint_bar(s, &[(Glyph::Cross, tr(l, "Select")), (Glyph::Circle, tr(l, "Cancel"))]);
		out
	}
}

#[cfg(test)]
mod tests {
	#[test]
	fn an_otpauth_uri_fits_a_code() {
		let uri = "otpauth://totp/Pulsar:Pulsar%20(living_room%27s%20PS5)?secret=JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP&issuer=Pulsar&algorithm=SHA1&digits=6&period=30";
		let (side, dark) = super::qr_modules(uri).expect("a QR code");
		assert!((21..=57).contains(&side), "{side}");
		assert_eq!(dark.len(), side * side);
		// Finder pattern: the top-left corner is dark.
		assert!(dark[0]);
	}
}
