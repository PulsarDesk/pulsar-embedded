//! What a hardware decoder has to be opened with, read from a stream's sequence parameter set
//! (ITU-T H.264 7.3.2.1.1, H.265 7.3.2.2): coded and visible size, profile, level, how many pictures the
//! stream may keep as references.

/// The facts of one stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamInfo {
	pub hevc: bool,
	/// H.264 `profile_idc`; HEVC `general_profile_idc` (1 Main, 2 Main 10).
	pub profile: u8,
	/// H.264 `level_idc`; HEVC `general_level_idc` (level × 30).
	pub level: u8,
	pub coded_width: u32,
	pub coded_height: u32,
	pub visible_width: u32,
	pub visible_height: u32,
	pub bit_depth: u8,
	/// Pictures the decoder must be able to hold besides the current one.
	pub references: u8,
}

struct Bits {
	data: Vec<u8>,
	pos: usize,
}

impl Bits {
	/// A NAL unit's payload with the emulation prevention bytes (00 00 03) taken out.
	fn new(payload: &[u8]) -> Bits {
		let mut data = Vec::with_capacity(payload.len());
		let mut zeros = 0;
		for &b in payload {
			if zeros >= 2 && b == 3 {
				zeros = 0;
				continue;
			}
			zeros = if b == 0 { zeros + 1 } else { 0 };
			data.push(b);
		}
		Bits { data, pos: 0 }
	}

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
		Some((1u32 << zeros) - 1 + self.bits(zeros)?)
	}

	fn se(&mut self) -> Option<i32> {
		let v = self.ue()?;
		Some(if v & 1 == 1 { v.div_ceil(2) as i32 } else { -((v / 2) as i32) })
	}
}

/// The NAL units of an Annex-B stream: each without its start code.
fn nals(stream: &[u8]) -> impl Iterator<Item = &[u8]> {
	let mut starts = Vec::new();
	let mut i = 0;
	while i + 3 <= stream.len() {
		if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
			starts.push((i, i + 3));
			i += 3;
		} else {
			i += 1;
		}
	}
	let ends: Vec<usize> = starts.iter().skip(1).map(|&(begin, _)| begin).chain([stream.len()]).collect();
	starts.into_iter().zip(ends).map(move |((_, from), mut to)| {
		// A 4-byte start code leaves its leading zero on the unit before it.
		while to > from && stream[to - 1] == 0 {
			to -= 1;
		}
		&stream[from..to]
	})
}

fn h264_scaling_list(r: &mut Bits, size: usize) -> Option<()> {
	let (mut last, mut next) = (8i32, 8i32);
	for _ in 0..size {
		if next != 0 {
			next = (last + r.se()? + 256) % 256;
		}
		last = if next == 0 { last } else { next };
	}
	Some(())
}

fn h264(nal: &[u8]) -> Option<StreamInfo> {
	let mut r = Bits::new(&nal[1..]);
	let profile = r.bits(8)? as u8;
	r.skip(8)?;
	let level = r.bits(8)? as u8;
	r.ue()?; // seq_parameter_set_id
	let mut chroma = 1;
	let mut depth = 8;
	if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
		chroma = r.ue()?;
		if chroma == 3 {
			r.bit()?;
		}
		depth = 8 + r.ue()?;
		r.ue()?; // bit_depth_chroma_minus8
		r.bit()?; // qpprime_y_zero_transform_bypass_flag
		if r.bit()? == 1 {
			for i in 0..if chroma == 3 { 12 } else { 8 } {
				if r.bit()? == 1 {
					h264_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
				}
			}
		}
	}
	r.ue()?; // log2_max_frame_num_minus4
	match r.ue()? {
		0 => {
			r.ue()?;
		}
		1 => {
			r.bit()?;
			r.se()?;
			r.se()?;
			for _ in 0..r.ue()? {
				r.se()?;
			}
		}
		_ => {}
	}
	let references = r.ue()?;
	r.bit()?; // gaps_in_frame_num_value_allowed_flag
	let width_mbs = r.ue()? + 1;
	let height_units = r.ue()? + 1;
	let frame_mbs_only = r.bit()?;
	if frame_mbs_only == 0 {
		r.bit()?;
	}
	r.bit()?; // direct_8x8_inference_flag
	let coded_width = width_mbs * 16;
	let coded_height = height_units * 16 * (2 - frame_mbs_only);
	let (mut crop_x, mut crop_y) = (0, 0);
	if r.bit()? == 1 {
		let (left, right, top, bottom) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
		let (unit_x, unit_y) = match chroma {
			0 => (1, 2 - frame_mbs_only),
			1 => (2, 2 * (2 - frame_mbs_only)),
			2 => (2, 2 - frame_mbs_only),
			_ => (1, 2 - frame_mbs_only),
		};
		crop_x = (left + right) * unit_x;
		crop_y = (top + bottom) * unit_y;
	}
	Some(StreamInfo {
		hevc: false,
		profile,
		level,
		coded_width,
		coded_height,
		visible_width: coded_width.checked_sub(crop_x)?,
		visible_height: coded_height.checked_sub(crop_y)?,
		bit_depth: depth as u8,
		references: references.min(16) as u8,
	})
}

