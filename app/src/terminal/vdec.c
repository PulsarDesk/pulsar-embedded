/* The console's hardware video decoder (see vdec.h). GPL-3.0-or-later.
 *
 * The caller owns every byte the decoder uses: the compute queue's memory, three workspaces, the buffers access
 * units are copied into and the buffers pictures come out in. With a pipeline depth of 1 a decode call blocks
 * until the picture is done and a flush hands it over. Pictures are 8-bit 4:2:0, luma then interleaved chroma. */
#include "vdec.h"

#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "../log.h"

/* --- the library's interface, declared from docs/spec/ps5-app-native.md 4.2-4.4 ---------------------------- */

struct vd_compute_config {
	uint64_t size;
	uint16_t pipe_id, queue_id;
	uint8_t check_memory_type, reserved0;
	uint16_t reserved1;
};
struct vd_compute_memory {
	uint64_t size, cpu_gpu_size;
	void *cpu_gpu;
};
struct vd_decoder_config {
	uint64_t size;
	uint32_t resource_type, codec_type, profile, max_level;
	int32_t max_width, max_height, max_dpb_frames;
	uint32_t pipeline_depth;
	uint64_t compute_queue, cpu_affinity;
	int32_t cpu_priority;
	uint32_t optimize_progressive, check_memory_type, reserved;
};
struct vd_decoder_memory {
	uint64_t size, cpu_size;
	void *cpu;
	uint64_t gpu_size;
	void *gpu;
	uint64_t cpu_gpu_size;
	void *cpu_gpu;
	uint64_t max_frame_size;
	uint32_t frame_alignment, reserved;
};
struct vd_input {
	uint64_t size;
	const void *unit;
	uint64_t unit_size, pts, dts, attached;
};
struct vd_frame {
	uint64_t size;
	void *buffer;
	uint64_t buffer_size;
	uint32_t accepted, reserved;
};
struct vd_output {
	uint64_t size;
	uint8_t valid, error, picture_count, pad;
	uint32_t codec, width, pitch, height, reserved;
	void *buffer;
	uint64_t buffer_size;
	uint32_t frame_format, pitch_bytes;
};
_Static_assert(sizeof(struct vd_decoder_config) == 0x48, "decoder config");
_Static_assert(sizeof(struct vd_decoder_memory) == 0x48, "decoder memory");
_Static_assert(sizeof(struct vd_input) == 0x30 && sizeof(struct vd_frame) == 0x20 && sizeof(struct vd_output) == 0x38, "decode structs");

int32_t sceVideodec2QueryComputeMemoryInfo(struct vd_compute_memory *);
int32_t sceVideodec2AllocateComputeQueue(const struct vd_compute_config *, const struct vd_compute_memory *, void **);
int32_t sceVideodec2ReleaseComputeQueue(void *);
int32_t sceVideodec2QueryDecoderMemoryInfo(const struct vd_decoder_config *, struct vd_decoder_memory *);
int32_t sceVideodec2CreateDecoder(const struct vd_decoder_config *, const struct vd_decoder_memory *, void **);
int32_t sceVideodec2DeleteDecoder(void *);
int32_t sceVideodec2Reset(void *);
int32_t sceVideodec2Decode(void *, struct vd_input *, struct vd_frame *, struct vd_output *);
int32_t sceVideodec2Flush(void *, struct vd_frame *, struct vd_output *);

int sceSysmoduleLoadModule(uint32_t id);
int64_t sceKernelGetDirectMemorySize(void);
int32_t sceKernelAllocateDirectMemory(int64_t start, int64_t end, size_t length, size_t alignment, int type, int64_t *out);
int32_t sceKernelMapDirectMemory(void **address, size_t length, int protection, int flags, int64_t start, size_t alignment);
int32_t sceKernelMapNamedFlexibleMemory(void **address, size_t length, int protection, int flags, const char *name);
int32_t sceKernelMunmap(void *address, size_t length);
int32_t sceKernelReleaseDirectMemory(int64_t start, size_t length);

enum {
	MODULE_VIDEODEC2 = 207,
	CODEC_AVC = 1,
	CODEC_HEVC = 0x000EE049,
	MEMORY_TYPE = 12,
	PROT_CPU_GPU = 0x33,
	ALIGN = 0x4000,
	UNIT_SLOT = 8 << 20, /* the largest access unit taken */
	UNIT_SLOTS = 3,
	FRAME_SLOTS = VDEC_PICTURE_SLOTS
};

/* --- memory ------------------------------------------------------------------------------------------------ */

