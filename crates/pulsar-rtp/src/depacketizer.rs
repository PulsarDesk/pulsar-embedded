//! RTP video depacketizer (H.264 / H.265 / AV1) → decoder access units.
//!
//! Adapted from `pulsar-mobile/mobile/src/rtp.rs` (the Pulsar mobile client's depacketizer,
//! same project, GPL-3.0-or-later): same parsing and the same stale-timestamp guard; added
//! here: the keyframe / recovery-tag flags of each access unit, tracked per NAL.
//!
//! H.264/H.265: single NAL, STAP-A (H.264 agg) / AP (H.265 agg), FU-A (H.264 frag) / FU
//! (H.265 frag). DONL is assumed absent (Pulsar hosts never send it).
//!
//! AV1: the aomedia RTP format. The 1-byte aggregation header encodes Z (first OBU is a
//! continuation fragment), Y (last OBU is fragmented, continues in the next packet), W (count
//! of OBU elements; 0 = every element is length-prefixed) and N (new coded video sequence).
//! The reassembled output is the temporal unit's OBU bytes, no additional framing.
//!
//! Access-unit boundaries for all codecs: the RTP marker bit signals the last packet of a
//! frame; a defensive timestamp-change flush fires when the marker was lost.
//!
//! Feed it packets **in sequence order** (see [`crate::reorder::ReorderBuffer`]): it has no
//! reordering of its own, and a hole tears the access unit it lands in — the caller decides
//! what to do with that one ([`crate::receiver::VideoReceiver`] does).

use crate::Codec;

/// Annex-B start code prepended to every emitted H.264/H.265 NAL unit.
pub(crate) const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Reassembles RTP video payloads into whole access units.
///
/// - H.264/H.265: outputs an Annex-B byte stream (each NAL prefixed with `[0,0,0,1]`).
/// - AV1: outputs a raw OBU temporal-unit byte stream (concatenated whole OBUs as
///   produced by the encoder, no additional framing). Android `MediaCodec` with
///   `"video/av01"` accepts this directly.
pub struct Depacketizer {
	codec: Codec,
	/// NAL units / OBUs of the access unit being built.
	///
	/// H.264/H.265: each unit is start-code prefixed.
	/// AV1: raw OBU bytes concatenated; whole OBUs only (fragments reassembled first).
	au: Vec<u8>,
	/// In-progress fragmented NAL (FU-A / FU) without its start code yet.
	/// Also used for the AV1 leading-fragment OBU body while Z or Y is in flight.
	fu: Option<Vec<u8>>,
	last_ts: Option<u32>,
	// ---- AV1 state (RFC 9043) ----
	/// Header byte of the OBU currently being fragment-reassembled (for AV1 Z/Y path).
	/// Stores the original OBU header byte so we can prepend it to the reassembled body.
	av1_frag_obu_hdr: u8,
	/// When true the *next* packet's first OBU element is the continuation of `fu`.
	av1_frag_pending: bool,
	/// A24: a recycled access-unit buffer swapped in on emit (instead of allocating
	/// a fresh empty `Vec`) so the next AU reuses the allocation. Empty until a
	/// caller hands a finished AU back via [`Depacketizer::recycle_au`].
	spare: Vec<u8>,
	/// RTP timestamp of the access unit `push` returned last (see [`Depacketizer::au_ts`]).
	out_ts: u32,
	/// The access unit being built holds a keyframe NAL / the RFI recovery tag (tracked per NAL
	/// as they are emitted, so no scan of the finished access unit is needed).
	au_key: bool,
	au_tag: bool,
	/// The same two flags for the access unit `push` returned last.
	out_key: bool,
	out_tag: bool,
}

impl Depacketizer {
	pub fn new(codec: Codec) -> Self {
		Self {
			codec,
			au: Vec::new(),
			fu: None,
			last_ts: None,
			av1_frag_obu_hdr: 0,
			av1_frag_pending: false,
			spare: Vec::new(),
			out_ts: 0,
			au_key: false,
			au_tag: false,
			out_key: false,
			out_tag: false,
		}
	}

	/// RTP timestamp of the access unit the last `push` returned (the frame it belongs to).
	pub fn au_ts(&self) -> u32 {
		self.out_ts
	}

	/// Whether the access unit the last `push` returned is a keyframe / random-access point
	/// (the same rule as [`crate::annexb::au_is_keyframe`]).
	pub fn au_keyframe(&self) -> bool {
		self.out_key
	}

