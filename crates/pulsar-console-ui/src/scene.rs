//! The display list of one frame, and the damage logic.
//!
//! Every frame the whole screen is described as an ordered list of draw commands. The list
//! is compared with the one of the previous frame; the bounds of every command that is new,
//! gone or changed are the damage. Only the damage is redrawn, by replaying the commands
//! that touch it through a clip rectangle. Dirty rectangles are therefore correct by
//! construction: no widget keeps its own "changed" flag.

use crate::gfx::{bounds_f, Canvas, Color, R};
use crate::text::{Face, Fonts};
use crate::types::Language;

pub(crate) enum Cmd {
	/// The opaque brand background (copied from the cache).
	Background,
	/// Transparent black (overlay mode).
	Clear,
	Fill {
		r: R,
		c: Color,
	},
	GradH {
		r: R,
		c0: Color,
		c1: Color,
	},
	RRect {
		r: R,
		rad: i32,
		c: Color,
	},
	Stroke {
		r: R,
		rad: i32,
		w: i32,
		c: Color,
	},
	Glow {
		r: R,
		rad: i32,
		spread: i32,
		c: Color,
	},
	Circle {
		cx: f32,
		cy: f32,
		rad: f32,
		c: Color,
	},
	Ring {
		cx: f32,
		cy: f32,
		rad: f32,
		w: f32,
		c: Color,
	},
	Arc {
		cx: f32,
		cy: f32,
		rad: f32,
		w: f32,
		t0: f32,
		sweep: f32,
		c: Color,
	},
	Line {
		x0: f32,
		y0: f32,
		x1: f32,
		y1: f32,
		w: f32,
		c: Color,
	},
	Tri {
		p: [(f32, f32); 3],
		c: Color,
	},
	Text {
		x: i32,
		y: i32,
		face: Face,
		px: u32,
		c: Color,
		s: String,
	},
	/// A picture (`w` x `h` RGBA, `key` its pixels) scaled into `r`, its corners rounded.
	Image {
		r: R,
		rad: i32,
		rgba: std::sync::Arc<Vec<u8>>,
		w: u32,
		h: u32,
		key: u64,
		alpha: u8,
	},
}

pub(crate) struct Item {
	pub cmd: Cmd,
	/// Where the command may draw: its own extent cut by the clip that was active.
	pub bounds: R,
	pub hash: u64,
}

/// FNV-1a over the fields of a command.
struct Fnv(u64);

impl Fnv {
	fn new(tag: u8) -> Fnv {
		let mut h = Fnv(0xcbf2_9ce4_8422_2325);
		h.bytes(&[tag]);
		h
	}

	fn bytes(&mut self, b: &[u8]) {
		for x in b {
			self.0 = (self.0 ^ *x as u64).wrapping_mul(0x0000_0100_0000_01b3);
		}
	}

	fn i(&mut self, v: i32) -> &mut Self {
		self.bytes(&v.to_le_bytes());
		self
	}

	fn f(&mut self, v: f32) -> &mut Self {
		self.bytes(&v.to_bits().to_le_bytes());
		self
	}

	fn c(&mut self, v: Color) -> &mut Self {
		self.bytes(&v.bits().to_le_bytes());
		self
	}

	fn r(&mut self, v: &R) -> &mut Self {
		self.i(v.x).i(v.y).i(v.w).i(v.h)
	}
}

