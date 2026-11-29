//! Colours and metrics. The colours are the dark theme of the Pulsar design system
//! (`design/project/assets/tokens.css` and the dark overrides of the desktop app),
//! converted from OKLCH to sRGB.

use crate::gfx::{floor_i, Color, R, SH, SW};

// Surfaces.
/// The background is a gradient around `--bg` oklch(0.17 0.012 265) = #0d0f15: its top is
/// lifted towards the accent hue, its bottom is a little deeper.
pub(crate) const BG_TOP: Color = Color::hex(0x131829);
pub(crate) const BG_BOTTOM: Color = Color::hex(0x090a10);
/// `--surface` oklch(0.215 0.013 265), a touch bluer so that cards sit on the gradient.
pub(crate) const SURFACE: Color = Color::hex(0x181b25);
/// `--surface-2` oklch(0.245 0.013 265)
pub(crate) const SURFACE2: Color = Color::hex(0x1f222c);
/// `--surface-3` oklch(0.29 0.015 265)
pub(crate) const SURFACE3: Color = Color::hex(0x2a2e3a);
/// `--border` oklch(0.32 0.014 265)
pub(crate) const BORDER: Color = Color::hex(0x2f333d);
/// `--border-strong` oklch(0.42 0.016 265)
pub(crate) const BORDER_STRONG: Color = Color::hex(0x494d58);

// Text.
/// `--text` oklch(0.95 0.008 265)
pub(crate) const TEXT: Color = Color::hex(0xeceef4);
/// `--text-muted` oklch(0.72 0.012 265)
pub(crate) const MUTED: Color = Color::hex(0xa5a9b3);
/// `--text-faint` oklch(0.56 0.012 265)
pub(crate) const FAINT: Color = Color::hex(0x71747c);
/// `--text-on-accent`
pub(crate) const ON_ACCENT: Color = Color::hex(0xf9fcff);

// Accent: electric indigo.
/// `--accent` oklch(0.555 0.205 272)
pub(crate) const ACCENT: Color = Color::hex(0x4d60e8);
/// Lighter accent for a focused primary button.
pub(crate) const ACCENT_HI: Color = Color::hex(0x6577f2);
/// `--accent-soft` (dark) oklch(0.32 0.07 272)
pub(crate) const ACCENT_SOFT: Color = Color::hex(0x273056);
/// `--accent-fg` (dark) oklch(0.76 0.14 272): accent used as text
pub(crate) const ACCENT_FG: Color = Color::hex(0x92aaff);
/// `--mark` (dark) oklch(0.74 0.15 272): the logo
pub(crate) const MARK: Color = Color::hex(0x8aa3ff);
/// Focus ring: the accent lifted to oklch(0.86 0.09 272), bright on every surface.
pub(crate) const FOCUS: Color = Color::hex(0xbcceff);

// Cyan: gaming / stream.
/// `--cyan` oklch(0.62 0.15 215)
pub(crate) const CYAN: Color = Color::hex(0x009bbe);
/// oklch(0.8 0.12 215)
pub(crate) const CYAN_FG: Color = Color::hex(0x4cd1ee);
/// oklch(0.32 0.07 215)
pub(crate) const CYAN_SOFT: Color = Color::hex(0x003b49);

// Status.
/// oklch(0.78 0.15 158)
pub(crate) const OK_FG: Color = Color::hex(0x50d492);
/// `--ok-soft` (dark) oklch(0.3 0.06 158)
pub(crate) const OK_SOFT: Color = Color::hex(0x0c3722);
/// `--warn` oklch(0.72 0.15 75), lifted for text
pub(crate) const WARN_FG: Color = Color::hex(0xf0b23e);
/// `--warn-soft` (dark)
pub(crate) const WARN_SOFT: Color = Color::hex(0x442e09);
/// `--danger` oklch(0.575 0.205 25)
pub(crate) const DANGER: Color = Color::hex(0xd72d34);
pub(crate) const DANGER_HI: Color = Color::hex(0xe8454b);
/// `--danger-text` (dark) oklch(0.74 0.15 25)
pub(crate) const DANGER_FG: Color = Color::hex(0xfb817a);
/// `--danger-soft` (dark)
pub(crate) const DANGER_SOFT: Color = Color::hex(0x4b1d1b);

