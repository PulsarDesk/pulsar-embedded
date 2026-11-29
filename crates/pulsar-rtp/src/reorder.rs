//! RTP reorder / jitter buffer in front of the depacketizer.
//!
//! Adapted from `pulsar-mobile/mobile/src/rtp.rs` (same project, GPL-3.0-or-later).
//!
//! A single late or reordered datagram otherwise tears the access unit in flight. This buffer
//! holds out-of-order packets for a brief, RTT-bounded window and releases them in sequence
//! order. In-order packets (the steady state) fall straight through with no added latency.
//!
//! It only ORDERS: the NACKs (reorder / FEC waits, one re-NACK, the write-off) and the loss the
//! adaptive controller runs on come from the shared repair loop
//! (`pulsar_core::adapt::repair::RepairTracker`), which also sizes this buffer's wait
//! (`set_max_delay_ms` = its repair window plus one sweep), so both give up on a hole together.
//!
//! Packets are keyed by a 64-bit *extended* sequence number reconstructed from the 16-bit RTP
//! seq (so the map orders correctly across the wrap). On a stream discontinuity (the host's
//! encoder restarted on a fresh RTP base) the buffer resyncs to the new base instead of
//! stalling.
//!
//! With RFI on ([`ReorderBuffer::set_rfi`]) it also reports holes early (the range to send as
//! `DataMsg::MediaRfi`) and releases past a reported hole as soon as the host's recovery tag is
//! held behind it.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::rfi::{is_recovery_tag_packet, LATE_HALF_LIFE, REORDER_SLACK, RFI_REPORT_AFTER, RFI_REPORT_MAX};

/// Max buffered packets before we force a flush. A MEMORY guard only: the buffer is bounded
/// by time (`max_delay`, at most `MAX_DELAY_CAP_MS`), and a hole must be able to wait out its
/// repair window at any rate this client streams. The old 128 flushed past a hole after
/// 25-40 ms at 30-50 Mbit (3-5k packets/s), often before its delayed NACK had even left, so
/// no hole could be repaired at those rates. 4096 holds 250 ms up to ~16k packets/s (the
/// desktop renderer holds 512); ~6 MB at worst, only while a hole is held.
pub(crate) const REORDER_CAPACITY: usize = 4096;

/// Free-list bound for recycled packet buffers (separate from the hold bound above: the
/// steady state needs only a handful).
const POOL_CAPACITY: usize = 128;

/// Seq distance beyond which a jump is a stream restart (fresh RTP base) rather
/// than ordinary loss/reorder — resync to it instead of NACK-flooding / stalling.
/// Measured outside the window the buffer covers: behind the release cursor, or ahead
/// of the newest packet held (packets held behind a hole can be far more than this
/// ahead of the cursor).
pub(crate) const REORDER_RESYNC_DISTANCE: i32 = 256;

/// The longest a hole may hold the packets behind it (ms): the repair loop's bound
/// (`pulsar_core::adapt::repair::RENDERER_WAIT_MAX_MS`, the desktop renderer's cap).
/// Mirrored here (this crate has no core dependency); the client engine's tests pin the two.
pub const MAX_DELAY_CAP_MS: f32 = 250.0;

