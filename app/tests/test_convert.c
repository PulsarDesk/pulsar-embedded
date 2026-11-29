/* Host test of convert.c: the tile layout, the RGBA blit and the 4:2:0 conversion (vector path against the
 * one-pixel arithmetic). Build natively (scalar path) and for x86-64 with -mssse3 (vector path). */
#include "../src/terminal/convert.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures;
#define CHECK(cond, ...)                 \
	do {                                 \
		if (!(cond)) {                   \
			failures++;                  \
			printf("FAIL: " __VA_ARGS__); \
			printf("\n");                \
		}                                \
	} while (0)

static uint8_t clamp8(int v) { return v < 0 ? 0 : v > 255 ? 255 : (uint8_t)v; }

static void reference_pixel(uint8_t *out, int y, int u, int v)
{
	const int c = (y - 16) * 64, d = (u - 128) * 64, e = (v - 128) * 64;
#define MULHRS(a, k) ((((a) * (k)) + 0x4000) >> 15)
	const int l = MULHRS(c, 596);
	out[0] = clamp8(l + MULHRS(e, 918));
	out[1] = clamp8(l - MULHRS(d, 109) - MULHRS(e, 273));
	out[2] = clamp8(l + MULHRS(d, 1081));
	out[3] = 255;
}

int main(void)
{
	/* Layout: every pixel of a 384x272 buffer has its own 4 bytes inside the buffer. */
	{
		const uint32_t w = 384, h = 272;
		const size_t size = tiled_size(w, h);
		CHECK(size == 3 * 3 * 65536, "tiled_size %zu", size);
		uint8_t *seen = calloc(size / 4, 1);
		int clash = 0, outside = 0;
		for (uint32_t y = 0; y < h; y++)
			for (uint32_t x = 0; x < w; x++) {
				const size_t off = tiled_offset(x, y, w);
				if (off + 4 > size || (off & 3)) outside++;
				else if (seen[off / 4]++) clash++;
			}
		CHECK(!clash && !outside, "layout: %d clashes, %d outside", clash, outside);
		/* Four pixels of a row are contiguous; a micro tile is 256 contiguous bytes. */
		CHECK(tiled_offset(1, 0, w) == tiled_offset(0, 0, w) + 4 && tiled_offset(3, 0, w) == tiled_offset(0, 0, w) + 12, "4-pixel run");
		CHECK(tiled_offset(0, 1, w) == tiled_offset(0, 0, w) + 16 && tiled_offset(4, 0, w) == tiled_offset(0, 0, w) + 128, "micro tile");
		CHECK(tiled_offset(128, 0, w) == 65536 && tiled_offset(0, 128, w) == 3 * 65536, "blocks");
		CHECK(tiled_size(1920, 1080) == 135u * 65536, "1080p size");
		free(seen);
	}
	/* Blit: a full copy and a partial one land where the reference layout says. */
	{
		const uint32_t w = 1920, h = 1080;
		uint8_t *linear = malloc((size_t)w * h * 4), *tiled = calloc(tiled_size(w, h), 1);
		for (uint32_t y = 0; y < h; y++)
			for (uint32_t x = 0; x < w; x++) {
				uint8_t *p = linear + ((size_t)y * w + x) * 4;
				p[0] = (uint8_t)x, p[1] = (uint8_t)y, p[2] = (uint8_t)(x >> 8 | (y >> 8) << 4), p[3] = 255;
			}
		tiled_blit_rgba(tiled, w, h, linear, (size_t)w * 4, 0, 0, w, h);
		int bad = 0;
		for (uint32_t y = 0; y < h; y++)
			for (uint32_t x = 0; x < w; x++)
				if (memcmp(tiled + tiled_offset(x, y, w), linear + ((size_t)y * w + x) * 4, 4)) bad++;
		CHECK(!bad, "full blit: %d wrong pixels", bad);
		memset(tiled, 0, tiled_size(w, h));
		tiled_blit_rgba(tiled, w, h, linear, (size_t)w * 4, 101, 203, 50, 20);
		bad = 0;
		for (uint32_t y = 0; y < h; y++)
			for (uint32_t x = 0; x < w; x++) {
				const int inside = x >= 96 && x < 152 && y >= 200 && y < 224; /* widened to micro tiles */
				static const uint8_t zero[4];
				if (memcmp(tiled + tiled_offset(x, y, w), inside ? linear + ((size_t)y * w + x) * 4 : zero, 4)) bad++;
			}
		CHECK(!bad, "partial blit: %d wrong pixels", bad);
		free(linear), free(tiled);
	}
	/* 4:2:0: every pixel equals the one-pixel arithmetic, pitch wider than the picture, with and without overlay. */
	{
		const uint32_t w = 1920, h = 1080, pitch = 2048;
		uint8_t *luma = malloc((size_t)pitch * 1088), *chroma = malloc((size_t)pitch * 544), *tiled = calloc(tiled_size(w, h), 1);
		uint8_t *overlay = calloc((size_t)w * h, 4);
		srand(7);
		for (size_t i = 0; i < (size_t)pitch * 1088; i++) luma[i] = (uint8_t)rand();
		for (size_t i = 0; i < (size_t)pitch * 544; i++) chroma[i] = (uint8_t)rand();
		const struct nv12 pic = {.luma = luma, .chroma = chroma, .pitch = pitch, .width = w, .height = h};
		tiled_from_nv12(tiled, w, h, &pic, NULL, 0, 0, 0, 0, 0);
		int bad = 0;
		for (uint32_t y = 0; y < h; y++)
			for (uint32_t x = 0; x < w; x++) {
				uint8_t want[4];
				reference_pixel(want, luma[(size_t)y * pitch + x], chroma[(size_t)(y / 2) * pitch + (x & ~1u)], chroma[(size_t)(y / 2) * pitch + (x & ~1u) + 1]);
				if (memcmp(tiled + tiled_offset(x, y, w), want, 4)) bad++;
			}
		CHECK(!bad, "nv12: %d wrong pixels", bad);
		/* Overlay: opaque red in a rectangle, half-transparent green in part of it, nothing elsewhere. */
		for (uint32_t y = 100; y < 300; y++)
			for (uint32_t x = 1203; x < 1900; x++) {
				uint8_t *p = overlay + ((size_t)y * w + x) * 4;
				if (y < 200) p[0] = 255, p[3] = 255;
				else p[1] = 255, p[3] = 128;
			}
		tiled_from_nv12(tiled, w, h, &pic, overlay, (size_t)w * 4, 1203, 100, 697, 200);
		bad = 0;
		for (uint32_t y = 0; y < h; y++)
			for (uint32_t x = 0; x < w; x++) {
				uint8_t want[4];
				reference_pixel(want, luma[(size_t)y * pitch + x], chroma[(size_t)(y / 2) * pitch + (x & ~1u)], chroma[(size_t)(y / 2) * pitch + (x & ~1u) + 1]);
				const uint8_t *o = overlay + ((size_t)y * w + x) * 4;
				if (o[3] == 255) memcpy(want, o, 4);
				else if (o[3]) {
					for (int i = 0; i < 3; i++) {
						const unsigned v = o[i] * o[3] + want[i] * (255 - o[3]) + 128;
						want[i] = (uint8_t)((v + (v >> 8)) >> 8);
					}
				}
				if (memcmp(tiled + tiled_offset(x, y, w), want, 4)) bad++;
			}
		CHECK(!bad, "nv12 + overlay: %d wrong pixels", bad);
		/* Scaled: a 1280x720 picture fills the 1080p buffer; black and white stay black and white. */
		memset(luma, 16, (size_t)pitch * 1088);
		memset(chroma, 128, (size_t)pitch * 544);
		const struct nv12 small = {.luma = luma, .chroma = chroma, .pitch = 1280, .width = 1280, .height = 720};
		tiled_from_nv12(tiled, w, h, &small, NULL, 0, 0, 0, 0, 0);
		const uint8_t black[4] = {0, 0, 0, 255};
		CHECK(!memcmp(tiled + tiled_offset(1919, 1079, w), black, 4) && !memcmp(tiled + tiled_offset(0, 0, w), black, 4), "scaled black");
		memset(luma, 235, (size_t)pitch * 1088);
		tiled_from_nv12(tiled, w, h, &small, NULL, 0, 0, 0, 0, 0);
		const uint8_t white[4] = {255, 255, 255, 255};
		CHECK(!memcmp(tiled + tiled_offset(960, 540, w), white, 4), "scaled white");
		free(luma), free(chroma), free(tiled), free(overlay);
	}
	/* Scaled, pixel by pixel: 4K, 1440p and 720p pictures of noise against the one-pixel arithmetic. */
	{
		const uint32_t w = 1920, h = 1080;
		static const uint32_t sizes[3][2] = {{3840, 2160}, {2560, 1440}, {1280, 720}};
		uint8_t *tiled = calloc(tiled_size(w, h), 1);
		for (int s = 0; s < 3; s++) {
			const uint32_t pw = sizes[s][0], ph = sizes[s][1], pitch = pw + 64;
			uint8_t *luma = malloc((size_t)pitch * ph), *chroma = malloc((size_t)pitch * (ph / 2));
			srand(11 + s);
			for (size_t i = 0; i < (size_t)pitch * ph; i++) luma[i] = (uint8_t)rand();
			for (size_t i = 0; i < (size_t)pitch * (ph / 2); i++) chroma[i] = (uint8_t)rand();
			const struct nv12 pic = {.luma = luma, .chroma = chroma, .pitch = pitch, .width = pw, .height = ph};
			tiled_from_nv12(tiled, w, h, &pic, NULL, 0, 0, 0, 0, 0);
			int bad = 0;
			for (uint32_t y = 0; y < h; y++)
				for (uint32_t x = 0; x < w; x++) {
					const uint32_t sx = (uint32_t)((uint64_t)x * pw / w), sy = (uint32_t)((uint64_t)y * ph / h);
					uint8_t want[4];
					reference_pixel(want, luma[(size_t)sy * pitch + sx], chroma[(size_t)(sy / 2) * pitch + (sx & ~1u)],
					                chroma[(size_t)(sy / 2) * pitch + (sx & ~1u) + 1]);
					if (memcmp(tiled + tiled_offset(x, y, w), want, 4)) bad++;
				}
			CHECK(!bad, "scaled %ux%u: %d wrong pixels", pw, ph, bad);
			/* The same picture under a UI layer of noise (every alpha value), in a rectangle with ragged edges. */
			uint8_t *layer = malloc((size_t)w * h * 4);
			for (size_t i = 0; i < (size_t)w * h * 4; i++) layer[i] = (uint8_t)rand();
			for (size_t i = 3; i < (size_t)w * h * 4; i += 16) layer[i] = (i / 16) % 3 == 0 ? 0 : (i / 16) % 3 == 1 ? 255 : layer[i];
			const uint32_t ox = 1277, oy = 3, ow = 640, oh = 1070;
			tiled_from_nv12(tiled, w, h, &pic, layer, (size_t)w * 4, ox, oy, ow, oh);
			bad = 0;
			for (uint32_t y = 0; y < h; y++)
				for (uint32_t x = 0; x < w; x++) {
					const uint32_t sx = (uint32_t)((uint64_t)x * pw / w), sy = (uint32_t)((uint64_t)y * ph / h);
					uint8_t want[4];
					reference_pixel(want, luma[(size_t)sy * pitch + sx], chroma[(size_t)(sy / 2) * pitch + (sx & ~1u)],
					                chroma[(size_t)(sy / 2) * pitch + (sx & ~1u) + 1]);
					if (x >= ox && x < ox + ow && y >= oy && y < oy + oh) {
						const uint8_t *o = layer + ((size_t)y * w + x) * 4;
						const unsigned a = o[3];
						for (int c = 0; c < 3; c++) {
							const unsigned v = o[c] * a + want[c] * (255 - a) + 128;
							want[c] = (uint8_t)((v + (v >> 8)) >> 8);
						}
					}
					if (memcmp(tiled + tiled_offset(x, y, w), want, 4)) bad++;
				}
			CHECK(!bad, "scaled %ux%u under a layer: %d wrong pixels", pw, ph, bad);
			free(layer);
			free(luma), free(chroma);
		}
		free(tiled);
	}
	/* Fit modes: a 4:3 and a 21:9 picture fitted (black bars) and filling the screen (cut), pixel by pixel. */
	{
		const uint32_t w = 1920, h = 1080;
		static const uint32_t sizes[2][2] = {{1440, 1080}, {2560, 1080}};
		uint8_t *tiled = calloc(tiled_size(w, h), 1);
		for (int s = 0; s < 2; s++) {
			const uint32_t pw = sizes[s][0], ph = sizes[s][1], pitch = pw + 64;
			uint8_t *luma = malloc((size_t)pitch * ph), *chroma = malloc((size_t)pitch * (ph / 2));
			srand(31 + s);
			for (size_t i = 0; i < (size_t)pitch * ph; i++) luma[i] = (uint8_t)rand();
			for (size_t i = 0; i < (size_t)pitch * (ph / 2); i++) chroma[i] = (uint8_t)rand();
			const struct nv12 pic = {.luma = luma, .chroma = chroma, .pitch = pitch, .width = pw, .height = ph};
			for (int mode = 1; mode <= 2; mode++) {
				convert_set_fit(mode);
				tiled_from_nv12(tiled, w, h, &pic, NULL, 0, 0, 0, 0, 0);
				/* The expected placement, worked out again here. */
				uint32_t dx = 0, dy = 0, dw = w, dh = h, sx0 = 0, sy0 = 0, sw = pw, sh = ph;
				const int wider = (uint64_t)pw * h > (uint64_t)ph * w;
				if (mode == 1) {
					if (wider) dh = (uint32_t)((uint64_t)w * ph / pw) & ~1u, dy = (h - dh) / 2;
					else dw = (uint32_t)((uint64_t)h * pw / ph) & ~1u, dx = (w - dw) / 2;
				} else {
					if (wider) sw = (uint32_t)((uint64_t)ph * w / h) & ~1u, sx0 = ((pw - sw) / 2) & ~1u;
					else sh = (uint32_t)((uint64_t)pw * h / w) & ~1u, sy0 = ((ph - sh) / 2) & ~1u;
				}
				int bad = 0;
				for (uint32_t y = 0; y < h; y++)
					for (uint32_t x = 0; x < w; x++) {
						uint8_t want[4];
						if (x < dx || x >= dx + dw || y < dy || y >= dy + dh) {
							reference_pixel(want, 16, 128, 128);
						} else {
							const uint32_t px = sx0 + (uint32_t)((uint64_t)(x - dx) * sw / dw);
							const uint32_t py = sy0 + (uint32_t)((uint64_t)(y - dy) * sh / dh);
							reference_pixel(want, luma[(size_t)py * pitch + px], chroma[(size_t)(py / 2) * pitch + (px & ~1u)],
							                chroma[(size_t)(py / 2) * pitch + (px & ~1u) + 1]);
						}
						if (memcmp(tiled + tiled_offset(x, y, w), want, 4)) bad++;
					}
				CHECK(!bad, "fit mode %d, %ux%u: %d wrong pixels", mode, pw, ph, bad);
			}
			convert_set_fit(0);
			free(luma), free(chroma);
		}
		free(tiled);
	}
	/* Split screen: side by side = two tall halves; a 16:9 picture in one is fitted (bars) or stretched. */
	{
		struct pane_rect pr[4];
		CHECK(split_rects(1, 1920, 1080, pr) == 2 && pr[0].w == 960 && pr[0].h == 1080 && pr[1].x == 960, "side by side halves");
		CHECK(split_rects(2, 1920, 1080, pr) == 2 && pr[0].w == 1920 && pr[0].h == 536 && pr[1].y == 544, "one above the other halves");
		uint32_t pl[8];
		split_rects(1, 1920, 1080, pr);
		convert_set_fit(1);
		split_place(&pr[1], 1920, 1080, pl);
		CHECK(pl[0] == 960 && pl[1] == 270 && pl[2] == 960 && pl[3] == 540, "fitted in the right half: %u %u %u %u", pl[0], pl[1], pl[2], pl[3]);
		convert_set_fit(0);
		split_place(&pr[1], 1920, 1080, pl);
		CHECK(pl[0] == 960 && pl[1] == 0 && pl[2] == 960 && pl[3] == 1080, "stretched in the right half");
	}
	/* HDR brightness: 1x is the identity; 2x doubles the light (203 nits, PQ code 592, to 406 nits, about 667). */
	{
		uint32_t t[1024];
		convert_set_hdr_gain(1.0f);
		convert_hdr_gain_table(t);
		int same = 1;
		for (int i = 0; i < 1024; i++) same &= t[i] == (uint32_t)i;
		CHECK(same, "HDR gain 1x is not the identity");
		convert_set_hdr_gain(2.0f);
		convert_hdr_gain_table(t);
		CHECK(t[0] == 0 && t[592] >= 664 && t[592] <= 670 && t[1023] == 1023, "HDR gain 2x: 0->%u 592->%u 1023->%u", t[0], t[592], t[1023]);
		convert_set_hdr_gain(1.0f);
	}
	tiled_flush();
	printf(failures ? "%d FAILED\n" : "all tests passed\n", failures);
	return failures != 0;
}
