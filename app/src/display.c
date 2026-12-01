/* display.c - see display.h. Call order and constants follow spec 3a ("Minimal bring-up"). */
#include "display.h"

#include <string.h>

#include "log.h"
#include "sce.h"
#include "tile.h"

/* Per buffer: 32 MiB holds 3840x2160 tiled (33,423,360 bytes); 16 MiB (the fallback) only FB_WIDTH x FB_HEIGHT. */
#define BIG_BUFFER_BYTES 0x2000000u
#define SMALL_BUFFER_BYTES 0x1000000u
#define POOL_ALIGNMENT 0x200000u  /* 2 MiB */
#define FLIP_BUDGET_US 500000u    /* give up waiting for one flip after this long */
#define FLIP_EVENT_WAIT_US 2000u
#define FLIP_POLL_US 500u

/* Up to four scan-out buffers: one on screen, flips queued behind it, one being drawn. With two, every flip is
 * waited for (the old behaviour); with more, a flip is submitted and the next picture is drawn at once, so pictures
 * that arrive within one refresh are shown at the following refreshes instead of being replaced. */
#define MAX_BUFFERS 4

static display_info_t info = {.handle = -1, .request = SCE_VIDEO_OUT_REQUEST_DEFAULT, .width = FB_WIDTH, .height = FB_HEIGHT};
static size_t buffer_bytes, pool_bytes;
static uint8_t *pool;             /* all buffers, one direct-memory allocation */
static int64_t pool_start = -1;
static uint8_t *buffer[MAX_BUFFERS];
static int buffers = 2;           /* how many were allocated (and are registered) */
static int max_pending = 1;       /* flips allowed in flight after a submit (at most buffers - 2) */
static void *flip_queue;
static int back;                  /* index of the buffer drawn next: neither on screen nor queued */
static int want_hdr;              /* the format the next open registers */
static int64_t flip_tag;          /* flip_arg of the last submitted flip; only ever rises */
static damage_t pending[MAX_BUFFERS]; /* per buffer: what it still lacks from the canvas */
static int trace_flips;           /* flips still to be logged in detail (two after every open) */
static int want_vrr;              /* variable refresh asked for (display_set_vrr) */
static int vrr_touched;           /* the output was released once: going back pegs it */

/* The VRR calls are not in the SDK's VideoOut stub: looked up in the loaded module at first use. */
typedef int32_t (*vrr_unpeg_fn)(int32_t handle);
typedef int32_t (*vrr_peg_fn)(int32_t handle, uint64_t reserved1, uint64_t reserved2);
int32_t sceKernelLoadStartModule(const char *path, size_t args, const void *argp, uint32_t flags, const void *opt, int *result);
int32_t sceKernelDlsym(int32_t module, const char *name, void **address);
static vrr_unpeg_fn vrr_unpeg;
static vrr_peg_fn vrr_peg;
static int vrr_missing;
/* The release (or peg) answers this when the output is already in that state. */
#define VIDEO_OUT_ERROR_VRR_STATE 0x8029001cu

static int vrr_load(void)
{
    if (vrr_unpeg && vrr_peg)
        return 1;
    if (vrr_missing)
        return 0;
    const int32_t m = sceKernelLoadStartModule("/system/common/lib/libSceVideoOut.sprx", 0, NULL, 0, NULL, NULL);
    void *u = NULL, *p = NULL;
    if (m < 0 || sceKernelDlsym(m, "sceVideoOutVrrUnpegFromFixedRate", &u) != 0 ||
        sceKernelDlsym(m, "sceVideoOutVrrPegToFixedRate", &p) != 0 || !u || !p) {
        log_line("display: VRR calls not found (module 0x%08x)", (unsigned)m);
        vrr_missing = 1;
        return 0;
    }
    vrr_unpeg = (vrr_unpeg_fn)u;
    vrr_peg = (vrr_peg_fn)p;
    return 1;
}

