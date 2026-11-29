/* PS5 ELF entry point for a Rust staticlib that exports pulsar_main. GPL-3.0-or-later. */
#include <stddef.h>
#include <string.h>

typedef struct notify_request {
	char useless1[45];
	char message[3075];
} notify_request_t;

int sceKernelSendNotificationRequest(int, notify_request_t *, size_t, int);
int pulsar_main(char *summary, size_t cap);

void pulsar_notify(const char *msg) {
	notify_request_t req;
	memset(&req, 0, sizeof req);
	strncpy(req.message, msg, sizeof req.message - 1);
	sceKernelSendNotificationRequest(0, &req, sizeof req, 0);
}

int main(void) {
	char summary[256] = "";
	int rc = pulsar_main(summary, sizeof summary);
	if (summary[0])
		pulsar_notify(summary);
	return rc;
}
