//! Shared pieces: controller glyphs, the hint bar, switches, buttons, pills and the icons,
//! all drawn from primitives (no icon font).

use crate::gfx::{cos_turns, sin_turns, Color, R};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;

/// A controller button drawn as a shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Glyph {
	Cross,
	Circle,
	Square,
	Triangle,
	Options,
	L1,
	R1,
	L2,
	R2,
	Dpad,
}

const GLYPH_H: i32 = 40;

fn glyph_w(g: Glyph) -> i32 {
	match g {
		Glyph::Cross | Glyph::Circle | Glyph::Square | Glyph::Triangle | Glyph::Dpad => GLYPH_H,
		Glyph::Options => 52,
		Glyph::L1 | Glyph::R1 | Glyph::L2 | Glyph::R2 => 58,
	}
}

/// Draws a glyph with its left edge at `x`, centred on `cy`. Returns its width.
pub(crate) fn glyph(s: &mut Scene, g: Glyph, x: i32, cy: i32, tint: Color) -> i32 {
	let w = glyph_w(g);
	let cx = x as f32 + w as f32 * 0.5;
	let cyf = cy as f32;
	let plate = tint.a(36);
	let ink = tint;
	match g {
		Glyph::Cross | Glyph::Circle | Glyph::Square | Glyph::Triangle => {
			s.circle(cx, cyf, 20.0, plate);
			s.ring(cx, cyf, 19.0, 2.0, tint.a(70));
			match g {
				Glyph::Cross => {
					s.line(cx - 7.0, cyf - 7.0, cx + 7.0, cyf + 7.0, 3.0, ink);
					s.line(cx - 7.0, cyf + 7.0, cx + 7.0, cyf - 7.0, 3.0, ink);
				}
				Glyph::Circle => s.ring(cx, cyf, 8.0, 3.0, ink),
				Glyph::Square => s.stroke(R::new(x + 12, cy - 8, 16, 16), 2, 3, ink),
				_ => {
					let (ax, ay) = (cx, cyf - 9.5);
					let (bx, by) = (cx - 9.0, cyf + 6.0);
					let (ex, ey) = (cx + 9.0, cyf + 6.0);
					s.line(ax, ay, bx, by, 3.0, ink);
					s.line(bx, by, ex, ey, 3.0, ink);
					s.line(ex, ey, ax, ay, 3.0, ink);
				}
			}
		}
		Glyph::Options => {
			let r = R::new(x, cy - 16, w, 32);
			s.rrect(r, 16, plate);
			s.stroke(r, 16, 2, tint.a(70));
			for dy in [-6.0, 0.0, 6.0] {
				s.line(cx - 9.0, cyf + dy, cx + 9.0, cyf + dy, 2.5, ink);
			}
		}
		Glyph::L1 | Glyph::R1 | Glyph::L2 | Glyph::R2 => {
			let r = R::new(x, cy - 17, w, 34);
			s.rrect(r, 10, plate);
			s.stroke(r, 10, 2, tint.a(70));
			let label = match g {
				Glyph::L1 => "L1",
				Glyph::R1 => "R1",
				Glyph::L2 => "L2",
				_ => "R2",
			};
			s.text_c(x + w / 2, cy + 8, Face::Strong, 24, ink, label);
		}
		Glyph::Dpad => {
			s.circle(cx, cyf, 20.0, plate);
			s.ring(cx, cyf, 19.0, 2.0, tint.a(70));
			s.rrect(R::new(x + 16, cy - 12, 8, 24), 2, ink);
			s.rrect(R::new(x + 8, cy - 4, 24, 8), 2, ink);
		}
	}
	w
}

/// One entry of the hint bar.
pub(crate) type Hint<'a> = (Glyph, &'a str);

fn hints_width(s: &mut Scene, hints: &[Hint]) -> i32 {
	let mut w = 0;
	for (i, (g, label)) in hints.iter().enumerate() {
		if i > 0 {
			w += 44;
		}
		w += glyph_w(*g) + 14 + s.measure(Face::Body, T_SMALL, label);
	}
	w
}

