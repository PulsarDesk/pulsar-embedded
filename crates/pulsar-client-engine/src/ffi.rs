//! The C API of the client engine (`include/pulsar_client.h` is its hand-written header —
//! keep the two in step).
//!
//! One handle = one tokio runtime (two worker threads) + at most one session. Every blocking
//! piece of work runs on that runtime; the calls here either block the calling thread on a
//! result (`connect`, `disconnect`, the `poll_*` calls up to their timeout) or only queue
//! (`send_*`). No call panics across the boundary: a panic is caught and reported as
//! `PULSAR_ERR_INTERNAL`.
//!
//! Threading: a handle may be used from several threads at once (a decoder thread in
//! `poll_video`, an audio thread in `poll_audio`, an input thread in `send_*`), except that
//! `connect`, `disconnect` and `destroy` must not race each other.

use std::ffi::{c_char, c_int, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;
use std::time::Duration;

use pulsar_core::input::{GamepadKind, GamepadState};
use pulsar_core::service::InputEvent;
use pulsar_core::NetworkMode;
use pulsar_rtp::Codec;

use crate::sink::{ChannelSink, MediaQueue};
use crate::types::{ClientConfig, ClientError, ClientEvent, ConnectParams, EndReason, Target};
use crate::Client;

pub const PULSAR_OK: c_int = 0;
/// A NULL handle / pointer or an unusable value.
pub const PULSAR_ERR_ARGUMENT: c_int = -1;
/// No session (never connected, or already disconnected).
pub const PULSAR_ERR_NOT_CONNECTED: c_int = -2;
/// The connect failed for a reason only `pulsar_client_last_error` tells.
pub const PULSAR_ERR_CONNECT: c_int = -3;
pub const PULSAR_ERR_TIMEOUT: c_int = -4;
/// The host refused (denied, locked out).
pub const PULSAR_ERR_DENIED: c_int = -5;
pub const PULSAR_ERR_PASSWORD_REQUIRED: c_int = -6;
pub const PULSAR_ERR_WRONG_PASSWORD: c_int = -7;
pub const PULSAR_ERR_TOTP_REQUIRED: c_int = -8;
pub const PULSAR_ERR_WRONG_TOTP: c_int = -9;
/// The caller's buffer is too small: the needed size is in `info->size`, the frame stays queued.
pub const PULSAR_ERR_BUFFER: c_int = -10;
/// The session has ended and the queue is empty.
pub const PULSAR_ERR_ENDED: c_int = -11;
/// The host has no codec this client decodes / no encrypted media path / did not answer.
pub const PULSAR_ERR_HOST: c_int = -12;
pub const PULSAR_ERR_INTERNAL: c_int = -99;

pub const PULSAR_CODEC_AUTO: u32 = 0;
pub const PULSAR_CODEC_H264: u32 = 1;
pub const PULSAR_CODEC_H265: u32 = 2;

/// Opus 128 kbit/s, Opus 320 kbit/s, uncompressed L16 (payload type 98).
pub const PULSAR_AUDIO_STANDARD: u8 = 0;
pub const PULSAR_AUDIO_HIGH: u8 = 1;
pub const PULSAR_AUDIO_RAW: u8 = 2;

pub const PULSAR_EVENT_NONE: u32 = 0;
pub const PULSAR_EVENT_STREAM_LABEL: u32 = 1;
pub const PULSAR_EVENT_HOST_ERROR: u32 = 2;
pub const PULSAR_EVENT_RUMBLE: u32 = 3;
pub const PULSAR_EVENT_DS5_OUTPUT: u32 = 4;
pub const PULSAR_EVENT_POINTER_LOCK: u32 = 5;
pub const PULSAR_EVENT_TRANSPORT: u32 = 6;
pub const PULSAR_EVENT_ENDED: u32 = 7;

/// See `PulsarConnectParams` in the header.
#[repr(C)]
pub struct PulsarConnectParams {
	pub relay: *const c_char,
	pub identity_path: *const c_char,
	pub name: *const c_char,
	pub target: *const c_char,
	pub password: *const c_char,
	pub totp: *const c_char,
	pub codec: u32,
	pub width: u32,
	pub height: u32,
	pub fps: u32,
	pub bitrate_kbps: u32,
	pub max_kbps: u32,
	pub connect_timeout_ms: u32,
	pub approval_wait_ms: u32,
	pub video_queue: u32,
	pub audio_queue: u32,
	pub audio: u8,
	pub game_mode: u8,
	pub rfi: u8,
	pub fec: u8,
	pub adaptive: u8,
	pub relay_only: u8,
	pub decode_h264: u8,
	pub decode_h265: u8,
	/// `PULSAR_AUDIO_STANDARD` / `_HIGH` / `_RAW`.
	pub audio_quality: u8,
	pub reserved: [u8; 3],
}

#[repr(C)]
pub struct PulsarVideoInfo {
	pub size: u32,
	pub rtp_ts: u32,
	pub codec: u8,
	pub keyframe: u8,
	pub recovery_point: u8,
	pub discontinuity: u8,
}

#[repr(C)]
pub struct PulsarAudioInfo {
	pub size: u32,
	pub rtp_ts: u32,
	pub seq: u16,
	pub lost_before: u16,
	pub payload_type: u8,
	pub restart: u8,
	pub reserved: [u8; 2],
}

#[repr(C)]
pub struct PulsarGamepadState {
	pub buttons: u32,
	pub left_x: i16,
	pub left_y: i16,
	pub right_x: i16,
	pub right_y: i16,
	pub left_trigger: u8,
	pub right_trigger: u8,
	pub reserved: [u8; 2],
}

#[repr(C)]
#[derive(Default)]
pub struct PulsarStats {
	pub frames: u64,
	pub keyframes: u64,
	pub video_bytes: u64,
	pub video_packets: u64,
	pub audio_packets: u64,
	pub audio_lost: u64,
	pub lost_packets: u64,
	pub fec_recovered: u64,
	pub nack_recovered: u64,
	pub nacks_sent: u64,
	pub keyframe_requests: u64,
	pub rfi_requests: u64,
	pub frames_dropped: u64,
	pub uptime_ms: u64,
	pub fps: f32,
	pub kbps: f32,
	pub loss: f32,
	pub rtt_ms: f32,
	pub jitter_ms: f32,
	pub target_kbps: u32,
	pub encoder_kbps: u32,
	/// -1 = no frame yet.
	pub time_to_first_frame_ms: i32,
	pub running: u8,
	/// 0 = direct, 1 = relay.
	pub relayed: u8,
	pub reserved: [u8; 2],
}

#[repr(C)]
pub struct PulsarEvent {
	pub kind: u32,
	/// Rumble / DualSense: the pad. Pointer lock: 1 = locked. Transport: 1 = relay. Ended: the reason.
	pub slot: u8,
	pub large: u8,
	pub small: u8,
	pub reserved: u8,
	/// Bytes used in `data` (DualSense output report).
	pub data_len: u32,
	pub data: [u8; 64],
	/// NUL-terminated UTF-8 (stream label, host error, end reason).
	pub text: [c_char; 256],
}

/// The opaque handle.
pub struct PulsarClient {
	rt: tokio::runtime::Runtime,
	client: Mutex<Option<Client>>,
	queue: Mutex<Option<MediaQueue>>,
	last_error: Mutex<CString>,
}

impl PulsarClient {
	fn set_error(&self, msg: &str) {
		let clean: String = msg.chars().filter(|c| *c != '\0').collect();
		*self.last_error.lock().unwrap() = CString::new(clean).unwrap_or_default();
	}

	fn queue(&self) -> Option<MediaQueue> {
		self.queue.lock().unwrap().clone()
	}
}

/// Run `f`, turning a panic into `PULSAR_ERR_INTERNAL`.
fn guard(f: impl FnOnce() -> c_int) -> c_int {
	catch_unwind(AssertUnwindSafe(f)).unwrap_or(PULSAR_ERR_INTERNAL)
}

unsafe fn handle<'a>(c: *mut PulsarClient) -> Option<&'a PulsarClient> {
	// SAFETY: the caller passes a handle from `pulsar_client_create` that it has not destroyed.
	unsafe { c.as_ref() }
}

unsafe fn text(p: *const c_char) -> Option<String> {
	if p.is_null() {
		return None;
	}
	// SAFETY: the caller passes a NUL-terminated string that stays valid for the call.
	Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

fn copy_text(dst: &mut [c_char; 256], s: &str) {
	let bytes = s.as_bytes();
	let mut n = bytes.len().min(dst.len() - 1);
	// Do not cut a UTF-8 sequence in half.
	while n > 0 && !s.is_char_boundary(n) {
		n -= 1;
	}
	for (d, b) in dst.iter_mut().zip(&bytes[..n]) {
		*d = *b as c_char;
	}
	dst[n] = 0;
}

fn error_code(e: &ClientError) -> c_int {
	match e {
		ClientError::BadRelay(_) | ClientError::BadTarget => PULSAR_ERR_ARGUMENT,
		ClientError::Timeout(_) => PULSAR_ERR_TIMEOUT,
		ClientError::Denied | ClientError::Cancelled => PULSAR_ERR_DENIED,
		ClientError::PasswordRequired => PULSAR_ERR_PASSWORD_REQUIRED,
		ClientError::WrongPassword => PULSAR_ERR_WRONG_PASSWORD,
		ClientError::TotpRequired => PULSAR_ERR_TOTP_REQUIRED,
		ClientError::WrongTotp => PULSAR_ERR_WRONG_TOTP,
		ClientError::NoCaps | ClientError::NoEncryptedMedia | ClientError::NoCodec | ClientError::HostOutdated => PULSAR_ERR_HOST,
		ClientError::Bind(_) | ClientError::Connect(_) => PULSAR_ERR_CONNECT,
	}
}

/// Create a handle (and its runtime). NULL when the runtime cannot start.
#[no_mangle]
pub extern "C" fn pulsar_client_create() -> *mut PulsarClient {
	let made = catch_unwind(|| {
		let rt = tokio::runtime::Builder::new_multi_thread()
			.worker_threads(2)
			.thread_name("pulsar-client")
			.enable_all()
			.build()
			.ok()?;
		Some(Box::new(PulsarClient {
			rt,
			client: Mutex::new(None),
			queue: Mutex::new(None),
			last_error: Mutex::new(CString::default()),
		}))
	});
	match made {
		Ok(Some(b)) => Box::into_raw(b),
		_ => std::ptr::null_mut(),
	}
}

/// Disconnect (if connected) and free the handle. The handle is invalid afterwards.
///
/// # Safety
/// `c` is NULL or a handle from `pulsar_client_create` that no other thread is using.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_destroy(c: *mut PulsarClient) {
	if c.is_null() {
		return;
	}
	let _ = catch_unwind(AssertUnwindSafe(|| {
		// SAFETY: see the function's contract; ownership comes back to Rust here.
		let boxed = unsafe { Box::from_raw(c) };
		if let Some(client) = boxed.client.lock().unwrap().take() {
			boxed.rt.block_on(client.disconnect());
		}
		// Do not block the caller on tasks that are still winding down.
		let PulsarClient { rt, .. } = *boxed;
		rt.shutdown_timeout(Duration::from_secs(2));
	}));
}

/// Fill `p` with the defaults (automatic codec, host-default size, automatic bitrate, audio,
/// FEC, RFI, the adaptive controller, 20 s connect timeout). Strings are set to NULL.
///
/// # Safety
/// `p` is NULL or points to a writable `PulsarConnectParams`.
#[no_mangle]
pub unsafe extern "C" fn pulsar_connect_params_default(p: *mut PulsarConnectParams) {
	// SAFETY: see the function's contract.
	let Some(p) = (unsafe { p.as_mut() }) else { return };
	*p = PulsarConnectParams {
		relay: std::ptr::null(),
		identity_path: std::ptr::null(),
		name: std::ptr::null(),
		target: std::ptr::null(),
		password: std::ptr::null(),
		totp: std::ptr::null(),
		codec: PULSAR_CODEC_AUTO,
		width: 0,
		height: 0,
		fps: 0,
		bitrate_kbps: 0,
		max_kbps: 0,
		connect_timeout_ms: 20_000,
		approval_wait_ms: 0,
		video_queue: 120,
		audio_queue: 200,
		audio: 1,
		game_mode: 1,
		rfi: 1,
		fec: 1,
		adaptive: 1,
		relay_only: 0,
		decode_h264: 1,
		decode_h265: 1,
		audio_quality: PULSAR_AUDIO_STANDARD,
		reserved: [0; 3],
	};
}

/// Connect to a host and request its stream. Blocks until the stream is requested or the
/// connect failed. A handle that is already connected is disconnected first.
///
/// # Safety
/// `c` is a live handle; `p` points to a `PulsarConnectParams` whose strings are
/// NUL-terminated (or NULL) and valid for the call.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_connect(c: *mut PulsarClient, p: *const PulsarConnectParams) -> c_int {
	guard(|| {
		// SAFETY: see the function's contract.
		let (Some(h), Some(p)) = (unsafe { handle(c) }, unsafe { p.as_ref() }) else { return PULSAR_ERR_ARGUMENT };
		// SAFETY: the strings of `p` are valid for the call (contract).
		let (relay, identity, name, target, password, totp) = unsafe {
			(text(p.relay), text(p.identity_path), text(p.name), text(p.target), text(p.password), text(p.totp))
		};
		let Some(target) = target.as_deref().and_then(Target::parse) else {
			h.set_error("the target is not a 9-digit ID or an address");
			return PULSAR_ERR_ARGUMENT;
		};
		let mut config = ClientConfig::default();
		if let Some(r) = relay.filter(|r| !r.trim().is_empty()) {
			config.relay = r;
		}
		config.identity_path = identity.filter(|s| !s.is_empty()).map(Into::into);
		if let Some(n) = name.filter(|n| !n.is_empty()) {
			config.name = n;
		}
		if p.relay_only != 0 {
			config.network_mode = NetworkMode::RelayOnly;
		}
		let mut params = ConnectParams::new(target);
		params.password = password.unwrap_or_default();
		params.totp = totp.unwrap_or_default();
		params.codec = match p.codec {
			PULSAR_CODEC_H264 => Some(Codec::H264),
			PULSAR_CODEC_H265 => Some(Codec::H265),
			_ => None,
		};
		params.decode = [(p.decode_h265, Codec::H265), (p.decode_h264, Codec::H264)]
			.into_iter()
			.filter(|(on, _)| *on != 0)
			.map(|(_, c)| c)
			.collect();
		(params.width, params.height, params.fps) = (p.width, p.height, p.fps);
		params.bitrate_kbps = p.bitrate_kbps;
		params.max_kbps = p.max_kbps;
		params.audio = p.audio != 0;
		params.audio_quality = match p.audio_quality {
			PULSAR_AUDIO_RAW => pulsar_core::audio::AudioQuality::Raw,
			PULSAR_AUDIO_HIGH => pulsar_core::audio::AudioQuality::High,
			_ => pulsar_core::audio::AudioQuality::Standard,
		};
		params.game_mode = p.game_mode != 0;
		params.rfi = p.rfi != 0;
		params.fec = p.fec != 0;
		params.adaptive = p.adaptive != 0;
		if p.connect_timeout_ms > 0 {
			params.connect_timeout = Duration::from_millis(p.connect_timeout_ms as u64);
		}
		params.approval_wait = Duration::from_millis(p.approval_wait_ms as u64);
		let vq = if p.video_queue == 0 { 120 } else { p.video_queue as usize };
		let aq = if p.audio_queue == 0 { 200 } else { p.audio_queue as usize };

		if let Some(old) = h.client.lock().unwrap().take() {
			h.rt.block_on(old.disconnect());
		}
		let (sink, queue) = ChannelSink::new(vq, aq);
		match h.rt.block_on(Client::connect(&config, params, Box::new(sink))) {
			Ok(client) => {
				*h.queue.lock().unwrap() = Some(queue);
				*h.client.lock().unwrap() = Some(client);
				h.set_error("");
				PULSAR_OK
			}
			Err(e) => {
				h.set_error(&e.to_string());
				error_code(&e)
			}
		}
	})
}

