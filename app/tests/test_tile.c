/* test_tile.c - host tests of the tiling-mode-0 layout (src/tile.h) against the properties
 * the specification states for it (docs/spec/ps5-app-native.md section 3a), and of the blit
 * against a pixel-by-pixel reference. */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "../src/tile.h"
#include "check.h"

/* The equation exactly as the specification words it, one output bit at a time. */
static uint32_t reference_offset_in_block(unsigned x, unsigned y)
{
#define X(n) ((x >> (n)) & 1u)
#define Y(n) ((y >> (n)) & 1u)
    return X(0) << 2 | X(1) << 3 | Y(0) << 4 | Y(1) << 5 | Y(2) << 6 | X(2) << 7 | (X(3) ^ Y(3)) << 8 |
           (X(4) ^ Y(4)) << 9 | (X(6) ^ Y(5)) << 10 | (X(5) ^ Y(6)) << 11 | Y(3) << 12 | X(4) << 13 |
           Y(6) << 14 | X(6) << 15;
#undef X
#undef Y
}

static void test_equation(void)
{
    /* Hand-computed single-bit cases. */
    CHECK(tile_offset(0, 0, 1920) == 0);
    CHECK(tile_offset(1, 0, 1920) == 0x0004);
    CHECK(tile_offset(2, 0, 1920) == 0x0008);
    CHECK(tile_offset(4, 0, 1920) == 0x0080);
    CHECK(tile_offset(8, 0, 1920) == 0x0100);
    CHECK(tile_offset(16, 0, 1920) == 0x2200);
    CHECK(tile_offset(32, 0, 1920) == 0x0800);
    CHECK(tile_offset(64, 0, 1920) == 0x8400);
    CHECK(tile_offset(0, 1, 1920) == 0x0010);
    CHECK(tile_offset(0, 4, 1920) == 0x0040);
    CHECK(tile_offset(0, 8, 1920) == 0x1100);
    CHECK(tile_offset(0, 16, 1920) == 0x0200);
    CHECK(tile_offset(0, 32, 1920) == 0x0400);
    CHECK(tile_offset(0, 64, 1920) == 0x4800);
    CHECK(tile_offset(8, 8, 1920) == 0x1000);   /* x3 ^ y3 cancels in bit 8 */
    CHECK(tile_offset(16, 16, 1920) == 0x2000); /* x4 ^ y4 cancels in bit 9 */

    for (unsigned y = 0; y < 128; ++y)
        for (unsigned x = 0; x < 128; ++x)
            CHECK(tile_offset(x, y, 128) == reference_offset_in_block(x, y));
}

static void test_block_properties(void)
{
    /* One 128x128 block is 65,536 bytes and the mapping pixel -> 4-byte slot is a bijection. */
    static uint8_t used[TILE_BLOCK_BYTES / 4];
    memset(used, 0, sizeof used);
    for (unsigned y = 0; y < 128; ++y) {
        for (unsigned x = 0; x < 128; ++x) {
            const size_t offset = tile_offset(x, y, 128);
            CHECK(offset < TILE_BLOCK_BYTES);
            CHECK((offset & 3) == 0);
            if (offset < TILE_BLOCK_BYTES)
                ++used[offset / 4];
        }
    }
    int holes = 0, doubles = 0;
    for (size_t i = 0; i < sizeof used; ++i) {
        holes += used[i] == 0;
        doubles += used[i] > 1;
    }
    CHECK(holes == 0);
    CHECK(doubles == 0);
    CHECK(128 * 128 * 4 == TILE_BLOCK_BYTES);

    for (unsigned y = 0; y < 128; ++y) {
        for (unsigned x = 0; x < 128; x += 4) {
            /* Four pixels are one contiguous run of 16 bytes. */
            const size_t base = tile_offset(x, y, 128);
            CHECK((base & 15) == 0);
            for (unsigned i = 1; i < 4; ++i)
                CHECK(tile_offset(x + i, y, 128) == base + 4 * i);
        }
    }
    for (unsigned y = 0; y < 128; y += 4) {
        for (unsigned x = 0; x < 128; x += 4) {
            /* A 4x4 cell is one 64-byte cache line, rows 16 bytes apart. */
            const size_t base = tile_offset(x, y, 128);
            CHECK((base & 63) == 0);
            for (unsigned row = 1; row < 4; ++row)
                CHECK(tile_offset(x, y + row, 128) == base + 16 * row);
        }
    }
    for (unsigned y = 0; y < 128; y += 8) {
        for (unsigned x = 0; x < 128; x += 8) {
            /* An 8x8 micro-tile is 256 contiguous bytes: two 4-pixel-wide columns of 8 rows. */
            const size_t base = tile_offset(x, y, 128);
            CHECK((base & 255) == 0);
            for (unsigned dy = 0; dy < 8; ++dy)
                for (unsigned dx = 0; dx < 8; ++dx)
                    CHECK(tile_offset(x + dx, y + dy, 128) == base + (dx >> 2) * 128 + dy * 16 + (dx & 3) * 4);
        }
    }
}