/// Button hints starting at `x`.
pub(crate) fn hints_at(s: &mut Scene, hints: &[Hint], x: i32, cy: i32) {
	let mut x = x;
	for (g, label) in hints {
		x += glyph(s, *g, x, cy, TEXT) + 14;
		x += s.text(x, cy + 10, Face::Body, T_SMALL, MUTED, label) + 44;
	}
}

/// The hint bar at the bottom right of a full screen.
pub(crate) fn hint_bar(s: &mut Scene, hints: &[Hint]) {
	if !s.hints {
		return;
	}
	let w = hints_width(s, hints);
	hints_at(s, hints, SAFE_R - w, HINT_CY);
}

/// A switch, 76x42, top-left at (`x`, `y`).
pub(crate) fn switch(s: &mut Scene, x: i32, y: i32, on: bool, enabled: bool) {
	let track = R::new(x, y, 76, 42);
	let (fill, knob) = match (on, enabled) {
		(true, true) => (ACCENT, WHITE),
		(false, true) => (BORDER_STRONG, TEXT),
		(true, false) => (ACCENT_SOFT, FAINT),
		(false, false) => (BORDER, FAINT),
	};
	s.rrect(track, 21, fill);
	let kx = if on { x + 76 - 21 } else { x + 21 };
	s.circle(kx as f32, y as f32 + 21.0, 15.0, knob);
}

pub(crate) const SWITCH_W: i32 = 76;
pub(crate) const SWITCH_H: i32 = 42;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Btn {
	Primary,
	Danger,
	Neutral,
}

/// A push button. The focus ring is drawn by the caller's focus tracking.
pub(crate) fn button(s: &mut Scene, r: R, label: &str, style: Btn, focused: bool, enabled: bool) {
	let (fill, ink) = match (style, focused, enabled) {
		(_, _, false) => (SURFACE2, FAINT),
		(Btn::Primary, false, _) => (ACCENT, ON_ACCENT),
		(Btn::Primary, true, _) => (ACCENT_HI, ON_ACCENT),
		(Btn::Danger, false, _) => (DANGER, WHITE),
		(Btn::Danger, true, _) => (DANGER_HI, WHITE),
		(Btn::Neutral, false, _) => (SURFACE2, TEXT),
		(Btn::Neutral, true, _) => (SURFACE3, TEXT),
	};
	s.rrect(r, 18, fill);
	if style == Btn::Neutral || !enabled {
		s.stroke(r, 18, 2, BORDER);
	}
	s.text_c_fit(
		r.cx(),
		base(r.y, r.h, T_BODY),
		Face::Strong,
		T_BODY,
		ink,
		label,
		r.w - 32,
	);
}

/// A pill with an optional status dot. Returns its width. Height 46.
pub(crate) fn pill(
	s: &mut Scene,
	x: i32,
	y: i32,
	label: &str,
	ink: Color,
	fill: Color,
	dot: Option<Color>,
) -> i32 {
	let tw = s.measure(Face::Strong, T_SMALL, label);
	let w = tw + 40 + if dot.is_some() { 24 } else { 0 };
	s.rrect(R::new(x, y, w, PILL_H), PILL_H / 2, fill);
	let mut tx = x + 20;
	if let Some(d) = dot {
		s.circle(x as f32 + 26.0, y as f32 + PILL_H as f32 * 0.5, 7.0, d);
		tx += 24;
	}
	s.text(
		tx,
		base(y, PILL_H, T_SMALL),
		Face::Strong,
		T_SMALL,
		ink,
		label,
	);
	w
}

pub(crate) const PILL_H: i32 = 46;

pub(crate) fn pill_width(s: &mut Scene, label: &str, dot: bool) -> i32 {
	s.measure(Face::Strong, T_SMALL, label) + 40 + if dot { 24 } else { 0 }
}

