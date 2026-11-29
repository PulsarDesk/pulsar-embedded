//! Opus to PCM for the app's sound, when a host cannot send uncompressed audio. The decoder is libopus, linked
//! into the console payload (`ps5sys/build-opus.sh`); on other systems there is none and [`Decoder::new`] says so.

/// 48 kHz stereo decoder.
pub struct Decoder {
	#[cfg(target_os = "freebsd")]
	state: *mut std::ffi::c_void,
	/// Samples per channel of the last packet: what a lost packet is concealed with.
	last_frames: usize,
}

#[cfg(target_os = "freebsd")]
extern "C" {
	fn opus_decoder_create(sample_rate: i32, channels: i32, error: *mut i32) -> *mut std::ffi::c_void;
	fn opus_decode(state: *mut std::ffi::c_void, data: *const u8, len: i32, pcm: *mut i16, frame_size: i32, decode_fec: i32) -> i32;
	fn opus_decoder_destroy(state: *mut std::ffi::c_void);
}

// SAFETY: the state is only touched through `&mut self`.
#[cfg(target_os = "freebsd")]
unsafe impl Send for Decoder {}

/// The longest Opus frame: 120 ms.
#[cfg(target_os = "freebsd")]
const MAX_FRAMES: usize = 5760;

impl Decoder {
	#[cfg(target_os = "freebsd")]
	pub fn new() -> Option<Decoder> {
		let mut error = 0;
		// SAFETY: plain C constructor; a null result is handled.
		let state = unsafe { opus_decoder_create(48_000, 2, &mut error) };
		(!state.is_null() && error == 0).then_some(Decoder { state, last_frames: 480 })
	}

	#[cfg(not(target_os = "freebsd"))]
	pub fn new() -> Option<Decoder> {
		None
	}

	/// Appends the packet's samples (interleaved stereo) to `out`; `None` conceals one lost packet. False when
	/// the packet could not be decoded (nothing is appended).
	#[cfg(target_os = "freebsd")]
	pub fn decode(&mut self, packet: Option<&[u8]>, out: &mut Vec<i16>) -> bool {
		let start = out.len();
		let frames = if packet.is_some() { MAX_FRAMES } else { self.last_frames };
		out.resize(start + frames * 2, 0);
		let (data, len) = packet.map(|p| (p.as_ptr(), p.len() as i32)).unwrap_or((std::ptr::null(), 0));
		// SAFETY: `out` has room for `frames` stereo frames from `start`; a null packet asks for concealment.
		let got = unsafe { opus_decode(self.state, data, len, out[start..].as_mut_ptr(), frames as i32, 0) };
		if got <= 0 {
			out.truncate(start);
			return false;
		}
		out.truncate(start + got as usize * 2);
		if packet.is_some() {
			self.last_frames = got as usize;
		}
		true
	}

	#[cfg(not(target_os = "freebsd"))]
	pub fn decode(&mut self, _packet: Option<&[u8]>, _out: &mut Vec<i16>) -> bool {
		let _ = self.last_frames;
		false
	}
}

#[cfg(target_os = "freebsd")]
impl Drop for Decoder {
	fn drop(&mut self) {
		// SAFETY: created by opus_decoder_create, destroyed once.
		unsafe { opus_decoder_destroy(self.state) };
	}
}
