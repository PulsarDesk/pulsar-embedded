//! Annex-B helpers: NAL splitting, access-unit splitting of an elementary stream, keyframe
//! and recovery-tag tests, the parameter-set cache a host uses, and the RFI recovery SEI.
//!
//! The NAL splitter is the desktop host packetizer's
//! (`pulsar-desktop/crates/pulsar-capture/src/rtp.rs`), the keyframe / tag tests are the mobile
//! client's (`pulsar-mobile/mobile/src/rtp.rs`); same project, GPL-3.0-or-later.

use crate::depacketizer::read_leb128;
use crate::{Codec, RFI_RECOVERY_UUID};

/// Find the next Annex-B start code at or after `from`, returning
/// `(start_index, byte_after_start_code)`. Matches `00 00 01` and `00 00 00 01`; a 4-byte code
/// is reported with its full length consumed.
pub fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
	let n = data.len();
	let mut i = from;
	while i + 3 <= n {
		if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
			// Prefer the 4-byte form if preceded by an extra zero.
			if i > from && data[i - 1] == 0 {
				return Some((i - 1, i + 3));
			}
			return Some((i, i + 3));
		}
		i += 1;
	}
	None
}

/// Iterator over the NAL units of an Annex-B byte stream (without their start codes). Bytes
/// before the first start code are skipped; trailing zero bytes of a NAL (some encoders append
/// them; they belong to the next start code's run-in) are trimmed; empty NALs are skipped.
pub struct Nals<'a> {
	data: &'a [u8],
	/// Index of the next NAL's first byte, or `usize::MAX` when done.
	pos: usize,
}

/// Iterate the NAL units of `data` (see [`Nals`]).
pub fn nals(data: &[u8]) -> Nals<'_> {
	let pos = match find_start_code(data, 0) {
		Some((_, end)) => end,
		None => usize::MAX,
	};
	Nals { data, pos }
}

impl<'a> Iterator for Nals<'a> {
	type Item = &'a [u8];

	fn next(&mut self) -> Option<&'a [u8]> {
		loop {
			if self.pos == usize::MAX || self.pos >= self.data.len() {
				self.pos = usize::MAX;
				return None;
			}
			let start = self.pos;
			let (nal_end, next) = match find_start_code(self.data, start) {
				Some((sc_start, sc_end)) => (sc_start, sc_end),
				None => (self.data.len(), usize::MAX),
			};
			self.pos = next;
			let mut end = nal_end;
			while end > start && self.data[end - 1] == 0 {
				end -= 1;
			}
			if end > start {
				return Some(&self.data[start..end]);
			}
		}
	}
}

/// Split an Annex-B byte stream into its NAL units (see [`nals`]).
pub fn split_nals(data: &[u8]) -> Vec<&[u8]> {
	nals(data).collect()
}

/// The NAL unit type: the low 5 bits of byte 0 (H.264) or bits 1..=6 of byte 0 (H.265).
/// `None` for an empty NAL or AV1.
pub fn nal_type(codec: Codec, nal: &[u8]) -> Option<u8> {
	let b = *nal.first()?;
	match codec {
		Codec::H264 => Some(b & 0x1F),
		Codec::H265 => Some((b >> 1) & 0x3F),
		Codec::Av1 => None,
	}
}

/// A coded-slice NAL (H.264 types 1..=5; H.265 types 0..=31).
pub fn is_vcl(codec: Codec, t: u8) -> bool {
	match codec {
		Codec::H264 => (1..=5).contains(&t),
		Codec::H265 => t < 32,
		Codec::Av1 => false,
	}
}

/// A random-access slice NAL: H.264 IDR (5); H.265 IRAP (16..=23: BLA / IDR / CRA).
pub fn is_irap(codec: Codec, t: u8) -> bool {
	match codec {
		Codec::H264 => t == 5,
		Codec::H265 => (16..=23).contains(&t),
		Codec::Av1 => false,
	}
}

/// A parameter-set NAL: H.264 SPS (7) / PPS (8); H.265 VPS (32) / SPS (33) / PPS (34).
pub fn is_param_set(codec: Codec, t: u8) -> bool {
	match codec {
		Codec::H264 => t == 7 || t == 8,
		Codec::H265 => (32..=34).contains(&t),
		Codec::Av1 => false,
	}
}

