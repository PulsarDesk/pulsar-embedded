/* test_pad.c - host test of the controller logic (src/pad.c) with scripted pad samples:
 * open retries, "held at launch is not a press", taps inside one batch, system overlay,
 * disconnect, newest-by-timestamp, and the fallback to scePadReadState. */
#include <stdarg.h>
#include <stdint.h>
#include <string.h>
#include <unistd.h>

#include "../src/pad.h"
#include "../src/sce.h"
#include "check.h"

/* ---- scripted console ------------------------------------------------------------------- */

static int open_failures_left = 3;
static int open_calls, close_calls, terminate_calls;
static ScePadData script[SCE_PAD_READ_CAPACITY];
static int script_count; /* returned by the next scePadRead; negative = error code */
static ScePadData state_sample;

int sceKernelDebugOutText(int channel, const char *text)
{
    (void)channel;
    (void)text;
    return 0;
}
int32_t sceUserServiceInitialize(void *params)
{
    (void)params;
    return 0;
}
int32_t sceUserServiceTerminate(void)
{
    ++terminate_calls;
    return 0;
}
int32_t sceUserServiceGetInitialUser(int32_t *user_id)
{
    *user_id = 0x10000001;
    return 0;
}
int32_t scePadInit(void)
{
    return 0;
}
int32_t scePadOpen(int32_t user_id, int32_t type, int32_t index, const void *params)
{
    (void)params;
    ++open_calls;
    if (user_id != 0x10000001 || type != 0 || index != 0)
        return (int32_t)0x809b0002;
    return open_failures_left-- > 0 ? (int32_t)0x809b0081 : 5;
}
/* Set once after a successful open (pad.c): two-motor rumble, motion on, deadband off. */
int32_t scePadSetVibrationMode(int32_t handle, int32_t mode)
{
	(void)handle;
	(void)mode;
	return 0;
}

int32_t scePadSetMotionSensorState(int32_t handle, int32_t enable)
{
	(void)handle;
	(void)enable;
	return 0;
}

int32_t scePadSetAngularVelocityDeadbandState(int32_t handle, int32_t enable)
{
	(void)handle;
	(void)enable;
	return 0;
}

int32_t scePadClose(int32_t handle)
{
    close_calls += handle == 5;
    return 0;
}
int32_t scePadRead(int32_t handle, void *samples, int32_t capacity)
{
    if (handle != 5 || capacity != SCE_PAD_READ_CAPACITY)
        return (int32_t)0x809b0003;
    if (script_count > 0)
        memcpy(samples, script, (size_t)script_count * sizeof(ScePadData));
    const int count = script_count;
    if (script_count > 0)
        script_count = 0;
    return count;
}
int32_t scePadReadState(int32_t handle, void *sample)
{
    if (handle != 5)
        return (int32_t)0x809b0003;
    memcpy(sample, &state_sample, sizeof state_sample);
    return 0;
}

static uint64_t stamp = 1000;

static void push(uint32_t buttons, int connected)
{
    ScePadData *sample = &script[script_count++];
    memset(sample, 0, sizeof *sample);
    sample->buttons = buttons;
    sample->connected = connected;
    sample->lx = sample->ly = sample->rx = sample->ry = 128;
    sample->timestamp_us = stamp += 4000;
}

int main(void)
{
    pad_t pad;
    char names[64];
    pad_start(&pad);
    CHECK(pad.user == 0x10000001 && pad.handle < 0);

    /* Open: one try per 50 ms; three failures, then a handle. */
    pad_poll(&pad);
    pad_poll(&pad); /* too soon: no second try */
    CHECK(open_calls == 1 && pad.handle < 0);
    for (int i = 0; i < 3; ++i) {
        usleep(55000);
        pad_poll(&pad);
    }
    CHECK(open_calls == 4 && pad.handle == 5 && pad.open_tries == 4);

    /* Cross is still down from launching the title: held, but never "pressed". */
    push(SCE_PAD_CROSS, 1);
    push(SCE_PAD_CROSS, 1);
    pad_poll(&pad);
    CHECK(pad.connected && pad.held == SCE_PAD_CROSS && pad.pressed == 0);
    push(0, 1);
    pad_poll(&pad);
    CHECK(pad.held == 0 && pad.pressed == 0);

    /* A tap shorter than a frame: down and up again inside one batch. */
    push(0, 1);
    push(SCE_PAD_CROSS, 1);
    push(0, 1);
    pad_poll(&pad);
    CHECK(pad.pressed == SCE_PAD_CROSS && pad.held == 0);
    CHECK(pad.samples_total == 6);

    /* Nothing new: no press, state kept. */
    pad_poll(&pad);
    CHECK(pad.pressed == 0 && pad.last_read_rc == 0);

    /* Held buttons press once. */
    push(SCE_PAD_OPTIONS | SCE_PAD_CIRCLE, 1);
    pad_poll(&pad);
    CHECK(pad.pressed == (SCE_PAD_OPTIONS | SCE_PAD_CIRCLE) && pad.held == (SCE_PAD_OPTIONS | SCE_PAD_CIRCLE));
    push(SCE_PAD_OPTIONS | SCE_PAD_CIRCLE, 1);
    pad_poll(&pad);
    CHECK(pad.pressed == 0 && pad.held == (SCE_PAD_OPTIONS | SCE_PAD_CIRCLE));
    pad_button_names(pad.held, names, sizeof names);
    CHECK(strcmp(names, "CIRCLE OPTIONS") == 0);
    pad_button_names(pad.held, names, 8); /* only what fits, never half a name */
    CHECK(strcmp(names, "CIRCLE") == 0);

    /* System overlay (PS menu): everything counts as released, nothing as pressed. */
    push(SCE_PAD_INTERCEPTED | SCE_PAD_TRIANGLE, 1);
    pad_poll(&pad);
    CHECK(pad.intercepted && pad.held == 0 && pad.pressed == 0);
    CHECK(pad.raw_buttons == (SCE_PAD_INTERCEPTED | SCE_PAD_TRIANGLE));

    /* Disconnected: released. */
    push(SCE_PAD_SQUARE, 0);
    pad_poll(&pad);
    CHECK(!pad.connected && pad.held == 0 && pad.pressed == 0);

    /* The newest sample is the one with the highest timestamp, whatever its position. */
    push(SCE_PAD_L1, 1);
    push(0, 1);
    script[0].timestamp_us = stamp + 100000;
    script[0].lx = 7;
    script[0].l2 = 200;
    pad_poll(&pad);
    CHECK(pad.held == SCE_PAD_L1 && pad.lx == 7 && pad.l2 == 200 && pad.pressed == SCE_PAD_L1);

    /* Batch reads keep failing: after 120 failures the latest-state call takes over. */
    script_count = (int)0x809b0001;
    for (int i = 0; i < 119; ++i)
        pad_poll(&pad);
    CHECK(!pad.use_read_state && pad.last_read_rc < 0);
    pad_poll(&pad);
    CHECK(pad.use_read_state);
    memset(&state_sample, 0, sizeof state_sample);
    state_sample.connected = 1;
    state_sample.buttons = SCE_PAD_SQUARE;
    state_sample.rx = 250;
    pad_poll(&pad);
    CHECK(pad.held == SCE_PAD_SQUARE && pad.pressed == SCE_PAD_SQUARE && pad.rx == 250);
    pad_poll(&pad);
    CHECK(pad.held == SCE_PAD_SQUARE && pad.pressed == 0);

    pad_stop(&pad);
    CHECK(close_calls == 1 && terminate_calls == 1 && pad.handle < 0);
    return test_result("test_pad");
}
