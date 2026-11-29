//! Text: the embedded brand fonts, a glyph cache, measuring, ellipsis and word wrap.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use fontdue::{Font, FontSettings};

use crate::gfx::{ceil_i, round_i, Canvas, Color};

/// The three faces of the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Face {
	/// Space Grotesk 600: titles, numbers, the wordmark.
	Display = 0,
	/// Hanken Grotesk 400: body text.
	Body = 1,
	/// Hanken Grotesk 600: labels and buttons.
	Strong = 2,
}

/// Subsets per face, looked up in order: latin, latin-ext, then Golos Text for Cyrillic (Russian, Kazakh),
/// which the brand faces do not have.
const SUBSETS: usize = 4;

static FONT_DATA: [[&[u8]; SUBSETS]; 3] = [
	[
		include_bytes!("../assets/SpaceGrotesk-600-latin.ttf"),
		include_bytes!("../assets/SpaceGrotesk-600-latin-ext.ttf"),
		include_bytes!("../assets/GolosText-600-cyrillic.ttf"),
		include_bytes!("../assets/GolosText-600-cyrillic-ext.ttf"),
	],
	[
		include_bytes!("../assets/HankenGrotesk-400-latin.ttf"),
		include_bytes!("../assets/HankenGrotesk-400-latin-ext.ttf"),
		include_bytes!("../assets/GolosText-400-cyrillic.ttf"),
		include_bytes!("../assets/GolosText-400-cyrillic-ext.ttf"),
	],
	[
		include_bytes!("../assets/HankenGrotesk-600-latin.ttf"),
		include_bytes!("../assets/HankenGrotesk-600-latin-ext.ttf"),
		include_bytes!("../assets/GolosText-600-cyrillic.ttf"),
		include_bytes!("../assets/GolosText-600-cyrillic-ext.ttf"),
	],
];

/// Letter spacing of the display face, in em (the design system sets headings tight).
const DISPLAY_TRACKING: f32 = -0.015;

struct Glyph {
	adv: f32,
	left: i32,
	/// Rows from the baseline up to the top of the bitmap.
	top: i32,
	w: i32,
	h: i32,
	bm: Vec<u8>,
}

/// Fixed-seed hasher for the packed glyph key: no OS randomness, same behaviour everywhere.
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
	fn finish(&self) -> u64 {
		self.0
	}

	fn write(&mut self, bytes: &[u8]) {
		for b in bytes {
			self.0 = (self.0 ^ *b as u64).wrapping_mul(0x0000_0100_0000_01b3);
		}
	}

	fn write_u64(&mut self, v: u64) {
		let h = (v ^ (v >> 31)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
		self.0 = h ^ (h >> 29);
	}
}

pub(crate) struct Fonts {
	/// `[face][0]` = latin subset, `[face][1]` = latin-ext subset (fallback).
	fonts: Vec<[Font; SUBSETS]>,
	cache: HashMap<u64, Glyph, BuildHasherDefault<KeyHasher>>,
	pub ellipsis: &'static str,
}

