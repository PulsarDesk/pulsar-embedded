/* The console's GPU through AGC (see gpu.h). GPL-3.0-or-later.
 *
 * Facts used here (no Sony headers exist; every prototype is declared by hand): the call sequence of a compute
 * dispatch, the command-buffer and submit structs, the shader-object layout after sceAgcCreateShader, the buffer
 * descriptor words and the acquire / release flags, as the ps5-opengl runtime (GPL-3.0-or-later,
 * src/platform/ps5_agc_runtime_backend.c, ps5_agc_compute_run) uses them on the console. docs/agents/gpu.md. */
#include "gpu.h"

#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>

#include "display.h"
#include "log.h"
#include "sce.h"
#include "shaders/easu.h"
#include "shaders/frame.h"
#include "shaders/rcas.h"
#include "tile.h"
#include "vdec.h"

/* libSceAgc / libSceAgcDriver: imported at link time (the SDK's stubs); loading them by path is refused in the
 * title's sandbox (0x80020002). */
int32_t sceAgcInit(uint32_t version);
int32_t sceAgcCreateShader(void **program, void *header, void *code);
uint32_t *sceAgcDcbSetShRegistersIndirect(void *cb, const void *registers, uint32_t count);
uint32_t *sceAgcCbSetShRegisterRangeDirect(void *cb, uint32_t offset, const uint32_t *values, uint32_t count);
uint32_t *sceAgcCbReleaseMem(void *cb, uint8_t a, int16_t b, uint64_t c, int8_t d, void *e, uint32_t f, uint64_t g, uint16_t h,
                             uint16_t i, int8_t j, int32_t k);
uint32_t *sceAgcDcbAcquireMem(void *cb, uint8_t a, uint32_t b, uint32_t c, uint64_t address, uint64_t size, uint32_t d);
uint32_t *sceAgcCbDispatch(void *cb, uint32_t x, uint32_t y, uint32_t z, uint32_t flags);
int32_t sceAgcSuspendPoint(void);
int32_t sceAgcDriverSubmitDcb(void *submit);

typedef struct {
	uint16_t offset;
	uint16_t padding;
	uint32_t value;
} agc_register_t;

typedef struct {
	uint32_t *bottom, *top, *up, *down;
	uintptr_t callback;
	void *user_data;
	uint32_t reserved_dwords, padding;
} agc_cb_t;

typedef struct {
	void *words;
	uint32_t word_count;
	uint8_t flag;
	uint8_t padding[3];
} agc_submit_t;

enum { DMEM_TYPE = 12, PAGE = 0x4000 };
/* The control block: commands, completion marker, descriptors, parameters, HDR tables, then the shader objects. */
enum {
	AT_COMMANDS = 0x0000,
	COMMAND_BYTES = 0x3000,
	AT_MARKER = 0x3fc0,
	AT_TABLE = 0x4000, /* up to 16 descriptors */
	AT_PARAMS = 0x4200,
	PARAMS_BYTES = 0x200,
	AT_HDR = 0x4800, /* sRGB-to-linear floats, then the PQ table */
	HDR_BYTES = 1024 + 4097 * 4 + 1024 * 4, /* then the HDR brightness table */
	AT_PROGRAMS = 0x10000,
	PROGRAM_BYTES = 0xd000, /* a 4 KiB header slot, then up to 48 KiB of code */
	CONTROL_BYTES = AT_PROGRAMS + 3 * PROGRAM_BYTES,
};

struct program {
	agc_register_t *registers;
	uint32_t user_sgprs, table_dword, wave, group_x;
};

static struct {
	uint8_t *mem; /* the control block */
	struct program frame, easu, rcas;
	uint32_t sequence;
	int on, split_on, hdr_on, wide_on, ui_on, fsr_ok;
	int scaled_ok; /* screens larger than the UI layer (1440p, 4K) passed their self-tests */
	int fsr;             /* the user's choice */
	uint32_t rcas_sharp; /* FsrRcasCon's con[0] */
	uint8_t *fsr_in, *fsr_out; /* the source in RGBA8, EASU's output */
	size_t fsr_bytes;
} gpu;

static uint8_t out_of_space;
static uint8_t on_out_of_space(agc_cb_t *cb, uint32_t words, void *user)
{
	(void)cb, (void)words, (void)user;
	out_of_space = 1;
	return 0;
}

/* Writes back CPU-cached lines to memory the GPU reads, or drops stale lines before the CPU reads GPU output. */
static void flush(const void *address, size_t bytes)
{
	const uintptr_t start = (uintptr_t)address & ~(uintptr_t)63, end = (uintptr_t)address + bytes;
	for (uintptr_t at = start; at < end; at += 64) __asm__ volatile("clflush (%0)" : : "r"(at) : "memory");
	__asm__ volatile("mfence" ::: "memory");
}

static void *map_memory(size_t bytes, int64_t *physical)
{
	bytes = (bytes + PAGE - 1) & ~(size_t)(PAGE - 1);
	void *mem = NULL;
	*physical = -1;
	if (sceKernelAllocateDirectMemory(0, sceKernelGetDirectMemorySize(), bytes, PAGE, DMEM_TYPE, physical) != 0) return NULL;
	if (sceKernelMapDirectMemory(&mem, bytes, SCE_DMEM_PROT_CPU_GPU_RW, 0, *physical, PAGE) != 0) {
		sceKernelReleaseDirectMemory(*physical, bytes);
		return NULL;
	}
	return mem;
}

void *gpu_memory(size_t bytes)
{
	int64_t physical;
	return map_memory(bytes, &physical);
}

void gpu_publish_rect(const uint32_t *layer, uint32_t stride, uint32_t x, uint32_t y, uint32_t w, uint32_t h)
{
	if (!gpu.on || !layer || !w || !h) return;
	for (uint32_t row = 0; row < h; ++row) flush(layer + (size_t)(y + row) * stride + x, (size_t)w * 4u);
}

static uint32_t float_bits(float f)
{
	uint32_t u;
	memcpy(&u, &f, 4);
	return u;
}

void gpu_set_fsr(int on, float sharpness_stops)
{
	gpu.fsr = on;
	gpu.rcas_sharp = float_bits(exp2f(-sharpness_stops));
}

/* A storage-buffer descriptor (V#): address, no stride, byte size, raw 32-bit format. */
static void buffer_descriptor(uint32_t *srd, const void *address, uint64_t bytes)
{
	const uint64_t a = (uintptr_t)address;
	srd[0] = (uint32_t)a;
	srd[1] = (uint32_t)(a >> 32) & 0xffffu;
	srd[2] = bytes > 0xffffffffu ? 0xffffffffu : (uint32_t)bytes;
	srd[3] = 0x31016facu;
}

