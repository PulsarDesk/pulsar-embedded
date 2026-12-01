/* terminal.c - the Pulsar title: a thin terminal of the Pulsar payload. GPL-3.0-or-later.
 *
 * Everything Pulsar does (host, client, user interface) runs in the background payload; this program only owns
 * what a title can own: the screen, the hardware decoder, the audio port and the controller. It dials the payload
 * on loopback (docs/spec/terminal-protocol.md) and starts it first if it is not running.
 *
 * Threads (never named: naming hangs on this system):
 *   screen (main)  owns the display: shows the newest decoded picture or the UI layer, one flip at a time
 *   decode         owns the decoder: decodes every access unit, publishes the newest picture
 *   reader         socket to state: UI layer pixels, view, access-unit queue, audio, rumble
 *   pad            controller at 1 kHz to PAD messages
 *   audio          inside audio.c
 */
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <math.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#include "audio.h"
#include "convert.h"
#include "gpu.h"
#include "display.h"
#include "gfx.h"
#include "haptics.h"
#include "mic.h"
#include "ui_fx.h"
#include "vdec_probe.h"
#include "kbm.h"
#include "link.h"
#include "log.h"
#include "pad.h"
#include "sce.h"
#include "vdec.h"

#define PAYLOAD_PATH "/app0/payloads/host.elf"
/* Access units waiting for the decoder. A full-screen UI update keeps the reader busy for a few milliseconds and
 * the units behind it arrive in one burst: at 120 fps ten of them are 83 ms. */
#define QUEUE_MAX 20
#define COLOR_BACK RGB(12, 16, 28)
#define COLOR_TEXT RGB(235, 238, 245)
#define COLOR_DIM RGB(140, 150, 170)
#define COLOR_WARN RGB(255, 170, 60)

struct ScePadVibration {
	uint8_t large, small;
};
int32_t scePadSetVibration(int32_t handle, const struct ScePadVibration *vibration);

struct unit {
	uint8_t *message; /* the VIDEO_AU payload in a slot of link.c: 16 bytes of header, then the access unit */
	uint32_t length;
	int pane;         /* split screen: 0 the first stream, 1 the second */
};

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t wake = PTHREAD_COND_INITIALIZER;
/* Under `lock`: */
static canvas_t ui;              /* the UI layer: row-linear RGBA, straight alpha */
static int view;                 /* 0 UI, 1 stream with the UI layer on top, 2 stream only */
static int view_changed;
static rect_t overlay_box;       /* where the UI layer may be non-transparent (view 1) */
static struct unit queue[QUEUE_MAX];
static int queue_len;
static int dropping;             /* access units are dropped until a keyframe */
static int config_pending;
static struct vdec_config config;
static int request_pending = -1; /* output request the payload asked for */
static int screen_wanted = FB_HEIGHT; /* the scan-out buffers' height the payload asked for (MSG_SCREEN) */
static pthread_cond_t wake_decode = PTHREAD_COND_INITIALIZER;
/* The newest decoded picture nobody has shown yet, and the one the screen thread holds (shown last, or being
 * converted). Their decoder buffers are not written while they are named here. */
static struct {
	struct nv12 picture;
	int slot;
	uint64_t pts;
	uint32_t decode_us;
} newest, held, later;
static int newest_valid, held_valid;
/* Frame pacing (MSG_PACING): one more decoded picture waits behind `newest`, and every flip shows the oldest
 * waiting one, so pictures that arrive unevenly are shown one per refresh (a frame more delay, less judder).
 * Off: the newest picture is shown at each flip, older ones are skipped. Decoder slots: held + newest + later
 * + the one being decoded = VDEC_PICTURE_SLOTS. */
static int pacing, later_valid;
/* MSG_PACING mode 2: the output's variable refresh (VRR) is to be on (1) or off (0); -1 nothing to do. The screen
 * thread asks display.c (it owns the output). */
static int vrr_pending = -1;
/* VRR: a picture shown again keeps the TV's refresh above its variable range's floor (about 48 Hz) when the stream
 * sends fewer pictures (a still desktop, a 30 fps game). The repeats divide the stream's own picture interval
 * (30 fps: one repeat, 60 Hz), so they fall between its pictures; a new picture always goes first. */
#define VRR_LONGEST_US 20000u /* the longest wait between two flips: 50 Hz */
static uint64_t vrr_fresh_at, vrr_interval, vrr_step;
static uint32_t vrr_shown_again, vrr_parts;

/* When the next repeat is due (0: none), from the last new picture. */
static uint64_t vrr_due(void)
{
	if (!vrr_fresh_at || !vrr_interval) return 0;
	if (vrr_shown_again + 1 < vrr_parts) return vrr_fresh_at + (uint64_t)(vrr_shown_again + 1) * vrr_step;
	/* Past the next picture's time and none came (a still picture): every VRR_LONGEST_US. */
	return vrr_fresh_at + vrr_interval + vrr_step / 2 + (uint64_t)(vrr_shown_again + 1 - vrr_parts) * VRR_LONGEST_US;
}

/* A new picture went to the screen at `t`. */
static void vrr_fresh(uint64_t t)
{
	if (vrr_fresh_at) {
		const uint64_t d = t - vrr_fresh_at;
		if (d < 250000u) vrr_interval = vrr_interval ? (3 * vrr_interval + d) / 4 : d;
	}
	vrr_fresh_at = t;
	vrr_shown_again = 0;
	vrr_parts = vrr_interval ? (uint32_t)((vrr_interval + VRR_LONGEST_US - 1) / VRR_LONGEST_US) : 1;
	if (vrr_parts == 0) vrr_parts = 1;
	vrr_step = vrr_interval / vrr_parts;
}
static uint32_t skipped; /* pictures replaced before they were shown */
/* For the 10 s log line (under `lock`): pictures replaced before they were shown; decodes longer than a 120 Hz
 * refresh, the longest one and the size of its access unit. */
static uint32_t skipped_total, slow_decodes, worst_decode_us, worst_decode_bytes;
#define SLOW_DECODE_US 8333u

/* About how long the picture just submitted still waits for the screen: half a refresh for its own flip, a whole one
 * for each flip queued ahead of it (display_flip no longer waits for the flip itself). */
static uint32_t queued_wait_us(void)
{
	const display_info_t *d = display_info();
	const uint32_t refresh = d->refresh_id == SCE_VIDEO_OUT_REFRESH_119_88 ? 8342u : 16683u;
	return d->in_flight ? (2u * d->in_flight - 1u) * refresh / 2u : 0u;
}
/* Held by the screen thread while it reads a picture, by the decode thread while it frees the decoder. */
static pthread_mutex_t picture_lock = PTHREAD_MUTEX_INITIALIZER;
/* Split screen (under `lock`): the layout (0 one stream, 1 side by side, 2 one above the other, 3 two by two)
 * and the other panes' streams (index 1..3; pane 0 is the stream above), as the first one's. */
#define PANES 4
static int layout;
static struct vdec_config xconfig[PANES];
static unsigned xconfig_pending; /* bit n: pane n's decoder is to be (re)made */
static int xdropping[PANES];
static struct {
	struct nv12 picture;
	int slot;
	uint64_t pts;
	uint32_t decode_us;
} xnewest[PANES], xheld[PANES];
static int xnewest_valid[PANES], xheld_valid[PANES];
/* The other players' controllers (other signed-in users'), for panes 1..3 in the order they were found. */
static pad_t xpad[PANES] = {{.handle = -1}, {.handle = -1}, {.handle = -1}, {.handle = -1}};

static atomic_int connected, leaving;
/* The pad's last sample said a system screen has the input (control center, another app over this one). */
static atomic_int pad_intercepted;

/* The system's splash screen stays up until the app's own first picture (or a wait the user should see). */
static int splash_up = 1;
static uint64_t splash_t0;
static uint32_t splash_frames; /* flips when the payload connected */

static void splash_done(const char *why)
{
	if (!splash_up) return;
	splash_up = 0;
	log_line("splash off (%s, %.2f s): 0x%08x", why, (double)(now_us() - splash_t0) / 1e6, (unsigned)sceSystemServiceHideSplashScreen());
}
/* UI layer traffic since the last log line (reader thread writes, screen thread reads and clears). */
static atomic_uint ui_rects, ui_kilobytes, ui_worst_us;
static pad_t pad;
static void pad_outputs_off(void);
/* The UI's background as the payload sent it (UI_BACKGROUND); UI_RECT encoding 2 copies from it. */
static uint32_t *ui_background;
static int have_background;
static int decoder_usable, audio_open;

