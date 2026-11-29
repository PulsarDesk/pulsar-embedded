//! Video RTP packetizer: one Annex-B access unit (H.264 / H.265) or one AV1 temporal unit →
//! RTP datagrams, byte-compatible with the Pulsar desktop host's native sender.
//!
//! Adapted from `pulsar-desktop/crates/pulsar-capture/src/rtp.rs` (same project,
//! GPL-3.0-or-later): the same header, the same single-NAL / FU-A / HEVC FU / AV1 framing and
//! size budgets, the same per-frame send log for reference-frame invalidation. What is left out
//! is the socket and the pacing — a caller gets the datagrams and sends them itself (a Pulsar
//! host wraps each in a `TAG_VIDEO` session payload and paces the wire in its forwarder).
//!
//! Wire contract (what the clients parse):
//!
//! * RTP header — 12 bytes, V=2, no padding, no extension, no CSRC; payload type 96; sequence,
//!   timestamp (90 kHz) and SSRC big-endian. The timestamp is constant across every packet of
//!   one access unit; the marker bit is set on the LAST packet of the access unit.
//! * Single NAL packet (NAL ≤ MTU − 12): the payload IS the NAL.
//! * H.264 FU-A (type 28): `[FU indicator][FU header][fragment]`, indicator =
//!   `(hdr & 0xE0) | 28`, FU header = `S<<7 | E<<6 | (hdr & 0x1F)`; the NAL header byte itself
//!   is not resent.
//! * H.265 FU (type 49): `[PayloadHdr 2 bytes][FU header][fragment]`, PayloadHdr = the NAL's
//!   2-byte header with `nal_unit_type` replaced by 49, FU header = `S<<7 | E<<6 | type`; the
//!   two NAL header bytes are not resent.
//! * AV1: aggregation header `0x00` (W=0), then one LEB128-length-prefixed chunk of the
//!   temporal unit per packet.
//!
//! Every NAL becomes its own packet(s), in stream order — parameter sets and SEI NALs (the RFI
//! recovery tag among them) travel as their own single-NAL packets in front of the slice.

use std::collections::VecDeque;

use crate::annexb::nals;
use crate::rtp::{random_u32, Header};
use crate::{Codec, RTP_HEADER_LEN, RTP_MAX_PACKET, VIDEO_PAYLOAD_TYPE};

/// FU-A NAL unit type (RFC 6184 §5.8) — H.264.
const NAL_FU_A: u8 = 28;
/// HEVC fragmentation-unit NAL unit type (RFC 7798 §4.4.3).
const HEVC_NAL_FU: u8 = 49;

/// Frames kept in the send log (~4 s at 60 fps — far beyond any useful invalidation depth).
const SENT_LOG_LEN: usize = 256;

/// One access unit that went out: its RTP timestamp, the sequence numbers it used (inclusive,
/// wrapping) and the caller's tag for it (a host passes its encoder's frame number).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SentFrame {
	pub rtp_ts: u32,
	pub first_seq: u16,
	pub last_seq: u16,
	pub tag: u64,
}

/// An RTP video sender's state: the rolling sequence number, the SSRC and the send log.
pub struct VideoPacketizer {
	codec: Codec,
	ssrc: u32,
	seq: u16,
	mtu: usize,
	/// What went out, per access unit, oldest first.
	sent: VecDeque<SentFrame>,
}

impl VideoPacketizer {
	/// A packetizer with a random non-zero SSRC and a random starting sequence number
	/// (RFC 3550 §5.1).
	pub fn new(codec: Codec) -> Self {
		let ssrc = loop {
			let s = random_u32();
			if s != 0 {
				break s;
			}
		};
		Self::with_ids(codec, ssrc, random_u32() as u16)
	}

	/// A packetizer with a chosen SSRC and first sequence number (tests; a host restarting its
	/// stream at a known distance from the old one).
	pub fn with_ids(codec: Codec, ssrc: u32, first_seq: u16) -> Self {
		Self { codec, ssrc, seq: first_seq, mtu: RTP_MAX_PACKET, sent: VecDeque::with_capacity(SENT_LOG_LEN) }
	}

	pub fn codec(&self) -> Codec {
		self.codec
	}

	pub fn ssrc(&self) -> u32 {
		self.ssrc
	}

	/// The sequence number the next packet will carry.
	pub fn next_seq(&self) -> u16 {
		self.seq
	}

