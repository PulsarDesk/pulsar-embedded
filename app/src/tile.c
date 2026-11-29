/* tile.c - blit of a row-linear RGBA8 image into a tiling-mode-0 VideoOut buffer (spec 3a). */
#include "tile.h"

#include <string.h>

static uint16_t x_table[TILE_BLOCK_PIXELS];
static uint16_t y_table[TILE_BLOCK_PIXELS];
static int tables_ready;

static void build_tables(void)
{
    for (unsigned i = 0; i < TILE_BLOCK_PIXELS; ++i) {
        x_table[i] = (uint16_t)tile_x_bits(i);
        y_table[i] = (uint16_t)tile_y_bits(i);
    }
    tables_ready = 1;
}

size_t tile_buffer_bytes(unsigned width, unsigned height)
{
    const size_t columns = (width + TILE_BLOCK_PIXELS - 1) / TILE_BLOCK_PIXELS;
    const size_t rows = (height + TILE_BLOCK_PIXELS - 1) / TILE_BLOCK_PIXELS;
    return columns * rows * TILE_BLOCK_BYTES;
}

size_t tile_blit(uint8_t *tiled, const uint32_t *linear, unsigned width, unsigned height,
                 int x0, int y0, int x1, int y1, int flush)
{
    if (!tables_ready)
        build_tables();
    if (x0 < 0)
        x0 = 0;
    if (y0 < 0)
        y0 = 0;
    if (x1 > (int)width)
        x1 = (int)width;
    if (y1 > (int)height)
        y1 = (int)height;
    if (x0 >= x1 || y0 >= y1 || (width & 3u) != 0)
        return 0;

    /* Grow to whole 4x4 cells: one cell is one 64-byte line of the tiled buffer. (To the
     * right the loop below does it by itself: it copies four pixels at a time.) */
    x0 &= ~3;
    y0 &= ~3;
    y1 = (y1 + 3) & ~3;
    if (y1 > (int)height)
        y1 = (int)height; /* a last band of fewer than four rows */

    const size_t blocks_per_row = (width + TILE_BLOCK_PIXELS - 1) / TILE_BLOCK_PIXELS;
    size_t lines = 0;
    for (int band = y0; band < y1; band += 4) {
        const int rows = y1 - band < 4 ? y1 - band : 4;
        uint8_t *block_row = tiled + (size_t)(band >> 7) * blocks_per_row * TILE_BLOCK_BYTES;
        const uint32_t y_bits = y_table[band & 127];
        const uint32_t *source = linear + (size_t)band * width;
        for (int x = x0; x < x1; x += 4) {
            /* Rows band..band+3 differ only in offset bits 4-5: 16 bytes apart in one line. */
            uint8_t *cell = block_row + ((size_t)(x >> 7) << 16) + (x_table[x & 127] ^ y_bits);
            for (int row = 0; row < rows; ++row)
                memcpy(cell + 16 * row, source + (size_t)row * width + x, 16);
            if (flush)
                tile_flush_line(cell);
            ++lines;
        }
    }
    if (flush)
        tile_flush_done();
    return lines;
}