static void put16(uint8_t *at, uint16_t v)
{
	at[0] = (uint8_t)v;
	at[1] = (uint8_t)(v >> 8);
}

static void put32(uint8_t *at, uint32_t v)
{
	put16(at, (uint16_t)v);
	put16(at + 2, (uint16_t)(v >> 16));
}

static uint16_t get16(const uint8_t *at)
{
	return (uint16_t)(at[0] | at[1] << 8);
}

static uint64_t get64(const uint8_t *at)
{
	uint64_t v;
	memcpy(&v, at, 8);
	return v;
}

/* ---- reader thread -------------------------------------------------------------------------------------- */

static void box_add(rect_t *box, int x0, int y0, int x1, int y1)
{
	if (box->x1 <= box->x0 || box->y1 <= box->y0) {
		*box = (rect_t){x0, y0, x1, y1};
		return;
	}
	if (x0 < box->x0) box->x0 = x0;
	if (y0 < box->y0) box->y0 = y0;
	if (x1 > box->x1) box->x1 = x1;
	if (y1 > box->y1) box->y1 = y1;
}

/* UI_RECT: pixels for the UI layer, raw or as runs. */
static void on_ui_rect_write(const uint8_t *p, uint32_t n);

static void on_ui_rect(const uint8_t *p, uint32_t n)
{
	on_ui_rect_write(p, n);
	if (n >= 12) {
		const int x = get16(p), y = get16(p + 2), w = get16(p + 4), h = get16(p + 6);
		if (w > 0 && h > 0 && x + w <= FB_WIDTH && y + h <= FB_HEIGHT)
			gpu_publish_rect(ui.pixels, FB_WIDTH, (uint32_t)x, (uint32_t)y, (uint32_t)w, (uint32_t)h);
	}
}

static void on_ui_rect_write(const uint8_t *p, uint32_t n)
{
	if (n < 12) return;
	const int x = get16(p), y = get16(p + 2), w = get16(p + 4), h = get16(p + 6);
	const int encoding = p[8];
	if (w <= 0 || h <= 0 || x + w > FB_WIDTH || y + h > FB_HEIGHT) return;
	p += 12;
	n -= 12;
	pthread_mutex_lock(&lock);
	if (w == FB_WIDTH && h == FB_HEIGHT) overlay_box = (rect_t){0, 0, 0, 0};
	if (encoding == 0) {
		if (n >= (uint32_t)w * (uint32_t)h * 4u) {
			for (int row = 0; row < h; ++row)
				memcpy(ui.pixels + (size_t)(y + row) * FB_WIDTH + x, p + (size_t)row * (size_t)w * 4, (size_t)w * 4);
			box_add(&overlay_box, x, y, x + w, y + h);
		}
	} else if (encoding == 2) {
		/* Runs against the background: {0x8000 | count} copies the background, {count, r, g, b, a} is a colour. */
		int cx = 0, cy = 0;
		while (n >= 2 && cy < h) {
			uint32_t count = get16(p);
			const int from_bg = (count & 0x8000u) != 0;
			uint32_t pixel = 0;
			count &= 0x7fffu;
			if (from_bg) {
				p += 2;
				n -= 2;
			} else {
				if (n < 6) break;
				memcpy(&pixel, p + 2, 4);
				p += 6;
				n -= 6;
			}
			while (count && cy < h) {
				uint32_t take = (uint32_t)(w - cx);
				if (take > count) take = count;
				uint32_t *out = ui.pixels + (size_t)(y + cy) * FB_WIDTH + x + cx;
				if (from_bg) {
					if (have_background)
						memcpy(out, ui_background + (size_t)(y + cy) * FB_WIDTH + x + cx, take * 4u);
				} else {
					for (uint32_t i = 0; i < take; ++i) out[i] = pixel;
				}
				count -= take;
				cx += (int)take;
				if (cx == w) {
					cx = 0;
					++cy;
				}
			}
		}
		/* The background is opaque: the whole rectangle may show. */
		box_add(&overlay_box, x, y, x + w, y + h);
	} else {
		/* Runs of {count, r, g, b, a} in row order; rows that carry something visible grow the overlay box. */
		int cx = 0, cy = 0;
		while (n >= 6 && cy < h) {
			uint32_t count = get16(p);
			uint32_t pixel;
			memcpy(&pixel, p + 2, 4);
			p += 6;
			n -= 6;
			while (count && cy < h) {
				uint32_t take = (uint32_t)(w - cx);
				if (take > count) take = count;
				uint32_t *out = ui.pixels + (size_t)(y + cy) * FB_WIDTH + x + cx;
				for (uint32_t i = 0; i < take; ++i) out[i] = pixel;
				if (pixel >> 24) box_add(&overlay_box, x + cx, y + cy, x + cx + (int)take, y + cy + 1);
				count -= take;
				cx += (int)take;
				if (cx == w) {
					cx = 0;
					++cy;
				}
			}
		}
	}
	damage_add(&ui.damage, (rect_t){x, y, x + w, y + h}, FB_WIDTH, FB_HEIGHT);
	pthread_cond_signal(&wake);
	pthread_mutex_unlock(&lock);
}

static void drop_queue_locked(void)
{
	for (int i = 0; i < queue_len; ++i) link_release(queue[i].message);
	queue_len = 0;
}

/* Drops the queued units of one pane only. */
static void drop_pane_locked(int pane)
{
	int kept = 0;
	for (int i = 0; i < queue_len; ++i) {
		if (queue[i].pane == pane) link_release(queue[i].message);
		else queue[kept++] = queue[i];
	}
	queue_len = kept;
}

/* Asks the payload for a keyframe of one pane's stream. */
static void need_keyframe(int pane)
{
	const uint8_t p = (uint8_t)pane;
	link_send(MSG_NEED_KEYFRAME, &p, 1);
}

