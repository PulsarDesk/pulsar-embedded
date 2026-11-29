//! The client's video receive path in one piece: reorder buffer → depacketizer → the gate that
//! keeps torn and reference-less access units away from the decoder.
//!
//! This is the drain logic of the Pulsar mobile client's read loop
//! (`pulsar-mobile/mobile/src/client.rs`, "Drain reorder buffer → depacketize → gate → feed"),
//! lifted out of the app so every client runs the same rules:
//!
//! * packets leave the [`ReorderBuffer`] in sequence order; a hole is waited out for the repair
//!   window ([`VideoReceiver::set_max_delay_ms`]) and then given up on;
//! * the access unit a given-up hole runs into is torn and never delivered — not even when it
//!   is a keyframe;
//! * after such a hole nothing is delivered until a whole keyframe arrives — or, with RFI, a
//!   whole frame carrying the host's recovery tag ([`RfiGate`]);
//! * with RFI, holes are reported early ([`VideoReceiver::take_rfi_request`]) and a keyframe
//!   is wanted only once the recovery wait ran out; without RFI a keyframe is wanted as soon as
//!   an access unit had to be dropped ([`VideoReceiver::wants_keyframe`]). The caller sends the
//!   requests (`DataMsg::MediaRfi`, `DataMsg::MediaNack([0])`) and paces the keyframe ones.
//!
//! Differences to the mobile client:
//!
//! * a stream **starts** in "wait for a keyframe" (as the desktop renderer does), so the
//!   consumer's first access unit is always a keyframe;
//! * every delivered keyframe carries its parameter sets: the receiver remembers the last
//!   ones and puts them in front of a keyframe that came without (or lost the packet they
//!   were in); a keyframe it cannot complete is dropped like a torn one and a new one wanted;
//! * the first packets of a stream are held for [`START_HOLD`] so that a first packet which
//!   arrives second (a relay reordering two back-to-back datagrams) is not thrown away.
//!
//! NACKs and FEC are not here: they are `pulsar_core::adapt::repair::RepairTracker`'s job; the
//! packets it rebuilds are pushed like late arrivals.

use std::time::{Duration, Instant};

use crate::annexb::{ParamCheck, ParamSets};
use crate::depacketizer::Depacketizer;
use crate::reorder::ReorderBuffer;
use crate::rfi::RfiGate;
use crate::{rtp, Codec};

/// How long the first packets of a stream wait for one that was sent before them.
pub const START_HOLD: Duration = Duration::from_millis(10);

/// One complete access unit, ready for a decoder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessUnit {
	/// H.264 / H.265: Annex-B, a 4-byte start code before every NAL, parameter sets first on a
	/// keyframe (as the host sent them). AV1: the temporal unit's OBU bytes.
	pub data: Vec<u8>,
	/// 90 kHz RTP timestamp of the frame (the host's capture clock).
	pub rtp_ts: u32,
	/// A random-access point (see [`crate::annexb::au_is_keyframe`]).
	pub keyframe: bool,
	/// The frame carries the host's RFI recovery tag: it is predicted only from frames this
	/// receiver delivered before the loss.
	pub recovery_point: bool,
	/// The first access unit delivered after a loss or at stream start: frames between the
	/// previous delivered one and this one were dropped (a decoder may want to flush).
	pub discontinuity: bool,
}

/// What happened inside the receiver since the last [`VideoReceiver::take_events`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReceiverEvent {
	/// Holes the reorder buffer gave up on (each is an unrepaired loss).
	pub gaps: u32,
	/// Stream restarts seen (a fresh RTP sequence base).
	pub resyncs: u32,
	/// Access units dropped by the gate (torn, or waiting for a keyframe / recovery frame).
	pub dropped: u32,
	/// Access units delivered.
	pub delivered: u32,
}

