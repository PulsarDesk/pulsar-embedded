/* Pixels into the console's scan-out buffer (see convert.h). GPL-3.0-or-later. */
#include "convert.h"

#include <string.h>

#if defined(__SSSE3__)
#include <immintrin.h>
#define HAVE_SIMD 1
#else
#define HAVE_SIMD 0
#endif

enum { BLOCK = 128, BLOCK_BYTES = 65536, MICRO = 8, MICRO_BYTES = 256 };

size_t tiled_size(uint32_t width, uint32_t height)
{
	return (size_t)((width + BLOCK - 1) / BLOCK) * ((height + BLOCK - 1) / BLOCK) * BLOCK_BYTES;
}

/* Byte offset of a micro tile inside its block, from its column and row (0..15 each). With x3..x6 and y3..y6 the
 * tile's coordinate bits: bit 8 = x3^y3, 9 = x4^y4, 10 = x6^y5, 11 = x5^y6, 12 = y3, 13 = x4, 14 = y6, 15 = x6. */
static uint32_t micro_offset(uint32_t mx, uint32_t my)
{
	const uint32_t x3 = mx & 1, x4 = (mx >> 1) & 1, x5 = (mx >> 2) & 1, x6 = (mx >> 3) & 1;
	const uint32_t y3 = my & 1, y4 = (my >> 1) & 1, y5 = (my >> 2) & 1, y6 = (my >> 3) & 1;
	return ((x3 ^ y3) << 8) | ((x4 ^ y4) << 9) | ((x6 ^ y5) << 10) | ((x5 ^ y6) << 11) | (y3 << 12) | (x4 << 13) |
	       (y6 << 14) | (x6 << 15);
}

size_t tiled_offset(uint32_t x, uint32_t y, uint32_t width)
{
	const size_t block = (size_t)(y >> 7) * ((width + BLOCK - 1) / BLOCK) + (x >> 7);
	/* Inside a micro tile: bits 2-3 = x0-x1, bits 4-6 = y0-y2, bit 7 = x2. */
	const uint32_t inner = ((x & 3) << 2) | ((y & 7) << 4) | (((x >> 2) & 1) << 7);
	return block * BLOCK_BYTES + micro_offset((x >> 3) & 15, (y >> 3) & 15) + inner;
}

static uint16_t micro_table[16][16];
static int micro_ready;

static void micro_init(void)
{
	if (micro_ready) return;
	for (uint32_t my = 0; my < 16; my++)
		for (uint32_t mx = 0; mx < 16; mx++) micro_table[my][mx] = (uint16_t)(micro_offset(mx, my) >> 8);
	micro_ready = 1;
}

/* Where the micro tile holding pixel column `x` (a multiple of 8) of micro-tile row `ty` starts. */
static inline uint8_t *micro_at(uint8_t *tiled, uint32_t blocks_per_row, uint32_t x, uint32_t ty)
{
	const size_t block = (size_t)(ty >> 4) * blocks_per_row + (x >> 7);
	return tiled + block * BLOCK_BYTES + ((size_t)micro_table[ty & 15][(x >> 3) & 15] << 8);
}

/* 16 bytes (4 pixels) to their place: non-temporal where available. `dst` is 16-byte aligned. */
static inline void store16(uint8_t *dst, const uint8_t *src)
{
#if HAVE_SIMD
	_mm_stream_si128((__m128i *)dst, _mm_loadu_si128((const __m128i *)src));
#else
	memcpy(dst, src, 16);
#endif
}

void tiled_flush(void)
{
#if HAVE_SIMD
	_mm_sfence();
	_mm_mfence();
#endif
}

void tiled_blit_rgba(uint8_t *tiled, uint32_t width, uint32_t height, const uint8_t *linear, size_t stride, uint32_t x,
                     uint32_t y, uint32_t w, uint32_t h)
{
	micro_init();
	if (!w || !h || x >= width || y >= height) return;
	if (x + w > width) w = width - x;
	if (y + h > height) h = height - y;
	const uint32_t x0 = x & ~7u, x1 = (x + w + 7) & ~7u, y0 = y & ~7u, y1 = (y + h + 7) & ~7u;
	const uint32_t blocks_per_row = (width + BLOCK - 1) / BLOCK;
	for (uint32_t ty = y0 >> 3; ty < y1 >> 3; ty++) {
		for (uint32_t tx = x0; tx < x1 && tx < width; tx += 8) {
			uint8_t *tile = micro_at(tiled, blocks_per_row, tx, ty);
			for (uint32_t r = 0; r < 8; r++) {
				const uint32_t row = ty * 8 + r;
				if (row >= height) break;
				const uint8_t *src = linear + (size_t)row * stride + (size_t)tx * 4;
				store16(tile + r * 16, src);
				store16(tile + 128 + r * 16, src + 16);
			}
		}
	}
}

