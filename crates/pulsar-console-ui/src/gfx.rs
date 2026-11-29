//! Software rasteriser: solid and blended spans, rounded rectangles with anti-aliased
//! corners, gradients, soft glows, circles, rings, arcs, lines and glyph bitmaps.
//!
//! Coverage is computed from absolute pixel centres, so a shape drawn through a small clip
//! rectangle produces exactly the pixels it would produce in a full redraw. The dirty
//! rectangle logic depends on that.
//!
//! No float function here may need libm (`sin`, `floor`, ...): `sqrt` compiles to an
//! instruction, everything else is done by hand.

use crate::types::{HEIGHT, WIDTH};

pub(crate) const SW: i32 = WIDTH as i32;
pub(crate) const SH: i32 = HEIGHT as i32;
const STRIDE: usize = WIDTH as usize * 4;

/// Straight-alpha sRGB colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Color {
	pub r: u8,
	pub g: u8,
	pub b: u8,
	pub a: u8,
}

impl Color {
	pub const fn hex(rgb: u32) -> Color {
		Color {
			r: (rgb >> 16) as u8,
			g: (rgb >> 8) as u8,
			b: rgb as u8,
			a: 255,
		}
	}

	pub const fn a(self, a: u8) -> Color {
		Color {
			r: self.r,
			g: self.g,
			b: self.b,
			a,
		}
	}

	/// Multiplies the alpha by `f` (0..=1).
	pub fn fade(self, f: f32) -> Color {
		let a = self.a as f32 * clamp01(f) + 0.5;
		Color {
			r: self.r,
			g: self.g,
			b: self.b,
			a: a as u8,
		}
	}

	pub fn mix(self, o: Color, t: f32) -> Color {
		let t = clamp01(t);
		let l = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t + 0.5) as u8;
		Color {
			r: l(self.r, o.r),
			g: l(self.g, o.g),
			b: l(self.b, o.b),
			a: l(self.a, o.a),
		}
	}

	pub fn bits(self) -> u32 {
		u32::from_le_bytes([self.r, self.g, self.b, self.a])
	}
}

/// Integer rectangle; may lie partly outside the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct R {
	pub x: i32,
	pub y: i32,
	pub w: i32,
	pub h: i32,
}

impl R {
	pub const SCREEN: R = R {
		x: 0,
		y: 0,
		w: SW,
		h: SH,
	};

	pub const fn new(x: i32, y: i32, w: i32, h: i32) -> R {
		R { x, y, w, h }
	}

	pub fn right(&self) -> i32 {
		self.x + self.w
	}

	pub fn bottom(&self) -> i32 {
		self.y + self.h
	}

	pub fn cx(&self) -> i32 {
		self.x + self.w / 2
	}

	pub fn cy(&self) -> i32 {
		self.y + self.h / 2
	}

	pub fn is_empty(&self) -> bool {
		self.w <= 0 || self.h <= 0
	}

	pub fn area(&self) -> i64 {
		if self.is_empty() {
			0
		} else {
			self.w as i64 * self.h as i64
		}
	}

	pub fn intersect(&self, o: &R) -> R {
		let x0 = self.x.max(o.x);
		let y0 = self.y.max(o.y);
		let x1 = self.right().min(o.right());
		let y1 = self.bottom().min(o.bottom());
		if x1 <= x0 || y1 <= y0 {
			R::default()
		} else {
			R::new(x0, y0, x1 - x0, y1 - y0)
		}
	}

	pub fn intersects(&self, o: &R) -> bool {
		!self.is_empty()
			&& !o.is_empty()
			&& self.x < o.right()
			&& o.x < self.right()
			&& self.y < o.bottom()
			&& o.y < self.bottom()
	}

	pub fn union(&self, o: &R) -> R {
		if self.is_empty() {
			return *o;
		}
		if o.is_empty() {
			return *self;
		}
		let x0 = self.x.min(o.x);
		let y0 = self.y.min(o.y);
		let x1 = self.right().max(o.right());
		let y1 = self.bottom().max(o.bottom());
		R::new(x0, y0, x1 - x0, y1 - y0)
	}

