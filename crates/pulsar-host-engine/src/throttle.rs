//! Limits on guessing the host's passwords and 2FA codes (the desktop host's `auth::throttle`).
//!
//! Every guess is charged BEFORE it is checked and given back when it was right, so sessions opened
//! in parallel share one allowance and a client that goes silent has paid. It is counted twice:
//!
//! * per [`Source`]: 5 wrong ones lock it out for 5 minutes;
//! * per lasting secret over all sources ([`Secret`]): relay IDs and addresses are free to change,
//!   neither gives a fresh budget.
//!
//! A device this host knows by its key has counters of its own, so strangers can neither use up its
//! guesses nor lock it out.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Wrong attempts from one source before it is locked out, the lockout, and the window the
/// attempts are counted in.
const MAX_FAILS: u32 = 5;
pub(crate) const LOCKOUT: Duration = Duration::from_secs(300);
const FAIL_WINDOW: Duration = Duration::from_secs(600);
/// Wrong passwords host-wide that force a one-time-password rotation, at most once per cooldown.
pub(crate) const GLOBAL_FAILS: u32 = 20;
const GLOBAL_COOLDOWN: Duration = Duration::from_secs(60);
/// One more guess per this long once a [`Secret`]'s budget is empty: 288 a day. For a 2FA code
/// (three of a million are valid at a time) that is under 0.1 % a day.
const REFILL: Duration = Duration::from_secs(300);
/// 2FA codes: after [`SLOW_AFTER`] wrong ones within a [`DAY`] only one more per hour, until they are a day old
/// (as the desktop host). Guessing without a pause then gets about 24 a day.
const REFILL_SLOW: Duration = Duration::from_secs(3600);
const SLOW_AFTER: usize = 20;
/// The host's user is told at this many wrong 2FA codes within a day, once a day.
const ALERT_AFTER: usize = 10;
const DAY: Duration = Duration::from_secs(86_400);
/// Stale sources are dropped above this many.
const MAX_SOURCES: usize = 1024;

/// The lasting secrets a client can guess at. (The one-time password is long and rotates.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Secret {
	/// The connect password.
	Password,
	/// The 2FA code.
	Totp,
}

impl Secret {
	/// Wrong guesses all strangers together get before the budget is empty.
	fn burst(self) -> u32 {
		match self {
			Secret::Password => 20,
			Secret::Totp => 10,
		}
	}
}

/// Whom a guess is counted against.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
	/// The static key of a device this host knows: paired, or it proved the connect password or a
	/// 2FA code before.
	Known([u8; 32]),
	/// A relay ID.
	Id(u32),
	/// A direct peer's address; an IPv6 one by its /64 (one machine can use every address in it).
	Net(Option<IpAddr>),
}

impl Source {
	/// A device this host knows by its key.
	pub fn known(&self) -> bool {
		matches!(self, Source::Known(_))
	}

	/// `known`: the client's key when this host knows the device. `id`: its relay ID (0 = none).
	pub(crate) fn new(known: Option<[u8; 32]>, id: u32, ip: Option<IpAddr>) -> Self {
		if let Some(key) = known {
			return Source::Known(key);
		}
		if id != 0 {
			return Source::Id(id);
		}
		Source::Net(ip.map(|ip| match ip.to_canonical() {
			IpAddr::V6(v6) => {
				let s = v6.segments();
				IpAddr::from([s[0], s[1], s[2], s[3], 0, 0, 0, 0])
			}
			v4 => v4,
		}))
	}
}

struct Fails {
	count: u32,
	last: Instant,
}

/// What is left of a budget, and when it last grew.
struct Budget {
	left: u32,
	at: Instant,
	/// When the guesses of the last [`DAY`] were paid for (right ones are taken out again).
	wrong: Vec<Instant>,
}

#[derive(Default)]
struct State {
	sources: HashMap<Source, Fails>,
	/// Per secret: one for all strangers (`None`), one per known device.
	budgets: HashMap<(Secret, Option<Source>), Budget>,
	wrong_passwords: u32,
	last_rotation: Option<Instant>,
	/// When the host's user was last told about wrong 2FA codes.
	alerted: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Throttle(Mutex<State>);

fn budget_key(secret: Secret, src: &Source) -> (Secret, Option<Source>) {
	(secret, src.known().then(|| src.clone()))
}

impl Throttle {
	pub(crate) fn locked_out(&self, src: &Source, now: Instant) -> bool {
		let s = self.0.lock().unwrap();
		s.sources.get(src).is_some_and(|f| f.count >= MAX_FAILS && now.saturating_duration_since(f.last) < LOCKOUT)
	}