/// Whether an access unit is a keyframe / random-access point, as the Pulsar clients judge it:
/// H.264 — it contains an IDR slice or an SPS; H.265 — an IRAP slice, a VPS or an SPS; AV1 — a
/// sequence-header OBU. Conservative on purpose: anything unparseable counts as a keyframe so
/// a wait-for-keyframe gate can never wedge the stream.
pub fn au_is_keyframe(codec: Codec, au: &[u8]) -> bool {
	match codec {
		Codec::H264 => annexb_any_nal(au, |b| {
			let t = b & 0x1F;
			t == 5 || t == 7 // IDR slice or SPS
		}),
		Codec::H265 => annexb_any_nal(au, |b| {
			let t = (b >> 1) & 0x3F;
			(16..=23).contains(&t) || t == 32 || t == 33 // IRAP (BLA/IDR/CRA) or VPS/SPS
		}),
		Codec::Av1 => av1_tu_has_seq_header(au),
	}
}

/// Strict keyframe test for the HOST side: the access unit holds a random-access SLICE
/// (H.264 IDR, H.265 IRAP). A lone parameter set does not count.
pub fn au_has_irap(codec: Codec, au: &[u8]) -> bool {
	match codec {
		Codec::H264 => annexb_any_nal(au, |b| b & 0x1F == 5),
		Codec::H265 => annexb_any_nal(au, |b| (16..=23).contains(&((b >> 1) & 0x3F))),
		Codec::Av1 => av1_tu_has_seq_header(au),
	}
}

/// Scan an Annex-B byte stream; return true if any NAL's first byte satisfies `pred`. Matches
/// the 3-byte start code `00 00 01` (the 4-byte form contains it).
pub(crate) fn annexb_any_nal(au: &[u8], pred: impl Fn(u8) -> bool) -> bool {
	let mut i = 0usize;
	while i + 3 < au.len() {
		if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
			let nal0 = i + 3;
			if pred(au[nal0]) {
				return true;
			}
			i = nal0;
		} else {
			i += 1;
		}
	}
	false
}

/// Like `annexb_any_nal`, but `pred` sees each NAL's bytes (up to the next start code).
/// Streams over the access unit (no allocation: it runs on every AU during a recovery wait).
pub(crate) fn annexb_any_nal_at(au: &[u8], pred: impl Fn(&[u8]) -> bool) -> bool {
	let mut prev: Option<usize> = None;
	let mut i = 0usize;
	while i + 3 < au.len() {
		if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
			if let Some(s) = prev {
				// The NAL ends where this start code begins (its 3- or 4-byte form).
				let e = if i > s && au[i - 1] == 0 { i - 1 } else { i };
				if pred(&au[s..e.max(s)]) {
					return true;
				}
			}
			prev = Some(i + 3);
			i += 3;
		} else {
			i += 1;
		}
	}
	prev.is_some_and(|s| pred(&au[s..]))
}

/// AV1: true if the temporal unit contains a sequence-header OBU (type 1), which the encoder
/// emits at every random-access point. Walks the OBU chain using its `obu_has_size_field`
/// LEB128 sizes; on anything unparseable it fails safe (returns true).
fn av1_tu_has_seq_header(au: &[u8]) -> bool {
	let mut i = 0usize;
	while i < au.len() {
		let hdr = au[i];
		let obu_type = (hdr >> 3) & 0x0F;
		if obu_type == 1 {
			return true; // OBU_SEQUENCE_HEADER
		}
		let ext = hdr & 0x04 != 0;
		let has_size = hdr & 0x02 != 0;
		let mut p = i + 1;
		if ext {
			p += 1;
		}
		if !has_size {
			return true; // cannot advance without a size field — fail safe
		}
		match read_leb128(au.get(p..).unwrap_or(&[])) {
			Some((len, consumed)) => {
				p = p.saturating_add(consumed).saturating_add(len);
			}
			None => return true, // truncated / unparseable — fail safe
		}
		if p <= i {
			return true; // no forward progress — fail safe
		}
		i = p;
	}
	false
}