/* What one dispatch reads and writes (for the GPU cache acquires). */
struct span {
	const void *at;
	uint64_t bytes;
};

/* One dispatch of `prog` with the descriptor table (built at AT_TABLE) and the parameters (at AT_PARAMS), then a wait
 * for it. 0, or negative. */
static int run(const struct program *prog, uint32_t groups, const struct span *spans, unsigned count)
{
	uint8_t *mem = gpu.mem;
	uint32_t user[16] = {0};
	user[prog->table_dword] = (uint32_t)(uintptr_t)(mem + AT_TABLE);
	const uint32_t tmpring = 0;
	uint32_t *words = (uint32_t *)(mem + AT_COMMANDS);
	agc_cb_t cb = {words, words + COMMAND_BYTES / 4, words, words + COMMAND_BYTES / 4, (uintptr_t)on_out_of_space, NULL, 0, 0};
	volatile uint64_t *marker = (volatile uint64_t *)(mem + AT_MARKER);
	const uint32_t done = 0x50550000u | (++gpu.sequence & 0xffffu);
	out_of_space = 0;
	int ok = sceAgcDcbSetShRegistersIndirect(&cb, prog->registers, 8) != NULL &&
	         sceAgcCbSetShRegisterRangeDirect(&cb, 0x218, &tmpring, 1) != NULL &&
	         sceAgcCbSetShRegisterRangeDirect(&cb, 0x240, user, prog->user_sgprs) != NULL;
	ok = ok && sceAgcDcbAcquireMem(&cb, 0, 0, 0x4380, (uintptr_t)(mem + AT_TABLE), AT_PROGRAMS - AT_TABLE, 0xa0) != NULL;
	for (unsigned i = 0; ok && i < count; ++i)
		if (spans[i].at && spans[i].bytes)
			ok = sceAgcDcbAcquireMem(&cb, 0, 0, 0x4380, (uintptr_t)spans[i].at, spans[i].bytes, 0xa0) != NULL;
	ok = ok && sceAgcCbDispatch(&cb, groups, 1, 1, prog->wave == 32 ? 0x8000u : 0u) != NULL;
	/* Completion: the shader's writes leave the GPU caches, then the marker is written for the CPU. */
	ok = ok && sceAgcCbReleaseMem(&cb, 40, 0x30c, 0, 0, NULL, 0, 0, 0, 0, 0, 0) != NULL &&
	     sceAgcDcbAcquireMem(&cb, 1, 0, 0x9000, (uintptr_t)marker, 32, 400) != NULL &&
	     sceAgcCbReleaseMem(&cb, 40, 0, 1, 3, (void *)marker, 2, done, 0, 1, 0, 0) != NULL;
	if (!ok || out_of_space) return -2;
	agc_submit_t submit = {words, (uint32_t)(cb.up - words), 0, {0}};
	flush(mem + AT_COMMANDS, (size_t)((uint8_t *)cb.up - (mem + AT_COMMANDS)));
	flush(mem + AT_MARKER, 64);
	flush(mem + AT_TABLE, AT_HDR - AT_TABLE);
	if (sceAgcDriverSubmitDcb(&submit) != 0) return -3;
	sceAgcSuspendPoint();
	const uint64_t started = now_us();
	for (unsigned spins = 0;; ++spins) {
		flush((const void *)marker, 8);
		if ((uint32_t)*marker == done) return 0;
		if (now_us() - started > 200000u) return -4; /* the GPU did not answer */
		if (spins > 64) sceKernelUsleep(20);
		else __asm__ volatile("pause");
	}
}

/* A failure that is not about the arguments turns the GPU off for the run (and the 8-bit copies back on). */
static int checked(int rc)
{
	if (rc == -3 || rc == -4) {
		log_line("gpu: dispatch failed (%d): the CPU converts from now on", rc);
		gpu_stop();
	}
	return rc;
}

/* ---- frame.comp --------------------------------------------------------------------------------------------- */

/* One pane of the frame shader: its picture's planes (the bytes the GPU may read) and its placement. */
struct pane {
	const void *luma, *chroma;
	uint64_t luma_bytes, chroma_bytes;
	uint32_t place[8]; /* dx dy dw dh sx sy sw sh */
	uint32_t pitch, shift, wide;
};

enum { MODE_SDR = 0, MODE_HDR = 1, MODE_UI = 3 };
enum { P_HEADER = 16, P_PANE = 12 }; /* frame.comp's Params: 16 words, then 12 a pane */

struct frame_job {
	uint8_t *out; /* tiled, or row-linear with `linear` */
	uint64_t out_bytes;
	uint32_t width, height, mode, linear;
	uint32_t rx, ry, rw, rh; /* the region worked on */
	const struct pane *panes;
	unsigned count;
	const uint32_t *overlay; /* uw x uh (0: FB_WIDTH x FB_HEIGHT), its rectangle in the screen's pixels */
	uint32_t overlay_stride, ox, oy, ow, oh, uw, uh;
};

/* The UI layer's rectangle (in its own pixels) on a width x height screen: scaled, a pixel more around it for the
 * filter. */
static void screen_box(uint32_t width, uint32_t height, uint32_t *ox, uint32_t *oy, uint32_t *ow, uint32_t *oh)
{
	if ((width == FB_WIDTH && height == FB_HEIGHT) || !*ow || !*oh) return;
	uint64_t x0 = *ox ? *ox - 1u : 0, y0 = *oy ? *oy - 1u : 0, x1 = (uint64_t)*ox + *ow + 1u, y1 = (uint64_t)*oy + *oh + 1u;
	x0 = x0 * width / FB_WIDTH, y0 = y0 * height / FB_HEIGHT;
	x1 = (x1 * width + FB_WIDTH - 1u) / FB_WIDTH, y1 = (y1 * height + FB_HEIGHT - 1u) / FB_HEIGHT;
	if (x1 > width) x1 = width;
	if (y1 > height) y1 = height;
	*ox = (uint32_t)x0, *oy = (uint32_t)y0, *ow = (uint32_t)(x1 - x0), *oh = (uint32_t)(y1 - y0);
}