	/// Start one guess: charge it to `src`. False when it is locked out (the guess must not be
	/// checked). A right one is given back with [`Self::refund`].
	pub(crate) fn begin(&self, src: &Source, now: Instant) -> bool {
		let mut s = self.0.lock().unwrap();
		if s.sources.len() > MAX_SOURCES {
			s.sources.retain(|_, f| now.saturating_duration_since(f.last) <= FAIL_WINDOW);
		}
		let f = s.sources.entry(src.clone()).or_insert(Fails { count: 0, last: now });
		let quiet = now.saturating_duration_since(f.last);
		// A served lockout starts the count over.
		if quiet > FAIL_WINDOW || (f.count >= MAX_FAILS && quiet >= LOCKOUT) {
			f.count = 0;
		}
		if f.count >= MAX_FAILS {
			return false;
		}
		f.count += 1;
		f.last = now;
		true
	}

	/// The guess [`Self::begin`] charged was right, or was not checked.
	pub(crate) fn refund(&self, src: &Source) {
		if let Some(f) = self.0.lock().unwrap().sources.get_mut(src) {
			f.count = f.count.saturating_sub(1);
		}
	}

	/// `src` was let in: its count starts over. The budgets stay.
	pub(crate) fn clear(&self, src: &Source) {
		self.0.lock().unwrap().sources.remove(src);
	}

	/// Pay for one guess at `secret`; false = nothing left, the guess must not be checked.
	pub(crate) fn take(&self, secret: Secret, src: &Source, now: Instant) -> bool {
		let mut s = self.0.lock().unwrap();
		let b = s.budgets.entry(budget_key(secret, src)).or_insert(Budget { left: secret.burst(), at: now, wrong: Vec::new() });
		b.wrong.retain(|t| now.saturating_duration_since(*t) < DAY);
		let refill = if secret == Secret::Totp && b.wrong.len() >= SLOW_AFTER { REFILL_SLOW } else { REFILL };
		let steps = (now.saturating_duration_since(b.at).as_secs() / refill.as_secs()) as u32;
		b.left = b.left.saturating_add(steps).min(secret.burst());
		b.at = if b.left == secret.burst() { now } else { b.at + refill * steps };
		if b.left == 0 {
			tracing::warn!(?secret, "too many wrong guesses overall: not checking this one");
			return false;
		}
		b.left -= 1;
		b.wrong.push(now);
		true
	}

	/// After a wrong 2FA code: how many there were within a day, when the host's user should hear about it now.
	pub(crate) fn totp_alert(&self, src: &Source, now: Instant) -> Option<usize> {
		let mut s = self.0.lock().unwrap();
		let wrong = s.budgets.get(&budget_key(Secret::Totp, src))?.wrong.len();
		if wrong < ALERT_AFTER || s.alerted.is_some_and(|t| now.saturating_duration_since(t) < DAY) {
			return None;
		}
		s.alerted = Some(now);
		Some(wrong)
	}

	/// The guess was right: give it back.
	pub(crate) fn give_back(&self, secret: Secret, src: &Source) {
		if let Some(b) = self.0.lock().unwrap().budgets.get_mut(&budget_key(secret, src)) {
			b.left = (b.left + 1).min(secret.burst());
			b.wrong.pop();
		}
	}

