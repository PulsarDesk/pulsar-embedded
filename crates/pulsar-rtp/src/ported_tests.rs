//! The unit tests of `pulsar-mobile/mobile/src/rtp.rs`, kept whole so the adapted code is held
//! to the behaviour of the client it came from.

#[cfg(test)]
mod tests {
	use crate::annexb::*;
	use crate::depacketizer::*;
	use crate::reorder::*;
	use crate::rfi::*;
	use crate::rtp::payload as rtp_payload;
	use crate::Codec;
	use std::time::{Duration, Instant};

	/// Build an RTP datagram (no CSRC, no extension) around a payload.
	fn rtp(marker: bool, ts: u32, seq: u16, payload: &[u8]) -> Vec<u8> {
		let mut p = vec![0x80, if marker { 0x80 | 96 } else { 96 }];
		p.extend_from_slice(&seq.to_be_bytes());
		p.extend_from_slice(&ts.to_be_bytes());
		p.extend_from_slice(&[0, 0, 0, 0]); // SSRC
		p.extend_from_slice(payload);
		p
	}

	fn annexb(nals: &[&[u8]]) -> Vec<u8> {
		let mut v = Vec::new();
		for n in nals {
			v.extend_from_slice(&START_CODE);
			v.extend_from_slice(n);
		}
		v
	}

	#[test]
	fn rtp_payload_strips_padding() {
		let mut p = rtp(true, 1, 1, &[0xAA, 0xBB, 0xCC]);
		// Set the P bit and append 2 pad bytes (last byte = pad count).
		p[0] |= 0x20;
		p.extend_from_slice(&[0x00, 0x02]);
		assert_eq!(rtp_payload(&p), Some(&[0xAA, 0xBB, 0xCC][..]));
	}

	#[test]
	fn rtp_payload_rejects_bad_padding_and_version() {
		// Pad count larger than the payload → malformed.
		let mut p = rtp(true, 1, 1, &[0xAA]);
		p[0] |= 0x20;
		p.push(200);
		assert_eq!(rtp_payload(&p), None);
		// Pad count of zero with the P bit set → malformed.
		let mut z = rtp(true, 1, 1, &[0xAA]);
		z[0] |= 0x20;
		z.push(0);
		assert_eq!(rtp_payload(&z), None);
		// Non-RTP-v2 datagram (e.g. a stray non-RTP packet) → rejected.
		let mut v = rtp(true, 1, 1, &[0xAA]);
		v[0] &= 0x3F;
		assert_eq!(rtp_payload(&v), None);
	}

	#[test]
	fn stale_retransmit_dropped_but_restart_accepted() {
		let mut d = Depacketizer::new(Codec::H264);
		let nal = [0x65u8, 0xAA];
		assert!(d.push(&rtp(true, 10_000, 1, &nal)).is_some());
		// A late NACK retransmit from an older frame must be ignored (its frame is
		// long flushed) — and must NOT disturb the next frame's assembly.
		assert!(d.push(&rtp(true, 7_000, 0, &nal)).is_none());
		let au = d.push(&rtp(true, 11_500, 2, &nal)).expect("next frame unaffected");
		assert_eq!(au, annexb(&[&nal]));
		// An encoder restart lands on a fresh random ts base (huge backward jump) —
		// accepted, stream resyncs.
		assert!(d.push(&rtp(true, 11_500u32.wrapping_sub(5_000_000), 3, &nal)).is_some());
	}

	#[test]
	fn h264_single_nal() {
		let mut d = Depacketizer::new(Codec::H264);
		let nal = [0x65u8, 0xAA, 0xBB]; // type 5 (IDR)
		let au = d.push(&rtp(true, 100, 1, &nal)).expect("au");
		assert_eq!(au, annexb(&[&nal]));
	}

	#[test]
	fn h264_stap_a() {
		let mut d = Depacketizer::new(Codec::H264);
		let sps = [0x67u8, 0x42, 0x00];
		let pps = [0x68u8, 0xCE, 0x3C];
		let mut payload = vec![0x18u8]; // STAP-A (24)
		payload.extend_from_slice(&(sps.len() as u16).to_be_bytes());
		payload.extend_from_slice(&sps);
		payload.extend_from_slice(&(pps.len() as u16).to_be_bytes());
		payload.extend_from_slice(&pps);
		let au = d.push(&rtp(true, 1, 1, &payload)).expect("au");
		assert_eq!(au, annexb(&[&sps, &pps]));
	}

