/* tile.h - pixel layout of a VideoOut buffer registered with tiling mode 0 (spec 3a).
 *
 * The buffer is not row-linear. It is a grid of 128x128-pixel blocks of 65,536 bytes each:
 *
 *     block index = (y >> 7) * ceil(width / 128) + (x >> 7)
 *
 * Inside a block the 16-bit byte offset of a pixel comes from the low seven bits of x and y
 * (x0 = bit 0 of x, and so on):
 *
 *     bit  2 = x0        bit  7 = x2          bit 12 = y3
 *     bit  3 = x1        bit  8 = x3 ^ y3     bit 13 = x4
 *     bit  4 = y0        bit  9 = x4 ^ y4     bit 14 = y6
 *     bit  5 = y1        bit 10 = x6 ^ y5     bit 15 = x6
 *     bit  6 = y2        bit 11 = x5 ^ y6     (bits 0-1: the byte inside the pixel)
 *
 * Every term is x-only or y-only, so the offset is tile_x_bits(x) ^ tile_y_bits(y): two
 * 128-entry tables. Consequences used by the blit:
 *   - four pixels x..x+3 (x a multiple of 4) are 16 contiguous bytes;
 *   - a 4x4 pixel cell (x and y multiples of 4) is exactly one 64-byte cache line.
 *
 * Pure C, no console calls: the same file is compiled into the host unit tests.
 */
#ifndef PULSAR_TILE_H
#define PULSAR_TILE_H

#include <stddef.h>
#include <stdint.h>

#define TILE_BLOCK_PIXELS 128u
#define TILE_BLOCK_BYTES 65536u

/* Contribution of the low seven bits of x (resp. y) to the in-block byte offset. */
static inline uint32_t tile_x_bits(unsigned x)
{
    return ((x << 2) & 0x000cu)    /* x0, x1 -> bits 2, 3 */
           ^ ((x << 5) & 0x0380u)  /* x2, x3, x4 -> bits 7, 8, 9 */
           ^ ((x << 4) & 0x0400u)  /* x6 -> bit 10 */
           ^ ((x << 6) & 0x0800u)  /* x5 -> bit 11 */
           ^ ((x << 9) & 0xa000u); /* x4 -> bit 13, x6 -> bit 15 */
}

static inline uint32_t tile_y_bits(unsigned y)
{
    return ((y << 4) & 0x0070u)    /* y0, y1, y2 -> bits 4, 5, 6 */
           ^ ((y << 5) & 0x0f00u)  /* y3, y4, y5, y6 -> bits 8, 9, 10, 11 */
           ^ ((y << 9) & 0x1000u)  /* y3 -> bit 12 */
           ^ ((y << 8) & 0x4000u); /* y6 -> bit 14 */
}

/* Byte offset of pixel (x, y) in a tiled buffer that is `width` pixels wide. */
static inline size_t tile_offset(unsigned x, unsigned y, unsigned width)
{
    const size_t blocks_per_row = (width + TILE_BLOCK_PIXELS - 1) / TILE_BLOCK_PIXELS;
    const size_t block = (size_t)(y >> 7) * blocks_per_row + (x >> 7);
    return block * TILE_BLOCK_BYTES + (tile_x_bits(x) ^ tile_y_bits(y));
}

/* Scanout memory is write-combining: after writing, every 64-byte line is pushed out with
 * clflush and the batch is closed with mfence (spec 3a). Only x86-64 has these; on another
 * CPU (host unit tests) both are no-ops. */
#if defined(__x86_64__)
static inline void tile_flush_line(const void *address)
{
    __asm__ volatile("clflush (%0)" : : "r"(address) : "memory");
}
static inline void tile_flush_done(void)
{
    __asm__ volatile("mfence" : : : "memory");
}
#else
static inline void tile_flush_line(const void *address)
{
    (void)address;
}
static inline void tile_flush_done(void)
{
}
#endif

/* Bytes a tiled buffer of width x height pixels needs (whole blocks). */
size_t tile_buffer_bytes(unsigned width, unsigned height);

/* Copy the rectangle [x0, x1) x [y0, y1) of a row-linear RGBA8 image (`width` pixels per row)
 * into the tiled buffer. The rectangle is clipped to the image and grown outward to whole
 * 4x4 cells, so `width` must be a multiple of 4. When `flush` is non-zero each written cache
 * line is flushed and the call ends with the fence, as scanout memory needs.
 * Returns the number of 64-byte cache lines written. */
size_t tile_blit(uint8_t *tiled, const uint32_t *linear, unsigned width, unsigned height,
                 int x0, int y0, int x1, int y1, int flush);

#endif
