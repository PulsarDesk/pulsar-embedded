/* libSceMouse.c - link-time import stub for the system mouse library (spec 1.5, 6.6).
 *
 * The payload SDK has no stub for libSceMouse. build.sh compiles this file into build/stubs/libSceMouse.so with
 * the soname "libSceMouse.prx"; the converter turns the calls into imports from that system module. The bodies
 * below are never packaged and never run. GPL-3.0-or-later.
 */
#include <stdint.h>

int32_t sceMouseInit(void)
{
    return 0;
}

int32_t sceMouseOpen(int32_t user_id, int32_t type, int32_t index, const void *param)
{
    (void)user_id;
    (void)type;
    (void)index;
    (void)param;
    return 0;
}

int32_t sceMouseRead(int32_t handle, void *records, int32_t capacity)
{
    (void)handle;
    (void)records;
    (void)capacity;
    return 0;
}

int32_t sceMouseClose(int32_t handle)
{
    (void)handle;
    return 0;
}