/// Leave the session (the host is told). Blocks until the session task ended. Queued media
/// can still be polled afterwards.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_disconnect(c: *mut PulsarClient) -> c_int {
	guard(|| {
		// SAFETY: see the function's contract.
		let Some(h) = (unsafe { handle(c) }) else { return PULSAR_ERR_ARGUMENT };
		match h.client.lock().unwrap().take() {
			Some(client) => {
				h.rt.block_on(client.disconnect());
				PULSAR_OK
			}
			None => PULSAR_ERR_NOT_CONNECTED,
		}
	})
}

/// 1 while the session is up, 0 otherwise.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_is_running(c: *mut PulsarClient) -> c_int {
	guard(|| {
		// SAFETY: see the function's contract.
		let Some(h) = (unsafe { handle(c) }) else { return 0 };
		h.client.lock().unwrap().as_ref().is_some_and(|cl| cl.is_running()) as c_int
	})
}

/// The codec of the session's stream (`PULSAR_CODEC_H264` / `_H265`), 0 when not connected.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_codec(c: *mut PulsarClient) -> c_int {
	guard(|| {
		// SAFETY: see the function's contract.
		let Some(h) = (unsafe { handle(c) }) else { return 0 };
		match h.client.lock().unwrap().as_ref().map(|cl| cl.info().codec) {
			Some(Codec::H264) => PULSAR_CODEC_H264 as c_int,
			Some(Codec::H265) => PULSAR_CODEC_H265 as c_int,
			_ => 0,
		}
	})
}