impl Fonts {
	pub fn new() -> Fonts {
		let load = |data: &'static [u8]| {
			Font::from_bytes(
				data,
				FontSettings {
					scale: 40.0,
					..FontSettings::default()
				},
			)
			.expect("embedded font")
		};
		let fonts: Vec<[Font; SUBSETS]> = FONT_DATA.iter().map(|set| set.map(load)).collect();
		let ellipsis = if fonts.iter().all(|f| f[0].has_glyph('\u{2026}')) {
			"\u{2026}"
		} else {
			"..."
		};
		Fonts {
			fonts,
			cache: HashMap::default(),
			ellipsis,
		}
	}

	/// Which subset has the character, and its glyph index there.
	fn resolve(&self, face: Face, ch: char) -> (usize, u16) {
		let set = &self.fonts[face as usize];
		for (sub, font) in set.iter().enumerate() {
			let i = font.lookup_glyph_index(ch);
			if i != 0 {
				return (sub, i);
			}
		}
		// No glyph anywhere: a question mark tells more than the empty .notdef box.
		(0, set[0].lookup_glyph_index('?'))
	}

	fn key(face: Face, sub: usize, px: u32, idx: u16) -> u64 {
		(face as u64) << 40 | (sub as u64) << 36 | (px as u64) << 16 | idx as u64
	}

	fn ensure(&mut self, face: Face, sub: usize, px: u32, idx: u16) -> u64 {
		let key = Self::key(face, sub, px, idx);
		if !self.cache.contains_key(&key) {
			let (m, bm) = self.fonts[face as usize][sub].rasterize_indexed(idx, px as f32);
			let g = Glyph {
				adv: m.advance_width,
				left: m.xmin,
				top: m.ymin + m.height as i32,
				w: m.width as i32,
				h: m.height as i32,
				bm,
			};
			self.cache.insert(key, g);
		}
		key
	}

	fn tracking(face: Face, px: u32) -> f32 {
		if face == Face::Display {
			px as f32 * DISPLAY_TRACKING
		} else {
			0.0
		}
	}

	/// Walks the string and calls `f(pen_x, glyph)` for every glyph; returns the advance.
	fn layout<F: FnMut(f32, &Glyph)>(&mut self, face: Face, px: u32, s: &str, mut f: F) -> f32 {
		let mut pen = 0.0f32;
		let mut prev: Option<(usize, u16)> = None;
		let track = Self::tracking(face, px);
		for ch in s.chars() {
			let (sub, idx) = self.resolve(face, ch);
			if let Some((psub, pidx)) = prev {
				if psub == sub {
					if let Some(k) =
						self.fonts[face as usize][sub].horizontal_kern_indexed(pidx, idx, px as f32)
					{
						pen += k;
					}
				}
				pen += track;
			}
			let key = self.ensure(face, sub, px, idx);
			let g = &self.cache[&key];
			f(pen, g);
			pen += g.adv;
			prev = Some((sub, idx));
		}
		pen
	}

	/// Advance width of `s` in pixels.
	pub fn measure(&mut self, face: Face, px: u32, s: &str) -> i32 {
		ceil_i(self.layout(face, px, s, |_, _| {}))
	}

	/// (ascent, descent) in whole pixels, both positive.
	pub fn v_metrics(&self, face: Face, px: u32) -> (i32, i32) {
		match self.fonts[face as usize][0].horizontal_line_metrics(px as f32) {
			Some(m) => (ceil_i(m.ascent), ceil_i(-m.descent)),
			None => (px as i32, px as i32 / 3),
		}
	}

	/// Draws `s` with its baseline at `y`, starting at `x`.
	#[allow(clippy::too_many_arguments)]
	pub fn draw(
		&mut self,
		cv: &mut Canvas,
		face: Face,
		px: u32,
		x: i32,
		y: i32,
		c: Color,
		s: &str,
	) {
		// The glyphs are collected first: the cache is borrowed while laying out.
		let mut placed: Vec<(i32, u64)> = Vec::with_capacity(s.len());
		let mut prev: Option<(usize, u16)> = None;
		let track = Self::tracking(face, px);
		let mut pen = 0.0f32;
		for ch in s.chars() {
			let (sub, idx) = self.resolve(face, ch);
			if let Some((psub, pidx)) = prev {
				if psub == sub {
					if let Some(k) =
						self.fonts[face as usize][sub].horizontal_kern_indexed(pidx, idx, px as f32)
					{
						pen += k;
					}
				}
				pen += track;
			}
			let key = self.ensure(face, sub, px, idx);
			placed.push((round_i(pen), key));
			pen += self.cache[&key].adv;
			prev = Some((sub, idx));
		}
		for (gx, key) in placed {
			let g = &self.cache[&key];
			if g.w > 0 && g.h > 0 {
				cv.glyph(x + gx + g.left, y - g.top, g.w, g.h, &g.bm, c);
			}
		}
	}

	/// `s`, or its start followed by an ellipsis when it is wider than `max_w`.
	pub fn fit(&mut self, face: Face, px: u32, s: &str, max_w: i32) -> String {
		if self.measure(face, px, s) <= max_w {
			return s.to_string();
		}
		let ell = self.ellipsis;
		let chars: Vec<char> = s.chars().collect();
		let mut n = chars.len();
		while n > 0 {
			n -= 1;
			let mut t: String = chars[..n].iter().collect();
			let trimmed = t.trim_end().len();
			t.truncate(trimmed);
			t.push_str(ell);
			if self.measure(face, px, &t) <= max_w {
				return t;
			}
		}
		ell.to_string()
	}

	/// Greedy word wrap into at most `max_lines` lines; the last line is ellipsised when
	/// the text does not fit.
	pub fn wrap(
		&mut self,
		face: Face,
		px: u32,
		s: &str,
		max_w: i32,
		max_lines: usize,
	) -> Vec<String> {
		let mut lines: Vec<String> = Vec::new();
		let mut cur = String::new();
		let mut overflow = false;
		for word in s.split_whitespace() {
			let candidate = if cur.is_empty() {
				word.to_string()
			} else {
				format!("{cur} {word}")
			};
			if cur.is_empty() || self.measure(face, px, &candidate) <= max_w {
				cur = candidate;
			} else if lines.len() + 1 < max_lines {
				lines.push(std::mem::take(&mut cur));
				cur = word.to_string();
			} else {
				overflow = true;
				break;
			}
		}
		if overflow {
			cur.push_str(self.ellipsis);
		}
		if !cur.is_empty() {
			lines.push(cur);
		}
		for line in lines.iter_mut() {
			if self.measure(face, px, line) > max_w {
				*line = self.fit(face, px, line, max_w);
			}
		}
		lines
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fonts_cover_the_ui_copy() {
		let fonts = Fonts::new();
		for face in [Face::Display, Face::Body, Face::Strong] {
			for ch in " ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789.,:;!?'\"()-_/@#&%+*=<>[]{}|\\~^`$".chars()
			{
				assert!(fonts.fonts[face as usize][0].has_glyph(ch), "{face:?} lacks {ch:?}");
			}
			for ch in ['\u{00d7}', '\u{00b7}', '\u{2026}', '\u{2019}'] {
				assert!(
					fonts.fonts[face as usize][0].has_glyph(ch),
					"{face:?} lacks {ch:?}"
				);
			}
			// Turkish letters come from the latin-ext subset, Russian and Kazakh ones from Golos Text.
			for ch in "çğıöşüÇĞİÖŞÜабвгдеёжзийклмнопрстуфхцчшщъыьэюяАЯЁәғқңөұүһіӘҒҚҢӨҰҮҺІ№".chars() {
				// The fallback is (0, '?'); a glyph of another subset may have the same index.
				assert_ne!(
					fonts.resolve(face, ch),
					(0, fonts.fonts[face as usize][0].lookup_glyph_index('?')),
					"{face:?} lacks {ch:?}"
				);
			}
		}
		assert_eq!(fonts.ellipsis, "\u{2026}");
	}

	#[test]
	fn fit_and_wrap() {
		let mut fonts = Fonts::new();
		let long = "A very long host name that cannot fit";
		let fitted = fonts.fit(Face::Body, 32, long, 200);
		assert!(fitted.ends_with('\u{2026}'));
		assert!(fonts.measure(Face::Body, 32, &fitted) <= 200);
		assert_eq!(fonts.fit(Face::Body, 32, "Short", 200), "Short");

		let lines = fonts.wrap(
			Face::Body,
			30,
			"one two three four five six seven eight nine ten",
			200,
			3,
		);
		assert!(lines.len() <= 3);
		for l in &lines {
			assert!(fonts.measure(Face::Body, 30, l) <= 200);
		}
		let all = fonts.wrap(Face::Body, 30, "one two", 2000, 3);
		assert_eq!(all, vec!["one two".to_string()]);
	}
}
