/* The console's hardware video decoder (sceVideodec2), one stream at a time. GPL-3.0-or-later.
 * Interface notes: docs/spec/ps5-app-native.md section 4. */
#ifndef PULSAR_TERM_VDEC_H
#define PULSAR_TERM_VDEC_H

#include <stddef.h>
#include <stdint.h>

#include "convert.h"

struct vdec_config {
	uint8_t codec;   /* 1 H.264, 2 HEVC */
	uint8_t profile; /* H.264 profile_idc; HEVC 1 Main, 2 Main10 */
	uint8_t level;   /* level_idc / general_level_idc */
	uint8_t dpb;     /* pictures the stream may reference, plus one */
	uint16_t coded_width, coded_height;
	uint16_t visible_width, visible_height;
	uint8_t bit_depth; /* 8 or 10 (0 = 8) */
	uint8_t hdr;       /* 1: BT.2020 / PQ (HDR10): shown on an HDR10 scanout */
};

struct vdec;

/* Once per process, before anything else touches the decoder (and before the process's view of the file system
 * changes): loads the decoder module and makes it load its codec libraries. 0 or the failing call's code. */
int vdec_global_init(void);

/* Creates a decoder. 0, or a negative code with `*step` naming the call that failed. */
int vdec_open(struct vdec **out, const struct vdec_config *config, const char **step);

/* Pictures come out in one of this many buffers. */
#define VDEC_PICTURE_SLOTS 4
/* Decodes one whole Annex-B access unit. Returns 1 with `*picture` filled and `*slot` naming its buffer, 0 when no
 * picture came out, or a negative code. The picture goes into a buffer whose bit is clear in `busy` (bit n = slot
 * n): pass the slots another thread still reads, and a picture stays valid for as long as its bit is passed.
 * After an error: call vdec_reset, then feed a keyframe with its parameter sets. */
int vdec_decode(struct vdec *d, const uint8_t *unit, size_t size, uint64_t pts_us, struct nv12 *picture, int *slot, unsigned busy);

int vdec_reset(struct vdec *d);
void vdec_close(struct vdec *d);

/* The code of the last failing decoder call (for the log). */
int vdec_last_error(const struct vdec *d);

/* 10-bit streams: whether an 8-bit copy of each picture is made for the CPU's conversion (on by default). Off when
 * the GPU reads the 16-bit picture itself; the picture's luma / chroma are then NULL. */
void vdec_set_narrow(int on);

#endif