/* --- 4:2:0 to RGBA, BT.709 limited range ------------------------------------------------------------------ */

static inline uint8_t clamp8(int v) { return v < 0 ? 0 : v > 255 ? 255 : (uint8_t)v; }

/* One pixel, the same fixed-point arithmetic as the vector code (products rounded to 1/512, see below). */
static inline void yuv_pixel(uint8_t *out, int yv, int u, int v)
{
	const int c = (yv - 16) * 64, d = (u - 128) * 64, e = (v - 128) * 64;
#define MULHRS(a, k) ((((a) * (k)) + 0x4000) >> 15)
	const int luma = MULHRS(c, 596);
	out[0] = clamp8(luma + MULHRS(e, 918));
	out[1] = clamp8(luma - MULHRS(d, 109) - MULHRS(e, 273));
	out[2] = clamp8(luma + MULHRS(d, 1081));
	out[3] = 255;
#undef MULHRS
}

static inline void blend_pixel(uint8_t *px, const uint8_t *over)
{
	const unsigned a = over[3];
	if (a == 0) return;
	if (a == 255) {
		memcpy(px, over, 4);
		return;
	}
	for (int i = 0; i < 3; i++) {
		const unsigned v = over[i] * a + px[i] * (255 - a) + 128;
		px[i] = (uint8_t)((v + (v >> 8)) >> 8);
	}
	px[3] = 255;
}

#if HAVE_SIMD
/* Eight pixels of one row: 8 luma bytes, 4 CbCr pairs. Coefficients in 1/512: 1.164, 1.793, 0.213, 0.533, 2.112. */
static inline void yuv8(const uint8_t *luma, const uint8_t *chroma, __m128i *lo, __m128i *hi)
{
	const __m128i zero = _mm_setzero_si128();
	const __m128i cbcr = _mm_loadl_epi64((const __m128i *)chroma);
	const __m128i cb = _mm_shuffle_epi8(cbcr, _mm_setr_epi8(0, -1, 0, -1, 2, -1, 2, -1, 4, -1, 4, -1, 6, -1, 6, -1));
	const __m128i cr = _mm_shuffle_epi8(cbcr, _mm_setr_epi8(1, -1, 1, -1, 3, -1, 3, -1, 5, -1, 5, -1, 7, -1, 7, -1));
	const __m128i y = _mm_unpacklo_epi8(_mm_loadl_epi64((const __m128i *)luma), zero);
	const __m128i c = _mm_slli_epi16(_mm_sub_epi16(y, _mm_set1_epi16(16)), 6);
	const __m128i d = _mm_slli_epi16(_mm_sub_epi16(cb, _mm_set1_epi16(128)), 6);
	const __m128i e = _mm_slli_epi16(_mm_sub_epi16(cr, _mm_set1_epi16(128)), 6);
	const __m128i l = _mm_mulhrs_epi16(c, _mm_set1_epi16(596));
	const __m128i r = _mm_add_epi16(l, _mm_mulhrs_epi16(e, _mm_set1_epi16(918)));
	const __m128i g = _mm_sub_epi16(_mm_sub_epi16(l, _mm_mulhrs_epi16(d, _mm_set1_epi16(109))), _mm_mulhrs_epi16(e, _mm_set1_epi16(273)));
	const __m128i b = _mm_add_epi16(l, _mm_mulhrs_epi16(d, _mm_set1_epi16(1081)));
	const __m128i rg = _mm_unpacklo_epi8(_mm_packus_epi16(r, r), _mm_packus_epi16(g, g));
	const __m128i ba = _mm_unpacklo_epi8(_mm_packus_epi16(b, b), _mm_set1_epi8(-1));
	*lo = _mm_unpacklo_epi16(rg, ba);
	*hi = _mm_unpackhi_epi16(rg, ba);
}