	/// Whether the access unit the last `push` returned carries the host's RFI recovery tag.
	pub fn au_recovery_tag(&self) -> bool {
		self.out_tag
	}

	/// The codec this depacketizer was built for.
	pub fn codec(&self) -> Codec {
		self.codec
	}

	/// Drop the access unit being assembled (and any fragment in flight): a hole was given up
	/// on, so it is torn. RFI only — the keyframe path marks the next AU torn instead.
	pub fn drop_partial(&mut self) {
		self.au.clear();
		self.fu = None;
		self.av1_frag_pending = false;
		self.au_key = false;
		self.au_tag = false;
	}

	/// Take the finished access unit, swapping in a recycled spare buffer instead of
	/// a fresh empty `Vec` (A24) so the next AU reuses the allocation. Behaves
	/// exactly like `mem::take(&mut self.au)` when no spare has been recycled yet.
	fn take_au(&mut self) -> Vec<u8> {
		let au = std::mem::replace(&mut self.au, std::mem::take(&mut self.spare));
		self.out_key = match self.codec {
			Codec::Av1 => crate::annexb::au_is_keyframe(Codec::Av1, &au),
			_ => self.au_key,
		};
		self.out_tag = self.au_tag;
		self.au_key = false;
		self.au_tag = false;
		au
	}

	/// Return a consumed access-unit buffer for reuse as the next AU's backing store
	/// (A24). Cleared and kept as the spare. Optional: callers that don't recycle
	/// simply pay one allocation per AU (the previous behaviour).
	pub fn recycle_au(&mut self, mut au: Vec<u8>) {
		au.clear();
		self.spare = au;
	}

	/// Feed one full RTP datagram (12-byte header included). Returns a complete
	/// Annex-B access unit when a frame boundary is reached (marker bit, or a
	/// timestamp change that flushes the previous frame), else `None`.
	pub fn push(&mut self, pkt: &[u8]) -> Option<Vec<u8>> {
		if pkt.len() < 12 {
			return None;
		}
		if pkt[0] >> 6 != 2 {
			return None; // not RTP v2 — a stray datagram, not our video stream
		}
		let cc = (pkt[0] & 0x0F) as usize;
		let ext = pkt[0] & 0x10 != 0;
		let marker = pkt[1] & 0x80 != 0;
		let ts = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);

		// Stale-retransmit guard: a NACK-retransmitted packet arrives ≥1 RTT late —
		// long after its frame was flushed (a 60 fps frame lives ~16 ms). Feeding it
		// anyway bounced `last_ts` backward, so the defensive ts-flush TORE both the
		// in-progress AU and the retransmit itself into partial AUs (observed live:
		// ~2-3x inflated AU counts + heavy visible corruption whenever the link had
		// loss). Drop anything older than the newest timestamp; a huge backward jump
		// (> ~10 s of the 90 kHz clock) is an encoder restart on a fresh random
		// timestamp base → accept and resync instead.
		if let Some(prev) = self.last_ts {
			let d = ts.wrapping_sub(prev) as i32;
			if d < 0 && d > -900_000 {
				return None;
			}
		}

		let mut off = 12 + cc * 4;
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
		let payload = &pkt[off..end];

		// Defensive: a new timestamp with an unfinished AU means the previous
		// frame's marker was lost — flush it before starting the new frame.
		let mut out = None;
		if let Some(prev) = self.last_ts.filter(|&prev| prev != ts && !self.au.is_empty()) {
			out = Some(self.take_au()); // A24: reuse a recycled buffer
			self.out_ts = prev;
			self.fu = None;
		}
		self.last_ts = Some(ts);

		match self.codec {
			Codec::H264 => self.process_h264(payload),
			Codec::H265 => self.process_h265(payload),
			Codec::Av1 => self.process_av1(payload),
		}