static void *reader_thread(void *unused)
{
	(void)unused;
	for (;;) {
		uint8_t *p;
		uint32_t n;
		const int type = link_read(&p, &n);
		if (type < 0) break;
		switch (type) {
		case MSG_UI_RECT: {
			const uint64_t started = now_us();
			on_ui_rect(p, n);
			const unsigned took = (unsigned)(now_us() - started);
			atomic_fetch_add(&ui_rects, 1);
			atomic_fetch_add(&ui_kilobytes, n / 1024);
			if (took > atomic_load(&ui_worst_us)) atomic_store(&ui_worst_us, took);
			break;
		}
		case MSG_VIEW:
			if (n >= 1 && p[0] <= 2) {
				pthread_mutex_lock(&lock);
				view = p[0];
				view_changed = 1;
				pthread_cond_signal(&wake);
				pthread_mutex_unlock(&lock);
			}
			break;
		case MSG_VIDEO_CONFIG:
			if (n >= 17 && p[16] >= 1 && p[16] < PANES) {
				/* Another pane's stream (split screen). */
				const int pane = p[16];
				pthread_mutex_lock(&lock);
				xconfig[pane] = (struct vdec_config){.codec = p[0], .profile = p[1], .level = p[2], .dpb = p[3],
				                                     .coded_width = get16(p + 4), .coded_height = get16(p + 6),
				                                     .visible_width = get16(p + 8), .visible_height = get16(p + 10),
				                                     .bit_depth = p[14] ? p[14] : 8, .hdr = 0};
				xconfig_pending |= 1u << pane;
				drop_pane_locked(pane);
				xdropping[pane] = 0;
				pthread_cond_signal(&wake_decode);
				pthread_mutex_unlock(&lock);
			} else if (n >= 16) {
				pthread_mutex_lock(&lock);
				config = (struct vdec_config){.codec = p[0], .profile = p[1], .level = p[2], .dpb = p[3],
				                              .coded_width = get16(p + 4), .coded_height = get16(p + 6),
				                              .visible_width = get16(p + 8), .visible_height = get16(p + 10),
				                              .bit_depth = p[14] ? p[14] : 8, .hdr = p[15]};
				config_pending = 1;
				drop_pane_locked(0); /* what is queued belongs to the stream before */
				dropping = 0;
				pthread_cond_signal(&wake_decode);
				pthread_mutex_unlock(&lock);
				/* A stream ended: what is left of its sound (less than one grain) must not wait for the next one. */
				if (p[0] == 0 && audio_open) audio_flush();
				/* Nothing the host set stays on the controller (spec 6.4). */
				if (p[0] == 0) pad_outputs_off();
			}
			break;
		case MSG_VIDEO_AU:
			if (p == NULL && n > 0) {
				/* Every slot was taken, or the unit is larger than a slot: it was dropped. */
				pthread_mutex_lock(&lock);
				drop_queue_locked();
				dropping = 1;
				for (int k = 1; k < PANES; ++k) xdropping[k] = 1;
				pthread_mutex_unlock(&lock);
				need_keyframe(0);
				for (int k = 1; layout && k < PANES; ++k) need_keyframe(k);
			} else if (n > 16) {
				const int keyframe = p[8] & 1;
				const int pane = p[12] < PANES ? p[12] : 0;
				int ask = 0;
				pthread_mutex_lock(&lock);
				int *drop = pane ? &xdropping[pane] : &dropping;
				if (queue_len == QUEUE_MAX) {
					/* The decoder fell behind: this stream starts over at its next keyframe (the others go on). */
					drop_pane_locked(pane);
					*drop = 1;
					ask = 1;
				}
				if (*drop && keyframe) *drop = 0;
				if (!*drop) {
					queue[queue_len++] = (struct unit){p, n, pane};
					p = NULL;
					pthread_cond_signal(&wake_decode);
				}
				pthread_mutex_unlock(&lock);
				if (ask) need_keyframe(pane);
				if (p) link_release(p); /* not queued */
			}
			break;
		case MSG_AUDIO:
			if (audio_open) audio_push_stream((const int16_t *)(const void *)p, n / 4, 2);
			break;
		case MSG_AUDIO_MULTI:
			if (audio_open && n >= 4 && (p[0] == 2 || p[0] == 8))
				audio_push_stream((const int16_t *)(const void *)(p + 4), (n - 4) / (2u * p[0]), p[0]);
			break;
		case MSG_RUMBLE:
			if (n >= 3) {
				const struct ScePadVibration v = {p[1], p[2]};
				const int handle = p[0] >= 1 && p[0] < PANES ? xpad[p[0]].handle : pad.handle;
				if (handle >= 0) scePadSetVibration(handle, &v);
			}
			break;
		case MSG_UI_BACKGROUND:
			if (ui_background && n >= (uint32_t)FB_WIDTH * FB_HEIGHT * 4u) {
				memcpy(ui_background, p, (size_t)FB_WIDTH * FB_HEIGHT * 4u);
				have_background = 1;
			}
			break;
		case MSG_UI_FX:
			/* u8 kind, u8 flags (bit 0 sound, bit 1 pulse) */
			if (n >= 2) ui_fx_play(p[0], pad.handle, p[1] & 1, (p[1] >> 1) & 1, (p[1] >> 2) & 3);
			break;
		case MSG_MIC_ON:
			if (n >= 1) mic_set(p[0] != 0);
			break;
		case MSG_HAPTICS:
			haptics_frame(pad.handle, p, n);
			break;
		case MSG_TRIGGER:
			/* The adaptive triggers' 120-byte parameter, as the payload built it (spec 6.4). */
			if (n >= 120 && pad.handle >= 0) scePadSetTriggerEffect(pad.handle, p);
			break;
		case MSG_DISPLAY:
			if (n >= 1) {
				pthread_mutex_lock(&lock);
				request_pending = p[0] ? SCE_VIDEO_OUT_REQUEST_120HZ : SCE_VIDEO_OUT_REQUEST_DEFAULT;
				pthread_cond_signal(&wake);
				pthread_mutex_unlock(&lock);
			}
			break;
		case MSG_EXIT:
			atomic_store(&leaving, 1);
			break;
		case MSG_LAYOUT:
			if (n >= 1 && p[0] <= 3) {
				pthread_mutex_lock(&lock);
				layout = p[0];
				view_changed = 1;
				/* Panes the layout has no room for (all, back to one stream): their units go. */
				for (int k = 1; k < PANES; ++k) {
					if (k < (layout == 3 ? 4 : layout ? 2 : 1)) continue;
					drop_pane_locked(k);
					xnewest_valid[k] = 0;
				}
				pthread_cond_signal(&wake);
				pthread_mutex_unlock(&lock);
				log_line("layout %d", p[0]);
			}
			break;
		case MSG_HDR_GAIN:
			if (n >= 2) {
				gpu_set_hdr_gain((float)get16(p) / 100.0f);
				pthread_mutex_lock(&lock);
				view_changed = 1;
				pthread_cond_signal(&wake);
				pthread_mutex_unlock(&lock);
				log_line("hdr brightness %d %%", get16(p));
			}
			break;
		case MSG_SCREEN:
			if (n >= 2) {
				pthread_mutex_lock(&lock);
				screen_wanted = get16(p);
				pthread_cond_signal(&wake);
				pthread_mutex_unlock(&lock);
				log_line("screen %d lines asked for", get16(p));
			}
			break;
		case MSG_FSR:
			if (n >= 2) {
				gpu_set_fsr(p[0] != 0, (float)p[1] / 10.0f);
				pthread_mutex_lock(&lock);
				view_changed = 1;
				pthread_cond_signal(&wake);
				pthread_mutex_unlock(&lock);
				log_line("fsr %s, sharpness %.1f stops", p[0] ? "on" : "off", (double)p[1] / 10.0);
			}
			break;
		case MSG_PACING:
			if (n >= 1) {
				pthread_mutex_lock(&lock);
				pacing = p[0] != 0;
				vrr_pending = p[0] == 2;
				pthread_cond_signal(&wake);
				if (!pacing && later_valid) {
					/* Back to the newest: the waiting one replaces the older. */
					newest = later;
					later_valid = 0;
					++skipped;
					++skipped_total;
				}
				pthread_mutex_unlock(&lock);
				/* On: a burst of pictures queues up on the display (two flips behind the one on screen) and every one
				 * is shown at its own refresh. Off: one flip queued, the newest picture otherwise. */
				display_set_max_pending(p[0] ? 2 : 1);
				log_line("frame pacing %s", p[0] == 2 ? "on with VRR" : p[0] ? "on" : "off");
			}
			break;
		case MSG_FIT:
			if (n >= 1) {
				pthread_mutex_lock(&picture_lock);
				convert_set_fit(p[0]);
				pthread_mutex_unlock(&picture_lock);
				pthread_mutex_lock(&lock);
				view_changed = 1;
				pthread_cond_signal(&wake);
				pthread_mutex_unlock(&lock);
				log_line("fit %d", p[0]);
			}
			break;
		case MSG_REPLACE: {
			/* The running payload is older than ours: start ours (it asks the old one to quit), once per run. */
			static int replaced = 0;
			if (!replaced) {
				replaced = 1;
				const int rc = link_start_payload(PAYLOAD_PATH);
				log_line("the running payload is older than ours: sent %s to the loader: %d", PAYLOAD_PATH, rc);
			}
			break;
		}
		default:
			break;
		}
	}
	log_line("the connection to the payload ended");
	mic_set(0);
	atomic_store(&connected, 0);
	pthread_mutex_lock(&lock);
	pthread_cond_signal(&wake);
	pthread_mutex_unlock(&lock);
	return NULL;
}

/* ---- pad thread ----------------------------------------------------------------------------------------- */

/* Rumble off, triggers back to plain. */
static void pad_outputs_off(void)
{
	if (pad.handle < 0) return;
	const struct ScePadVibration none = {0, 0};
	scePadSetVibration(pad.handle, &none);
	uint8_t off[120] = {0};
	off[0] = 3; /* both triggers, mode 0 */
	scePadSetTriggerEffect(pad.handle, off);
}

/* A USB keyboard and mouse: their changes go to the payload as they come (spec 6.6). */
static void *kbm_thread(void *unused)
{
	(void)unused;
	kbm_start(pad.user);
	kbm_events_t ev;
	for (;;) {
		sceKernelUsleep(2000);
		kbm_poll(&ev);
		if (!atomic_load(&connected)) continue;
		static int logged;
		for (int i = 0; i < ev.keys; ++i) {
			const uint8_t m[4] = {ev.key[i], ev.down[i], 0, 0};
			const int rc = link_send(MSG_KEY, m, sizeof m);
			if (logged < 8) {
				++logged;
				log_line("kbm: key 0x%02x %s to the payload: %d", ev.key[i], ev.down[i] ? "down" : "up", rc);
			}
		}
		if (ev.mouse_changed) {
			uint8_t m[12];
			const int32_t clamp = 32767;
			const int32_t dx = ev.dx > clamp ? clamp : ev.dx < -clamp ? -clamp : ev.dx;
			const int32_t dy = ev.dy > clamp ? clamp : ev.dy < -clamp ? -clamp : ev.dy;
			const int32_t wh = ev.wheel > clamp ? clamp : ev.wheel < -clamp ? -clamp : ev.wheel;
			put16(m, (uint16_t)(int16_t)dx);
			put16(m + 2, (uint16_t)(int16_t)dy);
			put16(m + 4, (uint16_t)(int16_t)wh);
			put16(m + 6, 0);
			put32(m + 8, ev.buttons);
			const int rc = link_send(MSG_MOUSE, m, sizeof m);
			if (logged < 8) {
				++logged;
				log_line("kbm: mouse %d,%d wheel %d buttons 0x%x to the payload: %d", dx, dy, wh, (unsigned)ev.buttons, rc);
			}
		}
	}
	return NULL;
}

