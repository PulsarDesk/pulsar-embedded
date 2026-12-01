/* Sound out of the console's main port: 48 kHz, stereo or 8 channels (7.1), fed from the payload. GPL-3.0-or-later.
 * Interface notes: docs/spec/ps5-app-native.md section 5. One thread hands 256-frame grains to the port; the
 * output call blocks until the port took the grain, which is the thread's only pacing. The port is opened as stereo
 * (format 1); a stream with 8 channels has it opened again as S16 8-channel (format 2), and a stereo stream takes it
 * back. The 8-channel order is L, R, C, LFE, Ls, Rs, Lb, Rb. */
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
	RING = 8192,       /* frames; a power of two */
	MAX_QUEUED = 2880, /* 60 ms: more than this means the stream runs ahead of the port */
	MAX_CHANNELS = 8,
	FORMAT_S16_STEREO = 1,
	FORMAT_S16_8CH = 2
};

static int16_t ring[RING * MAX_CHANNELS]; /* frames of `chans` samples */
static size_t head, count;                /* under `lock` */
static int chans = 2;                     /* the port's channels and the ring's (under `lock`) */
static int wanted = 2;                    /* what the stream asks for (under `lock`) */
static int eight_ok;                      /* an 8-channel port opened at the start (and since) */
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_t thread;
static atomic_int running, handle = -1;
static atomic_uint underruns, overruns;
static uint64_t last_push_us; /* under `lock` */

static int open_port(int channels)
{
	return sceAudioOutOpen(0xff, 0, 0, GRAIN, 48000, channels == 8 ? FORMAT_S16_8CH : FORMAT_S16_STEREO);
}

static int16_t clamp16(int v)
{
	return (int16_t)(v > 32767 ? 32767 : v < -32768 ? -32768 : v);
}

/* The port (and the ring) to `want` channels: what is queued goes, the port is closed and opened again. An 8-channel
 * port that does not open leaves a stereo one (and 8-channel sound is mixed down from then on). */
static void switch_port(int want)
{
	const int old = atomic_exchange(&handle, -1);
	if (old >= 0) {
		sceAudioOutOutput(old, NULL); /* drains the queued grain */
		sceAudioOutClose(old);
	}
	int got = want, h = open_port(want);
	if (h < 0 && want == 8) {
		log_line("audio: the 8-channel port did not open: 0x%08x; stereo", (unsigned)h);
		got = 2;
		h = open_port(2);
	}
	if (h < 0) log_line("audio: the port did not open again: 0x%08x", (unsigned)h);
	atomic_store(&handle, h);
	pthread_mutex_lock(&lock);
	chans = got;
	if (got != want) {
		eight_ok = 0;
		wanted = got;
	}
	head = count = 0;
	pthread_mutex_unlock(&lock);
	log_line("audio: port %d channels", got);
}

static void *audio_thread(void *arg)
{
	(void)arg;
	int16_t grain[GRAIN * MAX_CHANNELS];
	while (atomic_load(&running)) {
		pthread_mutex_lock(&lock);
		if (wanted != chans) {
			const int want = wanted;
			pthread_mutex_unlock(&lock);
			switch_port(want);
			continue;
		}
		const size_t c = (size_t)chans;
		if (count >= GRAIN) {
			for (size_t i = 0; i < GRAIN; i++) {
				const size_t at = (head + i) & (RING - 1);
				memcpy(&grain[i * c], &ring[at * c], c * sizeof(int16_t));
			}
			head = (head + GRAIN) & (RING - 1);
			count -= GRAIN;
		} else {
			/* Silence rather than a repeat; a stream that is not playing is silent the same way. What is queued
			 * (the end of a menu sound, a stream that fell behind) plays now with silence behind it: a rest that
			 * waited for a whole grain would never play. */
			memset(grain, 0, GRAIN * c * sizeof(int16_t));
			const int stale = count && now_us() - last_push_us > 20000u;
			for (size_t i = 0; stale && i < count; i++) {
				const size_t at = (head + i) & (RING - 1);
				memcpy(&grain[i * c], &ring[at * c], c * sizeof(int16_t));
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
	/* Can this output take 8 channels? Opened and closed again before the stereo port opens. */
	const int probe = open_port(8);
	eight_ok = probe >= 0;
	if (probe >= 0) sceAudioOutClose(probe);
	log_line("audio: 8-channel port %s (0x%08x)", eight_ok ? "opens" : "refused", (unsigned)probe);
	const int h = open_port(2);
	if (h < 0) return h;
	chans = wanted = 2;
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

int audio_can_8ch(void) { return eight_ok; }

/* Queues `n` frames of `in` channels (2 or 8) into the ring as frames of `chans`: stereo on the first two of 8, 8
 * mixed down to stereo. Under `lock`. */
static void push_locked(const int16_t *frames, size_t n, int in)
{
	const size_t c = (size_t)chans;
	last_push_us = now_us();
	for (size_t i = 0; i < n; i++) {
		if (count >= MAX_QUEUED) {
			/* Drop the oldest frame: latency must not build up. */
			head = (head + 1) & (RING - 1);
			count--;
			if (!i) atomic_fetch_add(&overruns, 1);
		}
		int16_t *to = &ring[((head + count) & (RING - 1)) * c];
		const int16_t *from = &frames[i * (size_t)in];
		if ((size_t)in == c) {
			memcpy(to, from, c * sizeof(int16_t));
		} else if (in == 2) {
			memset(to, 0, c * sizeof(int16_t));
			to[0] = from[0];
			to[1] = from[1];
		} else {
			/* L, R, C, LFE, Ls, Rs, Lb, Rb to two: the front at full, centre and the surrounds at half. */
			to[0] = clamp16((2 * from[0] + from[2] + from[4] + from[6]) / 2);
			to[1] = clamp16((2 * from[1] + from[2] + from[5] + from[7]) / 2);
		}
		count++;
	}
}

void audio_push(const int16_t *frames, size_t n)
{
	if (!atomic_load(&running)) return;
	pthread_mutex_lock(&lock);
	push_locked(frames, n, 2);
	pthread_mutex_unlock(&lock);
}

void audio_push_stream(const int16_t *frames, size_t n, int channels)
{
	if (!atomic_load(&running) || (channels != 2 && channels != 8)) return;
	pthread_mutex_lock(&lock);
	/* The port follows the stream (the audio thread opens it again); 8 channels on a port that refused them are
	 * mixed down. */
	wanted = channels == 8 && !eight_ok ? 2 : channels;
	push_locked(frames, n, channels);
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