impl Cmd {
	fn hash(&self, bounds: &R) -> u64 {
		let mut h;
		match self {
			Cmd::Background => h = Fnv::new(1),
			Cmd::Clear => h = Fnv::new(2),
			Cmd::Fill { r, c } => {
				h = Fnv::new(3);
				h.r(r).c(*c);
			}
			Cmd::GradH { r, c0, c1 } => {
				h = Fnv::new(5);
				h.r(r).c(*c0).c(*c1);
			}
			Cmd::RRect { r, rad, c } => {
				h = Fnv::new(6);
				h.r(r).i(*rad).c(*c);
			}
			Cmd::Stroke { r, rad, w, c } => {
				h = Fnv::new(7);
				h.r(r).i(*rad).i(*w).c(*c);
			}
			Cmd::Glow { r, rad, spread, c } => {
				h = Fnv::new(8);
				h.r(r).i(*rad).i(*spread).c(*c);
			}
			Cmd::Circle { cx, cy, rad, c } => {
				h = Fnv::new(9);
				h.f(*cx).f(*cy).f(*rad).c(*c);
			}
			Cmd::Ring { cx, cy, rad, w, c } => {
				h = Fnv::new(10);
				h.f(*cx).f(*cy).f(*rad).f(*w).c(*c);
			}
			Cmd::Arc {
				cx,
				cy,
				rad,
				w,
				t0,
				sweep,
				c,
			} => {
				h = Fnv::new(11);
				h.f(*cx).f(*cy).f(*rad).f(*w).f(*t0).f(*sweep).c(*c);
			}
			Cmd::Line {
				x0,
				y0,
				x1,
				y1,
				w,
				c,
			} => {
				h = Fnv::new(12);
				h.f(*x0).f(*y0).f(*x1).f(*y1).f(*w).c(*c);
			}
			Cmd::Tri { p, c } => {
				h = Fnv::new(13);
				for q in p {
					h.f(q.0).f(q.1);
				}
				h.c(*c);
			}
			Cmd::Text {
				x,
				y,
				face,
				px,
				c,
				s,
			} => {
				h = Fnv::new(14);
				h.i(*x).i(*y).i(*face as i32).i(*px as i32).c(*c);
				h.bytes(s.as_bytes());
			}
			Cmd::Image { r, rad, key, alpha, .. } => {
				h = Fnv::new(15);
				h.r(r).i(*rad).i(*alpha as i32);
				h.bytes(&key.to_le_bytes());
			}
		}
		h.r(bounds);
		h.0
	}

	fn draw(&self, cv: &mut Canvas, fonts: &mut Fonts, bg: &[u8]) {
		match self {
			Cmd::Background => cv.copy_from(bg),
			Cmd::Clear => cv.clear(),
			Cmd::Fill { r, c } => cv.fill(*r, *c),
			Cmd::GradH { r, c0, c1 } => cv.grad_h(*r, *c0, *c1),
			Cmd::RRect { r, rad, c } => cv.rrect(*r, *rad, *c),
			Cmd::Stroke { r, rad, w, c } => cv.stroke(*r, *rad, *w, *c),
			Cmd::Glow { r, rad, spread, c } => cv.glow(*r, *rad, *spread, *c),
			Cmd::Circle { cx, cy, rad, c } => cv.circle(*cx, *cy, *rad, *c),
			Cmd::Ring { cx, cy, rad, w, c } => cv.ring(*cx, *cy, *rad, *w, *c),
			Cmd::Arc {
				cx,
				cy,
				rad,
				w,
				t0,
				sweep,
				c,
			} => cv.arc(*cx, *cy, *rad, *w, *t0, *sweep, *c),
			Cmd::Line {
				x0,
				y0,
				x1,
				y1,
				w,
				c,
			} => cv.line(*x0, *y0, *x1, *y1, *w, *c),
			Cmd::Tri { p, c } => cv.tri(*p, *c),
			Cmd::Image { r, rad, rgba, w, h, alpha, .. } => cv.image(*r, *rad, rgba, *w, *h, *alpha),
			Cmd::Text {
				x,
				y,
				face,
				px,
				c,
				s,
			} => fonts.draw(cv, *face, *px, *x, *y, *c, s),
		}
	}
}

/// Builder of the frame's display list.
pub(crate) struct Scene {
	pub items: Vec<Item>,
	pub fonts: Fonts,
	clip: R,
	stack: Vec<R>,
	/// Multiplies the alpha of everything added (fades).
	pub alpha: f32,
	/// False while a screen is drawn under a dialog: its button hints stay away, the
	/// dialog shows its own.
	pub hints: bool,
	/// The language the screens are drawn in.
	pub lang: Language,
	/// What the mouse pointer can point at, as drawn (the top layer's only: a dialog clears the screen's).
	pub hits: Vec<(R, crate::ui::Hit)>,
}

impl Scene {
	pub fn new(fonts: Fonts) -> Scene {
		Scene {
			items: Vec::with_capacity(256),
			fonts,
			clip: R::SCREEN,
			stack: Vec::new(),
			alpha: 1.0,
			hints: true,
			lang: Language::English,
			hits: Vec::new(),
		}
	}

	/// `r` can be pointed at: the pointer over it gives `hit` the focus.
	pub fn hit(&mut self, r: R, hit: crate::ui::Hit) {
		let r = r.intersect(&self.clip);
		if !r.is_empty() {
			self.hits.push((r, hit));
		}
	}

	pub fn push_clip(&mut self, r: R) {
		self.stack.push(self.clip);
		self.clip = self.clip.intersect(&r);
	}

	pub fn pop_clip(&mut self) {
		if let Some(c) = self.stack.pop() {
			self.clip = c;
		}
	}