static void *pad_thread(void *unused)
{
	(void)unused;
	uint8_t sent[72] = {0}, now[72];
	uint64_t sent_at = 0, motion_at = 0;
	static union {
		ScePadData sample;
		uint8_t bytes[sizeof(ScePadData) + 0x100];
	} read;
	for (;;) {
		sceKernelUsleep(1000);
		if (pad.handle < 0) {
			pad_poll(&pad); /* opens the pad, with its own retry pacing */
			continue;
		}
		memset(&read, 0, sizeof read);
		if (scePadReadState(pad.handle, read.bytes) != 0) continue;
		const ScePadData *s = &read.sample;
		const int usable = s->connected && !(s->buttons & SCE_PAD_INTERCEPTED);
		atomic_store(&pad_intercepted, s->connected && (s->buttons & SCE_PAD_INTERCEPTED) != 0);
		memset(now, 0, sizeof now);
		now[1] = (uint8_t)(s->connected != 0);
		put32(now + 4, usable ? s->buttons : s->buttons & SCE_PAD_INTERCEPTED);
		now[8] = usable ? s->lx : 128;
		now[9] = usable ? s->ly : 128;
		now[10] = usable ? s->rx : 128;
		now[11] = usable ? s->ry : 128;
		now[12] = usable ? s->l2 : 0;
		now[13] = usable ? s->r2 : 0;
		const int touches = usable ? (s->touch_count > 2 ? 2 : s->touch_count) : 0;
		now[14] = (uint8_t)touches;
		for (int i = 0; i < touches; ++i) {
			put16(now + 16 + i * 8, s->touch[i].x);
			put16(now + 18 + i * 8, s->touch[i].y);
			now[20 + i * 8] = s->touch[i].id;
		}
		const uint64_t t = now_us();
		/* Buttons, sticks, triggers and touches go out at once; motion alone at 250 Hz while a stream shows. */
		int send = memcmp(now, sent, 32) != 0 || t - sent_at >= 100000u;
		if (!send && view != 0 && t - motion_at >= 4000u) send = 1;
		if (!send || !atomic_load(&connected)) continue;
		memcpy(now + 32, s->angular_velocity, 12);
		memcpy(now + 44, s->acceleration, 12);
		memcpy(now + 56, s->orientation, 16);
		if (link_send(MSG_PAD, now, sizeof now) == 0) {
			memcpy(sent, now, sizeof sent);
			sent_at = motion_at = t;
		}
	}
	return NULL;
}

/* The other players' controllers: the signed-in users other than the one who started the app, in the order they
 * are found (pane 1, 2, 3). Their states go out as PAD with byte 0 = the pane (the first pad's messages carry 0). */
static void *pad2_thread(void *unused)
{
	(void)unused;
	static uint8_t sent[PANES][72];
	uint8_t now[72];
	uint64_t sent_at[PANES] = {0}, looked = 0;
	static union {
		ScePadData sample;
		uint8_t bytes[sizeof(ScePadData) + 0x100];
	} read;
	for (;;) {
		sceKernelUsleep(2000);
		const uint64_t t0 = now_us();
		if (t0 - looked >= 2000000u) {
			looked = t0;
			int32_t users[4] = {-1, -1, -1, -1};
			if (sceUserServiceGetLoginUserIdList(users) == 0) {
				for (int i = 0; i < 4; ++i) {
					if (users[i] == -1 || users[i] == pad.user) continue;
					int known = 0, free_slot = 0;
					for (int k = 1; k < PANES; ++k) {
						if (xpad[k].handle >= 0 && xpad[k].user == users[i]) known = 1;
						if (!free_slot && xpad[k].handle < 0) free_slot = k;
					}
					if (known || !free_slot) continue;
					const int h = scePadOpen(users[i], 0, 0, NULL);
					if (h >= 0) {
						xpad[free_slot].user = users[i];
						xpad[free_slot].handle = h;
						log_line("pad for pane %d: user 0x%x, handle 0x%x", free_slot, (unsigned)users[i], (unsigned)h);
					}
				}
			}
		}
		for (int k = 1; k < PANES; ++k) {
		if (xpad[k].handle < 0) continue;
		memset(&read, 0, sizeof read);
		if (scePadReadState(xpad[k].handle, read.bytes) != 0) continue;
		const ScePadData *s = &read.sample;
		const int usable = s->connected && !(s->buttons & SCE_PAD_INTERCEPTED);
		memset(now, 0, sizeof now);
		now[0] = (uint8_t)k;
		now[1] = (uint8_t)(s->connected != 0);
		put32(now + 4, usable ? s->buttons : s->buttons & SCE_PAD_INTERCEPTED);
		now[8] = usable ? s->lx : 128;
		now[9] = usable ? s->ly : 128;
		now[10] = usable ? s->rx : 128;
		now[11] = usable ? s->ry : 128;
		now[12] = usable ? s->l2 : 0;
		now[13] = usable ? s->r2 : 0;
		const uint64_t t = now_us();
		if ((memcmp(now, sent[k], 32) == 0 && t - sent_at[k] < 100000u) || !atomic_load(&connected)) continue;
		if (link_send(MSG_PAD, now, sizeof now) == 0) {
			memcpy(sent[k], now, sizeof now);
			sent_at[k] = t;
		}
		}
	}
	return NULL;
}

/* ---- decode thread -------------------------------------------------------------------------------------- */

