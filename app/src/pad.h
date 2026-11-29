/* pad.h - the launching user's controller (spec 6.1 - 6.3). */
#ifndef PULSAR_PAD_H
#define PULSAR_PAD_H

#include <stdint.h>

typedef struct {
    int32_t user;            /* from sceUserServiceGetInitialUser */
    int user_service_rc;     /* sceUserServiceInitialize */
    int initial_user_rc;     /* sceUserServiceGetInitialUser */
    int init_rc;             /* scePadInit */
    int handle;              /* scePadOpen result; negative until the pad is open */
    int open_tries;
    int use_read_state;      /* 0: batch scePadRead, 1: fell back to scePadReadState */

    int connected;           /* newest sample */
    int intercepted;         /* a system overlay owns input */
    uint32_t raw_buttons;    /* newest sample, unmasked */
    uint32_t held;           /* buttons down now (0 while intercepted or disconnected) */
    uint32_t pressed;        /* buttons that went down since the previous pad_poll */
    uint8_t lx, ly, rx, ry;  /* sticks, centre 128 */
    uint8_t l2, r2;          /* analog triggers */
    uint8_t touch_count;
    uint8_t connected_count;
    uint64_t timestamp_us;

    int last_read_rc;        /* last scePadRead / scePadReadState result */
    int read_errors;         /* consecutive failed reads */
    uint32_t samples_total;  /* samples received since start */
} pad_t;

/* User service + scePadInit. The pad itself is opened by pad_poll, one try per 50 ms, because
 * the pad service can lag behind title start. */
void pad_start(pad_t *pad);
void pad_poll(pad_t *pad);
void pad_stop(pad_t *pad);

/* Names of the buttons in `buttons`, space separated, into `out`. */
void pad_button_names(uint32_t buttons, char *out, int size);

#endif
