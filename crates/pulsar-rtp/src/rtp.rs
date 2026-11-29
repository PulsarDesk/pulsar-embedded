//! RTP fixed-header helpers shared by the packetizers and depacketizers.

use crate::RTP_HEADER_LEN;

/// The fields of an RTP fixed header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
	pub marker: bool,
	pub payload_type: u8,
	pub seq: u16,
	pub timestamp: u32,
	pub ssrc: u32,
}

impl Header {
	/// Parse the fixed header of an RTP v2 datagram. `None` when it is too short or not v2.
	pub fn parse(pkt: &[u8]) -> Option<Self> {
		if pkt.len() < RTP_HEADER_LEN || pkt[0] >> 6 != 2 {
			return None;
		}
		Some(Self {
			marker: pkt[1] & 0x80 != 0,
			payload_type: pkt[1] & 0x7f,
			seq: u16::from_be_bytes([pkt[2], pkt[3]]),
			timestamp: u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]),
			ssrc: u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]),
		})
	}

	/// Append the 12-byte header: V=2, no padding, no extension, no CSRC.
	pub fn write(&self, out: &mut Vec<u8>) {
		out.push(0x80);
		out.push(self.payload_type & 0x7f | if self.marker { 0x80 } else { 0 });
		out.extend_from_slice(&self.seq.to_be_bytes());
		out.extend_from_slice(&self.timestamp.to_be_bytes());
		out.extend_from_slice(&self.ssrc.to_be_bytes());
	}
}

/// The sequence number of an RTP datagram (`None` if too short).
pub fn seq(pkt: &[u8]) -> Option<u16> {
	(pkt.len() >= 4).then(|| u16::from_be_bytes([pkt[2], pkt[3]]))
}

/// The timestamp of an RTP datagram (`None` if too short).
pub fn timestamp(pkt: &[u8]) -> Option<u32> {
	(pkt.len() >= 8).then(|| u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]))
}

/// The RTP payload: past the 12-byte header, the CSRC list and a header extension, minus any
/// padding. `None` if the packet is malformed, not RTP v2, or has no payload.
///
/// Strict on purpose: one structurally invalid "Opus packet" is a fatal error in some
/// decoders, so padding is stripped and non-RTP datagrams are rejected.
pub fn payload(pkt: &[u8]) -> Option<&[u8]> {
	if pkt.len() < RTP_HEADER_LEN || pkt[0] >> 6 != 2 {
		return None;
	}
	let cc = (pkt[0] & 0x0F) as usize;
	let ext = pkt[0] & 0x10 != 0;
	let mut off = RTP_HEADER_LEN + cc * 4;
	if ext {
		if pkt.len() < off + 4 {
			return None;
		}
		let words = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]) as usize;
		off += 4 + words * 4;
	}
	// Padding (P bit): the last byte is the pad count, including itself.
	let mut end = pkt.len();
	if pkt[0] & 0x20 != 0 {
		let pad = pkt[end - 1] as usize;
		if pad == 0 || pad > end.saturating_sub(off) {
			return None;
		}
		end -= pad;
	}
	if end <= off {
		return None;
	}
	Some(&pkt[off..end])
}

/// A random 32-bit value from std alone (`RandomState` is seeded per process and instance):
/// SSRCs and starting sequence numbers need to be unpredictable enough to tell two streams
/// apart, not cryptographically strong.
pub fn random_u32() -> u32 {
	use std::hash::{BuildHasher, Hasher};
	let mut h = std::collections::hash_map::RandomState::new().build_hasher();
	h.write_u128(
		std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.map(|d| d.as_nanos())
			.unwrap_or(0),
	);
	let v = h.finish();
	(v ^ (v >> 32)) as u32
}

#[cfg(test)]
mod tests {
	use super::*;

	fn rtp(marker: bool, ts: u32, seq: u16, payload: &[u8]) -> Vec<u8> {
		let mut p = Vec::new();
		Header { marker, payload_type: 96, seq, timestamp: ts, ssrc: 7 }.write(&mut p);
		p.extend_from_slice(payload);
		p
	}

	#[test]
	fn header_round_trips() {
		let h = Header { marker: true, payload_type: 97, seq: 0xFFFE, timestamp: 0xDEAD_BEEF, ssrc: 0x0102_0304 };
		let mut v = Vec::new();
		h.write(&mut v);
		assert_eq!(v.len(), RTP_HEADER_LEN);
		assert_eq!(v[0], 0x80);
		assert_eq!(Header::parse(&v), Some(h));
		assert_eq!(seq(&v), Some(0xFFFE));
		assert_eq!(timestamp(&v), Some(0xDEAD_BEEF));
		assert_eq!(Header::parse(&v[..11]), None);
	}

	#[test]
	fn payload_strips_padding() {
		let mut p = rtp(true, 1, 1, &[0xAA, 0xBB, 0xCC]);
		p[0] |= 0x20;
		p.extend_from_slice(&[0x00, 0x02]);
		assert_eq!(payload(&p), Some(&[0xAA, 0xBB, 0xCC][..]));
	}

	#[test]
	fn payload_rejects_bad_padding_and_version() {
		let mut p = rtp(true, 1, 1, &[0xAA]);
		p[0] |= 0x20;
		p.push(200);
		assert_eq!(payload(&p), None);
		let mut z = rtp(true, 1, 1, &[0xAA]);
		z[0] |= 0x20;
		z.push(0);
		assert_eq!(payload(&z), None);
		let mut v = rtp(true, 1, 1, &[0xAA]);
		v[0] &= 0x3F;
		assert_eq!(payload(&v), None);
		assert_eq!(payload(&rtp(true, 1, 1, &[])), None);
	}

	#[test]
	fn random_values_differ() {
		let a: Vec<u32> = (0..8).map(|_| random_u32()).collect();
		assert!(a.windows(2).any(|w| w[0] != w[1]));
	}
}