/* The open output follows want_vrr (see display_set_vrr). */
static void vrr_apply(void)
{
    if (info.handle < 0)
        return;
    if (!want_vrr) {
        if (vrr_touched && vrr_load()) {
            info.vrr_rc = vrr_peg(info.handle, 0, 0);
            log_line("display: VRR off: peg 0x%08x", (unsigned)info.vrr_rc);
        }
        info.vrr = 0;
        return;
    }
    info.vrr = 0;
    if (info.request != SCE_VIDEO_OUT_REQUEST_120HZ) {
        log_line("display: VRR needs the 120 Hz output (request %d): fixed", info.request);
        return;
    }
    if (!vrr_load())
        return;
    vrr_touched = 1;
    info.vrr_rc = vrr_unpeg(info.handle);
    /* "Already in that state" is a released output too. */
    info.vrr = info.vrr_rc == 0 || (uint32_t)info.vrr_rc == VIDEO_OUT_ERROR_VRR_STATE;
    if (!info.vrr) {
        const int peg_rc = vrr_peg(info.handle, 0, 0);
        log_line("display: VRR refused: unpeg 0x%08x, back to fixed: peg 0x%08x", (unsigned)info.vrr_rc, (unsigned)peg_rc);
    } else {
        log_line("display: VRR on: unpeg 0x%08x", (unsigned)info.vrr_rc);
    }
}

int display_set_vrr(int on)
{
    want_vrr = on != 0;
    if (info.ready)
        vrr_apply();
    return info.vrr;
}

const display_info_t *display_info(void)
{
    return &info;
}

const char *display_refresh_name(uint64_t refresh_id)
{
    switch (refresh_id) {
    case SCE_VIDEO_OUT_REFRESH_59_94:
        return "59.94 Hz";
    case SCE_VIDEO_OUT_REFRESH_119_88:
        return "119.88 Hz";
    case SCE_VIDEO_OUT_REFRESH_89_91:
        return "89.91 Hz";
    default:
        return "unknown id";
    }
}

static void flush_range(const uint8_t *address, size_t length)
{
    for (size_t at = 0; at < length; at += 64)
        tile_flush_line(address + at);
    tile_flush_done();
}

static void all_dirty(void)
{
    for (int i = 0; i < buffers; ++i) {
        pending[i].count = 0;
        damage_add(&pending[i], (rect_t){0, 0, FB_WIDTH, FB_HEIGHT}, FB_WIDTH, FB_HEIGHT);
    }
}

void display_update_status(void)
{
    if (info.handle < 0)
        return;
    SceVideoOutResolutionStatus status;
    memset(&status, 0, sizeof status);
    info.resolution_rc = sceVideoOutGetResolutionStatus(info.handle, &status);
    if (info.resolution_rc == 0) {
        info.full_width = status.full_width;
        info.full_height = status.full_height;
        info.pane_width = status.pane_width;
        info.pane_height = status.pane_height;
        info.refresh_id = status.refresh_rate;
    }
}

/* Close the VideoOut handle; the buffers stay mapped. Order: spec 3a step 8. */
static void video_close(void)
{
    if (info.handle < 0)
        return;
    int waits = 0, pending_rc = 0, unregister_rc = 0;
    while (waits < 120 && (pending_rc = sceVideoOutIsFlipPending(info.handle)) > 0) {
        sceVideoOutWaitVblank(info.handle);
        ++waits;
    }
    if (info.ready)
        unregister_rc = sceVideoOutUnregisterBuffers(info.handle, 0);
    if (info.vrr && vrr_peg) {
        /* Fixed again for whatever opens the output next (a reopen releases it again when asked). */
        info.vrr_rc = vrr_peg(info.handle, 0, 0);
        info.vrr = 0;
    }
    const int restore_rc =
        sceVideoOutConfigureOutput(info.handle, SCE_VIDEO_OUT_REQUEST_DEFAULT, NULL, NULL, NULL);
    if (restore_rc == 0) {
        sceVideoOutWaitVblank(info.handle);
        sceVideoOutWaitVblank(info.handle);
    }
    if (flip_queue) {
        sceVideoOutDeleteFlipEvent(flip_queue, info.handle);
        sceKernelDeleteEqueue(flip_queue);
        flip_queue = NULL;
    }
    const int close_rc = sceVideoOutClose(info.handle);
    log_line("display: close drain_waits=%d pending=0x%08x unregister=0x%08x restore=0x%08x close=0x%08x",
             waits, (unsigned)pending_rc, (unsigned)unregister_rc, (unsigned)restore_rc, (unsigned)close_rc);
    info.handle = -1;
    info.ready = 0;
    info.flip_events = 0;
}

