/* main.c - Pulsar PS5 title, bring-up build: software framebuffer, controller view, loopback
 * probe. It answers the "only a console test can settle" questions of spec section 12.
 *
 * Controls: Cross = run the network probe; Triangle = toggle the 120 Hz output request;
 * Square = write the log file now; L1 (held) = copy the whole frame every flip;
 * Options + Circle held for one second = leave the application.
 *
 * A title must never return from main and never call exit() (spec 2.1): the only way out is
 * sceSystemServiceLoadExec("exit", NULL) followed by sleeping until the system removes us.
 */
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#include "display.h"
#include "gfx.h"
#include "log.h"
#include "net.h"
#include "pad.h"
#include "sce.h"

#ifndef PULSAR_BUILD_ID
#define PULSAR_BUILD_ID "dev"
#endif

/* ---- colours and layout (1920x1080; text cell 8x16 scaled x3 = 24x48) ---------------------- */

#define COLOR_BACKGROUND RGB(13, 15, 23)
#define COLOR_PANEL RGB(26, 29, 43)
#define COLOR_TEXT RGB(233, 234, 242)
#define COLOR_MUTED RGB(140, 146, 168)
#define COLOR_ACCENT RGB(108, 99, 255)
#define COLOR_GOOD RGB(64, 200, 140)
#define COLOR_WARN RGB(235, 170, 60)
#define COLOR_BAD RGB(235, 90, 80)

#define MARGIN_X 96
#define ROW_WIDTH (FB_WIDTH - 2 * MARGIN_X) /* 1728 px = 72 characters */
#define ROW_HEIGHT 48
#define ROW_CHARS 72
#define TEXT_SCALE 3
#define FONT_CELL (8 * TEXT_SCALE) /* width of one character */

enum {
    ROW_FRAME, ROW_TIMES, ROW_FLIP, ROW_VIDEO, ROW_HFR, ROW_PAD, ROW_BUTTONS, ROW_STICKS, /* above the band */
    ROW_NET_LOADER, ROW_NET_HOST, ROW_NET_UDP, ROW_LOG,                                   /* below it */
    ROW_COUNT
};

#define ROWS_TOP_Y 172
#define BAND_Y 564   /* graphics band: sticks, triggers, moving bar */
#define BAND_HEIGHT 160
#define ROWS_BOTTOM_Y 736
#define HELP_Y 940

#define STICK_SIZE 160
#define STICK_DOT 12
#define LEFT_STICK_X MARGIN_X
#define RIGHT_STICK_X (MARGIN_X + 180)
#define TRIGGER_WIDTH 40
#define L2_X (MARGIN_X + 360)
#define R2_X (MARGIN_X + 420)
#define TRACK_X (MARGIN_X + 504)
#define TRACK_WIDTH (FB_WIDTH - MARGIN_X - TRACK_X) /* 1224 px */
#define BAR_WIDTH 40
#define BAR_STEP 8 /* pixels per presented frame */

static canvas_t canvas;
static pad_t pad;
static net_probe_t probe;
static char row_text[ROW_COUNT][ROW_CHARS + 1];
static uint32_t row_color[ROW_COUNT];

static int row_y(int row)
{
    return row < ROW_NET_LOADER ? ROWS_TOP_Y + row * ROW_HEIGHT
                                : ROWS_BOTTOM_Y + (row - ROW_NET_LOADER) * ROW_HEIGHT;
}

/* One status line; redrawn (and reported as damage) only when its text or colour changes. */
__attribute__((format(printf, 3, 4))) static void row(int index, uint32_t color, const char *format, ...)
{
    char text[160];
    va_list arguments;
    va_start(arguments, format);
    vsnprintf(text, sizeof text, format, arguments);
    va_end(arguments);
    text[ROW_CHARS] = '\0';
    if (row_color[index] == color && strcmp(row_text[index], text) == 0)
        return;
    /* Clear only as far as the old or the new text reaches. */
    const size_t old_length = strlen(row_text[index]), new_length = strlen(text);
    const int cells = (int)(old_length > new_length ? old_length : new_length);
    strcpy(row_text[index], text);
    row_color[index] = color;
    gfx_fill(&canvas, MARGIN_X, row_y(index), cells * FONT_CELL, ROW_HEIGHT, COLOR_BACKGROUND);
    gfx_text(&canvas, MARGIN_X, row_y(index), TEXT_SCALE, color, text);
}

