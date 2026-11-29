/* vdec_probe.c - see vdec_probe.h. GPL-3.0-or-later. */
#include "vdec_probe.h"

#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#include "log.h"
#include "vdec.h"

#define TRIGGER "/data/pulsar-ps5/vdecprobe"
#define SAMPLE "/data/pulsar-ps5/captest-hevc-1080p.h265"
#define MAX_DECODERS 4
#define MAX_UNITS 2048

static uint64_t probe_now_us(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000u + (uint64_t)ts.tv_nsec / 1000u;
}

/* The start of each access unit of an Annex-B HEVC stream: a new one begins at a parameter set, an access unit
 * delimiter or a prefix SEI after a picture's slices, or at a slice that is the first of its picture. */
static int split_units(const uint8_t *b, size_t n, size_t *starts, int max)
{
	int count = 0, vcl_seen = 0;
	for (size_t i = 0; i + 3 < n && count < max;) {
		if (!(b[i] == 0 && b[i + 1] == 0 && b[i + 2] == 1)) {
			++i;
			continue;
		}
		const size_t code = (i > 0 && b[i - 1] == 0) ? i - 1 : i; /* a four-byte start code */
		const size_t nal = i + 3;
		if (nal + 2 >= n) break;
		const int type = (b[nal] >> 1) & 0x3f;
		const int vcl = type < 32;
		const int first_slice = vcl && (b[nal + 2] & 0x80);
		const int prefix = type == 32 || type == 33 || type == 34 || type == 35 || type == 39;
		if (count == 0 || (vcl_seen && (prefix || first_slice))) {
			starts[count++] = code;
			vcl_seen = 0;
		}
		if (vcl) vcl_seen = 1;
		i = nal;
	}
	return count;
}

void vdec_probe_run(void)
{
	struct stat st;
	if (stat(TRIGGER, &st) != 0) return;
	unlink(TRIGGER); /* once */
	const int file = open(SAMPLE, O_RDONLY);
	if (file < 0) {
		log_line("vdec probe: no %s", SAMPLE);
		return;
	}
	struct stat fs;
	fstat(file, &fs);
	/* The title's heap gives small blocks only: the sample (and the unit table) are mapped. */
	const size_t map_size = ((size_t)fs.st_size + 8 + sizeof(size_t) * (MAX_UNITS + 1) + 0x3fff) & ~(size_t)0x3fff;
	uint8_t *data = mmap(NULL, map_size, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
	if (data == MAP_FAILED || read(file, data, (size_t)fs.st_size) != fs.st_size) {
		log_line("vdec probe: cannot read the sample");
		close(file);
		if (data != MAP_FAILED) munmap(data, map_size);
		return;
	}
	size_t *starts = (size_t *)(data + (((size_t)fs.st_size + 7) & ~(size_t)7));
	close(file);
	const size_t size = (size_t)fs.st_size;
	const int units = split_units(data, size, starts, MAX_UNITS);
	starts[units] = size;
	log_line("vdec probe: sample %zu bytes, %d access units", size, units);

	const struct vdec_config config = {.codec = 2, .profile = 1, .level = 150, .dpb = 10, .coded_width = 1920, .coded_height = 1088,
	                                   .visible_width = 1920, .visible_height = 1080, .bit_depth = 8};
	for (int want = 1; want <= MAX_DECODERS; ++want) {
		struct vdec *dec[MAX_DECODERS] = {0};
		int open_count = 0;
		for (int k = 0; k < want; ++k) {
			const char *step = "";
			const uint64_t t0 = probe_now_us();
			const int rc = vdec_open(&dec[k], &config, &step);
			log_line("vdec probe: %d decoders: open #%d = 0x%08x (%s) in %llu us", want, k + 1, (unsigned)rc, step,
			         (unsigned long long)(probe_now_us() - t0));
			if (rc) break;
			++open_count;
		}
		if (open_count == want) {
			/* Every unit goes to every decoder in turn, as streams to panes would. */
			uint64_t worst = 0, total = 0;
			int pictures = 0, errors = 0;
			const uint64_t t0 = probe_now_us();
			for (int u = 0; u < units; ++u) {
				for (int k = 0; k < want; ++k) {
					struct nv12 picture;
					int slot = 0;
					const uint64_t c0 = probe_now_us();
					const int rc = vdec_decode(dec[k], data + starts[u], starts[u + 1] - starts[u], (uint64_t)u * 16667u, &picture, &slot, 0);
					const uint64_t took = probe_now_us() - c0;
					total += took;
					if (took > worst) worst = took;
					if (rc == 1) ++pictures;
					else if (rc < 0) {
						if (errors < 3)
							log_line("vdec probe: unit %d (%zu bytes) on #%d: rc 0x%08x, decoder error 0x%08x", u,
							         starts[u + 1] - starts[u], k + 1, (unsigned)rc, (unsigned)vdec_last_error(dec[k]));
						++errors;
					}
				}
			}
			const uint64_t wall = probe_now_us() - t0;
			const unsigned calls = (unsigned)(units * want);
			log_line("vdec probe: %d decoders: %u calls, %d pictures, %d errors, %llu ms wall, avg %llu us, worst %llu us a call, "
			         "%.1f pictures/s in all",
			         want, calls, pictures, errors, (unsigned long long)(wall / 1000), (unsigned long long)(calls ? total / calls : 0),
			         (unsigned long long)worst, wall ? pictures * 1e6 / (double)wall : 0.0);
		}
		for (int k = 0; k < MAX_DECODERS; ++k)
			if (dec[k]) vdec_close(dec[k]);
		if (open_count < want) {
			log_line("vdec probe: stopped at %d decoders open", open_count);
			break;
		}
	}
	munmap(data, map_size);
	log_write_now();
}