/* Open VideoOut and register the two buffers. Order: spec 3a steps 2-6. */
static int video_open(int request)
{
    info.ready = 0;
    info.request = SCE_VIDEO_OUT_REQUEST_DEFAULT;
    info.handle = sceVideoOutOpen(SCE_VIDEO_OUT_USER_SYSTEM, SCE_VIDEO_OUT_BUS_MAIN, 0, NULL);
    if (info.handle < 0) {
        const int rc = info.handle;
        log_line("display: sceVideoOutOpen failed: 0x%08x", (unsigned)rc);
        info.handle = -1;
        return rc;
    }

    /* A flip event only wakes the waiter early; flip status decides. Without it: polling. */
    void *queue = NULL;
    const int queue_rc = sceKernelCreateEqueue(&queue, "pulsar-flip");
    int event_rc = -1;
    if (queue_rc == 0 && queue) {
        event_rc = sceVideoOutAddFlipEvent(queue, info.handle, NULL);
        if (event_rc == 0)
            flip_queue = queue;
        else
            sceKernelDeleteEqueue(queue);
    }
    info.flip_events = flip_queue != NULL;

    /* 120 Hz is asked for after open and before the buffers are registered. */
    if (request == SCE_VIDEO_OUT_REQUEST_120HZ) {
        ++info.tries_120;
        info.support_rc =
            sceVideoOutIsOutputSupported(info.handle, SCE_VIDEO_OUT_REQUEST_120HZ, NULL, NULL, NULL);
        info.configure_rc = 0;
        if (info.support_rc > 0) {
            info.configure_rc =
                sceVideoOutConfigureOutput(info.handle, SCE_VIDEO_OUT_REQUEST_120HZ, NULL, NULL, NULL);
            if (info.configure_rc == 0)
                info.request = SCE_VIDEO_OUT_REQUEST_120HZ;
        }
    }

    const int rate_rc = sceVideoOutSetFlipRate(info.handle, 0); /* 0 = a flip on every vblank */
    /* Logged before the buffers are registered: if that call never returns, this line is the last. */
    log_line("display: open handle=%d equeue=0x%08x flipevent=0x%08x asked=%d supported=%d configure=0x%08x "
             "fliprate=0x%08x; registering %d buffers %dx%d",
             info.handle, (unsigned)queue_rc, (unsigned)event_rc, request, info.support_rc,
             (unsigned)info.configure_rc, (unsigned)rate_rc, buffers, (int)info.width, (int)info.height);
    SceVideoOutBuffer registered[MAX_BUFFERS];
    for (int i = 0; i < buffers; ++i)
        registered[i] = (SceVideoOutBuffer){buffer[i], NULL, NULL, NULL};
    SceVideoOutAttribute2 attribute;
    memset(&attribute, 0, sizeof attribute);
    sceVideoOutSetBufferAttribute2(&attribute, want_hdr ? SCE_VIDEO_OUT_FORMAT_R10G10B10A2_PQ : SCE_VIDEO_OUT_FORMAT_RGBA8_SRGB,
                                   SCE_VIDEO_OUT_TILING_MODE_0, info.width, info.height, 0, 0, 0);
    info.register_rc = sceVideoOutRegisterBuffers2(info.handle, 0, 0, registered, buffers, &attribute, 0, NULL);
    info.hdr = want_hdr && info.register_rc >= 0;
    log_line("display: register=0x%08x (%s)", (unsigned)info.register_rc, want_hdr ? "HDR10" : "SDR");
    if (info.register_rc < 0) {
        const int rc = info.register_rc;
        video_close();
        return rc;
    }
    info.ready = 1;

    SceVideoOutFlipStatus status;
    memset(&status, 0, sizeof status);
    const int status_rc = sceVideoOutGetFlipStatus(info.handle, &status);
    log_line("display: flip status rc=0x%08x words %llx %llx %llx %llx %llx %llx %llx %llx", (unsigned)status_rc,
             (unsigned long long)status.word[0], (unsigned long long)status.word[1],
             (unsigned long long)status.word[2], (unsigned long long)status.word[3],
             (unsigned long long)status.word[4], (unsigned long long)status.word[5],
             (unsigned long long)status.word[6], (unsigned long long)status.word[7]);
    display_update_status();
    log_line("display: resolution rc=0x%08x full %ux%u pane %ux%u refresh id %llu (%s)",
             (unsigned)info.resolution_rc, info.full_width, info.full_height, info.pane_width,
             info.pane_height, (unsigned long long)info.refresh_id, display_refresh_name(info.refresh_id));
    back = 0;
    trace_flips = 2;
    all_dirty();
    vrr_apply();
    return 0;
}

