//! Takes the slice segment header extension out of an HEVC stream (ITU-T H.265, 7.3.2.3 and 7.3.6.1).
//!
//! Some encoders (Media Foundation's HEVC encoder on Snapdragon laptops) reserve a few bytes in every slice
//! header (`slice_segment_header_extension_length`, filled with 0xFF) to patch the tile entry points in later.
//! The console's decoder fails on every picture that predicts from another one in such a stream
//! (0x811d0301 / 0x811d0303); without the extension it decodes the same stream cleanly. The extension carries
//! nothing a decoder uses, so it is dropped: the PPS says there is none, and each slice header loses it. The
//! slice data is copied as is (it starts byte-aligned before and after).
//!
//! Anything the parser does not follow (weighted prediction, PPS extensions) leaves the stream untouched.

use std::collections::HashMap;

struct Reader<'a> {
	data: &'a [u8],
	pos: usize,
}

impl Reader<'_> {
	fn bit(&mut self) -> Option<u32> {
		let byte = *self.data.get(self.pos / 8)?;
		let v = (byte >> (7 - self.pos % 8)) & 1;
		self.pos += 1;
		Some(v as u32)
	}

	fn bits(&mut self, n: u32) -> Option<u32> {
		let mut v = 0;
		for _ in 0..n {
			v = (v << 1) | self.bit()?;
		}
		Some(v)
	}

	fn skip(&mut self, n: usize) -> Option<()> {
		self.pos += n;
		(self.pos <= self.data.len() * 8).then_some(())
	}

	fn ue(&mut self) -> Option<u32> {
		let mut zeros = 0;
		while self.bit()? == 0 {
			zeros += 1;
			if zeros > 31 {
				return None;
			}
		}
		Some(((1u64 << zeros) - 1 + self.bits(zeros)? as u64) as u32)
	}

	fn se(&mut self) -> Option<i32> {
		let v = self.ue()?;
		Some(if v & 1 == 1 { v.div_ceil(2) as i32 } else { -((v / 2) as i32) })
	}
}

/// Bits needed for values 0..n (`Ceil(Log2(n))`).
fn ceil_log2(n: u32) -> u32 {
	if n <= 1 { 0 } else { 32 - (n - 1).leading_zeros() }
}

fn unescape(nal: &[u8]) -> Vec<u8> {
	let mut out = Vec::with_capacity(nal.len());
	let mut zeros = 0;
	for &b in nal {
		if zeros >= 2 && b == 3 {
			zeros = 0;
			continue;
		}
		out.push(b);
		zeros = if b == 0 { zeros + 1 } else { 0 };
	}
	out
}

fn escape_into(rbsp: &[u8], out: &mut Vec<u8>) {
	let mut zeros = 0;
	for &b in rbsp {
		if zeros >= 2 && b <= 3 {
			out.push(3);
			zeros = 0;
		}
		out.push(b);
		zeros = if b == 0 { zeros + 1 } else { 0 };
	}
}

/// The NAL units of an Annex-B access unit (without start codes).
fn nals(au: &[u8]) -> Vec<&[u8]> {
	let mut starts = Vec::new();
	let mut i = 0;
	while i + 3 <= au.len() {
		if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
			starts.push(i + 3);
			i += 3;
		} else {
			i += 1;
		}
	}
	let mut out = Vec::with_capacity(starts.len());
	for (k, &s) in starts.iter().enumerate() {
		let mut e = starts.get(k + 1).map_or(au.len(), |n| n - 3);
		while k + 1 < starts.len() && e > s && au[e - 1] == 0 {
			e -= 1; // the next start code's leading zero
		}
		out.push(&au[s..e]);
	}
	out
}

fn scaling_list_data(r: &mut Reader) -> Option<()> {
	for size in 0..4 {
		let mut matrix = 0;
		while matrix < 6 {
			if r.bit()? == 0 {
				r.ue()?; // scaling_list_pred_matrix_id_delta
			} else {
				let coefs = 64.min(1 << (4 + (size << 1)));
				if size > 1 {
					r.se()?;
				}
				for _ in 0..coefs {
					r.se()?;
				}
			}
			matrix += if size == 3 { 3 } else { 1 };
		}
	}
	Some(())
}

