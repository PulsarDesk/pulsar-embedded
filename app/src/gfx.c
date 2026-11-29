/* gfx.c - rectangles and bitmap-font text in a row-linear RGBA8 buffer. */
#include "gfx.h"

#include "font8x16.h"

static long area(rect_t rect)
{
    return (long)(rect.x1 - rect.x0) * (rect.y1 - rect.y0);
}

void damage_add(damage_t *damage, rect_t rect, int width, int height)
{
    if (rect.x0 < 0)
        rect.x0 = 0;
    if (rect.y0 < 0)
        rect.y0 = 0;
    if (rect.x1 > width)
        rect.x1 = width;
    if (rect.y1 > height)
        rect.y1 = height;
    if (rect.x0 >= rect.x1 || rect.y0 >= rect.y1)
        return;
    /* Join with a rectangle already listed when that costs no extra area: one inside the
     * other, overlapping, or exactly side by side (text on its background, a bar that moved). */
    for (int i = 0; i < damage->count; ++i) {
        rect_t *other = &damage->rect[i];
        const rect_t both = {rect.x0 < other->x0 ? rect.x0 : other->x0, rect.y0 < other->y0 ? rect.y0 : other->y0,
                             rect.x1 > other->x1 ? rect.x1 : other->x1, rect.y1 > other->y1 ? rect.y1 : other->y1};
        if (area(both) <= area(rect) + area(*other)) {
            *other = both;
            return;
        }
    }
    if (damage->count == DAMAGE_MAX) {
        rect_t all = damage->rect[0];
        for (int i = 1; i < damage->count; ++i) {
            const rect_t *other = &damage->rect[i];
            if (other->x0 < all.x0)
                all.x0 = other->x0;
            if (other->y0 < all.y0)
                all.y0 = other->y0;
            if (other->x1 > all.x1)
                all.x1 = other->x1;
            if (other->y1 > all.y1)
                all.y1 = other->y1;
        }
        damage->rect[0] = all;
        damage->count = 1;
    }
    damage->rect[damage->count++] = rect;
}

/* Fill without recording damage; the caller has clipped nothing yet. */
static void fill_clipped(canvas_t *canvas, int x0, int y0, int x1, int y1, uint32_t color)
{
    if (x0 < 0)
        x0 = 0;
    if (y0 < 0)
        y0 = 0;
    if (x1 > canvas->width)
        x1 = canvas->width;
    if (y1 > canvas->height)
        y1 = canvas->height;
    for (int y = y0; y < y1; ++y) {
        uint32_t *row = canvas->pixels + (long)y * canvas->width;
        for (int x = x0; x < x1; ++x)
            row[x] = color;
    }
}

void gfx_fill(canvas_t *canvas, int x, int y, int w, int h, uint32_t color)
{
    if (w <= 0 || h <= 0)
        return;
    fill_clipped(canvas, x, y, x + w, y + h, color);
    damage_add(&canvas->damage, (rect_t){x, y, x + w, y + h}, canvas->width, canvas->height);
}

void gfx_frame(canvas_t *canvas, int x, int y, int w, int h, int thickness, uint32_t color)
{
    gfx_fill(canvas, x, y, w, thickness, color);
    gfx_fill(canvas, x, y + h - thickness, w, thickness, color);
    gfx_fill(canvas, x, y + thickness, thickness, h - 2 * thickness, color);
    gfx_fill(canvas, x + w - thickness, y + thickness, thickness, h - 2 * thickness, color);
}

int gfx_text(canvas_t *canvas, int x, int y, int scale, uint32_t color, const char *text)
{
    const int start = x;
    if (scale < 1)
        scale = 1;
    for (; *text != '\0'; ++text, x += FONT_W * scale) {
        unsigned code = (unsigned char)*text;
        if (code < FONT_FIRST || code > FONT_LAST)
            code = '?';
        const uint8_t *glyph = font8x16[code - FONT_FIRST];
        for (int row = 0; row < FONT_H; ++row) {
            const unsigned bits = glyph[row];
            for (int column = 0; bits != 0 && column < FONT_W; ++column) {
                if (bits & (0x80u >> column)) {
                    const int px = x + column * scale;
                    const int py = y + row * scale;
                    fill_clipped(canvas, px, py, px + scale, py + scale, color);
                }
            }
        }
    }
    damage_add(&canvas->damage, (rect_t){start, y, x, y + FONT_H * scale}, canvas->width,
               canvas->height);
    return x;
}