/* Four pixels of the UI layer over four pixels of the picture: straight alpha, the arithmetic of blend_pixel. */
static inline __m128i blend4(__m128i px, __m128i over)
{
	const __m128i zero = _mm_setzero_si128(), all = _mm_set1_epi16(255), half = _mm_set1_epi16(128);
	const __m128i px_lo = _mm_unpacklo_epi8(px, zero), px_hi = _mm_unpackhi_epi8(px, zero);
	const __m128i ov_lo = _mm_unpacklo_epi8(over, zero), ov_hi = _mm_unpackhi_epi8(over, zero);
	/* Each pixel's alpha in all four of its words. */
	const __m128i a_lo = _mm_shufflehi_epi16(_mm_shufflelo_epi16(ov_lo, 0xff), 0xff);
	const __m128i a_hi = _mm_shufflehi_epi16(_mm_shufflelo_epi16(ov_hi, 0xff), 0xff);
	__m128i lo = _mm_add_epi16(_mm_add_epi16(_mm_mullo_epi16(ov_lo, a_lo), _mm_mullo_epi16(px_lo, _mm_sub_epi16(all, a_lo))), half);
	__m128i hi = _mm_add_epi16(_mm_add_epi16(_mm_mullo_epi16(ov_hi, a_hi), _mm_mullo_epi16(px_hi, _mm_sub_epi16(all, a_hi))), half);
	lo = _mm_srli_epi16(_mm_add_epi16(lo, _mm_srli_epi16(lo, 8)), 8);
	hi = _mm_srli_epi16(_mm_add_epi16(hi, _mm_srli_epi16(hi, 8)), 8);
	return _mm_or_si128(_mm_packus_epi16(lo, hi), _mm_set1_epi32((int)0xff000000u));
}

/* The same for eight pixels that each bring their own chroma (a scaled picture): `cbcr` holds 8 CbCr pairs. */
static inline void yuv8_each(const uint8_t *luma8, const uint8_t *cbcr16, __m128i *lo, __m128i *hi)
{
	const __m128i zero = _mm_setzero_si128();
	const __m128i pairs = _mm_loadu_si128((const __m128i *)cbcr16);
	const __m128i cb = _mm_and_si128(pairs, _mm_set1_epi16(0x00ff));
	const __m128i cr = _mm_srli_epi16(pairs, 8);
	const __m128i y = _mm_unpacklo_epi8(_mm_loadl_epi64((const __m128i *)luma8), zero);
	const __m128i c = _mm_slli_epi16(_mm_sub_epi16(y, _mm_set1_epi16(16)), 6);
	const __m128i d = _mm_slli_epi16(_mm_sub_epi16(cb, _mm_set1_epi16(128)), 6);
	const __m128i e = _mm_slli_epi16(_mm_sub_epi16(cr, _mm_set1_epi16(128)), 6);
	const __m128i l = _mm_mulhrs_epi16(c, _mm_set1_epi16(596));
	const __m128i r = _mm_add_epi16(l, _mm_mulhrs_epi16(e, _mm_set1_epi16(918)));
	const __m128i g = _mm_sub_epi16(_mm_sub_epi16(l, _mm_mulhrs_epi16(d, _mm_set1_epi16(109))), _mm_mulhrs_epi16(e, _mm_set1_epi16(273)));
	const __m128i b = _mm_add_epi16(l, _mm_mulhrs_epi16(d, _mm_set1_epi16(1081)));
	const __m128i rg = _mm_unpacklo_epi8(_mm_packus_epi16(r, r), _mm_packus_epi16(g, g));
	const __m128i ba = _mm_unpacklo_epi8(_mm_packus_epi16(b, b), _mm_set1_epi8(-1));
	*lo = _mm_unpacklo_epi16(rg, ba);
	*hi = _mm_unpackhi_epi16(rg, ba);
}
#endif

/* Which source column each output column shows (nearest neighbour), for the last pair of widths asked for. */
#define MAP_MAX 4096
static uint16_t column_map[MAP_MAX];
static uint32_t map_from, map_to;

static int fit_mode;
/* The picture's place on the screen and the part of it shown there (see place()). */
struct placement {
	uint32_t dx, dy, dw, dh; /* on the screen */
	uint32_t sx, sy, sw, sh; /* in the picture */
};
static struct placement map_place;
static int map_mode = -1;
static uint8_t column_in[MAP_MAX];

void convert_set_fit(int mode) { fit_mode = mode >= 0 && mode <= 2 ? mode : 0; }

/* Where a pw x ph picture goes on a width x height screen in the current fit mode. */
static struct placement place(uint32_t pw, uint32_t ph, uint32_t width, uint32_t height)
{
	struct placement p = {0, 0, width, height, 0, 0, pw, ph};
	const uint64_t a = (uint64_t)pw * height, b = (uint64_t)ph * width; /* a > b: the picture is wider */
	if (fit_mode == 0 || a == b || !pw || !ph) return p;
	if (fit_mode == 1) {
		if (a > b) {
			p.dh = (uint32_t)((uint64_t)width * ph / pw) & ~1u;
			p.dy = (height - p.dh) / 2;
		} else {
			p.dw = (uint32_t)((uint64_t)height * pw / ph) & ~1u;
			p.dx = (width - p.dw) / 2;
		}
	} else {
		if (a > b) {
			p.sw = (uint32_t)((uint64_t)ph * width / height) & ~1u;
			p.sx = ((pw - p.sw) / 2) & ~1u;
		} else {
			p.sh = (uint32_t)((uint64_t)pw * height / width) & ~1u;
			p.sy = ((ph - p.sh) / 2) & ~1u;
		}
	}
	return p;
}

