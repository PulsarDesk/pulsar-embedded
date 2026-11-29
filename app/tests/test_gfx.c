/* test_gfx.c - host tests of the bitmap-font renderer, rectangle fill and damage list
 * (src/gfx.c, src/font8x16.h). */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "../src/font8x16.h"
#include "../src/gfx.h"
#include "check.h"

#define W 200
#define H 120
#define GUARD 64 /* canary words before and after the pixel buffer */
#define BACKGROUND 0x11111111u
#define INK 0xff00ff00u

static uint32_t storage[GUARD + W * H + GUARD];
static canvas_t canvas;

static void reset(void)
{
    for (size_t i = 0; i < sizeof storage / sizeof storage[0]; ++i)
        storage[i] = 0xcafef00du;
    canvas.pixels = storage + GUARD;
    canvas.width = W;
    canvas.height = H;
    canvas.damage.count = 0;
    for (int i = 0; i < W * H; ++i)
        canvas.pixels[i] = BACKGROUND;
}

static void check_guards(void)
{
    int broken = 0;
    for (int i = 0; i < GUARD; ++i)
        broken += storage[i] != 0xcafef00du || storage[GUARD + W * H + i] != 0xcafef00du;
    CHECK(broken == 0);
}

static uint32_t at(int x, int y)
{
    return canvas.pixels[y * W + x];
}

/* Is font pixel (column, row) of `character` set? */
static int font_bit(char character, int column, int row)
{
    return (font8x16[character - FONT_FIRST][row] >> (7 - column)) & 1;
}

/* Every canvas pixel is ink exactly where the scaled glyphs of `text` at (x0, y0) say so. */
static void verify_text(const char *text, int x0, int y0, int scale)
{
    const int length = (int)strlen(text);
    int wrong = 0;
    for (int y = 0; y < H; ++y) {
        for (int x = 0; x < W; ++x) {
            int expected = 0;
            const int dx = x - x0, dy = y - y0;
            if (dx >= 0 && dy >= 0 && dx < length * FONT_W * scale && dy < FONT_H * scale) {
                char character = text[dx / (FONT_W * scale)];
                if (character < FONT_FIRST || character > FONT_LAST)
                    character = '?';
                expected = font_bit(character, dx % (FONT_W * scale) / scale, dy / scale);
            }
            wrong += at(x, y) != (expected ? INK : BACKGROUND);
        }
    }
    CHECK(wrong == 0);
    check_guards();
}

static void test_font_table(void)
{
    /* The space is empty, every other glyph has ink, and well-known shapes are in place. */
    int space_ink = 0;
    for (int row = 0; row < FONT_H; ++row)
        space_ink += font8x16[0][row];
    CHECK(space_ink == 0);
    for (int code = FONT_FIRST + 1; code <= FONT_LAST; ++code) {
        int ink = 0;
        for (int row = 0; row < FONT_H; ++row)
            ink += font8x16[code - FONT_FIRST][row];
        CHECK(ink != 0);
    }
    CHECK(sizeof font8x16 == 95 * 16);
    /* 'I' and '|' are symmetric columns; '_' has ink only below the baseline rows. */
    for (int row = 0; row < 11; ++row)
        CHECK(font8x16['_' - FONT_FIRST][row] == 0);
    /* 'L' has a left stem: the leftmost ink column is set in most rows and no ink right of it at the top. */
    CHECK(font_bit('L', 1, 3) == 1 && font_bit('L', 5, 3) == 0);
    /* '0' and 'O' differ (the zero is marked), as do 'l' and '1'. */
    CHECK(memcmp(font8x16['0' - FONT_FIRST], font8x16['O' - FONT_FIRST], FONT_H) != 0);
    CHECK(memcmp(font8x16['l' - FONT_FIRST], font8x16['1' - FONT_FIRST], FONT_H) != 0);
    /* All 95 glyphs are distinct. */
    int duplicates = 0;
    for (int a = 0; a < 95; ++a)
        for (int b = a + 1; b < 95; ++b)
            duplicates += memcmp(font8x16[a], font8x16[b], FONT_H) == 0;
    CHECK(duplicates == 0);
}

static void test_text(void)
{
    reset();
    CHECK(gfx_text(&canvas, 10, 20, 1, INK, "A") == 10 + FONT_W);
    verify_text("A", 10, 20, 1);
    CHECK(canvas.damage.count == 1);
    CHECK(canvas.damage.rect[0].x0 == 10 && canvas.damage.rect[0].y0 == 20);
    CHECK(canvas.damage.rect[0].x1 == 18 && canvas.damage.rect[0].y1 == 36);

    reset();
    CHECK(gfx_text(&canvas, 3, 5, 3, INK, "Pg@") == 3 + 3 * FONT_W * 3);
    verify_text("Pg@", 3, 5, 3);
    CHECK(canvas.damage.rect[0].x1 == 3 + 72 && canvas.damage.rect[0].y1 == 5 + 48);

    reset();
    gfx_text(&canvas, 0, 0, 2, INK, "Pulsar 0123");
    verify_text("Pulsar 0123", 0, 0, 2);

    /* Outside 0x20..0x7E: drawn as '?'. */
    reset();
    gfx_text(&canvas, 8, 8, 2, INK, "a\tb\x80");
    verify_text("a?b?", 8, 8, 2);

    /* Clipping on every side: no write outside the buffer, visible part exact. */
    reset();
    gfx_text(&canvas, -13, -7, 3, INK, "Wm#");
    verify_text("Wm#", -13, -7, 3);
    CHECK(canvas.damage.rect[0].x0 == 0 && canvas.damage.rect[0].y0 == 0);
    reset();
    gfx_text(&canvas, W - 30, H - 20, 4, INK, "Qy");
    verify_text("Qy", W - 30, H - 20, 4);
    CHECK(canvas.damage.rect[0].x1 == W && canvas.damage.rect[0].y1 == H);
    reset();
    gfx_text(&canvas, W + 5, 10, 2, INK, "gone");
    verify_text("", 0, 0, 1);
    CHECK(canvas.damage.count == 0);

    /* The empty string draws nothing and reports nothing. */
    reset();
    CHECK(gfx_text(&canvas, 50, 50, 3, INK, "") == 50);
    CHECK(canvas.damage.count == 0);
}