static void draw_static(void)
{
    gfx_fill(&canvas, 0, 0, FB_WIDTH, FB_HEIGHT, COLOR_BACKGROUND);
    gfx_text(&canvas, MARGIN_X, 48, 6, COLOR_ACCENT, "Pulsar");
    gfx_text(&canvas, MARGIN_X + 330, 60, TEXT_SCALE, COLOR_TEXT, "PS5 title bring-up");
    gfx_text(&canvas, MARGIN_X + 330, 108, 2, COLOR_MUTED, "build " PULSAR_BUILD_ID);
    gfx_fill(&canvas, MARGIN_X, 156, ROW_WIDTH, 2, COLOR_ACCENT);
    gfx_frame(&canvas, LEFT_STICK_X, BAND_Y, STICK_SIZE, STICK_SIZE, 2, COLOR_MUTED);
    gfx_frame(&canvas, RIGHT_STICK_X, BAND_Y, STICK_SIZE, STICK_SIZE, 2, COLOR_MUTED);
    gfx_frame(&canvas, L2_X, BAND_Y, TRIGGER_WIDTH, BAND_HEIGHT, 2, COLOR_MUTED);
    gfx_frame(&canvas, R2_X, BAND_Y, TRIGGER_WIDTH, BAND_HEIGHT, 2, COLOR_MUTED);
    gfx_fill(&canvas, TRACK_X, BAND_Y, TRACK_WIDTH, BAND_HEIGHT, COLOR_PANEL);
    gfx_text(&canvas, MARGIN_X, HELP_Y, 2, COLOR_MUTED,
             "CROSS network probe    TRIANGLE toggle 120 Hz    SQUARE write log now    L1 hold: full-frame copy");
    gfx_text(&canvas, MARGIN_X, HELP_Y + 36, 2, COLOR_MUTED,
             "OPTIONS + CIRCLE held 1 s: exit.   Log: /download0/pulsar-app.log (and /data/pulsar-ps5/app.log)");
}

/* A stick as a dot in its box; redrawn only when the position changes. */
static void draw_stick(int box_x, uint8_t x, uint8_t y, uint8_t *shown_x, uint8_t *shown_y)
{
    if (x == *shown_x && y == *shown_y)
        return;
    *shown_x = x;
    *shown_y = y;
    const int inner = STICK_SIZE - 4;
    const int travel = inner - STICK_DOT;
    gfx_fill(&canvas, box_x + 2, BAND_Y + 2, inner, inner, COLOR_BACKGROUND);
    gfx_fill(&canvas, box_x + STICK_SIZE / 2 - 1, BAND_Y + 2, 2, inner, COLOR_PANEL);
    gfx_fill(&canvas, box_x + 2, BAND_Y + STICK_SIZE / 2 - 1, inner, 2, COLOR_PANEL);
    gfx_fill(&canvas, box_x + 2 + x * travel / 255, BAND_Y + 2 + y * travel / 255, STICK_DOT, STICK_DOT,
             COLOR_ACCENT);
}

static void draw_trigger(int box_x, uint8_t value, uint8_t *shown)
{
    if (value == *shown)
        return;
    *shown = value;
    const int inner = BAND_HEIGHT - 4;
    const int level = value * inner / 255;
    gfx_fill(&canvas, box_x + 2, BAND_Y + 2, TRIGGER_WIDTH - 4, inner - level, COLOR_BACKGROUND);
    gfx_fill(&canvas, box_x + 2, BAND_Y + 2 + inner - level, TRIGGER_WIDTH - 4, level, COLOR_GOOD);
}