/// Copy the next video access unit into `buf` (waiting up to `timeout_ms` for one). Returns
/// its size (> 0), 0 when none came in time, `PULSAR_ERR_BUFFER` when `cap` is too small (the
/// needed size is in `info->size`; the frame stays queued), `PULSAR_ERR_ENDED` when the session
/// is over and nothing is left. `info` may be NULL.
///
/// # Safety
/// `c` is a live handle; `buf` points to `cap` writable bytes; `info` is NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_poll_video(
	c: *mut PulsarClient,
	buf: *mut u8,
	cap: usize,
	info: *mut PulsarVideoInfo,
	timeout_ms: u32,
) -> c_int {
	guard(|| {
		// SAFETY: see the function's contract.
		let Some(h) = (unsafe { handle(c) }) else { return PULSAR_ERR_ARGUMENT };
		let Some(q) = h.queue() else { return PULSAR_ERR_NOT_CONNECTED };
		let Some(f) = q.pop_video(Duration::from_millis(timeout_ms as u64)) else {
			return if q.ended() { PULSAR_ERR_ENDED } else { 0 };
		};
		// SAFETY: `info` is NULL or writable (contract).
		if let Some(i) = unsafe { info.as_mut() } {
			*i = PulsarVideoInfo {
				size: f.data.len() as u32,
				rtp_ts: f.rtp_ts,
				codec: match f.codec {
					Codec::H264 => PULSAR_CODEC_H264 as u8,
					Codec::H265 => PULSAR_CODEC_H265 as u8,
					Codec::Av1 => 3,
				},
				keyframe: f.keyframe as u8,
				recovery_point: f.recovery_point as u8,
				discontinuity: f.discontinuity as u8,
			};
		}
		if buf.is_null() || f.data.len() > cap || f.data.len() > c_int::MAX as usize {
			q.unpop_video(f);
			return PULSAR_ERR_BUFFER;
		}
		// SAFETY: `buf` has `cap` >= len writable bytes (checked above; contract).
		unsafe { std::ptr::copy_nonoverlapping(f.data.as_ptr(), buf, f.data.len()) };
		f.data.len() as c_int
	})
}