// ── RFI recovery tag ───────────────────────────────────────────────────────────────────

/// The Annex-B SEI NAL (with a 4-byte start code) that tags an RFI recovery frame: a
/// user-data-unregistered SEI (payload type 5, 16 bytes) holding [`RFI_RECOVERY_UUID`]. A host
/// prefixes the first access unit encoded after a reference-frame invalidation with it; being
/// a NAL of its own it travels as the first RTP packet of that frame. Byte-identical to the
/// desktop host's (`pulsar-capture/src/encode.rs` `recovery_sei`). Empty for AV1 (no tag).
pub fn recovery_sei(codec: Codec) -> Vec<u8> {
	let mut v = vec![0, 0, 0, 1];
	match codec {
		Codec::H265 => v.extend_from_slice(&[0x4E, 0x01]), // prefix SEI (39), layer 0, tid 1
		Codec::H264 => v.push(0x06),                      // SEI
		Codec::Av1 => return Vec::new(),
	}
	v.extend_from_slice(&[0x05, 0x10]); // payload type 5, size 16
	v.extend_from_slice(&RFI_RECOVERY_UUID);
	v.push(0x80); // rbsp trailing bits
	v
}

/// Whether `nal` (no start code) is the recovery-tag SEI of `codec`.
pub fn is_recovery_sei(codec: Codec, nal: &[u8]) -> bool {
	let hdr = match codec {
		Codec::H264 if !nal.is_empty() && nal[0] & 0x1F == 6 => 1,
		Codec::H265 if nal.len() > 2 && (nal[0] >> 1) & 0x3F == 39 => 2,
		_ => return false,
	};
	nal.len() >= hdr + 18 && nal[hdr] == 5 && nal[hdr + 1] == 16 && nal[hdr + 2..hdr + 18] == RFI_RECOVERY_UUID
}

/// The Annex-B access unit carries the host's RFI recovery tag.
pub fn au_has_recovery_tag(codec: Codec, au: &[u8]) -> bool {
	if codec == Codec::Av1 {
		return false;
	}
	annexb_any_nal_at(au, |n| is_recovery_sei(codec, n))
}

// ── Parameter-set cache (host side) ────────────────────────────────────────────────────

/// Remembers the newest parameter sets of a stream and puts them in front of keyframes that
/// lack them.
///
/// Clients have no out-of-band copy of the parameter sets, and they resume decoding only at a
/// keyframe: every keyframe on the wire must carry SPS / PPS (VPS / SPS / PPS). Some hardware
/// encoders — the PS5's among them — write the sets once, in front of their first IDR only.
#[derive(Clone, Debug)]
pub struct ParamSets {
	codec: Codec,
	/// H.265 only.
	vps: Vec<u8>,
	sps: Vec<u8>,
	pps: Vec<u8>,
}

impl ParamSets {
	pub fn new(codec: Codec) -> Self {
		Self { codec, vps: Vec::new(), sps: Vec::new(), pps: Vec::new() }
	}

	/// Whether a full set has been seen (SPS + PPS, and a VPS for H.265).
	pub fn complete(&self) -> bool {
		!self.sps.is_empty() && !self.pps.is_empty() && (self.codec != Codec::H265 || !self.vps.is_empty())
	}

	/// The cached sets as Annex-B (4-byte start codes), in decoding order. Empty until
	/// [`complete`](Self::complete).
	pub fn annexb(&self) -> Vec<u8> {
		let mut v = Vec::new();
		if !self.complete() {
			return v;
		}
		for ps in [&self.vps, &self.sps, &self.pps] {
			if !ps.is_empty() {
				v.extend_from_slice(&[0, 0, 0, 1]);
				v.extend_from_slice(ps);
			}
		}
		v
	}

	/// Process one access unit in place: remember the parameter sets it carries, and when it
	/// holds a random-access slice but not every set it needs (SPS + PPS, and a VPS for
	/// H.265), insert the cached sets in front. Returns `true` when sets were inserted. AV1 is
	/// left alone.
	pub fn apply(&mut self, au: &mut Vec<u8>) -> bool {
		self.check(au) == ParamCheck::Inserted
	}

