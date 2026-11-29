/* kbm.h - a USB keyboard and mouse on the console (spec 6.6). GPL-3.0-or-later. */
#ifndef PULSAR_KBM_H
#define PULSAR_KBM_H

#include <stdint.h>

/* What changed since the last kbm_poll. */
typedef struct {
    /* Keys that went down / up (USB HID usage ids, modifiers as 224-231), in order. */
    uint8_t key[64];
    uint8_t down[64];
    int keys;
    /* Mouse movement and wheel summed over the records, buttons as they are now (bit 0 left, 1 right, 2 middle,
     * 3 X1, 4 X2). */
    int32_t dx, dy, wheel;
    uint32_t buttons;
    int mouse_changed;
} kbm_events_t;

/* Loads the modules and initialises both libraries; devices are opened by kbm_poll. */
void kbm_start(int32_t user);
/* Reads every record that arrived. Opens devices once a second while none is open. */
void kbm_poll(kbm_events_t *out);

#endif