	#[test]
	fn h264_fu_a_reassembly() {
		let mut d = Depacketizer::new(Codec::H264);
		// Fragment a type-5 NAL "HELLO" across two packets, NRI=3.
		let p1 = [0x7Cu8, 0x85, b'H', b'E']; // ind=F0|NRI3|28=0x7C, hdr S=1 type=5
		let p2 = [0x7Cu8, 0x45, b'L', b'L', b'O']; // hdr E=1 type=5
		assert!(d.push(&rtp(false, 7, 1, &p1)).is_none());
		let au = d.push(&rtp(true, 7, 2, &p2)).expect("au");
		assert_eq!(au, annexb(&[&[0x65, b'H', b'E', b'L', b'L', b'O']]));
	}

	#[test]
	fn h265_single_nal() {
		let mut d = Depacketizer::new(Codec::H265);
		let nal = [0x26u8, 0x01, 0xAA]; // type (0x26>>1)&0x3f = 19 (IDR_W_RADL)
		let au = d.push(&rtp(true, 5, 1, &nal)).expect("au");
		assert_eq!(au, annexb(&[&nal]));
	}

	#[test]
	fn h265_fu_reassembly() {
		let mut d = Depacketizer::new(Codec::H265);
		// FU type 49 (0x62,0x01), fragmented NAL of type 19, payload "AB"/"CD".
		let p1 = [0x62u8, 0x01, 0x93, b'A', b'B']; // hdr S=1 (0x80) | type19 (0x13) = 0x93
		let p2 = [0x62u8, 0x01, 0x53, b'C', b'D']; // hdr E=1 (0x40) | type19 = 0x53
		assert!(d.push(&rtp(false, 9, 1, &p1)).is_none());
		let au = d.push(&rtp(true, 9, 2, &p2)).expect("au");
		// reconstructed header byte0 = (0x62 & 0x81) | (19<<1) = 0x00|0x26 = 0x26
		assert_eq!(au, annexb(&[&[0x26, 0x01, b'A', b'B', b'C', b'D']]));
	}

	#[test]
	fn marker_groups_multiple_nals_into_one_au() {
		let mut d = Depacketizer::new(Codec::H264);
		let a = [0x41u8, 1, 2]; // non-IDR slice
		let b = [0x41u8, 3, 4];
		assert!(d.push(&rtp(false, 50, 1, &a)).is_none());
		let au = d.push(&rtp(true, 50, 2, &b)).expect("au");
		assert_eq!(au, annexb(&[&a, &b]));
	}

	#[test]
	fn timestamp_change_flushes_unmarked_frame() {
		let mut d = Depacketizer::new(Codec::H264);
		let a = [0x41u8, 1]; // frame 1, marker lost
		let b = [0x41u8, 2]; // frame 2
		assert!(d.push(&rtp(false, 1, 1, &a)).is_none());
		// new ts → previous AU flushed
		let au = d.push(&rtp(false, 2, 2, &b)).expect("flushed prev au");
		assert_eq!(au, annexb(&[&a]));
	}

	// -------------------------------------------------------------------------
	// LEB128 tests
	// -------------------------------------------------------------------------

	#[test]
	fn leb128_single_byte() {
		assert_eq!(read_leb128(&[0x00]), Some((0, 1)));
		assert_eq!(read_leb128(&[0x7F]), Some((127, 1)));
	}

	#[test]
	fn leb128_multibyte() {
		// 300 = 0x12C → LEB128: 0xAC 0x02
		assert_eq!(read_leb128(&[0xAC, 0x02]), Some((300, 2)));
		// 16384 = 0x4000 → LEB128: 0x80 0x80 0x01
		assert_eq!(read_leb128(&[0x80, 0x80, 0x01]), Some((16384, 3)));
	}

	#[test]
	fn leb128_empty_is_none() {
		assert_eq!(read_leb128(&[]), None);
	}

	#[test]
	fn leb128_truncated_is_none() {
		// High bit set on last byte means more bytes expected.
		assert_eq!(read_leb128(&[0x80]), None);
	}

	// -------------------------------------------------------------------------
	// AV1 RFC 9043 tests
	// -------------------------------------------------------------------------