static int run_frame(const struct frame_job *j)
{
	uint8_t *mem = gpu.mem;
	if (!mem || (j->width & 3u) || (j->rx & 3u) || (j->rw & 3u) || !j->rw || !j->rh || j->count > 4) return -1;
	const uint32_t uw = j->uw ? j->uw : FB_WIDTH, uh = j->uh ? j->uh : FB_HEIGHT;
	const uint64_t overlay_bytes = j->overlay ? (uint64_t)j->overlay_stride * uh * 4u : 4u;
	uint32_t *table = (uint32_t *)(mem + AT_TABLE), *params = (uint32_t *)(mem + AT_PARAMS);
	memset(params, 0, PARAMS_BYTES);
	struct span spans[12];
	unsigned n = 0;
	for (unsigned k = 0; k < 4; ++k) {
		const int used = k < j->count && j->panes[k].luma;
		const struct pane *q = &j->panes[k];
		buffer_descriptor(table + 4 * k, used ? q->luma : (const void *)params, used ? q->luma_bytes : 4);
		buffer_descriptor(table + 4 * (4 + k), used ? q->chroma : (const void *)params, used ? q->chroma_bytes : 4);
		if (!used) continue;
		uint32_t *w = params + P_HEADER + P_PANE * k;
		memcpy(w, q->place, sizeof q->place);
		w[8] = q->pitch, w[9] = q->shift, w[10] = 1, w[11] = q->wide;
		spans[n++] = (struct span){q->luma, q->luma_bytes};
		spans[n++] = (struct span){q->chroma, q->chroma_bytes};
	}
	buffer_descriptor(table + 32, j->out, j->out_bytes);
	buffer_descriptor(table + 36, params, PARAMS_BYTES);
	buffer_descriptor(table + 40, j->overlay ? (const void *)j->overlay : (const void *)params, overlay_bytes);
	buffer_descriptor(table + 44, mem + AT_HDR, HDR_BYTES);
	spans[n++] = (struct span){j->out, j->out_bytes};
	if (j->overlay) spans[n++] = (struct span){j->overlay, overlay_bytes};
	params[0] = j->width, params[1] = j->height, params[2] = j->mode, params[3] = j->count;
	params[4] = j->overlay ? j->ox : 0, params[5] = j->overlay ? j->oy : 0, params[6] = j->overlay ? j->ow : 0;
	params[7] = j->overlay ? j->oh : 0, params[8] = j->overlay_stride, params[9] = j->linear;
	params[10] = j->rx, params[11] = j->ry, params[12] = j->rw, params[13] = j->rh;
	params[14] = uw, params[15] = uh;
	const uint32_t groups = ((j->rw / 4u) * j->rh + gpu.frame.group_x - 1u) / gpu.frame.group_x;
	return run(&gpu.frame, groups, spans, n);
}

/* An 8-bit picture, or a 10-bit one read directly (its top 8 bits, as vdec's 8-bit copy), as a pane. */
static int sdr_pane(struct pane *q, const struct nv12 *pic, const uint32_t place[8], int prefer_wide)
{
	memset(q, 0, sizeof *q);
	memcpy(q->place, place, sizeof q->place);
	if (pic->luma16 && pic->chroma16 && pic->pitch16 && (prefer_wide || !pic->luma)) {
		if (!gpu.wide_on) return -1;
		q->luma = pic->luma16, q->chroma = pic->chroma16;
		q->luma_bytes = (uint64_t)pic->pitch16 * 2u * pic->height;
		q->chroma_bytes = (uint64_t)pic->pitch16 * 2u * ((pic->height + 1) / 2);
		q->pitch = pic->pitch16, q->shift = pic->shift16 + 2u, q->wide = 1;
		return 0;
	}
	if (!pic->luma || !pic->chroma) return -1;
	q->luma = pic->luma, q->chroma = pic->chroma;
	q->luma_bytes = (uint64_t)pic->pitch * pic->height;
	q->chroma_bytes = (uint64_t)pic->pitch * ((pic->height + 1) / 2);
	q->pitch = pic->pitch;
	return 0;
}

/* ---- FSR 1: the picture in RGBA8 at its own size, EASU to its place's size, RCAS into the screen ------------- */

static int run_fsr(uint8_t *tiled, uint32_t width, uint32_t height, const struct pane *src, const uint32_t *overlay,
                   uint32_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh)
{
	const uint32_t *pl = src->place; /* dx dy dw dh sx sy sw sh */
	const uint32_t sw = pl[6], sh = pl[7], dw = pl[2], dh = pl[3];
	const uint32_t sstride = (sw + 3u) & ~3u;
	if ((uint64_t)sstride * sh * 4u > gpu.fsr_bytes || (uint64_t)dw * dh * 4u > gpu.fsr_bytes) return -1;
	/* 1: the shown part of the picture, row-linear RGBA8 (the same arithmetic as the CPU). */
	struct pane in = *src;
	const uint32_t at[8] = {0, 0, sw, sh, pl[4], pl[5], sw, sh};
	memcpy(in.place, at, sizeof at);
	struct frame_job a = {gpu.fsr_in, (uint64_t)sstride * sh * 4u, sstride, sh, MODE_SDR, 1, 0, 0, sstride, sh, &in, 1, NULL, 0, 0, 0, 0, 0, 0, 0};
	int rc = run_frame(&a);
	if (rc) return rc;
	/* 2: EASU. */
	uint8_t *mem = gpu.mem;
	uint32_t *table = (uint32_t *)(mem + AT_TABLE), *params = (uint32_t *)(mem + AT_PARAMS);
	memset(params, 0, PARAMS_BYTES);
	buffer_descriptor(table + 0, gpu.fsr_in, (uint64_t)sstride * sh * 4u);
	buffer_descriptor(table + 4, gpu.fsr_out, (uint64_t)dw * dh * 4u);
	buffer_descriptor(table + 8, params, PARAMS_BYTES);
	params[0] = sw, params[1] = sh, params[2] = sstride, params[3] = dw, params[4] = dh, params[5] = dw;
	const float rw = 1.0f / (float)sw, rh = 1.0f / (float)sh;
	const uint32_t con[16] = {
		float_bits((float)sw / (float)dw), float_bits((float)sh / (float)dh), float_bits(0.5f * (float)sw / (float)dw - 0.5f),
		float_bits(0.5f * (float)sh / (float)dh - 0.5f), float_bits(rw), float_bits(rh), float_bits(rw), float_bits(-rh),
		float_bits(-rw), float_bits(2.0f * rh), float_bits(rw), float_bits(2.0f * rh), float_bits(0.0f), float_bits(4.0f * rh), 0, 0,
	};
	memcpy(params + 8, con, sizeof con);
	const struct span sb[2] = {{gpu.fsr_in, (uint64_t)sstride * sh * 4u}, {gpu.fsr_out, (uint64_t)dw * dh * 4u}};
	rc = run(&gpu.easu, (dw * dh + gpu.easu.group_x - 1u) / gpu.easu.group_x, sb, 2);
	if (rc) return rc;
	/* 3: RCAS into the tiled screen, black around, the UI layer on top. */
	memset(params, 0, PARAMS_BYTES);
	const uint64_t target_bytes = tiled_size(width, height);
	const uint64_t overlay_bytes = overlay ? (uint64_t)overlay_stride * FB_HEIGHT * 4u : 4u;
	if (overlay) screen_box(width, height, &ox, &oy, &ow, &oh);
	buffer_descriptor(table + 0, gpu.fsr_out, (uint64_t)dw * dh * 4u);
	buffer_descriptor(table + 4, tiled, target_bytes);
	buffer_descriptor(table + 8, params, PARAMS_BYTES);
	buffer_descriptor(table + 12, overlay ? (const void *)overlay : (const void *)params, overlay_bytes);
	params[0] = width, params[1] = height, params[2] = pl[0], params[3] = pl[1], params[4] = dw, params[5] = dh, params[6] = dw;
	params[7] = overlay ? ox : 0, params[8] = overlay ? oy : 0, params[9] = overlay ? ow : 0, params[10] = overlay ? oh : 0;
	params[11] = overlay_stride, params[12] = FB_WIDTH, params[13] = FB_HEIGHT;
	params[16] = gpu.rcas_sharp; /* con (uvec4: aligned to 16 bytes = word 16) */
	const struct span sc[3] = {{gpu.fsr_out, (uint64_t)dw * dh * 4u}, {tiled, target_bytes}, {overlay, overlay ? overlay_bytes : 0}};
	return run(&gpu.rcas, ((width / 4u) * height + gpu.rcas.group_x - 1u) / gpu.rcas.group_x, sc, 3);
}

