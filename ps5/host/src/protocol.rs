//! The terminal protocol's messages (docs/spec/terminal-protocol.md): what the payload and the title's
//! thin terminal say to each other over loopback. Pure code.

/// Loopback port the payload listens on.
pub const PORT: u16 = 47800;
pub const VERSION: u32 = 1;

include!(concat!(env!("OUT_DIR"), "/build_id.rs"));
pub const HEADER: usize = 8;
/// Larger messages are a protocol error (a 4K access unit stays far below).
pub const MAX_PAYLOAD: usize = 16 << 20;

/// Message types.
pub mod kind {
	// Title → payload.
	pub const HELLO: u8 = 0x01;
	pub const PAD: u8 = 0x02;
	pub const FRAME_SHOWN: u8 = 0x03;
	pub const NEED_KEYFRAME: u8 = 0x04;
	pub const LOG: u8 = 0x05;
	pub const BYE: u8 = 0x06;
	/// From a newer payload (or a tool): stop.
	pub const QUIT: u8 = 0x07;
	/// `u8 usage, u8 down, u16 0`: a key of a USB keyboard on the console (HID usage; modifiers 224-231).
	pub const KEY: u8 = 0x08;
	/// `i16 dx, i16 dy, i16 wheel, u16 0, u32 buttons`: a USB mouse on the console (buttons bit 0 left, 1 right,
	/// 2 middle, 3 X1, 4 X2; wheel in notches, up positive).
	pub const MOUSE: u8 = 0x09;
	/// `u32 rate`, then s16 mono samples: the controller's microphone (only while MIC_ON said on).
	pub const MIC: u8 = 0x0a;
	/// `u8 intercepted`: the title runs (every 250 ms; nothing while it is suspended behind a game), 1 while a
	/// system screen is over it.
	pub const ALIVE: u8 = 0x0b;
	// Payload → title.
	pub const UI_RECT: u8 = 0x81;
	pub const VIEW: u8 = 0x82;
	pub const VIDEO_CONFIG: u8 = 0x83;
	pub const VIDEO_AU: u8 = 0x84;
	pub const AUDIO: u8 = 0x85;
	pub const RUMBLE: u8 = 0x86;
	pub const EXIT: u8 = 0x88;
	pub const DISPLAY: u8 = 0x89;
	/// Empty: the running payload is older than the one the title ships; the title starts its own.
	pub const REPLACE: u8 = 0x8a;
	/// The adaptive triggers: the 120-byte `scePadSetTriggerEffect` parameter (spec ps5-app-native 6.4).
	pub const TRIGGER: u8 = 0x8b;
	/// The UI's background, 1920x1080 RGBA8 raw rows, once per connection: UI_RECT encoding 2 refers to it.
	pub const UI_BACKGROUND: u8 = 0x8c;
	/// DualSense haptics: one 3 kHz frame (32 stereo samples, signed 8-bit, 64 bytes).
	pub const HAPTICS: u8 = 0x8d;
	/// `u8 on`: open (1) or close (0) the controller's microphone.
	pub const MIC_ON: u8 = 0x8e;
	/// `u8 kind (0 move, 1 select, 2 back, 3 edge), u8 flags (bit 0 sound, bit 1 pulse)`: a menu effect.
	pub const UI_FX: u8 = 0x8f;
	/// Split screen: u8 layout (0 one stream, 1 side by side, 2 one above the other).
	pub const LAYOUT: u8 = 0x90;
	/// u8 mode: a single stream of another shape is 0 stretched, 1 fitted (bars), 2 filling the screen (cut).
	pub const FIT: u8 = 0x91;
	/// u8 mode: frame pacing. 0 off (the newest picture), 1 paced (one more picture waits; one per refresh, in order),
	/// 2 paced with a variable refresh rate (VRR; the title falls back to 1 when the console refuses it).
	pub const PACING: u8 = 0x92;
	/// u8 on, u8 sharpness (tenths of a stop): FSR 1 for a stream smaller than its place on the screen.
	pub const FSR: u8 = 0x93;
	/// u16 lines (1080 or 2160): the title's scan-out buffers (the UI is drawn at 1080 and doubled on the GPU; a title
	/// without the GPU stays at 1080).
	pub const SCREEN: u8 = 0x94;
	/// u16 percent: an HDR10 picture's light times this (Settings › HDR brightness; 100 = as sent).
	pub const HDR_GAIN: u8 = 0x95;
	/// `u8 channels (2 or 8), u8 0, u16 0`, then interleaved s16 frames at 48 kHz: the stream's sound with its
	/// channel count. 8 = the surround port's order L, R, C, LFE, Ls, Rs, Lb, Rb; the title opens its port for the
	/// count it gets (AUDIO is 2).
	pub const AUDIO_MULTI: u8 = 0x96;
}

