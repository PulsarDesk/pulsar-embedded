//! Reference-frame invalidation (RFI), client side: the recovery-tag test and the gate that
//! decides which access units may go to the decoder after a hole.
//!
//! Adapted from `pulsar-mobile/mobile/src/rtp.rs` (same project, GPL-3.0-or-later), itself a
//! port of the desktop renderer (`pulsar-desktop/crates/pulsar-render/src/stream/rtp.rs`).

use std::time::{Duration, Instant};

use crate::annexb::{au_has_recovery_tag, au_is_keyframe};
use crate::Codec;

// ── Reference-frame invalidation (RFI) ─────────────────────────────────────────────────
//
// Ported from the desktop renderer (`pulsar-desktop` crates/pulsar-render/src/stream/rtp.rs),
// constants and semantics unchanged. When the host advertises `FEAT_RFI` and streams with a
// deep reference buffer for us (`StreamReq::rfi`), a hole is reported to it early —
// `RFI_REPORT_AFTER` after the first packet behind it, longer on a path that reorders — while
// NACK repair still runs, so the host can still reach the lost frame in its reference buffer:
// it invalidates it and tags its next frame (predicted from an older, intact one) with a
// Pulsar SEI. If the repair fails, the client drops access units until that tag (or a
// keyframe) instead of waiting for an IDR; no recovery within `rfi_timeout` → the keyframe
// request after all. A repaired hole costs nothing but a slightly less efficient frame.

/// How long a hole must persist before it is reported, at least (plain reordering heals
/// faster)…
pub(crate) const RFI_REPORT_AFTER: Duration = Duration::from_millis(3);
/// …and while the path reorders, `REORDER_SLACK` × the recent reorder lateness, at most
/// `RFI_REPORT_MAX` (a hole given up on is reported at once). The desktop measured a fixed
/// 3 ms reporting every late packet of a reordering path as lost (each answered with a
/// recovery frame, release-at-tag then skipped packets still in flight: 11 fps).
pub(crate) const REORDER_SLACK: f32 = 1.25;
pub(crate) const RFI_REPORT_MAX: Duration = Duration::from_millis(100);
/// How fast the reorder lateness peak decays (halves every this long without a new sample).
pub(crate) const LATE_HALF_LIFE: Duration = Duration::from_secs(2);
/// Waiting longer than this for a recovery frame → ask for a keyframe (`rfi_timeout`: at least
/// this, more on a slow path). The wait starts only when the repair window ran out, by which
/// time a recovery frame (sent ~1 RTT after the report) has normally arrived already. Every
/// further hole seen while waiting restarts it (that hole was reported too).
pub const RFI_TIMEOUT: Duration = Duration::from_millis(150);
/// Upper bound on one recovery wait, however many holes keep restarting `RFI_TIMEOUT`.
pub const RFI_GIVE_UP: Duration = Duration::from_millis(1000);
/// The host's recovery-tag SEI UUID.
pub(crate) const RFI_UUID: [u8; 16] = crate::RFI_RECOVERY_UUID;

/// The recovery wait for the current RTT: `RFI_TIMEOUT`, or 1.5 RTT + 50 ms when that is
/// longer (a report can only be answered after a round trip), never past `RFI_GIVE_UP`.
pub fn rfi_timeout(rtt: Option<Duration>) -> Duration {
	let by_rtt = rtt.map_or(Duration::ZERO, |r| r * 3 / 2 + Duration::from_millis(50));
	RFI_TIMEOUT.max(by_rtt).min(RFI_GIVE_UP)
}

/// The RTP packet is the host's RFI recovery tag: a single-NAL packet holding the
/// user-data-unregistered SEI with `RFI_UUID` (H.264 type 6 or HEVC prefix SEI 39). The host
/// sends it as a packet of its own, the first of the recovery frame.
pub fn is_recovery_tag_packet(p: &[u8]) -> bool {
	let Some(pl) = crate::rtp::payload(p) else { return false };
	let at = |h: usize| pl.len() >= h + 18 && pl[h] == 5 && pl[h + 1] == 16 && pl[h + 2..h + 18] == RFI_UUID;
	(!pl.is_empty() && pl[0] & 0x1f == 6 && at(1)) || (pl.len() > 2 && (pl[0] >> 1) & 0x3f == 39 && at(2))
}

