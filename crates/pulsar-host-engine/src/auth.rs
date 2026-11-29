//! The host's access gate: what happens between `Node::next_incoming` and the serve loop.
//!
//! The rules are the desktop host's (`pulsar-desktop/src-tauri/src/auth.rs`, `pairing.rs`,
//! `host.rs` accept loop — that code is Tauri-bound, so it is re-implemented here on
//! pulsar-core's public auth helpers):
//!
//! * unattended access on → accept, no password, no approval;
//! * else the client's first attempt is checked against the one-time password and the
//!   persistent connect password (PAKE for current clients, plaintext from old ones);
//! * else `NeedPassword`, then a race between the approver (if the host has one), further
//!   password attempts, a 60 s idle limit and a 120 s total limit;
//! * 5 wrong attempts from one peer lock it out for 5 minutes; 20 wrong guesses in all rotate
//!   the one-time password;
//! * with a TOTP secret set, a client that came in by password or unattended access must also
//!   send the current code.
//!
//! * a paired device (its key in `paired_devices.json`, see `pairing`) skips the password, the
//!   approver and the lockout, not the 2FA.
//!
//! Not here (the apps have them, a console host does not need them yet): same-device
//! pre-authorisation, reverse connects, view-only approval.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pulsar_core::service::{self, AuthAttempt, ClientAuth, Credential, TotpReply};
use pulsar_core::Session;

use crate::config::{Approval, ApprovalRequest, Approver, AuthVia};

/// How long the host waits for a client's first message before it drops the session.
const FIRST_MESSAGE: Duration = Duration::from_secs(60);
/// The approval / password race ends this long after the last password attempt…
const RACE_IDLE: Duration = Duration::from_secs(60);
/// …and at the latest after this long.
const RACE_TOTAL: Duration = Duration::from_secs(120);
/// Wrong attempts from one peer before it is locked out, the lockout, and the window the
/// attempts are counted in.
const MAX_FAILS: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(300);
const FAIL_WINDOW: Duration = Duration::from_secs(600);
/// Wrong guesses host-wide that force a one-time-password rotation, at most once per cooldown.
const GLOBAL_FAILS: u32 = 20;
const GLOBAL_COOLDOWN: Duration = Duration::from_secs(60);
/// The 2FA step: total time and wrong codes allowed.
const TOTP_TOTAL: Duration = Duration::from_secs(90);
const TOTP_MAX_WRONG: u32 = 5;

/// Why a client was not let in (the `SessionRejected` event's reason).
pub(crate) type Refusal = &'static str;

#[derive(Default)]
struct PeerFails {
	count: u32,
	window_start: Option<Instant>,
	locked_until: Option<Instant>,
}

#[derive(Default)]
struct ThrottleState {
	peers: HashMap<String, PeerFails>,
	global: u32,
	last_rotation: Option<Instant>,
}

/// The gate's shared state: credentials and the brute-force throttle.
pub(crate) struct Gate {
	otp: Mutex<String>,
	throttle: Mutex<ThrottleState>,
	approver: Option<Approver>,
	/// Called with the new one-time password after each rotation.
	on_otp: Box<dyn Fn(String) + Send + Sync>,
}

/// The settings a connection is judged by (read fresh for every connection).
#[derive(Clone, Debug, Default)]
pub(crate) struct Policy {
	pub unattended: bool,
	pub connect_password: String,
	pub totp_secret: String,
}

impl Gate {
	pub(crate) fn new(one_time_password: bool, approver: Option<Approver>, on_otp: Box<dyn Fn(String) + Send + Sync>) -> Self {
		let otp = if one_time_password { service::gen_password() } else { String::new() };
		Self { otp: Mutex::new(otp), throttle: Mutex::new(ThrottleState::default()), approver, on_otp }
	}