/// See the module documentation.
pub struct VideoReceiver {
	codec: Codec,
	reorder: ReorderBuffer,
	depack: Depacketizer,
	/// `Some` while the stream runs with reference-frame invalidation.
	rfi_gate: Option<RfiGate>,
	/// Plain gate (no RFI): the next access unit to complete is torn.
	loss_corrupt: bool,
	/// Plain gate: dropping until a keyframe.
	waiting_idr: bool,
	want_idr: bool,
	rfi_req: Option<(u16, u16)>,
	rtt: Option<Duration>,
	/// The next delivered access unit follows dropped ones.
	discontinuity: bool,
	/// The parameter sets the host sent last.
	params: ParamSets,
	events: ReceiverEvent,
}

impl VideoReceiver {
	/// A receiver for one stream. `rfi` = the stream was requested with reference-frame
	/// invalidation (the host advertises it and the codec has a recovery tag: not AV1).
	pub fn new(codec: Codec, rfi: bool) -> Self {
		let mut r = Self {
			codec,
			reorder: ReorderBuffer::new(),
			depack: Depacketizer::new(codec),
			rfi_gate: None,
			loss_corrupt: false,
			waiting_idr: true,
			want_idr: false,
			rfi_req: None,
			rtt: None,
			discontinuity: true,
			params: ParamSets::new(codec),
			events: ReceiverEvent::default(),
		};
		r.reorder.set_start_hold(START_HOLD);
		r.arm(rfi);
		r
	}

	fn arm(&mut self, rfi: bool) {
		let rfi = rfi && self.codec != Codec::Av1;
		self.rfi_gate = rfi.then(|| {
			let mut g = RfiGate::new();
			g.await_keyframe();
			g
		});
		self.reorder.set_rfi(rfi);
		self.loss_corrupt = false;
		self.waiting_idr = true;
		self.want_idr = false;
		self.rfi_req = None;
		self.discontinuity = true;
	}

	/// The stream was re-requested with new parameters (the host rebuilds its encoder on a
	/// fresh RTP base): forget everything and wait for the new stream's keyframe.
	pub fn reset(&mut self, codec: Codec, rfi: bool) {
		self.codec = codec;
		self.depack = Depacketizer::new(codec);
		self.params = ParamSets::new(codec);
		self.reorder.reset();
		self.arm(rfi);
	}

	pub fn codec(&self) -> Codec {
		self.codec
	}

	/// Whether the stream runs with reference-frame invalidation.
	pub fn rfi(&self) -> bool {
		self.rfi_gate.is_some()
	}

	/// How long a hole may hold the packets behind it (ms): the repair loop's
	/// `RepairTracker::renderer_wait_ms` (1–250 ms).
	pub fn set_max_delay_ms(&mut self, ms: f32) {
		self.reorder.set_max_delay_ms(ms);
	}

	/// How long the first packets of a stream are held for one sent before them (default
	/// [`START_HOLD`]; zero = the first packet to arrive is taken as the stream's first).
	pub fn set_start_hold(&mut self, hold: Duration) {
		self.reorder.set_start_hold(hold);
	}

	/// The path's round-trip time (sizes the RFI recovery wait). `None` = unknown.
	pub fn set_rtt(&mut self, rtt: Option<Duration>) {
		self.rtt = rtt;
	}

	/// One video RTP datagram (an arrival, a NACK retransmit or a FEC-rebuilt packet) that
	/// arrived at `now`. Duplicates and packets behind the release point are dropped.
	pub fn push(&mut self, rtp_pkt: &[u8], now: Instant) {
		if let Some(seq) = rtp::seq(rtp_pkt) {
			self.reorder.push_at(seq, rtp_pkt, now);
		}
	}

