/*
 * pulsar_client.h — C API of the Pulsar client engine (crates/pulsar-client-engine).
 *
 * Written by hand from src/ffi.rs: keep the two in step (struct layouts, constants, names).
 * License: GPL-3.0-or-later.
 *
 * Link the static library `pulsar_client_engine` (crate-type "staticlib") plus what Rust's
 * std needs on the target.
 *
 * Model
 *   One handle = one tokio runtime (two worker threads) + at most one session with a host.
 *   pulsar_client_connect() blocks until the stream is requested (or the connect failed).
 *   From then on the engine receives, repairs (reorder / NACK / FEC / reference-frame
 *   invalidation), adapts the bitrate and queues complete video access units and audio
 *   packets; the app pulls them with pulsar_client_poll_video() / pulsar_client_poll_audio()
 *   and pushes input with the pulsar_client_send_*() calls (which only queue, never block).
 *
 * Threads
 *   A handle may be used from several threads at once — typically a decoder thread in
 *   poll_video, an audio thread in poll_audio, an input thread in send_* — except that
 *   connect, disconnect and destroy must not run concurrently with each other.
 *   No call panics or unwinds into C: an internal fault returns PULSAR_ERR_INTERNAL.
 *
 * Video
 *   H.264 / H.265 access units in Annex-B (a 4-byte start code before every NAL), one per
 *   poll, in decode order. The first access unit of a session is a keyframe, and EVERY
 *   keyframe has its parameter sets in front (H.264: SPS, PPS; H.265: VPS, SPS, PPS) — parse
 *   the SPS there to open the decoder, and again whenever `discontinuity` is set.
 *   After a loss the engine delivers nothing until a keyframe (discontinuity = 1,
 *   keyframe = 1) or, with rfi on, the host's recovery frame (discontinuity = 1,
 *   recovery_point = 1: a P-frame predicted only from frames delivered before the loss).
 *   If the decoder itself fails or has to skip a frame: pulsar_client_request_keyframe().
 *
 * Audio
 *   payload_type 97: one Opus packet (48 kHz stereo, normally 10 ms).
 *   payload_type 98: uncompressed L16 — big-endian signed 16-bit samples, left then right,
 *   48 kHz, normally 5 ms per packet (240 samples per channel, 960 bytes). Ask for it with
 *   audio_quality = PULSAR_AUDIO_RAW; a host that does not advertise "audio_raw" sends Opus
 *   instead — check payload_type on every packet.
 *   Packets come in play order. `lost_before` = packets lost for good right before this one:
 *   Opus → run the decoder's loss concealment that many times; L16 → insert that many
 *   packets of silence, each as long as this packet. `restart` = a new audio stream begins
 *   (reset the decoder / drop what is queued).
 *
 * Input
 *   Gamepad state: buttons bit mask (PULSAR_BTN_*), sticks int16 with +Y = up and -X = left,
 *   triggers 0..255. Send it on change; the engine repeats the last state once a second
 *   (hosts hold the last state). Keys are Linux evdev key codes. Scroll is in "browser
 *   pixels": 100 = one wheel notch, +dy = down.
 */
#ifndef PULSAR_CLIENT_H
#define PULSAR_CLIENT_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ── Return codes ─────────────────────────────────────────────────────────────────── */

#define PULSAR_OK 0
/* A NULL handle / pointer or an unusable value (see pulsar_client_last_error). */
#define PULSAR_ERR_ARGUMENT (-1)
/* No session (never connected, already disconnected, or it has ended). */
#define PULSAR_ERR_NOT_CONNECTED (-2)
/* The connect failed; pulsar_client_last_error() says why (relay unreachable, target
 * offline, the host's key changed, ...). */
#define PULSAR_ERR_CONNECT (-3)
/* The host did not answer in time. */
#define PULSAR_ERR_TIMEOUT (-4)
/* The host refused (denied by its user, or this client is locked out). */
#define PULSAR_ERR_DENIED (-5)
/* The host wants a password and none was given. */
#define PULSAR_ERR_PASSWORD_REQUIRED (-6)
#define PULSAR_ERR_WRONG_PASSWORD (-7)
/* The host wants a 2FA code and none was given / the code was wrong. */
#define PULSAR_ERR_TOTP_REQUIRED (-8)
#define PULSAR_ERR_WRONG_TOTP (-9)
/* poll_*: the buffer is too small. The needed size is in info->size; the frame stays
 * queued, call again with a bigger buffer. */
