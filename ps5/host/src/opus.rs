//! Opus to PCM for the app's sound, when a host cannot send uncompressed audio. The decoder is libopus, linked
//! into the console payload (`ps5sys/build-opus.sh`); on other systems there is none and [`Decoder::new`] says so.
//!
//! Surround (5.1 / 7.1) comes as Opus mapping family 1 (Vorbis channel order) multistream packets: a
//! [`Surround`] decodes them and lays them out for the console's 8-channel port. A host asked for surround may
//! still send stereo (its output has two channels, or it is a host that never sends more), and nothing says so:
//! [`Surround`] keeps a stereo decoder for those packets and, after [`GIVE_UP_AFTER`] of them in a row, takes
//! the stream as stereo.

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
	fn opus_multistream_decoder_create(
		sample_rate: i32,
		channels: i32,
		streams: i32,
		coupled_streams: i32,
		mapping: *const u8,
		error: *mut i32,
	) -> *mut std::ffi::c_void;
	fn opus_multistream_decode(state: *mut std::ffi::c_void, data: *const u8, len: i32, pcm: *mut i16, frame_size: i32, decode_fec: i32) -> i32;
	fn opus_multistream_decoder_destroy(state: *mut std::ffi::c_void);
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

// --- surround --------------------------------------------------------------------------------------------------

/// Channels of the console's surround port, in its order: L, R, C, LFE, Ls, Rs, Lb, Rb.
pub const PORT_CHANNELS: usize = 8;

/// Mapping family 1's standard layout for `channels` (6 = 5.1, 8 = 7.1): streams, coupled streams and the
/// channel mapping (RFC 7845 5.1.1.2, as libopus's encoder makes it).
pub fn family1_layout(channels: usize) -> Option<(u8, u8, &'static [u8])> {
	match channels {
		6 => Some((4, 2, &[0, 4, 1, 2, 3, 5])),
		8 => Some((5, 3, &[0, 6, 1, 2, 3, 4, 5, 7])),
		_ => None,
	}
}

/// Where each decoded channel (Vorbis order) goes in the console's 8-channel frame, for 5.1 (6) and 7.1 (8).
/// 5.1 = FL, FC, FR, RL, RR, LFE: its rear pair goes to the side outputs (Ls / Rs); Lb / Rb stay silent.
/// 7.1 = FL, FC, FR, SL, SR, RL, RR, LFE.
fn vorbis_to_port(channels: usize) -> Option<&'static [usize]> {
	match channels {
		6 => Some(&[0, 2, 1, 4, 5, 3]),
		8 => Some(&[0, 2, 1, 4, 5, 6, 7, 3]),
		_ => None,
	}
}

/// Appends `pcm` (interleaved, `channels` per frame, Vorbis order) to `out` as 8-channel frames in the port's
/// order. False (nothing appended) for a channel count other than 6 or 8.
pub fn reorder_to_port(pcm: &[i16], channels: usize, out: &mut Vec<i16>) -> bool {
	let Some(to) = vorbis_to_port(channels) else { return false };
	for frame in pcm.chunks_exact(channels) {
		let mut o = [0i16; PORT_CHANNELS];
		for (sample, at) in frame.iter().zip(to) {
			o[*at] = *sample;
		}
		out.extend_from_slice(&o);
	}
	true
}

/// Appends interleaved stereo `pcm` to `out` as 8-channel frames (left and right in the first two, the rest
/// silent).
pub fn stereo_to_port(pcm: &[i16], out: &mut Vec<i16>) {
	for frame in pcm.chunks_exact(2) {
		out.extend_from_slice(&[frame[0], frame[1], 0, 0, 0, 0, 0, 0]);
	}
}

/// Packets in a row that did not decode as multistream (and did as stereo) before the stream counts as stereo.
pub const GIVE_UP_AFTER: u32 = 8;

/// Whether a stream asked for in surround really is: counts the packets that only decode as stereo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fallback {
	in_a_row: u32,
	stereo: bool,
}

