/* libc symbols Rust std (FreeBSD target) expects that the PS5 libc lacks. GPL-3.0-or-later. */
#include <pthread.h>
#include <stddef.h>
#include <stdlib.h>
#include <sys/types.h>

void pthread_set_name_np(pthread_t, const char *);

/* FreeBSD 12.2+ name; FreeBSD 11 has pthread_set_name_np. */
int pthread_setname_np(pthread_t t, const char *name) {
	pthread_set_name_np(t, name);
	return 0;
}

/* FreeBSD 12 syscall wrapper; arc4random_buf reads kern.arandom on the PS5. */
ssize_t getrandom(void *buf, size_t len, unsigned int flags) {
	(void)flags;
	arc4random_buf(buf, len);
	return (ssize_t)len;
}

/* The SDK's libc.a clock_nanosleep is raw syscall 244, which FreeBSD 13 added; on the PS5
 * (FreeBSD 11) that slot is nosys and the call kills the payload with SIGSYS. Rust std's
 * thread::sleep uses it. Linked with --wrap=clock_nanosleep; rebuilt on nanosleep (relative) + clock_gettime (absolute). */
#include <errno.h>
#include <time.h>
int __wrap_clock_nanosleep(clockid_t clk, int flags, const struct timespec *rqtp, struct timespec *rmtp) {
	struct timespec rel = *rqtp;
	if (flags & TIMER_ABSTIME) {
		struct timespec now;
		if (clock_gettime(clk, &now) != 0)
			return errno;
		rel.tv_sec = rqtp->tv_sec - now.tv_sec;
		rel.tv_nsec = rqtp->tv_nsec - now.tv_nsec;
		if (rel.tv_nsec < 0) {
			rel.tv_nsec += 1000000000L;
			rel.tv_sec -= 1;
		}
		if (rel.tv_sec < 0)
			return 0;
		rmtp = NULL;
	}
	return nanosleep(&rel, rmtp) == 0 ? 0 : errno;
}

/* The PS5 kernel answers fcntl(F_DUPFD_CLOEXEC) with EOPNOTSUPP (measured), and Rust std's
 * OwnedFd::try_clone uses it (mio clones its kqueue for the waker → tokio's IO driver
 * fails). Linked with --wrap=fcntl: emulate it with F_DUPFD + F_SETFD. */
#include <fcntl.h>
#include <stdarg.h>
#include <unistd.h>
int __real_fcntl(int fd, int cmd, ...);
int __wrap_fcntl(int fd, int cmd, ...) {
	va_list ap;
	va_start(ap, cmd);
	long arg = va_arg(ap, long);
	va_end(ap);
	if (cmd == F_DUPFD_CLOEXEC) {
		int nfd = __real_fcntl(fd, F_DUPFD, (int)arg);
		if (nfd >= 0 && __real_fcntl(nfd, F_SETFD, FD_CLOEXEC) < 0) {
			int e = errno;
			close(nfd);
			errno = e;
			return -1;
		}
		return nfd;
	}
	return __real_fcntl(fd, cmd, arg);
}

/* accept4 (FreeBSD 10) is not in the PS5 libraries: tokio's TCP listener uses it. accept, then the two flags. */
#include <sys/socket.h>
#ifndef SOCK_CLOEXEC
#define SOCK_CLOEXEC 0x10000000
#endif
#ifndef SOCK_NONBLOCK
#define SOCK_NONBLOCK 0x20000000
#endif
int accept4(int fd, struct sockaddr *addr, socklen_t *len, int flags) {
	int s = accept(fd, addr, len);
	if (s < 0)
		return s;
	if (flags & SOCK_CLOEXEC)
		__real_fcntl(s, F_SETFD, FD_CLOEXEC);
	if (flags & SOCK_NONBLOCK) {
		int fl = __real_fcntl(s, F_GETFL, 0);
		__real_fcntl(s, F_SETFL, (fl < 0 ? 0 : fl) | O_NONBLOCK);
	}
	return s;
}

/* Only std's UnixStream::peer_cred names it; nothing here uses Unix sockets. */
int getpeereid(int fd, uid_t *uid, gid_t *gid) {
	(void)fd;
	(void)uid;
	(void)gid;
	errno = ENOSYS;
	return -1;
}

/* Only std's backtrace symbolizer walks the loaded objects; panics abort, so report none. */
struct dl_phdr_info;
int dl_iterate_phdr(int (*cb)(struct dl_phdr_info *, size_t, void *), void *data) {
	(void)cb;
	(void)data;
	return 0;
}

/* The SDK's libc.a futimens is raw syscall 546, one of the last FreeBSD 11 got: not tried on the PS5, where a missing
 * one kills the payload. Rust std's File::set_times uses it (received files keep their dates). Linked with
 * --wrap=futimens: the old futimes, which libkernel exports. The access time is left as "now" when it is not given. */
#include <sys/stat.h>
#include <sys/time.h>
static struct timeval in_micros(struct timespec t, struct timeval now) {
	if (t.tv_nsec == UTIME_NOW || t.tv_nsec == UTIME_OMIT)
		return now;
	struct timeval v = { t.tv_sec, t.tv_nsec / 1000 };
	return v;
}
int __wrap_futimens(int fd, const struct timespec times[2]) {
	struct timeval now, v[2];
	if (times == NULL)
		return futimes(fd, NULL);
	gettimeofday(&now, NULL);
	v[0] = in_micros(times[0], now);
	v[1] = in_micros(times[1], now);
	return futimes(fd, v);
}

/* fdatasync came with FreeBSD 11.1; whether libkernel's works is not known, and a failure would end every copy of a
 * large file (Rust std's File::sync_data). Linked with --wrap=fdatasync: fsync does all of it. */
int __wrap_fdatasync(int fd) {
	return fsync(fd);
}