void convert_placement(uint32_t pw, uint32_t ph, uint32_t width, uint32_t height, uint32_t out[8])
{
	const struct placement p = place(pw, ph, width, height);
	const uint32_t v[8] = {p.dx, p.dy, p.dw, p.dh, p.sx, p.sy, p.sw, p.sh};
	memcpy(out, v, sizeof v);
}

static void map_columns(const struct placement *p, uint32_t to)
{
	if (map_mode == fit_mode && map_to == to && !memcmp(&map_place, p, sizeof *p)) return;
	for (uint32_t x = 0; x < to && x < MAP_MAX; x++) {
		column_in[x] = x >= p->dx && x < p->dx + p->dw;
		column_map[x] = column_in[x] ? (uint16_t)(p->sx + (uint64_t)(x - p->dx) * p->sw / p->dw) : 0;
	}
	map_place = *p;
	map_mode = fit_mode;
	map_to = to;
	map_from = p->sw;
}

void tiled_from_nv12(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pic, const uint8_t *overlay,
                     size_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh)
{
	micro_init();
	const uint32_t blocks_per_row = (width + BLOCK - 1) / BLOCK;
	const int exact = pic->width == width && pic->height == height;
	if (!overlay) ow = oh = 0;
	const struct placement pl = place(pic->width, pic->height, width, height);
	if (!exact) map_columns(&pl, width);
	const int mapped = !exact && width <= MAP_MAX && pic->width <= 65535;
	(void)mapped; /* only the vector build reads it */
	for (uint32_t ty = 0; ty < (height + 7) / 8; ty++) {
		for (uint32_t tx = 0; tx < width; tx += 8) {
			uint8_t *tile = micro_at(tiled, blocks_per_row, tx, ty);
			const int over_tile = ow && oh && tx + 8 > ox && tx < ox + ow && ty * 8 + 8 > oy && ty * 8 < oy + oh;
			for (uint32_t r = 0; r < 8; r++) {
				const uint32_t row = ty * 8 + r;
				if (row >= height) break;
				uint8_t px[32];
#if HAVE_SIMD
				if (exact) {
					__m128i lo, hi;
					yuv8(pic->luma + (size_t)row * pic->pitch + tx, pic->chroma + (size_t)(row >> 1) * pic->pitch + tx, &lo, &hi);
					if (!over_tile || row < oy || row >= oy + oh) {
						_mm_stream_si128((__m128i *)(tile + r * 16), lo);
						_mm_stream_si128((__m128i *)(tile + 128 + r * 16), hi);
						continue;
					}
					if (tx >= ox && tx + 8 <= ox + ow) {
						const uint8_t *orow = overlay + (size_t)row * overlay_stride + (size_t)tx * 4;
						_mm_stream_si128((__m128i *)(tile + r * 16), blend4(lo, _mm_loadu_si128((const __m128i *)orow)));
						_mm_stream_si128((__m128i *)(tile + 128 + r * 16), blend4(hi, _mm_loadu_si128((const __m128i *)(orow + 16))));
						continue;
					}
					_mm_storeu_si128((__m128i *)px, lo);
					_mm_storeu_si128((__m128i *)(px + 16), hi);
				} else if (mapped) {
					/* Scaled: fetch each pixel's luma and chroma through the column map, then the same arithmetic. */
					/* Outside the picture's place (fit mode bars): black. */
					const int row_in = row >= pl.dy && row < pl.dy + pl.dh;
					const uint32_t sy = row_in ? pl.sy + (uint32_t)((uint64_t)(row - pl.dy) * pl.sh / pl.dh) : 0;
					const uint8_t *yrow = pic->luma + (size_t)sy * pic->pitch;
					const uint8_t *crow = pic->chroma + (size_t)(sy >> 1) * pic->pitch;
					uint8_t y8[8], cbcr[16];
					for (uint32_t i = 0; i < 8; i++) {
						if (!row_in || !column_in[tx + i]) {
							y8[i] = 16;
							cbcr[i * 2] = cbcr[i * 2 + 1] = 128;
							continue;
						}
						const uint32_t sx = column_map[tx + i];
						y8[i] = yrow[sx];
						memcpy(cbcr + i * 2, crow + (sx & ~1u), 2);
					}
					__m128i lo, hi;
					yuv8_each(y8, cbcr, &lo, &hi);
					if (!over_tile || row < oy || row >= oy + oh) {
						_mm_stream_si128((__m128i *)(tile + r * 16), lo);
						_mm_stream_si128((__m128i *)(tile + 128 + r * 16), hi);
						continue;
					}
					if (tx >= ox && tx + 8 <= ox + ow) {
						const uint8_t *orow = overlay + (size_t)row * overlay_stride + (size_t)tx * 4;
						_mm_stream_si128((__m128i *)(tile + r * 16), blend4(lo, _mm_loadu_si128((const __m128i *)orow)));
						_mm_stream_si128((__m128i *)(tile + 128 + r * 16), blend4(hi, _mm_loadu_si128((const __m128i *)(orow + 16))));
						continue;
					}
					_mm_storeu_si128((__m128i *)px, lo);
					_mm_storeu_si128((__m128i *)(px + 16), hi);
				} else
#endif
				{
					const int row_in = exact || (row >= pl.dy && row < pl.dy + pl.dh);
					const uint32_t sy = exact ? row : row_in ? pl.sy + (uint32_t)((uint64_t)(row - pl.dy) * pl.sh / pl.dh) : 0;
					const uint8_t *yrow = pic->luma + (size_t)sy * pic->pitch;
					const uint8_t *crow = pic->chroma + (size_t)(sy >> 1) * pic->pitch;
					for (uint32_t i = 0; i < 8; i++) {
						const uint32_t x = tx + i;
						if (!exact && (!row_in || x < pl.dx || x >= pl.dx + pl.dw)) {
							yuv_pixel(px + i * 4, 16, 128, 128);
							continue;
						}
						const uint32_t sx = exact ? x : pl.sx + (uint32_t)((uint64_t)(x - pl.dx) * pl.sw / pl.dw);
						yuv_pixel(px + i * 4, yrow[sx], crow[sx & ~1u], crow[(sx & ~1u) + 1]);
					}
				}
				if (over_tile && row >= oy && row < oy + oh) {
					const uint8_t *orow = overlay + (size_t)row * overlay_stride;
					for (uint32_t i = 0; i < 8; i++) {
						const uint32_t x = tx + i;
						if (x >= ox && x < ox + ow) blend_pixel(px + i * 4, orow + (size_t)x * 4);
					}
				}
				store16(tile + r * 16, px);
				store16(tile + 128 + r * 16, px + 16);
			}
		}
	}
}

