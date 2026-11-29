/* log.c - see log.h. Single-threaded: only the main loop logs. */
#include "log.h"

#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "sce.h"

/* The first lines (start-up, the most useful ones) are kept for good; later lines go to a
 * ring that keeps the newest. The file is head + ring, at most ~32 KiB. */
#define HEAD_BYTES 12288u
#define RING_BYTES 20480u

static char head[HEAD_BYTES];
static size_t head_used;
static int head_closed;
static char ring[RING_BYTES];
static size_t ring_next;
static int ring_wrapped;

static uint64_t started_us;
static uint64_t last_write_us;
static int immediate = 1; /* write the files on every event (start-up, mode switch, exit) */
static int dirty; /* an event was logged since the last write */
static int stale; /* only statistics were logged since the last write */

/* The host unit test redirects the three paths with -D. */
#ifndef LOG_PATH_SANDBOX
#define LOG_PATH_SANDBOX "/download0/pulsar-app.log"
#endif
#ifndef LOG_DIR_DATA
#define LOG_DIR_DATA "/data/pulsar-ps5"
#endif

static log_target_t targets[LOG_TARGETS] = {
    {LOG_PATH_SANDBOX, 0, 0, 0},
    {LOG_DIR_DATA "/app.log", 0, 0, 0},
};

const log_target_t *log_targets(void)
{
    return targets;
}

static void remember(const char *text, size_t length)
{
    if (!head_closed && head_used + length <= HEAD_BYTES) {
        memcpy(head + head_used, text, length);
        head_used += length;
        return;
    }
    head_closed = 1;
    for (size_t i = 0; i < length; ++i) {
        ring[ring_next++] = text[i];
        if (ring_next == RING_BYTES) {
            ring_next = 0;
            ring_wrapped = 1;
        }
    }
}

static void emit(const char *format, va_list arguments)
{
    char line[400];
    const uint64_t ms = (now_us() - started_us) / 1000u;
    int used = snprintf(line, sizeof line, "[pulsar] %5u.%03u ", (unsigned)(ms / 1000u),
                        (unsigned)(ms % 1000u));
    int body = vsnprintf(line + used, sizeof line - (size_t)used - 1, format, arguments);
    if (body < 0)
        body = 0;
    used += body;
    if (used > (int)sizeof line - 2)
        used = (int)sizeof line - 2;
    line[used++] = '\n';
    line[used] = '\0';
    sceKernelDebugOutText(0, line);
    remember(line, (size_t)used);
}

void log_line(const char *format, ...)
{
    va_list arguments;
    va_start(arguments, format);
    emit(format, arguments);
    va_end(arguments);
    dirty = 1;
    if (immediate)
        log_write_now();
}

void log_set_immediate(int on)
{
    immediate = on;
}

void log_quiet(const char *format, ...)
{
    va_list arguments;
    va_start(arguments, format);
    emit(format, arguments);
    va_end(arguments);
    stale = 1;
}

static int write_all(int fd, const char *data, size_t length)
{
    while (length > 0) {
        const ssize_t done = write(fd, data, length);
        if (done <= 0)
            return -1;
        data += done;
        length -= (size_t)done;
    }
    return 0;
}

/* The whole log into an open file; 0 or -1 with errno set. */
static int write_log(int fd)
{
    static const char gap[] = "[pulsar] ... older lines dropped ...\n";
    if (write_all(fd, head, head_used) != 0)
        return -1;
    if (!ring_wrapped)
        return write_all(fd, ring, ring_next);
    /* The ring is full and its oldest byte is at ring_next. Start after the first line end,
     * so that no half line is written. */
    size_t skip = 0;
    while (skip < RING_BYTES && ring[(ring_next + skip) % RING_BYTES] != '\n')
        ++skip;
    if (skip >= RING_BYTES)
        return 0;
    ++skip;
    const size_t start = (ring_next + skip) % RING_BYTES;
    const size_t count = RING_BYTES - skip;
    const size_t first = count < RING_BYTES - start ? count : RING_BYTES - start;
    if (write_all(fd, gap, sizeof gap - 1) != 0 || write_all(fd, ring + start, first) != 0)
        return -1;
    return write_all(fd, ring, count - first);
}

/* Write to "<path>.tmp" and rename over the file, so a reader never sees half a log
 * (spec 1.8). If the rename is refused, write the file in place. Returns 0 or an errno. */
static int write_target(const char *path)
{
    char temporary[256];
    snprintf(temporary, sizeof temporary, "%s.tmp", path);
    int fd = open(temporary, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0)
        return errno;
    if (write_log(fd) != 0) {
        const int error = errno ? errno : EIO;
        close(fd);
        return error;
    }
    close(fd);
    if (rename(temporary, path) == 0)
        return 0;
    unlink(temporary);
    fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0)
        return errno;
    const int error = write_log(fd) != 0 ? (errno ? errno : EIO) : 0;
    close(fd);
    return error;
}

void log_write_now(void)
{
    dirty = stale = 0;
    for (int i = 0; i < LOG_TARGETS; ++i) {
        const uint64_t before = now_us();
        targets[i].error = write_target(targets[i].path);
        targets[i].tried = 1;
        targets[i].last_ms = (uint32_t)((now_us() - before) / 1000u);
    }
    last_write_us = now_us();
}

void log_service(void)
{
    const uint64_t age = now_us() - last_write_us;
    if ((dirty && age >= 1000000u) || (stale && age >= 30000000u))
        log_write_now();
}

void log_init(void)
{
    started_us = now_us();
    /* /data/pulsar-ps5 belongs to the host payload; the title only creates it if it is allowed to. */
    const int made_errno = mkdir(LOG_DIR_DATA, 0777) == 0 ? 0 : errno;
    log_line("Pulsar PS5 title starting"); /* immediate mode: this is the first write of both files */
    log_line("log file %s: %s (errno %d)", targets[0].path, targets[0].error ? "NOT writable" : "writable",
             targets[0].error);
    log_line("log file %s: %s (errno %d, mkdir errno %d)", targets[1].path,
             targets[1].error ? "NOT writable" : "writable", targets[1].error, made_errno);
}