	/// Shrinks by `d` on every side (negative grows).
	pub fn inset(&self, d: i32) -> R {
		R::new(self.x + d, self.y + d, self.w - 2 * d, self.h - 2 * d)
	}
}

#[inline]
pub(crate) fn clamp01(v: f32) -> f32 {
	v.clamp(0.0, 1.0)
}

#[inline]
pub(crate) fn floor_i(v: f32) -> i32 {
	let i = v as i32;
	if (i as f32) > v {
		i - 1
	} else {
		i
	}
}

#[inline]
pub(crate) fn ceil_i(v: f32) -> i32 {
	let i = v as i32;
	if (i as f32) < v {
		i + 1
	} else {
		i
	}
}

#[inline]
pub(crate) fn round_i(v: f32) -> i32 {
	floor_i(v + 0.5)
}

#[inline]
fn abs(v: f32) -> f32 {
	if v < 0.0 {
		-v
	} else {
		v
	}
}

/// Sine of an angle given in turns (1.0 = full circle). Polynomial, no libm.
pub(crate) fn sin_turns(t: f32) -> f32 {
	let t = t - floor_i(t) as f32;
	let (x, sign) = if t < 0.25 {
		(t, 1.0)
	} else if t < 0.5 {
		(0.5 - t, 1.0)
	} else if t < 0.75 {
		(t - 0.5, -1.0)
	} else {
		(1.0 - t, -1.0)
	};
	let a = x * core::f32::consts::TAU;
	let a2 = a * a;
	let s = a * (1.0 - a2 / 6.0 * (1.0 - a2 / 20.0 * (1.0 - a2 / 42.0 * (1.0 - a2 / 72.0))));
	s * sign
}

pub(crate) fn cos_turns(t: f32) -> f32 {
	sin_turns(t + 0.25)
}

/// Exact `v / 255` (rounded) for `v <= 255 * 255`.
#[inline(always)]
fn div255(v: u32) -> u32 {
	let v = v + 128;
	(v + (v >> 8)) >> 8
}

/// Source-over of colour `c` with effective alpha `a` (1..=255) onto one RGBA pixel.
/// `keep_alpha`: the destination carries straight alpha (overlay mode); otherwise it is
/// opaque and stays opaque.
#[inline(always)]
fn blend(d: &mut [u8; 4], c: Color, a: u32, keep_alpha: bool) {
	if !keep_alpha || d[3] == 255 {
		let ia = 255 - a;
		d[0] = div255(d[0] as u32 * ia + c.r as u32 * a) as u8;
		d[1] = div255(d[1] as u32 * ia + c.g as u32 * a) as u8;
		d[2] = div255(d[2] as u32 * ia + c.b as u32 * a) as u8;
		d[3] = 255;
	} else if d[3] == 0 {
		d[0] = c.r;
		d[1] = c.g;
		d[2] = c.b;
		d[3] = a as u8;
	} else {
		let keep = div255(d[3] as u32 * (255 - a));
		let oa = a + keep;
		let half = oa / 2;
		d[0] = ((c.r as u32 * a + d[0] as u32 * keep + half) / oa) as u8;
		d[1] = ((c.g as u32 * a + d[1] as u32 * keep + half) / oa) as u8;
		d[2] = ((c.b as u32 * a + d[2] as u32 * keep + half) / oa) as u8;
		d[3] = oa as u8;
	}
}

/// Signed distance from a point to a rounded box (negative inside).
#[inline]
fn sd_rbox(px: f32, py: f32, r: &R, rad: f32) -> f32 {
	let hw = r.w as f32 * 0.5;
	let hh = r.h as f32 * 0.5;
	let qx = abs(px - (r.x as f32 + hw)) - (hw - rad);
	let qy = abs(py - (r.y as f32 + hh)) - (hh - rad);
	if qx > 0.0 && qy > 0.0 {
		(qx * qx + qy * qy).sqrt() - rad
	} else if qx > qy {
		qx - rad
	} else {
		qy - rad
	}
}