	/// Packetize one access unit, calling `emit` with each RTP datagram in send order. `ts_90k`
	/// is the frame's 90 kHz timestamp; `tag` is recorded in the send log. Returns the number
	/// of packets (0 for an access unit without a NAL).
	pub fn packetize_with(&mut self, au: &[u8], ts_90k: u32, tag: u64, mut emit: impl FnMut(&[u8])) -> usize {
		let first = self.seq;
		let mut buf = Vec::with_capacity(self.mtu);
		let n = if self.codec == Codec::Av1 {
			self.av1_tu(au, ts_90k, &mut buf, &mut emit)
		} else {
			self.nal_au(au, ts_90k, &mut buf, &mut emit)
		};
		if n > 0 {
			if self.sent.len() >= SENT_LOG_LEN {
				self.sent.pop_front();
			}
			self.sent.push_back(SentFrame { rtp_ts: ts_90k, first_seq: first, last_seq: self.seq.wrapping_sub(1), tag });
		}
		n
	}

	/// [`packetize_with`](Self::packetize_with), appending the datagrams to `out`.
	pub fn packetize(&mut self, au: &[u8], ts_90k: u32, tag: u64, out: &mut Vec<Vec<u8>>) -> usize {
		self.packetize_with(au, ts_90k, tag, |p| out.push(p.to_vec()))
	}

	/// The logged frames whose packets overlap the sequence range `first..=last` (wrapping),
	/// oldest first. Reference-frame invalidation maps a client's lost range to frames with it.
	pub fn frames_in_seq_range(&self, first: u16, last: u16) -> Vec<SentFrame> {
		let within = |x: u16, lo: u16, hi: u16| x.wrapping_sub(lo) <= hi.wrapping_sub(lo);
		self.sent
			.iter()
			.filter(|f| within(first, f.first_seq, f.last_seq) || within(f.first_seq, first, last))
			.copied()
			.collect()
	}

	/// The newest logged frame.
	pub fn last_frame(&self) -> Option<SentFrame> {
		self.sent.back().copied()
	}

	fn header(&mut self, buf: &mut Vec<u8>, ts: u32, marker: bool) {
		buf.clear();
		Header { marker, payload_type: VIDEO_PAYLOAD_TYPE, seq: self.seq, timestamp: ts, ssrc: self.ssrc }.write(buf);
		self.seq = self.seq.wrapping_add(1);
	}

	fn nal_au(&mut self, au: &[u8], ts: u32, buf: &mut Vec<u8>, emit: &mut impl FnMut(&[u8])) -> usize {
		let max_single = self.mtu - RTP_HEADER_LEN;
		let mut sent = 0;
		let mut it = nals(au).peekable();
		while let Some(nal) = it.next() {
			let last_nal = it.peek().is_none();
			if nal.len() <= max_single {
				// Single NAL: the payload is the NAL verbatim.
				self.header(buf, ts, last_nal);
				buf.extend_from_slice(nal);
				emit(buf);
				sent += 1;
			} else if self.codec == Codec::H265 && nal.len() >= 2 {
				sent += self.fu_hevc(nal, ts, last_nal, buf, emit);
			} else {
				sent += self.fu_a(nal, ts, last_nal, buf, emit);
			}
		}
		sent
	}

	/// FU-A fragment one H.264 NAL that exceeds the MTU.
	fn fu_a(&mut self, nal: &[u8], ts: u32, last_nal: bool, buf: &mut Vec<u8>, emit: &mut impl FnMut(&[u8])) -> usize {
		let budget = self.mtu - RTP_HEADER_LEN - 2;
		let hdr = nal[0];
		let indicator = (hdr & 0xE0) | NAL_FU_A; // F + NRI + type 28
		let nal_type = hdr & 0x1F;
		let body = &nal[1..]; // the NAL header byte is not resent
		let (mut off, mut sent) = (0, 0);
		while off < body.len() {
			let end = (off + budget).min(body.len());
			let mut fu = nal_type;
			if off == 0 {
				fu |= 0x80; // S
			}
			if end == body.len() {
				fu |= 0x40; // E
			}
			// Marker only on the last packet of the access unit.
			self.header(buf, ts, last_nal && end == body.len());
			buf.push(indicator);
			buf.push(fu);
			buf.extend_from_slice(&body[off..end]);
			emit(buf);
			off = end;
			sent += 1;
		}
		sent
	}

	/// FU fragment one H.265 NAL that exceeds the MTU (RFC 7798 §4.4.3).
	fn fu_hevc(&mut self, nal: &[u8], ts: u32, last_nal: bool, buf: &mut Vec<u8>, emit: &mut impl FnMut(&[u8])) -> usize {
		let budget = self.mtu - RTP_HEADER_LEN - 3;
		let (b0, b1) = (nal[0], nal[1]);
		let orig_type = (b0 >> 1) & 0x3F;
		// PayloadHdr = the original 2-byte header with nal_unit_type replaced by 49: keep the
		// forbidden bit + the layer-id MSB of byte 0 and all of byte 1 (layer id + tid).
		let ph0 = (b0 & 0x81) | (HEVC_NAL_FU << 1);
		let body = &nal[2..]; // the 2 NAL header bytes are not resent
		let (mut off, mut sent) = (0, 0);
		while off < body.len() {
			let end = (off + budget).min(body.len());
			let mut fu = orig_type;
			if off == 0 {
				fu |= 0x80; // S
			}
			if end == body.len() {
				fu |= 0x40; // E
			}
			self.header(buf, ts, last_nal && end == body.len());
			buf.push(ph0);
			buf.push(b1);
			buf.push(fu);
			buf.extend_from_slice(&body[off..end]);
			emit(buf);
			off = end;
			sent += 1;
		}
		sent
	}