	/// Build a minimal AV1 OBU aggregation header byte.
	/// z=continuation, y=fragmented-last, w=element-count (0..=7), n=new-sequence.
	fn av1_agg_hdr(z: bool, y: bool, w: u8, n: bool) -> u8 {
		let mut b = 0u8;
		if z { b |= 0x80; }
		if y { b |= 0x40; }
		b |= (w & 0x07) << 3;
		if n { b |= 0x04; }
		b
	}

	/// Build an AV1 RTP payload: [agg_hdr][elem...]
	/// Each elem is `(obu_bytes, include_length_prefix)`.
	fn av1_payload(hdr: u8, elems: &[(&[u8], bool)]) -> Vec<u8> {
		let mut v = vec![hdr];
		for (obu, with_len) in elems {
			if *with_len {
				// LEB128-encode the length.
				let mut n = obu.len();
				loop {
					let mut byte = (n & 0x7F) as u8;
					n >>= 7;
					if n != 0 { byte |= 0x80; }
					v.push(byte);
					if n == 0 { break; }
				}
			}
			v.extend_from_slice(obu);
		}
		v
	}

	#[test]
	fn av1_single_obu_whole_packet() {
		// W=1: one element, last element → no length prefix.
		// Aggregation header: Z=0, Y=0, W=1, N=1 (new sequence).
		let obu = [0x0Au8, 0x00, 0xAA, 0xBB]; // sequence header OBU (type 1, hdr=0x0A)
		let hdr = av1_agg_hdr(false, false, 1, true);
		let payload = av1_payload(hdr, &[(&obu, false)]); // W=1 last elem: no len prefix
		let mut d = Depacketizer::new(Codec::Av1);
		let au = d.push(&rtp(true, 1, 1, &payload)).expect("av1 au");
		assert_eq!(au, obu);
	}

	#[test]
	fn av1_two_obus_in_one_packet() {
		// W=2: two OBU elements; first has LEB128 length, second (last) does not.
		let obu_a = [0x0Au8, 0x01]; // sequence header OBU body (2 bytes)
		let obu_b = [0x32u8, 0xAA, 0xBB, 0xCC]; // frame OBU (type 6)
		let hdr = av1_agg_hdr(false, false, 2, false);
		// First elem with length prefix (2 bytes), second without.
		let payload = av1_payload(hdr, &[(&obu_a, true), (&obu_b, false)]);
		let mut d = Depacketizer::new(Codec::Av1);
		let au = d.push(&rtp(true, 2, 1, &payload)).expect("av1 two-obu au");
		let mut expected = obu_a.to_vec();
		expected.extend_from_slice(&obu_b);
		assert_eq!(au, expected);
	}

	#[test]
	fn av1_fragmented_obu_across_two_packets() {
		// Packet 1: Z=0, Y=1, W=1 (last elem has no length prefix).
		//   Contains the first half of a frame OBU (header byte + data).
		let obu_hdr_byte = 0x32u8; // frame OBU header (type 6, no extension)
		let part1 = [obu_hdr_byte, b'H', b'E', b'L'];
		let hdr1 = av1_agg_hdr(false, true, 1, false);
		let payload1 = av1_payload(hdr1, &[(&part1, false)]);

		// Packet 2: Z=1, Y=0, W=1 (continuation + last, no length prefix).
		//   Contains the second half (tail of the OBU, WITHOUT re-emitting the header).
		let part2 = [b'L', b'O'];
		let hdr2 = av1_agg_hdr(true, false, 1, false);
		let payload2 = av1_payload(hdr2, &[(&part2, false)]);

		let mut d = Depacketizer::new(Codec::Av1);
		// First packet: Y=1 so last element is fragmented → starts accumulation.
		assert!(d.push(&rtp(false, 10, 1, &payload1)).is_none());
		// Second packet: Z=1, marker=true → continuation fragment + emit TU.
		let au = d.push(&rtp(true, 10, 2, &payload2)).expect("av1 frag au");

		// The reassembled OBU: header byte + full body (part1[1..] + part2).
		let mut expected = vec![obu_hdr_byte];
		expected.extend_from_slice(&part1[1..]);
		expected.extend_from_slice(&part2);
		assert_eq!(au, expected);
	}

