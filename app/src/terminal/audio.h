/* Sound out of the console's main port: 48 kHz, stereo or 8 channels (7.1). GPL-3.0-or-later. */
#ifndef PULSAR_TERM_AUDIO_H
#define PULSAR_TERM_AUDIO_H

#include <stddef.h>
#include <stdint.h>

/* Opens the port and starts its thread. 0, or the failing call's code. */
int audio_start(void);
/* Queues interleaved stereo frames (menu sounds); keeps at most 60 ms, dropping the oldest. On an 8-channel port
 * they play on its first two channels. */
void audio_push(const int16_t *frames, size_t count);
/* Queues a stream's frames of `channels` (2, or 8 in the order L, R, C, LFE, Ls, Rs, Lb, Rb); the port is opened
 * again for that many channels when it has the other count (8 needs audio_can_8ch, else they are mixed down). */
void audio_push_stream(const int16_t *frames, size_t count, int channels);
/* An 8-channel port opened at audio_start (HELLO caps bit 4). */
int audio_can_8ch(void);
/* Forgets what is queued (a stream ended). */
void audio_flush(void);
void audio_stop(void);
unsigned audio_underruns(void);
unsigned audio_overruns(void);

#endif