/// `st_ref_pic_set(idx)`: the set's (NumDeltaPocs, pictures marked used by the current one); `sets` holds
/// those of the SPS's sets.
fn st_ref_pic_set(r: &mut Reader, idx: usize, count: usize, sets: &[(u32, u32)]) -> Option<(u32, u32)> {
	if idx != 0 && r.bit()? == 1 {
		let delta_idx = if idx == count { r.ue()? as usize + 1 } else { 1 };
		r.bit()?; // delta_rps_sign
		r.ue()?; // abs_delta_rps_minus1
		let reference = sets.get(idx.checked_sub(delta_idx)?)?.0;
		let (mut n, mut used_n) = (0, 0);
		for _ in 0..=reference {
			let used = r.bit()?;
			let use_delta = if used == 0 { r.bit()? } else { 1 };
			if used == 1 || use_delta == 1 {
				n += 1;
			}
			used_n += used;
		}
		Some((n, used_n))
	} else {
		let negative = r.ue()?;
		let positive = r.ue()?;
		if negative > 16 || positive > 16 {
			return None;
		}
		let mut used_n = 0;
		for _ in 0..negative + positive {
			r.ue()?;
			used_n += r.bit()?;
		}
		Some((negative + positive, used_n))
	}
}

#[derive(Clone)]
struct Sps {
	chroma_array_type: u32,
	separate_colour_plane: bool,
	ctb_bits: u32,
	poc_bits: u32,
	sets: Vec<(u32, u32)>,
	long_term: bool,
	long_term_sps: u32,
	/// `used_by_curr_pic_lt_sps_flag` of each long-term picture the SPS lists.
	long_term_used: Vec<bool>,
	tmvp: bool,
	sao: bool,
}

fn parse_sps(rbsp: &[u8]) -> Option<(u32, Sps)> {
	let mut r = Reader { data: rbsp, pos: 16 };
	r.bits(4)?;
	let sub_layers = r.bits(3)?;
	r.bit()?;
	r.skip(8 + 32 + 48 + 8)?; // general profile_tier_level
	let mut present = Vec::new();
	for _ in 0..sub_layers {
		present.push((r.bit()?, r.bit()?));
	}
	if sub_layers > 0 {
		r.skip(2 * (8 - sub_layers as usize))?;
	}
	for (profile, level) in present {
		r.skip(if profile == 1 { 88 } else { 0 } + if level == 1 { 8 } else { 0 })?;
	}
	let id = r.ue()?;
	let chroma = r.ue()?;
	let separate = chroma == 3 && r.bit()? == 1;
	let width = r.ue()?;
	let height = r.ue()?;
	if r.bit()? == 1 {
		for _ in 0..4 {
			r.ue()?;
		}
	}
	r.ue()?;
	r.ue()?;
	let poc_bits = r.ue()? + 4;
	let all = r.bit()?;
	for _ in if all == 1 { 0 } else { sub_layers }..=sub_layers {
		r.ue()?;
		r.ue()?;
		r.ue()?;
	}
	let min_cb = r.ue()? + 3;
	let ctb = min_cb + r.ue()?;
	for _ in 0..4 {
		r.ue()?;
	}
	if r.bit()? == 1 && r.bit()? == 1 {
		scaling_list_data(&mut r)?;
	}
	r.bit()?; // amp
	let sao = r.bit()? == 1;
	if r.bit()? == 1 {
		r.skip(8)?;
		r.ue()?;
		r.ue()?;
		r.bit()?;
	}
	let count = r.ue()? as usize;
	if count > 64 {
		return None;
	}
	let mut sets = Vec::with_capacity(count);
	for i in 0..count {
		let n = st_ref_pic_set(&mut r, i, count, &sets)?;
		sets.push(n);
	}
	let long_term = r.bit()? == 1;
	let mut long_term_sps = 0;
	let mut long_term_used = Vec::new();
	if long_term {
		long_term_sps = r.ue()?;
		if long_term_sps > 32 {
			return None;
		}
		for _ in 0..long_term_sps {
			r.skip(poc_bits as usize)?;
			long_term_used.push(r.bit()? == 1);
		}
	}
	let tmvp = r.bit()? == 1;
	let ctb_size = 1u32 << ctb.min(16);
	let ctbs = width.div_ceil(ctb_size) * height.div_ceil(ctb_size);
	Some((
		id,
		Sps {
			chroma_array_type: if separate { 0 } else { chroma },
			separate_colour_plane: separate,
			ctb_bits: ceil_log2(ctbs),
			poc_bits,
			sets,
			long_term,
			long_term_sps,
			long_term_used,
			tmvp,
			sao,
		},
	))
}