	#[test]
	fn av1_w0_multiple_obus_leb128_all() {
		// W=0: element count not signalled; all elements are length-prefixed.
		// Two OBUs: [len_a][obu_a][len_b][obu_b]  (last must still have length when W=0)
		let obu_a = [0x0Cu8, 0x00]; // metadata OBU (type 2, hdr byte)
		let obu_b = [0x20u8, 0xAA, 0xBB]; // frame header OBU (type 4)
		let hdr = av1_agg_hdr(false, false, 0, false);
		let payload = av1_payload(hdr, &[(&obu_a, true), (&obu_b, true)]);
		let mut d = Depacketizer::new(Codec::Av1);
		let au = d.push(&rtp(true, 5, 1, &payload)).expect("av1 w0 au");
		let mut expected = obu_a.to_vec();
		expected.extend_from_slice(&obu_b);
		assert_eq!(au, expected);
	}

	#[test]
	fn av1_timestamp_change_flushes_av1_frame() {
		// Send first frame without marker (lost), then a second frame.
		// The timestamp change should flush the first frame's OBU.
		let obu1 = [0x32u8, 0xAA];
		let obu2 = [0x32u8, 0xBB];
		let hdr = av1_agg_hdr(false, false, 1, false);
		let p1 = av1_payload(hdr, &[(&obu1, false)]);
		let p2 = av1_payload(hdr, &[(&obu2, false)]);
		let mut d = Depacketizer::new(Codec::Av1);
		assert!(d.push(&rtp(false, 1, 1, &p1)).is_none());
		let au = d.push(&rtp(false, 2, 2, &p2)).expect("flushed av1 au");
		assert_eq!(au, obu1); // first frame was flushed
	}

	// -------------------------------------------------------------------------
	// A7 ReorderBuffer + keyframe-detection tests
	// -------------------------------------------------------------------------

	#[test]
	fn reorder_in_order_passes_through() {
		let mut rb = ReorderBuffer::new();
		let now = Instant::now();
		rb.push(10, &[0xAA]);
		rb.push(11, &[0xBB]);
		rb.push(12, &[0xCC]);
		assert_eq!(rb.pop_ready(now), Some(vec![0xAA]));
		assert_eq!(rb.pop_ready(now), Some(vec![0xBB]));
		assert_eq!(rb.pop_ready(now), Some(vec![0xCC]));
		assert_eq!(rb.pop_ready(now), None);
		assert!(!rb.take_gap_declared());
	}

	#[test]
	fn reorder_holds_out_of_order_then_releases() {
		let mut rb = ReorderBuffer::new();
		let now = Instant::now();
		rb.push(1, &[1]);
		rb.push(3, &[3]); // gap at 2
		assert_eq!(rb.pop_ready(now), Some(vec![1]));
		assert_eq!(rb.pop_ready(now), None, "2 still missing, within window");
		rb.push(2, &[2]); // the missing packet arrives (reordered)
		assert_eq!(rb.pop_ready(now), Some(vec![2]));
		assert_eq!(rb.pop_ready(now), Some(vec![3]));
		assert!(!rb.take_gap_declared(), "filled before timeout → no gap");
		assert_eq!(rb.take_loss_window(), (3, 0), "reorder is not loss");
	}

	#[test]
	fn reorder_timeout_declares_gap() {
		let mut rb = ReorderBuffer::new();
		let t0 = Instant::now();
		rb.push(1, &[1]);
		rb.push(3, &[3]);
		assert_eq!(rb.pop_ready(t0), Some(vec![1]));
		assert_eq!(rb.pop_ready(t0), None); // arms the wait timer
		// Not before the wait (the 250 ms bound until an RTT sized it)...
		assert_eq!(rb.pop_ready(t0 + Duration::from_millis(200)), None);
		let later = t0 + Duration::from_millis(260);
		assert_eq!(rb.pop_ready(later), Some(vec![3]), "flush past the hole");
		assert!(rb.take_gap_declared(), "skipping seq 2 declared a gap");
		assert_eq!(rb.take_loss_window().1, 1, "one truly-lost packet");
	}

	#[test]
	fn reorder_wait_follows_the_repair_loop_bounded() {
		let mut rb = ReorderBuffer::new();
		assert_eq!(rb.max_delay(), Duration::from_millis(250));
		rb.set_max_delay_ms(80.0);
		assert!((rb.max_delay().as_secs_f32() * 1000.0 - 80.0).abs() < 0.01);
		rb.set_max_delay_ms(900.0);
		assert_eq!(rb.max_delay(), Duration::from_millis(250), "never the old 500 ms");
		rb.set_max_delay_ms(f32::NAN);
		assert_eq!(rb.max_delay(), Duration::from_millis(250));
		// A short wait flushes a hole sooner.
		rb.set_max_delay_ms(60.0);
		let t0 = Instant::now();
		rb.push(1, &[1]);
		rb.push(3, &[3]);
		assert_eq!(rb.pop_ready(t0), Some(vec![1]));
		assert_eq!(rb.pop_ready(t0), None);
		assert_eq!(rb.pop_ready(t0 + Duration::from_millis(61)), Some(vec![3]));
		assert!(rb.take_gap_declared());
	}

