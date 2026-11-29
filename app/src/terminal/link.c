/* The title's connection to the Pulsar payload (see link.h). GPL-3.0-or-later. */
#include "link.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define CONNECT_TIMEOUT_MS 1000
/* One buffer for everything but video: the largest message is a raw full-screen UI_RECT (8.3 MB). */
#define SHARED_BYTES (12u << 20)
/* Access units wait in slots of their own: the queue's ten, one being decoded, one being read. */
/* Split screen feeds up to four streams through these: more slots, each still larger than a 4K keyframe. */
#define UNIT_SLOTS 24
#define UNIT_BYTES (3u << 20)

int32_t sceKernelMapNamedFlexibleMemory(void **address, size_t length, int protection, int flags, const char *name);

static atomic_int sock = -1;
static pthread_mutex_t send_lock = PTHREAD_MUTEX_INITIALIZER;
static uint8_t *shared, *units;
static pthread_mutex_t slot_lock = PTHREAD_MUTEX_INITIALIZER;
static uint8_t slot_taken[UNIT_SLOTS];

int link_init(void)
{
	if (shared) return 0;
	void *a = NULL, *b = NULL;
	int rc = sceKernelMapNamedFlexibleMemory(&a, SHARED_BYTES, 0x03, 0, "PulsarLink");
	if (rc != 0) return rc;
	rc = sceKernelMapNamedFlexibleMemory(&b, (size_t)UNIT_SLOTS * UNIT_BYTES, 0x03, 0, "PulsarUnits");
	if (rc != 0) return rc;
	shared = a;
	units = b;
	return 0;
}

static uint8_t *slot_take(void)
{
	uint8_t *slot = NULL;
	pthread_mutex_lock(&slot_lock);
	for (int i = 0; i < UNIT_SLOTS && !slot; ++i) {
		if (!slot_taken[i]) {
			slot_taken[i] = 1;
			slot = units + (size_t)i * UNIT_BYTES;
		}
	}
	pthread_mutex_unlock(&slot_lock);
	return slot;
}

void link_release(uint8_t *unit)
{
	if (unit == NULL || unit < units) return;
	const size_t index = (size_t)(unit - units) / UNIT_BYTES;
	if (index >= UNIT_SLOTS) return;
	pthread_mutex_lock(&slot_lock);
	slot_taken[index] = 0;
	pthread_mutex_unlock(&slot_lock);
}

/* A connected TCP socket to 127.0.0.1:port, or a negative errno. */
static int dial(uint16_t port)
{
	const int fd = socket(AF_INET, SOCK_STREAM, 0);
	if (fd < 0) return -errno;
	int one = 1;
	setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof one);
	struct sockaddr_in address;
	memset(&address, 0, sizeof address);
	address.sin_len = sizeof address;
	address.sin_family = AF_INET;
	address.sin_port = htons(port);
	address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	/* Non-blocking for the connect only: a dead port must not stall the caller. */
	const int flags = fcntl(fd, F_GETFL, 0);
	fcntl(fd, F_SETFL, flags | O_NONBLOCK);
	int rc = connect(fd, (const struct sockaddr *)&address, sizeof address);
	if (rc != 0 && errno == EINPROGRESS) {
		struct pollfd wait = {.fd = fd, .events = POLLOUT};
		rc = poll(&wait, 1, CONNECT_TIMEOUT_MS) == 1 ? 0 : -1;
		if (rc != 0) errno = ETIMEDOUT;
		int error = 0;
		socklen_t length = sizeof error;
		if (rc == 0 && (getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length) != 0 || error != 0)) {
			errno = error ? error : EIO;
			rc = -1;
		}
	}
	if (rc != 0) {
		const int error = errno ? errno : EIO;
		close(fd);
		return -error;
	}
	fcntl(fd, F_SETFL, flags & ~O_NONBLOCK);
	setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
	return fd;
}