/// A drawing target with a clip rectangle.
pub(crate) struct Canvas<'a> {
	fb: &'a mut [u8],
	clip: R,
	keep_alpha: bool,
}

impl<'a> Canvas<'a> {
	/// `fb` must hold `WIDTH * HEIGHT * 4` bytes. `clip` is cut to the screen.
	pub fn new(fb: &'a mut [u8], clip: R, keep_alpha: bool) -> Canvas<'a> {
		Canvas {
			fb,
			clip: clip.intersect(&R::SCREEN),
			keep_alpha,
		}
	}

	pub fn set_clip(&mut self, clip: R) {
		self.clip = clip.intersect(&R::SCREEN);
	}

	#[inline(always)]
	fn off(x: i32, y: i32) -> usize {
		y as usize * STRIDE + x as usize * 4
	}

	/// Copies the clip area from another full-size RGBA image.
	pub fn copy_from(&mut self, src: &[u8]) {
		let c = self.clip;
		for y in c.y..c.bottom() {
			let (a, b) = (Self::off(c.x, y), Self::off(c.right(), y));
			self.fb[a..b].copy_from_slice(&src[a..b]);
		}
	}

	/// Sets the clip area to transparent black.
	pub fn clear(&mut self) {
		let c = self.clip;
		for y in c.y..c.bottom() {
			let (a, b) = (Self::off(c.x, y), Self::off(c.right(), y));
			self.fb[a..b].fill(0);
		}
	}

	/// One horizontal run `[x0, x1)` on row `y` with coverage `cov` (0..=255).
	#[inline]
	fn span(&mut self, y: i32, x0: i32, x1: i32, c: Color, cov: u32) {
		let cl = self.clip;
		if y < cl.y || y >= cl.bottom() {
			return;
		}
		let x0 = x0.max(cl.x);
		let x1 = x1.min(cl.right());
		if x0 >= x1 {
			return;
		}
		let a = div255(c.a as u32 * cov);
		if a == 0 {
			return;
		}
		let row = &mut self.fb[Self::off(x0, y)..Self::off(x1, y)];
		if a == 255 {
			let px = [c.r, c.g, c.b, 255];
			for d in row.as_chunks_mut::<4>().0 {
				*d = px;
			}
		} else if !self.keep_alpha {
			let ia = 255 - a;
			let (pr, pg, pb) = (c.r as u32 * a, c.g as u32 * a, c.b as u32 * a);
			for d in row.as_chunks_mut::<4>().0 {
				d[0] = div255(d[0] as u32 * ia + pr) as u8;
				d[1] = div255(d[1] as u32 * ia + pg) as u8;
				d[2] = div255(d[2] as u32 * ia + pb) as u8;
				d[3] = 255;
			}
		} else {
			for d in row.as_chunks_mut::<4>().0 {
				blend(d, c, a, true);
			}
		}
	}

	pub fn fill(&mut self, r: R, c: Color) {
		let b = r.intersect(&self.clip);
		for y in b.y..b.bottom() {
			self.span(y, b.x, b.right(), c, 255);
		}
	}

	/// Per-pixel coverage shader over `bounds`. `f` gets the pixel centre and returns the
	/// coverage (values above 1 are clamped, values at or below 0 skip the pixel).
	fn raster<F: Fn(f32, f32) -> f32>(&mut self, bounds: R, c: Color, f: F) {
		let b = bounds.intersect(&self.clip);
		if b.is_empty() || c.a == 0 {
			return;
		}
		let keep = self.keep_alpha;
		let ca = c.a as f32;
		for y in b.y..b.bottom() {
			let py = y as f32 + 0.5;
			let row = &mut self.fb[Self::off(b.x, y)..Self::off(b.right(), y)];
			let mut px = b.x as f32 + 0.5;
			for d in row.as_chunks_mut::<4>().0 {
				let cov = f(px, py);
				px += 1.0;
				if cov <= 0.0 {
					continue;
				}
				let a = (ca * if cov > 1.0 { 1.0 } else { cov } + 0.5) as u32;
				if a == 0 {
					continue;
				}
				if a == 255 && !keep {
					d[0] = c.r;
					d[1] = c.g;
					d[2] = c.b;
					d[3] = 255;
				} else {
					blend(d, c, a, keep);
				}
			}
		}
	}

	/// A `pw` x `ph` RGBA picture scaled into `r` (nearest pixel), its corners rounded by `rad`, faded by `alpha`.
	pub fn image(&mut self, r: R, rad: i32, rgba: &[u8], pw: u32, ph: u32, alpha: u8) {
		let b = r.intersect(&self.clip);
		if b.is_empty() || pw == 0 || ph == 0 || r.w <= 0 || r.h <= 0 || rgba.len() < (pw * ph * 4) as usize {
			return;
		}
		let rad = rad.min(r.w / 2).min(r.h / 2).max(0) as f32;
		let keep = self.keep_alpha;
		for y in b.y..b.bottom() {
			let sy = (((y - r.y) as u32 * ph) / r.h as u32).min(ph - 1);
			let py = y as f32 + 0.5;
			let row = &mut self.fb[Self::off(b.x, y)..Self::off(b.right(), y)];
			for (i, d) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
				let x = b.x + i as i32;
				let cov = (0.5 - sd_rbox(x as f32 + 0.5, py, &r, rad)).clamp(0.0, 1.0);
				if cov <= 0.0 {
					continue;
				}
				let sx = (((x - r.x) as u32 * pw) / r.w as u32).min(pw - 1);
				let o = ((sy * pw + sx) * 4) as usize;
				let c = Color { r: rgba[o], g: rgba[o + 1], b: rgba[o + 2], a: 255 };
				let a = (rgba[o + 3] as f32 * cov * alpha as f32 / 255.0 + 0.5) as u32;
				if a == 0 {
					continue;
				}
				if a >= 255 && !keep {
					*d = [c.r, c.g, c.b, 255];
				} else {
					blend(d, c, a.min(255), keep);
				}
			}
		}
	}