/// HELLO caps bits.
pub mod caps {
	/// The hardware decoder is usable.
	pub const DECODER: u32 = 1;
	/// The audio port is open.
	pub const AUDIO: u32 = 2;
	/// The output can do 120 Hz.
	pub const CAN_120: u32 = 4;
	/// The UI's background layer is there (UI_RECT encoding 2).
	pub const UI_BACKGROUND: u32 = 8;
	/// An 8-channel (7.1) audio port opened at the title's start: AUDIO_MULTI with 8 channels plays.
	pub const AUDIO_8CH: u32 = 16;
}

/// `type, flags, reserved, length`.
pub fn header(kind: u8, len: usize) -> [u8; HEADER] {
	let l = (len as u32).to_le_bytes();
	[kind, 0, 0, 0, l[0], l[1], l[2], l[3]]
}

/// A message's type and payload length from its header.
pub fn parse_header(h: &[u8; HEADER]) -> (u8, usize) {
	(h[0], u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize)
}

/// One whole message.
pub fn message(kind: u8, payload: &[u8]) -> Vec<u8> {
	let mut m = Vec::with_capacity(HEADER + payload.len());
	m.extend_from_slice(&header(kind, payload.len()));
	m.extend_from_slice(payload);
	m
}

/// What the title says about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
	pub version: u32,
	pub width: u16,
	pub height: u16,
	/// 3 = 59.94 Hz, 13 = 119.88 Hz.
	pub refresh_id: u32,
	/// Bit 0 decoder usable, bit 1 audio port open, bit 2 the output can do 120 Hz, bit 3 the UI background layer,
	/// bit 4 an 8-channel audio port opens (see [`caps`]).
	pub caps: u32,
	/// The build id of the host.elf the title ships (0 = unknown, or an older title).
	pub bundled_build: u64,
	/// The console's system language (`SCE_SYSTEM_PARAM_LANG_*`: 1 English (US), 18 English (UK), 19 Turkish,
	/// …); `None` from an older title.
	pub language: Option<u32>,
}

impl Hello {
	pub fn parse(p: &[u8]) -> Option<Hello> {
		if p.len() < 16 {
			return None;
		}
		Some(Hello {
			version: u32::from_le_bytes(p[0..4].try_into().ok()?),
			width: u16::from_le_bytes(p[4..6].try_into().ok()?),
			height: u16::from_le_bytes(p[6..8].try_into().ok()?),
			refresh_id: u32::from_le_bytes(p[8..12].try_into().ok()?),
			caps: u32::from_le_bytes(p[12..16].try_into().ok()?),
			bundled_build: p.get(16..24).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes).unwrap_or(0),
			language: p.get(24..28).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes),
		})
	}
}

/// One controller sample as the console reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pad {
	pub index: u8,
	pub connected: bool,
	/// The console's own button bits (docs/spec/ps5-app-native.md 6.3).
	pub buttons: u32,
	pub lx: u8,
	pub ly: u8,
	pub rx: u8,
	pub ry: u8,
	pub l2: u8,
	pub r2: u8,
	/// Up to two touches: x 0..1919, y 0..1079, id.
	pub touches: [Option<(u16, u16, u8)>; 2],
	pub gyro: [f32; 3],
	pub accel: [f32; 3],
	pub orientation: [f32; 4],
}

impl Pad {
	pub const LEN: usize = 72;

