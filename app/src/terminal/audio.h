/* Sound out of the console's main port: 48 kHz stereo. GPL-3.0-or-later. */
#ifndef PULSAR_TERM_AUDIO_H
#define PULSAR_TERM_AUDIO_H

#include <stddef.h>
#include <stdint.h>

/* Opens the port and starts its thread. 0, or the failing call's code. */
int audio_start(void);
/* Queues interleaved stereo frames; keeps at most 60 ms, dropping the oldest. */
void audio_push(const int16_t *frames, size_t count);
/* Forgets what is queued (a stream ended). */
void audio_flush(void);
void audio_stop(void);
unsigned audio_underruns(void);
unsigned audio_overruns(void);

#endif
