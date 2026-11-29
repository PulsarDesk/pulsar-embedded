/* gfx.h - drawing into a row-linear RGBA8 back buffer, with damage tracking.
 *
 * Everything is drawn here with ordinary cached memory writes; display.c then copies only
 * the damaged rectangles into the tiled scanout buffer. Pure C, no console calls: the same
 * file is compiled into the host unit tests.
 */
#ifndef PULSAR_GFX_H
#define PULSAR_GFX_H

#include <stdint.h>

/* A pixel is the little-endian word 0xAABBGGRR (VideoOut format RGBA8, spec 3a). */
#define RGB(r, g, b) (0xff000000u | ((uint32_t)(b) << 16) | ((uint32_t)(g) << 8) | (uint32_t)(r))

typedef struct {
    int x0, y0, x1, y1; /* half-open: [x0, x1) x [y0, y1) */
} rect_t;

#define DAMAGE_MAX 64

typedef struct {
    rect_t rect[DAMAGE_MAX];
    int count;
} damage_t;

typedef struct {
    uint32_t *pixels; /* width * height words, row-linear */
    int width, height;
    damage_t damage; /* what changed since the list was last cleared */
} canvas_t;

/* Add a rectangle, clipped to width x height. It is joined with a listed rectangle when the
 * union is no larger than the two together; a full list collapses into its bounding box. */
void damage_add(damage_t *damage, rect_t rect, int width, int height);

void gfx_fill(canvas_t *canvas, int x, int y, int w, int h, uint32_t color);
void gfx_frame(canvas_t *canvas, int x, int y, int w, int h, int thickness, uint32_t color);

/* Draw ASCII text with the built-in 8x16 font, each font pixel scale x scale screen pixels.
 * Only set pixels are written (transparent background). Characters outside 0x20..0x7E are
 * drawn as '?'. Returns the x coordinate after the last character. */
int gfx_text(canvas_t *canvas, int x, int y, int scale, uint32_t color, const char *text);

#endif