/// The Pulsar mark: concentric pulse rings fading outward from a solid core (pure circles,
/// as in the brand geometry: viewBox 52, radii 24 / 16 / 8.5 / 3.5).
pub(crate) fn mark(s: &mut Scene, cx: f32, cy: f32, size: f32, c: Color) {
	let k = size / 52.0;
	s.ring(cx, cy, 24.0 * k, (1.5 * k).max(1.5), c.fade(0.18));
	s.ring(cx, cy, 16.0 * k, (1.75 * k).max(1.75), c.fade(0.42));
	s.ring(cx, cy, 8.5 * k, (2.0 * k).max(2.0), c);
	s.circle(cx, cy, 3.5 * k, c);
}

/// A rounded tile that carries an icon or a monogram.
pub(crate) fn icon_tile(s: &mut Scene, r: R, fill: Color) {
	s.rrect(r, 20, fill);
}

pub(crate) fn icon_keypad(s: &mut Scene, cx: f32, cy: f32, c: Color) {
	for row in -1..=1 {
		for col in -1..=1 {
			s.circle(cx + col as f32 * 17.0, cy + row as f32 * 17.0, 5.0, c);
		}
	}
}

pub(crate) fn icon_gear(s: &mut Scene, cx: f32, cy: f32, c: Color) {
	for i in 0..8 {
		let t = i as f32 / 8.0;
		let (dx, dy) = (cos_turns(t), sin_turns(t));
		s.line(
			cx + dx * 17.0,
			cy + dy * 17.0,
			cx + dx * 24.0,
			cy + dy * 24.0,
			8.0,
			c,
		);
	}
	s.ring(cx, cy, 15.0, 7.0, c);
}

pub(crate) fn icon_check(s: &mut Scene, cx: f32, cy: f32, size: f32, w: f32, c: Color) {
	let k = size / 24.0;
	s.line(cx - 9.0 * k, cy + 0.5 * k, cx - 3.0 * k, cy + 6.5 * k, w, c);
	s.line(cx - 3.0 * k, cy + 6.5 * k, cx + 9.5 * k, cy - 6.5 * k, w, c);
}

/// Chevron pointing left (`dir` = -1) or right (`dir` = 1).
pub(crate) fn icon_chevron(s: &mut Scene, cx: f32, cy: f32, dir: f32, c: Color) {
	s.line(cx - 4.0 * dir, cy - 9.0, cx + 5.0 * dir, cy, 3.5, c);
	s.line(cx + 5.0 * dir, cy, cx - 4.0 * dir, cy + 9.0, 3.5, c);
}

pub(crate) fn icon_backspace(s: &mut Scene, cx: f32, cy: f32, c: Color) {
	let (l, r, t, b) = (cx - 22.0, cx + 20.0, cy - 14.0, cy + 14.0);
	let nose = l + 14.0;
	s.line(nose, t, r, t, 3.0, c);
	s.line(r, t, r, b, 3.0, c);
	s.line(r, b, nose, b, 3.0, c);
	s.line(nose, b, l, cy, 3.0, c);
	s.line(l, cy, nose, t, 3.0, c);
	s.line(cx - 2.0, cy - 6.0, cx + 10.0, cy + 6.0, 3.0, c);
	s.line(cx - 2.0, cy + 6.0, cx + 10.0, cy - 6.0, 3.0, c);
}

pub(crate) fn icon_shift(s: &mut Scene, cx: f32, cy: f32, c: Color, filled: bool) {
	let top = (cx, cy - 15.0);
	let (l, r) = ((cx - 15.0, cy), (cx + 15.0, cy));
	if filled {
		s.tri([top, l, r], c);
		s.rrect(R::new(cx as i32 - 7, cy as i32 - 1, 14, 15), 2, c);
	} else {
		s.line(top.0, top.1, l.0, l.1, 3.0, c);
		s.line(top.0, top.1, r.0, r.1, 3.0, c);
		s.line(l.0, l.1, cx - 7.0, cy, 3.0, c);
		s.line(r.0, r.1, cx + 7.0, cy, 3.0, c);
		s.line(cx - 7.0, cy, cx - 7.0, cy + 13.0, 3.0, c);
		s.line(cx + 7.0, cy, cx + 7.0, cy + 13.0, 3.0, c);
		s.line(cx - 7.0, cy + 13.0, cx + 7.0, cy + 13.0, 3.0, c);
	}
}