	/// The next access unit that may go to the decoder, in order. Call it until it returns
	/// `None` after every batch of [`push`](Self::push)es **and** on a timer (at most 50 ms
	/// apart, or [`next_wake`](Self::next_wake)): a hole is only given up on from here.
	pub fn poll(&mut self, now: Instant) -> Option<AccessUnit> {
		// RFI: report the holes that persisted past the path's reordering, while the host can
		// still reach the lost frame (the NACK repair keeps running).
		self.reorder.poll_rfi(now);
		while let Some(pkt) = self.reorder.pop_ready(now) {
			if self.reorder.take_gap_declared() {
				let resync = self.reorder.take_resynced();
				if resync {
					self.events.resyncs += 1;
				} else {
					self.events.gaps += 1;
				}
				if let Some(g) = self.rfi_gate.as_mut() {
					// The access unit in progress is torn: drop it; the gate then waits for the
					// recovery frame (a hole) or the keyframe (a stream restart).
					self.depack.drop_partial();
					if resync {
						g.on_resync(&pkt);
					} else {
						g.on_hole(&pkt, now);
					}
				} else {
					// Whatever access unit the hole lands in is torn.
					self.loss_corrupt = true;
				}
			}
			let au = self.depack.push(&pkt);
			self.reorder.recycle(pkt);
			let Some(mut au) = au else { continue };
			let key = self.depack.au_keyframe();
			// A keyframe must come with its parameter sets: complete it from the last ones
			// seen, or — when there are none — treat it as torn (the packet that carried
			// them is gone; no decoder can start here).
			if self.params.check(&mut au) == ParamCheck::Missing {
				if let Some(g) = self.rfi_gate.as_mut() {
					g.await_keyframe();
				}
				self.waiting_idr = true;
				self.loss_corrupt = false;
				self.want_idr = true;
				self.events.dropped += 1;
				self.discontinuity = true;
				self.depack.recycle_au(au);
				continue;
			}
			// ORDER MATTERS: the access unit the gap landed in is torn even when it holds
			// SPS / IDR NALs. A gap-flagged unit is never delivered; only a CLEAN keyframe
			// (or recovery frame) ends a wait.
			let feed = if let Some(g) = self.rfi_gate.as_mut() {
				let ok = g.admit(self.codec, &au, self.depack.au_ts(), now, self.rtt);
				if !ok && g.wants_keyframe() {
					self.want_idr = true;
				}
				ok
			} else if std::mem::take(&mut self.loss_corrupt) {
				self.waiting_idr = true;
				false
			} else if self.waiting_idr {
				if key {
					self.waiting_idr = false;
				}
				key
			} else {
				true
			};
			if !feed {
				if self.rfi_gate.is_none() {
					self.want_idr = true;
				}
				self.events.dropped += 1;
				self.discontinuity = true;
				self.depack.recycle_au(au);
				continue;
			}
			// A clean keyframe goes to the decoder: nothing more to ask for.
			if key {
				self.want_idr = false;
			}
			self.events.delivered += 1;
			self.after_drain(now);
			return Some(AccessUnit {
				data: au,
				rtp_ts: self.depack.au_ts(),
				keyframe: key,
				recovery_point: self.depack.au_recovery_tag(),
				discontinuity: std::mem::take(&mut self.discontinuity),
			});
		}
		self.after_drain(now);
		None
	}

	fn after_drain(&mut self, now: Instant) {
		if let Some((first, last)) = self.reorder.take_rfi_request() {
			self.rfi_req = Some(match self.rfi_req {
				Some((f, _)) => (f, last),
				None => (first, last),
			});
		}
		// No recovery frame in time (the host could not reach the lost frame, or the recovery
		// frame was lost too): the keyframe request after all.
		if let Some(g) = self.rfi_gate.as_mut() {
			if g.poll(now, self.rtt) {
				self.want_idr = true;
			}
		}
	}

	/// RFI: the lost sequence range to report to the host now (`DataMsg::MediaRfi { first,
	/// last }`), merged since the last call. Always `None` without RFI.
	pub fn take_rfi_request(&mut self) -> Option<(u16, u16)> {
		self.rfi_req.take()
	}

	/// A keyframe is wanted: access units are being dropped and only a keyframe ends it. Stays
	/// true until a clean keyframe is delivered or [`keyframe_requested`](Self::keyframe_requested)
	/// is called — the caller asks the host when its pacing allows.
	pub fn wants_keyframe(&self) -> bool {
		self.want_idr
	}