	/// Count one wrong password, whoever sent it. True when the one-time password must rotate.
	pub(crate) fn wrong_password(&self, now: Instant) -> bool {
		let mut s = self.0.lock().unwrap();
		s.wrong_passwords += 1;
		let rotate = s.wrong_passwords >= GLOBAL_FAILS
			&& s.last_rotation.is_none_or(|r| now.saturating_duration_since(r) >= GLOBAL_COOLDOWN);
		if rotate {
			s.wrong_passwords = 0;
			s.last_rotation = Some(now);
		}
		rotate
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn net(ip: &str) -> Source {
		Source::new(None, 0, Some(ip.parse().unwrap()))
	}

	#[test]
	fn sources_group_addresses_and_prefer_the_known_key() {
		assert_eq!(net("2001:db8:1:2::1"), net("2001:db8:1:2:ffff::9"));
		assert_ne!(net("2001:db8:1:2::1"), net("2001:db8:1:3::1"));
		assert_eq!(net("::ffff:192.0.2.1"), net("192.0.2.1"));
		assert_ne!(net("192.0.2.1"), net("192.0.2.2"));
		let ip = Some("192.0.2.1".parse().unwrap());
		assert_eq!(Source::new(None, 123_456_789, ip), Source::Id(123_456_789));
		assert_eq!(Source::new(Some([7; 32]), 123_456_789, ip), Source::Known([7; 32]));
	}

	#[test]
	fn five_wrong_attempts_lock_a_source_out_for_five_minutes() {
		let (t, t0, a) = (Throttle::default(), Instant::now(), net("192.0.2.1"));
		// Sessions opened side by side: none of these has a result yet.
		assert_eq!((0..20).filter(|_| t.begin(&a, t0)).count() as u32, MAX_FAILS);
		assert!(t.locked_out(&a, t0));
		assert!(!t.locked_out(&net("192.0.2.2"), t0), "per source");
		// A right one is given back.
		t.refund(&a);
		assert!(!t.locked_out(&a, t0) && t.begin(&a, t0));
		// Refused attempts do not extend the lockout; a served one starts over.
		assert!(!t.begin(&a, t0 + LOCKOUT - Duration::from_secs(1)));
		assert!(!t.locked_out(&a, t0 + LOCKOUT));
		assert_eq!((0..20).filter(|_| t.begin(&a, t0 + LOCKOUT)).count() as u32, MAX_FAILS);
	}

	#[test]
	fn success_clears_the_count() {
		let (t, t0, a) = (Throttle::default(), Instant::now(), net("192.0.2.1"));
		for _ in 0..4 {
			t.begin(&a, t0);
		}
		t.clear(&a);
		assert_eq!((0..20).filter(|_| t.begin(&a, t0)).count() as u32, MAX_FAILS);
	}

	#[test]
	fn new_ids_give_no_fresh_guesses_and_known_devices_keep_theirs() {
		let (t, now) = (Throttle::default(), Instant::now());
		let owner = Source::Known([7; 32]);
		for secret in [Secret::Totp, Secret::Password] {
			let burst = secret.burst() as usize;
			let strangers = |at| (1..1000).filter(|i| t.take(secret, &Source::Id(*i), at)).count();
			assert_eq!(strangers(now), burst);
			assert!(t.take(secret, &owner, now), "strangers used up a known device's guesses");
			t.give_back(secret, &owner);
			// One more per 5 minutes, up to the burst again.
			assert_eq!(strangers(now + REFILL - Duration::from_secs(1)), 0);
			assert_eq!(strangers(now + REFILL), 1);
			assert_eq!(strangers(now + REFILL * 2), 1);
			assert_eq!(strangers(now + Duration::from_secs(86_400)), burst);
			// The known device's budget is bounded too.
			assert_eq!((0..1000).filter(|_| t.take(secret, &owner, now)).count(), burst);
		}
	}

	/// Guessing without a pause gets about one 2FA code an hour, the host's user hears of it once a day, and a
	/// quiet day brings the full budget back.
	#[test]
	fn sustained_2fa_guessing_slows_down_and_alerts_once_a_day() {
		let (t, now) = (Throttle::default(), Instant::now());
		let (mut day1, mut rest, mut alerts) = (0, 0, Vec::new());
		for minute in 0..30 * 1440u64 {
			let at = now + Duration::from_secs(minute * 60);
			// A new ID every time.
			let src = Source::Id(minute as u32 + 1);
			if t.take(Secret::Totp, &src, at) {
				*(if minute < 1440 { &mut day1 } else { &mut rest }) += 1;
				alerts.extend(t.totp_alert(&src, at));
			}
		}
		assert!((40..=45).contains(&day1), "{day1}");
		assert!(rest <= 29 * 25, "{rest}");
		assert_eq!(alerts[0], ALERT_AFTER);
		assert!((29..=30).contains(&alerts.len()), "{}", alerts.len());
		let later = now + DAY * 32;
		assert_eq!((0..100).filter(|_| t.take(Secret::Totp, &Source::Id(1), later)).count(), 10);
	}

	/// Right codes do not count, a few typos do not raise the alarm, and the connect password does not slow down.
	#[test]
	fn only_many_wrong_2fa_codes_alert_or_slow_down() {
		let (t, now, src) = (Throttle::default(), Instant::now(), Source::Known([7; 32]));
		for _ in 0..50 {
			assert!(t.take(Secret::Totp, &src, now));
			t.give_back(Secret::Totp, &src);
		}
		for _ in 0..ALERT_AFTER - 1 {
			assert!(t.take(Secret::Totp, &src, now));
			assert_eq!(t.totp_alert(&src, now), None);
		}
		let passwords = (0..1440).filter(|m| t.take(Secret::Password, &src, now + Duration::from_secs(m * 60))).count();
		assert!(passwords > 288, "{passwords}");
	}

	#[test]
	fn many_wrong_passwords_rotate_the_one_time_password_once_a_minute() {
		let (t, t0) = (Throttle::default(), Instant::now());
		let rotations = |at| (0..GLOBAL_FAILS * 3).filter(|_| t.wrong_password(at)).count();
		assert_eq!(rotations(t0), 1);
		assert_eq!(rotations(t0 + GLOBAL_COOLDOWN), 1);
	}
}