fn hevc(nal: &[u8]) -> Option<StreamInfo> {
	let mut r = Bits::new(&nal[2..]);
	r.bits(4)?; // sps_video_parameter_set_id
	let sub_layers = r.bits(3)?; // sps_max_sub_layers_minus1
	r.bit()?; // sps_temporal_id_nesting_flag
	r.bits(3)?; // general_profile_space, general_tier_flag
	let profile = r.bits(5)? as u8;
	r.skip(32 + 48)?; // compatibility flags, constraint flags
	let level = r.bits(8)? as u8;
	let mut present = Vec::new();
	for _ in 0..sub_layers {
		present.push((r.bit()?, r.bit()?));
	}
	if sub_layers > 0 {
		r.skip(2 * (8 - sub_layers as usize))?;
	}
	for (profile_present, level_present) in present {
		if profile_present == 1 {
			r.skip(88)?;
		}
		if level_present == 1 {
			r.skip(8)?;
		}
	}
	r.ue()?; // sps_seq_parameter_set_id
	let chroma = r.ue()?;
	if chroma == 3 {
		r.bit()?;
	}
	let coded_width = r.ue()?;
	let coded_height = r.ue()?;
	let (mut crop_x, mut crop_y) = (0, 0);
	if r.bit()? == 1 {
		let (left, right, top, bottom) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
		let (unit_x, unit_y) = match chroma {
			1 => (2, 2),
			2 => (2, 1),
			_ => (1, 1),
		};
		crop_x = (left + right) * unit_x;
		crop_y = (top + bottom) * unit_y;
	}
	let depth = 8 + r.ue()?;
	r.ue()?; // bit_depth_chroma_minus8
	r.ue()?; // log2_max_pic_order_cnt_lsb_minus4
	let all_layers = r.bit()?;
	let mut buffering = 0;
	for _ in if all_layers == 1 { 0 } else { sub_layers }..=sub_layers {
		buffering = buffering.max(r.ue()? + 1); // sps_max_dec_pic_buffering_minus1
		r.ue()?;
		r.ue()?;
	}
	Some(StreamInfo {
		hevc: true,
		profile,
		level,
		coded_width,
		coded_height,
		visible_width: coded_width.checked_sub(crop_x)?,
		visible_height: coded_height.checked_sub(crop_y)?,
		bit_depth: depth as u8,
		// The buffering count includes the current picture.
		references: buffering.saturating_sub(1).min(16) as u8,
	})
}

/// The stream's facts from the first sequence parameter set in `unit` (an Annex-B access unit), if it has one.
pub fn stream_info(unit: &[u8], is_hevc: bool) -> Option<StreamInfo> {
	for nal in nals(unit) {
		if nal.len() < 4 {
			continue;
		}
		if is_hevc && (nal[0] >> 1) & 0x3f == 33 {
			return hevc(nal);
		}
		if !is_hevc && nal[0] & 0x1f == 7 {
			return h264(nal);
		}
	}
	None
}

#[cfg(test)]
mod tests {
	use super::*;

	// Parameter sets (VPS / SPS / PPS only, no picture) from the PS5's own encoder (firmware 13.60); ffprobe gives
	// the same numbers.
	#[test]
	fn ps5_h264_1080p() {
		let info = stream_info(include_bytes!("../tests/data/h264-1080p-ps.h264"), false).unwrap();
		assert_eq!(info, StreamInfo { hevc: false, profile: 77, level: 50, coded_width: 1920, coded_height: 1088, visible_width: 1920, visible_height: 1080, bit_depth: 8, references: 1 });
	}

	#[test]
	fn ps5_hevc_1080p_keeps_nine_references() {
		let info = stream_info(include_bytes!("../tests/data/hevc-1080p-ps.h265"), true).unwrap();
		assert_eq!(info, StreamInfo { hevc: true, profile: 1, level: 150, coded_width: 1920, coded_height: 1088, visible_width: 1920, visible_height: 1080, bit_depth: 8, references: 9 });
	}

	#[test]
	fn ps5_hevc_2160p() {
		let info = stream_info(include_bytes!("../tests/data/hevc-2160p-ps.h265"), true).unwrap();
		assert_eq!((info.level, info.coded_width, info.coded_height, info.visible_height, info.references), (180, 3840, 2160, 2160, 9));
	}

	#[test]
	fn no_parameter_set_no_answer() {
		assert_eq!(stream_info(&[0, 0, 0, 1, 0x02, 0x01, 0xd0, 0x10], true), None);
		assert_eq!(stream_info(&[], false), None);
	}
}

#[cfg(test)]
mod sample_probe {
	/// `PULSAR_SAMPLE=/path/x.h265 cargo test -p pulsar-ps5-host -- --ignored sample_info --nocapture`
	#[test]
	#[ignore]
	fn sample_info() {
		let data = std::fs::read(std::env::var("PULSAR_SAMPLE").expect("PULSAR_SAMPLE")).unwrap();
		println!("{:?}", super::stream_info(&data[..4096.min(data.len())], true));
	}
}