	pub fn parse(p: &[u8]) -> Option<Pad> {
		if p.len() < Self::LEN {
			return None;
		}
		let f = |at: usize| f32::from_le_bytes(p[at..at + 4].try_into().unwrap());
		let count = p[14].min(2) as usize;
		let mut touches = [None, None];
		for (i, t) in touches.iter_mut().enumerate().take(count) {
			let at = 16 + i * 8;
			*t = Some((u16::from_le_bytes([p[at], p[at + 1]]), u16::from_le_bytes([p[at + 2], p[at + 3]]), p[at + 4]));
		}
		Some(Pad {
			index: p[0],
			connected: p[1] != 0,
			buttons: u32::from_le_bytes(p[4..8].try_into().ok()?),
			lx: p[8],
			ly: p[9],
			rx: p[10],
			ry: p[11],
			l2: p[12],
			r2: p[13],
			touches,
			gyro: [f(32), f(36), f(40)],
			accel: [f(44), f(48), f(52)],
			orientation: [f(56), f(60), f(64), f(68)],
		})
	}
}

/// What the title did with one picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameShown {
	pub pts_us: u64,
	pub decode_us: u32,
	pub present_us: u32,
	pub queue_len: u32,
	pub late: bool,
	/// Split screen: the pane it was shown in (0 without split screen).
	pub pane: u8,
}

impl FrameShown {
	pub fn parse(p: &[u8]) -> Option<FrameShown> {
		if p.len() < 24 {
			return None;
		}
		let u = |at: usize| u32::from_le_bytes(p[at..at + 4].try_into().unwrap());
		Some(FrameShown { pts_us: u64::from_le_bytes(p[0..8].try_into().ok()?), decode_us: u(8), present_us: u(12), queue_len: u(16), late: u(20) & 1 != 0, pane: p.get(24).copied().unwrap_or(0) })
	}
}

/// VIEW modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
	Ui = 0,
	StreamWithOverlay = 1,
	StreamOnly = 2,
}

pub fn view(mode: View) -> Vec<u8> {
	message(kind::VIEW, &[mode as u8])
}

/// VIDEO_CONFIG; `codec` 0 closes the decoder.
#[allow(clippy::too_many_arguments)]
/// `bit_depth` (8 or 10) goes into byte 14 (0 from an older payload means 8), `hdr10` (BT.2020 / PQ) into byte 15.
#[allow(clippy::too_many_arguments)]
pub fn video_config(codec: u8, profile: u8, level: u8, dpb: u8, coded: (u16, u16), visible: (u16, u16), fps: u16, bit_depth: u8, hdr10: bool) -> Vec<u8> {
	let mut p = vec![codec, profile, level, dpb];
	for v in [coded.0, coded.1, visible.0, visible.1, fps, bit_depth as u16 | (hdr10 as u16) << 8] {
		p.extend_from_slice(&v.to_le_bytes());
	}
	message(kind::VIDEO_CONFIG, &p)
}

/// VIDEO_CONFIG of a split screen's second pane: the same, with byte 16 = 1.
pub fn video_config_pane(pane: u8, config: Vec<u8>) -> Vec<u8> {
	if pane == 0 {
		return config;
	}
	let mut payload = config[HEADER..].to_vec();
	payload.push(pane);
	message(kind::VIDEO_CONFIG, &payload)
}

/// VIDEO_AU: one access unit.
pub fn video_unit(pts_us: u64, keyframe: bool, unit: &[u8]) -> Vec<u8> {
	video_unit_pane(pts_us, keyframe, unit, 0)
}

/// VIDEO_AU of a pane (byte 12: 0 the first stream, 1 a split screen's second).
pub fn video_unit_pane(pts_us: u64, keyframe: bool, unit: &[u8], pane: u8) -> Vec<u8> {
	let mut m = Vec::with_capacity(HEADER + 16 + unit.len());
	m.extend_from_slice(&header(kind::VIDEO_AU, 16 + unit.len()));
	m.extend_from_slice(&pts_us.to_le_bytes());
	m.extend_from_slice(&(keyframe as u32).to_le_bytes());
	m.extend_from_slice(&(pane as u32).to_le_bytes());
	m.extend_from_slice(unit);
	m
}