/* ---- the screen's paths ---------------------------------------------------------------------------------------- */

int gpu_convert(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pic, const uint32_t *overlay,
                uint32_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh)
{
	if (!gpu.on || ((width != FB_WIDTH || height != FB_HEIGHT) && !gpu.scaled_ok)) return -1;
	uint32_t place[8];
	struct pane q;
	convert_placement(pic->width, pic->height, width, height, place);
	if (sdr_pane(&q, pic, place, 1)) return -1;
	/* Smaller than its place on the screen: FSR 1. */
	if (gpu.fsr && gpu.fsr_ok && (place[2] > place[6] || place[3] > place[7])) {
		const int rc = run_fsr(tiled, width, height, &q, overlay, overlay_stride, ox, oy, ow, oh);
		if (rc == 0 || rc == -3 || rc == -4) return checked(rc);
	}
	if (overlay) screen_box(width, height, &ox, &oy, &ow, &oh);
	struct frame_job j = {tiled, tiled_size(width, height), width, height, MODE_SDR, 0, 0, 0, width, height, &q, 1,
	                      overlay, overlay_stride, ox, oy, ow, oh, 0, 0};
	return checked(run_frame(&j));
}

int gpu_convert_split(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pics[4], int layout,
                      const uint32_t *overlay, uint32_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh)
{
	if (!gpu.split_on || ((width != FB_WIDTH || height != FB_HEIGHT) && !gpu.scaled_ok)) return -1;
	struct pane_rect rect[4];
	const int count = split_rects(layout, width, height, rect);
	struct pane q[4];
	memset(q, 0, sizeof q);
	for (int k = 0; k < count; ++k) {
		if (!pics[k]) continue; /* black */
		uint32_t place[8];
		split_place(&rect[k], pics[k]->width, pics[k]->height, place);
		if (sdr_pane(&q[k], pics[k], place, 1)) return -1;
	}
	if (overlay) screen_box(width, height, &ox, &oy, &ow, &oh);
	struct frame_job j = {tiled, tiled_size(width, height), width, height, MODE_SDR, 0, 0, 0, width, height, q, (unsigned)count,
	                      overlay, overlay_stride, ox, oy, ow, oh, 0, 0};
	return checked(run_frame(&j));
}

int gpu_convert_hdr(uint8_t *tiled, uint32_t width, uint32_t height, const struct nv12 *pic, const uint32_t *overlay,
                    uint32_t overlay_stride, uint32_t ox, uint32_t oy, uint32_t ow, uint32_t oh)
{
	if (!gpu.hdr_on || !pic->luma16 || !pic->chroma16 || !pic->pitch16) return -1;
	if ((width != FB_WIDTH || height != FB_HEIGHT) && !gpu.scaled_ok) return -1;
	/* Stretched to the screen, as tiled_hdr_from_p010. */
	struct pane q = {pic->luma16, pic->chroma16, (uint64_t)pic->pitch16 * 2u * pic->height,
	                 (uint64_t)pic->pitch16 * 2u * ((pic->height + 1) / 2), {0, 0, width, height, 0, 0, pic->width, pic->height},
	                 pic->pitch16, pic->shift16, 0};
	if (overlay) screen_box(width, height, &ox, &oy, &ow, &oh);
	struct frame_job j = {tiled, tiled_size(width, height), width, height, MODE_HDR, 0, 0, 0, width, height, &q, 1,
	                      overlay, overlay_stride, ox, oy, ow, oh, 0, 0};
	return checked(run_frame(&j));
}

int gpu_blit_ui(uint8_t *tiled, uint32_t width, uint32_t height, const uint32_t *layer, int x0, int y0, int x1, int y1)
{
	const int same = width == FB_WIDTH && height == FB_HEIGHT;
	if (!gpu.ui_on || !layer || (!same && !gpu.scaled_ok)) return -1;
	if (x0 < 0) x0 = 0;
	if (y0 < 0) y0 = 0;
	if (x1 > (int)width) x1 = (int)width;
	if (y1 > (int)height) y1 = (int)height;
	if (x0 >= x1 || y0 >= y1) return 0;
	/* Small rectangles are quicker on the CPU than a dispatch. */
	if (same && (uint64_t)(x1 - x0) * (uint64_t)(y1 - y0) < 150000u) return -1;
	const uint32_t rx = (uint32_t)x0 & ~3u, ry = (uint32_t)y0 & ~3u;
	uint32_t ry1 = ((uint32_t)y1 + 3u) & ~3u;
	if (ry1 > height) ry1 = height;
	const uint32_t rw = (((uint32_t)x1 + 3u) & ~3u) - rx;
	struct frame_job j = {tiled, tiled_size(width, height), width, height, MODE_UI, 0, rx, ry, rw, ry1 - ry, NULL, 0,
	                      layer, FB_WIDTH, 0, 0, 0, 0, 0, 0};
	return checked(run_frame(&j));
}

int gpu_on(void) { return gpu.on; }

void gpu_set_hdr_gain(float gain)
{
	convert_set_hdr_gain(gain);
	if (!gpu.mem) return;
	uint32_t *table = (uint32_t *)(gpu.mem + AT_HDR + 1024 + 4097 * 4);
	convert_hdr_gain_table(table);
	flush(table, 1024 * 4);
}

int gpu_scaled(void) { return gpu.on && gpu.split_on && gpu.ui_on && gpu.scaled_ok; }

