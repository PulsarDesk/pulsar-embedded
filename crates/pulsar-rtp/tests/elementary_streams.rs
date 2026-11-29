//! Round trips over real PS5 hardware-encoder output (`tests/data/`, captured on a PS5 with
//! firmware 13.60: 1080p60, one slice per frame, no B-frames, no access-unit delimiters,
//! parameter sets only in front of the first IDR).
//!
//! The recordings show a real console's home screen, so they are not in the public repository: put them in
//! `tests/data/` to run these tests; without them each test says so and passes.

use std::time::{Duration, Instant};

use pulsar_rtp::annexb::{self, AccessUnitSplitter, ParamSets};
use pulsar_rtp::rtp::Header;
use pulsar_rtp::{micros_to_90k, Codec, Depacketizer, VideoPacketizer, VideoReceiver, RTP_MAX_PACKET, VIDEO_PAYLOAD_TYPE};

/// A recording from `tests/data/`, read once; `None` when it is not there.
fn recording(name: &str) -> Option<&'static [u8]> {
	let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name);
	std::fs::read(path).ok().map(|v| &*Box::leak(v.into_boxed_slice()))
}

fn streams() -> Vec<(Codec, &'static [u8], usize)> {
	let found: Vec<_> = [(Codec::H264, "ps5-1080p60.h264", 420), (Codec::H265, "ps5-1080p60.h265", 400)]
		.into_iter()
		.filter_map(|(codec, name, frames)| recording(name).map(|es| (codec, es, frames)))
		.collect();
	if found.is_empty() {
		eprintln!("skipped: no PS5 recordings in tests/data (not in the public repository)");
	}
	found
}

/// The capture timestamp of frame `i` at 59.94 fps (µs).
fn capture_micros(i: usize) -> u64 {
	i as u64 * 1_001_000 / 60
}

/// Tiny deterministic generator (tests must not depend on a random crate).
struct Lcg(u64);
impl Lcg {
	fn next(&mut self) -> u32 {
		self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
		(self.0 >> 33) as u32
	}
}

/// Packetize every access unit of a stream the way a host does (parameter sets cached and put
/// in front of bare keyframes). Returns `(the access units as sent, their packets)`.
fn packetize(codec: Codec, es: &[u8]) -> (Vec<Vec<u8>>, Vec<Vec<Vec<u8>>>) {
	let mut ps = ParamSets::new(codec);
	let mut p = VideoPacketizer::with_ids(codec, 0x1234_5678, 65_000);
	let mut sent = Vec::new();
	let mut pkts = Vec::new();
	for (i, au) in AccessUnitSplitter::split(codec, es).into_iter().enumerate() {
		let mut au = au.to_vec();
		ps.apply(&mut au);
		let mut out = Vec::new();
		p.packetize(&au, micros_to_90k(capture_micros(i)), i as u64, &mut out);
		sent.push(au);
		pkts.push(out);
	}
	(sent, pkts)
}

#[test]
fn the_samples_split_into_one_access_unit_per_frame() {
	for (codec, es, frames) in streams() {
		let aus = AccessUnitSplitter::split(codec, es);
		assert_eq!(aus.len(), frames, "{codec:?}");
		assert_eq!(aus.concat(), es, "{codec:?}: the access units add up to the stream");
		// What the PS5 encoder writes: 4-byte start codes, no trailing zeros, no delimiters —
		// so the normalized form is the stream itself.
		for au in &aus {
			assert_eq!(annexb::normalize(au), *au);
		}
		assert!(annexb::au_has_irap(codec, aus[0]), "{codec:?} starts on an IDR");
		assert!(annexb::au_is_keyframe(codec, aus[0]));
	}
}

#[test]
fn bare_keyframes_get_the_cached_parameter_sets() {
	// H.265 sample: IDR at frames 0 and 2, VPS/SPS/PPS only in front of frame 0.
	let Some(h265) = recording("ps5-1080p60.h265") else {
		eprintln!("skipped: no PS5 recording in tests/data (not in the public repository)");
		return;
	};
	let aus = AccessUnitSplitter::split(Codec::H265, h265);
	assert!(annexb::au_has_irap(Codec::H265, aus[2]));
	let types = |au: &[u8]| annexb::nals(au).map(|n| (n[0] >> 1) & 0x3F).collect::<Vec<_>>();
	assert_eq!(types(aus[0]), vec![32, 33, 34, 20]);
	assert_eq!(types(aus[2]), vec![20], "the encoder repeats no parameter sets");
	let (sent, _) = packetize(Codec::H265, h265);
	assert_eq!(types(&sent[2]), vec![32, 33, 34, 20]);
	assert_eq!(&sent[2][sent[2].len() - aus[2].len()..], aus[2]);
	// H.264 sample: IDR at frames 0 and 123.
	let Some(h264) = recording("ps5-1080p60.h264") else { return };
	let aus = AccessUnitSplitter::split(Codec::H264, h264);
	let types = |au: &[u8]| annexb::nals(au).map(|n| n[0] & 0x1F).collect::<Vec<_>>();
	assert_eq!(types(aus[123]), vec![5]);
	let (sent, _) = packetize(Codec::H264, h264);
	assert_eq!(types(&sent[123]), vec![7, 8, 5]);
	assert_eq!(sent[1], aus[1], "other frames are untouched");
}