struct block {
	void *address;
	int64_t start; /* direct memory offset; -1 for flexible memory */
	size_t size;
};

static size_t align_up(size_t v) { return (v + ALIGN - 1) & ~(size_t)(ALIGN - 1); }

static int direct_alloc(struct block *b, size_t size)
{
	memset(b, 0, sizeof *b);
	b->size = align_up(size);
	int rc = sceKernelAllocateDirectMemory(0, sceKernelGetDirectMemorySize(), b->size, ALIGN, MEMORY_TYPE, &b->start);
	if (rc) return rc;
	rc = sceKernelMapDirectMemory(&b->address, b->size, PROT_CPU_GPU, 0, b->start, ALIGN);
	if (rc) {
		sceKernelReleaseDirectMemory(b->start, b->size);
		b->address = NULL;
	}
	return rc;
}

static int flexible_alloc(struct block *b, size_t size)
{
	memset(b, 0, sizeof *b);
	b->size = align_up(size);
	b->start = -1;
	return sceKernelMapNamedFlexibleMemory(&b->address, b->size, 0x03, 0, "PulsarVdec");
}

static void block_free(struct block *b)
{
	if (!b->address) return;
	sceKernelMunmap(b->address, b->size);
	if (b->start >= 0) sceKernelReleaseDirectMemory(b->start, b->size);
	memset(b, 0, sizeof *b);
}

/* --- one decoder ------------------------------------------------------------------------------------------- */

struct vdec {
	struct vdec_config config;
	void *queue, *decoder;
	struct block compute, cpu, gpu, shared, units, frames;
	/* 10-bit streams: one 8-bit copy per picture slot (the screen reads these, as for an 8-bit stream). */
	struct block narrow;
	size_t narrow_size;
	size_t frame_size;
	unsigned next_unit, next_frame;
	int last_error;
};

static int module_rc = -1;

int vdec_global_init(void)
{
	module_rc = sceSysmoduleLoadModule(MODULE_VIDEODEC2);
	if (module_rc) return module_rc;
	/* The decoder loads its core and codec libraries on first use: do it now. */
	struct vd_compute_memory compute = {.size = sizeof compute};
	const int rc = sceVideodec2QueryComputeMemoryInfo(&compute);
	if (rc) return rc;
	/* H.264, HEVC Main, HEVC Main10. */
	for (int kind = 0; kind < 3; kind++) {
		const int hevc = kind > 0;
		struct vd_decoder_config c = {.size = sizeof c, .resource_type = 1, .codec_type = hevc ? CODEC_HEVC : CODEC_AVC,
		                              .profile = kind == 2 ? 2 : hevc ? 1 : 100, .max_level = hevc ? 153 : 51, .max_width = 3840,
		                              .max_height = hevc ? 2160 : 2176, .max_dpb_frames = 4, .pipeline_depth = 1,
		                              .cpu_affinity = 0x3f, .cpu_priority = 700, .optimize_progressive = 1};
		struct vd_decoder_memory m = {.size = sizeof m};
		sceVideodec2QueryDecoderMemoryInfo(&c, &m); /* the answer does not matter here */
	}
	return 0;
}

int vdec_last_error(const struct vdec *d) { return d ? d->last_error : module_rc; }

void vdec_close(struct vdec *d)
{
	if (!d) return;
	if (d->decoder) sceVideodec2DeleteDecoder(d->decoder);
	block_free(&d->frames);
	block_free(&d->narrow);
	block_free(&d->units);
	block_free(&d->shared);
	block_free(&d->gpu);
	block_free(&d->cpu);
	if (d->queue) sceVideodec2ReleaseComputeQueue(d->queue);
	block_free(&d->compute);
	free(d);
}