impl Fallback {
	/// The stream is taken as stereo: packets go to the stereo decoder only.
	pub fn is_stereo(&self) -> bool {
		self.stereo
	}

	/// A packet's multistream decode worked (true) or not; true when the stream has just been taken as stereo.
	pub fn on_packet(&mut self, multistream_ok: bool) -> bool {
		if multistream_ok {
			self.in_a_row = 0;
			return false;
		}
		self.in_a_row += 1;
		if !self.stereo && self.in_a_row >= GIVE_UP_AFTER {
			self.stereo = true;
			return true;
		}
		false
	}

	/// The stream starts over (a new request): try surround again.
	pub fn reset(&mut self) {
		*self = Fallback::default();
	}
}

/// What one packet decoded to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoded {
	/// Nothing.
	Nothing,
	/// 8-channel frames in the port's order.
	Port,
	/// Interleaved stereo (the stream was taken as stereo).
	Stereo,
}

/// 48 kHz multistream decoder (mapping family 1, 5.1 or 7.1) with a stereo decoder for hosts that send stereo.
pub struct Surround {
	#[cfg(target_os = "freebsd")]
	state: *mut std::ffi::c_void,
	channels: usize,
	stereo: Decoder,
	pub fallback: Fallback,
	last_frames: usize,
	pcm: Vec<i16>,
}

// SAFETY: the state is only touched through `&mut self`.
#[cfg(target_os = "freebsd")]
unsafe impl Send for Surround {}

impl Surround {
	/// `channels`: 6 (5.1) or 8 (7.1).
	#[cfg(target_os = "freebsd")]
	pub fn new(channels: usize) -> Option<Surround> {
		let (streams, coupled, mapping) = family1_layout(channels)?;
		let stereo = Decoder::new()?;
		let mut error = 0;
		// SAFETY: plain C constructor; `mapping` has `channels` entries; a null result is handled.
		let state = unsafe {
			opus_multistream_decoder_create(48_000, channels as i32, streams as i32, coupled as i32, mapping.as_ptr(), &mut error)
		};
		(!state.is_null() && error == 0).then_some(Surround {
			state,
			channels,
			stereo,
			fallback: Fallback::default(),
			last_frames: 480,
			pcm: Vec::new(),
		})
	}

	#[cfg(not(target_os = "freebsd"))]
	pub fn new(_channels: usize) -> Option<Surround> {
		None
	}

	pub fn channels(&self) -> usize {
		self.channels
	}

	#[cfg(target_os = "freebsd")]
	fn decode_multistream(&mut self, packet: Option<&[u8]>) -> bool {
		let frames = if packet.is_some() { MAX_FRAMES } else { self.last_frames };
		self.pcm.clear();
		self.pcm.resize(frames * self.channels, 0);
		let (data, len) = packet.map(|p| (p.as_ptr(), p.len() as i32)).unwrap_or((std::ptr::null(), 0));
		// SAFETY: `pcm` has room for `frames` frames of `channels`; a null packet asks for concealment.
		let got = unsafe { opus_multistream_decode(self.state, data, len, self.pcm.as_mut_ptr(), frames as i32, 0) };
		if got <= 0 {
			self.pcm.clear();
			return false;
		}
		self.pcm.truncate(got as usize * self.channels);
		if packet.is_some() {
			self.last_frames = got as usize;
		}
		true
	}

	#[cfg(not(target_os = "freebsd"))]
	fn decode_multistream(&mut self, _packet: Option<&[u8]>) -> bool {
		let _ = (self.last_frames, &self.pcm);
		false
	}

