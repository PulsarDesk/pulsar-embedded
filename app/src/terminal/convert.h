/* Pixels into the console's scan-out buffer. GPL-3.0-or-later.
 *
 * The buffer VideoOut scans out (RGBA8, tiling mode 0) is not row-linear (docs/spec/ps5-app-native.md, 3a): it is a
 * grid of 128x128-pixel blocks of 65,536 bytes; inside a block, 8x8 "micro tiles" of 256 bytes sit in a bit-mixed
 * order; inside a micro tile the left 4 columns come first (8 rows x 16 bytes), then the right 4. So the unit of
 * work is 4 pixels of one row: 16 contiguous, 16-byte-aligned bytes. Everything here writes whole micro tiles with
 * non-temporal stores (the buffer is write-combining memory, never read back). */
#ifndef PULSAR_TERM_CONVERT_H
#define PULSAR_TERM_CONVERT_H

#include <stddef.h>
#include <stdint.h>

/* Bytes a tiled buffer of this size needs. */
size_t tiled_size(uint32_t width, uint32_t height);

/* Byte offset of pixel (x, y): the reference form of the layout, one pixel at a time. */
size_t tiled_offset(uint32_t x, uint32_t y, uint32_t width);

/* Copies the rectangle of a row-linear RGBA8 picture (`stride` bytes per row, same size as the buffer) into the
 * tiled buffer. The rectangle is widened to whole micro tiles. */
void tiled_blit_rgba(uint8_t *tiled, uint32_t width, uint32_t height, const uint8_t *linear, size_t stride,
                     uint32_t x, uint32_t y, uint32_t w, uint32_t h);

/* A decoded 8-bit 4:2:0 picture: luma `pitch` bytes per row, interleaved CbCr rows behind it. */
struct nv12 {
	const uint8_t *luma;
	const uint8_t *chroma;
	uint32_t pitch;
	uint32_t width, height; /* visible size */
	/* For a 10-bit stream: the decoder's own 16-bit picture (the 8-bit planes above are made from it), its row
	 * pitch in samples, and where the 10 bits sit (6: high-aligned, 0: low). NULL for an 8-bit stream. */
	const uint16_t *luma16;
	const uint16_t *chroma16;
	uint32_t pitch16;
	uint8_t shift16;
};

/* Fills the whole tiled buffer from the picture (BT.709, limited range), scaled to the buffer's size by nearest
 * neighbour when the sizes differ. `overlay` (row-linear RGBA8 of the buffer's size, straight alpha) is blended on
 * top inside the rectangle `ox, oy, ow, oh`; pass NULL or an empty rectangle for none. */
void tiled_from_nv12(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pic,
                     const uint8_t *overlay, size_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh);

/* How a picture of another shape fills the screen in tiled_from_nv12: 0 stretched to the whole screen, 1 fitted
 * whole (black bars), 2 filling the screen (the overhang is cut off). */
void convert_set_fit(int mode);

/* Where a pw x ph picture goes on a width x height screen in the current fit mode: dx, dy, dw, dh on the screen,
 * then sx, sy, sw, sh in the picture (what the GPU shader takes). */
/* The HDR UI-layer tables (sRGB to linear, linear to 10-bit PQ at 203 nits), as tiled_hdr_from_p010 uses them. */
void convert_hdr_tables(float srgb[256], uint32_t pq[4097]);
/* HDR brightness: the video's light times `gain` (1 = as sent, PQ clipped at 10000 nits), for tiled_hdr_from_p010
 * and, as a 1024-entry table of 10-bit PQ codes, for the GPU (convert_hdr_gain_table). */
void convert_set_hdr_gain(float gain);
void convert_hdr_gain_table(uint32_t out[1024]);

void convert_placement(uint32_t pw, uint32_t ph, uint32_t width, uint32_t height, uint32_t out[8]);

/* The same for an HDR10 picture (`pic->luma16` set: 10-bit BT.2020, PQ, limited range) into an HDR10 buffer
 * (R10G10B10A2, red low): the PQ signal passes through, only the matrix is applied. The overlay (sRGB) is put at
 * SDR reference white (203 nits) in BT.2020/PQ before it is blended. */
void tiled_hdr_from_p010(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pic,
                         const uint8_t *overlay, size_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh);

/* Split screen: where the panes sit for a layout (1 side by side, 2 one above the other, 3 two by two), each half
 * the screen's width and height, on whole micro tiles. Returns how many panes the layout has. */
struct pane_rect {
	uint32_t x, y, w, h;
};
int split_rects(int layout, uint32_t width, uint32_t height, struct pane_rect out[4]);
/* Where a pw x ph picture goes in pane `r`: placed by the fit mode (convert_set_fit) inside it, as
 * convert_placement's dx dy dw dh sx sy sw sh, on the screen. */
void split_place(const struct pane_rect *r, uint32_t pw, uint32_t ph, uint32_t out[8]);

/* The whole tiled buffer from up to four pictures (NULL = that pane black), each scaled into its pane by nearest
 * neighbour, black around them, with the overlay blended on top as in tiled_from_nv12. 8-bit pictures only (a
 * 10-bit stream's 8-bit copy). */
void tiled_split_from_nv12(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pics[4], int layout,
                           const uint8_t *overlay, size_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh);

/* Makes the stores above visible to the scan-out (call once after a frame's writes). */
void tiled_flush(void);

#endif