#[test]
fn packets_follow_the_wire_contract() {
	for (codec, es, _) in streams() {
		let (_, pkts) = packetize(codec, es);
		let mut expect_seq = 65_000u16;
		let mut last_ts = None;
		for (i, frame) in pkts.iter().enumerate() {
			assert!(!frame.is_empty());
			for (j, pkt) in frame.iter().enumerate() {
				assert!(pkt.len() <= RTP_MAX_PACKET, "{codec:?} frame {i}: {} bytes", pkt.len());
				assert_eq!(pkt[0], 0x80, "V=2, no padding / extension / CSRC");
				let h = Header::parse(pkt).unwrap();
				assert_eq!(h.payload_type, VIDEO_PAYLOAD_TYPE);
				assert_eq!(h.ssrc, 0x1234_5678);
				assert_eq!(h.seq, expect_seq);
				expect_seq = expect_seq.wrapping_add(1);
				assert_eq!(h.marker, j == frame.len() - 1, "marker on the last packet only");
				assert_eq!(h.timestamp, micros_to_90k(capture_micros(i)));
			}
			let ts = micros_to_90k(capture_micros(i));
			if let Some(prev) = last_ts {
				assert!(ts > prev, "timestamps increase");
				assert!((1501..=1502).contains(&(ts - prev)), "59.94 fps at 90 kHz");
			}
			last_ts = Some(ts);
		}
		assert!(expect_seq < 65_000, "the sequence number wrapped during the test");
	}
}

#[test]
fn depacketizing_returns_byte_identical_access_units() {
	for (codec, es, frames) in streams() {
		let (sent, pkts) = packetize(codec, es);
		let mut d = Depacketizer::new(codec);
		let mut got = 0;
		for (i, frame) in pkts.iter().enumerate() {
			let mut out = None;
			for pkt in frame {
				if let Some(au) = d.push(pkt) {
					assert!(out.is_none(), "one access unit per frame");
					out = Some(au);
				}
			}
			let au = out.unwrap_or_else(|| panic!("{codec:?} frame {i}: no access unit"));
			assert_eq!(au, sent[i], "{codec:?} frame {i}");
			assert_eq!(d.au_ts(), micros_to_90k(capture_micros(i)));
			assert_eq!(d.au_keyframe(), annexb::au_has_irap(codec, &sent[i]), "{codec:?} frame {i}");
			assert!(!d.au_recovery_tag());
			got += 1;
		}
		assert_eq!(got, frames);
	}
}

#[test]
fn the_receiver_reorders_a_shuffled_stream() {
	for (codec, es, frames) in streams() {
		let (sent, pkts) = packetize(codec, es);
		let mut all: Vec<Vec<u8>> = pkts.concat();
		// Swap neighbours up to 6 packets apart, the way a multi-path link reorders.
		let mut rng = Lcg(7);
		let mut i = 0;
		while i + 8 < all.len() {
			if rng.next().is_multiple_of(4) {
				let j = i + 1 + (rng.next() % 6) as usize;
				all.swap(i, j);
			}
			i += 3;
		}
		let mut r = VideoReceiver::new(codec, false);
		let t0 = Instant::now();
		let mut out = Vec::new();
		for (n, pkt) in all.iter().enumerate() {
			// 100 µs per packet: far inside the hold window.
			let now = t0 + Duration::from_micros(n as u64 * 100);
			r.push(pkt, now);
			while let Some(au) = r.poll(now) {
				out.push(au);
			}
		}
		assert_eq!(out.len(), frames, "{codec:?}");
		for (i, au) in out.iter().enumerate() {
			assert_eq!(au.data, sent[i], "{codec:?} frame {i}");
		}
		let ev = r.take_events();
		assert_eq!((ev.gaps, ev.dropped), (0, 0), "{codec:?}: reordering is not loss");
	}
}