static void test_block_grid(void)
{
    /* Block index = (y >> 7) * ceil(width / 128) + (x >> 7); 1920 pixels are 15 blocks. */
    CHECK(tile_offset(128, 0, 1920) == 1 * TILE_BLOCK_BYTES);
    CHECK(tile_offset(1919, 0, 1920) / TILE_BLOCK_BYTES == 14);
    CHECK(tile_offset(0, 128, 1920) == 15 * (size_t)TILE_BLOCK_BYTES);
    CHECK(tile_offset(1919, 1079, 1920) / TILE_BLOCK_BYTES == 8 * 15 + 14);
    CHECK(tile_offset(300, 500, 1920) == (3 * 15 + 2) * (size_t)TILE_BLOCK_BYTES + tile_offset(300 & 127, 500 & 127, 128));
    CHECK(tile_offset(129, 0, 130) == TILE_BLOCK_BYTES + 4); /* a partial last column still is a block */
    CHECK(tile_offset(0, 128, 130) == 2 * (size_t)TILE_BLOCK_BYTES);

    CHECK(tile_buffer_bytes(1920, 1080) == 8847360u);   /* 135 blocks = 8.4375 MiB */
    CHECK(tile_buffer_bytes(3840, 2160) == 33423360u);  /* 510 blocks = 31.875 MiB */
    CHECK(tile_buffer_bytes(128, 128) == TILE_BLOCK_BYTES);
    CHECK(tile_buffer_bytes(129, 129) == 4 * (size_t)TILE_BLOCK_BYTES);
    for (unsigned y = 0; y < 1080; y += 7)
        for (unsigned x = 0; x < 1920; x += 5)
            CHECK(tile_offset(x, y, 1920) + 4 <= tile_buffer_bytes(1920, 1080));
}

#define CANARY 0xa5
#define UNTOUCHED 0xdeadbeefu

typedef struct {
    unsigned width, height;
    uint32_t *linear;
    uint8_t *tiled; /* tile_buffer_bytes + a canary zone before and after */
    size_t bytes;
} image_t;

static image_t image_new(unsigned width, unsigned height)
{
    image_t image = {width, height, NULL, NULL, tile_buffer_bytes(width, height)};
    image.linear = malloc((size_t)width * height * 4);
    image.tiled = malloc(image.bytes + 512);
    memset(image.tiled, CANARY, image.bytes + 512);
    for (size_t i = 0; i < (size_t)width * height; ++i)
        image.linear[i] = (uint32_t)(i * 2654435761u) | 1u; /* never equal to UNTOUCHED's pattern by accident */
    for (size_t at = 0; at < image.bytes; at += 4) {
        const uint32_t value = UNTOUCHED;
        memcpy(image.tiled + 256 + at, &value, 4);
    }
    return image;
}

static uint32_t tiled_pixel(const image_t *image, unsigned x, unsigned y)
{
    uint32_t value;
    memcpy(&value, image->tiled + 256 + tile_offset(x, y, image->width), 4);
    return value;
}

static void image_check_canaries(const image_t *image)
{
    int broken = 0;
    for (size_t i = 0; i < 256; ++i)
        broken += image->tiled[i] != CANARY || image->tiled[256 + image->bytes + i] != CANARY;
    CHECK(broken == 0);
}