int display_open(void)
{
    const int64_t total = sceKernelGetDirectMemorySize();
    static const int types[2] = {SCE_DMEM_TYPE_WC_GARLIC, SCE_DMEM_TYPE_ALTERNATE};
    int rc = -1;
    /* The most buffers of the larger size first; then fewer; then the small size. */
    int count = 2;
    for (int size = 0; size < 2 && rc != 0; ++size) {
        buffer_bytes = size == 0 ? BIG_BUFFER_BYTES : SMALL_BUFFER_BYTES;
        for (count = MAX_BUFFERS; count >= 2 && rc != 0; count -= rc != 0) {
            pool_bytes = (size_t)count * buffer_bytes;
            for (int i = 0; i < 2 && rc != 0; ++i) {
                info.memory_type = types[i];
                rc = sceKernelAllocateDirectMemory(0, total, pool_bytes, POOL_ALIGNMENT, types[i], &pool_start);
                log_line("display: direct memory total=0x%llx allocate 0x%zx (%d buffers) type %d: rc=0x%08x start=0x%llx",
                         (unsigned long long)total, pool_bytes, count, types[i], (unsigned)rc, (unsigned long long)pool_start);
            }
        }
    }
    buffers = rc == 0 ? count : 2;
    info.buffers = (uint32_t)buffers;
    info.max_height = buffer_bytes == BIG_BUFFER_BYTES ? 2160u : FB_HEIGHT;
    if (rc != 0) {
        pool_start = -1;
        return rc < 0 ? rc : -1;
    }
    void *mapped = NULL;
    rc = sceKernelMapDirectMemory(&mapped, pool_bytes, SCE_DMEM_PROT_CPU_GPU_RW, 0, pool_start, POOL_ALIGNMENT);
    log_line("display: map rc=0x%08x address=%p", (unsigned)rc, mapped);
    if (rc != 0 || mapped == NULL) {
        sceKernelReleaseDirectMemory(pool_start, pool_bytes);
        pool_start = -1;
        return rc < 0 ? rc : -1;
    }
    pool = mapped;
    for (int i = 0; i < buffers; ++i)
        buffer[i] = pool + (size_t)i * buffer_bytes;
    /* Never read this memory back (write-combining): store, flush, fence. */
    memset(pool, 0, pool_bytes);
    flush_range(pool, pool_bytes);
    /* 120 Hz from the start where the TV takes it: no close / reopen (a dark TV) when the app asks for it. */
    return video_open(SCE_VIDEO_OUT_REQUEST_120HZ);
}

/* Wait until the flip tagged `tag` is complete: flip status word 3 reaches the tag. */
static int wait_for_flip(int64_t tag)
{
    const uint64_t deadline = now_us() + FLIP_BUDGET_US;
    int use_queue = flip_queue != NULL;
    for (;;) {
        SceVideoOutFlipStatus status;
        memset(&status, 0, sizeof status);
        if (sceVideoOutGetFlipStatus(info.handle, &status) == 0) {
            info.flips_completed = status.word[0];
            if ((int64_t)status.word[3] >= tag)
                return 0;
        }
        if (now_us() >= deadline)
            return -1;
        if (use_queue) {
            /* An event wait that did not end the wait is followed by one plain sleep, so a
             * stale or failing queue can never turn this loop into a spin. */
            uint64_t event[SCE_KERNEL_EVENT_BYTES / 8];
            int count = 0;
            unsigned timeout = FLIP_EVENT_WAIT_US;
            sceKernelWaitEqueue(flip_queue, event, 1, &count, &timeout);
            use_queue = 0;
        } else {
            sceKernelUsleep(FLIP_POLL_US);
            use_queue = flip_queue != NULL;
        }
    }
}

int (*display_gpu_blit)(uint8_t *tiled, uint32_t width, uint32_t height, const uint32_t *layer, int x0, int y0, int x1, int y1);

/* A larger screen: everything the back buffer lacks in one GPU copy, the canvas scaled (a pixel more around each
 * side for the filter). */