pub(crate) const BLACK: Color = Color::hex(0x000000);
pub(crate) const WHITE: Color = Color::hex(0xffffff);

// Layout. The canvas is 1920x1080, seen from about three metres.
/// Title-safe side margin (5 % is 96; a little more).
pub(crate) const SAFE_X: i32 = 112;
pub(crate) const SAFE_R: i32 = SW - SAFE_X;
/// Vertical centre of the button-hint bar; its glyphs end above the 5 % bottom margin.
pub(crate) const HINT_CY: i32 = SH - 82;

// Type sizes in pixels. Body text never goes below 28.
pub(crate) const T_HUGE: u32 = 84;
pub(crate) const T_TITLE: u32 = 56;
pub(crate) const T_HEAD: u32 = 44;
pub(crate) const T_SECTION: u32 = 36;
pub(crate) const T_CARD: u32 = 34;
pub(crate) const T_BODY: u32 = 30;
pub(crate) const T_SMALL: u32 = 28;

pub(crate) const RADIUS: i32 = 22;

/// Baseline that centres capitals of size `px` in a box starting at `y` with height `h`.
pub(crate) fn base(y: i32, h: i32, px: u32) -> i32 {
	y + h / 2 + floor_i(px as f32 * 0.36)
}

/// Builds the opaque background once: a vertical gradient with two very soft brand glows,
/// dithered so that the dark gradient does not band on a TV.
pub(crate) fn build_background() -> Vec<u8> {
	let (w, h) = (SW as usize, SH as usize);
	let mut out = vec![0u8; w * h * 4];
	// Glow centres and reach, in pixels.
	let glows: [(f32, f32, f32, Color, f32); 2] = [
		(260.0, -120.0, 1150.0, ACCENT, 0.20),
		(1760.0, 1240.0, 900.0, CYAN, 0.07),
	];
	for y in 0..h {
		let ty = y as f32 / (h - 1) as f32;
		let base = [
			BG_TOP.r as f32 + (BG_BOTTOM.r as f32 - BG_TOP.r as f32) * ty,
			BG_TOP.g as f32 + (BG_BOTTOM.g as f32 - BG_TOP.g as f32) * ty,
			BG_TOP.b as f32 + (BG_BOTTOM.b as f32 - BG_TOP.b as f32) * ty,
		];
		let row = &mut out[y * w * 4..(y + 1) * w * 4];
		for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
			let mut c = base;
			for (gx, gy, reach, col, strength) in glows.iter() {
				let (dx, dy) = (x as f32 - gx, y as f32 - gy);
				let d2 = (dx * dx + dy * dy) / (reach * reach);
				if d2 < 1.0 {
					let f = (1.0 - d2) * (1.0 - d2) * strength;
					c[0] += (col.r as f32 - c[0]) * f;
					c[1] += (col.g as f32 - c[1]) * f;
					c[2] += (col.b as f32 - c[2]) * f;
				}
			}
			// Interleaved gradient noise in [0, 1): a stable, pattern-free dither.
			let n = 52.982_918 * frac(0.067_110_56 * x as f32 + 0.005_837_15 * y as f32);
			let n = frac(n);
			px[0] = (c[0] + n) as u8;
			px[1] = (c[1] + n) as u8;
			px[2] = (c[2] + n) as u8;
			px[3] = 255;
		}
	}
	out
}

fn frac(v: f32) -> f32 {
	v - floor_i(v) as f32
}

/// The whole screen.
pub(crate) const SCREEN: R = R::SCREEN;