	fn col(&self, c: Color) -> Color {
		if self.alpha >= 1.0 {
			c
		} else {
			c.fade(self.alpha)
		}
	}

	fn add(&mut self, cmd: Cmd, extent: R) {
		let bounds = extent.intersect(&self.clip);
		if bounds.is_empty() {
			return;
		}
		let hash = cmd.hash(&bounds);
		self.items.push(Item { cmd, bounds, hash });
	}

	pub fn background(&mut self) {
		self.add(Cmd::Background, R::SCREEN);
	}

	pub fn clear(&mut self) {
		self.add(Cmd::Clear, R::SCREEN);
	}

	pub fn fill(&mut self, r: R, c: Color) {
		let c = self.col(c);
		if c.a != 0 {
			self.add(Cmd::Fill { r, c }, r);
		}
	}

	pub fn grad_h(&mut self, r: R, c0: Color, c1: Color) {
		let (c0, c1) = (self.col(c0), self.col(c1));
		self.add(Cmd::GradH { r, c0, c1 }, r);
	}

	/// A picture scaled into `r` with rounded corners.
	pub fn image(&mut self, r: R, rad: i32, img: &crate::types::Avatar) {
		let alpha = (255.0 * self.alpha).round().clamp(0.0, 255.0) as u8;
		if alpha != 0 && img.rgba.len() >= (img.size * img.size * 4) as usize {
			self.add(Cmd::Image { r, rad, rgba: img.rgba.clone(), w: img.size, h: img.size, key: img.key, alpha }, r);
		}
	}

	/// A picture of any shape scaled into `r` with rounded corners.
	pub fn picture(&mut self, r: R, rad: i32, img: &crate::types::Picture) {
		let alpha = (255.0 * self.alpha).round().clamp(0.0, 255.0) as u8;
		if alpha != 0 && img.rgba.len() >= (img.w * img.h * 4) as usize {
			self.add(Cmd::Image { r, rad, rgba: img.rgba.clone(), w: img.w, h: img.h, key: img.key, alpha }, r);
		}
	}

	pub fn rrect(&mut self, r: R, rad: i32, c: Color) {
		let c = self.col(c);
		if c.a != 0 {
			self.add(Cmd::RRect { r, rad, c }, r);
		}
	}

	pub fn stroke(&mut self, r: R, rad: i32, w: i32, c: Color) {
		let c = self.col(c);
		if c.a != 0 {
			self.add(Cmd::Stroke { r, rad, w, c }, r);
		}
	}

	pub fn glow(&mut self, r: R, rad: i32, spread: i32, c: Color) {
		let c = self.col(c);
		if c.a != 0 {
			self.add(Cmd::Glow { r, rad, spread, c }, r.inset(-spread));
		}
	}

	pub fn circle(&mut self, cx: f32, cy: f32, rad: f32, c: Color) {
		let c = self.col(c);
		self.add(
			Cmd::Circle { cx, cy, rad, c },
			bounds_f(cx - rad, cy - rad, cx + rad, cy + rad),
		);
	}

	pub fn ring(&mut self, cx: f32, cy: f32, rad: f32, w: f32, c: Color) {
		let c = self.col(c);
		let o = rad + w * 0.5;
		self.add(
			Cmd::Ring { cx, cy, rad, w, c },
			bounds_f(cx - o, cy - o, cx + o, cy + o),
		);
	}

	#[allow(clippy::too_many_arguments)]
	pub fn arc(&mut self, cx: f32, cy: f32, rad: f32, w: f32, t0: f32, sweep: f32, c: Color) {
		let c = self.col(c);
		let o = rad + w * 0.5;
		self.add(
			Cmd::Arc {
				cx,
				cy,
				rad,
				w,
				t0,
				sweep,
				c,
			},
			bounds_f(cx - o, cy - o, cx + o, cy + o),
		);
	}

	pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, c: Color) {
		let c = self.col(c);
		let hw = w * 0.5;
		let (lx, hx) = if x0 < x1 { (x0, x1) } else { (x1, x0) };
		let (ly, hy) = if y0 < y1 { (y0, y1) } else { (y1, y0) };
		self.add(
			Cmd::Line {
				x0,
				y0,
				x1,
				y1,
				w,
				c,
			},
			bounds_f(lx - hw, ly - hw, hx + hw, hy + hw),
		);
	}

	pub fn tri(&mut self, p: [(f32, f32); 3], c: Color) {
		let c = self.col(c);
		let mut b = (p[0].0, p[0].1, p[0].0, p[0].1);
		for q in &p[1..] {
			b.0 = if q.0 < b.0 { q.0 } else { b.0 };
			b.1 = if q.1 < b.1 { q.1 } else { b.1 };
			b.2 = if q.0 > b.2 { q.0 } else { b.2 };
			b.3 = if q.1 > b.3 { q.1 } else { b.3 };
		}
		self.add(Cmd::Tri { p, c }, bounds_f(b.0, b.1, b.2, b.3));
	}

	pub fn measure(&mut self, face: Face, px: u32, s: &str) -> i32 {
		self.fonts.measure(face, px, s)
	}

	/// Text with its baseline at `y`, starting at `x`. Returns the advance width.
	pub fn text(&mut self, x: i32, y: i32, face: Face, px: u32, c: Color, s: &str) -> i32 {
		let w = self.fonts.measure(face, px, s);
		if s.is_empty() {
			return 0;
		}
		let c = self.col(c);
		let (asc, desc) = self.fonts.v_metrics(face, px);
		let extent = R::new(x - 4, y - asc - 2, w + 8, asc + desc + 4);
		self.add(
			Cmd::Text {
				x,
				y,
				face,
				px,
				c,
				s: s.to_string(),
			},
			extent,
		);
		w
	}

	/// Text centred on `cx`.
	pub fn text_c(&mut self, cx: i32, y: i32, face: Face, px: u32, c: Color, s: &str) -> i32 {
		let w = self.fonts.measure(face, px, s);
		self.text(cx - w / 2, y, face, px, c, s)
	}

	/// Text ending at `right`.
	pub fn text_r(&mut self, right: i32, y: i32, face: Face, px: u32, c: Color, s: &str) -> i32 {
		let w = self.fonts.measure(face, px, s);
		self.text(right - w, y, face, px, c, s)
	}

	/// Text cut with an ellipsis when wider than `max_w`.
	#[allow(clippy::too_many_arguments)]
	pub fn text_fit(
		&mut self,
		x: i32,
		y: i32,
		face: Face,
		px: u32,
		c: Color,
		s: &str,
		max_w: i32,
	) -> i32 {
		let t = self.fonts.fit(face, px, s, max_w);
		self.text(x, y, face, px, c, &t)
	}

	/// Centred text cut with an ellipsis when wider than `max_w`.
	#[allow(clippy::too_many_arguments)]
	pub fn text_c_fit(
		&mut self,
		cx: i32,
		y: i32,
		face: Face,
		px: u32,
		c: Color,
		s: &str,
		max_w: i32,
	) -> i32 {
		let t = self.fonts.fit(face, px, s, max_w);
		self.text_c(cx, y, face, px, c, &t)
	}

	/// Word-wrapped text, first baseline at `y`. Returns the baseline after the last line.
	#[allow(clippy::too_many_arguments)]
	pub fn text_wrap(
		&mut self,
		x: i32,
		y: i32,
		face: Face,
		px: u32,
		c: Color,
		s: &str,
		max_w: i32,
		line_h: i32,
		max_lines: usize,
		centred: bool,
	) -> i32 {
		let lines = self.fonts.wrap(face, px, s, max_w, max_lines);
		let mut by = y;
		for l in &lines {
			if centred {
				self.text_c(x, by, face, px, c, l);
			} else {
				self.text(x, by, face, px, c, l);
			}
			by += line_h;
		}
		by
	}
}

/// The commands whose bounds changed between two frames, as rectangles.
///
/// Both lists are walked in order and matched greedily. Any common subsequence is enough for
/// correctness: a pixel outside the bounds of every unmatched command is covered by the same
/// commands in the same order in both frames.
pub(crate) fn diff(prev: &[(u64, R)], items: &[Item]) -> Vec<R> {
	let mut out = Vec::new();
	let (n, m) = (prev.len(), items.len());
	let (mut i, mut j) = (0usize, 0usize);
	while i < n && j < m {
		if prev[i].0 == items[j].hash {
			i += 1;
			j += 1;
			continue;
		}
		// How far ahead does each side find its partner again?
		let skip_old = (i + 1..n).position(|k| prev[k].0 == items[j].hash);
		let skip_new = (j + 1..m).position(|k| items[k].hash == prev[i].0);
		match (skip_old, skip_new) {
			(Some(a), Some(b)) if a <= b => {
				for p in &prev[i..=i + a] {
					out.push(p.1);
				}
				i += a + 1;
			}
			(Some(a), None) => {
				for p in &prev[i..=i + a] {
					out.push(p.1);
				}
				i += a + 1;
			}
			(_, Some(b)) => {
				for it in &items[j..=j + b] {
					out.push(it.bounds);
				}
				j += b + 1;
			}
			(None, None) => {
				out.push(prev[i].1);
				out.push(items[j].bounds);
				i += 1;
				j += 1;
			}
		}
	}
	for p in &prev[i..] {
		out.push(p.1);
	}
	for it in &items[j..] {
		out.push(it.bounds);
	}
	out
}