#define PULSAR_ERR_BUFFER (-10)
/* poll_*: the session has ended and nothing is queued any more. */
#define PULSAR_ERR_ENDED (-11)
/* The host cannot be used: no codec in common, no encrypted media path, no capability
 * answer, or too old for secure password authentication. */
#define PULSAR_ERR_HOST (-12)
#define PULSAR_ERR_INTERNAL (-99)

/* ── Constants ────────────────────────────────────────────────────────────────────── */

#define PULSAR_CODEC_AUTO 0u /* the host's best codec among decode_h265 / decode_h264 */
#define PULSAR_CODEC_H264 1u
#define PULSAR_CODEC_H265 2u

#define PULSAR_AUDIO_STANDARD 0u /* Opus 128 kbit/s */
#define PULSAR_AUDIO_HIGH 1u     /* Opus 320 kbit/s */
#define PULSAR_AUDIO_RAW 2u      /* uncompressed L16 (payload type 98) */

#define PULSAR_PT_OPUS 97u
#define PULSAR_PT_L16 98u

/* Pad kinds for pulsar_client_send_gamepad_state. */
#define PULSAR_PAD_UNKNOWN 0u
#define PULSAR_PAD_XBOX 1u
#define PULSAR_PAD_DS4 2u
#define PULSAR_PAD_DS5 3u

/* PulsarGamepadState.buttons */
#define PULSAR_BTN_A (1u << 0) /* cross */
#define PULSAR_BTN_B (1u << 1) /* circle */
#define PULSAR_BTN_X (1u << 2) /* square */
#define PULSAR_BTN_Y (1u << 3) /* triangle */
#define PULSAR_BTN_LB (1u << 4) /* L1 */
#define PULSAR_BTN_RB (1u << 5) /* R1 */
#define PULSAR_BTN_BACK (1u << 6)  /* create / share */
#define PULSAR_BTN_START (1u << 7) /* options */
#define PULSAR_BTN_GUIDE (1u << 8) /* PS */
#define PULSAR_BTN_L3 (1u << 9)
#define PULSAR_BTN_R3 (1u << 10)
#define PULSAR_BTN_DPAD_UP (1u << 11)
#define PULSAR_BTN_DPAD_DOWN (1u << 12)
#define PULSAR_BTN_DPAD_LEFT (1u << 13)
#define PULSAR_BTN_DPAD_RIGHT (1u << 14)

/* PulsarEvent.kind */
#define PULSAR_EVENT_NONE 0u
#define PULSAR_EVENT_STREAM_LABEL 1u /* text = the host's encode summary */
#define PULSAR_EVENT_HOST_ERROR 2u   /* text = a stream error reported by the host */
#define PULSAR_EVENT_RUMBLE 3u       /* slot, large, small (0..255; 0, 0 = stop) */
#define PULSAR_EVENT_DS5_OUTPUT 4u   /* slot, data[0..data_len] = DualSense output state */
#define PULSAR_EVENT_POINTER_LOCK 5u /* slot = 1: send relative mouse motion; 0: absolute */
#define PULSAR_EVENT_TRANSPORT 6u    /* slot = 1: relay, 0: direct; text = "relay" / "direct" */
#define PULSAR_EVENT_ENDED 7u        /* slot = reason (below); text = the reason in words */

/* PulsarEvent.slot of PULSAR_EVENT_ENDED */
#define PULSAR_END_LOCAL 0u       /* pulsar_client_disconnect / destroy */
#define PULSAR_END_HOST_BYE 1u    /* the host ended the session */
#define PULSAR_END_HOST_SILENT 2u /* nothing from the host for 8 s */
#define PULSAR_END_CLOSED 3u      /* the transport closed */
#define PULSAR_END_ERROR 4u       /* a send failed (text says which) */

/* ── Types ────────────────────────────────────────────────────────────────────────── */

typedef struct PulsarClient PulsarClient;

