/* sim.c - the whole title on the host: every console call is replaced by a small model.
 *
 * Linked with the unchanged sources of src/ (main.c included), so the real main loop runs: start-up,
 * display bring-up, pad handling, the 120 Hz toggle, the network probe, log writes and the
 * exit path. What the model checks:
 *   - after every flip, the tiled buffer that was flipped to, read back through the tile
 *     equation, equals the application's row-linear back buffer pixel for pixel (damage
 *     tracking over two buffers, blit, mode switch);
 *   - the call order rules of spec 3a (register before flip, no flip on a closed handle,
 *     120 Hz request before registration, unregister before close, buffers released last);
 *   - the splash is hidden once, after the first flip; the exit goes through
 *     sceSystemServiceLoadExec("exit") and main never returns.
 * It also writes a few frames as PPM pictures so the layout can be looked at.
 *
 * Time is virtual: clock_gettime is wrapped (-Wl,--wrap=clock_gettime) and advances by one
 * refresh interval per flip and by every sleep, so the run is fast and repeatable.
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "../src/display.h"
#include "../src/sce.h"
#include "../src/tile.h"

#ifndef SIM_OUTPUT_DIR
#define SIM_OUTPUT_DIR "."
#endif

static int failures;
#define EXPECT(condition)                                                     \
    do {                                                                      \
        if (!(condition)) {                                                   \
            ++failures;                                                       \
            printf("sim: FAILED %s:%d: %s\n", __FILE__, __LINE__, #condition); \
        }                                                                     \
    } while (0)

/* ---- virtual time ------------------------------------------------------------------------ */

static uint64_t virtual_us = 5000000;

int __wrap_clock_gettime(clockid_t clock, struct timespec *value)
{
    (void)clock;
    value->tv_sec = (time_t)(virtual_us / 1000000u);
    value->tv_nsec = (long)(virtual_us % 1000000u) * 1000;
    return 0;
}

int sceKernelUsleep(uint32_t microseconds)
{
    virtual_us += microseconds;
    return 0;
}

/* ---- log, system service, firmware number --------------------------------------------------- */

static int splash_hidden_at_flip = -1;
static int splash_calls;
static uint64_t flips;

int sceKernelDebugOutText(int channel, const char *text)
{
    (void)channel;
    fputs(text, stdout);
    return 0;
}

int sceSystemServiceHideSplashScreen(void)
{
    ++splash_calls;
    splash_hidden_at_flip = (int)flips;
    return 0;
}

int sysctlbyname(const char *name, void *old_value, size_t *old_length, const void *new_value, size_t new_length)
{
    (void)new_value;
    (void)new_length;
    if (strcmp(name, "kern.sdk_version") != 0 || *old_length < 4)
        return -1;
    const uint32_t version = 0x13600040;
    memcpy(old_value, &version, 4);
    return 0;
}

/* ---- direct memory and event queue -------------------------------------------------------- */

static uint8_t *mapped_pool;
static size_t mapped_bytes;
static int memory_released;

int64_t sceKernelGetDirectMemorySize(void)
{
    return 0x40000000;
}
int32_t sceKernelAllocateDirectMemory(int64_t search_start, int64_t search_end, size_t length, size_t alignment,
                                      int memory_type, int64_t *out_start)
{
    EXPECT(search_start == 0 && search_end == 0x40000000 && alignment == 0x200000);
    /* 2 to 4 scan-out buffers of 32 MiB (3840x2160) or 16 MiB, the most first (display.c). */
    EXPECT(memory_type == SCE_DMEM_TYPE_WC_GARLIC);
    EXPECT(length == 4u * 0x2000000u || length == 3u * 0x2000000u || length == 2u * 0x2000000u ||
           length == 4u * 0x1000000u || length == 3u * 0x1000000u || length == 2u * 0x1000000u);
    *out_start = 0x8000000;
    return 0;
}
int32_t sceKernelMapDirectMemory(void **address, size_t length, int protection, int flags, int64_t start,
                                 size_t alignment)
{
    EXPECT(protection == SCE_DMEM_PROT_CPU_GPU_RW && flags == 0 && start == 0x8000000 && alignment == 0x200000);
    mapped_bytes = length;
    mapped_pool = aligned_alloc(0x200000, length);
    memset(mapped_pool, 0x5a, length);
    *address = mapped_pool;
    return 0;
}
int32_t sceKernelMunmap(void *address, size_t length)
{
    EXPECT(address == mapped_pool && length == mapped_bytes);
    return 0;
}
int32_t sceKernelReleaseDirectMemory(int64_t start, size_t length)
{
    EXPECT(start == 0x8000000 && length == mapped_bytes);
    ++memory_released;
    return 0;
}

