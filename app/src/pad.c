/* pad.c - see pad.h. */
#include "pad.h"

#include <stdio.h>
#include <string.h>

#include "log.h"
#include "sce.h"

/* Room for the 64 samples of one batch read, plus slack in case a sample is longer than the
 * 120 bytes this code knows. */
static union {
    ScePadData sample[SCE_PAD_READ_CAPACITY];
    uint8_t bytes[SCE_PAD_READ_CAPACITY * sizeof(ScePadData) + 0x100];
} buffer;

static uint64_t next_open_us;
static uint32_t held_before = 0xffffffffu; /* buttons already down at start give no "pressed" */

void pad_start(pad_t *pad)
{
    memset(pad, 0, sizeof *pad);
    pad->handle = -1;
    pad->user = -1;
    pad->lx = pad->ly = pad->rx = pad->ry = 128;

    pad->user_service_rc = sceUserServiceInitialize(NULL);
    pad->initial_user_rc = sceUserServiceGetInitialUser(&pad->user);
    pad->init_rc = scePadInit();
    log_line("pad: sceUserServiceInitialize=0x%08x GetInitialUser=0x%08x user=0x%08x scePadInit=0x%08x",
             (unsigned)pad->user_service_rc, (unsigned)pad->initial_user_rc, (unsigned)pad->user,
             (unsigned)pad->init_rc);
}

static void try_open(pad_t *pad)
{
    const uint64_t now = now_us();
    if (now < next_open_us)
        return;
    next_open_us = now + 50000u;
    ++pad->open_tries;
    pad->handle = scePadOpen(pad->user, 0, 0, NULL); /* type 0 = standard pad, index 0 */
    if (pad->handle < 0) {
        /* Tries 1-20 are the normal start-up lag; afterwards keep trying once a second. */
        if (pad->open_tries == 1 || pad->open_tries == 20)
            log_line("pad: scePadOpen try %d failed: 0x%08x", pad->open_tries, (unsigned)pad->handle);
        if (pad->open_tries >= 20)
            next_open_us = now + 1000000u;
        return;
    }
    /* Two-motor rumble for scePadSetVibration, and motion data in the samples (spec 6.4). */
    const int vib = scePadSetVibrationMode(pad->handle, 2);
    const int motion = scePadSetMotionSensorState(pad->handle, 1);
    const int deadband = scePadSetAngularVelocityDeadbandState(pad->handle, 0);
    log_line("pad: vibration mode 2: 0x%08x, motion on: 0x%08x, deadband off: 0x%08x", (unsigned)vib,
             (unsigned)motion, (unsigned)deadband);
    /* One latest-state read after opening tells whether a controller is connected. */
    memset(buffer.bytes, 0, 0x100);
    const int rc = scePadReadState(pad->handle, buffer.bytes);
    log_line("pad: scePadOpen ok after %d tries, handle=0x%x; ReadState=0x%08x connected=%d count=%u",
             pad->open_tries, (unsigned)pad->handle, (unsigned)rc, (int)buffer.sample[0].connected,
             (unsigned)buffer.sample[0].connected_count);
}

/* Take over the newest sample; `any` holds every button seen down in this batch. */
static void apply(pad_t *pad, const ScePadData *newest, uint32_t any)
{
    pad->connected = newest->connected != 0;
    pad->raw_buttons = newest->buttons;
    pad->intercepted = (newest->buttons & SCE_PAD_INTERCEPTED) != 0;
    pad->lx = newest->lx;
    pad->ly = newest->ly;
    pad->rx = newest->rx;
    pad->ry = newest->ry;
    pad->l2 = newest->l2;
    pad->r2 = newest->r2;
    pad->touch_count = newest->touch_count;
    pad->connected_count = newest->connected_count;
    pad->timestamp_us = newest->timestamp_us;
    /* Disconnected or intercepted input counts as "everything released" (spec 6.3). */
    pad->held = pad->connected && !pad->intercepted ? newest->buttons & ~SCE_PAD_INTERCEPTED : 0;
    pad->pressed = any & ~held_before;
    held_before = pad->held;
}