#[derive(Clone)]
struct Pps {
	sps: u32,
	dependent_slices: bool,
	output_flag: bool,
	extra_bits: u32,
	cabac_init: bool,
	lists_modification: bool,
	l0_default: u32,
	l1_default: u32,
	chroma_offsets: bool,
	entry_points: bool,
	loop_filter_across_slices: bool,
	deblocking_override: bool,
	deblocking_disabled: bool,
	/// The bit of `pps_slice_segment_header_extension_present_flag` (set) in the RBSP; None when there is no
	/// extension or the stream has something this parser does not follow.
	strip_at: Option<usize>,
}

fn parse_pps(rbsp: &[u8]) -> Option<(u32, Pps)> {
	let mut r = Reader { data: rbsp, pos: 16 };
	let id = r.ue()?;
	let sps = r.ue()?;
	let dependent_slices = r.bit()? == 1;
	let output_flag = r.bit()? == 1;
	let extra_bits = r.bits(3)?;
	r.bit()?;
	let cabac_init = r.bit()? == 1;
	let l0_default = r.ue()?;
	let l1_default = r.ue()?;
	r.se()?;
	r.bit()?;
	r.bit()?;
	if r.bit()? == 1 {
		r.ue()?;
	}
	r.se()?;
	r.se()?;
	let chroma_offsets = r.bit()? == 1;
	let weighted_p = r.bit()? == 1;
	let weighted_b = r.bit()? == 1;
	let weighted = weighted_p || weighted_b;
	r.bit()?;
	let tiles = r.bit()? == 1;
	let sync = r.bit()? == 1;
	if tiles {
		let cols = r.ue()?;
		let rows = r.ue()?;
		if r.bit()? == 0 {
			for _ in 0..cols + rows {
				r.ue()?;
			}
		}
		r.bit()?;
	}
	let loop_filter_across_slices = r.bit()? == 1;
	let (mut deblocking_override, mut deblocking_disabled) = (false, false);
	if r.bit()? == 1 {
		deblocking_override = r.bit()? == 1;
		deblocking_disabled = r.bit()? == 1;
		if !deblocking_disabled {
			r.se()?;
			r.se()?;
		}
	}
	if r.bit()? == 1 {
		scaling_list_data(&mut r)?;
	}
	let lists_modification = r.bit()? == 1;
	r.ue()?;
	let at = r.pos;
	let extension = r.bit()? == 1;
	let pps_extensions = r.bit()? == 1;
	let followed = !weighted && !pps_extensions;
	Some((
		id,
		Pps {
			sps,
			dependent_slices,
			output_flag,
			extra_bits,
			cabac_init,
			lists_modification,
			l0_default,
			l1_default,
			chroma_offsets,
			entry_points: tiles || sync,
			loop_filter_across_slices,
			deblocking_override,
			deblocking_disabled,
			strip_at: (extension && followed).then_some(at),
		},
	))
}