static void *decode_thread(void *unused)
{
	(void)unused;
	struct vdec *decoder = NULL, *xdecoder[PANES] = {NULL};
	for (;;) {
		struct unit unit = {NULL, 0, 0};
		struct vdec_config new_config;
		int apply_config = 0;
		unsigned busy = 0;
		pthread_mutex_lock(&lock);
		while (!queue_len && !config_pending && !xconfig_pending) pthread_cond_wait(&wake_decode, &lock);
		if (xconfig_pending) {
			/* Another pane's decoder (split screen). */
			const int pane = __builtin_ctz(xconfig_pending);
			new_config = xconfig[pane];
			xconfig_pending &= ~(1u << pane);
			xnewest_valid[pane] = xheld_valid[pane] = 0;
			pthread_mutex_unlock(&lock);
			pthread_mutex_lock(&picture_lock);
			if (xdecoder[pane]) vdec_close(xdecoder[pane]);
			xdecoder[pane] = NULL;
			pthread_mutex_unlock(&picture_lock);
			if (new_config.codec != 0) {
				const char *step = "";
				const int rc = decoder_usable ? vdec_open(&xdecoder[pane], &new_config, &step) : -1;
				log_line("decoder of pane %d: codec %u level %u dpb %u, %ux%u: %s 0x%08x", pane, new_config.codec, new_config.level,
				         new_config.dpb, new_config.visible_width, new_config.visible_height, rc == 0 ? "open" : step, (unsigned)rc);
				if (rc != 0) xdecoder[pane] = NULL;
			}
			continue;
		}
		if (config_pending) {
			new_config = config;
			apply_config = 1;
			config_pending = 0;
			/* Pictures of the old decoder are gone with it. */
			newest_valid = held_valid = later_valid = 0;
		} else {
			unit = queue[0];
			memmove(queue, queue + 1, (size_t)(--queue_len) * sizeof queue[0]);
			if (unit.pane) {
				if (xnewest_valid[unit.pane]) busy |= 1u << xnewest[unit.pane].slot;
				if (xheld_valid[unit.pane]) busy |= 1u << xheld[unit.pane].slot;
			} else {
				if (newest_valid) busy |= 1u << newest.slot;
				if (held_valid) busy |= 1u << held.slot;
				if (later_valid) busy |= 1u << later.slot;
			}
		}
		pthread_mutex_unlock(&lock);

		if (apply_config) {
			pthread_mutex_lock(&picture_lock); /* the screen thread is not inside a picture now */
			if (decoder) vdec_close(decoder);
			decoder = NULL;
			pthread_mutex_unlock(&picture_lock);
			if (new_config.codec != 0) {
				const char *step = "";
				const int rc = decoder_usable ? vdec_open(&decoder, &new_config, &step) : -1;
				log_line("decoder: codec %u profile %u level %u dpb %u, %ux%u (visible %ux%u): %s 0x%08x", new_config.codec, new_config.profile,
				         new_config.level, new_config.dpb, new_config.coded_width, new_config.coded_height, new_config.visible_width,
				         new_config.visible_height, rc == 0 ? "open" : step, (unsigned)rc);
				if (rc != 0) {
					decoder = NULL;
					link_log("decoder: open failed at %s: 0x%08x", step, (unsigned)rc);
				}
			}
			continue;
		}

		if (unit.pane) {
			const int pane = unit.pane;
			if (xdecoder[pane]) {
				const uint64_t started = now_us();
				struct nv12 out;
				int slot = 0;
				const int rc = vdec_decode(xdecoder[pane], unit.message + 16, unit.length - 16, get64(unit.message), &out, &slot, busy);
				if (rc > 0) {
					pthread_mutex_lock(&lock);
					if (!(xconfig_pending >> pane & 1)) {
						xnewest[pane].picture = out;
						xnewest[pane].slot = slot;
						xnewest[pane].pts = get64(unit.message);
						xnewest[pane].decode_us = (uint32_t)(now_us() - started);
						xnewest_valid[pane] = 1;
						pthread_cond_signal(&wake);
					}
					pthread_mutex_unlock(&lock);
				} else if (rc < 0) {
					log_line("decoder of pane %d: error 0x%08x; asking for a keyframe", pane, (unsigned)rc);
					vdec_reset(xdecoder[pane]);
					pthread_mutex_lock(&lock);
					drop_pane_locked(pane);
					xdropping[pane] = 1;
					pthread_mutex_unlock(&lock);
					need_keyframe(pane);
				}
			}
		} else if (decoder) {
			const uint64_t started = now_us();
			struct nv12 out;
			int slot = 0;
			const int rc = vdec_decode(decoder, unit.message + 16, unit.length - 16, get64(unit.message), &out, &slot, busy);
			if (rc > 0) {
				pthread_mutex_lock(&lock);
				if (!config_pending) {
					const uint64_t pts = get64(unit.message);
					const uint32_t took = (uint32_t)(now_us() - started);
					if (took > SLOW_DECODE_US) {
						++slow_decodes;
						if (took > worst_decode_us) {
							worst_decode_us = took;
							worst_decode_bytes = unit.length > 16 ? unit.length - 16 : 0;
						}
					}
					if (pacing && newest_valid) {
						/* Paced: the picture waits its turn; with one already waiting, the older waiting one goes. */
						if (later_valid) {
							++skipped;
							++skipped_total;
							newest = later;
						}
						later.picture = out;
						later.slot = slot;
						later.pts = pts;
						later.decode_us = took;
						later_valid = 1;
					} else {
						if (newest_valid) {
							++skipped;
							++skipped_total;
						}
						newest.picture = out;
						newest.slot = slot;
						newest.pts = pts;
						newest.decode_us = took;
						newest_valid = 1;
					}
					pthread_cond_signal(&wake);
				}
				pthread_mutex_unlock(&lock);
			} else if (rc < 0) {
				log_line("decoder: error 0x%08x (0x%08x); asking for a keyframe", (unsigned)rc, (unsigned)vdec_last_error(decoder));
				vdec_reset(decoder);
				pthread_mutex_lock(&lock);
				drop_pane_locked(0);
				dropping = 1;
				pthread_mutex_unlock(&lock);
				need_keyframe(0);
			}
		}
		link_release(unit.message);
	}
	return NULL;
}

/* ---- screen thread -------------------------------------------------------------------------------------- */

static int ui_blit_on_gpu(uint8_t *tiled, uint32_t width, uint32_t height, const uint32_t *layer, int x0, int y0, int x1, int y1)
{
	return gpu_blit_ui(tiled, width, height, layer, x0, y0, x1, y1);
}

/* The scan-out buffers the payload asked for (1440 and 2160: 3840x2160, the only larger size VideoOut takes), when
 * the GPU can draw them (else FB_WIDTH x FB_HEIGHT). A size refused once is not asked for again. 1 when the size
 * changed. */
static int follow_screen(void)
{
	static int refused;
	pthread_mutex_lock(&lock);
	int lines = screen_wanted >= 1440 ? 2160 : FB_HEIGHT;
	pthread_mutex_unlock(&lock);
	if (!gpu_scaled() || lines == refused || (uint32_t)lines > display_info()->max_height) lines = FB_HEIGHT;
	if ((uint32_t)lines == display_info()->height || display_info()->handle < 0) return 0;
	const int got = display_set_size(lines == 2160 ? 3840u : FB_WIDTH, (uint32_t)lines);
	if (got != lines) refused = lines;
	log_line("screen %d lines: now %d", lines, got);
	link_log("display: screen %ux%u", display_info()->width, display_info()->height);
	return 1;
}