void pad_poll(pad_t *pad)
{
    pad->pressed = 0;
    if (pad->handle < 0) {
        try_open(pad);
        return;
    }

    if (pad->use_read_state) {
        memset(buffer.bytes, 0, 0x100);
        pad->last_read_rc = scePadReadState(pad->handle, buffer.bytes);
        if (pad->last_read_rc == 0) {
            const ScePadData *sample = &buffer.sample[0];
            const int usable = sample->connected && !(sample->buttons & SCE_PAD_INTERCEPTED);
            ++pad->samples_total;
            apply(pad, sample, usable ? sample->buttons & ~SCE_PAD_INTERCEPTED : 0);
        }
        return;
    }

    /* Batch read: every sample since the last call, so short taps survive a long frame. */
    const int count = scePadRead(pad->handle, buffer.sample, SCE_PAD_READ_CAPACITY);
    pad->last_read_rc = count;
    if (count < 0) {
        if (++pad->read_errors == 120) {
            log_line("pad: scePadRead keeps failing (0x%08x); switching to scePadReadState", (unsigned)count);
            pad->use_read_state = 1;
        }
        return;
    }
    pad->read_errors = 0;
    if (count == 0)
        return;
    const int samples = count > SCE_PAD_READ_CAPACITY ? SCE_PAD_READ_CAPACITY : count;
    const ScePadData *newest = &buffer.sample[0];
    uint32_t any = 0;
    for (int i = 0; i < samples; ++i) {
        const ScePadData *sample = &buffer.sample[i];
        if (sample->connected && !(sample->buttons & SCE_PAD_INTERCEPTED))
            any |= sample->buttons;
        if (sample->timestamp_us >= newest->timestamp_us)
            newest = sample;
    }
    pad->samples_total += (uint32_t)samples;
    apply(pad, newest, any & ~SCE_PAD_INTERCEPTED);
}

void pad_stop(pad_t *pad)
{
    if (pad->handle >= 0) {
        const int rc = scePadClose(pad->handle);
        log_line("pad: scePadClose=0x%08x", (unsigned)rc);
        pad->handle = -1;
    }
    /* Terminate only what this process initialised (spec 6.1). */
    if (pad->user_service_rc == 0)
        sceUserServiceTerminate();
}

void pad_button_names(uint32_t buttons, char *out, int size)
{
    static const struct {
        uint32_t bit;
        const char *name;
    } names[] = {
        {SCE_PAD_CROSS, "CROSS"},     {SCE_PAD_CIRCLE, "CIRCLE"}, {SCE_PAD_SQUARE, "SQUARE"},
        {SCE_PAD_TRIANGLE, "TRIANGLE"}, {SCE_PAD_UP, "UP"},       {SCE_PAD_DOWN, "DOWN"},
        {SCE_PAD_LEFT, "LEFT"},       {SCE_PAD_RIGHT, "RIGHT"},   {SCE_PAD_L1, "L1"},
        {SCE_PAD_R1, "R1"},           {SCE_PAD_L2, "L2"},         {SCE_PAD_R2, "R2"},
        {SCE_PAD_L3, "L3"},           {SCE_PAD_R3, "R3"},         {SCE_PAD_OPTIONS, "OPTIONS"},
        {SCE_PAD_TOUCHPAD, "TOUCHPAD"},
    };
    int used = 0;
    out[0] = '\0';
    for (unsigned i = 0; i < sizeof names / sizeof names[0]; ++i) {
        if (!(buttons & names[i].bit))
            continue;
        const int wrote = snprintf(out + used, (size_t)(size - used), "%s%s", used ? " " : "", names[i].name);
        if (wrote < 0 || wrote >= size - used) {
            out[used] = '\0'; /* drop the name that did not fit */
            return;
        }
        used += wrote;
    }
}
