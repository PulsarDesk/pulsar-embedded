/* sce.h - the console interfaces this title uses, declared by hand.
 *
 * The payload SDK ships link stubs but no Sony headers, so every prototype, structure and
 * constant below is written from docs/spec/ps5-app-native.md; the section is named at each
 * group. Field names are descriptive labels, not official names.
 */
#ifndef PULSAR_SCE_H
#define PULSAR_SCE_H

#include <stddef.h>
#include <stdint.h>

/* ---- spec 2.2, 2.3, 8.4: process, log, sleep (libkernel, libSceSystemService) ------------- */

int sceKernelDebugOutText(int channel, const char *text); /* channel 0 = kernel log (klog, port 3232) */
int sceKernelUsleep(uint32_t microseconds);
/* Firmware number: name "kern.sdk_version", 4-byte value such as 0x13000040; a title may be refused. */
int sysctlbyname(const char *name, void *old_value, size_t *old_length, const void *new_value, size_t new_length);
int sceSystemServiceHideSplashScreen(void);
int sceSystemServiceParamGetInt(int param_id, int *value); /* 1 = the system language */
/* Clean exit: path "exit", arguments NULL; the caller then sleeps until the process is removed. */
int sceSystemServiceLoadExec(const char *path, const char **arguments);

/* ---- spec 3a: direct memory (libkernel) --------------------------------------------------- */

#define SCE_DMEM_TYPE_WC_GARLIC 3      /* skeleton framebuffers, measured on fw 6.02 */
#define SCE_DMEM_TYPE_ALTERNATE 12     /* ProsperoLight framebuffers; tried if type 3 is refused */
#define SCE_DMEM_PROT_CPU_GPU_RW 0x33  /* 0x01 CPU read, 0x02 CPU write, 0x10 GPU read, 0x20 GPU write */

int64_t sceKernelGetDirectMemorySize(void);
int32_t sceKernelAllocateDirectMemory(int64_t search_start, int64_t search_end, size_t length,
                                      size_t alignment, int memory_type, int64_t *out_start);
int32_t sceKernelMapDirectMemory(void **address, size_t length, int protection, int flags,
                                 int64_t start, size_t alignment);
int32_t sceKernelMunmap(void *address, size_t length);
int32_t sceKernelReleaseDirectMemory(int64_t start, size_t length);

/* ---- spec 3a: event queue for flip events (libkernel) -------------------------------------- */

#define SCE_KERNEL_ERROR_ETIMEDOUT 0x8002003c /* sceKernelWaitEqueue timed out */
#define SCE_KERNEL_EVENT_BYTES 32             /* one event record */

int sceKernelCreateEqueue(void **queue, const char *name);
int sceKernelDeleteEqueue(void *queue);
int sceKernelWaitEqueue(void *queue, void *events, int count, int *out_count, unsigned *timeout_us);

/* ---- spec 3a: VideoOut (libSceVideoOut) -------------------------------------------------- */

#define SCE_VIDEO_OUT_USER_SYSTEM 0xff
#define SCE_VIDEO_OUT_BUS_MAIN 0
#define SCE_VIDEO_OUT_FORMAT_RGBA8_SRGB 0x8000000022000000ull /* little-endian word 0xAABBGGRR */
/* 10-bit R10 G10 B10 A2, red in the low bits, BT.2020 / PQ: HDR10 output (spec 3a, "HDR"). */
#define SCE_VIDEO_OUT_FORMAT_R10G10B10A2_PQ 0x8100070422000000ull
#define SCE_VIDEO_OUT_TILING_MODE_0 0                        /* 128x128 block tiling, see tile.h */
#define SCE_VIDEO_OUT_FLIP_VSYNC 1
#define SCE_VIDEO_OUT_REQUEST_DEFAULT 1 /* 59.94 Hz */
#define SCE_VIDEO_OUT_REQUEST_120HZ 15  /* needs attribute3 bit 0x40 in param.json */
#define SCE_VIDEO_OUT_REFRESH_59_94 3
#define SCE_VIDEO_OUT_REFRESH_119_88 13
#define SCE_VIDEO_OUT_REFRESH_89_91 35

typedef struct {
    uint64_t opaque[10]; /* 80 bytes, filled by sceVideoOutSetBufferAttribute2 */
} SceVideoOutAttribute2;