void gpu_stop(void)
{
	gpu.on = gpu.split_on = gpu.hdr_on = gpu.wide_on = gpu.ui_on = gpu.fsr_ok = gpu.scaled_ok = 0;
	vdec_set_narrow(1);
}

/* ---- self-tests: the GPU against the CPU ---------------------------------------------------------------------- */

/* Test data in one GPU-readable block: a picture (8- or 16-bit), the GPU's and the CPU's targets, a UI layer of
 * every alpha (a third transparent, a third opaque, a third in between), an 8-bit copy for 10-bit tests. */
struct test {
	uint8_t *data, *luma, *chroma, *target, *want, *narrow;
	uint32_t *layer;
	int64_t physical;
	size_t total, target_bytes;
	uint32_t pitch;
};

static int test_open(struct test *t, uint32_t width, uint32_t height, uint32_t pw, uint32_t ph, int wide, int flat)
{
	memset(t, 0, sizeof *t);
	const uint32_t bytes = wide ? 2u : 1u;
	t->pitch = (pw + 255u) & ~255u; /* in samples */
	const size_t luma_bytes = (size_t)t->pitch * ph * bytes, chroma_bytes = (size_t)t->pitch * (ph / 2) * bytes;
	t->target_bytes = tiled_size(width, height);
	const size_t layer_bytes = (size_t)width * height * 4u, narrow_bytes = (size_t)t->pitch * ph * 3 / 2;
#define UP(v) (((v) + PAGE - 1) & ~(size_t)(PAGE - 1))
	const size_t at_chroma = UP(luma_bytes), at_target = at_chroma + UP(chroma_bytes), at_want = at_target + UP(t->target_bytes);
	const size_t at_layer = at_want + UP(t->target_bytes), at_narrow = at_layer + UP(layer_bytes);
	t->total = at_narrow + UP(narrow_bytes);
#undef UP
	t->data = map_memory(t->total, &t->physical);
	if (!t->data) return -1;
	t->luma = t->data, t->chroma = t->data + at_chroma, t->target = t->data + at_target, t->want = t->data + at_want;
	t->layer = (uint32_t *)(t->data + at_layer), t->narrow = t->data + at_narrow;
	uint32_t seed = 12345u + pw;
	if (flat) {
		memset(t->luma, 120, luma_bytes);
		for (size_t i = 0; i < chroma_bytes; i += 2) t->chroma[i] = 100, t->chroma[i + 1] = 150;
	} else if (wide) {
		/* 10-bit samples, high-aligned (shift 6), covering the whole range. */
		uint16_t *l = (uint16_t *)t->luma, *c = (uint16_t *)t->chroma;
		for (size_t i = 0; i < luma_bytes / 2; ++i) seed = seed * 1103515245u + 12345u, l[i] = (uint16_t)(((i * 7u + (seed >> 22)) & 1023u) << 6);
		for (size_t i = 0; i < chroma_bytes / 2; ++i) seed = seed * 1103515245u + 12345u, c[i] = (uint16_t)(((seed >> 22) & 1023u) << 6);
	} else {
		for (size_t i = 0; i < luma_bytes; ++i) seed = seed * 1103515245u + 12345u, t->luma[i] = (uint8_t)(i + (seed >> 24));
		for (size_t i = 0; i < chroma_bytes; ++i) seed = seed * 1103515245u + 12345u, t->chroma[i] = (uint8_t)((i >> 3) ^ (seed >> 25));
	}
	for (size_t i = 0; i < (size_t)width * height; ++i) {
		seed = seed * 1103515245u + 12345u;
		const uint32_t a = (i % 3 == 0) ? 0u : (i % 3 == 1) ? 255u : (seed >> 24);
		t->layer[i] = (seed & 0x00ffffffu) | (a << 24);
	}
	memset(t->target, 0x5a, t->target_bytes);
	memset(t->want, 0x5a, t->target_bytes);
	flush(t->data, t->total);
	return 0;
}

static void test_close(struct test *t)
{
	sceKernelMunmap(t->data, t->total);
	sceKernelReleaseDirectMemory(t->physical, t->total);
}

/* GPU against CPU, pixel by pixel; `slack`: the largest difference allowed per channel (10-bit for HDR's float blend,
 * 8-bit for FSR against its expectation). */
static long test_compare(struct test *t, uint32_t width, uint32_t height, const char *what, uint64_t gpu_us, uint64_t cpu_us,
                         unsigned slack, int ten_bits)
{
	flush(t->target, t->target_bytes);
	long wrong = 0;
	for (uint32_t y = 0; y < height; ++y)
		for (uint32_t x = 0; x < width; ++x) {
			const size_t o = tiled_offset(x, y, width);
			uint32_t g, c;
			memcpy(&g, t->target + o, 4);
			memcpy(&c, t->want + o, 4);
			if (g == c) continue;
			int bad = 1;
			if (slack) {
				bad = 0;
				const int bits = ten_bits ? 10 : 8, mask = (1 << bits) - 1;
				for (int k = 0; k < 3; ++k) {
					const int d = (int)((g >> (bits * k)) & (unsigned)mask) - (int)((c >> (bits * k)) & (unsigned)mask);
					if (d > (int)slack || d < -(int)slack) bad = 1;
				}
				if (ten_bits ? (g >> 30) != (c >> 30) : (int)(g >> 24) - (int)(c >> 24) > (int)slack || (int)(c >> 24) - (int)(g >> 24) > (int)slack)
					bad = 1;
			}
			if (!bad) continue;
			if (wrong < 3) log_line("gpu: %s: pixel %u,%u gpu %08x cpu %08x layer %08x", what, x, y, g, c, t->layer[(size_t)y * width + x]);
			++wrong;
		}
	log_line("gpu: self-test %s: %ld wrong pixels; gpu %llu us, cpu %llu us", what, wrong, (unsigned long long)gpu_us,
	         (unsigned long long)cpu_us);
	test_close(t);
	return wrong;
}

static long self_test_sdr(uint32_t width, uint32_t height, uint32_t pw, uint32_t ph)
{
	struct test t;
	if (test_open(&t, width, height, pw, ph, 0, 0)) return -10;
	const uint32_t ox = 1277, oy = 3, ow = 640, oh = height - 10; /* ragged edges */
	const struct nv12 pic = {t.luma, t.chroma, t.pitch, pw, ph, NULL, NULL, 0, 0};
	uint32_t place[8];
	struct pane q;
	convert_placement(pw, ph, width, height, place);
	sdr_pane(&q, &pic, place, 0);
	struct frame_job j = {t.target, t.target_bytes, width, height, MODE_SDR, 0, 0, 0, width, height, &q, 1, t.layer, width, ox, oy, ow, oh, width, height};
	uint64_t started = now_us();
	const int rc = run_frame(&j);
	const uint64_t gpu_us = now_us() - started;
	started = now_us();
	tiled_from_nv12(t.want, width, height, &pic, (const uint8_t *)t.layer, (size_t)width * 4u, ox, oy, ow, oh);
	tiled_flush(); /* (non-temporal stores) */
	const uint64_t cpu_us = now_us() - started;
	char what[64];
	snprintf(what, sizeof what, "%ux%u from %ux%u", width, height, pw, ph);
	const long wrong = test_compare(&t, width, height, what, gpu_us, cpu_us, 0, 0);
	return rc ? -11 : wrong;
}