/* The bar advances a fixed step per presented frame: a repeated or dropped frame shows as a
 * stutter, a flip that is not vsynced as a broken (torn) bar. */
static void draw_bar(uint32_t frame)
{
    static int shown_x = -1;
    const int x = TRACK_X + (int)((frame * BAR_STEP) % (uint32_t)(TRACK_WIDTH - BAR_WIDTH));
    if (shown_x >= 0)
        gfx_fill(&canvas, shown_x, BAND_Y, BAR_WIDTH, BAND_HEIGHT, COLOR_PANEL);
    gfx_fill(&canvas, x, BAND_Y, BAR_WIDTH, BAND_HEIGHT, COLOR_TEXT);
    shown_x = x;
}

static void draw_pad(void)
{
    static uint8_t lx, ly, rx, ry, l2, r2; /* what is on screen; the sticks start at 128, so both are drawn once */
    char names[ROW_CHARS];
    char read[32];
    draw_stick(LEFT_STICK_X, pad.lx, pad.ly, &lx, &ly);
    draw_stick(RIGHT_STICK_X, pad.rx, pad.ry, &rx, &ry);
    draw_trigger(L2_X, pad.l2, &l2);
    draw_trigger(R2_X, pad.r2, &r2);

    if (pad.last_read_rc < 0)
        snprintf(read, sizeof read, "error 0x%08x", (unsigned)pad.last_read_rc);
    else
        snprintf(read, sizeof read, "ok");
    if (pad.handle < 0)
        row(ROW_PAD, COLOR_WARN, "pad: not open (scePadOpen tries %d, user 0x%08x)", pad.open_tries,
            (unsigned)pad.user);
    else
        row(ROW_PAD, pad.connected && !pad.intercepted ? COLOR_TEXT : COLOR_WARN,
            "pad: %s  h 0x%x  user 0x%08x  %s read %s",
            !pad.connected ? "disconnected" : pad.intercepted ? "system overlay" : "connected",
            (unsigned)pad.handle, (unsigned)pad.user, pad.use_read_state ? "state" : "batch", read);
    pad_button_names(pad.held, names, 48);
    row(ROW_BUTTONS, COLOR_TEXT, "buttons 0x%08x: %s", (unsigned)pad.raw_buttons, names[0] ? names : "-");
    row(ROW_STICKS, COLOR_TEXT, "L stick %3u,%3u   R stick %3u,%3u   L2 %3u   R2 %3u   touches %u", pad.lx, pad.ly,
        pad.rx, pad.ry, pad.l2, pad.r2, pad.touch_count);
}

static void draw_net(void)
{
    static const char *const label[NET_TESTS] = {"tcp 127.0.0.1:9021 ", "tcp 127.0.0.1:47800", "udp bind port 0    "};
    for (int i = 0; i < NET_TESTS; ++i) {
        char text[160];
        const net_test_t *test = &probe.test[i];
        net_describe(test, text, sizeof text);
        row(ROW_NET_LOADER + i, !test->bsd.tried ? COLOR_MUTED : test->bsd.ok || test->sce.ok ? COLOR_GOOD : COLOR_WARN,
            "%s  %s", label[i], text);
    }
}

static void draw_log_status(void)
{
    const log_target_t *target = log_targets();
    char part[2][40];
    for (int i = 0; i < 2; ++i) {
        if (!target[i].tried)
            snprintf(part[i], sizeof part[i], "not tried");
        else if (target[i].error)
            snprintf(part[i], sizeof part[i], "errno %d", target[i].error);
        else
            snprintf(part[i], sizeof part[i], "ok (%u ms)", (unsigned)target[i].last_ms);
    }
    row(ROW_LOG, target[0].error && target[1].error ? COLOR_BAD : COLOR_TEXT, "log: /download0 %s   /data/pulsar-ps5 %s",
        part[0], part[1]);
}

