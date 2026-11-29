/* The controller's microphone, for the remote device (off until the payload asks). GPL-3.0-or-later. */
#ifndef PULSAR_TERM_MIC_H
#define PULSAR_TERM_MIC_H

#include <stdint.h>

/* Starts the worker; nothing is opened before mic_set(1). */
void mic_init(int32_t user);
/* On: open the microphone and send MIC messages; off: close it. */
void mic_set(int on);

#endif