	/// Ask the person at the host, if the host has a way to ask.
	pub(crate) fn ask(
		&self,
		request: ApprovalRequest,
	) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = Approval> + Send>>> {
		self.approver.as_ref().map(|a| a(request))
	}

	/// The current one-time password (empty = none).
	pub(crate) fn otp(&self) -> String {
		self.otp.lock().unwrap().clone()
	}

	/// One-time passwords on (a fresh one now) or off (none, none accepted).
	pub(crate) fn set_otp_enabled(&self, on: bool) {
		let new = {
			let mut g = self.otp.lock().unwrap();
			if on == !g.is_empty() {
				return;
			}
			*g = if on { service::gen_password() } else { String::new() };
			g.clone()
		};
		(self.on_otp)(new);
	}

	/// Replace the one-time password (no-op when there is none).
	pub(crate) fn rotate_otp(&self) {
		let new = {
			let mut g = self.otp.lock().unwrap();
			if g.is_empty() {
				return;
			}
			*g = service::gen_password();
			g.clone()
		};
		(self.on_otp)(new);
	}

	/// A client proved `used`: consume it if it is still the live one (single use).
	fn try_consume_otp(&self, used: &str) -> bool {
		let new = {
			let mut g = self.otp.lock().unwrap();
			if g.is_empty() || service::norm_otp(&g) != service::norm_otp(used) {
				return false;
			}
			*g = service::gen_password();
			g.clone()
		};
		(self.on_otp)(new);
		true
	}

	fn locked_out(&self, peer: &str, now: Instant) -> bool {
		let mut t = self.throttle.lock().unwrap();
		match t.peers.get_mut(peer) {
			Some(p) => match p.locked_until {
				Some(until) if now < until => true,
				Some(_) => {
					// A served lockout starts the count over.
					*p = PeerFails::default();
					false
				}
				None => false,
			},
			None => false,
		}
	}

	/// Count one wrong attempt. Returns `true` when the peer is locked out now.
	fn fail(&self, peer: &str, now: Instant) -> bool {
		let (locked, rotate) = {
			let mut t = self.throttle.lock().unwrap();
			let p = t.peers.entry(peer.to_string()).or_default();
			if p.window_start.is_none_or(|s| now.saturating_duration_since(s) > FAIL_WINDOW) {
				p.window_start = Some(now);
				p.count = 0;
			}
			p.count += 1;
			let locked = p.count >= MAX_FAILS;
			if locked {
				p.locked_until = Some(now + LOCKOUT);
			}
			t.global += 1;
			let rotate = t.global >= GLOBAL_FAILS
				&& t.last_rotation.is_none_or(|r| now.saturating_duration_since(r) >= GLOBAL_COOLDOWN);
			if rotate {
				t.global = 0;
				t.last_rotation = Some(now);
			}
			(locked, rotate)
		};
		if rotate {
			tracing::warn!("many wrong passwords: rotating the one-time password");
			self.rotate_otp();
		}
		locked
	}

	fn clear(&self, peer: &str) {
		self.throttle.lock().unwrap().peers.remove(peer);
	}

	/// Check one attempt against the live credentials.
	async fn check(&self, attempt: AuthAttempt, session: &mut Session, policy: &Policy) -> Option<AuthVia> {
		let otp = self.otp();
		match attempt.verify(session, &otp, &policy.connect_password).await {
			Credential::Fixed => Some(AuthVia::Password),
			// Proven against `otp`: only valid if nobody consumed it meanwhile.
			Credential::OneTime if self.try_consume_otp(&otp) => Some(AuthVia::OneTime),
			_ => None,
		}
	}