pub struct ReorderBuffer {
	/// Out-of-order packets awaiting release, keyed by extended seq, each with its arrival
	/// time (RFI report delay). Owned copies (the source recv datagram is reused by the
	/// batch). Recycled via `recycle`.
	buf: BTreeMap<u64, (Instant, Vec<u8>)>,
	/// Extended seq of the next packet to release in order (`None` until primed).
	next: Option<u64>,
	/// Extended seq of the newest packet seen (restart detection, see
	/// `REORDER_RESYNC_DISTANCE`).
	highest: u64,
	/// Max time the head-of-line packet may wait for a missing predecessor before
	/// we flush past the hole (a "declared gap"). See `set_max_delay_ms`.
	max_delay: Duration,
	/// When the current head-of-line block started waiting.
	blocked_since: Option<Instant>,
	/// Set by `pop_ready` when it skipped past a missing packet; read+cleared by the
	/// caller (`take_gap_declared`) to engage the awaiting-IDR gate + keyframe NACK.
	gap_declared: bool,
	/// The declared gap was a stream restart (fresh RTP base), not a hole (`take_resynced`).
	resynced: bool,
	/// Window counters for the ABR controller's *true* loss (declared gaps only).
	win_recv: u32,
	win_lost: u32,
	/// Free list of packet buffers so the hot path stays allocation-free.
	pool: Vec<Vec<u8>>,
	/// RFI: holes are reported to the host (`set_rfi`).
	rfi: bool,
	/// RFI: hole starts already reported; pruned once `next` passes them.
	reported: Vec<u64>,
	/// RFI: held packets that are the host's recovery tag (`is_recovery_tag_packet`).
	tags: BTreeSet<u64>,
	/// RFI: the lost range waiting to be sent to the host (merged since the last take).
	rfi_req: Option<(u16, u16)>,
	/// How late packets arrive behind their successors on this path (ms, a peak that halves
	/// every `LATE_HALF_LIFE`) and when it was last raised — sizes the RFI report delay.
	late_peak: f32,
	late_at: Option<Instant>,
	/// How long the first packets of a stream are held before any is released (see
	/// `set_start_hold`), and until when the current stream's hold runs.
	start_hold: Duration,
	start_hold_until: Option<Instant>,
}

/// Extended sequence numbers start one wrap up, so the release cursor can move BACK at
/// stream start (a packet that was sent before the first one to arrive) without underflow.
const EXT_BASE: u64 = 0x1_0000;

impl Default for ReorderBuffer {
	fn default() -> Self {
		Self::new()
	}
}

impl ReorderBuffer {
	pub fn new() -> Self {
		Self {
			buf: BTreeMap::new(),
			next: None,
			highest: 0,
			// No RTT yet: the repair loop's upper bound (it is sized from the first Pong on).
			max_delay: Duration::from_secs_f32(MAX_DELAY_CAP_MS / 1000.0),
			blocked_since: None,
			gap_declared: false,
			resynced: false,
			win_recv: 0,
			win_lost: 0,
			pool: Vec::new(),
			rfi: false,
			reported: Vec::new(),
			tags: BTreeSet::new(),
			rfi_req: None,
			late_peak: 0.0,
			late_at: None,
			start_hold: Duration::ZERO,
			start_hold_until: None,
		}
	}

	/// Hold the first packets of every stream (the first after `new` / `reset`, and after a
	/// resync) for `hold` before the first one is released; packets that arrive meanwhile with
	/// an EARLIER sequence number move the release point back. Default zero: the first packet
	/// to arrive is the stream's first, and one sent before it but arriving after it is
	/// dropped as "already passed" — which loses the parameter sets of the first keyframe when
	/// a relay hands the first two datagrams over in the wrong order (seen on the public relay).
	/// Not in the mobile client this buffer came from. Costs `hold` once per stream.
	pub fn set_start_hold(&mut self, hold: Duration) {
		self.start_hold = hold;
	}

	/// How long the stream-start hold still runs (`None` = not holding).
	pub fn start_hold_left(&self, now: Instant) -> Option<Duration> {
		self.start_hold_until.map(|t| t.saturating_duration_since(now))
	}

	fn begin_start_hold(&mut self, now: Instant) {
		self.start_hold_until = (!self.start_hold.is_zero()).then(|| now + self.start_hold);
	}

	/// Drop every held packet (recycling the buffers).
	fn drop_held(&mut self) {
		let drained: Vec<Vec<u8>> = self.buf.values_mut().map(|(_, v)| std::mem::take(v)).collect();
		self.buf.clear();
		for v in drained {
			self.recycle(v);
		}
		self.reported.clear();
		self.tags.clear();
	}