/* Fill with pulsar_connect_params_default() first, then set `target` and what differs. */
typedef struct PulsarConnectParams {
	const char *relay;         /* "host[:port]"; NULL = relay.pulsardesk.com (port 21116 implied) */
	const char *identity_path; /* 32-byte key file, created on first use; NULL = a new identity per connect */
	const char *name;          /* this device's name on the host; NULL = "Pulsar Client" */
	const char *target;        /* REQUIRED: "123 456 789" (the host's ID) or "ip[:port]" (port 21118 implied) */
	const char *password;      /* the host's one-time or connect password; NULL / "" = none */
	const char *totp;          /* the host's 2FA code; NULL / "" = none */
	uint32_t codec;            /* PULSAR_CODEC_* */
	uint32_t width;            /* 0 = the host's default */
	uint32_t height;
	uint32_t fps;              /* 0 = the host's default */
	uint32_t bitrate_kbps;     /* 0 = automatic (adaptive controller) */
	uint32_t max_kbps;         /* ceiling of the automatic bitrate; 0 = by picture size */
	uint32_t connect_timeout_ms; /* 0 = 20000 */
	uint32_t approval_wait_ms; /* without a password: how long to wait for the host's user; 0 = fail at once */
	uint32_t video_queue;      /* access units queued at most; 0 = 120 */
	uint32_t audio_queue;      /* audio packets queued at most; 0 = 200 */
	uint8_t audio;             /* 1 = ask for audio */
	uint8_t game_mode;         /* 1 = game session (latency first), 0 = remote desktop */
	uint8_t rfi;               /* 1 = use reference-frame invalidation when the host offers it */
	uint8_t fec;               /* 1 = ask for forward error correction */
	uint8_t adaptive;          /* 1 = let the controller move the bitrate */
	uint8_t relay_only;        /* 1 = never try a direct path */
	uint8_t decode_h264;       /* 1 = this client decodes H.264 */
	uint8_t decode_h265;       /* 1 = this client decodes H.265 */
	uint8_t audio_quality;     /* PULSAR_AUDIO_* */
	uint8_t reserved[3];
} PulsarConnectParams;

typedef struct PulsarVideoInfo {
	uint32_t size;          /* bytes of the access unit */
	uint32_t rtp_ts;        /* 90 kHz, the host's capture clock */
	uint8_t codec;          /* PULSAR_CODEC_H264 / PULSAR_CODEC_H265 */
	uint8_t keyframe;       /* 1 = random-access point, parameter sets in front */
	uint8_t recovery_point; /* 1 = the host's RFI recovery frame */
	uint8_t discontinuity;  /* 1 = frames before this one were dropped */
} PulsarVideoInfo;

typedef struct PulsarAudioInfo {
	uint32_t size;        /* bytes of the packet */
	uint32_t rtp_ts;      /* 48 kHz sample clock: this packet's first sample */
	uint16_t seq;
	uint16_t lost_before; /* packets lost right before this one */
	uint8_t payload_type; /* PULSAR_PT_OPUS / PULSAR_PT_L16 */
	uint8_t restart;      /* 1 = a new audio stream starts here */
	uint8_t reserved[2];
} PulsarAudioInfo;

typedef struct PulsarGamepadState {
	uint32_t buttons;      /* PULSAR_BTN_* */
	int16_t left_x;        /* -32767 (left) .. 32767 (right) */
	int16_t left_y;        /* -32767 (down) .. 32767 (up) */
	int16_t right_x;
	int16_t right_y;
	uint8_t left_trigger;  /* 0 .. 255 */
	uint8_t right_trigger;
	uint8_t reserved[2];
} PulsarGamepadState;

typedef struct PulsarStats {
	uint64_t frames;         /* access units delivered */
	uint64_t keyframes;
	uint64_t video_bytes;
	uint64_t video_packets;  /* video RTP datagrams received */
	uint64_t audio_packets;
	uint64_t audio_lost;
	uint64_t lost_packets;   /* video packets never repaired */
	uint64_t fec_recovered;  /* packets rebuilt from parity */
	uint64_t nack_recovered; /* packets got back by retransmit */
	uint64_t nacks_sent;
	uint64_t keyframe_requests;
	uint64_t rfi_requests;
	uint64_t frames_dropped; /* access units dropped while waiting for a keyframe / recovery frame */
	uint64_t uptime_ms;
	float fps;               /* last second */
	float kbps;              /* last second, video */
	float loss;              /* last 2 s window, after repair, 0..1 */
	float rtt_ms;
	float jitter_ms;
	uint32_t target_kbps;    /* the controller's wire target */
	uint32_t encoder_kbps;   /* the encoder bitrate asked for */
	int32_t time_to_first_frame_ms; /* from connect(); -1 = no frame yet */
	uint8_t running;
	uint8_t relayed;         /* 1 = the media goes through the relay */
	uint8_t reserved[2];
} PulsarStats;

