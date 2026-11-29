/* The console's GPU through AGC: compute shaders of our own (app/shaders, compiled by tools/shaderpack).
 * GPL-3.0-or-later.
 *
 * Every screen picture is made on the GPU once its start-up self-test passed: one SDR stream (tiled_from_nv12, also
 * from a 10-bit picture read directly), split screens (tiled_split_from_nv12), one HDR10 stream
 * (tiled_hdr_from_p010), the UI layer alone (tile_blit), and FSR 1 (EASU + RCAS) for a stream smaller than its place
 * on the screen. Any failure falls back to the CPU. */
#ifndef PULSAR_TERM_GPU_H
#define PULSAR_TERM_GPU_H

#include <stddef.h>
#include <stdint.h>

#include "convert.h"

/* AGC, the shaders, the self-tests. 1 when the GPU path is on. `/data/pulsar-ps5/gpuoff` keeps it off. */
int gpu_start(void);
int gpu_on(void);
/* A screen larger than the UI layer (3840x2160; the layer is FB_WIDTH x FB_HEIGHT, doubled) can be drawn: every
 * path's GPU twin takes it; the CPU never does. */
int gpu_scaled(void);
/* The CPU converts from now on. */
void gpu_stop(void);

/* Memory the CPU and the GPU both reach (direct memory, CPU + GPU read/write), mapped once; NULL when none. */
void *gpu_memory(size_t bytes);

/* CPU writes the GPU will read: written back from the CPU's caches (a rectangle of a row-linear RGBA8 layer). */
void gpu_publish_rect(const uint32_t *layer, uint32_t stride, uint32_t x, uint32_t y, uint32_t w, uint32_t h);

/* HDR brightness: an HDR10 picture's light times `gain` (1 = as sent), on the GPU and the CPU. */
void gpu_set_hdr_gain(float gain);

/* FSR 1 for a stream smaller than its place: on / off, and RCAS sharpness in stops (0 sharpest, 2 soft). */
void gpu_set_fsr(int on, float sharpness_stops);

/* The CPU functions' GPU twins (same arguments, the UI layer from gpu_memory). Wait for the GPU. 0, or nonzero:
 * nothing was written, use the CPU. The UI layer is FB_WIDTH x FB_HEIGHT with its rectangle in its own pixels; on a
 * larger screen it is scaled up. */
int gpu_convert(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pic, const uint32_t *overlay,
                uint32_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh);
int gpu_convert_split(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pics[4], int layout,
                      const uint32_t *overlay, uint32_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh);
int gpu_convert_hdr(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pic, const uint32_t *overlay,
                    uint32_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh);
/* The UI layer alone into the rectangle x0, y0 .. x1, y1 of the screen (tile_blit; scaled up on a larger screen). */
int gpu_blit_ui(uint8_t *tiled, uint32_t width, uint32_t height, const uint32_t *layer, int x0, int y0, int x1, int y1);

#endif