/// Copy the next audio packet into `buf`: one Opus packet (`info->payload_type` 97), or one
/// packet of uncompressed L16 (98: big-endian signed 16-bit, left then right, 48 kHz).
/// `info->lost_before` packets were lost before it (see the header). Same return values as
/// `pulsar_client_poll_video`.
///
/// # Safety
/// `c` is a live handle; `buf` points to `cap` writable bytes; `info` is NULL or writable.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_poll_audio(
	c: *mut PulsarClient,
	buf: *mut u8,
	cap: usize,
	info: *mut PulsarAudioInfo,
	timeout_ms: u32,
) -> c_int {
	guard(|| {
		// SAFETY: see the function's contract.
		let Some(h) = (unsafe { handle(c) }) else { return PULSAR_ERR_ARGUMENT };
		let Some(q) = h.queue() else { return PULSAR_ERR_NOT_CONNECTED };
		let Some(f) = q.pop_audio(Duration::from_millis(timeout_ms as u64)) else {
			return if q.ended() { PULSAR_ERR_ENDED } else { 0 };
		};
		// SAFETY: `info` is NULL or writable (contract).
		if let Some(i) = unsafe { info.as_mut() } {
			*i = PulsarAudioInfo {
				size: f.data.len() as u32,
				rtp_ts: f.rtp_ts,
				seq: f.seq,
				lost_before: f.lost_before,
				payload_type: f.payload_type,
				restart: f.restart as u8,
				reserved: [0; 2],
			};
		}
		if buf.is_null() || f.data.len() > cap {
			q.unpop_audio(f);
			return PULSAR_ERR_BUFFER;
		}
		// SAFETY: `buf` has `cap` >= len writable bytes (checked above; contract).
		unsafe { std::ptr::copy_nonoverlapping(f.data.as_ptr(), buf, f.data.len()) };
		f.data.len() as c_int
	})
}