static uint32_t *allocate_layer(void)
{
	const size_t bytes = (size_t)FB_WIDTH * FB_HEIGHT * sizeof(uint32_t);
	void *memory = malloc(bytes);
	if (memory) memset(memory, 0, bytes);
	if (memory == NULL) {
		memory = mmap(NULL, (bytes + 0x3fff) & ~(size_t)0x3fff, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
		if (memory == MAP_FAILED) memory = NULL;
	}
	return memory;
}

__attribute__((noreturn)) static void leave(void)
{
	log_line("leaving");
	link_send(MSG_BYE, NULL, 0);
	link_close();
	if (audio_open) audio_stop();
	display_close();
	pad_stop(&pad);
	log_write_now();
	sceSystemServiceLoadExec("exit", NULL);
	for (;;) sceKernelUsleep(100000);
}

/* `color` at coverage `a` (0..1) over the pixel. */
static inline void blend_px(uint32_t *px, uint32_t color, float a)
{
	if (a <= 0.0f) return;
	if (a > 1.0f) a = 1.0f;
	const uint32_t d = *px;
	uint32_t out = 0xff000000u;
	for (int sh = 0; sh < 24; sh += 8) {
		const float c = (float)((color >> sh) & 0xff), b = (float)((d >> sh) & 0xff);
		out |= (uint32_t)(b + (c - b) * a + 0.5f) << sh;
	}
	*px = out;
}

/* A ring of radius `r` and width `w` (w <= 0: a filled disc of radius r), anti-aliased, at opacity `alpha`. */
static void draw_ring(canvas_t *c, float cx, float cy, float r, float w, uint32_t color, float alpha)
{
	const float reach = r + (w > 0.0f ? w / 2.0f : 0.0f) + 1.0f;
	int x0 = (int)(cx - reach), x1 = (int)(cx + reach) + 1, y0 = (int)(cy - reach), y1 = (int)(cy + reach) + 1;
	if (x0 < 0) x0 = 0;
	if (y0 < 0) y0 = 0;
	if (x1 > c->width) x1 = c->width;
	if (y1 > c->height) y1 = c->height;
	for (int y = y0; y < y1; ++y) {
		for (int x = x0; x < x1; ++x) {
			const float dx = (float)x + 0.5f - cx, dy = (float)y + 0.5f - cy;
			const float d = sqrtf(dx * dx + dy * dy);
			const float cover = w > 0.0f ? w / 2.0f + 0.5f - fabsf(d - r) : r + 0.5f - d;
			if (cover > 0.0f) blend_px(&c->pixels[y * c->width + x], color, (cover > 1.0f ? 1.0f : cover) * alpha);
		}
	}
}

/* The Pulsar mark sending out waves (as the app's own splash): rings born at the centre dot, fading outwards. */
static void draw_mark_waves(canvas_t *c, float cx, float cy, float size, uint64_t t_ms)
{
	const uint32_t mark = RGB(138, 163, 255);
	const float k = size / 52.0f, inner = 4.0f * k, outer = 26.0f * k;
	const uint64_t period = 2100;
	for (uint64_t i = 0; i < 3; ++i) {
		const float p = (float)((t_ms + i * period / 3) % period) / (float)period;
		const float born = p / 0.12f > 1.0f ? 1.0f : p / 0.12f;
		const float a = born * (1.0f - p) * (1.0f - p);
		const float w = 2.4f * k * (1.0f - 0.45f * p);
		draw_ring(c, cx, cy, inner + (outer - inner) * p, w < 1.5f ? 1.5f : w, mark, a);
	}
	draw_ring(c, cx, cy, 3.5f * k, 0.0f, mark, 1.0f);
}

/* Text of the built-in font centred on `cx`. */
static void text_centred(canvas_t *c, int cx, int y, int scale, uint32_t color, const char *text)
{
	gfx_text(c, cx - (int)strlen(text) * 8 * scale / 2, y, scale, color, text);
}

/* The screen while there is no payload to talk to: the mark sending out waves, what is happening under it. */
static void draw_waiting(const char *line, const char *detail)
{
	static uint64_t first_us;
	if (!first_us) first_us = now_us();
	const uint64_t t_ms = (now_us() - first_us) / 1000u;
	pthread_mutex_lock(&lock);
	gfx_fill(&ui, 0, 0, FB_WIDTH, FB_HEIGHT, COLOR_BACK);
	draw_mark_waves(&ui, FB_WIDTH / 2.0f, FB_HEIGHT / 2.0f, 220.0f, t_ms);
	/* Words only when something is wrong (the payload does not start): otherwise the logo is the whole screen. */
	if (detail) {
		text_centred(&ui, FB_WIDTH / 2, FB_HEIGHT / 2 + 190, 2, COLOR_DIM, line);
		text_centred(&ui, FB_WIDTH / 2, FB_HEIGHT / 2 + 240, 2, COLOR_WARN, detail);
		text_centred(&ui, FB_WIDTH / 2, FB_HEIGHT - 120, 2, COLOR_DIM, "Circle: close");
	}
	display_blit(&ui, 1);
	pthread_mutex_unlock(&lock);
	display_flip();
}

/* The build id in the host.elf this title ships: "PULSAR-BUILD-ID:" and 16 hex digits somewhere in the file
 * (ps5/host/build.rs). 0 when there is none. Read once. */
static uint64_t bundled_build_id(void)
{
	static const char mark[] = "PULSAR-BUILD-ID:";
	enum { MARK = sizeof mark - 1, TAIL = MARK + 16, CHUNK = 65536 };
	static uint8_t buf[CHUNK + TAIL];
	const int file = open(PAYLOAD_PATH, O_RDONLY);
	if (file < 0) return 0;
	uint64_t id = 0;
	size_t keep = 0;
	for (int found = 0; !found;) {
		const ssize_t n = read(file, buf + keep, CHUNK);
		if (n <= 0) break;
		const size_t len = keep + (size_t)n;
		for (size_t i = 0; i + TAIL <= len; ++i) {
			if (buf[i] != 'P' || memcmp(buf + i, mark, MARK) != 0) continue;
			uint64_t v = 0;
			int ok = 1;
			for (int d = 0; d < 16 && ok; ++d) {
				const uint8_t c = buf[i + MARK + d];
				const int x = c >= '0' && c <= '9' ? c - '0' : c >= 'a' && c <= 'f' ? c - 'a' + 10 : -1;
				if (x < 0) ok = 0;
				v = v << 4 | (uint64_t)(x < 0 ? 0 : x);
			}
			if (ok) {
				id = v;
				found = 1;
				break;
			}
		}
		keep = len < TAIL ? len : TAIL - 1;
		memmove(buf, buf + len - keep, keep);
	}
	close(file);
	return id;
}

static void send_hello(void)
{
	const display_info_t *info = display_info();
	static uint64_t bundled = 0;
	static int bundled_read = 0;
	if (!bundled_read) {
		bundled = bundled_build_id();
		bundled_read = 1;
		log_line("the payload this title ships is build %llu", (unsigned long long)bundled);
	}
	int language = -1;
	if (sceSystemServiceParamGetInt(1, &language) != 0) language = -1;
	uint8_t hello[28];
	put32(hello, LINK_VERSION);
	put16(hello + 4, FB_WIDTH);
	put16(hello + 6, FB_HEIGHT);
	put32(hello + 8, (uint32_t)info->refresh_id);
	const int can_120 = info->handle >= 0 && sceVideoOutIsOutputSupported(info->handle, SCE_VIDEO_OUT_REQUEST_120HZ, NULL, NULL, NULL) > 0;
	put32(hello + 12, (uint32_t)((decoder_usable ? 1 : 0) | (audio_open ? 2 : 0) | (can_120 ? 4 : 0) | (ui_background ? 8 : 0) |
	                             (audio_open && audio_can_8ch() ? 16 : 0)));
	put32(hello + 16, (uint32_t)bundled);
	put32(hello + 20, (uint32_t)(bundled >> 32));
	put32(hello + 24, (uint32_t)language);
	link_send(MSG_HELLO, hello, sizeof hello);
}

/* Blocks until the payload answers on loopback; starts it when it does not. Leaves on Circle. */
static void connect_to_payload(void)
{
	static uint64_t connected_at;
	int tries = 0, started = 0, start_rc = 0;
	char detail[160] = "";
	if (connected_at && now_us() - connected_at < 2000000u) {
		/* The last connection did not live two seconds: wait before the next one. */
		draw_waiting("Reconnecting to the Pulsar service ...", NULL);
		sceKernelUsleep(500000);
	}
	for (;;) {
		const int rc = link_connect();
		if (rc == 0) break;
		++tries;
		/* The service takes long: its waiting screen shows. */
		if (now_us() - splash_t0 > 3000000u) splash_done("waiting for the service");
		if (tries == 2 || (tries > 2 && tries % 20 == 0)) {
			/* Not there: hand the payload that ships with the title to the ELF loader. */
			start_rc = link_start_payload(PAYLOAD_PATH);
			started = 1;
			log_line("payload not answering (%d); sent %s to the loader: %d", rc, PAYLOAD_PATH, start_rc);
		}
		if (started && start_rc != 0)
			snprintf(detail, sizeof detail, "Could not start it: error %d. Is the ELF loader (port 9021) running?", -start_rc);
		else if (tries > 20)
			snprintf(detail, sizeof detail, "No answer on port %d (error %d).", LINK_PORT, -rc);
		draw_waiting("Starting the Pulsar service ...", detail[0] ? detail : NULL);
		for (int i = 0; i < 25; ++i) {
			sceKernelUsleep(10000);
			if (i % 4 == 3) draw_waiting("Starting the Pulsar service ...", detail[0] ? detail : NULL);
			if (pad.handle >= 0) {
				static union {
					ScePadData sample;
					uint8_t bytes[sizeof(ScePadData) + 0x100];
				} read;
				if (scePadReadState(pad.handle, read.bytes) == 0 && read.sample.connected && !(read.sample.buttons & SCE_PAD_INTERCEPTED) &&
				    (read.sample.buttons & SCE_PAD_CIRCLE))
					leave();
			}
		}
	}
	pthread_mutex_lock(&lock);
	view = 0;
	view_changed = 1;
	drop_queue_locked();
	dropping = 0;
	config = (struct vdec_config){0}; /* codec 0: the decode thread closes the decoder of the session before */
	config_pending = 1;
	pthread_cond_signal(&wake_decode);
	pthread_mutex_unlock(&lock);
	connected_at = now_us();
	atomic_store(&connected, 1);
	send_hello();
	link_log("display: output %ux%u, refresh id %llu", display_info()->full_width, display_info()->full_height,
	         (unsigned long long)display_info()->refresh_id);
	link_log("display: screen %ux%u", display_info()->width, display_info()->height);
	pthread_t thread;
	if (pthread_create(&thread, NULL, reader_thread, NULL) == 0) pthread_detach(thread);
	log_line("connected to the payload after %d tries", tries + 1);
}

int main(int argc, char **argv)
{
	(void)argc;
	(void)argv;
	log_init();
	splash_t0 = now_us();
	log_line("Pulsar terminal, build %s", PULSAR_BUILD_ID);
	/* The decoder's modules are loaded while the process is still as the system started it. */
	const int vdec_rc = vdec_global_init();
	decoder_usable = vdec_rc == 0;
	log_line("decoder modules: 0x%08x", (unsigned)vdec_rc);
	/* Split screen measurement, when asked for (see vdec_probe.h). */
	if (decoder_usable) vdec_probe_run();

	const int link_rc = link_init();
	log_line("receive buffers: 0x%08x", (unsigned)link_rc);
	ui.width = FB_WIDTH;
	ui.height = FB_HEIGHT;
	/* The GPU converts the video (and blends this layer) when its self-test passes: the layer then lives in
	 * memory it reads. */
	ui.pixels = gpu_start() ? gpu_memory((size_t)FB_WIDTH * FB_HEIGHT * 4u) : NULL;
	if (ui.pixels) memset(ui.pixels, 0, (size_t)FB_WIDTH * FB_HEIGHT * 4u);
	else {
		gpu_stop(); /* (a layer the GPU cannot read) */
		ui.pixels = allocate_layer();
	}
	if (gpu_on()) display_gpu_blit = ui_blit_on_gpu;
	ui_background = allocate_layer(); /* without it, encoding 2 is never asked for (HELLO caps bit 3) */
	if (ui.pixels == NULL || link_rc != 0) {
		log_line("no memory for the UI layer or the receive buffers");
		log_write_now();
		sceSystemServiceHideSplashScreen();
		sceSystemServiceLoadExec("exit", NULL);
		for (;;) sceKernelUsleep(100000);
	}
	pad_start(&pad);
	const int display_rc = display_open();
	log_line("display: 0x%08x", (unsigned)display_rc);
	const int audio_rc = audio_start();
	audio_open = audio_rc == 0;
	log_line("audio: 0x%08x", (unsigned)audio_rc);
	log_write_now();

	pthread_t thread;
	if (pthread_create(&thread, NULL, pad_thread, NULL) == 0) pthread_detach(thread);
	if (pthread_create(&thread, NULL, kbm_thread, NULL) == 0) pthread_detach(thread);
	if (pthread_create(&thread, NULL, pad2_thread, NULL) == 0) pthread_detach(thread);
	haptics_init(pad.user);
	mic_init(pad.user);
	if (pthread_create(&thread, NULL, decode_thread, NULL) == 0) pthread_detach(thread);

	draw_waiting("Starting the Pulsar service ...", NULL);
	log_line("first frame (the system splash stays until the app's first picture)");

	uint64_t next_log_us = 0, next_alive_us = 0;
	/* Since the last log line: pictures shown, time in the colour conversion, time waiting for the flip. */
	uint32_t shown_count = 0, queued_max = 0;
	uint64_t convert_total_us = 0, flip_total_us = 0;

	for (;;) {
		if (atomic_load(&leaving)) leave();
		if (!atomic_load(&connected)) {
			if (audio_open) audio_flush();
			connect_to_payload();
		}

		/* Wait for something to show. */
		int now_view, changed, request, fresh = 0, redraw = 0, late = 0;
		pthread_mutex_lock(&lock);
		if (!view_changed && request_pending < 0 && vrr_pending < 0 && !(view == 0 && ui.damage.count) &&
		    !(view != 0 && (newest_valid || xnewest_valid[1] || xnewest_valid[2] || xnewest_valid[3])) &&
		    !(view == 1 && ui.damage.count && held_valid)) {
			uint64_t wait_ns = 20000000;
			const uint64_t due = view != 0 && display_info()->vrr ? vrr_due() : 0, t_wait = now_us();
			if (due) wait_ns = due <= t_wait ? 0 : (due - t_wait) * 1000u < wait_ns ? (due - t_wait) * 1000u : wait_ns;
			struct timespec until;
			clock_gettime(CLOCK_REALTIME, &until);
			until.tv_nsec += (long)wait_ns;
			if (until.tv_nsec >= 1000000000) {
				until.tv_nsec -= 1000000000;
				++until.tv_sec;
			}
			pthread_cond_timedwait(&wake, &lock, &until);
		}
		now_view = view;
		const int now_layout = layout;
		int xfresh[PANES] = {0};
		changed = view_changed;
		view_changed = 0;
		request = request_pending;
		request_pending = -1;
		const int vrr_wanted = vrr_pending;
		vrr_pending = -1;
		if (now_view != 0) {
			if (newest_valid) {
				/* Newest first: what was decoded and never taken is counted, not shown. */
				held = newest;
				held_valid = 1;
				newest_valid = 0;
				if (later_valid) {
					/* Paced: the next one is shown at the next refresh. */
					newest = later;
					newest_valid = 1;
					later_valid = 0;
				}
				fresh = 1;
				late = skipped != 0;
				skipped = 0;
			} else if (held_valid && (changed || (now_view == 1 && ui.damage.count))) {
				redraw = 1; /* the overlay changed: the picture on screen is drawn again under it */
			}
			for (int k = 1; now_layout && k < PANES; ++k) {
				if (xnewest_valid[k]) {
					xheld[k] = xnewest[k];
					xheld_valid[k] = 1;
					xnewest_valid[k] = 0;
					xfresh[k] = 1;
				} else if (xheld_valid[k] && !fresh && (changed || (now_view == 1 && ui.damage.count))) {
					redraw = 1;
				}
			}
		}
		const int waiting = queue_len;
		pthread_mutex_unlock(&lock);

		if (request >= 0 && request != display_info()->request) {
			const int got = display_set_request(request);
			display_update_status();
			log_line("output request %d: now %d, refresh id %llu", request, got, (unsigned long long)display_info()->refresh_id);
			link_log("display: asked for request %d, now %d, refresh id %llu", request, got, (unsigned long long)display_info()->refresh_id);
			link_log("display: output %ux%u, refresh id %llu", display_info()->full_width, display_info()->full_height,
			         (unsigned long long)display_info()->refresh_id);
			changed = 1;
		}

		if (vrr_wanted >= 0) {
			const int was = display_info()->vrr;
			const int got = display_set_vrr(vrr_wanted);
			if (vrr_wanted || was)
				link_log("display: VRR %s: now %s (0x%08x, refresh id %llu)", vrr_wanted ? "asked" : "off", got ? "variable" : "fixed",
				         (unsigned)display_info()->vrr_rc, (unsigned long long)display_info()->refresh_id);
		}
		/* VRR: the picture on screen again when the stream has sent nothing new for a repeat's time. */

		if (now_view != 0 && display_info()->vrr && !fresh && !redraw && !xfresh[1] && !xfresh[2] && !xfresh[3] &&
		    (held_valid || (now_layout && (xheld_valid[1] || xheld_valid[2] || xheld_valid[3])))) {
			const uint64_t due = vrr_due();
			if (due && now_us() >= due) {
				redraw = 1;
				++vrr_shown_again;
			}
		}

		/* The buffers' size: as asked for, or FB_WIDTH x FB_HEIGHT once the GPU cannot draw a larger one. */
		if (follow_screen()) {
			changed = 1;
			redraw = held_valid;
		}
		/* Without the GPU only FB_WIDTH x FB_HEIGHT is drawn (by the CPU). */
		const uint32_t sw = display_info()->width, sh = display_info()->height;
		const int cpu_screen = sw == FB_WIDTH && sh == FB_HEIGHT;

		/* HDR10 scanout only while an HDR10 picture is what shows; the UI alone is SDR. */
		{
			pthread_mutex_lock(&lock);
			const int hdr_stream = now_view != 0 && !now_layout && held_valid && held.picture.luma16 && config.hdr;
			pthread_mutex_unlock(&lock);
			if (hdr_stream != display_info()->hdr) {
				const int got = display_set_hdr(hdr_stream);
				link_log("display: HDR10 %s: now %d", hdr_stream ? "asked" : "off", got);
				changed = 1;
				redraw = held_valid;
			}
		}

		if (now_view == 0) {
			if (changed) display_invalidate();
			pthread_mutex_lock(&lock);
			const int dirty = changed || ui.damage.count;
			if (dirty) display_blit(&ui, changed);
			pthread_mutex_unlock(&lock);
			if (dirty) display_flip();
		} else if (now_layout && (fresh || xfresh[1] || xfresh[2] || xfresh[3] || redraw)) {
			/* Split screen: both panes into the whole buffer each time (the other buffer holds older ones). */
			const uint64_t started = now_us();
			uint8_t *target = display_back();
			pthread_mutex_lock(&picture_lock);
			pthread_mutex_lock(&lock);
			const struct nv12 *pics[PANES] = {held_valid ? &held.picture : NULL};
			for (int k = 1; k < PANES; ++k) pics[k] = xheld_valid[k] ? &xheld[k].picture : NULL;
			const rect_t box = overlay_box;
			if (now_view == 1) ui.damage.count = 0;
			pthread_mutex_unlock(&lock);
			const int any = pics[0] || pics[1] || pics[2] || pics[3];
			if (target && any) {
				if (gpu_convert_split(target, sw, sh, pics, now_layout, now_view == 1 ? ui.pixels : NULL, FB_WIDTH,
				                      (uint32_t)box.x0, (uint32_t)box.y0, (uint32_t)(box.x1 - box.x0), (uint32_t)(box.y1 - box.y0)) != 0 &&
				    cpu_screen) {
					for (int k = 0; k < PANES; ++k)
						if (pics[k] && !pics[k]->luma) pics[k] = NULL; /* (10-bit without an 8-bit copy) */
					if (now_view == 1)
						tiled_split_from_nv12(target, sw, sh, pics, now_layout, (const uint8_t *)ui.pixels, (size_t)FB_WIDTH * 4,
						                      (uint32_t)box.x0, (uint32_t)box.y0, (uint32_t)(box.x1 - box.x0), (uint32_t)(box.y1 - box.y0));
					else
						tiled_split_from_nv12(target, sw, sh, pics, now_layout, NULL, 0, 0, 0, 0, 0);
					tiled_flush();
				}
			}
			pthread_mutex_unlock(&picture_lock);
			if (target && any) {
				const uint64_t converted = now_us();
				display_flip();
				++shown_count;
				if (display_info()->in_flight > queued_max) queued_max = display_info()->in_flight;
				convert_total_us += converted - started;
				flip_total_us += now_us() - converted;
				if (fresh || xfresh[1] || xfresh[2] || xfresh[3]) vrr_fresh(converted);
				for (int k = 0; k < PANES; ++k) {
					if (!(k ? xfresh[k] : fresh)) continue;
					uint8_t shown[25];
					const uint64_t pts = k ? xheld[k].pts : held.pts;
					memcpy(shown, &pts, 8);
					put32(shown + 8, k ? xheld[k].decode_us : held.decode_us);
					put32(shown + 12, (uint32_t)(now_us() - started) + queued_wait_us());
					put32(shown + 16, (uint32_t)waiting);
					put32(shown + 20, 0);
					shown[24] = (uint8_t)k;
					link_send(MSG_FRAME_SHOWN, shown, sizeof shown);
				}
			}
		} else if (fresh || redraw) {
			const uint64_t started = now_us();
			uint8_t *target = display_back();
			int drawn = 0;
			pthread_mutex_lock(&picture_lock);
			pthread_mutex_lock(&lock);
			const int still = held_valid; /* the decoder may have been closed since */
			const rect_t box = overlay_box;
			if (now_view == 1) ui.damage.count = 0;
			pthread_mutex_unlock(&lock);
			if (target && still && display_info()->hdr && held.picture.luma16) {
				if (gpu_convert_hdr(target, sw, sh, &held.picture, now_view == 1 ? ui.pixels : NULL, FB_WIDTH,
				                    (uint32_t)box.x0, (uint32_t)box.y0, (uint32_t)(box.x1 - box.x0), (uint32_t)(box.y1 - box.y0)) != 0 &&
				    cpu_screen) {
					if (now_view == 1)
						tiled_hdr_from_p010(target, sw, sh, &held.picture, (const uint8_t *)ui.pixels, (size_t)FB_WIDTH * 4,
						                    (uint32_t)box.x0, (uint32_t)box.y0, (uint32_t)(box.x1 - box.x0), (uint32_t)(box.y1 - box.y0));
					else
						tiled_hdr_from_p010(target, sw, sh, &held.picture, NULL, 0, 0, 0, 0, 0);
					tiled_flush();
				}
				drawn = 1;
			} else if (target && still && !held.picture.luma && gpu_convert(target, sw, sh, &held.picture,
			                                                                now_view == 1 ? ui.pixels : NULL, FB_WIDTH, (uint32_t)box.x0,
			                                                                (uint32_t)box.y0, (uint32_t)(box.x1 - box.x0),
			                                                                (uint32_t)(box.y1 - box.y0)) == 0) {
				drawn = 1; /* a 10-bit picture without its 8-bit copy: only the GPU reads it */
			} else if (target && still && held.picture.luma) {
				/* The GPU when it can (the same picture, a tenth of the time), else the CPU. */
				if (gpu_convert(target, sw, sh, &held.picture, now_view == 1 ? ui.pixels : NULL, FB_WIDTH,
				                (uint32_t)box.x0, (uint32_t)box.y0, (uint32_t)(box.x1 - box.x0), (uint32_t)(box.y1 - box.y0)) != 0 &&
				    cpu_screen) {
					if (now_view == 1) {
						/* The UI layer may change under the blend: a torn overlay for one frame, redrawn by the damage that follows. */
						tiled_from_nv12(target, sw, sh, &held.picture, (const uint8_t *)ui.pixels, (size_t)FB_WIDTH * 4,
						                (uint32_t)box.x0, (uint32_t)box.y0, (uint32_t)(box.x1 - box.x0), (uint32_t)(box.y1 - box.y0));
					} else {
						tiled_from_nv12(target, sw, sh, &held.picture, NULL, 0, 0, 0, 0, 0);
					}
					tiled_flush();
				}
				drawn = 1;
			}
			pthread_mutex_unlock(&picture_lock);
			if (drawn) {
				const uint64_t converted = now_us();
				display_flip();
				++shown_count;
				if (display_info()->in_flight > queued_max) queued_max = display_info()->in_flight;
				convert_total_us += converted - started;
				flip_total_us += now_us() - converted;
				if (fresh) vrr_fresh(converted);
				if (fresh) {
					uint8_t shown[24];
					memcpy(shown, &held.pts, 8);
					put32(shown + 8, held.decode_us);
					put32(shown + 12, (uint32_t)(now_us() - started) + queued_wait_us());
					put32(shown + 16, (uint32_t)waiting);
					put32(shown + 20, late ? 1u : 0u);
					link_send(MSG_FRAME_SHOWN, shown, sizeof shown);
				}
			}
		}

		/* The app's first pictures are on screen: the splash goes (a hung service: after 3 s, see connect). */
		if (splash_up) {
			if (!atomic_load(&connected)) {
				splash_frames = display_info()->frames;
			} else if (display_info()->frames >= splash_frames + 2) {
				splash_done("first picture");
			} else if (now_us() - splash_t0 > 6000000u) {
				splash_done("no picture yet");
			}
		}
		const uint64_t t = now_us();
		/* The payload hands a remote client's keys to the menus while this says the app is in front. */
		if (t >= next_alive_us && atomic_load(&connected)) {
			next_alive_us = t + 250000u;
			const uint8_t alive[1] = {(uint8_t)atomic_load(&pad_intercepted)};
			link_send(MSG_ALIVE, alive, sizeof alive);
		}
		if (t >= next_log_us) {
			next_log_us = t + 10000000u;
			const display_info_t *info = display_info();
			log_quiet("view %d, flips %llu, flip timeouts %u, last UI copy %u us, UI rects %u (%u kB, slowest unpack %u us), audio underruns %u overruns %u",
			          now_view, (unsigned long long)info->flips_completed, info->flip_timeouts, info->blit_us, atomic_exchange(&ui_rects, 0),
			          atomic_exchange(&ui_kilobytes, 0), atomic_exchange(&ui_worst_us, 0), audio_open ? audio_underruns() : 0,
			          audio_open ? audio_overruns() : 0);
			pthread_mutex_lock(&lock);
			const uint32_t lost = skipped_total, slow = slow_decodes, worst = worst_decode_us, worst_bytes = worst_decode_bytes;
			skipped_total = slow_decodes = worst_decode_us = worst_decode_bytes = 0;
			pthread_mutex_unlock(&lock);
			if (shown_count) {
				log_quiet("video: %u pictures shown, %u replaced unseen, colour conversion %u us avg, flip wait %u us avg, "
				          "%u buffers, %u queued at most; %u decodes over 8.3 ms (longest %u us, %u bytes)",
				          shown_count, lost, (unsigned)(convert_total_us / shown_count), (unsigned)(flip_total_us / shown_count),
				          info->buffers, queued_max, slow, worst, worst_bytes);
				link_log("video: %u pictures shown, %u replaced unseen, colour conversion %u us avg, flip wait %u us avg, "
				         "%u buffers, %u queued at most; %u decodes over 8.3 ms (longest %u us, %u bytes)",
				         shown_count, lost, (unsigned)(convert_total_us / shown_count), (unsigned)(flip_total_us / shown_count),
				         info->buffers, queued_max, slow, worst, worst_bytes);
			}
			shown_count = 0;
			queued_max = 0;
			convert_total_us = flip_total_us = 0;
		}
		log_service();
	}
}