	/// [`apply`](Self::apply), also telling a keyframe that could not be completed apart.
	pub fn check(&mut self, au: &mut Vec<u8>) -> ParamCheck {
		if self.codec == Codec::Av1 {
			return ParamCheck::Unchanged;
		}
		let (mut vps, mut sps, mut pps, mut irap) = (false, false, false, false);
		for nal in nals(au) {
			let Some(t) = nal_type(self.codec, nal) else { continue };
			match (self.codec, t) {
				(Codec::H264, 7) | (Codec::H265, 33) => {
					sps = true;
					store(&mut self.sps, nal);
				}
				(Codec::H264, 8) | (Codec::H265, 34) => {
					pps = true;
					store(&mut self.pps, nal);
				}
				(Codec::H265, 32) => {
					vps = true;
					store(&mut self.vps, nal);
				}
				_ => irap |= is_irap(self.codec, t),
			}
		}
		if !irap || (sps && pps && (vps || self.codec != Codec::H265)) {
			return ParamCheck::Unchanged;
		}
		if !self.complete() {
			return ParamCheck::Missing;
		}
		// All cached sets in front (a set the unit carried itself is the cached one now; a
		// repeated parameter set is legal).
		let mut out = self.annexb();
		out.extend_from_slice(au);
		*au = out;
		ParamCheck::Inserted
	}
}

/// What [`ParamSets::check`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamCheck {
	/// Not a keyframe, or a keyframe with all its parameter sets: left as it was.
	Unchanged,
	/// A keyframe that lacked parameter sets: the cached ones were put in front.
	Inserted,
	/// A keyframe that lacks parameter sets, and none are cached: no decoder can start on it.
	Missing,
}

fn store(slot: &mut Vec<u8>, nal: &[u8]) {
	if slot.as_slice() != nal {
		slot.clear();
		slot.extend_from_slice(nal);
	}
}

// ── Elementary stream → access units ───────────────────────────────────────────────────

/// Rewrite an access unit with a 4-byte start code in front of every NAL and trailing zero
/// bytes trimmed — the form the depacketizer emits. A round trip through
/// [`crate::VideoPacketizer`] and [`crate::Depacketizer`] returns exactly this.
pub fn normalize(au: &[u8]) -> Vec<u8> {
	let mut v = Vec::with_capacity(au.len() + 8);
	for nal in nals(au) {
		v.extend_from_slice(&[0, 0, 0, 1]);
		v.extend_from_slice(nal);
	}
	v
}

/// Splits an H.264 / H.265 Annex-B elementary stream into access units.
///
/// A new access unit starts at: an access-unit delimiter; a parameter set, a prefix SEI or
/// another non-slice NAL that precedes a slice, once the current unit already has a slice; or a
/// slice that begins a new picture (`first_mb_in_slice == 0` / `first_slice_segment_in_pic_flag`)
/// once the current unit already has a slice. Suffix NALs (H.265 suffix SEI, end of sequence /
/// bitstream, filler; H.264 end of sequence / stream, filler) stay with the current unit.
/// Works for streams without delimiters (the PS5 encoder's) and with several slices per frame.
pub struct AccessUnitSplitter;

impl AccessUnitSplitter {
	/// The access units of `data`, each a sub-slice from its first start code up to the next
	/// unit's first start code (so the original bytes are kept as they are).
	pub fn split(codec: Codec, data: &[u8]) -> Vec<&[u8]> {
		let mut out = Vec::new();
		if codec == Codec::Av1 {
			return out;
		}
		// (start-code index, first NAL byte index) of every NAL.
		let mut marks: Vec<(usize, usize)> = Vec::new();
		let mut from = 0;
		while let Some((sc, body)) = find_start_code(data, from) {
			marks.push((sc, body));
			from = body;
		}
		let mut au_start: Option<usize> = None;
		let mut has_slice = false;
		for (i, &(sc, body)) in marks.iter().enumerate() {
			let end = marks.get(i + 1).map_or(data.len(), |m| m.0);
			let nal = &data[body..end];
			let Some(t) = nal_type(codec, nal) else { continue };
			let starts_new = if is_vcl(codec, t) {
				has_slice && first_slice_of_picture(codec, nal)
			} else {
				has_slice && !is_suffix(codec, t)
			};
			if starts_new {
				if let Some(s) = au_start {
					out.push(&data[s..sc]);
				}
				au_start = Some(sc);
				has_slice = false;
			} else if au_start.is_none() {
				au_start = Some(sc);
			}
			has_slice |= is_vcl(codec, t);
		}
		if let Some(s) = au_start {
			if has_slice {
				out.push(&data[s..]);
			}
		}
		out
	}
}