	/// At 5k packets/s (~50 Mbit) a hole with a 120 ms wait holds ~600 packets: it is
	/// released by its timeout (the repair window), not by the overflow guard, and the
	/// packets queued far ahead of the cursor are not mistaken for an encoder restart.
	#[test]
	fn reorder_high_rate_hole_waits_its_window() {
		let mut rb = ReorderBuffer::new();
		rb.set_max_delay_ms(120.0);
		let t0 = Instant::now();
		rb.push(1000, &[0]);
		assert_eq!(rb.pop_ready(t0), Some(vec![0]));
		// seq 1001 is lost; 600 packets (120 ms at 5k/s) arrive behind it.
		for i in 0..600u16 {
			rb.push(1002 + i, &[1]);
			if i % 50 == 0 {
				let t = t0 + Duration::from_micros(200 * i as u64);
				assert_eq!(rb.pop_ready(t), None, "held at packet {i}");
			}
		}
		assert!(!rb.take_gap_declared(), "no overflow flush, no false resync");
		// The retransmit lands inside the window: no gap at all.
		rb.push(1001, &[2]);
		assert_eq!(rb.pop_ready(t0 + Duration::from_millis(110)), Some(vec![2]));
		let mut n = 0;
		while rb.pop_ready(t0 + Duration::from_millis(110)).is_some() {
			n += 1;
		}
		assert_eq!(n, 600);
		assert!(!rb.take_gap_declared());
		assert_eq!(rb.take_loss_window().1, 0);
		// An unrepaired hole at that rate is released by the timeout.
		rb.push(1603, &[3]);
		for i in 0..600u16 {
			rb.push(1604 + i, &[4]);
		}
		let t1 = t0 + Duration::from_millis(200);
		assert_eq!(rb.pop_ready(t1), None, "arms the wait");
		assert_eq!(rb.pop_ready(t1 + Duration::from_millis(100)), None);
		assert!(rb.pop_ready(t1 + Duration::from_millis(121)).is_some(), "timeout flush");
		assert!(rb.take_gap_declared());
		assert_eq!(rb.take_loss_window().1, 1);
	}

	/// A fresh RTP base (encoder restart) still resyncs, ahead or behind.
	#[test]
	fn reorder_resyncs_on_a_restart_but_not_on_a_retransmit() {
		let mut rb = ReorderBuffer::new();
		let now = Instant::now();
		rb.push(100, &[1]);
		assert_eq!(rb.pop_ready(now), Some(vec![1]));
		rb.push(40_000, &[2]); // far ahead of the newest: restart
		assert!(rb.take_gap_declared());
		assert_eq!(rb.pop_ready(now), Some(vec![2]));
		rb.push(39_000, &[3]); // far behind the cursor: restart
		assert!(rb.take_gap_declared());
		assert_eq!(rb.pop_ready(now), Some(vec![3]));
		// A hole with 400 packets behind it; its retransmit is 400 behind the newest.
		for i in 2..402u16 {
			rb.push(39_000 + i, &[4]);
		}
		rb.push(39_001, &[5]);
		assert!(!rb.take_gap_declared(), "a late retransmit is this stream");
		assert_eq!(rb.pop_ready(now), Some(vec![5]));
	}

	#[test]
	fn reorder_dedup_drops_duplicates() {
		let mut rb = ReorderBuffer::new();
		let now = Instant::now();
		rb.push(5, &[5]);
		rb.push(5, &[0xFF]); // duplicate seq → dropped
		assert_eq!(rb.pop_ready(now), Some(vec![5]));
		assert_eq!(rb.pop_ready(now), None);
	}

	#[test]
	fn reorder_reset_clears_state() {
		let mut rb = ReorderBuffer::new();
		let now = Instant::now();
		rb.push(100, &[1]);
		rb.reset();
		// After reset the next packet re-primes the cursor at its own seq.
		rb.push(7, &[7]);
		assert_eq!(rb.pop_ready(now), Some(vec![7]));
	}

