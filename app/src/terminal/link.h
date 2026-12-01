/* The title's connection to the Pulsar payload (docs/spec/terminal-protocol.md). GPL-3.0-or-later. */
#ifndef PULSAR_TERM_LINK_H
#define PULSAR_TERM_LINK_H

#include <stddef.h>
#include <stdint.h>

#define LINK_PORT 47800
#define LINK_VERSION 1u
#define LINK_MAX_PAYLOAD (16u << 20)

enum {
	/* Title to payload. */
	MSG_HELLO = 0x01,
	MSG_PAD = 0x02,
	MSG_FRAME_SHOWN = 0x03,
	MSG_NEED_KEYFRAME = 0x04,
	MSG_LOG = 0x05,
	MSG_BYE = 0x06,
	MSG_KEY = 0x08,
	MSG_MOUSE = 0x09,
	MSG_MIC = 0x0a,
	/* u8 intercepted: the title runs (every 250 ms); 1 while a system screen is over it (the pad says so). */
	MSG_ALIVE = 0x0b,
	/* Payload to title. */
	MSG_UI_RECT = 0x81,
	MSG_VIEW = 0x82,
	MSG_VIDEO_CONFIG = 0x83,
	MSG_VIDEO_AU = 0x84,
	MSG_AUDIO = 0x85,
	MSG_RUMBLE = 0x86,
	MSG_EXIT = 0x88,
	MSG_DISPLAY = 0x89,
	MSG_REPLACE = 0x8a,
	MSG_TRIGGER = 0x8b,
	MSG_UI_BACKGROUND = 0x8c,
	MSG_HAPTICS = 0x8d,
	MSG_MIC_ON = 0x8e,
	MSG_UI_FX = 0x8f,
	MSG_LAYOUT = 0x90,
	MSG_FIT = 0x91,
	MSG_PACING = 0x92,
	MSG_FSR = 0x93,
	MSG_SCREEN = 0x94,
	MSG_HDR_GAIN = 0x95,
	/* u8 channels (2 or 8), 3 bytes 0, then s16 frames: the stream's sound (8 = L, R, C, LFE, Ls, Rs, Lb, Rb). */
	MSG_AUDIO_MULTI = 0x96,
};

/* Maps the receive buffers (once, before the first connect): the title's heap cannot give megabytes. 0, or the
 * failing call's code. */
int link_init(void);
/* Connects to the payload on loopback. 0, or the negative errno of the failing call. */
int link_connect(void);
/* Sends one message. Safe from any thread. 0, or -1 when the connection is gone. */
int link_send(uint8_t type, const void *payload, uint32_t length);
/* Sends one line of text for the payload's log. */
void link_log(const char *format, ...) __attribute__((format(printf, 1, 2)));
/* Blocks for the next message. Returns its type with `*payload` and `*length`, or -1 when the connection is gone.
 * One reader thread only. The payload of a VIDEO_AU is a slot of its own: the caller keeps it as long as it likes
 * and hands it back with link_release; when every slot is taken the unit is read and thrown away and `*payload` is
 * NULL. Every other payload lives in one shared buffer, valid until the next link_read. */
int link_read(uint8_t **payload, uint32_t *length);
void link_release(uint8_t *unit);
void link_close(void);

/* Hands the file at `path` to the ELF loader on loopback port 9021 (starts the payload). 0, or a negative errno. */
int link_start_payload(const char *path);

#endif