int vdec_open(struct vdec **out, const struct vdec_config *config, const char **step)
{
	*out = NULL;
	*step = "module";
	if (module_rc) return module_rc ? module_rc : -1;
	struct vdec *d = calloc(1, sizeof *d);
	if (!d) return -1;
	d->config = *config;
	int rc;
#define STEP(name, call)       \
	do {                       \
		*step = name;          \
		rc = (call);           \
		if (rc) {              \
			d->last_error = rc; \
			vdec_close(d);     \
			return rc;         \
		}                      \
	} while (0)

	struct vd_compute_memory compute = {.size = sizeof compute};
	STEP("compute memory query", sceVideodec2QueryComputeMemoryInfo(&compute));
	STEP("compute memory", direct_alloc(&d->compute, compute.cpu_gpu_size));
	compute.cpu_gpu = d->compute.address;
	compute.cpu_gpu_size = d->compute.size;
	const struct vd_compute_config queue = {.size = sizeof queue};
	STEP("compute queue", sceVideodec2AllocateComputeQueue(&queue, &compute, &d->queue));

	struct vd_decoder_config c = {.size = sizeof c, .resource_type = 1, .codec_type = config->codec == 2 ? CODEC_HEVC : CODEC_AVC,
	                              .profile = config->profile, .max_level = config->level, .max_width = config->coded_width,
	                              .max_height = config->coded_height, .max_dpb_frames = config->dpb, .pipeline_depth = 1,
	                              .compute_queue = (uint64_t)(uintptr_t)d->queue, .cpu_affinity = 0x3f, .cpu_priority = 700,
	                              .optimize_progressive = 1};
	struct vd_decoder_memory m = {.size = sizeof m};
	STEP("decoder memory query", sceVideodec2QueryDecoderMemoryInfo(&c, &m));
	if (m.cpu_size > (1u << 30) || m.gpu_size > (1u << 30) || m.cpu_gpu_size > (1u << 30) || m.max_frame_size > (64u << 20) || !m.max_frame_size) {
		*step = "decoder memory sizes";
		vdec_close(d);
		return -1;
	}
	STEP("cpu workspace", flexible_alloc(&d->cpu, m.cpu_size));
	STEP("gpu workspace", direct_alloc(&d->gpu, m.gpu_size));
	if (m.cpu_gpu_size) STEP("shared workspace", direct_alloc(&d->shared, m.cpu_gpu_size));
	m.cpu = d->cpu.address;
	m.gpu = d->gpu.address;
	m.gpu_size = d->gpu.size;
	m.cpu_gpu = d->shared.address;
	m.cpu_gpu_size = d->shared.size;
	STEP("create", sceVideodec2CreateDecoder(&c, &m, &d->decoder));
	d->frame_size = align_up(m.max_frame_size);
	STEP("unit buffers", direct_alloc(&d->units, (size_t)UNIT_SLOT * UNIT_SLOTS));
	STEP("frame buffers", direct_alloc(&d->frames, d->frame_size * FRAME_SLOTS));
	if (config->bit_depth > 8) {
		d->narrow_size = align_up((size_t)config->coded_width * config->coded_height * 3 / 2);
		STEP("8-bit copies", flexible_alloc(&d->narrow, d->narrow_size * FRAME_SLOTS));
	}
	STEP("reset", sceVideodec2Reset(d->decoder));
#undef STEP
	*step = "";
	*out = d;
	return 0;
}

int vdec_reset(struct vdec *d)
{
	const int rc = sceVideodec2Reset(d->decoder);
	if (rc) d->last_error = rc;
	return rc;
}

/* A 10-bit picture: 16-bit samples, luma `pitch` samples a row (unless `pitch_bytes` says otherwise), then the
 * interleaved chroma rows. The first one is written to /data/pulsar-ps5/frame10.bin with its numbers in the log
 * (the layout is measured from it). The 8-bit copy the screen reads keeps the top 8 of the 10 bits; where they sit
 * in the 16-bit word is read off the first rows. */
static volatile int narrow_wanted = 1;

void vdec_set_narrow(int on) { narrow_wanted = on; }

