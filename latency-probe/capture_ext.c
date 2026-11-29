// SPDX-License-Identifier: GPL-3.0-only
// Unity build over ProsperoSunshine's capture.c (PROSPERO_SRC on the include path) to reach the
// session's raw handle: a ReadVideo that BLOCKS on the ring's event flag (flags = 0) instead of
// the non-blocking poll ps_capture_read does (flags = 1, docs/re/avcap2-exports.md).
#include "platform/ps5/capture.c"

// Blocks until the next frame. Same result as ps_capture_read. Nothing wakes it when the
// channel dies, so only for a probe (a host needs a watchdog or a timed wait on the flag).
int pulsar_capture_read_blocking(ps_capture *s, void *destination, size_t capacity, uint8_t descriptor[0x70])
{
    if (!s || !destination || !capacity || !descriptor || !s->started) return PS_CAPTURE_ERROR;
    memset(descriptor, 0, 0x70);
    u64(descriptor, 0, 0x70);
    int rc = s->read(s->handle, destination, capacity, descriptor, 0);
    if (rc == AGAIN || rc == 0) return 0;
    if (rc < 0 || (size_t)rc > capacity) return rc < 0 ? rc : PS_CAPTURE_ERROR;
    phase_feed(s, descriptor, 0x48);
    return rc;
}

// Research: which record variant the next HEVC 8-bit open tries first (ps_exp_variant: 1 minimal, 2 full).
void pulsar_capture_force_variant(int variant)
{
    experiment.trial[0].variant = (uint8_t)variant;
    experiment.trial[0].confirmed = 0;
}

// Research, 13.40+: the record's block at 0xb8 is 8 bytes larger than 13.00's and `full` moves only what sits from
// 0x198 on. This hook also moves the 0x10-byte block 13.00 keeps at 0x188 (Remote Play's HEVC fields 0x190/0x194),
// in case the 8 bytes were added before it.
static void move_188(uint8_t *p, size_t capacity, ptrdiff_t shift, void *context)
{
    (void)capacity;
    (void)context;
    if (shift <= 0) return;
    uint8_t block[0x10];
    memcpy(block, p + 0x188, sizeof block);
    memset(p + 0x188, 0, sizeof block);
    memcpy(p + 0x188 + shift, block, sizeof block);
}

void pulsar_capture_hook_move_188(int on) { ps_capture_set_record_hook(on ? move_188 : NULL, NULL); }
