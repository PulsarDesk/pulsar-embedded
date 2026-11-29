/* test_log.c - host test of the log ring and of the log file writer (src/log.c).
 * Built with LOG_PATH_SANDBOX pointing at a path that cannot be written and LOG_DIR_DATA at a
 * fresh directory, so both outcomes ("not writable", "writable") are exercised. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "../src/log.h"
#include "check.h"

static int klog_lines;

int sceKernelDebugOutText(int channel, const char *text)
{
    (void)channel;
    klog_lines += text[0] != '\0';
    return 0;
}

static char *read_file(const char *path, size_t *size)
{
    FILE *file = fopen(path, "rb");
    if (!file)
        return NULL;
    static char data[128 * 1024];
    *size = fread(data, 1, sizeof data - 1, file);
    data[*size] = '\0';
    fclose(file);
    return data;
}

int main(void)
{
    size_t size = 0;
    log_init();
    const log_target_t *target = log_targets();
    CHECK(target[0].tried && target[0].error != 0); /* the "sandbox" path of this test cannot exist */
    CHECK(target[1].tried && target[1].error == 0);

    /* Start-up is in immediate mode: every event is in the file at once. */
    char *text = read_file(target[1].path, &size);
    CHECK(text != NULL && strstr(text, "Pulsar PS5 title starting") != NULL);
    CHECK(text != NULL && strstr(text, "NOT writable") != NULL);
    CHECK(text != NULL && strstr(text, ": writable") != NULL);
    log_line("immediate event");
    text = read_file(target[1].path, &size);
    CHECK(text != NULL && strstr(text, "immediate event") != NULL);

    /* Frame-loop mode: an event reaches the file once the last write is a second old. */
    log_set_immediate(0);
    log_line("deferred event");
    log_service();
    text = read_file(target[1].path, &size);
    CHECK(text != NULL && strstr(text, "deferred event") == NULL);
    sleep(1);
    usleep(100000);
    log_service();
    text = read_file(target[1].path, &size);
    CHECK(text != NULL && strstr(text, "deferred event") != NULL);

    /* Statistics alone do not rewrite the file before 30 s. */
    log_quiet("quiet line");
    log_service();
    text = read_file(target[1].path, &size);
    CHECK(text != NULL && strstr(text, "quiet line") == NULL);
    log_write_now();
    text = read_file(target[1].path, &size);
    CHECK(text != NULL && strstr(text, "quiet line") != NULL);

    /* Far more lines than fit: the head is kept, the ring keeps the newest, no line is cut. */
    for (int i = 0; i < 3000; ++i)
        log_line("line %d with some padding to make it longer ......................", i);
    log_write_now();
    text = read_file(target[1].path, &size);
    CHECK(text != NULL);
    if (text != NULL) {
        CHECK(size <= 12288 + 20480 + 64);
        CHECK(strncmp(text, "[pulsar] ", 9) == 0);
        CHECK(strstr(text, "Pulsar PS5 title starting") != NULL);
        CHECK(strstr(text, "older lines dropped") != NULL);
        CHECK(strstr(text, "line 0 with") != NULL);
        CHECK(strstr(text, "line 2999 with") != NULL);
        CHECK(text[size - 1] == '\n');
        int cut = 0, lines = 0, previous = -1, in_tail = 0, gaps = 0;
        for (char *line = strtok(text, "\n"); line != NULL; line = strtok(NULL, "\n")) {
            ++lines;
            cut += strncmp(line, "[pulsar] ", 9) != 0;
            if (strstr(line, "older lines dropped")) {
                in_tail = 1;
                previous = -1;
                continue;
            }
            const char *numbered = strstr(line, " line ");
            int number = -1;
            if (numbered != NULL && sscanf(numbered, " line %d", &number) == 1) {
                if (previous >= 0 && number != previous + 1)
                    ++gaps;
                previous = number;
            }
        }
        CHECK(cut == 0);
        CHECK(gaps == 0);       /* consecutive inside the head and inside the tail */
        CHECK(in_tail == 1);
        CHECK(previous == 2999); /* the file ends with the newest line */
        CHECK(lines > 300);
    }
    CHECK(klog_lines >= 3000);

    /* The temporary file is gone after the rename. */
    char temporary[512];
    snprintf(temporary, sizeof temporary, "%s.tmp", target[1].path);
    CHECK(access(temporary, F_OK) != 0);
    return test_result("test_log");
}