/// AUDIO_MULTI: interleaved s16 frames of `channels` at 48 kHz.
pub fn audio_multi(channels: u8, samples: &[i16]) -> Vec<u8> {
	let mut m = Vec::with_capacity(HEADER + 4 + samples.len() * 2);
	m.extend_from_slice(&header(kind::AUDIO_MULTI, 4 + samples.len() * 2));
	m.extend_from_slice(&[channels, 0, 0, 0]);
	for s in samples {
		m.extend_from_slice(&s.to_le_bytes());
	}
	m
}

/// AUDIO: interleaved s16 stereo at 48 kHz.
pub fn audio(samples: &[i16]) -> Vec<u8> {
	let mut m = Vec::with_capacity(HEADER + samples.len() * 2);
	m.extend_from_slice(&header(kind::AUDIO, samples.len() * 2));
	for s in samples {
		m.extend_from_slice(&s.to_le_bytes());
	}
	m
}

/// UI_RECT: the rectangle's pixels as runs of `{u16 count, r, g, b, a}` in row order, or as raw rows when runs
/// would be larger (gradients, photographs). Flat colour is the common case: a full 1080p frame of it is a few
/// hundred bytes instead of 8 MB.
/// `fb` is row-linear RGBA8, `stride` bytes per row.
pub fn ui_rect(fb: &[u8], stride: usize, x: u16, y: u16, w: u16, h: u16) -> Vec<u8> {
	ui_rect_on(fb, None, stride, x, y, w, h)
}

/// UI_BACKGROUND: the whole background (`bg` row-linear RGBA8, `stride` bytes per row).
pub fn ui_background(bg: &[u8]) -> Vec<u8> {
	let mut m = Vec::with_capacity(HEADER + bg.len());
	m.extend_from_slice(&header(kind::UI_BACKGROUND, bg.len()));
	m.extend_from_slice(bg);
	m
}

/// UI_RECT against the background the title holds (`bg`, same layout as `fb`): encoding 2, where a run is
/// either `u16 0x8000 | n` (n pixels as the background has them) or `u16 n, r, g, b, a` (n ≤ 0x7fff). A
/// screen fading in over the dithered background is mostly the background: a few kilobytes instead of 8 MB.
/// Falls back to the other encodings when this does not win.
pub fn ui_rect_on(fb: &[u8], bg: Option<&[u8]>, stride: usize, x: u16, y: u16, w: u16, h: u16) -> Vec<u8> {
	let Some(bg) = bg.filter(|b| b.len() >= fb.len()) else { return ui_rect_runs(fb, stride, x, y, w, h) };
	let raw_len = w as usize * h as usize * 4;
	let mut m = Vec::with_capacity(HEADER + 12 + raw_len / 16);
	m.extend_from_slice(&[0u8; HEADER]);
	for v in [x, y, w, h] {
		m.extend_from_slice(&v.to_le_bytes());
	}
	m.extend_from_slice(&[2, 0, 0, 0]);
	// (background?, colour, count)
	let mut run: Option<(bool, [u8; 4], u16)> = None;
	let flush = |m: &mut Vec<u8>, run: (bool, [u8; 4], u16)| {
		if run.0 {
			m.extend_from_slice(&(0x8000 | run.2).to_le_bytes());
		} else {
			m.extend_from_slice(&run.2.to_le_bytes());
			m.extend_from_slice(&run.1);
		}
	};
	for r in y as usize..y as usize + h as usize {
		let at = r * stride + x as usize * 4;
		let (row, back) = (&fb[at..at + w as usize * 4], &bg[at..at + w as usize * 4]);
		for (px, b) in row.chunks_exact(4).zip(back.chunks_exact(4)) {
			let px: [u8; 4] = [px[0], px[1], px[2], px[3]];
			let on_bg = px == [b[0], b[1], b[2], b[3]];
			match &mut run {
				Some((true, _, n)) if on_bg && *n < 0x7fff => *n += 1,
				Some((false, c, n)) if !on_bg && *c == px && *n < 0x7fff => *n += 1,
				_ => {
					if let Some(done) = run.take() {
						flush(&mut m, done);
					}
					run = Some((on_bg, px, 1));
				}
			}
		}
		if m.len() > HEADER + 12 + raw_len / 2 {
			// Not mostly background: the plain encodings do as well.
			return ui_rect_runs(fb, stride, x, y, w, h);
		}
	}
	if let Some(done) = run {
		flush(&mut m, done);
	}
	let len = m.len() - HEADER;
	m[..HEADER].copy_from_slice(&header(kind::UI_RECT, len));
	m
}