/* --- split screen ----------------------------------------------------------------------------------------- */

int split_rects(int layout, uint32_t width, uint32_t height, struct pane_rect out[4])
{
	/* The screen in halves (side by side: two tall halves; one above the other: two wide halves) or quarters, on
	 * whole micro tiles. The picture is placed in its pane by the fit mode (split_place). */
	const uint32_t w = (width / 2) & ~7u, h = (height / 2) & ~7u;
	const uint32_t x2 = ((width / 2) + 7) & ~7u, y2 = ((height / 2) + 7) & ~7u;
	if (layout == 3) {
		out[0] = (struct pane_rect){0, 0, w, h};
		out[1] = (struct pane_rect){x2, 0, w, h};
		out[2] = (struct pane_rect){0, y2, w, h};
		out[3] = (struct pane_rect){x2, y2, w, h};
		return 4;
	}
	if (layout == 2) {
		out[0] = (struct pane_rect){0, 0, width, h};
		out[1] = (struct pane_rect){0, y2, width, h};
	} else {
		out[0] = (struct pane_rect){0, 0, w, height};
		out[1] = (struct pane_rect){x2, 0, w, height};
	}
	return 2;
}

void split_place(const struct pane_rect *r, uint32_t pw, uint32_t ph, uint32_t out[8])
{
	convert_placement(pw, ph, r->w, r->h, out);
	out[0] += r->x;
	out[1] += r->y;
}