static int queue_token;
int sceKernelCreateEqueue(void **queue, const char *name)
{
    (void)name;
    *queue = &queue_token;
    return 0;
}
int sceKernelDeleteEqueue(void *queue)
{
    EXPECT(queue == &queue_token);
    return 0;
}
int sceKernelWaitEqueue(void *queue, void *events, int count, int *out_count, unsigned *timeout_us)
{
    (void)events;
    (void)count;
    EXPECT(queue == &queue_token);
    *out_count = 0;
    virtual_us += *timeout_us;
    return (int)SCE_KERNEL_ERROR_ETIMEDOUT;
}

/* ---- VideoOut model ----------------------------------------------------------------------- */

static struct {
    int open;       /* handle 3 is open */
    int registered;
    int request;    /* 1 or 15 */
    int event_added;
    int opens, closes, configured_120;
    uint8_t *buffer[4];
    int count;
    int front;      /* buffer on screen, -1 before the first flip */
    int64_t last_arg;
} video = {.front = -1, .request = 1};

static uint32_t refresh_us(void)
{
    return video.request == SCE_VIDEO_OUT_REQUEST_120HZ ? 8342 : 16683;
}

int sceVideoOutOpen(int32_t user_id, int32_t bus_type, int32_t index, const void *param)
{
    EXPECT(user_id == 0xff && bus_type == 0 && index == 0 && param == NULL);
    EXPECT(!video.open); /* one owner of the display at a time */
    video.open = 1;
    video.request = 1;
    video.front = -1;
    ++video.opens;
    return 3;
}
int sceVideoOutClose(int32_t handle)
{
    EXPECT(handle == 3 && video.open);
    EXPECT(!video.registered); /* buffers are unregistered first */
    EXPECT(!video.event_added);
    EXPECT(video.request == 1); /* the default output is restored first */
    video.open = 0;
    ++video.closes;
    return 0;
}
int sceVideoOutSetFlipRate(int32_t handle, int32_t rate)
{
    EXPECT(handle == 3 && video.open && rate == 0 && !video.registered);
    return 0;
}
void sceVideoOutSetBufferAttribute2(SceVideoOutAttribute2 *attribute, uint64_t pixel_format, uint32_t tiling_mode,
                                    uint32_t width, uint32_t height, uint64_t option, uint32_t dcc_control,
                                    uint64_t dcc_clear_color)
{
    EXPECT(pixel_format == 0x8000000022000000ull && tiling_mode == 0 && width == 1920 && height == 1080);
    EXPECT(option == 0 && dcc_control == 0 && dcc_clear_color == 0);
    attribute->opaque[0] = pixel_format;
    attribute->opaque[1] = ((uint64_t)height << 32) | width;
}
int sceVideoOutRegisterBuffers2(int32_t handle, int32_t set_index, int32_t buffer_index_start,
                                SceVideoOutBuffer *buffers, int32_t buffer_count, SceVideoOutAttribute2 *attribute,
                                int32_t category, void *option)
{
    EXPECT(handle == 3 && video.open && !video.registered);
    EXPECT(set_index == 0 && buffer_index_start == 0 && buffer_count >= 2 && buffer_count <= 4 && category == 0 &&
           option == NULL);
    EXPECT(attribute->opaque[1] == (((uint64_t)1080 << 32) | 1920));
    const size_t step = mapped_bytes / (size_t)buffer_count;
    for (int i = 0; i < buffer_count; ++i) {
        EXPECT(buffers[i].data == mapped_pool + (size_t)i * step);
        EXPECT(buffers[i].metadata == NULL && buffers[i].reserved1 == NULL);
        video.buffer[i] = buffers[i].data;
    }
    EXPECT(((uintptr_t)buffers[0].data & 0x1fffff) == 0);
    video.count = buffer_count;
    video.registered = 1;
    return 0;
}
int sceVideoOutUnregisterBuffers(int32_t handle, int32_t set_index)
{
    EXPECT(handle == 3 && video.open && video.registered && set_index == 0);
    video.registered = 0;
    return 0;
}
int sceVideoOutSubmitFlip(int32_t handle, int32_t buffer_index, uint32_t flip_mode, int64_t flip_arg)
{
    EXPECT(handle == 3 && video.open && video.registered);
    EXPECT(buffer_index >= 0 && buffer_index < video.count);
    EXPECT(buffer_index != video.front); /* never flip to the buffer that is on screen */
    EXPECT(flip_mode == SCE_VIDEO_OUT_FLIP_VSYNC);
    EXPECT(flip_arg > video.last_arg);   /* rising tag */
    video.front = buffer_index;
    video.last_arg = flip_arg;
    ++flips;
    virtual_us += refresh_us(); /* the flip happens at the next vblank */
    if (flips > 5000) {
        puts("sim: FAILED: the scripted exit never happened");
        exit(1);
    }
    return 0;
}
int sceVideoOutGetFlipStatus(int32_t handle, SceVideoOutFlipStatus *status)
{
    EXPECT(handle == 3 && video.open);
    memset(status, 0, sizeof *status);
    status->word[0] = flips;
    status->word[3] = (uint64_t)video.last_arg;
    return 0;
}
int sceVideoOutIsFlipPending(int32_t handle)
{
    EXPECT(handle == 3 && video.open);
    return 0;
}
int sceVideoOutWaitVblank(int32_t handle)
{
    EXPECT(handle == 3 && video.open);
    virtual_us += refresh_us();
    return 0;
}
int sceVideoOutAddFlipEvent(void *queue, int32_t handle, void *udata)
{
    EXPECT(queue == &queue_token && handle == 3 && video.open && udata == NULL);
    video.event_added = 1;
    return 0;
}
int sceVideoOutDeleteFlipEvent(void *queue, int32_t handle)
{
    EXPECT(queue == &queue_token && handle == 3 && video.open && video.event_added);
    video.event_added = 0;
    return 0;
}
int sceVideoOutGetResolutionStatus(int32_t handle, SceVideoOutResolutionStatus *status)
{
    EXPECT(handle == 3 && video.open);
    status->full_width = 3840;
    status->full_height = 2160;
    status->pane_width = 3840;
    status->pane_height = 2160;
    status->refresh_rate = video.request == SCE_VIDEO_OUT_REQUEST_120HZ ? 13 : 3;
    return 0;
}
int sceVideoOutIsOutputSupported(int32_t handle, uint32_t request, const void *p3, const void *p4, const void *p5)
{
    EXPECT(handle == 3 && video.open && request == 15 && !p3 && !p4 && !p5);
    return 1;
}
int sceVideoOutConfigureOutput(int32_t handle, uint32_t request, const void *p3, const void *p4, const void *p5)
{
    EXPECT(handle == 3 && video.open && !p3 && !p4 && !p5);
    EXPECT(request == 1 || request == 15);
    EXPECT(!video.registered); /* only while no buffers are registered */
    video.request = (int)request;
    video.configured_120 += request == 15;
    return 0;
}
/* Modules looked up at run time (display.c's VRR calls): none in the model, so VRR stays off. */
int32_t sceKernelLoadStartModule(const char *path, size_t args, const void *argp, uint32_t flags, const void *opt, int *result)
{
    (void)path, (void)args, (void)argp, (void)flags, (void)opt, (void)result;
    return -1;
}
int32_t sceKernelDlsym(int32_t module, const char *name, void **address)
{
    (void)module, (void)name, (void)address;
    return -1;
}

