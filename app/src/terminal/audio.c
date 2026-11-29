/* Sound out of the console's main port: 48 kHz stereo, fed from the payload. GPL-3.0-or-later.
 * Interface notes: docs/spec/ps5-app-native.md section 5. One thread hands 256-frame grains to the port; the
 * output call blocks until the port took the grain, which is the thread's only pacing. */
#include "audio.h"

#include <pthread.h>
#include <stdatomic.h>
#include <string.h>

#include "../log.h"

int32_t sceAudioOutInit(void);
int32_t sceAudioOutOpen(int32_t user, int32_t type, int32_t index, uint32_t grain, uint32_t rate, uint32_t format);
int32_t sceAudioOutOutput(int32_t handle, const void *grain);
int32_t sceAudioOutClose(int32_t handle);
int sceKernelUsleep(unsigned int microseconds);

enum {
	GRAIN = 256,
	RING = 8192,      /* frames; a power of two */
	MAX_QUEUED = 2880 /* 60 ms: more than this means the stream runs ahead of the port */
};

static int16_t ring[RING * 2];
static size_t head, count; /* under `lock` */
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_t thread;
static atomic_int running, handle = -1;
static atomic_uint underruns, overruns;
static uint64_t last_push_us; /* under `lock` */

static void *audio_thread(void *arg)
{
	(void)arg;
	int16_t grain[GRAIN * 2];
	while (atomic_load(&running)) {
		pthread_mutex_lock(&lock);
		if (count >= GRAIN) {
			for (size_t i = 0; i < GRAIN; i++) {
				const size_t at = (head + i) & (RING - 1);
				grain[i * 2] = ring[at * 2];
				grain[i * 2 + 1] = ring[at * 2 + 1];
			}
			head = (head + GRAIN) & (RING - 1);
			count -= GRAIN;
		} else {
			/* Silence rather than a repeat; a stream that is not playing is silent the same way. What is queued
			 * (the end of a menu sound, a stream that fell behind) plays now with silence behind it: a rest that
			 * waited for a whole grain would never play. */
			memset(grain, 0, sizeof grain);
			const int stale = count && now_us() - last_push_us > 20000u;
			for (size_t i = 0; stale && i < count; i++) {
				const size_t at = (head + i) & (RING - 1);
				grain[i * 2] = ring[at * 2];
				grain[i * 2 + 1] = ring[at * 2 + 1];
			}
			if (stale) {
				head = (head + count) & (RING - 1);
				count = 0;
			} else if (count) {
				atomic_fetch_add(&underruns, 1);
			}
		}
		pthread_mutex_unlock(&lock);
		if (sceAudioOutOutput(atomic_load(&handle), grain) < 0) sceKernelUsleep(5000);
	}
	sceAudioOutOutput(atomic_load(&handle), NULL); /* drains the queued grain */
	return NULL;
}

int audio_start(void)
{
	if (atomic_load(&running)) return 0;
	const int rc = sceAudioOutInit();
	if (rc && rc != (int)0x8026000e) return rc; /* already initialised is fine */
	const int h = sceAudioOutOpen(0xff, 0, 0, GRAIN, 48000, 1);
	if (h < 0) return h;
	atomic_store(&handle, h);
	atomic_store(&running, 1);
	/* The thread is not named: naming a thread hangs in a title. */
	if (pthread_create(&thread, NULL, audio_thread, NULL)) {
		atomic_store(&running, 0);
		sceAudioOutClose(h);
		return -1;
	}
	return 0;
}

void audio_push(const int16_t *frames, size_t n)
{
	if (!atomic_load(&running)) return;
	pthread_mutex_lock(&lock);
	last_push_us = now_us();
	for (size_t i = 0; i < n; i++) {
		if (count >= MAX_QUEUED) {
			/* Drop the oldest frame: latency must not build up. */
			head = (head + 1) & (RING - 1);
			count--;
			if (!i) atomic_fetch_add(&overruns, 1);
		}
		const size_t at = (head + count) & (RING - 1);
		ring[at * 2] = frames[i * 2];
		ring[at * 2 + 1] = frames[i * 2 + 1];
		count++;
	}
	pthread_mutex_unlock(&lock);
}

void audio_flush(void)
{
	pthread_mutex_lock(&lock);
	head = count = 0;
	pthread_mutex_unlock(&lock);
}

void audio_stop(void)
{
	if (!atomic_exchange(&running, 0)) return;
	pthread_join(thread, NULL);
	sceAudioOutClose(atomic_load(&handle));
	atomic_store(&handle, -1);
}

unsigned audio_underruns(void) { return atomic_load(&underruns); }
unsigned audio_overruns(void) { return atomic_load(&overruns); }