void tiled_split_from_nv12(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pics[4], int layout,
                           const uint8_t *overlay, size_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh)
{
	micro_init();
	const uint32_t blocks_per_row = (width + BLOCK - 1) / BLOCK;
	struct pane_rect rect[4];
	const int panes = split_rects(layout, width, height, rect);
	if (!overlay) ow = oh = 0;
	/* Each pane's placement (dx dy dw dh sx sy sw sh, on the screen), and the source column of every screen column
	 * of it (0xffff: outside the picture), made once a call. */
	uint32_t pl[4][8];
	static uint16_t cols[4][MAP_MAX];
	for (int k = 0; k < panes; k++) {
		if (!pics[k]) continue;
		split_place(&rect[k], pics[k]->width, pics[k]->height, pl[k]);
		for (uint32_t x = rect[k].x; x < rect[k].x + rect[k].w && x < MAP_MAX; x++)
			cols[k][x] = x >= pl[k][0] && x < pl[k][0] + pl[k][2] ? (uint16_t)(pl[k][4] + (uint64_t)(x - pl[k][0]) * pl[k][6] / pl[k][2])
			                                                      : 0xffffu;
	}
	for (uint32_t ty = 0; ty < (height + 7) / 8; ty++) {
		for (uint32_t tx = 0; tx < width; tx += 8) {
			uint8_t *tile = micro_at(tiled, blocks_per_row, tx, ty);
			const int over_tile = ow && oh && tx + 8 > ox && tx < ox + ow && ty * 8 + 8 > oy && ty * 8 < oy + oh;
			/* The pane this 8-pixel column falls in, if any (rects are on whole micro tiles). */
			int pane = -1;
			for (int k = 0; k < panes; k++)
				if (pics[k] && tx >= rect[k].x && tx < rect[k].x + rect[k].w && ty * 8 >= rect[k].y && ty * 8 < rect[k].y + rect[k].h) pane = k;
			for (uint32_t r = 0; r < 8; r++) {
				const uint32_t row = ty * 8 + r;
				if (row >= height) break;
				uint8_t px[32];
				for (int i = 0; i < 8; i++) {
					px[i * 4] = px[i * 4 + 1] = px[i * 4 + 2] = 0;
					px[i * 4 + 3] = 0xff;
				}
				if (pane >= 0 && row >= pl[pane][1] && row < pl[pane][1] + pl[pane][3] && row < rect[pane].y + rect[pane].h) {
					const struct nv12 *pic = pics[pane];
					const uint32_t *p = pl[pane];
					const uint32_t sy = p[5] + (uint32_t)((uint64_t)(row - p[1]) * p[7] / p[3]);
					const uint8_t *yrow = pic->luma + (size_t)sy * pic->pitch;
					const uint8_t *crow = pic->chroma + (size_t)(sy >> 1) * pic->pitch;
					for (uint32_t i = 0; i < 8; i++) {
						const uint32_t x = tx + i;
						if (x >= MAP_MAX) break;
						const uint32_t sx = cols[pane][x];
						if (sx == 0xffffu) continue;
						yuv_pixel(px + i * 4, yrow[sx], crow[sx & ~1u], crow[(sx & ~1u) + 1]);
					}
				}
				if (over_tile && row >= oy && row < oy + oh) {
					const uint8_t *orow = overlay + (size_t)row * overlay_stride;
					for (uint32_t i = 0; i < 8; i++) {
						const uint32_t x = tx + i;
						if (x >= ox && x < ox + ow) blend_pixel(px + i * 4, orow + (size_t)x * 4);
					}
				}
				store16(tile + r * 16, px);
				store16(tile + 128 + r * 16, px + 16);
			}
		}
	}
}

/* --- HDR10 ------------------------------------------------------------------------------------------------- */

#include <math.h>

/* sRGB 8-bit -> linear (0..1). */
static float srgb_linear[256];
/* Linear light relative to SDR white (0..1 = 0..203 nits) -> PQ code value 0..1023. */
enum { PQ_STEPS = 4096 };
static uint16_t pq_of_linear[PQ_STEPS + 1];
static int hdr_tables;

static void hdr_init(void)
{
	if (hdr_tables) return;
	for (int i = 0; i < 256; i++) {
		const float c = (float)i / 255.0f;
		srgb_linear[i] = c <= 0.04045f ? c / 12.92f : powf((c + 0.055f) / 1.055f, 2.4f);
	}
	/* SMPTE ST 2084 inverse EOTF; 1.0 here is 203 nits of 10000. */
	const float m1 = 0.1593017578125f, m2 = 78.84375f, c1 = 0.8359375f, c2 = 18.8515625f, c3 = 18.6875f;
	for (int i = 0; i <= PQ_STEPS; i++) {
		const float y = (float)i / PQ_STEPS * (203.0f / 10000.0f);
		const float p = powf(y, m1);
		const float v = powf((c1 + c2 * p) / (1.0f + c3 * p), m2);
		pq_of_linear[i] = (uint16_t)(v * 1023.0f + 0.5f);
	}
	hdr_tables = 1;
}

void convert_hdr_tables(float srgb[256], uint32_t pq[4097])
{
	hdr_init();
	memcpy(srgb, srgb_linear, 256 * sizeof(float));
	for (int i = 0; i <= PQ_STEPS; i++) pq[i] = pq_of_linear[i];
}

