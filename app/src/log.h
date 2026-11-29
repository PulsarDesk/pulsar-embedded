/* log.h - text log: kernel log line + in-memory ring that is written to a small file.
 *
 * Every line goes to sceKernelDebugOutText(0, ...) (klog, port 3232) and into memory. The
 * memory copy is rewritten as a whole file to
 *     /download0/pulsar-app.log      (title sandbox, needs downloadDataSize > 0)
 *     /data/pulsar-ps5/app.log       (only if the firmware lets a title reach /data)
 * and the log itself records which of the two was writable.
 */
#ifndef PULSAR_LOG_H
#define PULSAR_LOG_H

#include <stdint.h>
#include <time.h>

/* Monotonic microseconds (spec 8.4: clock_gettime(CLOCK_MONOTONIC)). */
static inline uint64_t now_us(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000u + (uint64_t)ts.tv_nsec / 1000u;
}

#define LOG_TARGETS 2

typedef struct {
    const char *path;
    int tried;       /* a write was attempted */
    int error;       /* errno of the last attempt, 0 = written */
    uint32_t last_ms; /* duration of the last write */
} log_target_t;

void log_init(void);

/* Immediate mode (on after log_init): every event is written to the files at once, so that a
 * crash during bring-up still leaves a complete file. Switch it off for the frame loop. */
void log_set_immediate(int on);

/* An event: logged, and the files are rewritten at the next log_service(). */
void log_line(const char *format, ...) __attribute__((format(printf, 1, 2)));
/* Periodic statistics: logged; reaches the files with the next event, or after 30 s. */
void log_quiet(const char *format, ...) __attribute__((format(printf, 1, 2)));

/* Rewrite the files if an event was logged and the last write is at least a second old, or
 * if only statistics are new and it is 30 s old. A write can cost a frame; call once per frame. */
void log_service(void);
/* Rewrite the files now. */
void log_write_now(void);

const log_target_t *log_targets(void);

#endif