static long self_test_wide(uint32_t width, uint32_t height, uint32_t pw, uint32_t ph)
{
	/* A 10-bit picture shown in SDR: read directly against vdec's 8-bit copy through the CPU. */
	struct test t;
	if (test_open(&t, width, height, pw, ph, 1, 0)) return -10;
	const uint16_t *l16 = (const uint16_t *)t.luma, *c16 = (const uint16_t *)t.chroma;
	uint8_t *nl = t.narrow, *nc = t.narrow + (size_t)t.pitch * ph;
	for (size_t i = 0; i < (size_t)t.pitch * ph; ++i) nl[i] = (uint8_t)(l16[i] >> 8);
	for (size_t i = 0; i < (size_t)t.pitch * (ph / 2); ++i) nc[i] = (uint8_t)(c16[i] >> 8);
	const struct nv12 narrow = {nl, nc, t.pitch, pw, ph, NULL, NULL, 0, 0};
	const struct nv12 wide = {NULL, NULL, 0, pw, ph, l16, c16, t.pitch, 6};
	const uint32_t ox = 100, oy = 900, ow = 1600, oh = 150;
	uint32_t place[8];
	struct pane q;
	convert_placement(pw, ph, width, height, place);
	const int saved = gpu.wide_on;
	gpu.wide_on = 1;
	sdr_pane(&q, &wide, place, 1);
	gpu.wide_on = saved;
	struct frame_job j = {t.target, t.target_bytes, width, height, MODE_SDR, 0, 0, 0, width, height, &q, 1, t.layer, width, ox, oy, ow, oh, width, height};
	uint64_t started = now_us();
	const int rc = run_frame(&j);
	const uint64_t gpu_us = now_us() - started;
	started = now_us();
	tiled_from_nv12(t.want, width, height, &narrow, (const uint8_t *)t.layer, (size_t)width * 4u, ox, oy, ow, oh);
	tiled_flush();
	const uint64_t cpu_us = now_us() - started;
	const long wrong = test_compare(&t, width, height, "10-bit in SDR", gpu_us, cpu_us, 0, 0);
	return rc ? -11 : wrong;
}

static long self_test_split(uint32_t width, uint32_t height)
{
	/* Two by two: three panes from one 1280x720 picture at different starts, the fourth black. */
	struct test t;
	if (test_open(&t, width, height, 1280, 720, 0, 0)) return -10;
	const struct nv12 a = {t.luma, t.chroma, t.pitch, 1280, 720, NULL, NULL, 0, 0};
	const struct nv12 b = {t.luma + t.pitch * 8, t.chroma + t.pitch * 4, t.pitch, 1280, 704, NULL, NULL, 0, 0};
	const struct nv12 c = {t.luma + 64, t.chroma + 64, t.pitch, 1024, 720, NULL, NULL, 0, 0};
	const struct nv12 *pics[4] = {&a, &b, NULL, &c};
	const uint32_t ox = 100, oy = 500, ow = 1700, oh = 300;
	uint64_t started = now_us();
	const int saved = gpu.split_on;
	gpu.split_on = 1;
	const int rc = gpu_convert_split(t.target, width, height, pics, 3, t.layer, width, ox, oy, ow, oh);
	gpu.split_on = saved;
	const uint64_t gpu_us = now_us() - started;
	started = now_us();
	tiled_split_from_nv12(t.want, width, height, pics, 3, (const uint8_t *)t.layer, (size_t)width * 4u, ox, oy, ow, oh);
	tiled_flush();
	const uint64_t cpu_us = now_us() - started;
	const long wrong = test_compare(&t, width, height, "split two by two", gpu_us, cpu_us, 0, 0);
	return rc ? -11 : wrong;
}

static long self_test_hdr(uint32_t width, uint32_t height, uint32_t pw, uint32_t ph)
{
	struct test t;
	if (test_open(&t, width, height, pw, ph, 1, 0)) return -10;
	struct nv12 pic = {t.luma, t.chroma, t.pitch, pw, ph, (const uint16_t *)t.luma, (const uint16_t *)t.chroma, t.pitch, 6};
	const uint32_t ox = 1277, oy = 3, ow = 640, oh = height - 10;
	uint64_t started = now_us();
	const int saved = gpu.hdr_on;
	gpu.hdr_on = 1;
	const int rc = gpu_convert_hdr(t.target, width, height, &pic, t.layer, width, ox, oy, ow, oh);
	gpu.hdr_on = saved;
	const uint64_t gpu_us = now_us() - started;
	started = now_us();
	tiled_hdr_from_p010(t.want, width, height, &pic, (const uint8_t *)t.layer, (size_t)width * 4u, ox, oy, ow, oh);
	tiled_flush();
	const uint64_t cpu_us = now_us() - started;
	char what[64];
	snprintf(what, sizeof what, "HDR %ux%u from %ux%u", width, height, pw, ph);
	const long wrong = test_compare(&t, width, height, what, gpu_us, cpu_us, 2, 1);
	return rc ? -11 : wrong;
}

static long self_test_ui(uint32_t width, uint32_t height)
{
	struct test t;
	if (test_open(&t, width, height, 256, 16, 0, 0)) return -10;
	const int x0 = 13, y0 = 7, x1 = 1901, y1 = 1077; /* ragged */
	const int saved = gpu.ui_on;
	gpu.ui_on = 1;
	uint64_t started = now_us();
	const int rc = gpu_blit_ui(t.target, width, height, t.layer, x0, y0, x1, y1);
	const uint64_t gpu_us = now_us() - started;
	gpu.ui_on = saved;
	started = now_us();
	tile_blit(t.want, t.layer, width, height, x0, y0, x1, y1, 1);
	__asm__ volatile("sfence" ::: "memory");
	const uint64_t cpu_us = now_us() - started;
	const long wrong = test_compare(&t, width, height, "UI layer copy", gpu_us, cpu_us, 0, 0);
	return rc ? -11 : wrong;
}