typedef struct {
    void *data; /* start of the tiled pixel buffer; the other three stay NULL */
    void *metadata;
    void *reserved0;
    void *reserved1;
} SceVideoOutBuffer;

typedef struct {
    uint64_t word[16]; /* word 0: completed flips, word 3: flip_arg of the last completed flip */
} SceVideoOutFlipStatus;

typedef struct {
    uint32_t full_width, full_height;
    uint32_t pane_width, pane_height;
    uint64_t refresh_rate; /* id: 3 = 59.94 Hz, 13 = 119.88 Hz, 35 = 89.91 Hz */
    float screen_size_inches;
    uint32_t reserved[4];
    uint8_t slack[80]; /* not part of the 48 known bytes: room if the real structure is longer */
} SceVideoOutResolutionStatus;

int sceVideoOutOpen(int32_t user_id, int32_t bus_type, int32_t index, const void *param);
int sceVideoOutClose(int32_t handle);
int sceVideoOutSetFlipRate(int32_t handle, int32_t rate);
void sceVideoOutSetBufferAttribute2(SceVideoOutAttribute2 *attribute, uint64_t pixel_format,
                                    uint32_t tiling_mode, uint32_t width, uint32_t height,
                                    uint64_t option, uint32_t dcc_control, uint64_t dcc_clear_color);
int sceVideoOutRegisterBuffers2(int32_t handle, int32_t set_index, int32_t buffer_index_start,
                                SceVideoOutBuffer *buffers, int32_t buffer_count,
                                SceVideoOutAttribute2 *attribute, int32_t category, void *option);
int sceVideoOutUnregisterBuffers(int32_t handle, int32_t set_index);
int sceVideoOutSubmitFlip(int32_t handle, int32_t buffer_index, uint32_t flip_mode, int64_t flip_arg);
int sceVideoOutGetFlipStatus(int32_t handle, SceVideoOutFlipStatus *status);
int sceVideoOutIsFlipPending(int32_t handle);
int sceVideoOutWaitVblank(int32_t handle);
int sceVideoOutAddFlipEvent(void *queue, int32_t handle, void *udata);
int sceVideoOutDeleteFlipEvent(void *queue, int32_t handle);
int sceVideoOutGetResolutionStatus(int32_t handle, SceVideoOutResolutionStatus *status);
int sceVideoOutIsOutputSupported(int32_t handle, uint32_t request, const void *p3, const void *p4,
                                 const void *p5);
int sceVideoOutConfigureOutput(int32_t handle, uint32_t request, const void *p3, const void *p4,
                               const void *p5);

/* ---- spec 6.1 - 6.3: user service and controller (libSceUserService, libScePad) ----------- */

#define SCE_USER_SERVICE_ERROR_ALREADY_INITIALIZED 0x80960003

int32_t sceUserServiceInitialize(void *params);
int32_t sceUserServiceTerminate(void);
int32_t sceUserServiceGetInitialUser(int32_t *user_id);
/* The signed-in users (four slots; an empty one is -1). */
int32_t sceUserServiceGetLoginUserIdList(int32_t list[4]);

#define SCE_PAD_L3 0x00000002u
#define SCE_PAD_R3 0x00000004u
#define SCE_PAD_OPTIONS 0x00000008u
#define SCE_PAD_UP 0x00000010u
#define SCE_PAD_RIGHT 0x00000020u
#define SCE_PAD_DOWN 0x00000040u
#define SCE_PAD_LEFT 0x00000080u
#define SCE_PAD_L2 0x00000100u
#define SCE_PAD_R2 0x00000200u
#define SCE_PAD_L1 0x00000400u
#define SCE_PAD_R1 0x00000800u
#define SCE_PAD_TRIANGLE 0x00001000u
#define SCE_PAD_CIRCLE 0x00002000u
#define SCE_PAD_CROSS 0x00004000u
#define SCE_PAD_SQUARE 0x00008000u
#define SCE_PAD_TOUCHPAD 0x00100000u
#define SCE_PAD_INTERCEPTED 0x80000000u /* a system overlay owns input: treat as all released */

#define SCE_PAD_READ_CAPACITY 64

