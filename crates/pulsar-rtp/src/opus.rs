//! Audio RTP: ready-made Opus packets ↔ RTP datagrams (RFC 7587), as the Pulsar desktop host
//! sends them (`pulsar-desktop/src-tauri/src/host/handlers/opus_rtp.rs`): payload type 97,
//! 48 kHz clock, one Opus packet per datagram, timestamp advancing by the packet's samples
//! (480 for the hosts' 10 ms frames), random starting sequence / timestamp / SSRC, marker on the
//! first packet of a stream only. No padding, no extension.
//!
//! There is no codec here: a host hands in encoded packets (the PS5 encodes Opus in hardware),
//! a client hands the payload to its decoder. Reordering, parity repair and loss reporting on
//! the client are `pulsar_core::audio::AudioRepair`'s job; this module only frames and parses.

use crate::rtp::{self, random_u32, Header};
use crate::{L16_PAYLOAD_TYPE, OPUS_FRAME_SAMPLES, OPUS_PAYLOAD_TYPE, RTP_HEADER_LEN};

/// Samples per channel of the hosts' uncompressed (L16) packets: 5 ms at 48 kHz. One packet
/// is 240 stereo frames = 960 bytes of big-endian signed 16-bit samples, left then right.
pub const L16_FRAME_SAMPLES: u32 = 240;

/// Host side: wraps audio packets in RTP — Opus (payload type 97), or uncompressed L16
/// (payload type 98, [`OpusPacketizer::l16`]).
#[derive(Clone, Debug)]
pub struct OpusPacketizer {
	seq: u16,
	ts: u32,
	ssrc: u32,
	marker: bool,
	payload_type: u8,
}

impl Default for OpusPacketizer {
	fn default() -> Self {
		Self::new()
	}
}

impl OpusPacketizer {
	/// Random starting sequence, timestamp and SSRC, as RFC 3550 asks.
	pub fn new() -> Self {
		Self::with_ids(random_u32(), random_u32() as u16, random_u32())
	}

	/// Chosen identifiers (tests).
	pub fn with_ids(ssrc: u32, first_seq: u16, first_ts: u32) -> Self {
		Self { seq: first_seq, ts: first_ts, ssrc, marker: true, payload_type: OPUS_PAYLOAD_TYPE }
	}

	/// The same framing for uncompressed audio (`AudioQuality::Raw`): payload type 98, the
	/// payload is big-endian signed 16-bit interleaved stereo, [`L16_FRAME_SAMPLES`] per packet.
	pub fn l16() -> Self {
		Self { payload_type: L16_PAYLOAD_TYPE, ..Self::new() }
	}

	pub fn payload_type(&self) -> u8 {
		self.payload_type
	}

	pub fn ssrc(&self) -> u32 {
		self.ssrc
	}

	/// One Opus packet of `samples` samples per channel (480 = 10 ms at 48 kHz) → one RTP
	/// datagram, written into `out` (cleared first).
	pub fn packetize_into(&mut self, opus: &[u8], samples: u32, out: &mut Vec<u8>) {
		out.clear();
		out.reserve(RTP_HEADER_LEN + opus.len());
		Header { marker: self.marker, payload_type: self.payload_type, seq: self.seq, timestamp: self.ts, ssrc: self.ssrc }
			.write(out);
		out.extend_from_slice(opus);
		self.marker = false;
		self.seq = self.seq.wrapping_add(1);
		self.ts = self.ts.wrapping_add(samples);
	}

	/// [`packetize_into`](Self::packetize_into) for a 10 ms packet, returning the datagram.
	pub fn packetize(&mut self, opus: &[u8]) -> Vec<u8> {
		let mut v = Vec::new();
		self.packetize_into(opus, OPUS_FRAME_SAMPLES, &mut v);
		v
	}

	/// Account for packets that were captured but not sent (a gap in the source): the
	/// timestamp moves on, the sequence does not, so the receiver sees silence, not loss.
	pub fn skip(&mut self, samples: u32) {
		self.ts = self.ts.wrapping_add(samples);
	}
}

