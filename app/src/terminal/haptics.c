/* haptics.c - see haptics.h. The DualSense's actuators take PCM through a pad AudioOut port (spec
 * ps5-app-native 6.4: port type 10, S16 stereo at 48 kHz, after vibration mode 1). GPL-3.0-or-later. */
#include "haptics.h"

#include <pthread.h>
#include <stdatomic.h>
#include <string.h>

#include "../log.h"
#include "../sce.h"

int32_t sceAudioOutOpen(int32_t user, int32_t type, int32_t index, uint32_t grain, uint32_t rate, uint32_t format);
int32_t sceAudioOutOutput(int32_t handle, const void *grain);
int32_t sceAudioOutClose(int32_t handle);

enum { GRAIN = 256, RING = 48000 / 4 }; /* a quarter second of stereo frames at most */

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static int16_t ring[RING * 2];
static size_t head, count;
static float last[2];
static atomic_int port = -1;
static atomic_int pad_handle = -1;
static int32_t user = -1;
static uint64_t last_frame_us;
static int failed;

/* While haptics play, vibration mode 1; after a second without any, back to two-motor rumble (mode 2). */
static void *worker(void *unused)
{
	(void)unused;
	static int16_t grain[GRAIN * 2];
	for (;;) {
		const int h = atomic_load(&port);
		if (h < 0) {
			sceKernelUsleep(10000);
			continue;
		}
		pthread_mutex_lock(&lock);
		const size_t n = count < GRAIN ? count : GRAIN;
		for (size_t i = 0; i < n; ++i) {
			grain[i * 2] = ring[head * 2];
			grain[i * 2 + 1] = ring[head * 2 + 1];
			head = (head + 1) % RING;
		}
		count -= n;
		const int idle = now_us() - last_frame_us > 1000000u;
		pthread_mutex_unlock(&lock);
		memset(grain + n * 2, 0, (GRAIN - n) * 4);
		if (idle) {
			atomic_store(&port, -1);
			sceAudioOutClose(h);
			if (atomic_load(&pad_handle) >= 0) scePadSetVibrationMode(atomic_load(&pad_handle), 2);
			log_line("haptics: idle, back to rumble");
			continue;
		}
		sceAudioOutOutput(h, grain); /* blocks for one grain */
	}
	return NULL;
}

void haptics_init(int32_t user_id)
{
	user = user_id;
	pthread_t t;
	if (pthread_create(&t, NULL, worker, NULL) == 0) pthread_detach(t);
}

/* Opens the pad's port (vibration mode 1) if it is not open. 0 when it is usable. */
static int ensure_port(int32_t pad)
{
	if (atomic_load(&port) >= 0) return 0;
	scePadSetVibrationMode(pad, 1);
	const int h = sceAudioOutOpen(user, 10, 0, GRAIN, 48000, 1);
	if (h < 0) {
		failed = 1;
		scePadSetVibrationMode(pad, 2);
		log_line("haptics: the pad's audio port did not open: 0x%08x (rumble only)", (unsigned)h);
		return -1;
	}
	log_line("haptics: playing on the pad (port 0x%x)", (unsigned)h);
	atomic_store(&port, h);
	return 0;
}

void haptics_pcm(int32_t pad, const int16_t *frames, size_t n)
{
	if (pad < 0 || failed) return;
	atomic_store(&pad_handle, pad);
	pthread_mutex_lock(&lock);
	last_frame_us = now_us();
	for (size_t i = 0; i < n; i++) {
		if (count == RING) {
			head = (head + 1) % RING;
			--count;
		}
		const size_t at = (head + count) % RING;
		ring[at * 2] = frames[i * 2];
		ring[at * 2 + 1] = frames[i * 2 + 1];
		++count;
	}
	pthread_mutex_unlock(&lock);
	ensure_port(pad);
}

void haptics_frame(int32_t pad, const uint8_t *frame, size_t n)
{
	if (n < 64 || pad < 0 || failed) return;
	atomic_store(&pad_handle, pad);
	pthread_mutex_lock(&lock);
	last_frame_us = now_us();
	/* 32 stereo samples at 3 kHz, signed 8-bit: 16 output frames each, linear in between. */
	for (int s = 0; s < 32; ++s) {
		const float next[2] = {(float)(int8_t)frame[s * 2] / 127.0f, (float)(int8_t)frame[s * 2 + 1] / 127.0f};
		for (int k = 1; k <= 16; ++k) {
			const float t = (float)k / 16.0f;
			if (count == RING) { /* full: drop the oldest */
				head = (head + 1) % RING;
				--count;
			}
			const size_t at = (head + count) % RING;
			for (int c = 0; c < 2; ++c) ring[at * 2 + c] = (int16_t)((last[c] + (next[c] - last[c]) * t) * 32767.0f);
			++count;
		}
		last[0] = next[0];
		last[1] = next[1];
	}
	pthread_mutex_unlock(&lock);
	ensure_port(pad);
}