fn ui_rect_runs(fb: &[u8], stride: usize, x: u16, y: u16, w: u16, h: u16) -> Vec<u8> {
	let raw_len = w as usize * h as usize * 4;
	let mut m = Vec::with_capacity(HEADER + 12 + raw_len / 8);
	m.extend_from_slice(&[0u8; HEADER]);
	for v in [x, y, w, h] {
		m.extend_from_slice(&v.to_le_bytes());
	}
	m.extend_from_slice(&[1, 0, 0, 0]); // encoding 1 = runs
	let rows = y as usize..y as usize + h as usize;
	let row = |r: usize| &fb[r * stride + x as usize * 4..r * stride + (x as usize + w as usize) * 4];
	let mut run: Option<([u8; 4], u16)> = None;
	let mut pays = true;
	for r in rows.clone() {
		for px in row(r).chunks_exact(4) {
			let px: [u8; 4] = [px[0], px[1], px[2], px[3]];
			match &mut run {
				Some((colour, count)) if *colour == px && *count < u16::MAX => *count += 1,
				_ => {
					if let Some((colour, count)) = run.take() {
						m.extend_from_slice(&count.to_le_bytes());
						m.extend_from_slice(&colour);
					}
					run = Some((px, 1));
				}
			}
		}
		// Checked once per row: give up as soon as runs cannot win any more.
		if m.len() > HEADER + 12 + raw_len {
			pays = false;
			break;
		}
	}
	if pays {
		if let Some((colour, count)) = run {
			m.extend_from_slice(&count.to_le_bytes());
			m.extend_from_slice(&colour);
		}
		pays = m.len() <= HEADER + 12 + raw_len;
	}
	if !pays {
		m.truncate(HEADER + 12);
		m[HEADER + 8] = 0; // encoding 0 = raw rows
		m.reserve(raw_len);
		for r in rows {
			m.extend_from_slice(row(r));
		}
	}
	let len = m.len() - HEADER;
	m[..HEADER].copy_from_slice(&header(kind::UI_RECT, len));
	m
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn background_runs_cover_what_the_background_shows() {
		let (w, h) = (64usize, 4usize);
		// A noisy background: every pixel differs from its neighbour.
		let bg: Vec<u8> = (0..w * h * 4).map(|i| (i * 37 % 251) as u8).collect();
		let mut fb = bg.clone();
		// A white bar on row 1, columns 10..20.
		for px in 10..20 {
			fb[(w + px) * 4..(w + px) * 4 + 4].copy_from_slice(&[255; 4]);
		}
		let m = ui_rect_on(&fb, Some(&bg), w * 4, 0, 0, w as u16, h as u16);
		assert_eq!(m[HEADER + 8], 2, "encoding 2");
		// Decode as the title does and compare.
		let mut out = bg.clone();
		let (mut i, mut p) = (HEADER + 12, 0usize);
		while i < m.len() {
			let n = u16::from_le_bytes([m[i], m[i + 1]]);
			i += 2;
			if n & 0x8000 != 0 {
				p += (n & 0x7fff) as usize;
			} else {
				for _ in 0..n {
					out[p * 4..p * 4 + 4].copy_from_slice(&m[i..i + 4]);
					p += 1;
				}
				i += 4;
			}
		}
		assert_eq!(p, w * h);
		assert_eq!(out, fb);
		assert!(m.len() < 40, "{} bytes", m.len());
		// Without a background it is raw: runs do not pay on noise.
		let plain = ui_rect(&fb, w * 4, 0, 0, w as u16, h as u16);
		assert_eq!(plain[HEADER + 8], 0);
	}

	#[test]
	fn headers_round_trip() {
		let m = message(kind::VIEW, &[2]);
		assert_eq!(m, vec![0x82, 0, 0, 0, 1, 0, 0, 0, 2]);
		assert_eq!(parse_header(m[..8].try_into().unwrap()), (0x82, 1));
		assert_eq!(video_unit(7, true, &[9, 9]).len(), 8 + 16 + 2);
	}

	#[test]
	fn audio_multi_carries_its_channel_count() {
		let m = audio_multi(8, &[1, -1]);
		assert_eq!(m, vec![0x96, 0, 0, 0, 8, 0, 0, 0, 8, 0, 0, 0, 1, 0, 0xff, 0xff]);
	}

	#[test]
	fn hello_and_pad() {
		let mut p = Vec::new();
		p.extend_from_slice(&1u32.to_le_bytes());
		p.extend_from_slice(&1920u16.to_le_bytes());
		p.extend_from_slice(&1080u16.to_le_bytes());
		p.extend_from_slice(&13u32.to_le_bytes());
		p.extend_from_slice(&7u32.to_le_bytes());
		assert_eq!(Hello::parse(&p), Some(Hello { version: 1, width: 1920, height: 1080, refresh_id: 13, caps: 7, bundled_build: 0, language: None }));
		let mut pad = [0u8; Pad::LEN];
		pad[1] = 1;
		pad[4..8].copy_from_slice(&0x4000u32.to_le_bytes());
		pad[8] = 128;
		pad[14] = 1;
		pad[16..18].copy_from_slice(&960u16.to_le_bytes());
		pad[18..20].copy_from_slice(&540u16.to_le_bytes());
		pad[20] = 3;
		pad[68..72].copy_from_slice(&1.0f32.to_le_bytes());
		let got = Pad::parse(&pad).unwrap();
		assert!(got.connected);
		assert_eq!((got.buttons, got.lx, got.touches[0], got.touches[1]), (0x4000, 128, Some((960, 540, 3)), None));
		assert_eq!(got.orientation[3], 1.0);
		assert_eq!(Pad::parse(&pad[..40]), None);
	}

	/// Decodes the runs of a UI_RECT the way the title does.
	fn unpack(m: &[u8]) -> ((u16, u16, u16, u16), Vec<u8>) {
		let p = &m[HEADER..];
		let v = |at: usize| u16::from_le_bytes([p[at], p[at + 1]]);
		assert_eq!(p[8], 1);
		let mut out = Vec::new();
		for run in p[12..].chunks_exact(6) {
			for _ in 0..u16::from_le_bytes([run[0], run[1]]) {
				out.extend_from_slice(&run[2..6]);
			}
		}
		((v(0), v(2), v(4), v(6)), out)
	}

	#[test]
	fn runs_reproduce_the_rectangle() {
		let (w, h) = (64usize, 20usize);
		let mut fb = vec![0u8; w * h * 4];
		for (i, px) in fb.chunks_exact_mut(4).enumerate() {
			let (x, y) = (i % w, i / w);
			px.copy_from_slice(&if y < 10 { [10, 20, 30, 255] } else { [(x / 4) as u8, 0, 0, 255] });
		}
		let m = ui_rect(&fb, w * 4, 8, 5, 40, 12);
		let (rect, pixels) = unpack(&m);
		assert_eq!(rect, (8, 5, 40, 12));
		let mut want = Vec::new();
		for row in 5..17 {
			want.extend_from_slice(&fb[row * w * 4 + 32..row * w * 4 + 48 * 4]);
		}
		assert_eq!(pixels, want);
		// Flat colour packs to almost nothing: one run for a whole 1080p screen takes 32 of them.
		let flat = vec![7u8; 1920 * 1080 * 4];
		assert!(ui_rect(&flat, 1920 * 4, 0, 0, 1920, 1080).len() < 300);
	}

	#[test]
	fn noise_goes_out_raw() {
		let (w, h) = (48usize, 16usize);
		let fb: Vec<u8> = (0..w * h * 4).map(|i| (i * 2654435761usize >> 7) as u8).collect();
		let m = ui_rect(&fb, w * 4, 4, 2, 40, 10);
		assert_eq!(m.len(), HEADER + 12 + 40 * 10 * 4);
		assert_eq!(m[HEADER + 8], 0);
		for row in 0..10 {
			assert_eq!(&m[HEADER + 12 + row * 160..HEADER + 12 + (row + 1) * 160], &fb[(row + 2) * w * 4 + 16..(row + 2) * w * 4 + 16 + 160]);
		}
	}
}