typedef struct PulsarEvent {
	uint32_t kind; /* PULSAR_EVENT_* */
	uint8_t slot;
	uint8_t large;
	uint8_t small;
	uint8_t reserved;
	uint32_t data_len;
	uint8_t data[64];
	char text[256]; /* NUL-terminated UTF-8 */
} PulsarEvent;

/* ── Functions ────────────────────────────────────────────────────────────────────── */

/* Create a handle (starts its runtime threads). NULL when that fails. */
PulsarClient *pulsar_client_create(void);

/* Disconnect (if connected) and free the handle. NULL is allowed. */
void pulsar_client_destroy(PulsarClient *client);

/* Fill `params` with the defaults: automatic codec, the host's size and fps, automatic
 * bitrate, Opus audio, FEC, RFI, adaptive on, 20 s connect timeout; all strings NULL. */
void pulsar_connect_params_default(PulsarConnectParams *params);

/* Connect to a host and request its stream. Blocks (up to the connect timeout plus the
 * authentication, about 1 s more for the bandwidth probe). Returns PULSAR_OK or an error;
 * pulsar_client_last_error() has the text. A connected handle is disconnected first. */
int pulsar_client_connect(PulsarClient *client, const PulsarConnectParams *params);

/* Leave the session (the host is told). Queued media can still be polled afterwards. */
int pulsar_client_disconnect(PulsarClient *client);

/* 1 while the session is up, else 0. */
int pulsar_client_is_running(PulsarClient *client);

/* The codec of the stream (PULSAR_CODEC_H264 / PULSAR_CODEC_H265); 0 when not connected. */
int pulsar_client_codec(PulsarClient *client);

/* Copy the next video access unit into buf, waiting up to timeout_ms for one.
 * Returns its size (> 0); 0 = none in time; PULSAR_ERR_BUFFER = cap too small (info->size
 * says how much is needed, the frame stays queued); PULSAR_ERR_ENDED = session over and
 * nothing left. `info` may be NULL. */
int pulsar_client_poll_video(PulsarClient *client, uint8_t *buf, size_t cap, PulsarVideoInfo *info, uint32_t timeout_ms);

/* The same for the next audio packet. */
int pulsar_client_poll_audio(PulsarClient *client, uint8_t *buf, size_t cap, PulsarAudioInfo *info, uint32_t timeout_ms);

/* 1 once after the video queue overflowed (the app polled too slowly: the queued frames
 * were dropped and nothing is queued again before a keyframe). Call
 * pulsar_client_request_keyframe() then. */
int pulsar_client_take_overflow(PulsarClient *client);

/* Input. All return PULSAR_OK or PULSAR_ERR_NOT_CONNECTED; none blocks. */
int pulsar_client_send_gamepad_state(PulsarClient *client, uint8_t slot, uint8_t kind, const PulsarGamepadState *state);
int pulsar_client_send_gamepad_disconnect(PulsarClient *client, uint8_t slot);
int pulsar_client_send_key(PulsarClient *client, uint32_t evdev_code, int down);
int pulsar_client_send_mouse_move(PulsarClient *client, double dx, double dy);    /* relative counts */
int pulsar_client_send_mouse_position(PulsarClient *client, double x, double y); /* 0..1 of the picture */
int pulsar_client_send_mouse_button(PulsarClient *client, uint8_t button, int down); /* 0 left, 1 right, 2 middle */
int pulsar_client_send_scroll(PulsarClient *client, double dx, double dy);

/* The decoder lost its state: frames are dropped until a keyframe, and one is requested. */
int pulsar_client_request_keyframe(PulsarClient *client);

/* Pin the video bitrate (kbit/s); 0 = automatic again. */
int pulsar_client_set_bitrate(PulsarClient *client, uint32_t kbps);

/* Copy the statistics (also after the session ended: the last values). */
int pulsar_client_get_stats(PulsarClient *client, PulsarStats *out);

/* The next event: returns 1 and fills `out`, or 0 when there is none. Poll it regularly
 * (rumble, the end of the session). */
int pulsar_client_poll_event(PulsarClient *client, PulsarEvent *out);

/* The text of the last failed pulsar_client_connect() ("" after a success). Valid until
 * the next connect on this handle or its destruction. */
const char *pulsar_client_last_error(PulsarClient *client);

#ifdef __cplusplus
}
#endif

#endif /* PULSAR_CLIENT_H */