/// 1 once after the video queue overflowed (frames were dropped; call
/// `pulsar_client_request_keyframe`), else 0.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_take_overflow(c: *mut PulsarClient) -> c_int {
	guard(|| {
		// SAFETY: see the function's contract.
		let Some(h) = (unsafe { handle(c) }) else { return 0 };
		h.queue().is_some_and(|q| q.take_overflow()) as c_int
	})
}

fn with_client(c: *mut PulsarClient, f: impl FnOnce(&Client)) -> c_int {
	guard(|| {
		// SAFETY: every caller passes its own live handle through (their contracts).
		let Some(h) = (unsafe { handle(c) }) else { return PULSAR_ERR_ARGUMENT };
		match h.client.lock().unwrap().as_ref() {
			Some(client) if client.is_running() => {
				f(client);
				PULSAR_OK
			}
			_ => PULSAR_ERR_NOT_CONNECTED,
		}
	})
}

/// Send the state of the pad at `slot` (0–3). `kind`: 0 unknown, 1 Xbox, 2 DualShock 4,
/// 3 DualSense. The engine repeats the last state about once a second by itself.
///
/// # Safety
/// `c` is a live handle; `state` points to a `PulsarGamepadState`.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_send_gamepad_state(
	c: *mut PulsarClient,
	slot: u8,
	kind: u8,
	state: *const PulsarGamepadState,
) -> c_int {
	// SAFETY: `state` is NULL or readable (contract).
	let Some(s) = (unsafe { state.as_ref() }) else { return PULSAR_ERR_ARGUMENT };
	let kind = match kind {
		1 => GamepadKind::Xbox,
		2 => GamepadKind::Ds4,
		3 => GamepadKind::Ds5,
		_ => GamepadKind::Unknown,
	};
	let state = GamepadState {
		buttons: s.buttons,
		left_x: s.left_x,
		left_y: s.left_y,
		right_x: s.right_x,
		right_y: s.right_y,
		left_trigger: s.left_trigger,
		right_trigger: s.right_trigger,
	};
	with_client(c, |cl| cl.send_gamepad(slot, kind, state))
}