	/// Decodes one packet (`None` conceals a lost one) and appends it to `out`: as 8-channel port frames, or as
	/// stereo once the stream counts as stereo (see [`Decoded`]). A packet that is not multistream is decoded as
	/// stereo and laid out on the port's first two channels.
	pub fn decode(&mut self, packet: Option<&[u8]>, out: &mut Vec<i16>) -> Decoded {
		if self.fallback.is_stereo() {
			return if self.stereo.decode(packet, out) { Decoded::Stereo } else { Decoded::Nothing };
		}
		if self.decode_multistream(packet) {
			if packet.is_some() {
				self.fallback.on_packet(true);
			}
			let pcm = std::mem::take(&mut self.pcm);
			reorder_to_port(&pcm, self.channels, out);
			self.pcm = pcm;
			return Decoded::Port;
		}
		let mut two = Vec::new();
		if !self.stereo.decode(packet, &mut two) {
			return Decoded::Nothing;
		}
		if packet.is_some() && self.fallback.on_packet(false) {
			log!("stream: the host sends stereo, not the {} channels asked for: playing stereo", self.channels);
			out.extend_from_slice(&two);
			return Decoded::Stereo;
		}
		stereo_to_port(&two, out);
		Decoded::Port
	}
}

#[cfg(target_os = "freebsd")]
impl Drop for Surround {
	fn drop(&mut self) {
		// SAFETY: created by opus_multistream_decoder_create, destroyed once.
		unsafe { opus_multistream_decoder_destroy(self.state) };
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn five_one_goes_to_the_ports_order() {
		// Vorbis 5.1: FL, FC, FR, RL, RR, LFE.
		let mut out = Vec::new();
		assert!(reorder_to_port(&[1, 2, 3, 4, 5, 6, 11, 12, 13, 14, 15, 16], 6, &mut out));
		// Port: L, R, C, LFE, Ls, Rs, Lb, Rb (the rear pair on the sides, the backs silent).
		assert_eq!(out, [1, 3, 2, 6, 4, 5, 0, 0, 11, 13, 12, 16, 14, 15, 0, 0]);
	}

	#[test]
	fn seven_one_goes_to_the_ports_order() {
		// Vorbis 7.1: FL, FC, FR, SL, SR, RL, RR, LFE.
		let mut out = Vec::new();
		assert!(reorder_to_port(&[1, 2, 3, 4, 5, 6, 7, 8], 8, &mut out));
		assert_eq!(out, [1, 3, 2, 8, 4, 5, 6, 7]);
	}

	#[test]
	fn other_channel_counts_are_refused() {
		let mut out = Vec::new();
		assert!(!reorder_to_port(&[1, 2], 2, &mut out));
		assert!(!reorder_to_port(&[1, 2, 3, 4], 4, &mut out));
		assert!(out.is_empty());
		assert!(family1_layout(2).is_none());
	}

	#[test]
	fn the_layouts_are_family_ones() {
		let (streams, coupled, mapping) = family1_layout(6).unwrap();
		assert_eq!((streams, coupled, mapping), (4, 2, &[0u8, 4, 1, 2, 3, 5][..]));
		let (streams, coupled, mapping) = family1_layout(8).unwrap();
		assert_eq!((streams, coupled, mapping), (5, 3, &[0u8, 6, 1, 2, 3, 4, 5, 7][..]));
		// Every mapping index names a decoded stream channel: coupled streams give two, the others one.
		for ch in [6, 8] {
			let (s, c, m) = family1_layout(ch).unwrap();
			assert!(m.iter().all(|i| (*i as usize) < (s + c) as usize));
		}
	}

	#[test]
	fn stereo_takes_the_first_two_channels() {
		let mut out = Vec::new();
		stereo_to_port(&[7, -7, 9, -9], &mut out);
		assert_eq!(out, [7, -7, 0, 0, 0, 0, 0, 0, 9, -9, 0, 0, 0, 0, 0, 0]);
	}

	#[test]
	fn a_stereo_host_is_taken_as_stereo_after_a_run_of_failures() {
		let mut f = Fallback::default();
		for _ in 0..GIVE_UP_AFTER - 1 {
			assert!(!f.on_packet(false));
		}
		assert!(!f.is_stereo());
		// A packet that decodes as surround starts the count again.
		assert!(!f.on_packet(true));
		for _ in 0..GIVE_UP_AFTER - 1 {
			assert!(!f.on_packet(false));
		}
		assert!(f.on_packet(false), "said once");
		assert!(f.is_stereo());
		assert!(!f.on_packet(false), "only once");
		f.reset();
		assert!(!f.is_stereo());
	}
}