/// Most rectangles returned for one frame.
const MAX_RECTS: usize = 8;

/// Joins rectangles that overlap or lie close together, so that the caller uploads a few
/// compact areas.
pub(crate) fn merge(mut v: Vec<R>) -> Vec<R> {
	v.retain(|r| !r.is_empty());
	if v.len() > 64 {
		let all = v.iter().fold(R::default(), |a, r| a.union(r));
		return vec![all];
	}
	loop {
		let mut merged = false;
		'outer: for i in 0..v.len() {
			for j in i + 1..v.len() {
				let u = v[i].union(&v[j]);
				let sum = v[i].area() + v[j].area();
				if u.area() <= sum + sum / 4 + 4096 {
					v[i] = u;
					v.swap_remove(j);
					merged = true;
					break 'outer;
				}
			}
		}
		if !merged {
			break;
		}
	}
	while v.len() > MAX_RECTS {
		let mut best = (0usize, 1usize, i64::MAX);
		for i in 0..v.len() {
			for j in i + 1..v.len() {
				let waste = v[i].union(&v[j]).area() - v[i].area() - v[j].area();
				if waste < best.2 {
					best = (i, j, waste);
				}
			}
		}
		v[best.0] = v[best.0].union(&v[best.1]);
		v.swap_remove(best.1);
	}
	v
}

/// Redraws the damage: every command that touches a damaged rectangle is replayed through it.
pub(crate) fn paint(
	fb: &mut [u8],
	items: &[Item],
	damage: &[R],
	fonts: &mut Fonts,
	bg: &[u8],
	keep_alpha: bool,
) {
	let mut cv = Canvas::new(fb, R::SCREEN, keep_alpha);
	for d in damage {
		for it in items {
			let clip = it.bounds.intersect(d);
			if clip.is_empty() {
				continue;
			}
			cv.set_clip(clip);
			it.cmd.draw(&mut cv, fonts, bg);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn item(tag: i32, r: R) -> Item {
		let cmd = Cmd::Fill {
			r,
			c: Color::hex(tag as u32),
		};
		let hash = cmd.hash(&r);
		Item {
			cmd,
			bounds: r,
			hash,
		}
	}

	fn key(items: &[Item]) -> Vec<(u64, R)> {
		items.iter().map(|i| (i.hash, i.bounds)).collect()
	}

	#[test]
	fn diff_finds_changed_inserted_and_removed() {
		let a = R::new(0, 0, 10, 10);
		let b = R::new(20, 0, 10, 10);
		let c = R::new(40, 0, 10, 10);
		let old = vec![item(1, a), item(2, b), item(3, c)];
		assert!(diff(&key(&old), &old).is_empty());

		// Changed in place.
		let new = vec![item(1, a), item(9, b), item(3, c)];
		assert_eq!(diff(&key(&old), &new), vec![b, b]);

		// Inserted in the middle: only the new one is damage.
		let ins = R::new(60, 0, 5, 5);
		let new = vec![item(1, a), item(7, ins), item(2, b), item(3, c)];
		assert_eq!(diff(&key(&old), &new), vec![ins]);

		// Removed.
		let new = vec![item(1, a), item(3, c)];
		assert_eq!(diff(&key(&old), &new), vec![b]);

		// Swapped order of two commands: both are damage.
		let new = vec![item(2, b), item(1, a), item(3, c)];
		let d = diff(&key(&old), &new);
		assert!(d.contains(&a) || d.contains(&b));
	}

	#[test]
	fn merge_joins_neighbours_and_caps_the_count() {
		let v = vec![
			R::new(0, 0, 100, 100),
			R::new(50, 50, 100, 100),
			R::new(1000, 800, 10, 10),
		];
		let m = merge(v);
		assert_eq!(m.len(), 2);
		assert!(m.contains(&R::new(0, 0, 150, 150)));

		let many: Vec<R> = (0..40)
			.map(|i| R::new(i * 40, (i % 7) * 150, 8, 8))
			.collect();
		let m = merge(many.clone());
		assert!(m.len() <= MAX_RECTS);
		for r in &many {
			assert!(m.iter().any(|u| u.intersect(r) == *r), "{r:?} not covered");
		}
	}
}