/// The pad at `slot` was unplugged.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_send_gamepad_disconnect(c: *mut PulsarClient, slot: u8) -> c_int {
	with_client(c, |cl| cl.send_gamepad_disconnect(slot))
}

/// A key went down (`down` != 0) or up. `code` is a Linux evdev key code (KEY_A = 30, …).
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_send_key(c: *mut PulsarClient, code: u32, down: c_int) -> c_int {
	with_client(c, |cl| cl.send_input(InputEvent::Key { code, down: down != 0 }))
}

/// Relative mouse motion (raw counts).
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_send_mouse_move(c: *mut PulsarClient, dx: f64, dy: f64) -> c_int {
	with_client(c, |cl| cl.send_input(InputEvent::PointerRelative { dx, dy }))
}

/// Absolute pointer position, 0..1 of the streamed picture.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_send_mouse_position(c: *mut PulsarClient, x: f64, y: f64) -> c_int {
	with_client(c, |cl| cl.send_input(InputEvent::PointerMotion { x, y }))
}

/// A mouse button: 0 left, 1 right, 2 middle, 3 back, 4 forward (3 / 4 only to hosts that
/// advertise `mouse_x`).
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_send_mouse_button(c: *mut PulsarClient, button: u8, down: c_int) -> c_int {
	with_client(c, |cl| cl.send_input(InputEvent::PointerButton { button, down: down != 0 }))
}

/// Scroll, in browser pixels: 100 = one wheel notch, +dy = down, +dx = right.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_send_scroll(c: *mut PulsarClient, dx: f64, dy: f64) -> c_int {
	with_client(c, |cl| cl.send_input(InputEvent::Scroll { dx, dy }))
}

/// The decoder lost its state: frames are dropped until a keyframe and one is requested.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_request_keyframe(c: *mut PulsarClient) -> c_int {
	with_client(c, |cl| cl.request_keyframe())
}