	/// Filled rounded rectangle.
	pub fn rrect(&mut self, r: R, rad: i32, c: Color) {
		if !r.intersects(&self.clip) {
			return;
		}
		let rad = rad.min(r.w / 2).min(r.h / 2).max(0);
		if rad == 0 {
			self.fill(r, c);
			return;
		}
		self.fill(R::new(r.x, r.y + rad, r.w, r.h - 2 * rad), c);
		self.fill(R::new(r.x + rad, r.y, r.w - 2 * rad, rad), c);
		self.fill(R::new(r.x + rad, r.bottom() - rad, r.w - 2 * rad, rad), c);
		let rf = rad as f32;
		for (bx, by) in self.corners(&r, rad) {
			self.raster(R::new(bx, by, rad, rad), c, |px, py| {
				0.5 - sd_rbox(px, py, &r, rf)
			});
		}
	}

	fn corners(&self, r: &R, k: i32) -> [(i32, i32); 4] {
		[
			(r.x, r.y),
			(r.right() - k, r.y),
			(r.x, r.bottom() - k),
			(r.right() - k, r.bottom() - k),
		]
	}

	/// Outline of a rounded rectangle, `w` pixels wide, inside `r`.
	pub fn stroke(&mut self, r: R, rad: i32, w: i32, c: Color) {
		if !r.intersects(&self.clip) {
			return;
		}
		let rad = rad.min(r.w / 2).min(r.h / 2).max(0);
		let w = w.min(r.w / 2).min(r.h / 2);
		if w <= 0 {
			return;
		}
		let k = rad.max(w);
		self.fill(R::new(r.x + k, r.y, r.w - 2 * k, w), c);
		self.fill(R::new(r.x + k, r.bottom() - w, r.w - 2 * k, w), c);
		self.fill(R::new(r.x, r.y + k, w, r.h - 2 * k), c);
		self.fill(R::new(r.right() - w, r.y + k, w, r.h - 2 * k), c);
		let inner = r.inset(w);
		let (orad, irad) = (rad as f32, (rad - w).max(0) as f32);
		for (bx, by) in self.corners(&r, k) {
			self.raster(R::new(bx, by, k, k), c, |px, py| {
				let o = clamp01(0.5 - sd_rbox(px, py, &r, orad));
				let i = clamp01(0.5 - sd_rbox(px, py, &inner, irad));
				o - i
			});
		}
	}

