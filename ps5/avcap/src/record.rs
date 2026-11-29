//! The OpenVideo record (docs/spec/avcap2.md). Pure code: built and tested on any system.

/// Stream codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
	H264,
	Hevc,
}

/// Capture size, as the console's size classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Size {
	P360 = 1,
	P540 = 2,
	P720 = 3,
	P1080 = 4,
	P1440 = 5,
	P2160 = 6,
}

impl Size {
	pub fn dimensions(self) -> (u32, u32) {
		match self {
			Size::P360 => (640, 360),
			Size::P540 => (960, 540),
			Size::P720 => (1280, 720),
			Size::P1080 => (1920, 1080),
			Size::P1440 => (2560, 1440),
			Size::P2160 => (3840, 2160),
		}
	}

	/// The largest class that fits inside `width` x `height` (at least 360p).
	pub fn fitting(width: u32, height: u32) -> Size {
		let all = [Size::P2160, Size::P1440, Size::P1080, Size::P720, Size::P540, Size::P360];
		for s in all {
			let (w, h) = s.dimensions();
			if w <= width && h <= height {
				return s;
			}
		}
		Size::P360
	}

	/// The class with exactly this height, if any.
	pub fn from_height(height: u32) -> Option<Size> {
		[Size::P360, Size::P540, Size::P720, Size::P1080, Size::P1440, Size::P2160].into_iter().find(|s| s.dimensions().1 == height)
	}
}

/// What a video session is opened with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoConfig {
	pub codec: Codec,
	pub size: Size,
	/// 59.94 fps when true, 29.97 otherwise. 30 fps costs latency with a game in front: keep true.
	pub fps60: bool,
	/// Opening average, bit/s.
	pub average_bps: u32,
	/// Opening peak, bit/s: the ceiling for the whole session.
	pub peak_bps: u32,
	/// HEVC Main 10 (BT.2020 PQ). Untested on 13.60.
	pub ten_bit: bool,
}

/// Largest record of any supported firmware.
pub const RECORD_CAPACITY: usize = 0x300;

/// How far the fields from 0x198 on are moved on this firmware, or `None` when the record of this firmware is
/// not implemented (below 11.00 it has another shape, 14.x is unknown).
pub fn record_shift(firmware: u32) -> Option<usize> {
	match firmware {
		0x1100_0000..=0x133f_ffff => Some(0),
		0x1340_0000..=0x13ff_ffff => Some(8),
		_ => None,
	}
}

/// The ResourceArbitrator id a session of this size asks for.
pub fn resource_id(size: Size) -> i32 {
	if size >= Size::P1440 {
		182
	} else {
		180
	}
}