static void blit_scaled(canvas_t *canvas)
{
    damage_t *d = &pending[back];
    if (d->count == 0 || !display_gpu_blit)
        return;
    rect_t u = d->rect[0];
    for (int i = 1; i < d->count; ++i) {
        const rect_t *r = &d->rect[i];
        if (r->x0 < u.x0) u.x0 = r->x0;
        if (r->y0 < u.y0) u.y0 = r->y0;
        if (r->x1 > u.x1) u.x1 = r->x1;
        if (r->y1 > u.y1) u.y1 = r->y1;
    }
    const int64_t w = info.width, h = info.height;
    const int x0 = (int)((u.x0 > 0 ? u.x0 - 1 : 0) * w / FB_WIDTH), y0 = (int)((u.y0 > 0 ? u.y0 - 1 : 0) * h / FB_HEIGHT);
    int x1 = (int)(((int64_t)u.x1 + 1) * w / FB_WIDTH + 1), y1 = (int)(((int64_t)u.y1 + 1) * h / FB_HEIGHT + 1);
    if (x1 > (int)w) x1 = (int)w;
    if (y1 > (int)h) y1 = (int)h;
    display_gpu_blit(buffer[back], info.width, info.height, canvas->pixels, x0, y0, x1, y1);
}

void display_blit(canvas_t *canvas, int full)
{
    for (int i = 0; i < canvas->damage.count; ++i)
        for (int b = 0; b < buffers; ++b)
            damage_add(&pending[b], canvas->damage.rect[i], FB_WIDTH, FB_HEIGHT);
    canvas->damage.count = 0;
    if (!info.ready)
        return;
    if (full) {
        pending[back].count = 0;
        damage_add(&pending[back], (rect_t){0, 0, FB_WIDTH, FB_HEIGHT}, FB_WIDTH, FB_HEIGHT);
    }
    const uint64_t started = now_us();
    size_t lines = 0;
    if (info.width != FB_WIDTH || info.height != FB_HEIGHT) {
        blit_scaled(canvas);
        pending[back].count = 0; /* (no GPU: nothing can be copied; the screen thread goes back to FB_WIDTH) */
        info.blit_us = (uint32_t)(now_us() - started);
        info.blit_lines = 0;
        return;
    }
    for (int i = 0; i < pending[back].count; ++i) {
        const rect_t *rect = &pending[back].rect[i];
        if (display_gpu_blit &&
            display_gpu_blit(buffer[back], FB_WIDTH, FB_HEIGHT, canvas->pixels, rect->x0, rect->y0, rect->x1, rect->y1) == 0)
            continue;
        lines += tile_blit(buffer[back], canvas->pixels, FB_WIDTH, FB_HEIGHT, rect->x0, rect->y0,
                           rect->x1, rect->y1, 1);
    }
    pending[back].count = 0;
    info.blit_us = (uint32_t)(now_us() - started);
    info.blit_lines = (uint32_t)lines;
}

int display_flip(void)
{
    if (!info.ready) {
        sceKernelUsleep(16667);
        return -1;
    }
    const uint64_t submitted = now_us();
    const int rc = sceVideoOutSubmitFlip(info.handle, back, SCE_VIDEO_OUT_FLIP_VSYNC, ++flip_tag);
    if (rc != 0) {
        info.last_submit_rc = rc;
        if (++info.submit_errors <= 5)
            log_line("display: sceVideoOutSubmitFlip(buffer %d, tag %lld) failed: 0x%08x", back,
                     (long long)flip_tag, (unsigned)rc);
        /* The buffer was drawn but is not shown: it stays the back buffer and is complete. */
        sceKernelUsleep(4000);
        info.wait_us = (uint32_t)(now_us() - submitted);
        return rc;
    }
    /* Wait only until a buffer is free for the next picture: at most `allowed` flips still queued. */
    int allowed = max_pending;
    if (allowed > buffers - 2)
        allowed = buffers - 2;
    if (allowed < 0)
        allowed = 0;
    const int64_t need = flip_tag - allowed;
    if (wait_for_flip(need) != 0 && ++info.flip_timeouts <= 5)
        log_line("display: flip tag %lld not complete after %u ms", (long long)need, FLIP_BUDGET_US / 1000u);
    info.wait_us = (uint32_t)(now_us() - submitted);
    {
        SceVideoOutFlipStatus status;
        memset(&status, 0, sizeof status);
        if (sceVideoOutGetFlipStatus(info.handle, &status) == 0) {
            const int64_t queued = flip_tag - (int64_t)status.word[3];
            info.in_flight = queued > 0 ? (uint32_t)queued : 0u;
        }
    }
    ++info.frames;
    /* The next buffer was shown before the one on screen now (or never): free. */
    back = (back + 1) % buffers;
    return 0;
}