	/// Soft light (or shadow) outside a rounded rectangle, fading to nothing `spread`
	/// pixels away. Nothing is drawn inside the rectangle.
	pub fn glow(&mut self, r: R, rad: i32, spread: i32, c: Color) {
		let outer = r.inset(-spread);
		if !outer.intersects(&self.clip) || spread <= 0 {
			return;
		}
		let rad = rad.min(r.w / 2).min(r.h / 2).max(0);
		let rf = rad as f32;
		let inv = 1.0 / spread as f32;
		let f = |px: f32, py: f32| {
			let d = sd_rbox(px, py, &r, rf);
			if d <= -0.5 {
				return 0.0;
			}
			let t = 1.0 - d * inv;
			if t <= 0.0 {
				0.0
			} else {
				clamp01(d + 0.5) * t * t
			}
		};
		let k = rad.max(1);
		let mid_h = r.h - 2 * k;
		self.raster(R::new(outer.x, outer.y, outer.w, spread + k), c, f);
		self.raster(R::new(outer.x, r.bottom() - k, outer.w, spread + k), c, f);
		self.raster(R::new(outer.x, r.y + k, spread + k, mid_h), c, f);
		self.raster(R::new(r.right() - k, r.y + k, spread + k, mid_h), c, f);
	}

	/// Horizontal gradient (left `c0`, right `c1`).
	pub fn grad_h(&mut self, r: R, c0: Color, c1: Color) {
		let b = r.intersect(&self.clip);
		if b.is_empty() {
			return;
		}
		let keep = self.keep_alpha;
		let cols: Vec<Color> = (b.x..b.right())
			.map(|x| c0.mix(c1, ((x - r.x) as f32 + 0.5) / r.w as f32))
			.collect();
		for y in b.y..b.bottom() {
			let row = &mut self.fb[Self::off(b.x, y)..Self::off(b.right(), y)];
			for (d, c) in row.as_chunks_mut::<4>().0.iter_mut().zip(cols.iter()) {
				if c.a != 0 {
					blend(d, *c, c.a as u32, keep);
				}
			}
		}
	}

	pub fn circle(&mut self, cx: f32, cy: f32, rad: f32, c: Color) {
		let b = bounds_f(cx - rad, cy - rad, cx + rad, cy + rad);
		self.raster(b, c, |px, py| {
			let (dx, dy) = (px - cx, py - cy);
			rad - (dx * dx + dy * dy).sqrt() + 0.5
		});
	}

	/// Circle outline centred on radius `rad`, `w` pixels wide.
	pub fn ring(&mut self, cx: f32, cy: f32, rad: f32, w: f32, c: Color) {
		let o = rad + w * 0.5;
		let b = bounds_f(cx - o, cy - o, cx + o, cy + o);
		self.raster(b, c, |px, py| {
			let (dx, dy) = (px - cx, py - cy);
			w * 0.5 - abs((dx * dx + dy * dy).sqrt() - rad) + 0.5
		});
	}

	/// Part of a ring from angle `t0` over `sweep` turns (clockwise on screen, 0 = right),
	/// with round ends. `sweep` is in 0..=1.
	#[allow(clippy::too_many_arguments)]
	pub fn arc(&mut self, cx: f32, cy: f32, rad: f32, w: f32, t0: f32, sweep: f32, c: Color) {
		let sweep = clamp01(sweep);
		if sweep >= 0.999 {
			self.ring(cx, cy, rad, w, c);
			return;
		}
		let o = rad + w * 0.5;
		let b = bounds_f(cx - o, cy - o, cx + o, cy + o);
		let (ax, ay) = (cos_turns(t0), sin_turns(t0));
		let (bx, by) = (cos_turns(t0 + sweep), sin_turns(t0 + sweep));
		let hw = w * 0.5;
		let wide = sweep > 0.5;
		self.raster(b, c, |px, py| {
			let (dx, dy) = (px - cx, py - cy);
			let dist = (dx * dx + dy * dy).sqrt();
			let band = hw - abs(dist - rad) + 0.5;
			let mut cov = 0.0;
			if band > 0.0 {
				// Inside the wedge from a to b (clockwise with y down)?
				let after_a = ax * dy - ay * dx >= 0.0;
				let before_b = dx * by - dy * bx >= 0.0;
				let inside = if wide {
					after_a || before_b
				} else {
					after_a && before_b
				};
				if inside {
					cov = band;
				}
			}
			// Round caps.
			for (ex, ey) in [
				(cx + ax * rad, cy + ay * rad),
				(cx + bx * rad, cy + by * rad),
			] {
				let (qx, qy) = (px - ex, py - ey);
				let cap = hw - (qx * qx + qy * qy).sqrt() + 0.5;
				if cap > cov {
					cov = cap;
				}
			}
			cov
		});
	}