static void draw_video(void)
{
    const display_info_t *info = display_info();
    if (!info->ready) {
        row(ROW_VIDEO, COLOR_BAD, "video: no display (see log)");
        return;
    }
    row(ROW_VIDEO, COLOR_TEXT, "video %ux%u  pane %ux%u  refresh id %llu (%s)  rc 0x%x", info->full_width,
        info->full_height, info->pane_width, info->pane_height, (unsigned long long)info->refresh_id,
        display_refresh_name(info->refresh_id), (unsigned)info->resolution_rc);
    if (info->tries_120 == 0)
        row(ROW_HFR, COLOR_MUTED, "120 Hz: request %d active  (Triangle asks for request 15)", info->request);
    else
        row(ROW_HFR, info->request == SCE_VIDEO_OUT_REQUEST_120HZ ? COLOR_GOOD : COLOR_WARN,
            "120 Hz: request %d active  last try: supported 0x%x configure 0x%x", info->request,
            (unsigned)info->support_rc, (unsigned)info->configure_rc);
}

/* ---- statistics over half-second windows ----------------------------------------------------------------- */

typedef struct {
    uint64_t window_start_us;
    uint64_t last_frame_us;
    uint32_t frames;         /* presented in this window */
    uint64_t flips_at_start; /* flip status word 0 at the window start */
    uint32_t max_frame_us;
    uint64_t blit_us, wait_us;
    uint32_t pad_samples_at_start;
    /* results of the last complete window */
    uint32_t fps_x100, flips_x100, average_frame_us, worst_frame_us, average_blit_us, average_wait_us, pad_rate;
} stats_t;

static stats_t stats;

static void stats_frame(uint64_t now)
{
    const display_info_t *info = display_info();
    if (stats.last_frame_us != 0 && now - stats.last_frame_us > stats.max_frame_us)
        stats.max_frame_us = (uint32_t)(now - stats.last_frame_us);
    stats.last_frame_us = now;
    ++stats.frames;
    stats.blit_us += info->blit_us;
    stats.wait_us += info->wait_us;

    const uint64_t elapsed = now - stats.window_start_us;
    if (elapsed < 500000u)
        return;
    stats.fps_x100 = (uint32_t)((uint64_t)stats.frames * 100000000u / elapsed);
    stats.flips_x100 = (uint32_t)((info->flips_completed - stats.flips_at_start) * 100000000u / elapsed);
    stats.average_frame_us = (uint32_t)(elapsed / stats.frames);
    stats.worst_frame_us = stats.max_frame_us;
    stats.average_blit_us = (uint32_t)(stats.blit_us / stats.frames);
    stats.average_wait_us = (uint32_t)(stats.wait_us / stats.frames);
    stats.pad_rate = (uint32_t)((uint64_t)(pad.samples_total - stats.pad_samples_at_start) * 1000000u / elapsed);
    stats.window_start_us = now;
    stats.frames = 0;
    stats.flips_at_start = info->flips_completed;
    stats.max_frame_us = 0;
    stats.blit_us = stats.wait_us = 0;
    stats.pad_samples_at_start = pad.samples_total;
}

static void draw_stats(void)
{
    const display_info_t *info = display_info();
    row(ROW_FRAME, COLOR_TEXT, "frame %7u   loop %u.%02u fps   flips %u.%02u/s   pad %u samples/s", info->frames,
        stats.fps_x100 / 100, stats.fps_x100 % 100, stats.flips_x100 / 100, stats.flips_x100 % 100, stats.pad_rate);
    row(ROW_TIMES, COLOR_TEXT, "frame ms avg %u.%02u worst %u.%02u   copy %u.%02u ms   flip wait %u.%02u ms",
        stats.average_frame_us / 1000, stats.average_frame_us % 1000 / 10, stats.worst_frame_us / 1000,
        stats.worst_frame_us % 1000 / 10, stats.average_blit_us / 1000, stats.average_blit_us % 1000 / 10,
        stats.average_wait_us / 1000, stats.average_wait_us % 1000 / 10);
    row(ROW_FLIP, info->flip_timeouts || info->submit_errors ? COLOR_WARN : COLOR_TEXT,
        "flip: %s  timeouts %u  errors %u (0x%x)  lines %u  mem %d",
        info->flip_events ? "events" : "polling", info->flip_timeouts, info->submit_errors,
        (unsigned)info->last_submit_rc, info->blit_lines, info->memory_type);
}