	/// Drop all buffered state — called on restream, where the host restarts its
	/// RTP sequence base (and the depacketizer is rebuilt).
	pub fn reset(&mut self) {
		self.drop_held();
		self.next = None;
		self.start_hold_until = None;
		self.blocked_since = None;
		self.gap_declared = false;
		self.resynced = false;
		self.win_recv = 0;
		self.win_lost = 0;
		self.rfi_req = None;
	}

	/// RFI on / off for this stream (see `RfiGate`). Off: nothing is reported or released early.
	pub fn set_rfi(&mut self, on: bool) {
		self.rfi = on;
		if !on {
			self.reported.clear();
			self.tags.clear();
			self.rfi_req = None;
		}
	}

	/// The lost range to report to the host (`DataMsg::MediaRfi`), if any, merged since the
	/// last call.
	pub fn take_rfi_request(&mut self) -> Option<(u16, u16)> {
		self.rfi_req.take()
	}

	fn report_lost(&mut self, first: u64, last: u64) {
		self.reported.push(first);
		let (first, last) = (first as u16, last as u16);
		self.rfi_req = Some(match self.rfi_req {
			Some((f, _)) => (f, last),
			None => (first, last),
		});
	}

	/// The reorder lateness peak at `now` (ms, decayed).
	fn late_ms(&self, now: Instant) -> f32 {
		let Some(at) = self.late_at else { return 0.0 };
		let half_lives = now.saturating_duration_since(at).as_secs_f32() / LATE_HALF_LIFE.as_secs_f32();
		self.late_peak * 0.5f32.powf(half_lives)
	}

	/// A packet filled a hole `late` after a later packet had arrived.
	fn note_late(&mut self, now: Instant, late: Duration) {
		let ms = late.as_secs_f32() * 1000.0;
		if ms >= self.late_ms(now) {
			self.late_peak = ms;
			self.late_at = Some(now);
		}
	}

	/// How long a hole waits before it is reported for RFI (see `REORDER_SLACK`).
	fn report_after(&self, now: Instant) -> Duration {
		Duration::from_secs_f32(self.late_ms(now) * REORDER_SLACK / 1000.0).clamp(RFI_REPORT_AFTER, RFI_REPORT_MAX)
	}

	/// RFI: report every hole in front of a held packet that has persisted `report_after`,
	/// once each (the early hole report — NACK repair keeps running meanwhile). Call once per
	/// drain, before `pop_ready`.
	pub fn poll_rfi(&mut self, now: Instant) {
		if !self.rfi {
			return;
		}
		let Some(next) = self.next else { return };
		self.reported.retain(|&s| s >= next);
		// Fast path: no hole at all (the held run is contiguous from `next`).
		match (self.buf.keys().next(), self.buf.keys().next_back()) {
			(Some(&lo), Some(&hi)) if lo == next && hi - lo + 1 == self.buf.len() as u64 => return,
			(None, _) => return,
			_ => {}
		}
		let wait = self.report_after(now);
		let mut expect = next;
		let mut found: Vec<(u64, u64)> = Vec::new();
		for (&s, (t, _)) in &self.buf {
			if s != expect && now.saturating_duration_since(*t) >= wait && !self.reported.contains(&expect) {
				found.push((expect, s - 1));
			}
			expect = s + 1;
		}
		for (f, l) in found {
			self.report_lost(f, l);
		}
	}

	/// RFI: how long until `poll_rfi` has a hole to report (`None` = no unreported hole). The
	/// client shortens its receive timeout to it, so a hole found at the end of a frame's
	/// burst is reported on time instead of at the next frame or recv timeout (the desktop
	/// renderer polls every 20 ms; this client's idle timeout is 50 ms).
	pub fn rfi_report_due(&self, now: Instant) -> Option<Duration> {
		if !self.rfi {
			return None;
		}
		let next = self.next?;
		let wait = self.report_after(now);
		let mut expect = next;
		let mut due: Option<Duration> = None;
		for (&s, (t, _)) in &self.buf {
			if s != expect && !self.reported.contains(&expect) {
				let left = (*t + wait).saturating_duration_since(now);
				due = Some(due.map_or(left, |d| d.min(left)));
			}
			expect = s + 1;
		}
		due
	}