	/// Line segment with round ends, `w` pixels wide.
	pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, c: Color) {
		let hw = w * 0.5;
		let b = bounds_f(
			min(x0, x1) - hw,
			min(y0, y1) - hw,
			max(x0, x1) + hw,
			max(y0, y1) + hw,
		);
		let (vx, vy) = (x1 - x0, y1 - y0);
		let len2 = vx * vx + vy * vy;
		let inv = if len2 > 0.0 { 1.0 / len2 } else { 0.0 };
		self.raster(b, c, |px, py| {
			let (wx, wy) = (px - x0, py - y0);
			let t = clamp01((wx * vx + wy * vy) * inv);
			let (dx, dy) = (wx - vx * t, wy - vy * t);
			hw - (dx * dx + dy * dy).sqrt() + 0.5
		});
	}

	/// Filled triangle.
	pub fn tri(&mut self, p: [(f32, f32); 3], c: Color) {
		let b = bounds_f(
			min(p[0].0, min(p[1].0, p[2].0)),
			min(p[0].1, min(p[1].1, p[2].1)),
			max(p[0].0, max(p[1].0, p[2].0)),
			max(p[0].1, max(p[1].1, p[2].1)),
		);
		// Edge normals pointing inside, whatever the winding.
		let area = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[1].1 - p[0].1) * (p[2].0 - p[0].0);
		let s = if area < 0.0 { -1.0 } else { 1.0 };
		let mut e = [(0.0f32, 0.0f32, 0.0f32); 3];
		for i in 0..3 {
			let (a, bb) = (p[i], p[(i + 1) % 3]);
			let (dx, dy) = (bb.0 - a.0, bb.1 - a.1);
			let len = (dx * dx + dy * dy).sqrt();
			if len <= 0.0 {
				return;
			}
			let (nx, ny) = (-dy / len * s, dx / len * s);
			e[i] = (nx, ny, -(nx * a.0 + ny * a.1));
		}
		self.raster(b, c, |px, py| {
			let d0 = e[0].0 * px + e[0].1 * py + e[0].2;
			let d1 = e[1].0 * px + e[1].1 * py + e[1].2;
			let d2 = e[2].0 * px + e[2].1 * py + e[2].2;
			min(d0, min(d1, d2)) + 0.5
		});
	}

	/// Blends an 8-bit coverage bitmap (a glyph) in colour `c`.
	pub fn glyph(&mut self, gx: i32, gy: i32, gw: i32, gh: i32, bm: &[u8], c: Color) {
		let b = R::new(gx, gy, gw, gh).intersect(&self.clip);
		if b.is_empty() || c.a == 0 {
			return;
		}
		let keep = self.keep_alpha;
		let ca = c.a as u32;
		for y in b.y..b.bottom() {
			let s0 = ((y - gy) * gw + (b.x - gx)) as usize;
			let src = &bm[s0..s0 + b.w as usize];
			let row = &mut self.fb[Self::off(b.x, y)..Self::off(b.right(), y)];
			for (d, &cv) in row.as_chunks_mut::<4>().0.iter_mut().zip(src) {
				if cv == 0 {
					continue;
				}
				let a = div255(ca * cv as u32);
				if a != 0 {
					blend(d, c, a, keep);
				}
			}
		}
	}
}