void display_set_max_pending(int n)
{
    max_pending = n < 0 ? 0 : n;
}

int display_present(canvas_t *canvas, int full)
{
    display_blit(canvas, full);
    return display_flip();
}

uint8_t *display_back(void)
{
    return info.ready ? buffer[back] : NULL;
}

void display_invalidate(void)
{
    all_dirty();
}

int display_set_hdr(int on)
{
    if (pool == NULL)
        return -1;
    if (!!on == info.hdr && info.ready)
        return info.hdr;
    want_hdr = !!on;
    log_line("display: switching to %s", on ? "HDR10" : "SDR");
    const int request = info.request;
    video_close();
    sceKernelUsleep(100000);
    static const uint32_t delay_us[3] = {0, 500000u, 2000000u};
    int rc = -1;
    for (int i = 0; i < 3 && rc != 0; ++i) {
        if (delay_us[i])
            sceKernelUsleep(delay_us[i]);
        rc = video_open(request);
    }
    if (rc != 0 && want_hdr) {
        /* HDR refused: back to SDR, so that there is a picture at all. */
        want_hdr = 0;
        sceKernelUsleep(500000u);
        rc = video_open(request);
    }
    if (rc != 0) {
        log_line("display: could not reopen VideoOut: 0x%08x", (unsigned)rc);
        return rc < 0 ? rc : -1;
    }
    return info.hdr;
}

int display_set_size(uint32_t width, uint32_t height)
{
    if (pool == NULL)
        return -1;
    if (height > info.max_height || !((width == FB_WIDTH && height == FB_HEIGHT) || (width == 3840 && height == 2160)))
        width = FB_WIDTH, height = FB_HEIGHT;
    if (width == info.width && height == info.height && info.ready)
        return (int)info.height;
    log_line("display: switching to %ux%u buffers", width, height);
    const int request = info.request;
    video_close();
    /* The new size starts black: the old picture is in another layout. */
    memset(pool, 0, pool_bytes);
    flush_range(pool, pool_bytes);
    info.width = width;
    info.height = height;
    sceKernelUsleep(100000);
    static const uint32_t delay_us[3] = {0, 500000u, 2000000u};
    int rc = -1;
    for (int i = 0; i < 3 && rc != 0; ++i) {
        if (delay_us[i])
            sceKernelUsleep(delay_us[i]);
        rc = video_open(request);
    }
    if (rc != 0 && (width != FB_WIDTH || height != FB_HEIGHT)) {
        log_line("display: %ux%u refused (0x%08x): back to %dx%d", width, height, (unsigned)rc, FB_WIDTH, FB_HEIGHT);
        info.width = FB_WIDTH;
        info.height = FB_HEIGHT;
        sceKernelUsleep(500000u);
        rc = video_open(request);
    }
    if (rc != 0) {
        log_line("display: could not reopen VideoOut: 0x%08x", (unsigned)rc);
        return rc < 0 ? rc : -1;
    }
    return (int)info.height;
}

int display_set_request(int request)
{
    if (pool == NULL)
        return -1;
    log_line("display: switching to output request %d", request);
    video_close();
    sceKernelUsleep(100000); /* one settle interval between close and open */
    /* The display can refuse while the television changes mode: bounded retries. */
    static const uint32_t delay_us[3] = {0, 500000u, 2000000u};
    int rc = -1;
    for (int i = 0; i < 3 && rc != 0; ++i) {
        if (delay_us[i])
            sceKernelUsleep(delay_us[i]);
        rc = video_open(request);
    }
    if (rc != 0 && request != SCE_VIDEO_OUT_REQUEST_DEFAULT) {
        sceKernelUsleep(500000u);
        rc = video_open(SCE_VIDEO_OUT_REQUEST_DEFAULT);
    }
    if (rc != 0) {
        log_line("display: could not reopen VideoOut: 0x%08x", (unsigned)rc);
        return rc < 0 ? rc : -1;
    }
    return info.request;
}

void display_close(void)
{
    video_close();
    if (pool != NULL) {
        const int unmap_rc = sceKernelMunmap(pool, pool_bytes);
        const int release_rc = sceKernelReleaseDirectMemory(pool_start, pool_bytes);
        log_line("display: munmap=0x%08x release=0x%08x", (unsigned)unmap_rc, (unsigned)release_rc);
        pool = NULL;
        pool_start = -1;
    }
}
