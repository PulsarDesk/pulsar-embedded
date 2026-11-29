/* net.c - see net.h. */
#include "net.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#include "log.h"
#include "sce.h"

#define CONNECT_TIMEOUT_MS 1000

static const uint16_t tcp_ports[2] = {9021 /* ELF loader */, 47800 /* Pulsar host control */};

/* 127.0.0.1:port, or 0.0.0.0:0 for the UDP bind. BSD layout: length byte first (spec 7.3). */
static struct sockaddr_in address_for(uint16_t port)
{
    struct sockaddr_in address;
    memset(&address, 0, sizeof address);
#ifndef __linux__ /* the host simulator runs on Linux, whose sockaddr has no length byte */
    address.sin_len = sizeof address;
#endif
    address.sin_family = AF_INET;
    address.sin_port = htons(port);
    address.sin_addr.s_addr = htonl(port ? INADDR_LOOPBACK : INADDR_ANY);
    return address;
}

static void begin(net_result_t *result)
{
    memset(result, 0, sizeof *result);
    result->tried = 1;
    result->stage = "";
}

static void fail(net_result_t *result, const char *stage, int error, int rc)
{
    result->ok = 0;
    result->stage = stage;
    result->error = error;
    result->rc = rc;
}

/* ---- plain BSD calls ------------------------------------------------------------------- */

static void bsd_tcp(uint16_t port, net_result_t *result)
{
    const uint64_t started = now_us();
    begin(result);
    const int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) {
        fail(result, "socket", errno, 0);
    } else {
#ifdef SO_NOSIGPIPE
        int one = 1;
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof one);
#endif
        /* Non-blocking, so that an unreachable target cannot stall the frame loop for long. */
        const int flags = fcntl(fd, F_GETFL, 0);
        if (flags >= 0)
            fcntl(fd, F_SETFL, flags | O_NONBLOCK);
        const struct sockaddr_in address = address_for(port);
        int error = connect(fd, (const struct sockaddr *)&address, sizeof address) == 0 ? 0 : errno;
        if (error == EINPROGRESS || error == EWOULDBLOCK || error == EINTR) {
            struct pollfd wait = {fd, POLLOUT, 0};
            const int ready = poll(&wait, 1, CONNECT_TIMEOUT_MS);
            socklen_t length = sizeof error;
            if (ready == 0)
                error = ETIMEDOUT;
            else if (ready < 0 || getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length) != 0)
                error = errno;
        }
        if (error != 0)
            fail(result, "connect", error, 0);
        else
            result->ok = 1;
        close(fd);
    }
    result->ms = (uint32_t)((now_us() - started) / 1000u);
}

static void bsd_udp(net_result_t *result)
{
    const uint64_t started = now_us();
    begin(result);
    const int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) {
        fail(result, "socket", errno, 0);
    } else {
        struct sockaddr_in address = address_for(0);
        socklen_t length = sizeof address;
        if (bind(fd, (const struct sockaddr *)&address, sizeof address) != 0) {
            fail(result, "bind", errno, 0);
        } else {
            result->ok = 1;
            if (getsockname(fd, (struct sockaddr *)&address, &length) == 0)
                result->port = ntohs(address.sin_port);
        }
        close(fd);
    }
    result->ms = (uint32_t)((now_us() - started) / 1000u);
}

/* ---- sceNet equivalents (errors are negative; errno comes from sceNetErrnoLoc) ---------- */

static int sce_errno(void)
{
    const int *location = sceNetErrnoLoc();
    return location ? *location : 0;
}