#[inline]
fn min(a: f32, b: f32) -> f32 {
	if a < b {
		a
	} else {
		b
	}
}

#[inline]
fn max(a: f32, b: f32) -> f32 {
	if a > b {
		a
	} else {
		b
	}
}

/// Integer bounds of a float box, one pixel of slack for the anti-aliased edge.
pub(crate) fn bounds_f(x0: f32, y0: f32, x1: f32, y1: f32) -> R {
	let (ix0, iy0) = (floor_i(x0) - 1, floor_i(y0) - 1);
	let (ix1, iy1) = (ceil_i(x1) + 1, ceil_i(y1) + 1);
	R::new(ix0, iy0, ix1 - ix0, iy1 - iy0)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn trig_matches_std() {
		for i in 0..=1000 {
			let t = i as f32 / 250.0 - 2.0;
			let a = t * core::f32::consts::TAU;
			assert!((sin_turns(t) - a.sin()).abs() < 2e-4, "sin {t}");
			assert!((cos_turns(t) - a.cos()).abs() < 2e-4, "cos {t}");
		}
	}

	#[test]
	fn rounding_helpers() {
		assert_eq!(floor_i(-0.5), -1);
		assert_eq!(floor_i(1.9), 1);
		assert_eq!(ceil_i(1.1), 2);
		assert_eq!(ceil_i(-1.1), -1);
		assert_eq!(round_i(2.5), 3);
		for v in 0..=255 * 255u32 {
			assert_eq!(div255(v), (v + 127) / 255);
		}
	}

	#[test]
	fn clipped_draw_equals_full_draw() {
		let n = (WIDTH * HEIGHT * 4) as usize;
		let mut full = vec![0u8; n];
		let mut part = vec![0u8; n];
		let draw = |cv: &mut Canvas| {
			cv.fill(R::SCREEN, Color::hex(0x101010));
			cv.rrect(R::new(100, 100, 300, 200), 24, Color::hex(0x4d60e8).a(200));
			cv.stroke(R::new(90, 90, 320, 220), 30, 4, Color::hex(0xffffff));
			cv.glow(
				R::new(90, 90, 320, 220),
				30,
				24,
				Color::hex(0x4d60e8).a(120),
			);
			cv.arc(600.0, 300.0, 40.0, 8.0, 0.1, 0.7, Color::hex(0xffffff));
			cv.line(500.0, 100.0, 560.0, 180.0, 5.0, Color::hex(0xff0000));
			cv.tri(
				[(700.0, 100.0), (760.0, 130.0), (700.0, 160.0)],
				Color::hex(0x00ff00),
			);
		};
		draw(&mut Canvas::new(&mut full, R::SCREEN, false));
		// The same scene drawn in tiles must give the same pixels.
		for ty in 0..8 {
			for tx in 0..8 {
				let clip = R::new(tx * 113, ty * 61, 113, 61);
				draw(&mut Canvas::new(&mut part, clip, false));
			}
		}
		let area = R::new(0, 0, 8 * 113, 8 * 61);
		for y in area.y..area.bottom() {
			let (a, b) = (Canvas::off(0, y), Canvas::off(area.right(), y));
			assert!(full[a..b] == part[a..b], "row {y} differs");
		}
	}

	#[test]
	fn overlay_alpha_is_straight() {
		let n = (WIDTH * HEIGHT * 4) as usize;
		let mut fb = vec![0u8; n];
		let mut cv = Canvas::new(&mut fb, R::SCREEN, true);
		cv.fill(R::new(0, 0, 10, 10), Color::hex(0x204060).a(128));
		cv.fill(R::new(0, 0, 10, 10), Color::hex(0xffffff).a(255));
		cv.fill(R::new(20, 0, 10, 10), Color::hex(0x204060).a(128));
		assert_eq!(&fb[0..4], &[255, 255, 255, 255]);
		assert_eq!(&fb[80..84], &[0x20, 0x40, 0x60, 128]);
		assert_eq!(&fb[40 * 4..40 * 4 + 4], &[0, 0, 0, 0]);
	}
}