/* After blitting [x0,x1) x [y0,y1): inside the rectangle grown to 4x4 cells the tiled buffer
 * equals the linear image, outside it nothing was written. */
static void blit_and_verify(image_t *image, int x0, int y0, int x1, int y1)
{
    for (size_t at = 0; at < image->bytes; at += 4) {
        const uint32_t value = UNTOUCHED;
        memcpy(image->tiled + 256 + at, &value, 4);
    }
    const size_t lines = tile_blit(image->tiled + 256, image->linear, image->width, image->height, x0, y0, x1, y1, 1);

    int cx0 = x0 < 0 ? 0 : x0, cy0 = y0 < 0 ? 0 : y0;
    int cx1 = x1 > (int)image->width ? (int)image->width : x1;
    int cy1 = y1 > (int)image->height ? (int)image->height : y1;
    const int empty = cx0 >= cx1 || cy0 >= cy1;
    const int gx0 = cx0 & ~3, gy0 = cy0 & ~3, gx1 = (cx1 + 3) & ~3, gy1 = (cy1 + 3) & ~3;
    int wrong_inside = 0, wrong_outside = 0;
    for (unsigned y = 0; y < image->height; ++y) {
        for (unsigned x = 0; x < image->width; ++x) {
            const int inside = !empty && (int)x >= gx0 && (int)x < gx1 && (int)y >= gy0 && (int)y < gy1;
            const uint32_t value = tiled_pixel(image, x, y);
            if (inside)
                wrong_inside += value != image->linear[(size_t)y * image->width + x];
            else
                wrong_outside += value != UNTOUCHED;
        }
    }
    CHECK(wrong_inside == 0);
    CHECK(wrong_outside == 0);
    CHECK(lines == (empty ? 0u : (size_t)((gx1 - gx0) / 4) * (size_t)((gy1 - gy0) / 4)));
    image_check_canaries(image);
}

static void test_blit(void)
{
    image_t frame = image_new(1920, 1080);
    blit_and_verify(&frame, 0, 0, 1920, 1080);     /* whole frame: 129,600 lines */
    blit_and_verify(&frame, 0, 0, 1, 1);
    blit_and_verify(&frame, 1919, 1079, 1920, 1080);
    blit_and_verify(&frame, 125, 125, 131, 131);   /* across a block corner */
    blit_and_verify(&frame, 96, 172, 1824, 220);   /* one text row of the title */
    blit_and_verify(&frame, 1001, 3, 1002, 1077);  /* a one-pixel column */
    blit_and_verify(&frame, -50, -50, 70, 70);     /* clipped at the top-left */
    blit_and_verify(&frame, 1900, 1060, 3000, 3000);
    blit_and_verify(&frame, 500, 500, 500, 600);   /* empty */
    blit_and_verify(&frame, 2000, 0, 2100, 100);   /* fully outside */
    srand(12345);
    for (int i = 0; i < 40; ++i) {
        const int x = rand() % 2100 - 90, y = rand() % 1260 - 90;
        blit_and_verify(&frame, x, y, x + rand() % 400, y + rand() % 300);
    }
    free(frame.linear);
    free(frame.tiled);

    image_t odd = image_new(260, 131); /* partial blocks; height not a multiple of 4 */
    blit_and_verify(&odd, 0, 0, 260, 131);
    blit_and_verify(&odd, 250, 126, 260, 131);
    blit_and_verify(&odd, 127, 127, 129, 129);
    free(odd.linear);
    free(odd.tiled);

    /* A width that is not a multiple of 4 is refused, not blitted wrongly. */
    image_t bad = image_new(130, 8);
    CHECK(tile_blit(bad.tiled + 256, bad.linear, 130, 8, 0, 0, 130, 8, 0) == 0);
    image_check_canaries(&bad);
    free(bad.linear);
    free(bad.tiled);
}

int main(void)
{
    test_equation();
    test_block_properties();
    test_block_grid();
    test_blit();
    return test_result("test_tile");
}
