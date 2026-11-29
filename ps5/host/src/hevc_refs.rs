//! Which pictures an HEVC frame predicts from, read from its slice header (ITU-T H.265, 7.3.6.1 and 7.3.7).
//!
//! After `sceAvcap2SetInvalidFrame` the console's encoder switches to an older reference, but nothing in the
//! frame's descriptor says which frame is the first to do so (a frame already in the pipeline may still use
//! the lost ones). The reference picture set in the slice header does: the first frame whose used references
//! all lie before the loss is the one a client can decode again.
//!
//! Written for the stream the PS5 encoder produces (checked against captured streams in the tests): one
//! slice per frame, 4-bit picture order count, no reference picture sets in the SPS, no extra slice-header
//! bits, picture order counts and frame counters advancing together. Anything else parses as `None`.

/// Bits of `slice_pic_order_cnt_lsb` in the console's streams (`log2_max_pic_order_cnt_lsb_minus4 = 0`).
const POC_BITS: u32 = 4;

struct Bits<'a> {
	data: &'a [u8],
	pos: usize,
}

impl Bits<'_> {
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

	/// Exp-Golomb `ue(v)`.
	fn ue(&mut self) -> Option<u32> {
		let mut zeros = 0;
		while self.bit()? == 0 {
			zeros += 1;
			if zeros > 31 {
				return None;
			}
		}
		Some((1u32 << zeros) - 1 + self.bits(zeros)?)
	}
}

/// The first NAL unit of an Annex-B access unit that is a slice (type 0–31): its bytes after the start code.
fn first_slice(au: &[u8]) -> Option<&[u8]> {
	let mut i = 0;
	while i + 3 < au.len() {
		if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
			let nal = &au[i + 3..];
			if nal.len() >= 3 && (nal[0] >> 1) & 0x3f < 32 {
				return Some(nal);
			}
			i += 3;
		} else {
			i += 1;
		}
	}
	None
}

/// How many frames back each reference this frame **uses** lies (1 = the frame before). `Some(vec![])` for a
/// keyframe; `None` when the header is not of the expected shape.
pub fn used_references(au: &[u8]) -> Option<Vec<u32>> {
	let nal = first_slice(au)?;
	let nal_type = (nal[0] >> 1) & 0x3f;
	// The header's first bytes, without emulation prevention (00 00 03).
	let mut rbsp = Vec::with_capacity(48);
	let mut zeros = 0;
	for &b in nal[2..].iter().take(64) {
		if zeros >= 2 && b == 3 {
			zeros = 0;
			continue;
		}
		zeros = if b == 0 { zeros + 1 } else { 0 };
		rbsp.push(b);
	}
	let mut r = Bits { data: &rbsp, pos: 0 };
	if r.bit()? != 1 {
		return None; // not the first slice segment of the picture
	}
	let irap = (16..=23).contains(&nal_type);
	if irap {
		r.bit()?; // no_output_of_prior_pics_flag
	}
	r.ue()?; // slice_pic_parameter_set_id
	r.ue()?; // slice_type
	if nal_type == 19 || nal_type == 20 {
		return Some(Vec::new());
	}
	r.bits(POC_BITS)?;
	if r.bit()? != 0 {
		return None; // a set from the SPS: the console's streams carry none
	}
	let negative = r.ue()?;
	let positive = r.ue()?;
	if negative > 16 || positive != 0 {
		return None;
	}
	let mut used = Vec::new();
	let mut back = 0;
	for _ in 0..negative {
		back += r.ue()? + 1;
		if r.bit()? == 1 {
			used.push(back);
		}
	}
	Some(used)
}

/// Follows one invalidation: the encoder was told that the frames from `first_lost` on are gone.
#[derive(Clone, Copy, Debug)]
pub struct Pending {
	pub first_lost: u32,
	/// Frames read since the call.
	seen: u32,
}