/// Exclamation mark in a soft disc.
pub(crate) fn icon_alert(s: &mut Scene, cx: f32, cy: f32, ink: Color, fill: Color) {
	s.circle(cx, cy, 52.0, fill);
	s.line(cx, cy - 22.0, cx, cy + 6.0, 8.0, ink);
	s.circle(cx, cy + 24.0, 5.0, ink);
}

/// Check mark in a soft disc.
pub(crate) fn icon_done(s: &mut Scene, cx: f32, cy: f32, ink: Color, fill: Color) {
	s.circle(cx, cy, 52.0, fill);
	icon_check(s, cx, cy, 56.0, 7.0, ink);
}

/// The spinner: a faint track and a rotating arc. `now_ms` drives the rotation.
pub(crate) fn spinner(s: &mut Scene, cx: f32, cy: f32, rad: f32, w: f32, now_ms: u64, c: Color) {
	// One turn per 1.1 s, quantised to the millisecond.
	let t = (now_ms % 1100) as f32 / 1100.0;
	s.ring(cx, cy, rad, w, c.fade(0.16));
	s.arc(cx, cy, rad, w, t, 0.28, c);
}

/// `123456789` as `123 456 789`; other lengths are grouped in threes from the left.
pub(crate) fn group_id(id: &str) -> String {
	let digits: Vec<char> = id.chars().filter(|c| !c.is_whitespace()).collect();
	let mut out = String::with_capacity(digits.len() + 3);
	for (i, c) in digits.iter().enumerate() {
		if i > 0 && i % 3 == 0 {
			out.push(' ');
		}
		out.push(*c);
	}
	out
}

/// First letter of a name for the monogram tile.
pub(crate) fn monogram(name: &str) -> String {
	name.chars()
		.find(|c| c.is_alphanumeric())
		.map(|c| c.to_uppercase().collect())
		.unwrap_or_else(|| String::from("?"))
}

/// A card surface: fill, hairline border, and a lighter fill when focused.
pub(crate) fn card(s: &mut Scene, r: R, focused: bool) {
	s.rrect(r, RADIUS, if focused { SURFACE3 } else { SURFACE });
	s.stroke(r, RADIUS, 2, if focused { BORDER_STRONG } else { BORDER });
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn ids_are_grouped() {
		assert_eq!(group_id("123456789"), "123 456 789");
		assert_eq!(group_id("1234"), "123 4");
		assert_eq!(group_id(""), "");
		assert_eq!(monogram("  living room"), "L");
		assert_eq!(monogram(""), "?");
	}
}

/// The icon a saved host chose for its tile, drawn in `ink` around (cx, cy) on a tile of colour `bg`
/// (cut-outs are drawn in `bg`). `Letter` draws nothing: the caller writes the monogram.
pub(crate) fn host_icon(s: &mut Scene, icon: crate::types::HostIcon, cx: i32, cy: i32, ink: Color, bg: Color) {
	use crate::types::HostIcon as I;
	let (fx, fy) = (cx as f32, cy as f32);
	match icon {
		I::Letter => {}
		I::Pc => {
			s.stroke(R::new(cx - 24, cy - 20, 48, 32), 5, 4, ink);
			s.line(fx, fy + 12.0, fx, fy + 20.0, 4.0, ink);
			s.line(fx - 12.0, fy + 21.0, fx + 12.0, fy + 21.0, 4.0, ink);
		}
		I::Laptop => {
			s.stroke(R::new(cx - 20, cy - 18, 40, 28), 4, 4, ink);
			s.rrect(R::new(cx - 28, cy + 12, 56, 7), 3, ink);
		}
		I::Console => {
			s.rrect(R::new(cx - 11, cy - 24, 22, 48), 9, ink);
			s.rrect(R::new(cx - 3, cy - 16, 6, 32), 3, bg);
		}
		I::Tv => {
			s.stroke(R::new(cx - 27, cy - 19, 54, 34), 5, 4, ink);
			s.line(fx - 14.0, fy + 16.0, fx - 18.0, fy + 23.0, 4.0, ink);
			s.line(fx + 14.0, fy + 16.0, fx + 18.0, fy + 23.0, 4.0, ink);
		}
		I::Phone => {
			s.stroke(R::new(cx - 13, cy - 23, 26, 46), 6, 4, ink);
			s.circle(fx, fy + 15.0, 2.5, ink);
		}
		I::Gamepad => {
			s.rrect(R::new(cx - 27, cy - 13, 54, 28), 13, ink);
			s.line(fx - 16.0, fy, fx - 6.0, fy, 4.0, bg);
			s.line(fx - 11.0, fy - 5.0, fx - 11.0, fy + 5.0, 4.0, bg);
			s.circle(fx + 9.0, fy + 2.0, 3.0, bg);
			s.circle(fx + 16.0, fy - 4.0, 3.0, bg);
		}
	}
}