/* ---- user service and pad: a scripted player ------------------------------------------------ */

static int pad_open_failures = 2;
static int pad_reads;
static int load_exec_calls;

int32_t sceUserServiceInitialize(void *params)
{
    EXPECT(params == NULL);
    return 0;
}
int32_t sceUserServiceTerminate(void)
{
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
    EXPECT(user_id == 0x10000001 && type == 0 && index == 0 && params == NULL);
    return pad_open_failures-- > 0 ? (int32_t)0x809b0081 : 7;
}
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

int32_t sceUserServiceGetLoginUserIdList(int32_t list[4])
{
    list[0] = 0x1001;
    list[1] = list[2] = list[3] = -1;
    return 0;
}

int32_t sceSysmoduleLoadModule(uint32_t id)
{
    (void)id;
    return 0;
}

int32_t sceKeyboardInit(void)
{
    return 0;
}

int32_t sceMouseInit(void)
{
    return 0;
}

/* No USB keyboard or mouse in the simulator: every open fails, nothing is read. */
int32_t sceKeyboardOpen(int32_t user_id, int32_t type, int32_t index, const void *param)
{
    (void)user_id;
    (void)type;
    (void)index;
    (void)param;
    return -1;
}

int32_t sceKeyboardRead(int32_t handle, void *records, int32_t capacity)
{
    (void)handle;
    (void)records;
    (void)capacity;
    return 0;
}