	/// The caller sent a keyframe request: stop wanting one until the gate drops again.
	pub fn keyframe_requested(&mut self) {
		self.want_idr = false;
	}

	/// The decoder lost its state (a decode error, a rebuilt decoder, a frame it had to skip):
	/// drop until a keyframe and want one.
	pub fn decoder_lost_sync(&mut self) {
		if let Some(g) = self.rfi_gate.as_mut() {
			g.await_keyframe();
		}
		self.waiting_idr = true;
		self.want_idr = true;
		self.discontinuity = true;
	}

	/// Whether access units are currently being dropped (waiting for a keyframe or a recovery
	/// frame).
	pub fn waiting(&self) -> bool {
		match &self.rfi_gate {
			Some(g) => g.waiting(),
			None => self.waiting_idr || self.loss_corrupt,
		}
	}

	/// How long until [`poll`](Self::poll) has an RFI hole report due (`None` = nothing
	/// pending): shorten the receive timeout to it so a hole at the end of a frame's burst is
	/// reported on time.
	pub fn next_wake(&self, now: Instant) -> Option<Duration> {
		match (self.reorder.rfi_report_due(now), self.reorder.start_hold_left(now)) {
			(Some(a), Some(b)) => Some(a.min(b)),
			(a, b) => a.or(b),
		}
	}

	/// Hand a consumed access-unit buffer back for reuse (optional).
	pub fn recycle(&mut self, data: Vec<u8>) {
		self.depack.recycle_au(data);
	}