#[test]
fn after_a_loss_the_receiver_resumes_at_the_next_keyframe() {
	// H.264 sample: IDR at frames 0 and 123. Lose one packet of frame 60.
	let Some(h264) = recording("ps5-1080p60.h264") else {
		eprintln!("skipped: no PS5 recording in tests/data (not in the public repository)");
		return;
	};
	let (sent, pkts) = packetize(Codec::H264, h264);
	let mut r = VideoReceiver::new(Codec::H264, false);
	r.set_max_delay_ms(60.0);
	let t0 = Instant::now();
	let mut out = Vec::new();
	let mut wanted_at = None;
	for (i, frame) in pkts.iter().enumerate() {
		// One frame every 16.7 ms.
		let now = t0 + Duration::from_micros(capture_micros(i));
		for (j, pkt) in frame.iter().enumerate() {
			if i == 60 && j == 0 {
				continue;
			}
			r.push(pkt, now);
		}
		while let Some(au) = r.poll(now) {
			out.push((i, au));
		}
		if r.wants_keyframe() && wanted_at.is_none() {
			wanted_at = Some(i);
		}
	}
	// Frames 0..=59 arrive, 60..=122 are dropped (torn / no reference), 123.. resume.
	let delivered: Vec<u64> =
		out.iter().map(|(_, au)| sent.iter().position(|s| *s == au.data).expect("byte-identical") as u64).collect();
	let expect: Vec<u64> = (0..60).chain(123..420).collect();
	assert_eq!(delivered, expect);
	let resume = out.iter().find(|(_, au)| au.rtp_ts == micros_to_90k(capture_micros(123))).unwrap();
	assert!(resume.1.keyframe && resume.1.discontinuity);
	// The hole was given up on ~60 ms (4 frames) after it appeared, and a keyframe was wanted.
	let wanted_at = wanted_at.expect("a keyframe was wanted");
	assert!((63..=66).contains(&wanted_at), "wanted at frame {wanted_at}");
	assert!(!r.wants_keyframe(), "the keyframe at 123 ended the wait");
}

#[test]
fn rfi_resumes_at_a_tagged_frame_of_the_real_stream() {
	// H.265 sample. The host "invalidates" frame 30 and tags frame 33 as the recovery frame
	// (the bitstream is not really re-encoded: this checks the transport, not the decoder).
	let codec = Codec::H265;
	let mut ps = ParamSets::new(codec);
	let mut p = VideoPacketizer::with_ids(codec, 9, 500);
	let mut sent = Vec::new();
	let mut pkts = Vec::new();
	let Some(h265) = recording("ps5-1080p60.h265") else {
		eprintln!("skipped: no PS5 recording in tests/data (not in the public repository)");
		return;
	};
	for (i, au) in AccessUnitSplitter::split(codec, h265).into_iter().enumerate().take(60) {
		let mut au = au.to_vec();
		ps.apply(&mut au);
		if i == 33 {
			let mut tagged = annexb::recovery_sei(codec);
			tagged.extend_from_slice(&au);
			au = tagged;
		}
		let mut out = Vec::new();
		p.packetize(&au, micros_to_90k(capture_micros(i)), i as u64, &mut out);
		sent.push(au);
		pkts.push(out);
	}
	let mut r = VideoReceiver::new(codec, true);
	r.set_max_delay_ms(200.0);
	let t0 = Instant::now();
	let mut out = Vec::new();
	let mut report = None;
	for (i, frame) in pkts.iter().enumerate() {
		let now = t0 + Duration::from_micros(capture_micros(i));
		for (j, pkt) in frame.iter().enumerate() {
			if i == 30 && j == frame.len() / 2 {
				continue;
			}
			r.push(pkt, now);
		}
		while let Some(au) = r.poll(now) {
			out.push(au);
		}
		if let Some(range) = r.take_rfi_request() {
			assert!(report.is_none(), "one report for one hole");
			report = Some((i, range));
		}
	}
	// The hole is reported at the first poll after the reorder wait (3 ms) that sees a packet
	// behind it: one frame later — two when the lost packet was the whole frame, since the hole
	// only shows when the next frame arrives.
	let (at, (first, last)) = report.expect("the hole was reported");
	assert_eq!(at, if pkts[30].len() == 1 { 32 } else { 31 });
	let lost = p.frames_in_seq_range(first, last);
	assert_eq!(lost.iter().map(|f| f.tag).collect::<Vec<_>>(), vec![30], "the range maps to frame 30");
	// Delivered: 0..=29, then the tagged frame 33 and everything after it. No keyframe wanted.
	let delivered: Vec<usize> =
		out.iter().map(|au| sent.iter().position(|s| *s == au.data).expect("byte-identical")).collect();
	let expect: Vec<usize> = (0..30).chain(33..60).collect();
	assert_eq!(delivered, expect);
	assert!(out[30].recovery_point && out[30].discontinuity);
	assert!(!r.wants_keyframe());
}