/// One parsed audio RTP datagram (borrowed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioPacket<'a> {
	pub seq: u16,
	/// 48 kHz sample clock.
	pub timestamp: u32,
	/// 97 = Opus, 98 = L16 (big-endian interleaved stereo PCM).
	pub payload_type: u8,
	pub ssrc: u32,
	pub marker: bool,
	/// The codec payload (padding stripped): one Opus packet, or the L16 samples.
	pub payload: &'a [u8],
}

/// Client side: parse one audio RTP datagram (the body of a `TAG_AUDIO` session payload).
/// `None` for anything that is not RTP v2 with a payload — never hand such a datagram to an
/// Opus decoder.
pub fn parse_audio(rtp_pkt: &[u8]) -> Option<AudioPacket<'_>> {
	let h = Header::parse(rtp_pkt)?;
	let payload = rtp::payload(rtp_pkt)?;
	Some(AudioPacket {
		seq: h.seq,
		timestamp: h.timestamp,
		payload_type: h.payload_type,
		ssrc: h.ssrc,
		marker: h.marker,
		payload,
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::L16_PAYLOAD_TYPE;

	#[test]
	fn opus_packets_round_trip_with_the_hosts_header() {
		let mut p = OpusPacketizer::with_ids(0x11223344, 65535, u32::MAX - 100);
		let a = p.packetize(&[0xFC, 1, 2, 3]);
		let b = p.packetize(&[0xFC, 9]);
		assert_eq!(a[0], 0x80);
		assert_eq!(a[1], 0x80 | 97, "marker on the first packet");
		assert_eq!(b[1], 97);
		let pa = parse_audio(&a).unwrap();
		let pb = parse_audio(&b).unwrap();
		assert_eq!((pa.seq, pb.seq), (65535, 0));
		assert_eq!(pb.timestamp.wrapping_sub(pa.timestamp), 480, "10 ms at 48 kHz");
		assert_eq!(pa.payload, &[0xFC, 1, 2, 3]);
		assert_eq!(pb.payload, &[0xFC, 9]);
		assert_eq!((pa.ssrc, pa.payload_type, pa.marker), (0x11223344, OPUS_PAYLOAD_TYPE, true));
	}

	#[test]
	fn junk_is_not_audio() {
		assert!(parse_audio(&[1, 2, 3]).is_none());
		let mut p = OpusPacketizer::with_ids(1, 1, 1);
		let mut d = p.packetize(&[1, 2]);
		d[0] = 0x40; // not RTP v2
		assert!(parse_audio(&d).is_none());
		assert!(parse_audio(&p.packetize(&[])).is_none(), "empty payload");
		let mut l16 = p.packetize(&[0, 1, 0, 2]);
		l16[1] = L16_PAYLOAD_TYPE;
		assert_eq!(parse_audio(&l16).unwrap().payload_type, 98);
	}

	#[test]
	fn l16_packets_carry_payload_type_98() {
		let mut p = OpusPacketizer::l16();
		assert_eq!(p.payload_type(), L16_PAYLOAD_TYPE);
		let pcm = vec![0x12u8; L16_FRAME_SAMPLES as usize * 4];
		let mut a = Vec::new();
		let mut b = Vec::new();
		p.packetize_into(&pcm, L16_FRAME_SAMPLES, &mut a);
		p.packetize_into(&pcm, L16_FRAME_SAMPLES, &mut b);
		let (pa, pb) = (parse_audio(&a).unwrap(), parse_audio(&b).unwrap());
		assert_eq!(pa.payload_type, 98);
		assert_eq!(pa.payload.len(), 960);
		assert_eq!(pb.timestamp.wrapping_sub(pa.timestamp), 240, "5 ms at 48 kHz");
	}

	#[test]
	fn skip_moves_the_clock_only() {
		let mut p = OpusPacketizer::with_ids(1, 10, 1000);
		let a = p.packetize(&[1]);
		p.skip(960);
		let b = p.packetize(&[1]);
		let (pa, pb) = (parse_audio(&a).unwrap(), parse_audio(&b).unwrap());
		assert_eq!(pb.seq, pa.seq + 1);
		assert_eq!(pb.timestamp - pa.timestamp, 480 + 960);
	}
}