	/// One AV1 temporal unit (a low-overhead OBU stream, no start codes): MTU-sized chunks,
	/// each one length-prefixed element under a `W=0` aggregation header. Both Pulsar client
	/// depacketizers rebuild a `W=0` stream by concatenation, and an all-zero header is the
	/// only one they read alike.
	fn av1_tu(&mut self, tu: &[u8], ts: u32, buf: &mut Vec<u8>, emit: &mut impl FnMut(&[u8])) -> usize {
		// 1 byte aggregation header + up to 2 bytes of LEB128 length (a chunk is < 16384).
		let budget = self.mtu - RTP_HEADER_LEN - 1 - 2;
		let (mut off, mut sent) = (0, 0);
		while off < tu.len() {
			let end = (off + budget).min(tu.len());
			self.header(buf, ts, end == tu.len());
			buf.push(0x00);
			write_leb128(buf, end - off);
			buf.extend_from_slice(&tu[off..end]);
			emit(buf);
			off = end;
			sent += 1;
		}
		sent
	}
}

/// Append `value` as an unsigned LEB128 integer (AV1 spec §4.10.5).
fn write_leb128(buf: &mut Vec<u8>, mut value: usize) {
	loop {
		let mut byte = (value & 0x7f) as u8;
		value >>= 7;
		if value != 0 {
			byte |= 0x80;
		}
		buf.push(byte);
		if value == 0 {
			break;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::depacketizer::Depacketizer;

	fn annexb_nal(first: &[u8], body_len: usize) -> Vec<u8> {
		let mut v = vec![0, 0, 0, 1];
		v.extend_from_slice(first);
		v.extend((0..body_len).map(|i| (i % 251) as u8 | 1));
		v
	}

	fn hdr(p: &[u8]) -> Header {
		Header::parse(p).unwrap()
	}

	#[test]
	fn small_nal_is_one_single_nal_packet() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 0xAABBCCDD, 65535);
		let au = annexb_nal(&[0x65], 100);
		let mut out = Vec::new();
		assert_eq!(p.packetize(&au, 9000, 7, &mut out), 1);
		let h = hdr(&out[0]);
		assert!(h.marker);
		assert_eq!((h.payload_type, h.seq, h.timestamp, h.ssrc), (96, 65535, 9000, 0xAABBCCDD));
		assert_eq!(out[0][0], 0x80);
		assert_eq!(&out[0][12..], &au[4..]);
		assert_eq!(p.next_seq(), 0, "sequence wraps");
		assert_eq!(p.last_frame(), Some(SentFrame { rtp_ts: 9000, first_seq: 65535, last_seq: 65535, tag: 7 }));
	}

	#[test]
	fn large_h264_nal_fragments_as_fu_a_within_the_mtu() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 100);
		let au = annexb_nal(&[0x65], 5000);
		let mut out = Vec::new();
		let n = p.packetize(&au, 1, 0, &mut out);
		assert_eq!(n, 5, "5000 body bytes at 1122 per fragment");
		for (i, pkt) in out.iter().enumerate() {
			assert!(pkt.len() <= RTP_MAX_PACKET);
			let h = hdr(pkt);
			assert_eq!(h.seq, 100 + i as u16);
			assert_eq!(h.marker, i == n - 1, "marker on the last packet only");
			assert_eq!(pkt[12], 0x60 | 28, "FU indicator keeps NRI");
			assert_eq!(pkt[13] & 0x1F, 5, "FU header keeps the type");
			assert_eq!(pkt[13] & 0x80 != 0, i == 0, "S on the first fragment");
			assert_eq!(pkt[13] & 0x40 != 0, i == n - 1, "E on the last fragment");
		}
		assert_eq!(out[0].len(), RTP_MAX_PACKET);
	}

	#[test]
	fn large_hevc_nal_fragments_as_fu_and_keeps_layer_and_tid() {
		let mut p = VideoPacketizer::with_ids(Codec::H265, 1, 0);
		// type 19 (IDR_W_RADL), layer id 0, tid+1 = 1.
		let au = annexb_nal(&[19 << 1, 0x01], 3000);
		let mut out = Vec::new();
		let n = p.packetize(&au, 1, 0, &mut out);
		assert_eq!(n, 3);
		for (i, pkt) in out.iter().enumerate() {
			assert!(pkt.len() <= RTP_MAX_PACKET);
			assert_eq!((pkt[12] >> 1) & 0x3F, 49, "payload header type = FU");
			assert_eq!(pkt[13], 0x01, "tid kept");
			assert_eq!(pkt[14] & 0x3F, 19, "FU header carries the original type");
			assert_eq!(pkt[14] & 0x80 != 0, i == 0);
			assert_eq!(pkt[14] & 0x40 != 0, i == n - 1);
		}
	}

	#[test]
	fn every_nal_is_its_own_packet_and_the_marker_is_on_the_last() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 0);
		let mut au = annexb_nal(&[0x67], 20);
		au.extend(annexb_nal(&[0x68], 4));
		au.extend(annexb_nal(&[0x65], 2000));
		let mut out = Vec::new();
		assert_eq!(p.packetize(&au, 5, 0, &mut out), 4);
		let markers: Vec<bool> = out.iter().map(|p| hdr(p).marker).collect();
		assert_eq!(markers, vec![false, false, false, true]);
		assert_eq!(out[0][12] & 0x1F, 7);
		assert_eq!(out[1][12] & 0x1F, 8);
	}

	#[test]
	fn round_trips_through_the_depacketizer() {
		for codec in [Codec::H264, Codec::H265] {
			let mut p = VideoPacketizer::with_ids(codec, 9, 65530);
			let mut d = Depacketizer::new(codec);
			for (i, len) in [10usize, 1124, 1125, 4000, 70_000, 3].into_iter().enumerate() {
				let first: &[u8] = if codec == Codec::H264 { &[0x41] } else { &[1 << 1, 1] };
				let mut au = annexb_nal(first, len);
				if i == 0 {
					let ps: &[u8] = if codec == Codec::H264 { &[0x67] } else { &[33 << 1, 1] };
					let mut with_ps = annexb_nal(ps, 30);
					with_ps.extend(au);
					au = with_ps;
				}
				let mut out = Vec::new();
				p.packetize(&au, 1000 * (i as u32 + 1), i as u64, &mut out);
				let mut got = None;
				for pkt in &out {
					assert!(pkt.len() <= RTP_MAX_PACKET);
					if let Some(a) = d.push(pkt) {
						got = Some(a);
					}
				}
				assert_eq!(got.as_deref(), Some(&au[..]), "{codec:?} frame {i}");
				assert_eq!(d.au_ts(), 1000 * (i as u32 + 1));
				assert_eq!(d.au_keyframe(), i == 0);
			}
		}
	}

	#[test]
	fn av1_round_trips() {
		let mut p = VideoPacketizer::with_ids(Codec::Av1, 9, 0);
		let mut d = Depacketizer::new(Codec::Av1);
		// A temporal delimiter OBU (type 2, has_size, size 0) + a frame OBU with a size field.
		let mut tu = vec![0x12, 0x00];
		let body: Vec<u8> = (0..5000u32).map(|i| (i % 255) as u8).collect();
		tu.push(0x32); // OBU_FRAME, has_size
		write_leb128(&mut tu, body.len());
		tu.extend_from_slice(&body);
		let mut out = Vec::new();
		let n = p.packetize(&tu, 77, 0, &mut out);
		assert!(n > 1);
		let mut got = None;
		for pkt in &out {
			assert!(pkt.len() <= RTP_MAX_PACKET);
			if let Some(a) = d.push(pkt) {
				got = Some(a);
			}
		}
		assert_eq!(got.as_deref(), Some(&tu[..]));
		assert_eq!(p.packetize(&[], 78, 0, &mut out), 0);
	}

	#[test]
	fn send_log_maps_a_lost_range_to_its_frames() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 65530);
		let mut out = Vec::new();
		for i in 0..4u32 {
			// 3 packets per frame.
			p.packetize(&annexb_nal(&[0x41], 3000), i * 1500, 100 + i as u64, &mut out);
		}
		// Frames: 65530..=65532, 65533..=65535, 0..=2, 3..=5.
		let tags = |f: u16, l: u16| p.frames_in_seq_range(f, l).iter().map(|x| x.tag).collect::<Vec<_>>();
		assert_eq!(tags(65534, 65534), vec![101]);
		assert_eq!(tags(65535, 0), vec![101, 102]);
		assert_eq!(tags(2, 3), vec![102, 103]);
		assert_eq!(tags(6, 9), Vec::<u64>::new());
		assert_eq!(tags(65530, 5), vec![100, 101, 102, 103]);
	}
}