static inline uint32_t clamp10(int v) { return v < 0 ? 0u : v > 1023 ? 1023u : (uint32_t)v; }

/* HDR brightness (convert_set_hdr_gain): a 10-bit PQ code to the code of `gain` times its light. */
static uint16_t pq_gain[1024];
static int pq_gain_on;

static double pq_to_nits(double e)
{
	const double m1 = 0.1593017578125, m2 = 78.84375, c1 = 0.8359375, c2 = 18.8515625, c3 = 18.6875;
	const double p = pow(e, 1.0 / m2), num = p - c1 > 0 ? p - c1 : 0;
	return 10000.0 * pow(num / (c2 - c3 * p), 1.0 / m1);
}

static double nits_to_pq(double nits)
{
	const double m1 = 0.1593017578125, m2 = 78.84375, c1 = 0.8359375, c2 = 18.8515625, c3 = 18.6875;
	const double p = pow((nits < 0 ? 0 : nits > 10000 ? 10000 : nits) / 10000.0, m1);
	return pow((c1 + c2 * p) / (1.0 + c3 * p), m2);
}

void convert_set_hdr_gain(float gain)
{
	for (int i = 0; i < 1024; i++) {
		const double v = gain > 1.001f ? nits_to_pq(pq_to_nits(i / 1023.0) * gain) * 1023.0 + 0.5 : i;
		pq_gain[i] = (uint16_t)(v > 1023 ? 1023 : v);
	}
	pq_gain_on = gain > 1.001f;
}

void convert_hdr_gain_table(uint32_t out[1024])
{
	if (!pq_gain_on && pq_gain[1023] == 0) convert_set_hdr_gain(1.0f);
	for (int i = 0; i < 1024; i++) out[i] = pq_gain[i];
}

/* 10-bit limited-range BT.2020 Y'CbCr -> R'G'B' (still PQ), packed R10G10B10A2. Fixed point, 2^12. */
static inline uint32_t pq_pixel(int y, int cb, int cr)
{
	const int yy = (y - 64) * 4783; /* 1.1678 */
	cb -= 512;
	cr -= 512;
	const int r = (yy + 6896 * cr + 2048) >> 12;              /* 1.6836 */
	const int g = (yy - 770 * cb - 2672 * cr + 2048) >> 12;   /* 0.1879, 0.6523 */
	const int b = (yy + 8799 * cb + 2048) >> 12;              /* 2.1481 */
	if (pq_gain_on) return (uint32_t)pq_gain[clamp10(r)] | (uint32_t)pq_gain[clamp10(g)] << 10 | (uint32_t)pq_gain[clamp10(b)] << 20 | 3u << 30;
	return clamp10(r) | clamp10(g) << 10 | clamp10(b) << 20 | 3u << 30;
}

/* An overlay pixel (straight-alpha sRGB) blended over a packed PQ pixel. */
static inline uint32_t pq_blend(uint32_t under, const uint8_t *over)
{
	const uint32_t a = over[3];
	if (a == 0) return under;
	/* BT.709 -> BT.2020 primaries, in linear light. */
	const float r = srgb_linear[over[0]], g = srgb_linear[over[1]], b = srgb_linear[over[2]];
	const float lin[3] = {0.6274f * r + 0.3293f * g + 0.0433f * b, 0.0691f * r + 0.9195f * g + 0.0114f * b,
	                      0.0164f * r + 0.0880f * g + 0.8956f * b};
	uint32_t out = 3u << 30;
	for (int c = 0; c < 3; c++) {
		float l = lin[c] < 0 ? 0 : lin[c] > 1 ? 1 : lin[c];
		const uint32_t o = pq_of_linear[(int)(l * PQ_STEPS + 0.5f)];
		const uint32_t u = (under >> (10 * c)) & 1023u;
		out |= ((o * a + u * (255u - a) + 127u) / 255u) << (10 * c);
	}
	return out;
}