static int write_all(int fd, const uint8_t *data, size_t length)
{
	while (length) {
		const ssize_t n = send(fd, data, length, 0);
		if (n < 0 && errno == EINTR) continue;
		if (n <= 0) return -1;
		data += n;
		length -= (size_t)n;
	}
	return 0;
}

static int read_all(int fd, uint8_t *data, size_t length)
{
	while (length) {
		const ssize_t n = recv(fd, data, length, 0);
		if (n < 0 && errno == EINTR) continue;
		if (n <= 0) return -1;
		data += n;
		length -= (size_t)n;
	}
	return 0;
}

int link_connect(void)
{
	link_close();
	const int fd = dial(LINK_PORT);
	if (fd < 0) return fd;
	/* Room for a burst of video while the screen thread is busy. */
	int size = 4 << 20;
	setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &size, sizeof size);
	atomic_store(&sock, fd);
	return 0;
}

int link_send(uint8_t type, const void *payload, uint32_t length)
{
	uint8_t head[8] = {type, 0, 0, 0, (uint8_t)length, (uint8_t)(length >> 8), (uint8_t)(length >> 16), (uint8_t)(length >> 24)};
	pthread_mutex_lock(&send_lock);
	const int fd = atomic_load(&sock);
	int rc = fd < 0 ? -1 : write_all(fd, head, sizeof head);
	if (rc == 0 && length) rc = write_all(fd, payload, length);
	pthread_mutex_unlock(&send_lock);
	return rc;
}

void link_log(const char *format, ...)
{
	char line[400];
	va_list arguments;
	va_start(arguments, format);
	const int n = vsnprintf(line, sizeof line, format, arguments);
	va_end(arguments);
	if (n > 0) link_send(MSG_LOG, line, (uint32_t)(n < (int)sizeof line ? n : (int)sizeof line - 1));
}

int link_read(uint8_t **payload, uint32_t *length)
{
	*payload = NULL;
	*length = 0;
	const int fd = atomic_load(&sock);
	uint8_t head[8];
	if (fd < 0 || shared == NULL || read_all(fd, head, sizeof head) != 0) return -1;
	const uint32_t n = (uint32_t)head[4] | (uint32_t)head[5] << 8 | (uint32_t)head[6] << 16 | (uint32_t)head[7] << 24;
	/* 64 spare bytes: the decoder's bitstream reader may look past the end of an access unit. */
	if (n > SHARED_BYTES - 64) return -1;
	if (n == 0) return head[0];
	uint8_t *data = shared;
	if (head[0] == MSG_VIDEO_AU) {
		uint8_t *slot = n <= UNIT_BYTES - 64 ? slot_take() : NULL;
		if (slot == NULL) {
			/* No room: the unit is read off the socket and dropped; the caller asks for a keyframe. */
			if (read_all(fd, shared, n) != 0) return -1;
			*length = n;
			return head[0];
		}
		data = slot;
	}
	if (read_all(fd, data, n) != 0) {
		if (data != shared) link_release(data);
		return -1;
	}
	memset(data + n, 0, 64);
	*payload = data;
	*length = n;
	return head[0];
}

void link_close(void)
{
	pthread_mutex_lock(&send_lock);
	const int fd = atomic_exchange(&sock, -1);
	pthread_mutex_unlock(&send_lock);
	if (fd >= 0) {
		shutdown(fd, SHUT_RDWR); /* wakes a reader blocked in recv */
		close(fd);
	}
}

int link_start_payload(const char *path)
{
	const int file = open(path, O_RDONLY);
	if (file < 0) return -errno;
	const int fd = dial(9021);
	if (fd < 0) {
		close(file);
		return fd;
	}
	static uint8_t block[65536];
	int rc = 0;
	for (;;) {
		const ssize_t n = read(file, block, sizeof block);
		if (n < 0 && errno == EINTR) continue;
		if (n < 0) rc = -errno;
		if (n <= 0) break;
		if (write_all(fd, block, (size_t)n) != 0) {
			rc = -(errno ? errno : EIO);
			break;
		}
	}
	close(file);
	close(fd); /* the loader starts the program when the sender closes */
	return rc;
}