fn put32(p: &mut [u8], at: usize, v: u32) {
	p[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(p: &mut [u8], at: usize, v: u64) {
	p[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// Where the encoder-memory block sits: (header, flag, first output, second output).
pub fn memory_offsets(shift: usize) -> (usize, usize, usize, usize) {
	(0x198 + shift, 0x1a0 + shift, 0x1a8 + shift, 0x1c8 + shift)
}

/// Fills `p` (zeroed first) and returns the record's length. `output_mode` is sceAvcap2GetVideoOutMode's value.
pub fn build(p: &mut [u8; RECORD_CAPACITY], c: &VideoConfig, shift: usize, output_mode: u32) -> usize {
	p.fill(0);
	let len = 0x2e0 + shift;
	let s = shift;
	let fps: u64 = if c.fps60 { 60 } else { 30 };
	// Block sizes.
	put64(p, 0, len as u64);
	for (at, size) in [(8, 0x28u64), (0x30, 0x58), (0x38, 0x18), (0x50, 0x10), (0x88, 0x30), (0xc0, 0x20), (0xe0, 0x20), (0x100, 0x20), (0x120, 0x18)] {
		put64(p, at, size);
	}
	put64(p, 0xb8, 0xe0 + shift as u64);
	for (at, size) in [(0x1e8, 0xf8u64), (0x1f0, 0x28), (0x218, 0x88), (0x2a8, 0x10)] {
		put64(p, at + s, size);
	}
	let hevc = c.codec == Codec::Hevc;
	put32(p, 0x14, if hevc && c.size >= Size::P1440 { 6 } else { 2 });
	put32(p, 0x18, c.size as u32);
	put32(p, 0x1c, c.fps60 as u32);
	put32(p, 0x20, c.ten_bit as u32);
	put32(p, 0x24, hevc as u32);
	put32(p, 0x28, resource_id(c.size) as u32);
	put32(p, 0x94, (fps * 10) as u32);
	put32(p, 0xc8, c.average_bps);
	put32(p, 0xcc, c.peak_bps);
	put32(p, 0xd0, (c.peak_bps as u64 * 1001 / (fps * 1000)) as u32);
	put32(p, 0x2a0 + s, output_mode);
	put32(p, 0x2a4 + s, 2);
	put32(p, 0x2b0 + s, 1);
	p[0x2b4 + s] = 1;
	if hevc {
		put32(p, 0x44, 1);
		put32(p, 0x48, 1);
		p[0x58] = 1;
		put32(p, 0x5c, 9);
		put64(p, 0x60, 0x18);
		p[0x68] = 1;
		put32(p, 0x98, 1);
		put32(p, 0xd4, 35);
		put32(p, 0xd8, 0x33);
		p[0x108] = 1;
		let budget = [0, 0x20000, 0x20000, 0x40000, 0x60000, 0xc0000, 0x100000][c.size as usize];
		put32(p, 0x10c, budget);
		p[0x128] = 1;
		put32(p, 0x12c, 0x19);
		put64(p, 0x188, 0x10);
		p[0x190] = 1;
		put32(p, 0x194, 1);
		p[0x220 + s..0x220 + s + 0x80].fill(0xff);
		put64(p, 0x2b8 + s, 0x10);
		put32(p, 0x2c0 + s, 1);
		put32(p, 0x2c4 + s, 0x6e);
	}
	len
}

/// The encoder-memory request for an HEVC record, and the two record fields that announce the block.
pub fn memory_request(p: &mut [u8; RECORD_CAPACITY], shift: usize) -> [u8; 0x90] {
	let mut req = [0u8; 0x90];
	put64(&mut req, 0, 0x90);
	req[8..0x30].copy_from_slice(&p[8..0x30]);
	req[0x30..0x88].copy_from_slice(&p[0x30..0x88]);
	let (header, flag, _, _) = memory_offsets(shift);
	put64(p, header, 0x50);
	put32(p, flag, 1);
	req
}

/// Output-mode bits (sceAvcap2GetVideoOutMode).
pub mod out_mode {
	pub const VR: u32 = 0x3;
	pub const HDR: u32 = 0x4;
	pub const SCAN_4K: u32 = 0x8;
	pub const HZ60: u32 = 0x10;
	pub const WQHD: u32 = 0x20;
	pub const HZ120: u32 = 0x40;
}

/// Whether the output can hold a capture of this size: 4K needs the 4K scan-in bit, 1440p the WQHD bit. A mode
/// of 0 (not known yet) says nothing.
pub fn output_holds(mode: u32, size: Size) -> bool {
	match size {
		_ if mode == 0 => true,
		Size::P2160 => mode & out_mode::SCAN_4K != 0,
		Size::P1440 => mode & out_mode::WQHD != 0,
		_ => true,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn u32_at(p: &[u8], at: usize) -> u32 {
		u32::from_le_bytes(p[at..at + 4].try_into().unwrap())
	}
	fn u64_at(p: &[u8], at: usize) -> u64 {
		u64::from_le_bytes(p[at..at + 8].try_into().unwrap())
	}

	#[test]
	fn h264_1080p60_on_13_60() {
		let mut p = [0u8; RECORD_CAPACITY];
		let c = VideoConfig { codec: Codec::H264, size: Size::P1080, fps60: true, average_bps: 20_000_000, peak_bps: 30_000_000, ten_bit: false };
		let len = build(&mut p, &c, record_shift(0x1360_0007).unwrap(), 0x13c);
		assert_eq!(len, 0x2e8);
		assert_eq!(u64_at(&p, 0), 0x2e8);
		assert_eq!(u64_at(&p, 0xb8), 0xe8);
		assert_eq!(u64_at(&p, 0x1f0), 0xf8); // 0x1e8 moved by 8
		assert_eq!(u32_at(&p, 0x14), 2);
		assert_eq!(u32_at(&p, 0x18), 4);
		assert_eq!(u32_at(&p, 0x1c), 1);
		assert_eq!(u32_at(&p, 0x24), 0);
		assert_eq!(u32_at(&p, 0x28), 180);
		assert_eq!(u32_at(&p, 0x94), 600);
		assert_eq!(u32_at(&p, 0xd0), 500_500);
		assert_eq!(u32_at(&p, 0x2a8), 0x13c);
		assert_eq!(u32_at(&p, 0x2ac), 2);
		assert_eq!(p[0x2bc], 1);
		assert_eq!(u32_at(&p, 0x44), 0); // HEVC-only fields stay clear
	}

	#[test]
	fn hevc_2160p_asks_for_the_large_resource_and_memory() {
		let mut p = [0u8; RECORD_CAPACITY];
		let c = VideoConfig { codec: Codec::Hevc, size: Size::P2160, fps60: true, average_bps: 50_000_000, peak_bps: 75_000_000, ten_bit: false };
		let shift = record_shift(0x1300_0000).unwrap();
		build(&mut p, &c, shift, 0x138);
		assert_eq!(u32_at(&p, 0x14), 6);
		assert_eq!(u32_at(&p, 0x28), 182);
		assert_eq!(u32_at(&p, 0x10c), 0x100000);
		assert_eq!(p[0x220], 0xff);
		assert_eq!(p[0x29f], 0xff);
		assert_eq!(u32_at(&p, 0x2c4), 0x6e);
		let req = memory_request(&mut p, shift);
		assert_eq!(u64_at(&req, 0), 0x90);
		assert_eq!(u64_at(&req, 8), 0x28);
		assert_eq!(u64_at(&p, 0x198), 0x50);
		assert_eq!(u32_at(&p, 0x1a0), 1);
	}

	#[test]
	fn sizes() {
		assert_eq!(Size::fitting(1920, 1080), Size::P1080);
		assert_eq!(Size::fitting(2560, 1600), Size::P1440);
		assert_eq!(Size::fitting(1366, 768), Size::P720);
		assert_eq!(Size::from_height(2160), Some(Size::P2160));
		assert!(record_shift(0x1020_0000).is_none());
		assert!(!output_holds(0x144, Size::P2160));
		assert!(output_holds(0x13c, Size::P2160));
	}
}