	/// How long a hole may hold the packets behind it (ms): the shared repair loop's
	/// `RepairTracker::renderer_wait_ms` — its RTT-derived repair window plus one sweep
	/// (60-250 ms), the desktop renderer's `maxdelay`. The old `1.5 × RTT + 100 ms`
	/// (100-500 ms) froze every frame behind a hole for half a second on a jittery mobile
	/// link. Capped at `MAX_DELAY_CAP_MS`, never under 1 ms.
	pub fn set_max_delay_ms(&mut self, ms: f32) {
		let ms = if ms.is_finite() { ms.clamp(1.0, MAX_DELAY_CAP_MS) } else { MAX_DELAY_CAP_MS };
		self.max_delay = Duration::from_secs_f32(ms / 1000.0);
	}

	/// The current hold window (see `set_max_delay_ms`).
	pub fn max_delay(&self) -> Duration {
		self.max_delay
	}

	fn take_buf(&mut self, data: &[u8]) -> Vec<u8> {
		let mut v = self.pool.pop().unwrap_or_default();
		v.clear();
		v.extend_from_slice(data);
		v
	}

	/// Return a released buffer to the free list for reuse.
	pub fn recycle(&mut self, buf: Vec<u8>) {
		if self.pool.len() < POOL_CAPACITY {
			self.pool.push(buf);
		}
	}

	/// Insert one video RTP packet (an owned copy is taken), arriving now.
	pub fn push(&mut self, seq: u16, pkt: &[u8]) {
		self.push_at(seq, pkt, Instant::now());
	}

	/// Insert one video RTP packet (an owned copy is taken) that arrived at `now`.
	pub fn push_at(&mut self, seq: u16, pkt: &[u8], now: Instant) {
		self.win_recv = self.win_recv.saturating_add(1);

		let next = match self.next {
			Some(n) => n,
			None => {
				// First packet primes the release cursor.
				let ext = EXT_BASE + seq as u64;
				self.next = Some(ext);
				self.highest = ext;
				self.begin_start_hold(now);
				self.hold(ext, pkt, now);
				return;
			}
		};

		// Reconstruct the extended seq relative to the release cursor (wrap-aware:
		// the signed 16-bit delta picks the nearest extended value).
		let delta = seq.wrapping_sub(next as u16) as i16 as i32;
		let ext = (next as i64 + delta as i64) as u64;
		let ahead_of_newest = seq.wrapping_sub(self.highest as u16) as i16 as i32;

		// A jump larger than any plausible reorder/loss burst = the encoder restarted
		// with a fresh RTP base. Resync to it (re-anchoring the decoder) instead of
		// treating the whole distance as loss and NACK-flooding / stalling forever.
		// Far behind the cursor, or far ahead of the newest packet: everything between
		// (a retransmit of a held hole, packets queued behind it) is this stream.
		if delta < -REORDER_RESYNC_DISTANCE || ahead_of_newest > REORDER_RESYNC_DISTANCE {
			self.drop_held();
			self.next = Some(ext);
			self.highest = ext;
			self.blocked_since = None;
			self.gap_declared = true; // ask the decoder to re-anchor on the new stream
			self.resynced = true;
			self.begin_start_hold(now);
			self.hold(ext, pkt, now);
			return;
		}

		// Stream start: nothing was released yet, so a packet from before the first arrival
		// is not "passed" — the stream starts there.
		if ext < next && self.start_hold_until.is_some() {
			self.next = Some(ext);
			self.hold(ext, pkt, now);
			return;
		}
		// Behind the cursor (already released or given up on) or a duplicate → drop.
		if ext < next || self.buf.contains_key(&ext) {
			return;
		}
		if ext < self.highest {
			// A hole filled: how long after the first later packet did it come?
			if let Some(t) = self.buf.range(ext + 1..).map(|(_, (t, _))| *t).min() {
				self.note_late(now, now.saturating_duration_since(t));
			}
		}
		self.highest = self.highest.max(ext);

		self.hold(ext, pkt, now);
	}