static void sce_tcp(uint16_t port, net_result_t *result)
{
    const uint64_t started = now_us();
    begin(result);
    const int fd = sceNetSocket("pulsar-probe-tcp", AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (fd < 0) {
        fail(result, "sceNetSocket", sce_errno(), fd);
    } else {
        /* Bound the blocking connect the way a loopback client of the ELF loader does. */
        const int timeout_us = CONNECT_TIMEOUT_MS * 1000;
        sceNetSetsockopt(fd, SCE_NET_SOL_SOCKET, SCE_NET_SO_SNDTIMEO, &timeout_us, sizeof timeout_us);
        sceNetSetsockopt(fd, SCE_NET_SOL_SOCKET, SCE_NET_SO_RCVTIMEO, &timeout_us, sizeof timeout_us);
        sceNetSetsockopt(fd, SCE_NET_SOL_SOCKET, SCE_NET_SO_CONNECTTIMEO, &timeout_us, sizeof timeout_us);
        const struct sockaddr_in address = address_for(port);
        const int rc = sceNetConnect(fd, (const struct sockaddr *)&address, sizeof address);
        if (rc < 0)
            fail(result, "sceNetConnect", sce_errno(), rc);
        else
            result->ok = 1;
        sceNetSocketClose(fd);
    }
    result->ms = (uint32_t)((now_us() - started) / 1000u);
}

static void sce_udp(net_result_t *result)
{
    const uint64_t started = now_us();
    begin(result);
    const int fd = sceNetSocket("pulsar-probe-udp", AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) {
        fail(result, "sceNetSocket", sce_errno(), fd);
    } else {
        struct sockaddr_in address = address_for(0);
        uint32_t length = sizeof address;
        const int rc = sceNetBind(fd, (const struct sockaddr *)&address, sizeof address);
        if (rc < 0) {
            fail(result, "sceNetBind", sce_errno(), rc);
        } else {
            result->ok = 1;
            if (sceNetGetsockname(fd, (struct sockaddr *)&address, &length) >= 0)
                result->port = ntohs(address.sin_port);
        }
        sceNetSocketClose(fd);
    }
    result->ms = (uint32_t)((now_us() - started) / 1000u);
}

/* ---- text ------------------------------------------------------------------------------ */

static const char *errno_name(int error)
{
    switch (error) {
    case EPERM:
        return "EPERM";
    case EACCES:
        return "EACCES";
    case ECONNREFUSED:
        return "ECONNREFUSED";
    case ETIMEDOUT:
        return "ETIMEDOUT";
    case ENETUNREACH:
        return "ENETUNREACH";
    case EHOSTUNREACH:
        return "EHOSTUNREACH";
    case EADDRNOTAVAIL:
        return "EADDRNOTAVAIL";
    case EADDRINUSE:
        return "EADDRINUSE";
    case EAFNOSUPPORT:
        return "EAFNOSUPPORT";
    case EPROTONOSUPPORT:
        return "EPROTONOSUPPORT";
    case ENOSYS:
        return "ENOSYS";
    case EINVAL:
        return "EINVAL";
    case EMFILE:
        return "EMFILE";
    default:
        return "?";
    }
}

static int describe_one(const char *family, const net_result_t *result, int udp, char *out, int size)
{
    if (result->ok && udp)
        return snprintf(out, (size_t)size, "%s: bound, port %u", family, (unsigned)result->port);
    if (result->ok)
        return snprintf(out, (size_t)size, "%s: connected (%u ms)", family, (unsigned)result->ms);
    if (result->rc != 0)
        return snprintf(out, (size_t)size, "%s: %s 0x%08x errno %d (%s)", family, result->stage,
                        (unsigned)result->rc, result->error, errno_name(result->error));
    return snprintf(out, (size_t)size, "%s: %s errno %d (%s)", family, result->stage, result->error,
                    errno_name(result->error));
}

void net_describe(const net_test_t *test, char *out, int size)
{
    const int udp = test->port == 0;
    out[0] = '\0';
    if (!test->bsd.tried) {
        snprintf(out, (size_t)size, "not run yet");
        return;
    }
    int used = describe_one("bsd", &test->bsd, udp, out, size);
    if (test->sce.tried && used > 0 && used < size - 4) {
        used += snprintf(out + used, (size_t)(size - used), " | ");
        if (used < size)
            describe_one("sce", &test->sce, udp, out + used, size - used);
    }
}

/* Did the BSD calls run at all? "Connection refused" is an answer, not a failure to run. */
static int bsd_ran(const net_result_t *result)
{
    return result->ok || (strcmp(result->stage, "connect") == 0 && result->error == ECONNREFUSED);
}

void net_probe_run(net_probe_t *probe)
{
    char text[160];
    ++probe->runs;
    for (int i = 0; i < 2; ++i) {
        net_test_t *test = &probe->test[i];
        memset(test, 0, sizeof *test);
        test->port = tcp_ports[i];
        bsd_tcp(test->port, &test->bsd);
        if (!bsd_ran(&test->bsd))
            sce_tcp(test->port, &test->sce);
        net_describe(test, text, sizeof text);
        log_line("net: run %u tcp 127.0.0.1:%u %s", (unsigned)probe->runs, (unsigned)test->port, text);
    }
    net_test_t *udp = &probe->test[2];
    memset(udp, 0, sizeof *udp);
    bsd_udp(&udp->bsd);
    if (!udp->bsd.ok)
        sce_udp(&udp->sce);
    net_describe(udp, text, sizeof text);
    log_line("net: run %u udp socket + bind 0.0.0.0:0 %s", (unsigned)probe->runs, text);
}