	#[test]
	fn au_is_keyframe_h264() {
		let idr = annexb(&[&[0x65u8, 0x11]]); // NAL type 5 = IDR
		assert!(au_is_keyframe(Codec::H264, &idr));
		let p = annexb(&[&[0x41u8, 0x22]]); // NAL type 1 = non-IDR slice
		assert!(!au_is_keyframe(Codec::H264, &p));
	}

	#[test]
	fn au_is_keyframe_h265() {
		let idr = annexb(&[&[0x26u8, 0x01]]); // (0x26>>1)&0x3f = 19 = IDR_W_RADL
		assert!(au_is_keyframe(Codec::H265, &idr));
		let trail = annexb(&[&[0x02u8, 0x01]]); // type 1 = TRAIL_R (non-IRAP)
		assert!(!au_is_keyframe(Codec::H265, &trail));
	}

	/// H.264 recovery-tag SEI NAL (user data unregistered, the host's UUID).
	fn tag_sei_h264() -> Vec<u8> {
		let mut n = vec![0x06, 5, 16];
		n.extend_from_slice(&RFI_UUID);
		n.push(0x80);
		n
	}

	fn ms(n: u64) -> Duration {
		Duration::from_millis(n)
	}

	#[test]
	fn recovery_tag_is_found_in_packets_and_access_units() {
		let sei = tag_sei_h264();
		assert!(is_recovery_tag_packet(&rtp(false, 1, 1, &sei)));
		assert!(!is_recovery_tag_packet(&rtp(false, 1, 1, &[0x41, 0x22])));
		let mut hevc = vec![39 << 1, 0x01, 5, 16];
		hevc.extend_from_slice(&RFI_UUID);
		assert!(is_recovery_tag_packet(&rtp(false, 1, 1, &hevc)));
		assert!(au_has_recovery_tag(Codec::H264, &annexb(&[&sei, &[0x41, 0x22]])));
		assert!(au_has_recovery_tag(Codec::H265, &annexb(&[&hevc, &[0x02, 0x01]])));
		assert!(!au_has_recovery_tag(Codec::H264, &annexb(&[&[0x06, 5, 16, 1, 2], &[0x41, 0x22]])));
		assert!(!au_has_recovery_tag(Codec::Av1, &sei));
	}

	#[test]
	fn the_recovery_wait_grows_with_a_slow_round_trip() {
		assert_eq!(rfi_timeout(None), RFI_TIMEOUT);
		assert_eq!(rfi_timeout(Some(ms(40))), RFI_TIMEOUT);
		assert_eq!(rfi_timeout(Some(ms(300))), ms(500));
		assert_eq!(rfi_timeout(Some(Duration::from_secs(2))), RFI_GIVE_UP);
	}

	/// RFI: a hole is reported after `RFI_REPORT_AFTER` (while repair still runs), and the
	/// host's recovery tag held behind it releases past it at once — no repair-window wait.
	#[test]
	fn rfi_reports_the_hole_and_releases_at_the_recovery_tag() {
		let t0 = Instant::now();
		let mut rb = ReorderBuffer::new();
		rb.set_rfi(true);
		rb.set_max_delay_ms(250.0);
		let slice = [0x41u8, 0x22];
		rb.push_at(10, &rtp(true, 1, 10, &slice), t0);
		assert!(rb.pop_ready(t0).is_some());
		// 11 lost; 12 (frame 2) arrives.
		rb.push_at(12, &rtp(true, 2, 12, &slice), t0);
		rb.poll_rfi(t0 + ms(1));
		assert_eq!(rb.take_rfi_request(), None, "not before RFI_REPORT_AFTER (reordering)");
		assert_eq!(rb.pop_ready(t0 + ms(1)), None, "held for the repair");
		rb.poll_rfi(t0 + ms(4));
		assert_eq!(rb.take_rfi_request(), Some((11, 11)), "reported while repair still runs");
		// The recovery frame: its tag packet, then its slice.
		rb.push_at(13, &rtp(false, 3, 13, &tag_sei_h264()), t0 + ms(20));
		rb.push_at(14, &rtp(true, 3, 14, &slice), t0 + ms(20));
		rb.poll_rfi(t0 + ms(20));
		assert_eq!(rb.take_rfi_request(), None, "a reported hole is not reported twice");
		let got: Vec<u16> = std::iter::from_fn(|| rb.pop_ready(t0 + ms(20)))
			.map(|p| u16::from_be_bytes([p[2], p[3]]))
			.collect();
		assert_eq!(got, vec![12, 13, 14], "released at once, long before the 250 ms window");
		assert!(rb.take_gap_declared());
		assert!(!rb.take_resynced());
	}