/// RFI resume gate for the client's decode path (the desktop depacketizer's `awaiting_idr` /
/// `awaiting_recovery` / `rfi_fallback` logic): which access units may go to the decoder after
/// a hole the reorder buffer gave up on. Used only while the stream runs with RFI; the plain
/// wait-for-keyframe gate in the client covers the rest. Pure (time is passed in).
#[derive(Debug, Default)]
pub struct RfiGate {
	/// Access units are dropped until a whole keyframe (or, after a timed-out recovery wait,
	/// a whole recovery frame — `fallback`).
	waiting_idr: bool,
	/// Access units are dropped until the host's recovery frame or a keyframe: (first hole of
	/// this wait, latest hole).
	awaiting_recovery: Option<(Instant, Instant)>,
	/// The keyframe wait came from a recovery wait that timed out — a whole recovery frame
	/// still ends it: holes keep being reported, and the host invalidates every frame
	/// predicted from a lost one, so its recovery frame references one this decoder holds. At
	/// high loss a small recovery frame arrives whole long before a large keyframe does.
	fallback: bool,
	/// RTP timestamp of the access unit the last hole ran into: never decoded (torn).
	gap_ts: Option<u32>,
}

impl RfiGate {
	pub fn new() -> Self {
		Self::default()
	}

	/// Start (or restart) in "wait for a keyframe": every access unit is dropped until a whole
	/// keyframe arrives. A receiver begins every stream this way, so its consumer always starts
	/// on a keyframe. (Not in the mobile client this module came from.)
	pub fn await_keyframe(&mut self) {
		self.awaiting_recovery = None;
		self.fallback = false;
		self.waiting_idr = true;
		self.gap_ts = None;
	}

	/// Whether access units are currently being dropped (waiting for a keyframe or a recovery
	/// frame).
	pub fn waiting(&self) -> bool {
		self.waiting_idr || self.awaiting_recovery.is_some()
	}

	/// The reorder buffer gave up on a hole; `post` is the first packet released after it.
	/// The access unit it belongs to is torn — unless it is the recovery tag itself (a packet
	/// of its own, the first of its frame: the common case at high loss). Then wait for the
	/// recovery frame; a further hole while waiting restarts the timeout.
	pub fn on_hole(&mut self, post: &[u8], now: Instant) {
		self.gap_ts = if is_recovery_tag_packet(post) { None } else { rtp_ts(post) };
		if !self.waiting_idr {
			self.awaiting_recovery = Some(match self.awaiting_recovery {
				Some((first, _)) => (first, now),
				None => (now, now),
			});
		}
	}

	/// The stream restarted on a fresh RTP base (`post` = its first packet): wait for its
	/// keyframe; no recovery frame can bridge an encoder restart.
	pub fn on_resync(&mut self, post: &[u8]) {
		self.awaiting_recovery = None;
		self.fallback = false;
		self.waiting_idr = true;
		self.gap_ts = rtp_ts(post);
	}

	/// Access units are being dropped until a keyframe (the client asks the host for one).
	pub fn wants_keyframe(&self) -> bool {
		self.waiting_idr
	}

	/// A recovery wait that ran out turns into a keyframe wait. True when it just did.
	pub fn poll(&mut self, now: Instant, rtt: Option<Duration>) -> bool {
		let Some((first, last)) = self.awaiting_recovery else { return false };
		if now.saturating_duration_since(last) >= rfi_timeout(rtt) || now.saturating_duration_since(first) >= RFI_GIVE_UP {
			self.awaiting_recovery = None;
			self.waiting_idr = true;
			self.fallback = true;
			return true;
		}
		false
	}

	/// May this access unit (RTP timestamp `ts`) go to the decoder? A torn one never does
	/// (not even a keyframe); while waiting, only a whole keyframe or recovery frame ends the
	/// wait.
	pub fn admit(&mut self, codec: Codec, au: &[u8], ts: u32, now: Instant, rtt: Option<Duration>) -> bool {
		let whole = self.gap_ts != Some(ts);
		if !self.waiting_idr && self.awaiting_recovery.is_none() {
			if !whole {
				// A torn AU outside any wait (cannot happen after `on_hole`): its references
				// are gone, so wait for a keyframe.
				self.waiting_idr = true;
			}
			return whole;
		}
		// Only scanned while waiting (the steady state decodes every whole AU).
		let key = whole && au_is_keyframe(codec, au);
		let tag = whole && au_has_recovery_tag(codec, au);
		if self.waiting_idr {
			if !key && !(self.fallback && tag) {
				return false;
			}
			self.waiting_idr = false;
			self.fallback = false;
		}
		if self.awaiting_recovery.is_some() {
			if key || tag {
				self.awaiting_recovery = None;
			} else {
				self.poll(now, rtt);
				return false;
			}
		}
		if !whole {
			// A torn AU outside any wait (cannot happen after `on_hole`): its references are
			// gone, so wait for a keyframe.
			self.waiting_idr = true;
			return false;
		}
		true
	}
}

/// RTP timestamp of a datagram.
pub(crate) fn rtp_ts(p: &[u8]) -> Option<u32> {
	(p.len() >= 12).then(|| u32::from_be_bytes([p[4], p[5], p[6], p[7]]))
}