/* ---- start-up facts, exit ------------------------------------------------------------------- */

static void log_environment(int argc, char **argv)
{
    uint32_t sdk_version = 0;
    size_t length = sizeof sdk_version;
    const int rc = sysctlbyname("kern.sdk_version", &sdk_version, &length, NULL, 0);
    log_line("build %s; argc=%d argv0=%s", PULSAR_BUILD_ID, argc, argc > 0 && argv && argv[0] ? argv[0] : "(none)");
    log_line("kern.sdk_version rc=%d value=0x%08x; pid=%d uid=%d euid=%d gid=%d", rc, (unsigned)sdk_version,
             (int)getpid(), (int)getuid(), (int)geteuid(), (int)getgid());
}

/* The row-linear back buffer: ordinary heap memory, or an anonymous mapping if the heap
 * cannot give 8 MiB in one piece. */
static uint32_t *allocate_back_buffer(void)
{
    const size_t bytes = (size_t)FB_WIDTH * FB_HEIGHT * sizeof(uint32_t);
    void *memory = malloc(bytes);
    const char *source = "malloc";
    if (memory == NULL) {
        memory = mmap(NULL, (bytes + 0x3fff) & ~(size_t)0x3fff, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        source = "mmap";
        if (memory == MAP_FAILED)
            memory = NULL;
    }
    log_line("back buffer: %u bytes from %s at %p", (unsigned)bytes, source, memory);
    return memory;
}

__attribute__((noreturn)) static void park(void)
{
    for (;;)
        sceKernelUsleep(100000);
}

__attribute__((noreturn)) static void leave(void)
{
    log_set_immediate(1); /* every step of the way out reaches the file */
    log_line("exit requested: frames=%u flips=%llu", display_info()->frames,
             (unsigned long long)display_info()->flips_completed);
    display_close();
    pad_stop(&pad);
    log_line("calling sceSystemServiceLoadExec(\"exit\")");
    const int rc = sceSystemServiceLoadExec("exit", NULL);
    /* Normally not reached for long: the system removes the process. */
    log_line("sceSystemServiceLoadExec returned 0x%08x; parked", (unsigned)rc);
    park();
}

int main(int argc, char **argv)
{
    log_init();
    log_environment(argc, argv);

    canvas.width = FB_WIDTH;
    canvas.height = FB_HEIGHT;
    canvas.pixels = allocate_back_buffer();
    pad_start(&pad);
    const int display_rc = canvas.pixels ? display_open() : -1;
    if (display_rc != 0) {
        /* Nothing can be drawn: the splash must still go, or it hides the way out (spec 2.2). */
        log_line("display: bring-up failed 0x%08x; running without a picture", (unsigned)display_rc);
        log_line("sceSystemServiceHideSplashScreen=0x%08x", (unsigned)sceSystemServiceHideSplashScreen());
        log_set_immediate(0);
    }
    if (canvas.pixels == NULL) {
        /* No memory for a frame: only the exit combination is served. */
        static uint32_t one_pixel;
        canvas.pixels = &one_pixel;
        canvas.width = canvas.height = 1;
    } else {
        draw_static();
    }

    int splash_hidden = display_rc != 0;
    int probe_due = 0;
    uint64_t exit_hold_start = 0;
    uint64_t next_status_us = 0;
    const uint64_t loop_start_us = now_us();
    uint64_t next_report_us = loop_start_us + 10000000u;
    stats.window_start_us = loop_start_us;

    for (;;) {
        const uint64_t now = now_us();
        const display_info_t *info = display_info();
        pad_poll(&pad);

        if (pad.pressed & SCE_PAD_CROSS)
            probe_due = 1;
        if (pad.pressed & SCE_PAD_SQUARE) {
            log_line("Square: writing the log now");
            log_write_now();
        }
        if (pad.pressed & SCE_PAD_TRIANGLE) {
            const int wanted = info->request == SCE_VIDEO_OUT_REQUEST_120HZ ? SCE_VIDEO_OUT_REQUEST_DEFAULT
                                                                             : SCE_VIDEO_OUT_REQUEST_120HZ;
            log_set_immediate(1); /* a mode switch is a risky moment: keep the file current */
            const int result = display_set_request(wanted);
            log_line("Triangle: asked for request %d, now %d; supported=%d configure=0x%08x refresh id %llu", wanted,
                     result, info->support_rc, (unsigned)info->configure_rc, (unsigned long long)info->refresh_id);
            log_set_immediate(0);
            stats.last_frame_us = 0; /* the mode switch is not a slow frame */
            next_status_us = 0;
        }
        /* Options + Circle held together for one second leaves the application. */
        if ((pad.held & (SCE_PAD_OPTIONS | SCE_PAD_CIRCLE)) == (SCE_PAD_OPTIONS | SCE_PAD_CIRCLE)) {
            if (exit_hold_start == 0)
                exit_hold_start = now;
            if (now - exit_hold_start >= 1000000u)
                leave();
        } else {
            exit_hold_start = 0;
        }

        if (probe_due || (probe.runs == 0 && (info->frames >= 30 || !info->ready))) {
            /* Runs once shortly after the first picture (or at once without one), and on Cross. */
            probe_due = 0;
            net_probe_run(&probe);
            stats.last_frame_us = 0;
        }
        if (now >= next_status_us) {
            display_update_status();
            next_status_us = now + 1000000u;
        }

        draw_stats();
        draw_video();
        draw_pad();
        draw_net();
        draw_log_status();
        draw_bar(info->frames);

        if (display_present(&canvas, (pad.held & SCE_PAD_L1) != 0) == 0) {
            if (!splash_hidden) {
                /* The first real frame is on screen: take the launch picture away (spec 2.2). */
                splash_hidden = 1;
                log_line("first frame presented; sceSystemServiceHideSplashScreen=0x%08x",
                         (unsigned)sceSystemServiceHideSplashScreen());
                log_set_immediate(0); /* bring-up is over: from here at most one file write per second */
            }
            stats_frame(now_us());
        } else if (!splash_hidden && now - loop_start_us > 3000000u) {
            /* Flips keep failing: the splash must not stay in front of the home screen's way out. */
            splash_hidden = 1;
            log_line("no frame after 3 s; sceSystemServiceHideSplashScreen=0x%08x",
                     (unsigned)sceSystemServiceHideSplashScreen());
            log_set_immediate(0);
        }

        if (now >= next_report_us) {
            next_report_us = now + 10000000u;
            log_quiet("stats: frames=%u flips=%llu loop=%u.%02u fps flips=%u.%02u/s frame avg=%u us worst=%u us "
                      "copy=%u us wait=%u us timeouts=%u submit_errors=%u refresh=%llu request=%d pad=%u/s",
                      info->frames, (unsigned long long)info->flips_completed, stats.fps_x100 / 100,
                      stats.fps_x100 % 100, stats.flips_x100 / 100, stats.flips_x100 % 100, stats.average_frame_us,
                      stats.worst_frame_us, stats.average_blit_us, stats.average_wait_us, info->flip_timeouts,
                      info->submit_errors, (unsigned long long)info->refresh_id, info->request, stats.pad_rate);
        }
        log_service();
    }
}