typedef struct {
    uint32_t buttons;         /* 0x00 */
    uint8_t lx, ly, rx, ry;   /* 0x04  0..255, centre 128, y grows downward */
    uint8_t l2, r2;           /* 0x08  analog triggers 0..255 */
    uint8_t pad0[2];
    float orientation[4];     /* 0x0c */
    float acceleration[3];    /* 0x1c */
    float angular_velocity[3]; /* 0x28 */
    uint8_t touch_count;      /* 0x34 */
    uint8_t pad1[7];
    struct {
        uint16_t x, y;
        uint8_t id;
        uint8_t pad[3];
    } touch[2];               /* 0x3c */
    int32_t connected;        /* 0x4c  0 = disconnected */
    uint64_t timestamp_us;    /* 0x50 */
    uint8_t extension[16];    /* 0x58 */
    uint8_t connected_count;  /* 0x68  changes on every reconnect */
    uint8_t pad2[15];
} ScePadData;

_Static_assert(sizeof(ScePadData) == 0x78, "pad sample is 120 bytes (spec 6.3)");
_Static_assert(offsetof(ScePadData, l2) == 0x08, "pad sample layout");
_Static_assert(offsetof(ScePadData, touch_count) == 0x34, "pad sample layout");
_Static_assert(offsetof(ScePadData, touch) == 0x3c, "pad sample layout");
_Static_assert(offsetof(ScePadData, connected) == 0x4c, "pad sample layout");
_Static_assert(offsetof(ScePadData, timestamp_us) == 0x50, "pad sample layout");
_Static_assert(offsetof(ScePadData, connected_count) == 0x68, "pad sample layout");

int32_t scePadInit(void);
int32_t scePadOpen(int32_t user_id, int32_t type, int32_t index, const void *params);
int32_t scePadClose(int32_t handle);
int32_t scePadRead(int32_t handle, void *samples, int32_t capacity); /* count of new samples */
int32_t scePadReadState(int32_t handle, void *sample);              /* latest state */
/* spec 6.4: outputs and motion. */
int32_t scePadSetVibrationMode(int32_t handle, int32_t mode); /* 1 = haptics, 2 = two-motor rumble */
int32_t scePadSetMotionSensorState(int32_t handle, int32_t enable);
int32_t scePadSetAngularVelocityDeadbandState(int32_t handle, int32_t enable);
int32_t scePadSetTriggerEffect(int32_t handle, const void *param); /* 120 bytes, spec 6.4 */

/* ---- spec 6.6: keyboard and mouse (after their sysmodules are loaded) ------------------------- */
int32_t sceSysmoduleLoadModule(uint32_t id);
int32_t sceKeyboardInit(void);
int32_t sceKeyboardOpen(int32_t user_id, int32_t type, int32_t index, const void *param);
int32_t sceKeyboardRead(int32_t handle, void *records, int32_t capacity);
int32_t sceKeyboardClose(int32_t handle);
int32_t sceMouseInit(void);
int32_t sceMouseOpen(int32_t user_id, int32_t type, int32_t index, const void *param);
int32_t sceMouseRead(int32_t handle, void *records, int32_t capacity);
int32_t sceMouseClose(int32_t handle);

/* ---- spec 7.2, 7.3: sceNet fallback (libSceNet) ------------------------------------------- */

struct sockaddr;

/* The spec records only the numbers: options 0x1105, 0x1106 and 0x1109 at level 0xffff, each an
 * int of microseconds, set before a blocking loopback connect. The names here are guesses. */
#define SCE_NET_SOL_SOCKET 0xffff
#define SCE_NET_SO_SNDTIMEO 0x1105
#define SCE_NET_SO_RCVTIMEO 0x1106
#define SCE_NET_SO_CONNECTTIMEO 0x1109

int sceNetSocket(const char *name, int domain, int type, int protocol); /* bare type, no flags */
int sceNetSocketClose(int socket);
int sceNetConnect(int socket, const struct sockaddr *address, uint32_t length);
int sceNetBind(int socket, const struct sockaddr *address, uint32_t length);
int sceNetGetsockname(int socket, struct sockaddr *address, uint32_t *length);
int sceNetSetsockopt(int socket, int level, int option, const void *value, uint32_t length);
int *sceNetErrnoLoc(void);

#endif