static void narrow_picture(struct vdec *d, const struct vd_output *o, struct nv12 *picture, int slot)
{
	const uint32_t pitch16 = o->pitch_bytes >= o->pitch * 2 ? o->pitch_bytes / 2 : o->pitch;
	const uint16_t *luma16 = (const uint16_t *)o->buffer;
	const uint16_t *chroma16 = luma16 + (size_t)pitch16 * o->height;
	static int dumped;
	if (!dumped) {
		dumped = 1;
		log_line("decoder: 10-bit picture: width %u height %u pitch %u pitch_bytes %u frame_format 0x%x buffer_size %llu",
		         (unsigned)o->width, (unsigned)o->height, (unsigned)o->pitch, (unsigned)o->pitch_bytes,
		         (unsigned)o->frame_format, (unsigned long long)o->buffer_size);
		const int f = open("/data/pulsar-ps5/frame10.bin", O_CREAT | O_WRONLY | O_TRUNC, 0666);
		if (f >= 0) {
			const size_t n = (size_t)pitch16 * o->height * 3; /* 1.5 planes of 16-bit samples */
			write(f, o->buffer, n < o->buffer_size ? n : (size_t)o->buffer_size);
			close(f);
		}
	}
	/* Low-aligned 10 bits never use the top six bits of the word. */
	uint16_t any = 0;
	for (uint32_t x = 0; x < o->width; ++x) any |= luma16[(size_t)(o->height / 2) * pitch16 + x];
	const uint8_t shift = (any & 0xFC00u) ? 6 : 0;
	if (!narrow_wanted) {
		/* The GPU reads the 16-bit samples itself. */
		picture->luma = picture->chroma = NULL;
		picture->pitch = 0;
		picture->luma16 = luma16;
		picture->chroma16 = chroma16;
		picture->pitch16 = pitch16;
		picture->shift16 = shift;
		return;
	}
	uint8_t *out = (uint8_t *)d->narrow.address + d->narrow_size * (size_t)slot;
	const uint32_t w = d->config.coded_width, h = d->config.coded_height;
	const uint32_t cw = w < o->width ? w : o->width;
	const unsigned down = shift + 2u;
	for (uint32_t y = 0; y < h && y < o->height; ++y) {
		const uint16_t *src = luma16 + (size_t)y * pitch16;
		uint8_t *dst = out + (size_t)y * w;
		for (uint32_t x = 0; x < cw; ++x) dst[x] = (uint8_t)(src[x] >> down);
	}
	uint8_t *cout = out + (size_t)w * h;
	for (uint32_t y = 0; y < h / 2 && y < o->height / 2; ++y) {
		const uint16_t *src = chroma16 + (size_t)y * pitch16;
		uint8_t *dst = cout + (size_t)y * w;
		for (uint32_t x = 0; x < cw; ++x) dst[x] = (uint8_t)(src[x] >> down);
	}
	picture->luma = out;
	picture->chroma = cout;
	picture->pitch = w;
	picture->luma16 = luma16;
	picture->chroma16 = chroma16;
	picture->pitch16 = pitch16;
	picture->shift16 = shift;
}

int vdec_decode(struct vdec *d, const uint8_t *unit, size_t size, uint64_t pts_us, struct nv12 *picture, int *slot, unsigned busy)
{
	if (!size || size > UNIT_SLOT) return -1;
	/* The next buffer in turn that nobody reads. */
	unsigned target = d->next_frame % FRAME_SLOTS;
	for (int i = 0; i < FRAME_SLOTS && (busy >> target & 1); ++i) target = (target + 1) % FRAME_SLOTS;
	if (busy >> target & 1) return -1;
	d->next_frame = target + 1;
	/* The decoder may still read the previous unit and write the previous picture: rotate both. */
	uint8_t *copy = (uint8_t *)d->units.address + (size_t)UNIT_SLOT * (d->next_unit++ % UNIT_SLOTS);
	memcpy(copy, unit, size);
	struct vd_input in = {.size = sizeof in, .unit = copy, .unit_size = size, .pts = pts_us, .dts = UINT64_MAX};
	struct vd_frame frame = {.size = sizeof frame, .buffer = (uint8_t *)d->frames.address + d->frame_size * target, .buffer_size = d->frame_size};
	struct vd_output o = {.size = sizeof o};
	int rc = sceVideodec2Decode(d->decoder, &in, &frame, &o);
	if (!rc && !o.error && !o.valid) {
		memset(&o, 0, sizeof o);
		o.size = sizeof o;
		rc = sceVideodec2Flush(d->decoder, &frame, &o);
	}
	if (rc || o.error) {
		d->last_error = rc ? rc : -(int)o.error;
		return rc ? rc : -1;
	}
	if (!o.valid) return 0;
	if (o.picture_count != 1 || !o.buffer || !o.pitch || o.height < d->config.visible_height || o.width < d->config.visible_width) {
		d->last_error = -2;
		return -2;
	}
	picture->luma = o.buffer;
	picture->chroma = (const uint8_t *)o.buffer + (size_t)o.pitch * o.height;
	picture->pitch = o.pitch;
	picture->width = d->config.visible_width;
	picture->height = d->config.visible_height;
	picture->luma16 = picture->chroma16 = NULL;
	/* The decoder hands back the buffer it was given; name it by address in case it ever does not. */
	const size_t offset = (size_t)((const uint8_t *)o.buffer - (const uint8_t *)d->frames.address);
	*slot = offset / d->frame_size < FRAME_SLOTS ? (int)(offset / d->frame_size) : (int)target;
	if (d->config.bit_depth > 8 && d->narrow.address) narrow_picture(d, &o, picture, *slot);
	return 1;
}
