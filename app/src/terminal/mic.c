/* mic.c - see mic.h. libSceAudioIn has no SDK stub and no reference title uses it: it is loaded at run time
 * (a title that imported it and could not get it would not start at all), and the open parameters are tried
 * from the most useful down, each result logged. GPL-3.0-or-later. */
#include "mic.h"

#include <pthread.h>
#include <stdatomic.h>
#include <string.h>

#include "../log.h"
#include "../sce.h"
#include "link.h"

int32_t sceKernelLoadStartModule(const char *path, size_t args, const void *argp, uint32_t flags, const void *opt, int *result);
int32_t sceKernelDlsym(int32_t module, const char *name, void **address);

typedef int32_t (*open_fn)(int32_t user, int32_t type, int32_t index, uint32_t grain, uint32_t rate, uint32_t param);
typedef int32_t (*input_fn)(int32_t handle, void *dest);
typedef int32_t (*close_fn)(int32_t handle);

static open_fn in_open;
static input_fn in_input;
static close_fn in_close;
static int32_t user = -1;
static atomic_int wanted;
static int unavailable;

static int load(void)
{
	if (in_open) return 1;
	if (unavailable) return 0;
	const int32_t m = sceKernelLoadStartModule("/system/common/lib/libSceAudioIn.sprx", 0, NULL, 0, NULL, NULL);
	void *o = NULL, *i = NULL, *c = NULL;
	if (m < 0 || sceKernelDlsym(m, "sceAudioInOpen", &o) != 0 || sceKernelDlsym(m, "sceAudioInInput", &i) != 0 ||
	    sceKernelDlsym(m, "sceAudioInClose", &c) != 0) {
		log_line("mic: libSceAudioIn not usable (module 0x%08x)", (unsigned)m);
		unavailable = 1;
		return 0;
	}
	in_open = (open_fn)o;
	in_input = (input_fn)i;
	in_close = (close_fn)c;
	return 1;
}

static void *worker(void *unused)
{
	(void)unused;
	/* type, rate: general input at 48 kHz first, then voice at 16 kHz (the PS4's values; not confirmed here). */
	static const struct { int32_t type; uint32_t rate; } tries[] = {{1, 48000}, {0, 16000}, {0, 48000}, {2, 16000}};
	static int16_t grain[256 + 2];
	int32_t handle = -1;
	uint32_t rate = 0;
	for (;;) {
		if (!atomic_load(&wanted)) {
			if (handle >= 0) {
				in_close(handle);
				handle = -1;
				log_line("mic: closed");
			}
			sceKernelUsleep(50000);
			continue;
		}
		if (handle < 0) {
			if (!load()) {
				atomic_store(&wanted, 0);
				continue;
			}
			for (size_t t = 0; t < sizeof tries / sizeof tries[0] && handle < 0; ++t) {
				const int32_t h = in_open(user, tries[t].type, 0, 256, tries[t].rate, 0 /* S16 mono */);
				log_line("mic: open type %d at %u Hz: 0x%08x", (int)tries[t].type, (unsigned)tries[t].rate, (unsigned)h);
				if (h >= 0) {
					handle = h;
					rate = tries[t].rate;
				}
			}
			if (handle < 0) {
				unavailable = 1;
				atomic_store(&wanted, 0);
				continue;
			}
		}
		/* {u32 rate} then the samples, one grain at a time. */
		const int32_t rc = in_input(handle, grain + 2);
		if (rc < 0) {
			log_line("mic: input 0x%08x", (unsigned)rc);
			in_close(handle);
			handle = -1;
			sceKernelUsleep(100000);
			continue;
		}
		memcpy(grain, &rate, 4);
		link_send(MSG_MIC, grain, sizeof grain);
	}
	return NULL;
}

void mic_init(int32_t user_id)
{
	user = user_id;
	pthread_t t;
	if (pthread_create(&t, NULL, worker, NULL) == 0) pthread_detach(t);
}

void mic_set(int on)
{
	atomic_store(&wanted, on && !unavailable);
}