	/// RFI: a fresh (unreported) hole in front of a tag is not skipped — it is most likely a
	/// packet still on its way.
	#[test]
	fn rfi_tag_does_not_skip_an_unreported_hole() {
		let t0 = Instant::now();
		let mut rb = ReorderBuffer::new();
		rb.set_rfi(true);
		rb.set_max_delay_ms(250.0);
		rb.push_at(1, &rtp(true, 1, 1, &[0x41, 0x22]), t0);
		assert!(rb.pop_ready(t0).is_some());
		rb.push_at(3, &rtp(false, 3, 3, &tag_sei_h264()), t0);
		assert_eq!(rb.pop_ready(t0 + ms(1)), None);
		assert!(!rb.take_gap_declared());
	}

	/// RFI on a reordering path: a hole is reported only once it waited out the lateness the
	/// path showed (else every late packet was "lost" and answered with a recovery frame).
	#[test]
	fn rfi_report_waits_out_the_paths_reordering() {
		let t0 = Instant::now();
		let mut rb = ReorderBuffer::new();
		rb.set_rfi(true);
		let p = |seq: u16| rtp(true, seq as u32, seq, &[0x41, 0x22]);
		rb.push_at(1, &p(1), t0);
		rb.push_at(3, &p(3), t0);
		// 2 comes 40 ms late: the path reorders.
		rb.push_at(2, &p(2), t0 + ms(40));
		while rb.pop_ready(t0 + ms(40)).is_some() {}
		rb.poll_rfi(t0 + ms(40));
		assert_eq!(rb.take_rfi_request(), None, "filled, never reported");
		// 4 lost, 5 arrives: a 30 ms old hole is reordering on this path…
		rb.push_at(5, &p(5), t0 + ms(40));
		rb.poll_rfi(t0 + ms(70));
		assert_eq!(rb.take_rfi_request(), None);
		// …reported after 1.25 × the lateness (50 ms).
		rb.poll_rfi(t0 + ms(91));
		assert_eq!(rb.take_rfi_request(), Some((4, 4)));
	}

	/// RFI: the client wakes when an unreported hole falls due (`rfi_report_due`), not at its
	/// next recv timeout.
	#[test]
	fn rfi_report_due_tracks_the_unreported_hole() {
		let t0 = Instant::now();
		let mut rb = ReorderBuffer::new();
		rb.set_rfi(true);
		let p = |seq: u16| rtp(true, seq as u32, seq, &[0x41, 0x22]);
		rb.push_at(1, &p(1), t0);
		assert!(rb.pop_ready(t0).is_some());
		assert_eq!(rb.rfi_report_due(t0), None, "no hole");
		rb.push_at(3, &p(3), t0);
		assert_eq!(rb.rfi_report_due(t0 + ms(1)), Some(ms(2)));
		assert_eq!(rb.rfi_report_due(t0 + ms(5)), Some(Duration::ZERO), "overdue: wake now");
		rb.poll_rfi(t0 + ms(5));
		assert_eq!(rb.take_rfi_request(), Some((2, 2)));
		assert_eq!(rb.rfi_report_due(t0 + ms(5)), None, "reported");
		let mut off = ReorderBuffer::new();
		off.push_at(1, &p(1), t0);
		off.push_at(3, &p(3), t0);
		assert_eq!(off.rfi_report_due(t0), None, "RFI off");
	}

	/// RFI off: nothing is reported, the tag releases nothing early.
	#[test]
	fn rfi_off_reports_nothing() {
		let t0 = Instant::now();
		let mut rb = ReorderBuffer::new();
		rb.set_max_delay_ms(250.0);
		rb.push_at(1, &rtp(true, 1, 1, &[0x41, 0x22]), t0);
		assert!(rb.pop_ready(t0).is_some());
		rb.push_at(3, &rtp(false, 3, 3, &tag_sei_h264()), t0);
		rb.poll_rfi(t0 + ms(50));
		assert_eq!(rb.take_rfi_request(), None);
		assert_eq!(rb.pop_ready(t0 + ms(50)), None);
	}