/// The slice header's extension: (bit of its length field, first byte of the slice data), in the RBSP.
fn slice_extension(rbsp: &[u8], kind: u8, pps: &Pps, sps: &Sps) -> Option<(usize, usize)> {
	let mut r = Reader { data: rbsp, pos: 16 };
	let first = r.bit()? == 1;
	if (16..=23).contains(&kind) {
		r.bit()?;
	}
	r.ue()?; // slice_pic_parameter_set_id (checked by the caller)
	let mut dependent = false;
	if !first {
		if pps.dependent_slices {
			dependent = r.bit()? == 1;
		}
		r.skip(sps.ctb_bits as usize)?;
	}
	if !dependent {
		r.skip(pps.extra_bits as usize)?;
		let slice_type = r.ue()?; // 0 B, 1 P, 2 I
		if pps.output_flag {
			r.bit()?;
		}
		if sps.separate_colour_plane {
			r.skip(2)?;
		}
		let mut slice_tmvp = false;
		// NumPicTotalCurr: the pictures this one may predict from.
		let mut total_curr = 0;
		if kind != 19 && kind != 20 {
			r.skip(sps.poc_bits as usize)?;
			if r.bit()? == 0 {
				total_curr += st_ref_pic_set(&mut r, sps.sets.len(), sps.sets.len(), &sps.sets)?.1;
			} else {
				let idx = if sps.sets.len() > 1 { r.bits(ceil_log2(sps.sets.len() as u32))? as usize } else { 0 };
				total_curr += sps.sets.get(idx)?.1;
			}
			if sps.long_term {
				let from_sps = if sps.long_term_sps > 0 { r.ue()? } else { 0 };
				let pics = r.ue()?;
				if from_sps + pics > 32 {
					return None;
				}
				for i in 0..from_sps + pics {
					if i < from_sps {
						let idx = if sps.long_term_sps > 1 { r.bits(ceil_log2(sps.long_term_sps))? as usize } else { 0 };
						total_curr += *sps.long_term_used.get(idx)? as u32;
					} else {
						r.skip(sps.poc_bits as usize)?;
						total_curr += r.bit()?;
					}
					if r.bit()? == 1 {
						r.ue()?;
					}
				}
			}
			if sps.tmvp {
				slice_tmvp = r.bit()? == 1;
			}
		}
		let (mut sao_luma, mut sao_chroma) = (false, false);
		if sps.sao {
			sao_luma = r.bit()? == 1;
			if sps.chroma_array_type != 0 {
				sao_chroma = r.bit()? == 1;
			}
		}
		if slice_type < 2 {
			let (mut l0, mut l1) = (pps.l0_default, pps.l1_default);
			if r.bit()? == 1 {
				l0 = r.ue()?;
				if slice_type == 0 {
					l1 = r.ue()?;
				}
			}
			if pps.lists_modification && total_curr > 1 {
				let bits = ceil_log2(total_curr) as usize;
				if r.bit()? == 1 {
					r.skip(bits * (l0 as usize + 1))?;
				}
				if slice_type == 0 && r.bit()? == 1 {
					r.skip(bits * (l1 as usize + 1))?;
				}
			}
			if slice_type == 0 {
				r.bit()?; // mvd_l1_zero_flag
			}
			if pps.cabac_init {
				r.bit()?;
			}
			if slice_tmvp {
				let from_l0 = if slice_type == 0 { r.bit()? == 1 } else { true };
				if (from_l0 && l0 > 0) || (!from_l0 && l1 > 0) {
					r.ue()?;
				}
			}
			r.ue()?; // five_minus_max_num_merge_cand
		}
		r.se()?; // slice_qp_delta
		if pps.chroma_offsets {
			r.se()?;
			r.se()?;
		}
		let mut disabled = pps.deblocking_disabled;
		if pps.deblocking_override && r.bit()? == 1 {
			disabled = r.bit()? == 1;
			if !disabled {
				r.se()?;
				r.se()?;
			}
		}
		if pps.loop_filter_across_slices && (sao_luma || sao_chroma || !disabled) {
			r.bit()?;
		}
	}
	if pps.entry_points {
		let n = r.ue()?;
		if n > 0 {
			let len = r.ue()? + 1;
			if len > 32 {
				return None;
			}
			r.skip(n as usize * len as usize)?;
		}
	}
	let at = r.pos;
	let length = r.ue()?;
	r.skip(8 * length as usize)?;
	if r.bit()? != 1 {
		return None; // byte_alignment()
	}
	while r.pos % 8 != 0 {
		if r.bit()? != 0 {
			return None;
		}
	}
	Some((at, r.pos / 8))
}

/// Copies `rbsp` with bit `at` cleared.
fn clear_bit(rbsp: &[u8], at: usize) -> Vec<u8> {
	let mut out = rbsp.to_vec();
	out[at / 8] &= !(0x80 >> (at % 8));
	out
}

/// The slice header up to `at`, its byte alignment, then the slice data from byte `data`.
fn cut_extension(rbsp: &[u8], at: usize, data: usize) -> Vec<u8> {
	let mut out = rbsp[..at / 8].to_vec();
	let keep = at % 8;
	let mut last = if keep > 0 { rbsp[at / 8] & !(0xffu8 >> keep) } else { 0 };
	last |= 0x80 >> keep; // alignment_bit_equal_to_one, then zeros
	out.push(last);
	out.extend_from_slice(&rbsp[data..]);
	out
}