/// A bookmark (saved), about 14 px tall around (cx, cy).
pub(crate) fn icon_bookmark(s: &mut Scene, cx: f32, cy: f32, c: Color) {
	s.line(cx - 5.0, cy - 7.0, cx + 5.0, cy - 7.0, 3.0, c);
	s.line(cx - 5.0, cy - 7.0, cx - 5.0, cy + 7.0, 3.0, c);
	s.line(cx + 5.0, cy - 7.0, cx + 5.0, cy + 7.0, 3.0, c);
	s.line(cx - 5.0, cy + 7.0, cx, cy + 3.0, 3.0, c);
	s.line(cx + 5.0, cy + 7.0, cx, cy + 3.0, 3.0, c);
}

/// A five-pointed star of radius `r` around (cx, cy), drawn as its ten edges and filled with spokes.
pub(crate) fn icon_star(s: &mut Scene, cx: f32, cy: f32, r: f32, c: Color) {
	let point = |i: usize| {
		let t = i as f32 / 10.0 - 0.25;
		let rad = if i % 2 == 0 { r } else { r * 0.45 };
		(cx + cos_turns(t) * rad, cy + sin_turns(t) * rad)
	};
	for i in 0..10 {
		let (x0, y0) = point(i);
		let (x1, y1) = point((i + 1) % 10);
		s.line(x0, y0, x1, y1, 2.5, c);
		// Fill: a thick spoke from the centre to each point.
		if i % 2 == 0 {
			s.line(cx, cy, x0, y0, r * 0.55, c);
		}
	}
	s.circle(cx, cy, r * 0.5, c);
}

/// The Pulsar mark sending out waves: the centre dot stays, rings are born at it and travel out to the
/// mark's outer ring, fading as they go (three at a time, `period_ms` each). `t_ms`: any running clock.
pub(crate) fn mark_waves(s: &mut Scene, cx: f32, cy: f32, size: f32, c: Color, t_ms: u64, period_ms: u64) {
	let k = size / 52.0;
	let (inner, outer) = (4.0 * k, 26.0 * k);
	for i in 0..3u64 {
		let p = ((t_ms + i * period_ms / 3) % period_ms) as f32 / period_ms as f32;
		// Born quickly at the dot, then fading out as it widens.
		let born = (p / 0.12).min(1.0);
		let a = born * (1.0 - p) * (1.0 - p);
		// Fast out of the dot, slower at the edge (ease-out), as a ripple.
		let e = 1.0 - (1.0 - p) * (1.0 - p);
		let r = inner + (outer - inner) * e;
		let w = (2.4 * k * (1.0 - 0.45 * p)).max(1.5);
		s.ring(cx, cy, r, w, c.fade(a));
	}
	// The dot beats with each wave.
	let p = (t_ms % (period_ms / 3)) as f32 / (period_ms / 3) as f32;
	let beat = 1.0 + 0.18 * (1.0 - (p / 0.15).min(1.0));
	s.circle(cx, cy, 3.5 * k * beat, c);
}