/// Pin the video bitrate (kbit/s); 0 = automatic again.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_set_bitrate(c: *mut PulsarClient, kbps: u32) -> c_int {
	with_client(c, |cl| cl.set_bitrate_kbps(kbps))
}

/// Copy the session's statistics. Works after the session ended too (the last values).
///
/// # Safety
/// `c` is a live handle; `out` points to a writable `PulsarStats`.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_get_stats(c: *mut PulsarClient, out: *mut PulsarStats) -> c_int {
	guard(|| {
		// SAFETY: see the function's contract.
		let (Some(h), Some(out)) = (unsafe { handle(c) }, unsafe { out.as_mut() }) else { return PULSAR_ERR_ARGUMENT };
		let g = h.client.lock().unwrap();
		let Some(client) = g.as_ref() else { return PULSAR_ERR_NOT_CONNECTED };
		let s = client.stats();
		*out = PulsarStats {
			frames: s.frames,
			keyframes: s.keyframes,
			video_bytes: s.video_bytes,
			video_packets: s.video_packets,
			audio_packets: s.audio_packets,
			audio_lost: s.audio_lost,
			lost_packets: s.lost_packets,
			fec_recovered: s.fec_recovered,
			nack_recovered: s.nack_recovered,
			nacks_sent: s.nacks_sent,
			keyframe_requests: s.keyframe_requests,
			rfi_requests: s.rfi_requests,
			frames_dropped: s.frames_dropped,
			uptime_ms: s.uptime_ms,
			fps: s.fps,
			kbps: s.kbps,
			loss: s.loss,
			rtt_ms: s.rtt_ms,
			jitter_ms: s.jitter_ms,
			target_kbps: s.target_kbps,
			encoder_kbps: s.encoder_kbps,
			time_to_first_frame_ms: s.time_to_first_frame_ms.map_or(-1, |v| v.min(i32::MAX as u64) as i32),
			running: s.running as u8,
			relayed: (s.transport == "relay") as u8,
			reserved: [0; 2],
		};
		PULSAR_OK
	})
}

/// The next event, if any: returns 1 and fills `out`, or 0 when there is none.
///
/// # Safety
/// `c` is a live handle; `out` points to a writable `PulsarEvent`.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_poll_event(c: *mut PulsarClient, out: *mut PulsarEvent) -> c_int {
	guard(|| {
		// SAFETY: see the function's contract.
		let (Some(h), Some(out)) = (unsafe { handle(c) }, unsafe { out.as_mut() }) else { return PULSAR_ERR_ARGUMENT };
		let Some(q) = h.queue() else { return 0 };
		loop {
			let Some(ev) = q.pop_event() else { return 0 };
			*out = PulsarEvent {
				kind: PULSAR_EVENT_NONE,
				slot: 0,
				large: 0,
				small: 0,
				reserved: 0,
				data_len: 0,
				data: [0; 64],
				text: [0; 256],
			};
			match ev {
				ClientEvent::StreamLabel(s) => {
					out.kind = PULSAR_EVENT_STREAM_LABEL;
					copy_text(&mut out.text, &s);
				}
				ClientEvent::HostError(s) => {
					out.kind = PULSAR_EVENT_HOST_ERROR;
					copy_text(&mut out.text, &s);
				}
				ClientEvent::Rumble { slot, large, small } => {
					out.kind = PULSAR_EVENT_RUMBLE;
					(out.slot, out.large, out.small) = (slot, large, small);
				}
				ClientEvent::Ds5Output { slot, report } => {
					out.kind = PULSAR_EVENT_DS5_OUTPUT;
					out.slot = slot;
					let n = report.len().min(out.data.len());
					out.data[..n].copy_from_slice(&report[..n]);
					out.data_len = n as u32;
				}
				ClientEvent::PointerLock(on) => {
					out.kind = PULSAR_EVENT_POINTER_LOCK;
					out.slot = on as u8;
				}
				ClientEvent::Transport(t) => {
					out.kind = PULSAR_EVENT_TRANSPORT;
					out.slot = (t == "relay") as u8;
					copy_text(&mut out.text, t);
				}
				ClientEvent::Ended(reason) => {
					out.kind = PULSAR_EVENT_ENDED;
					let (code, label) = match &reason {
						EndReason::Local => (0, "disconnected".to_string()),
						EndReason::HostBye => (1, "the host ended the session".to_string()),
						EndReason::HostSilent => (2, "the host stopped answering".to_string()),
						EndReason::Closed => (3, "the connection closed".to_string()),
						EndReason::Error(e) => (4, e.clone()),
					};
					out.slot = code;
					copy_text(&mut out.text, &label);
				}
				// Other side-channel messages and the haptics stream have no C form: skip to the next event.
				ClientEvent::Data(_) | ClientEvent::Ds5Haptics { .. } => continue,
			}
			return 1;
		}
	})
}