	/// The gate: after a hole only the whole recovery frame (or a keyframe) resumes decoding.
	#[test]
	fn rfi_gate_resumes_at_a_whole_recovery_frame() {
		let t0 = Instant::now();
		let mut g = RfiGate::new();
		let p_frame = annexb(&[&[0x41, 0x22]]);
		let recovery = annexb(&[&tag_sei_h264(), &[0x41, 0x22]]);
		assert!(g.admit(Codec::H264, &p_frame, 1, t0, None), "no hole: decodes");
		// A hole ran into frame 2.
		g.on_hole(&rtp(true, 2, 5, &[0x41]), t0);
		assert!(!g.admit(Codec::H264, &p_frame, 2, t0, None), "the torn AU never decodes");
		assert!(!g.admit(Codec::H264, &p_frame, 3, t0, None), "predicted from the lost frame");
		assert!(!g.wants_keyframe(), "no keyframe while the recovery frame is due");
		assert!(g.admit(Codec::H264, &recovery, 4, t0 + ms(30), None), "the recovery frame decodes");
		assert!(g.admit(Codec::H264, &p_frame, 5, t0 + ms(40), None));
	}

	/// The gate: a recovery frame the hole ran through is not accepted.
	#[test]
	fn rfi_gate_rejects_a_damaged_recovery_frame() {
		let t0 = Instant::now();
		let mut g = RfiGate::new();
		let recovery = annexb(&[&tag_sei_h264(), &[0x41, 0x22]]);
		g.on_hole(&rtp(true, 4, 9, &[0x41]), t0);
		assert!(!g.admit(Codec::H264, &recovery, 4, t0, None));
		// A hole that ends right at the tag packet did not run through the frame.
		g.on_hole(&rtp(false, 6, 12, &tag_sei_h264()), t0);
		assert!(g.admit(Codec::H264, &recovery, 6, t0, None));
	}

	/// The gate: no recovery frame in time → the keyframe; a whole recovery frame still ends
	/// that keyframe wait (the fallback), a stream restart's wait does not.
	#[test]
	fn rfi_gate_falls_back_to_a_keyframe() {
		let t0 = Instant::now();
		let mut g = RfiGate::new();
		let p_frame = annexb(&[&[0x41, 0x22]]);
		let recovery = annexb(&[&tag_sei_h264(), &[0x41, 0x22]]);
		let idr = annexb(&[&[0x67, 1], &[0x65, 0x11]]);
		g.on_hole(&rtp(true, 2, 5, &[0x41]), t0);
		assert!(!g.poll(t0 + ms(100), None));
		assert!(g.poll(t0 + RFI_TIMEOUT, None), "timed out");
		assert!(g.wants_keyframe());
		assert!(!g.admit(Codec::H264, &p_frame, 3, t0 + ms(200), None));
		assert!(g.admit(Codec::H264, &recovery, 4, t0 + ms(210), None), "fallback: recovery frame");
		assert!(!g.wants_keyframe());
		// Encoder restart: only the keyframe.
		g.on_resync(&rtp(true, 100, 1, &[0x41]));
		assert!(!g.admit(Codec::H264, &recovery, 101, t0, None));
		assert!(!g.admit(Codec::H264, &idr, 100, t0, None), "the restart's first AU may be torn");
		assert!(g.admit(Codec::H264, &idr, 102, t0, None));
	}

	/// The gate: every further hole restarts the timeout, up to `RFI_GIVE_UP` in all.
	#[test]
	fn rfi_gate_gives_up_after_a_second() {
		let t0 = Instant::now();
		let mut g = RfiGate::new();
		let mut t = t0;
		while t < t0 + RFI_GIVE_UP {
			g.on_hole(&rtp(true, 2, 5, &[0x41]), t);
			assert!(!g.wants_keyframe());
			t += ms(100);
		}
		assert!(g.poll(t0 + RFI_GIVE_UP, None));
	}

	#[test]
	fn depacketizer_reports_the_au_timestamp_and_drops_partials() {
		let mut d = Depacketizer::new(Codec::H264);
		assert!(d.push(&rtp(false, 7, 1, &[0x41, 0x01])).is_none());
		d.drop_partial();
		assert!(d.push(&rtp(true, 7, 3, &[0x41, 0x02])).is_some());
		assert_eq!(d.au_ts(), 7);
		// A ts change flushes the unmarked previous AU: its own timestamp is reported.
		assert!(d.push(&rtp(false, 8, 4, &[0x41, 0x03])).is_none());
		assert!(d.push(&rtp(false, 9, 5, &[0x41, 0x04])).is_some());
		assert_eq!(d.au_ts(), 8);
	}
}