	/// Run the whole gate for one incoming session and put the verdict on the wire. `Ok((via,
	/// view_only))` = accepted (`Ok` was sent); `Err(why)` = not (`Denied` was sent unless the
	/// client left). `paired` / `preauthorized`: the client's key is trusted / was let in moments
	/// ago (see `pairing`, `HostShared::preauthorized`).
	pub(crate) async fn admit(
		&self,
		session: &mut Session,
		peer: &str,
		policy: &Policy,
		paired: bool,
		preauthorized: bool,
	) -> Result<(AuthVia, bool), Refusal> {
		// The first message is always read, whatever the mode (it is the client's cue).
		let first = match tokio::time::timeout(FIRST_MESSAGE, service::recv_auth(session)).await {
			Ok(Some(a)) => a,
			Ok(None) => return Err("no access request"),
			Err(_) => return Err("timed out"),
		};
		let mut view_only = false;
		let via = if policy.unattended {
			AuthVia::Unattended
		} else if preauthorized {
			AuthVia::PreAuth
		} else if paired {
			// Before the lockout: a paired device guesses nothing, so a stranger's wrong guesses
			// from the same address cannot lock it out.
			AuthVia::Paired
		} else {
			match self.challenge(first, session, peer, policy).await {
				Ok((via, watch)) => {
					view_only = watch;
					via
				}
				Err(why) => {
					if why != "client left" {
						let _ = service::reject(session).await;
					}
					return Err(why);
				}
			}
		};
		// 2FA for everything but the operator's own Allow and a device that passed it moments ago.
		if !policy.totp_secret.is_empty() && !matches!(via, AuthVia::Operator | AuthVia::PreAuth) {
			if let Err(why) = self.totp(session, peer, &policy.totp_secret).await {
				if why != "client left" {
					let _ = service::reject(session).await;
				}
				return Err(why);
			}
		}
		self.clear(peer);
		service::accept(session).await.map_err(|_| "client left")?;
		Ok((via, view_only))
	}

	async fn challenge(
		&self,
		first: AuthAttempt,
		session: &mut Session,
		peer: &str,
		policy: &Policy,
	) -> Result<(AuthVia, bool), Refusal> {
		if self.locked_out(peer, Instant::now()) {
			return Err("locked out");
		}
		let tried_password = !first.is_empty();
		if let Some(via) = self.check(first, session, policy).await {
			return Ok((via, false));
		}
		if tried_password && self.fail(peer, Instant::now()) {
			return Err("locked out");
		}
		service::need_password(session).await.map_err(|_| "client left")?;

		// The race: the approver (if any) against further password attempts and the clocks.
		let mut approval = self
			.approver
			.as_ref()
			.map(|a| a(ApprovalRequest { peer: peer.to_string(), tried_password, pairing: None }));
		let total = tokio::time::Instant::now() + RACE_TOTAL;
		let mut idle = tokio::time::Instant::now() + RACE_IDLE;
		loop {
			let deadline = idle.min(total);
			let msg = tokio::select! {
				answer = async {
					match approval.as_mut() {
						Some(f) => f.await,
						None => std::future::pending().await,
					}
				} => return match answer {
					Approval::Allow => Ok((AuthVia::Operator, false)),
					Approval::ViewOnly => Ok((AuthVia::Operator, true)),
					Approval::Deny => Err("denied"),
				},
				_ = tokio::time::sleep_until(deadline) => return Err("timed out"),
				m = service::recv_client_auth(session) => m,
			};
			match msg {
				ClientAuth::Gone => return Err("client left"),
				ClientAuth::Keepalive => {}
				// The client's "still waiting" probe: say it again, never count it.
				ClientAuth::Attempt(a) if a.is_empty() => {
					service::need_password(session).await.map_err(|_| "client left")?;
				}
				ClientAuth::Attempt(a) => {
					idle = tokio::time::Instant::now() + RACE_IDLE;
					if let Some(via) = self.check(a, session, policy).await {
						return Ok((via, false));
					}
					if self.fail(peer, Instant::now()) {
						return Err("locked out");
					}
					service::need_password(session).await.map_err(|_| "client left")?;
				}
			}
		}
	}