	fn hold(&mut self, ext: u64, pkt: &[u8], now: Instant) {
		if self.rfi && is_recovery_tag_packet(pkt) {
			self.tags.insert(ext);
		}
		let b = self.take_buf(pkt);
		self.buf.insert(ext, (now, b));
	}

	/// Pop the next packet to feed the depacketizer, in sequence order. Returns
	/// `None` while the head-of-line packet is missing and still within its wait
	/// window. On overflow or timeout it skips the hole (declaring a gap — see
	/// `take_gap_declared`) and resumes releasing in order. RFI: a hole already reported
	/// to the host is skipped at once when its recovery frame is held behind it — every
	/// frame from the hole up to it was predicted from the lost one, and holding them for
	/// the whole repair window would release them as one burst behind the recovery frame.
	pub fn pop_ready(&mut self, now: Instant) -> Option<Vec<u8>> {
		if let Some(until) = self.start_hold_until {
			if now < until {
				return None;
			}
			self.start_hold_until = None;
		}
		loop {
			let next = self.next?;
			let &first = self.buf.keys().next()?;

			if first < next {
				// Stale leftover (push normally drops these) — discard defensively.
				if let Some((_, v)) = self.buf.remove(&first) {
					self.recycle(v);
				}
				self.tags.remove(&first);
				continue;
			}
			if first == next {
				let (_, v) = self.buf.remove(&first).expect("key just observed");
				self.tags.remove(&first);
				self.next = Some(next.wrapping_add(1));
				self.blocked_since = None;
				return Some(v);
			}

			// first > next → a hole at `next`. Hold until max_delay / capacity.
			let overflow = self.buf.len() > REORDER_CAPACITY;
			// RFI: only past a hole reported as lost — a fresh one in front of the tag is most
			// likely a packet still on its way (the tag answers an older report).
			let recovered = self.rfi && self.reported.contains(&next) && self.tags.range(next..).next().is_some();
			let timed_out = match self.blocked_since {
				Some(t) => now.saturating_duration_since(t) >= self.max_delay,
				None => {
					self.blocked_since = Some(now);
					false
				}
			};
			if !(overflow || timed_out || recovered) {
				return None;
			}

			// A hole given up on before it was reported (the buffer filled up, a short wait)
			// is reported now.
			if self.rfi && !self.reported.contains(&next) {
				self.report_lost(next, first - 1);
			}
			// Declare a gap: count the skipped seqs as true loss and jump the cursor
			// to the next available packet (released in order on the next iteration).
			self.win_lost = self.win_lost.saturating_add((first - next) as u32);
			self.next = Some(first);
			self.blocked_since = None;
			self.gap_declared = true;
		}
	}

	/// True (and cleared) if `pop_ready` skipped past a missing packet since the last
	/// call — the caller engages the awaiting-IDR gate + sends a keyframe NACK.
	pub fn take_gap_declared(&mut self) -> bool {
		std::mem::replace(&mut self.gap_declared, false)
	}

	/// True (and cleared) if the last declared gap was a stream restart (fresh RTP base).
	pub fn take_resynced(&mut self) -> bool {
		std::mem::replace(&mut self.resynced, false)
	}

	/// Window `(received, lost)` packet counts, resetting the window. `lost` counts only
	/// declared gaps (holes flushed past) — NOT reordering. Diagnostics: the ABR runs on
	/// the repair loop's window (`RepairTracker::take_window`).
	pub fn take_loss_window(&mut self) -> (u32, u32) {
		let out = (self.win_recv, self.win_lost);
		self.win_recv = 0;
		self.win_lost = 0;
		out
	}
}