static long self_test_fsr(uint32_t width, uint32_t height)
{
	/* A flat picture stays flat through EASU and RCAS: every pixel its colour (the CPU's), within a step. */
	struct test t;
	if (test_open(&t, width, height, 960, 540, 0, 1)) return -10;
	const struct nv12 pic = {t.luma, t.chroma, t.pitch, 960, 540, NULL, NULL, 0, 0};
	uint32_t place[8];
	struct pane q;
	convert_placement(960, 540, width, height, place);
	sdr_pane(&q, &pic, place, 0);
	uint64_t started = now_us();
	const int rc = run_fsr(t.target, width, height, &q, NULL, 0, 0, 0, 0, 0);
	const uint64_t gpu_us = now_us() - started;
	tiled_from_nv12(t.want, width, height, &pic, NULL, 0, 0, 0, 0, 0);
	tiled_flush();
	const long wrong = test_compare(&t, width, height, "FSR 1 960x540 to 1920x1080", gpu_us, 0, 2, 0);
	return rc ? -11 : wrong;
}

/* The CPU's twin of ui_layer.glsl's ui_at (the same float steps; may differ by a step). */
static uint32_t ui_pack(const float v[4])
{
	uint32_t out = 0;
	for (int i = 0; i < 4; ++i) {
		float f = v[i] + 0.5f;
		f = f < 0.0f ? 0.0f : f > 255.0f ? 255.0f : f;
		out |= (uint32_t)f << (8 * i);
	}
	return out;
}

static uint32_t ui_at_cpu(const uint32_t *layer, uint32_t x, uint32_t y, uint32_t width, uint32_t height, int blend)
{
	const uint32_t uw = FB_WIDTH, uh = FB_HEIGHT, s = FB_WIDTH;
	if (uw * 2u == width && uh * 2u == height) return layer[(y >> 1) * s + (x >> 1)];
	float fx = ((float)x + 0.5f) * (float)uw / (float)width - 0.5f, fy = ((float)y + 0.5f) * (float)uh / (float)height - 0.5f;
	fx = fx < 0.0f ? 0.0f : fx > (float)(uw - 1u) ? (float)(uw - 1u) : fx;
	fy = fy < 0.0f ? 0.0f : fy > (float)(uh - 1u) ? (float)(uh - 1u) : fy;
	const uint32_t x0 = (uint32_t)fx, y0 = (uint32_t)fy, x1 = x0 + 1u < uw ? x0 + 1u : uw - 1u, y1 = y0 + 1u < uh ? y0 + 1u : uh - 1u;
	const float ax = fx - (float)x0, ay = fy - (float)y0;
	const uint32_t c[4] = {layer[y0 * s + x0], layer[y0 * s + x1], layer[y1 * s + x0], layer[y1 * s + x1]};
	const float w[4] = {(1.0f - ax) * (1.0f - ay), ax * (1.0f - ay), (1.0f - ax) * ay, ax * ay};
	float v[4] = {0, 0, 0, 0}, a = 0;
	for (int k = 0; k < 4; ++k) {
		const float ca = (float)(c[k] >> 24);
		a += ca * w[k];
		for (int i = 0; i < 4; ++i) v[i] += (float)((c[k] >> (8 * i)) & 255u) * (blend ? ca * w[k] : w[k]);
	}
	if (!blend) return ui_pack(v);
	if (a < 0.5f) return 0;
	for (int i = 0; i < 3; ++i) v[i] /= a;
	v[3] = a;
	return ui_pack(v);
}

static uint32_t blend8_cpu(uint32_t px, uint32_t o)
{
	const uint32_t a = o >> 24;
	if (a == 0) return px;
	uint32_t out = 0xff000000u;
	for (uint32_t i = 0; i < 24; i += 8) {
		const uint32_t v = ((o >> i) & 255u) * a + ((px >> i) & 255u) * (255u - a) + 128u;
		out |= ((v + (v >> 8)) >> 8) << i;
	}
	return out;
}

/* A screen larger than the UI layer: a 1080p picture placed on it with the layer scaled on top (or the layer
 * alone), against the CPU (the video bit for bit, the layer within two steps). */
static long self_test_scaled(uint32_t width, uint32_t height, int ui_alone)
{
	struct test t;
	if (test_open(&t, width, height, 1920, 1080, 0, 0)) return -10;
	const struct nv12 pic = {t.luma, t.chroma, t.pitch, 1920, 1080, NULL, NULL, 0, 0};
	uint32_t ox = 601, oy = 333, ow = 517, oh = 299; /* the layer's own pixels */
	const int saved_on = gpu.on, saved_ui = gpu.ui_on, saved_scaled = gpu.scaled_ok, saved_fsr = gpu.fsr;
	gpu.on = gpu.ui_on = gpu.scaled_ok = 1;
	gpu.fsr = 0; /* (the video bit for bit: placed, not upscaled) */
	uint64_t started = now_us();
	int rc;
	uint32_t bx = ox, by = oy, bw = ow, bh = oh;
	screen_box(width, height, &bx, &by, &bw, &bh);
	if (ui_alone)
		rc = gpu_blit_ui(t.target, width, height, t.layer, (int)bx, (int)by, (int)(bx + bw), (int)(by + bh));
	else
		rc = gpu_convert(t.target, width, height, &pic, t.layer, FB_WIDTH, ox, oy, ow, oh);
	const uint64_t gpu_us = now_us() - started;
	gpu.on = saved_on, gpu.ui_on = saved_ui, gpu.scaled_ok = saved_scaled, gpu.fsr = saved_fsr;
	started = now_us();
	if (!ui_alone) {
		tiled_from_nv12(t.want, width, height, &pic, NULL, 0, 0, 0, 0, 0);
		tiled_flush();
	}
	/* The layer: inside the box only (the GPU's copy covers whole 4-pixel groups of rows around it). */
	const uint32_t x0 = ui_alone ? bx & ~3u : bx, x1 = ui_alone ? ((bx + bw + 3u) & ~3u) : bx + bw;
	const uint32_t y0 = ui_alone ? by & ~3u : by, y1r = ui_alone ? ((by + bh + 3u) & ~3u) : by + bh;
	const uint32_t y1 = y1r > height ? height : y1r;
	for (uint32_t y = y0; y < y1; ++y)
		for (uint32_t x = x0; x < x1 && x < width; ++x) {
			const size_t o = tiled_offset(x, y, width);
			uint32_t px;
			memcpy(&px, t.want + o, 4);
			px = ui_alone ? ui_at_cpu(t.layer, x, y, width, height, 0) : blend8_cpu(px, ui_at_cpu(t.layer, x, y, width, height, 1));
			memcpy(t.want + o, &px, 4);
		}
	flush(t.want, t.target_bytes);
	const uint64_t cpu_us = now_us() - started;
	char what[64];
	snprintf(what, sizeof what, "%s %ux%u", ui_alone ? "UI layer scaled to" : "1080p picture and UI scaled to", width, height);
	const long wrong = test_compare(&t, width, height, what, gpu_us, cpu_us, 2, 0); /* (float filter: a step or two) */
	return rc ? -11 : wrong;
}