/// The message of the last failed `pulsar_client_connect` ("" when it succeeded). The pointer
/// stays valid until the next `connect` on this handle or its destruction.
///
/// # Safety
/// `c` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn pulsar_client_last_error(c: *mut PulsarClient) -> *const c_char {
	// SAFETY: see the function's contract.
	match unsafe { handle(c) } {
		Some(h) => h.last_error.lock().map(|e| e.as_ptr()).unwrap_or(c"".as_ptr()),
		None => c"".as_ptr(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_handle_without_a_session_answers_politely() {
		let c = pulsar_client_create();
		assert!(!c.is_null());
		// SAFETY: `c` is a fresh, live handle; the buffers are local and big enough.
		unsafe {
			assert_eq!(pulsar_client_is_running(c), 0);
			assert_eq!(pulsar_client_disconnect(c), PULSAR_ERR_NOT_CONNECTED);
			let mut buf = [0u8; 16];
			assert_eq!(pulsar_client_poll_video(c, buf.as_mut_ptr(), buf.len(), std::ptr::null_mut(), 0), PULSAR_ERR_NOT_CONNECTED);
			assert_eq!(pulsar_client_send_key(c, 30, 1), PULSAR_ERR_NOT_CONNECTED);
			let mut st = PulsarStats::default();
			assert_eq!(pulsar_client_get_stats(c, &mut st), PULSAR_ERR_NOT_CONNECTED);
			assert_eq!(CStr::from_ptr(pulsar_client_last_error(c)).to_bytes(), b"");
			// A bad target is refused before anything touches the network.
			let mut p = std::mem::zeroed::<PulsarConnectParams>();
			pulsar_connect_params_default(&mut p);
			assert_eq!((p.audio, p.fec, p.rfi, p.adaptive, p.connect_timeout_ms), (1, 1, 1, 1, 20_000));
			p.target = c"not-an-id".as_ptr();
			assert_eq!(pulsar_client_connect(c, &p), PULSAR_ERR_ARGUMENT);
			assert!(!CStr::from_ptr(pulsar_client_last_error(c)).to_bytes().is_empty());
			assert_eq!(pulsar_client_connect(std::ptr::null_mut(), &p), PULSAR_ERR_ARGUMENT);
			pulsar_client_destroy(c);
			pulsar_client_destroy(std::ptr::null_mut());
		}
	}

	/// The layouts `include/pulsar_client.h` declares (checked there with `_Static_assert`s
	/// against the same numbers, for 64-bit targets).
	#[test]
	#[cfg(target_pointer_width = "64")]
	fn struct_layouts_match_the_header() {
		use std::mem::{offset_of, size_of};
		assert_eq!(size_of::<PulsarConnectParams>(), 104);
		assert_eq!(offset_of!(PulsarConnectParams, audio), 88);
		assert_eq!(offset_of!(PulsarConnectParams, audio_quality), 96);
		assert_eq!(size_of::<PulsarVideoInfo>(), 12);
		assert_eq!(size_of::<PulsarAudioInfo>(), 16);
		assert_eq!(size_of::<PulsarGamepadState>(), 16);
		assert_eq!(size_of::<PulsarStats>(), 152);
		assert_eq!(offset_of!(PulsarStats, fps), 112);
		assert_eq!(offset_of!(PulsarStats, running), 144);
		assert_eq!(size_of::<PulsarEvent>(), 332);
		assert_eq!(offset_of!(PulsarEvent, text), 76);
	}

	#[test]
	fn text_is_cut_on_a_character_boundary() {
		let mut dst = [0 as c_char; 256];
		let s = "é".repeat(200); // 400 bytes
		copy_text(&mut dst, &s);
		// SAFETY: `copy_text` NUL-terminates within the array.
		let back = unsafe { CStr::from_ptr(dst.as_ptr()) }.to_str().expect("valid UTF-8");
		assert_eq!(back.len(), 254);
	}
}
