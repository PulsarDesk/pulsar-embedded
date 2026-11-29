/* DualSense haptics from the host: 3 kHz frames played on the pad's actuators. GPL-3.0-or-later. */
#ifndef PULSAR_TERM_HAPTICS_H
#define PULSAR_TERM_HAPTICS_H

#include <stddef.h>
#include <stdint.h>

/* Starts the worker (the port opens with the first frame). */
void haptics_init(int32_t user);
/* One frame: 32 stereo samples, signed 8-bit, 3 kHz (64 bytes). */
void haptics_frame(int32_t pad, const uint8_t *frame, size_t n);
/* Ready-made 48 kHz stereo samples for the actuators (a menu's pulse). */
void haptics_pcm(int32_t pad, const int16_t *frames, size_t n);

#endif
