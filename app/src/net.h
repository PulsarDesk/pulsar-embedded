/* net.h - loopback / UDP probe: can a title dial 127.0.0.1 and use UDP on this firmware?
 *
 * Each test runs with plain BSD socket calls first (spec 7.1). Only if those do not run (no
 * socket, or an error other than "connection refused") the sceNet equivalents (spec 7.3) are
 * tried as well, and both results are kept.
 */
#ifndef PULSAR_NET_H
#define PULSAR_NET_H

#include <stdint.h>

typedef struct {
    int tried;
    int ok;            /* TCP: connected; UDP: bound */
    const char *stage; /* call that failed: "socket", "connect", "bind", ... ("" when ok) */
    int error;         /* errno of that call (sceNet: *sceNetErrnoLoc()), 0 when ok */
    int rc;            /* sceNet only: raw negative return value of the failed call */
    uint32_t ms;       /* duration */
    uint16_t port;     /* UDP: local port after bind */
} net_result_t;

typedef struct {
    uint16_t port;     /* TCP target on 127.0.0.1; 0 for the UDP bind test */
    net_result_t bsd;
    net_result_t sce;  /* tried only when the BSD calls did not run */
} net_test_t;

#define NET_TESTS 3 /* tcp 9021, tcp 47800, udp bind */

typedef struct {
    net_test_t test[NET_TESTS];
    uint32_t runs;
} net_probe_t;

/* Connect + close (nothing is sent) to 127.0.0.1:9021 and :47800, then a UDP socket bound to
 * port 0. Blocks for at most about one second per unreachable target. Logs every result. */
void net_probe_run(net_probe_t *probe);

/* One line of text for a result, e.g. "bsd: connected (1 ms)". */
void net_describe(const net_test_t *test, char *out, int size);

#endif