		if marker && !self.au.is_empty() && out.is_none() {
			out = Some(self.take_au()); // A24: reuse a recycled buffer
			self.out_ts = ts;
		}
		out
	}

	fn emit_nal(&mut self, nal: &[u8]) {
		if nal.is_empty() {
			return;
		}
		match self.codec {
			Codec::H264 => {
				let t = nal[0] & 0x1F;
				self.au_key |= t == 5 || t == 7;
				self.au_tag |= t == 6 && crate::annexb::is_recovery_sei(Codec::H264, nal);
			}
			Codec::H265 => {
				let t = (nal[0] >> 1) & 0x3F;
				self.au_key |= (16..=23).contains(&t) || t == 32 || t == 33;
				self.au_tag |= t == 39 && crate::annexb::is_recovery_sei(Codec::H265, nal);
			}
			Codec::Av1 => {}
		}
		self.au.extend_from_slice(&START_CODE);
		self.au.extend_from_slice(nal);
	}

	fn process_h264(&mut self, payload: &[u8]) {
		if payload.is_empty() {
			return;
		}
		match payload[0] & 0x1F {
			1..=23 => self.emit_nal(payload), // single NAL unit
			24 => {
				// STAP-A: [NAL hdr][ (size:u16)(NAL) ]*
				let mut i = 1;
				while i + 2 <= payload.len() {
					let size = u16::from_be_bytes([payload[i], payload[i + 1]]) as usize;
					i += 2;
					if i + size > payload.len() {
						break;
					}
					let nal = payload[i..i + size].to_vec();
					self.emit_nal(&nal);
					i += size;
				}
			}
			28 => {
				// FU-A: [FU indicator][FU header][fragment]
				if payload.len() < 2 {
					return;
				}
				let (ind, hdr) = (payload[0], payload[1]);
				let frag = &payload[2..];
				if hdr & 0x80 != 0 {
					// start: rebuild NAL header = F|NRI from indicator + type from FU header
					let mut nal = Vec::with_capacity(1 + frag.len());
					nal.push((ind & 0xE0) | (hdr & 0x1F));
					nal.extend_from_slice(frag);
					self.fu = Some(nal);
				} else if let Some(buf) = self.fu.as_mut() {
					buf.extend_from_slice(frag);
				}
				if hdr & 0x40 != 0 {
					if let Some(nal) = self.fu.take() {
						self.emit_nal(&nal);
					}
				}
			}
			_ => {} // STAP-B / MTAP / FU-B: unused by the host's ffmpeg muxer
		}
	}

	// -------------------------------------------------------------------------
	// AV1 — RFC 9043
	// -------------------------------------------------------------------------
	//
	// RTP payload layout (§4):
	//
	//   +-+-+-+-+-+-+-+-+
	//   |Z|Y|W W W|N|V|0|   ← 1-byte aggregation header
	//   +-+-+-+-+-+-+-+-+
	//   followed by one or more OBU elements, each:
	//     [ leb128_length ] [ OBU bytes ]
	//   …except the very last element in the packet when W ≠ 0, whose length is
	//   omitted (inferred from remaining bytes).
	//
	//   Z = 1 → the first OBU element is a continuation fragment of the OBU
	//            that ended the previous packet (i.e. reassemble with `fu`).
	//   Y = 1 → the last OBU element is fragmented; its tail arrives in the
	//            next packet as a Z=1 element.
	//   W[2:0] → number of OBU elements in this packet (0 = not signalled;
	//             treat each element as length-prefixed until end of payload).
	//   N = 1 → new coded video sequence starts here (random access point /
	//            key-frame; carries the sequence header OBU).
	//   V = 1 → reserved (was previously "video layer ID present"); IGNORE.
	//   bit 0 → always 0 (reserved).
	//
	// The output for Android MediaCodec ("video/av01") is a temporal unit:
	// consecutive whole OBU bytes, no additional framing. We therefore append
	// each reassembled OBU to `self.au` and emit on the RTP marker bit.

	fn process_av1(&mut self, payload: &[u8]) {
		if payload.is_empty() {
			return;
		}
		let agg_hdr = payload[0];
		let z = agg_hdr & 0x80 != 0; // first element is a fragment continuation
		let y = agg_hdr & 0x40 != 0; // last element is fragmented (continues next pkt)
		let w = ((agg_hdr >> 3) & 0x07) as usize; // OBU element count (0 = unknown)
		// N (new sequence) and V (reserved) bits are informational for us — no action needed.

		let mut pos = 1usize; // cursor into payload (past the aggregation header)
		let mut elem_idx = 0usize; // how many OBU elements we have processed

		while pos < payload.len() {
			// Determine whether this element's length is length-prefixed.
			// The last element in the packet is NOT length-prefixed when W ≠ 0.
			let is_last_signalled = w != 0 && elem_idx == w.saturating_sub(1);

			let obu_len = if is_last_signalled {
				// Last element: runs to end of payload.
				payload.len() - pos
			} else {
				// Read LEB128 length.
				match read_leb128(&payload[pos..]) {
					Some((len, consumed)) => {
						pos += consumed;
						len
					}
					None => return, // malformed
				}
			};

			if pos + obu_len > payload.len() {
				return; // malformed / truncated
			}

			let obu_bytes = &payload[pos..pos + obu_len];
			pos += obu_len;

			let is_first_elem = elem_idx == 0;
			// Determine if this element is the last one in the packet.
			let is_last_elem = if w != 0 {
				elem_idx == w.saturating_sub(1)
			} else {
				pos >= payload.len()
			};

			if is_first_elem && z {
				// Continuation fragment: append to the in-progress OBU body in `fu`.
				if let Some(buf) = self.fu.as_mut() {
					buf.extend_from_slice(obu_bytes);
				}
				// If this is also the last element and Y=0, the OBU is now complete.
				if is_last_elem && !y {
					if let Some(body) = self.fu.take() {
						// Prepend the saved OBU header byte.
						self.au.push(self.av1_frag_obu_hdr);
						self.au.extend_from_slice(&body);
					}
					self.av1_frag_pending = false;
				}
				// If Z=1 and Y=1 and this is the only element, the OBU fragment
				// runs across both the Z-continuation and Y-fragmentation: keep
				// accumulating into `fu` (av1_frag_pending stays true).
			} else if is_last_elem && y {
				// This OBU element is fragmented; its tail arrives next packet.
				// Save the OBU header byte and start a new fragment buffer.
				if obu_bytes.is_empty() {
					elem_idx += 1;
					continue;
				}
				self.av1_frag_obu_hdr = obu_bytes[0];
				let body = obu_bytes[1..].to_vec();
				self.fu = Some(body);
				self.av1_frag_pending = true;
			} else {
				// Whole OBU: append directly.
				// Any previously pending fragment is implicitly abandoned (shouldn't
				// happen in a well-behaved stream; discard defensively).
				if self.av1_frag_pending {
					self.fu = None;
					self.av1_frag_pending = false;
				}
				self.au.extend_from_slice(obu_bytes);
			}

			elem_idx += 1;
		}
	}

	fn process_h265(&mut self, payload: &[u8]) {
		if payload.len() < 2 {
			return;
		}
		match (payload[0] >> 1) & 0x3F {
			0..=47 => self.emit_nal(payload), // single NAL unit
			48 => {
				// AP (aggregation), DONL absent: [2-byte NAL hdr][ (size:u16)(NAL) ]*
				let mut i = 2;
				while i + 2 <= payload.len() {
					let size = u16::from_be_bytes([payload[i], payload[i + 1]]) as usize;
					i += 2;
					if i + size > payload.len() {
						break;
					}
					let nal = payload[i..i + size].to_vec();
					self.emit_nal(&nal);
					i += size;
				}
			}
			49 => {
				// FU, DONL absent: [2-byte NAL hdr][FU header][fragment]
				if payload.len() < 3 {
					return;
				}
				let (b0, b1, hdr) = (payload[0], payload[1], payload[2]);
				let frag = &payload[3..];
				if hdr & 0x80 != 0 {
					// start: rebuild 2-byte NAL header, replacing the 6-bit type
					let mut nal = Vec::with_capacity(2 + frag.len());
					nal.push((b0 & 0x81) | ((hdr & 0x3F) << 1));
					nal.push(b1);
					nal.extend_from_slice(frag);
					self.fu = Some(nal);
				} else if let Some(buf) = self.fu.as_mut() {
					buf.extend_from_slice(frag);
				}
				if hdr & 0x40 != 0 {
					if let Some(nal) = self.fu.take() {
						self.emit_nal(&nal);
					}
				}
			}
			_ => {}
		}
	}
}

// -------------------------------------------------------------------------
// LEB128 unsigned integer decoder (used by the AV1 OBU element length field,
// RFC 9043 §3.2 / AV1 spec §4.10.5).
//
// Returns `(value, bytes_consumed)` or `None` if the input is empty or the
// integer requires more than 8 bytes (64-bit overflow guard).
// -------------------------------------------------------------------------
pub(crate) fn read_leb128(buf: &[u8]) -> Option<(usize, usize)> {
	let mut value: u64 = 0;
	let mut shift = 0u32;
	for (i, &byte) in buf.iter().enumerate() {
		if shift >= 64 {
			return None; // overflow
		}
		value |= ((byte & 0x7F) as u64) << shift;
		shift += 7;
		if byte & 0x80 == 0 {
			// No more bytes; check the result fits in usize.
			return usize::try_from(value).ok().map(|v| (v, i + 1));
		}
	}
	None // truncated
}