/// Remembers the stream's parameter sets and rewrites the access units that need it.
#[derive(Default)]
pub struct Fixer {
	sps: HashMap<u32, Sps>,
	pps: HashMap<u32, Pps>,
	/// Access units rewritten so far.
	pub fixed: u64,
}

impl Fixer {
	/// The access unit without slice header extensions, or None when it has none (or cannot be followed).
	pub fn fix(&mut self, au: &[u8]) -> Option<Vec<u8>> {
		let units = nals(au);
		// Parameter sets first: a keyframe carries them in front of its slices.
		let mut any = false;
		for nal in &units {
			let kind = nal.first().map(|b| (b >> 1) & 0x3f)?;
			match kind {
				33 => {
					if let Some((id, sps)) = parse_sps(&unescape(nal)) {
						self.sps.insert(id, sps);
					}
				}
				34 => match parse_pps(&unescape(nal)) {
					Some((id, pps)) => {
						any |= pps.strip_at.is_some();
						self.pps.insert(id, pps);
					}
					None => {
						self.pps.clear();
					}
				},
				_ => {}
			}
		}
		if !any && !self.pps.values().any(|p| p.strip_at.is_some()) {
			return None;
		}
		let mut out = Vec::with_capacity(au.len());
		for nal in &units {
			let kind = (nal[0] >> 1) & 0x3f;
			let rbsp = unescape(nal);
			let rewritten = match kind {
				34 => parse_pps(&rbsp).and_then(|(_, p)| p.strip_at).map(|at| clear_bit(&rbsp, at)),
				0..=9 | 16..=21 => {
					let pps_id = Reader { data: &rbsp, pos: 16 + 1 + (16..=23).contains(&kind) as usize }.ue();
					let pps = pps_id.and_then(|id| self.pps.get(&id)).filter(|p| p.strip_at.is_some());
					let sps = pps.and_then(|p| self.sps.get(&p.sps));
					match (pps, sps) {
						(Some(pps), Some(sps)) => match slice_extension(&rbsp, kind, pps, sps) {
							Some((at, data)) => Some(cut_extension(&rbsp, at, data)),
							None => return None, // not followed: the unit as it came
						},
						_ => None,
					}
				}
				_ => None,
			};
			out.extend_from_slice(&[0, 0, 0, 1]);
			match rewritten {
				Some(r) => escape_into(&r, &mut out),
				None => out.extend_from_slice(nal),
			}
		}
		self.fixed += 1;
		Some(out)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn cuts_at_bit_boundaries() {
		// header bits 1010 1 | extension (ignored) | data 0xAB 0xCD
		let rbsp = [0b1010_1000, 0xff, 0xab, 0xcd];
		assert_eq!(cut_extension(&rbsp, 5, 2), vec![0b1010_1100, 0xab, 0xcd]);
		// at a byte boundary: a whole alignment byte
		assert_eq!(cut_extension(&rbsp, 8, 2), vec![0b1010_1000, 0x80, 0xab, 0xcd]);
	}

	#[test]
	fn escaping_round_trips() {
		let rbsp = [0, 0, 1, 0, 0, 0, 0, 3, 5];
		let mut esc = Vec::new();
		escape_into(&rbsp, &mut esc);
		assert_eq!(esc, vec![0, 0, 3, 1, 0, 0, 3, 0, 0, 3, 3, 5]);
		assert_eq!(unescape(&esc), rbsp);
	}

	/// `PULSAR_HEVC_FIX_IN` / `_EXPECT`: a recorded stream with extensions and the same stream stripped by
	/// another tool; the rewrite must match it byte for byte.
	#[test]
	#[ignore]
	fn matches_a_reference_rewrite() {
		let input = std::fs::read(std::env::var("PULSAR_HEVC_FIX_IN").unwrap()).unwrap();
		let expect = std::fs::read(std::env::var("PULSAR_HEVC_FIX_EXPECT").unwrap()).unwrap();
		let out = Fixer::default().fix(&input).expect("rewritten");
		assert_eq!(out.len(), expect.len());
		assert!(out == expect);
	}

	#[test]
	fn a_stream_without_extensions_is_left_alone() {
		let mut f = Fixer::default();
		// PS5-encoder style stream from the sps tests has no extension: nothing to do
		assert!(f.fix(&[0, 0, 0, 1, 0x40, 0x01, 0x0c]).is_none());
	}
}