	/// Counters since the last call.
	pub fn take_events(&mut self) -> ReceiverEvent {
		std::mem::take(&mut self.events)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::annexb::recovery_sei;
	use crate::packetizer::VideoPacketizer;

	fn nal(first: &[u8], len: usize) -> Vec<u8> {
		let mut v = vec![0, 0, 0, 1];
		v.extend_from_slice(first);
		v.extend((0..len).map(|i| (i % 250) as u8 | 1));
		v
	}

	fn key_au() -> Vec<u8> {
		let mut au = nal(&[0x67], 20);
		au.extend(nal(&[0x68], 4));
		au.extend(nal(&[0x65, 0x88], 3000));
		au
	}

	fn p_au(n: usize) -> Vec<u8> {
		nal(&[0x41, 0x9A], n)
	}

	/// Packetize `aus` (frame i at timestamp 3000·i) and return the packets per frame.
	fn frames(p: &mut VideoPacketizer, aus: &[Vec<u8>]) -> Vec<Vec<Vec<u8>>> {
		aus.iter()
			.enumerate()
			.map(|(i, au)| {
				let mut out = Vec::new();
				p.packetize(au, 3000 * i as u32, i as u64, &mut out);
				out
			})
			.collect()
	}

	fn drain(r: &mut VideoReceiver, now: Instant) -> Vec<AccessUnit> {
		let mut v = Vec::new();
		while let Some(a) = r.poll(now) {
			v.push(a);
		}
		v
	}

	/// A receiver without the stream-start hold (most tests are about what comes after it).
	fn receiver(codec: Codec, rfi: bool) -> VideoReceiver {
		let mut r = VideoReceiver::new(codec, rfi);
		r.set_start_hold(Duration::ZERO);
		r
	}

	#[test]
	fn a_first_packet_that_arrives_second_is_not_lost() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 65535);
		let aus = vec![key_au(), p_au(100)];
		let f = frames(&mut p, &aus);
		let mut all: Vec<Vec<u8>> = f.concat();
		// SPS (the stream's first packet) and PPS swapped on the way.
		all.swap(0, 1);
		let mut r = VideoReceiver::new(Codec::H264, false);
		let t = Instant::now();
		for pkt in &all {
			r.push(pkt, t);
		}
		// Held for the start hold: nothing yet, and the receiver asks to be woken for it.
		assert!(r.poll(t).is_none());
		assert_eq!(r.next_wake(t), Some(START_HOLD));
		let mut got = Vec::new();
		while let Some(a) = r.poll(t + START_HOLD) {
			got.push(a);
		}
		assert_eq!(got.len(), 2);
		assert_eq!(got[0].data, aus[0], "the keyframe is whole, parameter sets first");
		assert_eq!(r.next_wake(t + START_HOLD), None);
		assert!(!r.wants_keyframe());
	}

	#[test]
	fn a_keyframe_whose_parameter_sets_were_lost_is_refused_or_completed() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 10);
		let aus = vec![key_au(), p_au(100), key_au(), p_au(50)];
		let f = frames(&mut p, &aus);
		// The stream's first packet (the SPS) never arrives: the first keyframe cannot be
		// decoded by anyone.
		let mut r = receiver(Codec::H264, false);
		let t = Instant::now();
		for pkt in f[0].iter().skip(1).chain(f[1].iter()) {
			r.push(pkt, t);
		}
		assert!(drain(&mut r, t).is_empty());
		assert!(r.wants_keyframe() && r.waiting());
		// The next keyframe arrives whole: delivered.
		for pkt in f[2].iter().chain(f[3].iter()) {
			r.push(pkt, t);
		}
		let got = drain(&mut r, t);
		assert_eq!(got.len(), 2);
		assert_eq!(got[0].data, aus[2]);
		assert!(got[0].keyframe && got[0].discontinuity);

		// With parameter sets already seen, a keyframe whose SPS packet is lost... is torn by
		// the gap anyway (the hole is in its access unit). But a host that sends a BARE
		// keyframe gets it completed:
		let mut p = VideoPacketizer::with_ids(Codec::H264, 2, 500);
		let bare = nal(&[0x65, 0x88], 2000);
		let f = frames(&mut p, &[key_au(), p_au(10), bare.clone()]);
		let mut r = receiver(Codec::H264, false);
		for pkt in f.concat() {
			r.push(&pkt, t);
		}
		let got = drain(&mut r, t);
		assert_eq!(got.len(), 3);
		let mut expect = nal(&[0x67], 20);
		expect.extend(nal(&[0x68], 4));
		expect.extend(bare);
		assert_eq!(got[2].data, expect, "the cached SPS + PPS are in front");
		assert!(got[2].keyframe);
	}

	#[test]
	fn a_clean_stream_is_delivered_in_order_starting_at_the_keyframe() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 65000);
		let aus = vec![p_au(500), key_au(), p_au(2000), p_au(10)];
		let f = frames(&mut p, &aus);
		let mut r = receiver(Codec::H264, false);
		let t = Instant::now();
		for pkts in &f {
			for pkt in pkts {
				r.push(pkt, t);
			}
		}
		let got = drain(&mut r, t);
		// The leading P frame is dropped: a stream starts on a keyframe.
		assert_eq!(got.len(), 3);
		assert!(got[0].keyframe && got[0].discontinuity);
		assert_eq!(got[0].data, aus[1]);
		assert_eq!(got[1].data, aus[2]);
		assert!(!got[1].keyframe && !got[1].discontinuity);
		assert_eq!(got[2].rtp_ts, 9000);
		assert!(!r.wants_keyframe(), "the keyframe arrived");
		let ev = r.take_events();
		assert_eq!((ev.delivered, ev.dropped, ev.gaps), (3, 1, 0));
	}

	#[test]
	fn reordered_packets_are_put_back() {
		let mut p = VideoPacketizer::with_ids(Codec::H265, 1, 10);
		let mut key = nal(&[32 << 1, 1], 20);
		key.extend(nal(&[33 << 1, 1], 30));
		key.extend(nal(&[34 << 1, 1], 6));
		key.extend(nal(&[19 << 1, 1, 0x80], 5000));
		let aus = vec![key.clone(), nal(&[1 << 1, 1, 0x80], 4000)];
		let f = frames(&mut p, &aus);
		let mut all: Vec<Vec<u8>> = f.concat();
		all.swap(1, 4);
		all.swap(2, 3);
		let mut r = receiver(Codec::H265, false);
		let t = Instant::now();
		for pkt in &all {
			r.push(pkt, t);
		}
		let got = drain(&mut r, t);
		assert_eq!(got.len(), 2);
		assert_eq!(got[0].data, aus[0]);
		assert_eq!(got[1].data, aus[1]);
		assert_eq!(r.take_events().gaps, 0);
	}

	#[test]
	fn an_unrepaired_hole_drops_until_the_next_keyframe() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 0);
		let aus = vec![key_au(), p_au(3000), p_au(100), p_au(100), key_au(), p_au(50)];
		let f = frames(&mut p, &aus);
		let mut r = receiver(Codec::H264, false);
		r.set_max_delay_ms(60.0);
		let t0 = Instant::now();
		for (i, pkts) in f.iter().enumerate() {
			for (j, pkt) in pkts.iter().enumerate() {
				// Lose the middle packet of frame 1.
				if i == 1 && j == 1 {
					continue;
				}
				r.push(pkt, t0);
			}
		}
		// Within the hold window only the keyframe is out.
		let got = drain(&mut r, t0);
		assert_eq!(got.len(), 1);
		assert!(!r.wants_keyframe());
		// Past it: frame 1 is torn, 2 and 3 have no reference; the second keyframe resumes.
		let got = drain(&mut r, t0 + Duration::from_millis(80));
		assert_eq!(got.len(), 2);
		assert!(got[0].keyframe && got[0].discontinuity);
		assert_eq!(got[0].data, aus[4]);
		assert_eq!(got[1].data, aus[5]);
		assert!(!r.wants_keyframe(), "a clean keyframe was delivered");
		let ev = r.take_events();
		assert_eq!((ev.gaps, ev.dropped), (1, 3));
	}

	#[test]
	fn a_hole_with_no_keyframe_behind_it_wants_one() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 0);
		let aus = vec![key_au(), p_au(3000), p_au(100)];
		let f = frames(&mut p, &aus);
		let mut r = receiver(Codec::H264, false);
		r.set_max_delay_ms(60.0);
		let t0 = Instant::now();
		for (i, pkts) in f.iter().enumerate() {
			for (j, pkt) in pkts.iter().enumerate() {
				if i == 1 && j == 0 {
					continue;
				}
				r.push(pkt, t0);
			}
		}
		assert_eq!(drain(&mut r, t0).len(), 1);
		assert!(drain(&mut r, t0 + Duration::from_millis(80)).is_empty());
		assert!(r.wants_keyframe() && r.waiting());
		r.keyframe_requested();
		assert!(!r.wants_keyframe());
	}

	#[test]
	fn a_retransmit_inside_the_hold_window_heals_the_hole() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 0);
		let aus = vec![key_au(), p_au(3000), p_au(100)];
		let f = frames(&mut p, &aus);
		let mut r = receiver(Codec::H264, false);
		r.set_max_delay_ms(100.0);
		let t0 = Instant::now();
		for (i, pkts) in f.iter().enumerate() {
			for (j, pkt) in pkts.iter().enumerate() {
				if i == 1 && j == 1 {
					continue;
				}
				r.push(pkt, t0);
			}
		}
		assert_eq!(drain(&mut r, t0 + Duration::from_millis(20)).len(), 1);
		r.push(&f[1][1], t0 + Duration::from_millis(40));
		let got = drain(&mut r, t0 + Duration::from_millis(40));
		assert_eq!(got.len(), 2);
		assert_eq!(got[0].data, aus[1]);
		assert_eq!(r.take_events().gaps, 0);
	}

	#[test]
	fn rfi_reports_the_hole_and_resumes_at_the_recovery_frame() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 100);
		let mut recovery = recovery_sei(Codec::H264);
		recovery.extend(p_au(900));
		let aus = vec![key_au(), p_au(3000), p_au(100), recovery.clone(), p_au(80)];
		let f = frames(&mut p, &aus);
		let mut r = receiver(Codec::H264, true);
		r.set_max_delay_ms(200.0);
		let t0 = Instant::now();
		for pkt in &f[0] {
			r.push(pkt, t0);
		}
		assert_eq!(drain(&mut r, t0).len(), 1);
		// Frame 1 loses its second packet; frame 2 arrives.
		for (i, pkts) in f.iter().enumerate().skip(1).take(2) {
			for (j, pkt) in pkts.iter().enumerate() {
				if !(i == 1 && j == 1) {
					r.push(pkt, t0);
				}
			}
		}
		assert!(drain(&mut r, t0).is_empty());
		assert!(r.take_rfi_request().is_none(), "not before the reorder wait");
		// The hole outlasted the path's reordering: reported, while the repair still runs.
		let t1 = t0 + Duration::from_millis(10);
		assert!(drain(&mut r, t1).is_empty());
		let lost = rtp::seq(&f[1][1]).unwrap();
		assert_eq!(r.take_rfi_request(), Some((lost, lost)));
		// The host's recovery frame arrives: the receiver skips the hole and resumes there.
		for pkts in &f[3..] {
			for pkt in pkts {
				r.push(pkt, t1);
			}
		}
		let got = drain(&mut r, t1);
		assert_eq!(got.len(), 2, "recovery frame + the frame after it");
		assert!(got[0].recovery_point && got[0].discontinuity && !got[0].keyframe);
		assert_eq!(got[0].data, recovery);
		assert_eq!(got[1].data, aus[4]);
		assert!(!r.wants_keyframe(), "no keyframe needed");
	}

	#[test]
	fn rfi_without_a_recovery_frame_falls_back_to_a_keyframe_request() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 0);
		let aus = vec![key_au(), p_au(3000), p_au(100)];
		let f = frames(&mut p, &aus);
		let mut r = receiver(Codec::H264, true);
		r.set_max_delay_ms(60.0);
		let t0 = Instant::now();
		for (i, pkts) in f.iter().enumerate() {
			for (j, pkt) in pkts.iter().enumerate() {
				if !(i == 1 && j == 1) {
					r.push(pkt, t0);
				}
			}
		}
		assert_eq!(drain(&mut r, t0).len(), 1);
		// The hold window runs out: the hole is given up on, the recovery wait starts.
		let t1 = t0 + Duration::from_millis(70);
		assert!(drain(&mut r, t1).is_empty());
		assert!(r.take_rfi_request().is_some());
		assert!(!r.wants_keyframe(), "still waiting for the recovery frame");
		// No recovery frame within the wait: a keyframe after all.
		assert!(drain(&mut r, t1 + Duration::from_millis(200)).is_empty());
		assert!(r.wants_keyframe());
	}

	#[test]
	fn a_stream_restart_waits_for_the_new_keyframe() {
		let mut p = VideoPacketizer::with_ids(Codec::H264, 1, 0);
		let f = frames(&mut p, &[key_au(), p_au(100)]);
		let mut r = receiver(Codec::H264, false);
		let t = Instant::now();
		for pkt in f.concat() {
			r.push(&pkt, t);
		}
		assert_eq!(drain(&mut r, t).len(), 2);
		// The host restarts 16384 sequence numbers away, with a P frame first (wrongly).
		let mut p2 = VideoPacketizer::with_ids(Codec::H264, 2, p.next_seq().wrapping_add(1 << 14));
		let mut out = Vec::new();
		p2.packetize(&p_au(100), 9000, 0, &mut out);
		p2.packetize(&key_au(), 12000, 1, &mut out);
		for pkt in &out {
			r.push(pkt, t);
		}
		let got = drain(&mut r, t);
		assert_eq!(got.len(), 1);
		assert!(got[0].keyframe && got[0].discontinuity);
		assert_eq!(r.take_events().resyncs, 1);
	}

	#[test]
	fn reset_starts_over() {
		let mut r = VideoReceiver::new(Codec::H264, true);
		assert!(r.rfi() && r.waiting());
		r.reset(Codec::Av1, true);
		assert!(!r.rfi(), "AV1 has no recovery tag");
		assert_eq!(r.codec(), Codec::Av1);
		r.decoder_lost_sync();
		assert!(r.wants_keyframe());
	}
}