#if defined(__SSE4_1__)
/* Four packed PQ pixels from four luma samples and their chroma (already duplicated per pixel), 32-bit lanes. */
static inline __m128i pq4(__m128i y, __m128i cb, __m128i cr)
{
	const __m128i yy = _mm_mullo_epi32(_mm_sub_epi32(y, _mm_set1_epi32(64)), _mm_set1_epi32(4783));
	cb = _mm_sub_epi32(cb, _mm_set1_epi32(512));
	cr = _mm_sub_epi32(cr, _mm_set1_epi32(512));
	const __m128i half = _mm_set1_epi32(2048), lo = _mm_setzero_si128(), hi = _mm_set1_epi32(1023);
	__m128i r = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(yy, _mm_mullo_epi32(cr, _mm_set1_epi32(6896))), half), 12);
	__m128i g = _mm_srai_epi32(_mm_add_epi32(_mm_sub_epi32(_mm_sub_epi32(yy, _mm_mullo_epi32(cb, _mm_set1_epi32(770))),
	                                                       _mm_mullo_epi32(cr, _mm_set1_epi32(2672))), half), 12);
	__m128i b = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(yy, _mm_mullo_epi32(cb, _mm_set1_epi32(8799))), half), 12);
	r = _mm_min_epi32(_mm_max_epi32(r, lo), hi);
	g = _mm_min_epi32(_mm_max_epi32(g, lo), hi);
	b = _mm_min_epi32(_mm_max_epi32(b, lo), hi);
	return _mm_or_si128(_mm_or_si128(r, _mm_slli_epi32(g, 10)), _mm_or_si128(_mm_slli_epi32(b, 20), _mm_set1_epi32((int)(3u << 30))));
}

/* Eight pixels of a row at full size: x = tx .. tx + 7 (tx even). */
static inline void pq8(const uint16_t *yrow, const uint16_t *crow, uint32_t tx, int shift, __m128i *a, __m128i *b)
{
	__m128i y = _mm_loadu_si128((const __m128i *)(yrow + tx));
	__m128i c = _mm_loadu_si128((const __m128i *)(crow + tx)); /* cb0 cr0 cb1 cr1 cb2 cr2 cb3 cr3 */
	if (shift) {
		y = _mm_srli_epi16(y, shift);
		c = _mm_srli_epi16(c, shift);
	}
	const __m128i cb = _mm_and_si128(c, _mm_set1_epi32(0xffff)), cr = _mm_srli_epi32(c, 16);
	*a = pq4(_mm_cvtepu16_epi32(y), _mm_unpacklo_epi32(cb, cb), _mm_unpacklo_epi32(cr, cr));
	*b = pq4(_mm_cvtepu16_epi32(_mm_srli_si128(y, 8)), _mm_unpackhi_epi32(cb, cb), _mm_unpackhi_epi32(cr, cr));
}
#endif

void tiled_hdr_from_p010(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pic,
                         const uint8_t *overlay, size_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh)
{
	micro_init();
	hdr_init();
	const uint32_t blocks_per_row = (width + BLOCK - 1) / BLOCK;
	if (!overlay) ow = oh = 0;
	const uint32_t shift = pic->shift16;
	for (uint32_t ty = 0; ty < (height + 7) / 8; ty++) {
		for (uint32_t tx = 0; tx < width; tx += 8) {
			uint8_t *tile = micro_at(tiled, blocks_per_row, tx, ty);
			const int over_tile = ow && oh && tx + 8 > ox && tx < ox + ow && ty * 8 + 8 > oy && ty * 8 < oy + oh;
			for (uint32_t r = 0; r < 8; r++) {
				const uint32_t row = ty * 8 + r;
				if (row >= height) break;
				const uint32_t sy = (uint32_t)((uint64_t)row * pic->height / height);
				const uint16_t *yrow = pic->luma16 + (size_t)sy * pic->pitch16;
				const uint16_t *crow = pic->chroma16 + (size_t)(sy >> 1) * pic->pitch16;
				const int in_overlay = over_tile && row >= oy && row < oy + oh;
#if defined(__SSE4_1__)
				if (pic->width == width && pic->height == height && !in_overlay && !pq_gain_on) {
					__m128i a, b;
					pq8(yrow, crow, tx, (int)shift, &a, &b);
					_mm_stream_si128((__m128i *)(tile + r * 16), a);
					_mm_stream_si128((__m128i *)(tile + 128 + r * 16), b);
					continue;
				}
#endif
				uint32_t px[8];
				for (uint32_t i = 0; i < 8; i++) {
					const uint32_t sx = pic->width == width ? tx + i : (uint32_t)((uint64_t)(tx + i) * pic->width / width);
					const uint32_t cx = sx & ~1u;
					px[i] = pq_pixel(yrow[sx] >> shift, crow[cx] >> shift, crow[cx + 1] >> shift);
				}
				if (in_overlay) {
					const uint8_t *orow = overlay + (size_t)row * overlay_stride;
					for (uint32_t i = 0; i < 8; i++) {
						const uint32_t x = tx + i;
						if (x >= ox && x < ox + ow) px[i] = pq_blend(px[i], orow + (size_t)x * 4);
					}
				}
				store16(tile + r * 16, (const uint8_t *)px);
				store16(tile + 128 + r * 16, (const uint8_t *)(px + 4));
			}
		}
	}
}