/* ---- start-up --------------------------------------------------------------------------------------------------- */

static int load_program(struct program *p, uint8_t *slot, const uint8_t *const *headers, const uint32_t *header_sizes,
                        const uint8_t *const *codes, const uint32_t *code_sizes, uint32_t hi, uint32_t user_sgprs,
                        uint32_t table_dword, uint32_t wave, uint32_t group_x, const char *name)
{
	if (header_sizes[hi] > 0x1000 || code_sizes[hi] > PROGRAM_BYTES - 0x1000) return -1;
	memcpy(slot, headers[hi], header_sizes[hi]);
	memcpy(slot + 0x1000, codes[hi], code_sizes[hi]);
	void *program = NULL;
	const int rc = sceAgcCreateShader(&program, slot, slot + 0x1000);
	agc_register_t *registers = *(agc_register_t **)(slot + 0x20);
	if (rc != 0 || program != slot || registers != (agc_register_t *)(slot + 0x60) || slot[0x5c] != 8) {
		log_line("gpu: sceAgcCreateShader(%s) 0x%08x", name, (unsigned)rc);
		return -1;
	}
	*p = (struct program){registers, user_sgprs, table_dword, wave, group_x};
	return 0;
}

int gpu_start(void)
{
	struct stat off;
	if (stat("/data/pulsar-ps5/gpuoff", &off) == 0) {
		log_line("gpu: off (/data/pulsar-ps5/gpuoff)");
		return 0;
	}
	int rc = sceAgcInit(8);
	if (rc != 0) {
		log_line("gpu: sceAgcInit(8) 0x%08x: the CPU converts", (unsigned)rc);
		return 0;
	}
	uint8_t *mem = gpu_memory(CONTROL_BYTES);
	const uint32_t hi = mem ? (uint32_t)((uintptr_t)(mem + AT_TABLE) >> 32) : 99;
	if (!mem || hi >= 16 || (uint32_t)((uintptr_t)(mem + CONTROL_BYTES - 1) >> 32) != hi) {
		log_line("gpu: no control block (%p): the CPU converts", (void *)mem);
		return 0;
	}
	memset(mem, 0, CONTROL_BYTES);
	convert_hdr_tables((float *)(mem + AT_HDR), (uint32_t *)(mem + AT_HDR + 1024));
	convert_hdr_gain_table((uint32_t *)(mem + AT_HDR + 1024 + 4097 * 4));
	uint8_t *slots = mem + AT_PROGRAMS;
	if (load_program(&gpu.frame, slots, frame_headers, frame_header_sizes, frame_codes, frame_code_sizes, hi, frame_user_sgprs,
	                 frame_table_dword, frame_wave, frame_group_x, "frame") ||
	    load_program(&gpu.easu, slots + PROGRAM_BYTES, easu_headers, easu_header_sizes, easu_codes, easu_code_sizes, hi,
	                 easu_user_sgprs, easu_table_dword, easu_wave, easu_group_x, "easu") ||
	    load_program(&gpu.rcas, slots + 2 * PROGRAM_BYTES, rcas_headers, rcas_header_sizes, rcas_codes, rcas_code_sizes, hi,
	                 rcas_user_sgprs, rcas_table_dword, rcas_wave, rcas_group_x, "rcas")) {
		log_line("gpu: the shaders could not be made: the CPU converts");
		return 0;
	}
	flush(mem, CONTROL_BYTES);
	gpu.mem = mem;
	/* FSR's two pictures (the source in RGBA8, EASU's output), up to the screen's size each. */
	gpu.fsr_bytes = (size_t)3840 * 2176 * 4;
	gpu.fsr_in = gpu_memory(gpu.fsr_bytes);
	gpu.fsr_out = gpu.fsr_in ? gpu_memory(gpu.fsr_bytes) : NULL;
	if (!gpu.fsr_in || !gpu.fsr_out) {
		gpu.fsr_bytes = (size_t)1920 * 1088 * 4; /* (the memory of a failed try stays mapped: start-up only) */
		gpu.fsr_in = gpu_memory(gpu.fsr_bytes);
		gpu.fsr_out = gpu_memory(gpu.fsr_bytes);
	}
	if (!gpu.rcas_sharp) gpu_set_fsr(1, 0.2f);
	/* Each path is used only when the GPU makes the same picture as the CPU. */
	const long a = self_test_sdr(1920, 1080, 1920, 1080), b = self_test_sdr(1920, 1080, 1280, 720);
	gpu.on = a == 0 && b == 0;
	gpu.split_on = gpu.on && self_test_split(1920, 1080) == 0;
	gpu.hdr_on = gpu.on && self_test_hdr(1920, 1080, 1920, 1080) == 0 && self_test_hdr(1920, 1080, 1280, 720) == 0;
	if (gpu.hdr_on) {
		/* HDR brightness at 2x: the GPU's table against the CPU's. */
		gpu_set_hdr_gain(2.0f);
		gpu.hdr_on = self_test_hdr(1920, 1080, 1920, 1080) == 0;
		gpu_set_hdr_gain(1.0f);
	}
	gpu.wide_on = gpu.on && self_test_wide(1920, 1080, 1920, 1080) == 0 && self_test_wide(1920, 1080, 1280, 720) == 0;
	gpu.ui_on = gpu.on && self_test_ui(1920, 1080) == 0;
	gpu.fsr_ok = gpu.on && gpu.fsr_in && gpu.fsr_out && self_test_fsr(1920, 1080) == 0;
	gpu.scaled_ok = gpu.on && gpu.ui_on && self_test_scaled(3840, 2160, 0) == 0 && self_test_scaled(3840, 2160, 1) == 0;
	/* 10-bit streams in SDR: the GPU reads the 16-bit samples; no 8-bit copy is made. */
	vdec_set_narrow(!gpu.wide_on);
	log_line("gpu: one stream %s, split %s, HDR %s, 10-bit in SDR %s, UI copy %s, FSR 1 %s (up to %zu bytes), 4K screen %s "
	         "(shader variant %u)",
	         gpu.on ? "GPU" : "CPU", gpu.split_on ? "GPU" : "CPU", gpu.hdr_on ? "GPU" : "CPU", gpu.wide_on ? "GPU" : "CPU",
	         gpu.ui_on ? "GPU" : "CPU", gpu.fsr_ok ? "ready" : "off", gpu.fsr_bytes, gpu.scaled_ok ? "ready" : "off", hi);
	return gpu.on;
}