int32_t sceKeyboardClose(int32_t handle)
{
    (void)handle;
    return 0;
}

int32_t sceMouseOpen(int32_t user_id, int32_t type, int32_t index, const void *param)
{
    (void)user_id;
    (void)type;
    (void)index;
    (void)param;
    return -1;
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

int32_t scePadClose(int32_t handle)
{
    EXPECT(handle == 7);
    return 0;
}

#define EXIT_HOLD_FROM 250

static uint32_t buttons_at(int read)
{
    if (read < 6)
        return SCE_PAD_CROSS; /* still down from launching the title */
    if (read == 50)
        return SCE_PAD_CROSS; /* second network probe */
    if (read == 70)
        return SCE_PAD_SQUARE;
    if (read == 90 || read == 140)
        return SCE_PAD_TRIANGLE; /* to 120 Hz and back */
    if (read >= 110 && read < 125)
        return SCE_PAD_L1 | SCE_PAD_UP | SCE_PAD_R3;
    if (read >= 150 && read < 156)
        return SCE_PAD_INTERCEPTED | SCE_PAD_OPTIONS | SCE_PAD_CIRCLE; /* PS menu in front: not an exit */
    if (read >= 160 && read < 240)
        return SCE_PAD_OPTIONS; /* one button of the exit pair alone, for longer than a second */
    if (read >= EXIT_HOLD_FROM)
        return SCE_PAD_OPTIONS | SCE_PAD_CIRCLE; /* both held: exit after one second */
    return 0;
}

static void fill_sample(ScePadData *sample, int read)
{
    memset(sample, 0, sizeof *sample);
    sample->buttons = buttons_at(read);
    sample->lx = (uint8_t)(read * 3);
    sample->ly = (uint8_t)(read * 5);
    sample->rx = 200;
    sample->ry = 60;
    sample->l2 = (uint8_t)(read * 2);
    sample->r2 = (uint8_t)(255 - read * 2);
    sample->connected = 1;
    sample->connected_count = 1;
    sample->timestamp_us = virtual_us;
}

int32_t scePadReadState(int32_t handle, void *sample)
{
    EXPECT(handle == 7);
    fill_sample(sample, 0);
    return 0;
}
int32_t scePadRead(int32_t handle, void *samples, int32_t capacity)
{
    EXPECT(handle == 7 && capacity == SCE_PAD_READ_CAPACITY);
    ScePadData *out = samples;
    /* Four samples per frame; the button state of this frame is only in the second one, so a
     * press is a tap shorter than a frame unless the script holds it. */
    for (int i = 0; i < 4; ++i) {
        fill_sample(&out[i], pad_reads);
        if (i != 1 && buttons_at(pad_reads) != buttons_at(pad_reads + 1))
            out[i].buttons = buttons_at(pad_reads) & buttons_at(pad_reads - 1);
        out[i].timestamp_us += (uint64_t)i;
    }
    ++pad_reads;
    return 4;
}

/* ---- sceNet (only reached if the BSD calls of net.c fail on this host) ------------------------ */

static int net_errno = 78;
int sceNetSocket(const char *name, int domain, int type, int protocol)
{
    (void)name;
    (void)domain;
    (void)type;
    (void)protocol;
    return (int)0x80410100;
}
int sceNetSocketClose(int socket)
{
    (void)socket;
    return 0;
}
int sceNetConnect(int socket, const struct sockaddr *address, uint32_t length)
{
    (void)socket;
    (void)address;
    (void)length;
    return (int)0x80410100;
}
int sceNetBind(int socket, const struct sockaddr *address, uint32_t length)
{
    (void)socket;
    (void)address;
    (void)length;
    return (int)0x80410100;
}
int sceNetGetsockname(int socket, struct sockaddr *address, uint32_t *length)
{
    (void)socket;
    (void)address;
    (void)length;
    return (int)0x80410100;
}
int sceNetSetsockopt(int socket, int level, int option, const void *value, uint32_t length)
{
    (void)socket;
    (void)level;
    (void)option;
    (void)value;
    (void)length;
    return 0;
}
int *sceNetErrnoLoc(void)
{
    return &net_errno;
}

/* ---- the check after every flip ----------------------------------------------------------- */

static long mismatched_frames;
static int full_copies;

static void save_picture(const uint8_t *tiled, unsigned frame)
{
    char path[512];
    snprintf(path, sizeof path, SIM_OUTPUT_DIR "/frame-%04u.ppm", frame);
    FILE *file = fopen(path, "wb");
    if (!file)
        return;
    fprintf(file, "P6\n%d %d\n255\n", FB_WIDTH, FB_HEIGHT);
    for (unsigned y = 0; y < FB_HEIGHT; ++y)
        for (unsigned x = 0; x < FB_WIDTH; ++x)
            fwrite(tiled + tile_offset(x, y, FB_WIDTH), 1, 3, file); /* bytes R, G, B of 0xAABBGGRR */
    fclose(file);
}

int __real_display_present(canvas_t *canvas, int full);

int __wrap_display_present(canvas_t *canvas, int full)
{
    const uint64_t before = flips;
    const int rc = __real_display_present(canvas, full);
    if (rc != 0 || flips == before)
        return rc;
    full_copies += full != 0;
    const uint8_t *shown = video.buffer[video.front];
    long wrong = 0;
    unsigned first_x = 0, first_y = 0;
    for (unsigned y = 0; y < FB_HEIGHT; ++y) {
        const uint32_t *row = canvas->pixels + (size_t)y * FB_WIDTH;
        for (unsigned x = 0; x < FB_WIDTH; ++x) {
            uint32_t pixel;
            memcpy(&pixel, shown + tile_offset(x, y, FB_WIDTH), 4);
            if (pixel != row[x] && wrong++ == 0) {
                first_x = x;
                first_y = y;
            }
        }
    }
    if (wrong != 0) {
        if (++mismatched_frames <= 5)
            printf("sim: flip %llu shows %ld stale pixels, first at (%u, %u)\n", (unsigned long long)flips, wrong,
                   first_x, first_y);
    }
    if (flips == 2 || flips == 60 || flips == 118 || flips == 300)
        save_picture(shown, (unsigned)flips);
    return rc;
}

/* ---- the way out --------------------------------------------------------------------------- */

int sceSystemServiceLoadExec(const char *path, const char **arguments)
{
    ++load_exec_calls;
    EXPECT(strcmp(path, "exit") == 0 && arguments == NULL);
    /* Opened at 120 Hz from the start (display_open), then Triangle: back to the default, then 120 Hz again. */
    EXPECT(!video.open && video.opens == 3 && video.closes == 3);
    EXPECT(video.configured_120 == 2);
    EXPECT(memory_released == 1);
    EXPECT(mismatched_frames == 0);
    EXPECT(splash_calls == 1 && splash_hidden_at_flip == 1); /* once, right after the first flip */
    EXPECT(flips > 300);
    EXPECT(full_copies == 15); /* the L1 frames */
    EXPECT(pad_reads >= EXIT_HOLD_FROM + 110 && pad_reads <= EXIT_HOLD_FROM + 135); /* one second at 120 Hz */
    printf("sim: %llu flips, %d pad reads, %ld frames with stale pixels, %d failed expectations\n",
           (unsigned long long)flips, pad_reads, mismatched_frames, failures);
    fflush(stdout);
    exit(failures ? 1 : 0); /* the real call never returns to a living process */
}