	async fn totp(&self, session: &mut Session, peer: &str, secret: &str) -> Result<(), Refusal> {
		if !session.peer_supports_totp().await {
			return Err("client cannot do 2FA");
		}
		service::need_totp(session, false).await.map_err(|_| "client left")?;
		let deadline = tokio::time::Instant::now() + TOTP_TOTAL;
		let mut wrong = 0u32;
		loop {
			let reply = match tokio::time::timeout_at(deadline, service::recv_totp(session)).await {
				Ok(r) => r,
				Err(_) => return Err("timed out"),
			};
			match reply {
				TotpReply::Gone => return Err("client left"),
				TotpReply::Other => {}
				TotpReply::Probe => {
					service::need_totp(session, wrong > 0).await.map_err(|_| "client left")?;
				}
				TotpReply::Code(code) => {
					if pulsar_core::totp::code_valid_now(secret, &code) {
						return Ok(());
					}
					wrong += 1;
					if self.fail(peer, Instant::now()) || wrong >= TOTP_MAX_WRONG {
						return Err("wrong 2FA code");
					}
					service::need_totp(session, true).await.map_err(|_| "client left")?;
				}
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn gate() -> Gate {
		Gate::new(true, None, Box::new(|_| {}))
	}

	#[test]
	fn the_one_time_password_goes_off_and_comes_back_fresh() {
		let g = gate();
		let first = g.otp();
		g.set_otp_enabled(false);
		assert!(g.otp().is_empty());
		assert!(!g.try_consume_otp(&first), "none is accepted while it is off");
		g.set_otp_enabled(true);
		assert_eq!(g.otp().len(), 9);
	}

	#[test]
	fn the_one_time_password_is_single_use_and_ignores_case_and_dashes() {
		let g = gate();
		let otp = g.otp();
		assert_eq!(otp.len(), 9, "xxxx-xxxx");
		assert!(!g.try_consume_otp("wrong-one"));
		assert!(g.try_consume_otp(&otp.replace('-', "").to_uppercase()));
		assert_ne!(g.otp(), otp, "rotated");
		assert!(!g.try_consume_otp(&otp), "the old one is dead");
	}

	#[test]
	fn no_one_time_password_when_it_is_off() {
		let g = Gate::new(false, None, Box::new(|_| {}));
		assert!(g.otp().is_empty());
		assert!(!g.try_consume_otp(""));
		g.rotate_otp();
		assert!(g.otp().is_empty());
	}

	#[test]
	fn five_wrong_attempts_lock_a_peer_out_for_five_minutes() {
		let g = gate();
		let t0 = Instant::now();
		for i in 0..4 {
			assert!(!g.fail("1.2.3.4", t0 + Duration::from_secs(i)));
		}
		assert!(!g.locked_out("1.2.3.4", t0 + Duration::from_secs(5)));
		assert!(g.fail("1.2.3.4", t0 + Duration::from_secs(5)));
		assert!(g.locked_out("1.2.3.4", t0 + Duration::from_secs(6)));
		assert!(!g.locked_out("5.6.7.8", t0 + Duration::from_secs(6)), "per peer");
		assert!(!g.locked_out("1.2.3.4", t0 + Duration::from_secs(5) + LOCKOUT + Duration::from_secs(1)));
		// A served lockout starts over.
		assert!(!g.fail("1.2.3.4", t0 + LOCKOUT + Duration::from_secs(10)));
	}

	#[test]
	fn many_wrong_guesses_rotate_the_one_time_password() {
		let g = gate();
		let otp = g.otp();
		let t0 = Instant::now();
		for i in 0..GLOBAL_FAILS {
			g.fail(&format!("peer{i}"), t0);
		}
		assert_ne!(g.otp(), otp);
	}

	#[test]
	fn success_clears_the_peer_count() {
		let g = gate();
		let t0 = Instant::now();
		for _ in 0..4 {
			g.fail("p", t0);
		}
		g.clear("p");
		assert!(!g.fail("p", t0), "the count started over");
	}
}