/// What a frame read after the call means for the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
	/// Still predicts from a lost frame (or cannot be read): keep waiting.
	NotYet,
	/// Predicts only from frames before the loss: the client can go on from here.
	Recovered,
	/// No such frame came soon enough: only a keyframe helps now.
	GaveUp,
}

impl Pending {
	pub fn new(first_lost: u32) -> Pending {
		Pending { first_lost, seen: 0 }
	}

	/// A frame read after the call, with its counter.
	pub fn frame(&mut self, counter: u32, au: &[u8], keyframe: bool) -> Verdict {
		if keyframe {
			return Verdict::Recovered;
		}
		self.seen += 1;
		if counter >= self.first_lost {
			if let Some(refs) = used_references(au) {
				if !refs.is_empty() && refs.iter().all(|&back| counter.checked_sub(back).is_some_and(|r| r < self.first_lost)) {
					return Verdict::Recovered;
				}
			}
		}
		// The encoder answers within a frame or two; a client that waits longer has lost too many frames.
		if self.seen >= 4 {
			Verdict::GaveUp
		} else {
			Verdict::NotYet
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Splits an Annex-B stream into frames at each slice NAL (parameter sets stay with the slice after them).
	fn frames(stream: &[u8]) -> Vec<&[u8]> {
		let mut starts = vec![];
		let mut i = 0;
		while i + 4 <= stream.len() {
			if stream[i..i + 4] == [0, 0, 0, 1] {
				starts.push(i);
				i += 4;
			} else {
				i += 1;
			}
		}
		let mut out = vec![];
		let mut begin = 0;
		for (k, &s) in starts.iter().enumerate() {
			let nal_type = (stream[s + 4] >> 1) & 0x3f;
			if nal_type < 32 {
				let end = starts.get(k + 1).copied().unwrap_or(stream.len());
				out.push(&stream[begin..end]);
				begin = end;
			}
		}
		out
	}

	/// The PS5 recording `tests/data/rfi-full.h265` (it shows a real console's home screen, so it is not in the
	/// public repository): `None` without it, and the tests using it say so and pass.
	fn rfi_recording() -> Option<Vec<u8>> {
		let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/rfi-full.h265");
		let data = std::fs::read(path).ok();
		if data.is_none() {
			eprintln!("skipped: no PS5 recording tests/data/rfi-full.h265 (not in the public repository)");
		}
		data
	}

	/// A stream captured on a PS5 (13.60, `full` record): the encoder was told after frame 100 that frame 100
	/// was lost, and after frame 202 that the frames from 200 on were (latency-probe E2).
	#[test]
	fn the_frame_after_an_invalidation_skips_the_lost_ones() {
		let Some(stream) = rfi_recording() else { return };
		let f = frames(&stream);
		assert_eq!(f.len(), 400);
		assert_eq!(used_references(f[0]), Some(vec![]));
		// Ordinary frames predict from the one before.
		for i in [1, 50, 99, 100, 150, 199, 200, 201, 202, 250, 399] {
			assert_eq!(used_references(f[i]), Some(vec![1]), "frame {i}");
		}
		// After the calls: one lost frame is stepped over, then three.
		assert_eq!(used_references(f[101]), Some(vec![2]));
		assert_eq!(used_references(f[203]), Some(vec![4]));
		assert_eq!(used_references(f[102]), Some(vec![1]));
	}

	#[test]
	fn pending_finds_the_recovery_frame() {
		let Some(stream) = rfi_recording() else { return };
		let f = frames(&stream);
		// Counters are 1-based: frame i has counter i + 1.
		let mut p = Pending::new(201);
		assert_eq!(p.frame(204, f[203], false), Verdict::Recovered);
		// A frame that still uses a lost one is not it; four of them give up.
		let mut p = Pending::new(151);
		for i in 151..154 {
			assert_eq!(p.frame(i as u32 + 1, f[i], false), Verdict::NotYet);
		}
		assert_eq!(p.frame(155, f[154], false), Verdict::GaveUp);
		assert_eq!(Pending::new(10).frame(11, f[0], true), Verdict::Recovered);
	}
}