/// NAL types that follow the slices of their own access unit.
fn is_suffix(codec: Codec, t: u8) -> bool {
	match codec {
		// End of sequence (10), end of stream (11), filler (12).
		Codec::H264 => (10..=12).contains(&t),
		// EOS (36), EOB (37), filler (38), suffix SEI (40).
		Codec::H265 => (36..=38).contains(&t) || t == 40,
		Codec::Av1 => false,
	}
}

/// Whether a slice NAL is the first slice of its picture.
fn first_slice_of_picture(codec: Codec, nal: &[u8]) -> bool {
	match codec {
		// first_mb_in_slice is ue(v): the value 0 is the single bit `1`.
		Codec::H264 => nal.get(1).is_some_and(|b| b & 0x80 != 0),
		// first_slice_segment_in_pic_flag is the first bit after the 2-byte header.
		Codec::H265 => nal.get(2).is_some_and(|b| b & 0x80 != 0),
		Codec::Av1 => true,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn splits_three_and_four_byte_start_codes_and_trims_zeros() {
		let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9, 9, 0];
		let n = split_nals(&data);
		assert_eq!(n, vec![&[0x67u8, 1, 2][..], &[0x68, 3][..], &[0x65, 9, 9][..]]);
		assert!(split_nals(&[1, 2, 3]).is_empty(), "no start code, no NAL");
		assert_eq!(split_nals(&[9, 9, 0, 0, 1, 0x41, 5]), vec![&[0x41u8, 5][..]], "leading junk skipped");
	}

	#[test]
	fn recovery_sei_matches_the_desktop_hosts_bytes() {
		let h264 = recovery_sei(Codec::H264);
		assert_eq!(&h264[..7], &[0, 0, 0, 1, 0x06, 0x05, 0x10]);
		assert_eq!(&h264[7..23], b"PULSAR-RFI-RECOV");
		assert_eq!(h264[23], 0x80);
		let h265 = recovery_sei(Codec::H265);
		assert_eq!(&h265[..8], &[0, 0, 0, 1, 0x4E, 0x01, 0x05, 0x10]);
		assert_eq!(&h265[8..24], b"PULSAR-RFI-RECOV");
		assert!(recovery_sei(Codec::Av1).is_empty());
		for (c, sei) in [(Codec::H264, h264), (Codec::H265, h265)] {
			let mut au = sei.clone();
			au.extend_from_slice(&[0, 0, 0, 1, if c == Codec::H264 { 0x41 } else { 0x02 }, 1, 7, 7]);
			assert!(au_has_recovery_tag(c, &au));
			assert!(!au_has_recovery_tag(c, &au[sei.len()..]));
			assert!(is_recovery_sei(c, &sei[4..]));
		}
	}

	#[test]
	fn keyframe_tests() {
		let idr = [0, 0, 0, 1, 0x65, 1, 2];
		let p = [0, 0, 0, 1, 0x41, 1, 2];
		let sps = [0, 0, 0, 1, 0x67, 1, 2];
		assert!(au_is_keyframe(Codec::H264, &idr) && au_has_irap(Codec::H264, &idr));
		assert!(!au_is_keyframe(Codec::H264, &p));
		assert!(au_is_keyframe(Codec::H264, &sps) && !au_has_irap(Codec::H264, &sps));
		let idr_n_lp = [0, 0, 0, 1, 20 << 1, 1, 0x80];
		let trail = [0, 0, 0, 1, 1 << 1, 1, 0x80];
		assert!(au_is_keyframe(Codec::H265, &idr_n_lp) && au_has_irap(Codec::H265, &idr_n_lp));
		assert!(!au_is_keyframe(Codec::H265, &trail));
	}

	#[test]
	fn param_sets_are_cached_and_prepended_to_a_bare_keyframe() {
		let mut ps = ParamSets::new(Codec::H265);
		let (vps, sps, pps) = ([32u8 << 1, 1, 0xAA], [33u8 << 1, 1, 0xBB], [34u8 << 1, 1, 0xCC]);
		let idr = [20u8 << 1, 1, 0x80, 5];
		let trail = [1u8 << 1, 1, 0x80, 6];
		let cat = |nals: &[&[u8]]| {
			let mut v = Vec::new();
			for n in nals {
				v.extend_from_slice(&[0, 0, 0, 1]);
				v.extend_from_slice(n);
			}
			v
		};
		// A bare keyframe before any set was seen: nothing to insert.
		let mut au = cat(&[&idr]);
		assert!(!ps.apply(&mut au));
		// The first keyframe carries the sets: cached, left as is.
		let mut au = cat(&[&vps, &sps, &pps, &idr]);
		let before = au.clone();
		assert!(!ps.apply(&mut au));
		assert_eq!(au, before);
		assert!(ps.complete());
		// A P frame is left alone.
		let mut au = cat(&[&trail]);
		assert!(!ps.apply(&mut au));
		// A later bare keyframe gets them.
		let mut au = cat(&[&idr]);
		assert!(ps.apply(&mut au));
		assert_eq!(au, before);
		// One that lost a single set (its first packet) gets the whole set in front.
		let mut au = cat(&[&sps, &pps, &idr]);
		assert_eq!(ps.check(&mut au), ParamCheck::Inserted);
		assert_eq!(au, cat(&[&vps, &sps, &pps, &sps, &pps, &idr]));
		// With nothing cached, such a keyframe is reported.
		let mut fresh = ParamSets::new(Codec::H265);
		assert_eq!(fresh.check(&mut cat(&[&sps, &pps, &idr])), ParamCheck::Missing);
		assert_eq!(fresh.check(&mut cat(&[&trail])), ParamCheck::Unchanged);
		let mut h264 = ParamSets::new(Codec::H264);
		assert_eq!(h264.check(&mut vec![0, 0, 0, 1, 0x68, 1, 0, 0, 0, 1, 0x65, 2]), ParamCheck::Missing, "PPS + IDR, no SPS");
	}

	#[test]
	fn access_units_split_without_delimiters() {
		// SPS PPS IDR | P | P(2 slices) | AUD P
		let sps = [0u8, 0, 0, 1, 0x67, 1];
		let pps = [0u8, 0, 0, 1, 0x68, 2];
		let idr = [0u8, 0, 0, 1, 0x65, 0x88, 3];
		let p1 = [0u8, 0, 0, 1, 0x41, 0x9A, 4];
		let p2a = [0u8, 0, 0, 1, 0x41, 0x9A, 5];
		let p2b = [0u8, 0, 0, 1, 0x41, 0x1A, 6]; // first_mb != 0 → same picture
		let aud = [0u8, 0, 0, 1, 0x09, 0xF0];
		let p3 = [0u8, 0, 0, 1, 0x41, 0x9A, 7];
		let es: Vec<u8> = [&sps[..], &pps, &idr, &p1, &p2a, &p2b, &aud, &p3].concat();
		let aus = AccessUnitSplitter::split(Codec::H264, &es);
		assert_eq!(aus.len(), 4);
		assert_eq!(aus[0], [&sps[..], &pps, &idr].concat());
		assert_eq!(aus[1], &p1[..]);
		assert_eq!(aus[2], [&p2a[..], &p2b].concat());
		assert_eq!(aus[3], [&aud[..], &p3].concat());
		// The pieces add up to the stream.
		assert_eq!(aus.concat(), es);
	}

	#[test]
	fn normalize_rewrites_start_codes() {
		let au = [0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x65, 2, 0, 0];
		assert_eq!(normalize(&au), vec![0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x65, 2]);
	}
}