static void test_fill(void)
{
    reset();
    gfx_fill(&canvas, 20, 30, 40, 10, INK);
    int wrong = 0;
    for (int y = 0; y < H; ++y)
        for (int x = 0; x < W; ++x)
            wrong += at(x, y) != (x >= 20 && x < 60 && y >= 30 && y < 40 ? INK : BACKGROUND);
    CHECK(wrong == 0);
    CHECK(canvas.damage.count == 1 && canvas.damage.rect[0].x0 == 20 && canvas.damage.rect[0].x1 == 60);

    reset();
    gfx_fill(&canvas, -10, -10, 30, 30, INK);
    gfx_fill(&canvas, W - 5, H - 5, 100, 100, INK);
    gfx_fill(&canvas, 50, 50, 0, 10, INK);
    gfx_fill(&canvas, 50, 50, 10, -3, INK);
    gfx_fill(&canvas, 5000, 5000, 10, 10, INK);
    wrong = 0;
    for (int y = 0; y < H; ++y)
        for (int x = 0; x < W; ++x)
            wrong += at(x, y) != ((x < 20 && y < 20) || (x >= W - 5 && y >= H - 5) ? INK : BACKGROUND);
    CHECK(wrong == 0);
    CHECK(canvas.damage.count == 2);
    check_guards();

    reset();
    gfx_frame(&canvas, 10, 10, 50, 40, 2, INK);
    CHECK(at(10, 10) == INK && at(59, 49) == INK && at(11, 30) == INK && at(58, 30) == INK);
    CHECK(at(12, 12) == BACKGROUND && at(30, 30) == BACKGROUND && at(60, 30) == BACKGROUND);
}

static void test_damage(void)
{
    damage_t damage = {.count = 0};
    damage_add(&damage, (rect_t){10, 10, 5, 20}, W, H); /* empty */
    damage_add(&damage, (rect_t){-5, -5, 0, 0}, W, H);  /* outside */
    CHECK(damage.count == 0);
    for (int i = 0; i < DAMAGE_MAX; ++i)
        damage_add(&damage, (rect_t){i, i, i + 1, i + 1}, W, H);
    CHECK(damage.count == DAMAGE_MAX);
    /* One more: the list collapses to its bounding box, then takes the new rectangle. */
    damage_add(&damage, (rect_t){150, 100, 160, 110}, W, H);
    CHECK(damage.count == 2);
    CHECK(damage.rect[0].x0 == 0 && damage.rect[0].y0 == 0);
    CHECK(damage.rect[0].x1 == DAMAGE_MAX && damage.rect[0].y1 == DAMAGE_MAX);
    CHECK(damage.rect[1].x0 == 150 && damage.rect[1].y1 == 110);

    /* Joining: inside, overlapping and exactly adjacent rectangles cost no extra area. */
    damage.count = 0;
    damage_add(&damage, (rect_t){10, 10, 100, 58}, W, H);  /* a text row's background */
    damage_add(&damage, (rect_t){10, 10, 82, 58}, W, H);   /* its text: inside */
    CHECK(damage.count == 1 && damage.rect[0].x1 == 100);
    damage_add(&damage, (rect_t){5, 5, 120, 70}, W, H);    /* contains the first */
    CHECK(damage.count == 1 && damage.rect[0].x0 == 5 && damage.rect[0].y1 == 70);
    damage.count = 0;
    damage_add(&damage, (rect_t){40, 20, 80, 100}, W, H);  /* a bar */
    damage_add(&damage, (rect_t){48, 20, 88, 100}, W, H);  /* the bar one step further */
    CHECK(damage.count == 1 && damage.rect[0].x0 == 40 && damage.rect[0].x1 == 88);
    damage_add(&damage, (rect_t){88, 20, 100, 100}, W, H); /* exactly adjacent */
    CHECK(damage.count == 1 && damage.rect[0].x1 == 100);
    damage_add(&damage, (rect_t){100, 30, 110, 40}, W, H); /* adjacent but shorter: a union would add area */
    CHECK(damage.count == 2);
    damage_add(&damage, (rect_t){150, 0, 160, 10}, W, H);  /* far away */
    CHECK(damage.count == 3);
}

int main(void)
{
    test_font_table();
    test_text();
    test_fill();
    test_damage();
    return test_result("test_gfx");
}
