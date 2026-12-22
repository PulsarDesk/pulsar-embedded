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
//! * wrong guesses are limited per source and in all (see `throttle`): 5 lock a source out for
//!   5 minutes, 20 wrong passwords rotate the one-time password, and the connect password and the
//!   2FA code each have a budget that all strangers share;
//! * with a TOTP secret set, a client that came in by password or unattended access must also
//!   send the current code. A code lets one session in (`twofa`), and after many wrong ones the
//!   host's user is told ([`HostEvent::WrongCodes`]).
//!
//! * a paired device (its key in `paired_devices.json`, see `pairing`) skips the password, the
//!   approver and the lockout, not the 2FA.
//!
//! Not here (the apps have them, a console host does not need them yet): same-device
//! pre-authorisation, reverse connects, view-only approval.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use pulsar_core::service::{self, AuthAttempt, ClientAuth, Credential, TotpReply};
use pulsar_core::Session;

use crate::config::{Approval, ApprovalRequest, Approver, AuthVia, EventSink, HostEvent};
use crate::throttle::{Secret, Source, Throttle};
use crate::twofa::{check_code, CodeCheck};

/// How long the host waits for a client's first message before it drops the session.
const FIRST_MESSAGE: Duration = Duration::from_secs(60);
/// The approval / password race ends this long after the last password attempt…
const RACE_IDLE: Duration = Duration::from_secs(60);
/// …and at the latest after this long.
const RACE_TOTAL: Duration = Duration::from_secs(120);
/// The 2FA step: total time and wrong codes allowed.
const TOTP_TOTAL: Duration = Duration::from_secs(90);
const TOTP_MAX_WRONG: u32 = 5;

/// Why a client was not let in (the `SessionRejected` event's reason).
pub(crate) type Refusal = &'static str;

/// The gate's shared state: credentials and the brute-force throttle.
pub(crate) struct Gate {
	otp: Mutex<String>,
	throttle: Throttle,
	approver: Option<Approver>,
	/// Told the new one-time password after each rotation, and about many wrong 2FA codes.
	events: EventSink,
}

/// The settings a connection is judged by (read fresh for every connection).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Policy {
	pub unattended: bool,
	pub connect_password: String,
	pub totp_secret: String,
}

impl Policy {
	/// 2FA is asked for everything but the operator's own Allow and a device that passed it moments ago.
	pub(crate) fn needs_totp(&self, via: AuthVia) -> bool {
		!self.totp_secret.is_empty() && !matches!(via, AuthVia::Operator | AuthVia::PreAuth)
	}
}

/// The result of one password attempt.
enum Check {
	Right(AuthVia),
	Wrong,
	/// The source is locked out: nothing was checked.
	Locked,
}

impl Gate {
	pub(crate) fn new(one_time_password: bool, approver: Option<Approver>, events: EventSink) -> Self {
		let otp = if one_time_password { service::gen_password() } else { String::new() };
		Self { otp: Mutex::new(otp), throttle: Throttle::default(), approver, events }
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
		(self.events)(HostEvent::OneTimePassword(new));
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
		(self.events)(HostEvent::OneTimePassword(new));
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
		(self.events)(HostEvent::OneTimePassword(new));
		true
	}

	/// Check one attempt against the live credentials, within the `throttle` limits. The empty probe
	/// ("I have no password yet") is `Wrong` and costs nothing.
	///
	/// With the connect password's overall budget used up only the one-time password is checked, so a
	/// guest holding a code still gets in; the client sees a wrong password.
	async fn check(&self, attempt: AuthAttempt, session: &mut Session, policy: &Policy, src: &Source) -> Check {
		if attempt.is_empty() {
			return Check::Wrong;
		}
		if !self.throttle.begin(src, Instant::now()) {
			return Check::Locked;
		}
		let fixed = policy.connect_password.as_str();
		let paid = !fixed.is_empty() && self.throttle.take(Secret::Password, src, Instant::now());
		let otp = self.otp();
		let via = match attempt.verify(session, &otp, if paid { fixed } else { "" }).await {
			Credential::Fixed => Some(AuthVia::Password),
			// Proven against `otp`: only valid if nobody consumed it meanwhile.
			Credential::OneTime if self.try_consume_otp(&otp) => Some(AuthVia::OneTime),
			_ => None,
		};
		if let Some(via) = via {
			self.throttle.refund(src);
			if paid {
				self.throttle.give_back(Secret::Password, src);
			}
			return Check::Right(via);
		}
		if self.throttle.wrong_password(Instant::now()) {
			tracing::warn!("many wrong passwords: rotating the one-time password");
			self.rotate_otp();
		}
		Check::Wrong
	}

	/// The client's opening access request. A client has finished the post-quantum upgrade before it sends this, so
	/// only from here on `Session::peer_pq_key` says who it is.
	pub(crate) async fn first_message(session: &mut Session) -> Result<AuthAttempt, Refusal> {
		match tokio::time::timeout(FIRST_MESSAGE, service::recv_auth(session)).await {
			Ok(Some(a)) => Ok(a),
			Ok(None) => Err("no access request"),
			Err(_) => Err("timed out"),
		}
	}

	/// Run the whole gate for one incoming session and put the verdict on the wire. `Ok((via,
	/// view_only))` = accepted (`Ok` was sent); `Err(why)` = not (`Denied` was sent unless the
	/// client left). `first`: its first message, always read, whatever the mode (it is the client's
	/// cue). `paired` / `preauthorized`: the client's key is trusted / was let in moments ago (see
	/// `pairing`, `HostShared::judge`). `src`: whom its wrong guesses count against.
	#[allow(clippy::too_many_arguments)]
	pub(crate) async fn admit(
		&self,
		first: AuthAttempt,
		session: &mut Session,
		peer: &str,
		src: &Source,
		policy: &Policy,
		paired: bool,
		preauthorized: bool,
	) -> Result<(AuthVia, bool), Refusal> {
		let mut view_only = false;
		// With unattended access too when a code is asked for: the one the device sent moments ago is used up.
		let via = if preauthorized && (!policy.unattended || policy.needs_totp(AuthVia::Unattended)) {
			AuthVia::PreAuth
		} else if policy.unattended {
			AuthVia::Unattended
		} else if paired {
			// Before the lockout: a paired device guesses nothing, so a stranger's wrong guesses
			// from the same address cannot lock it out.
			AuthVia::Paired
		} else {
			match self.challenge(first, session, peer, src, policy).await {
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
		if policy.needs_totp(via) {
			if let Err(why) = self.totp(session, src, &policy.totp_secret).await {
				if why != "client left" {
					let _ = service::reject(session).await;
				}
				return Err(why);
			}
		}
		self.throttle.clear(src);
		service::accept(session).await.map_err(|_| "client left")?;
		Ok((via, view_only))
	}

	async fn challenge(
		&self,
		first: AuthAttempt,
		session: &mut Session,
		peer: &str,
		src: &Source,
		policy: &Policy,
	) -> Result<(AuthVia, bool), Refusal> {
		if self.throttle.locked_out(src, Instant::now()) {
			return Err("locked out");
		}
		let tried_password = !first.is_empty();
		match self.check(first, session, policy, src).await {
			Check::Right(via) => return Ok((via, false)),
			Check::Locked => return Err("locked out"),
			Check::Wrong if tried_password && self.throttle.locked_out(src, Instant::now()) => return Err("locked out"),
			Check::Wrong => {}
		}
		service::need_password(session).await.map_err(|_| "client left")?;

		// The race: the approver (if any) against further password attempts and the clocks.
		let mut approval = self
			.approver
			.as_ref()
			.map(|a| a(ApprovalRequest { peer: peer.to_string(), source: src.clone(), tried_password, pairing: None }));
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
					match self.check(a, session, policy, src).await {
						Check::Right(via) => return Ok((via, false)),
						Check::Wrong if !self.throttle.locked_out(src, Instant::now()) => {}
						_ => return Err("locked out"),
					}
					service::need_password(session).await.map_err(|_| "client left")?;
				}
			}
		}
	}

	async fn totp(&self, session: &mut Session, src: &Source, secret: &str) -> Result<(), Refusal> {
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
					// Paid before looking at the code: the refusal is the same for a right one.
					if !self.throttle.begin(src, Instant::now()) {
						return Err("locked out");
					}
					if !self.throttle.take(Secret::Totp, src, Instant::now()) {
						// Not checked, so not this source's fault: others used up the budget.
						self.throttle.refund(src);
						return Err("too many wrong 2FA codes");
					}
					let check = check_code(secret, &code);
					if check != CodeCheck::Wrong {
						self.throttle.refund(src);
						self.throttle.give_back(Secret::Totp, src);
					} else if let Some(wrong) = self.throttle.totp_alert(src, Instant::now()) {
						(self.events)(HostEvent::WrongCodes { wrong });
					}
					if check == CodeCheck::Right {
						return Ok(());
					}
					// A used code is no guess, but the client hears the same: it asks for another one.
					wrong += 1;
					if wrong >= TOTP_MAX_WRONG {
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
		Gate::new(true, None, std::sync::Arc::new(|_| {}))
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
		let g = Gate::new(false, None, std::sync::Arc::new(|_| {}));
		assert!(g.otp().is_empty());
		assert!(!g.try_consume_otp(""));
		g.rotate_otp();
		assert!(g.otp().is_empty());
	}

	const SECRET: &str = "JBSWY3DPEHPK3PXP";

	/// A code that is right now and for the next 30 s (tried out on four threads; core only checks codes).
	fn right_code(secret: &str) -> String {
		use pulsar_core::totp::code_valid;
		let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
		std::thread::scope(|s| {
			let parts: Vec<_> = (0..4)
				.map(|t| s.spawn(move || (t..1_000_000).step_by(4).map(|n| format!("{n:06}")).find(|c| code_valid(secret, c, now) && code_valid(secret, c, now + 30))))
				.collect();
			parts.into_iter().find_map(|p| p.join().unwrap()).expect("a valid code")
		})
	}

	/// One session through the gate over loopback. The client answers a 2FA prompt with `code` and
	/// gives up when anything was wrong.
	async fn connect(g: &Gate, src: &Source, policy: &Policy, password: &str, code: &str) -> Result<AuthVia, Refusal> {
		connect_as(g, src, policy, password, code, false).await
	}

	async fn connect_as(
		g: &Gate,
		src: &Source,
		policy: &Policy,
		password: &str,
		code: &str,
		preauthorized: bool,
	) -> Result<AuthVia, Refusal> {
		use pulsar_core::{NetworkMode, Node};
		use service::HostAuth;
		let any = "127.0.0.1:0".parse().unwrap();
		// The relay address is never contacted: neither end registers.
		let host = Node::bind(any, any, NetworkMode::P2pOnly).await.unwrap();
		let node = Node::bind(any, any, NetworkMode::P2pOnly).await.unwrap();
		let mut c = node.connect_direct(host.local_addr().unwrap(), None).await.unwrap();
		let mut h = host.next_incoming().await.unwrap();
		service::send_auth(&mut c, password).await.unwrap();
		let client = async {
			loop {
				match service::recv_host_auth(&mut c).await {
					HostAuth::NeedTotp(false) => service::send_totp(&mut c, code).await.unwrap(),
					HostAuth::Other => {}
					HostAuth::NeedPassword | HostAuth::NeedTotp(true) => return false,
					HostAuth::Ok | HostAuth::Denied | HostAuth::Gone => return true,
				}
			}
		};
		let gate = async {
			let first = Gate::first_message(&mut h).await?;
			g.admit(first, &mut h, "peer", src, policy, false, preauthorized).await
		};
		tokio::pin!(gate);
		let verdict = tokio::select! {
			v = &mut gate => v,
			answered = client => if answered { gate.await } else { Err("gave up") },
		};
		verdict.map(|(via, _)| via)
	}

	#[tokio::test]
	async fn passwords_are_not_checked_over_the_limits() {
		let g = gate();
		let policy = Policy { connect_password: "sezam".into(), ..Policy::default() };
		let owner = Source::Known([7; 32]);
		assert_eq!(connect(&g, &Source::Id(1), &policy, "sezam", "").await, Ok(AuthVia::Password));
		for _ in 0..4 {
			assert_eq!(connect(&g, &Source::Id(1), &policy, "yanlis", "").await, Err("gave up"));
		}
		// The fifth wrong one, and then the right one.
		assert_eq!(connect(&g, &Source::Id(1), &policy, "yanlis", "").await, Err("locked out"));
		assert_eq!(connect(&g, &Source::Id(1), &policy, "sezam", "").await, Err("locked out"));

		// Strangers with an ID each use up what is left of their budget (20 - 5).
		for id in 2..17 {
			assert_eq!(connect(&g, &Source::Id(id), &policy, "yanlis", "").await, Err("gave up"));
		}
		assert_eq!(connect(&g, &Source::Id(99), &policy, "sezam", "").await, Err("gave up"), "not checked");
		// The one-time password still works for them, the connect password for a known device.
		assert_eq!(connect(&g, &Source::Id(99), &policy, &g.otp(), "").await, Ok(AuthVia::OneTime));
		assert_eq!(connect(&g, &owner, &policy, "sezam", "").await, Ok(AuthVia::Password));
	}

	#[tokio::test]
	async fn two_factor_codes_are_limited_with_unattended_access() {
		let told = std::sync::Arc::new(Mutex::new(Vec::new()));
		let g = Gate::new(true, None, {
			let told = told.clone();
			std::sync::Arc::new(move |e| told.lock().unwrap().push(e))
		});
		let policy = Policy { unattended: true, totp_secret: SECRET.into(), ..Policy::default() };
		// A fresh ID for every guess. "x" is never a valid code.
		for id in 1..=10 {
			assert!(told.lock().unwrap().is_empty());
			assert_eq!(connect(&g, &Source::Id(id), &policy, "", "x").await, Err("gave up"));
		}
		assert_eq!(*told.lock().unwrap(), [HostEvent::WrongCodes { wrong: 10 }]);
		let code = right_code(SECRET);
		assert_eq!(connect(&g, &Source::Id(99), &policy, "", &code).await, Err("too many wrong 2FA codes"));
		assert_eq!(connect(&g, &Source::Known([7; 32]), &policy, "", &code).await, Ok(AuthVia::Unattended));

		// A locked-out source gets no guess per session either.
		let g = gate();
		for _ in 0..5 {
			assert_eq!(connect(&g, &Source::Id(1), &policy, "", "x").await, Err("gave up"));
		}
		assert_eq!(connect(&g, &Source::Id(1), &policy, "", &code).await, Err("locked out"));
	}

	#[tokio::test]
	async fn a_two_factor_code_works_once() {
		// A secret of its own: the codes used are kept for the whole process.
		let secret = "KRUGS4ZANFZSAYJA";
		let g = gate();
		let unattended = Policy { unattended: true, totp_secret: secret.into(), ..Policy::default() };
		let attended = Policy { connect_password: "sezam".into(), totp_secret: secret.into(), ..Policy::default() };
		let (a, b) = (Source::Id(1), Source::Id(2));
		let code = right_code(secret);
		assert_eq!(connect(&g, &a, &unattended, "", &code).await, Ok(AuthVia::Unattended));
		// Seen or overheard: worth nothing, for the same device or another, and no guess either.
		for _ in 0..6 {
			assert_eq!(connect(&g, &b, &unattended, "", &code).await, Err("gave up"));
		}
		assert_eq!(connect(&gate(), &a, &attended, "sezam", &code).await, Err("gave up"));
		// The device let in moments ago needs none; without 2FA unattended access stays what it was.
		assert_eq!(connect_as(&g, &a, &unattended, "", "", true).await, Ok(AuthVia::PreAuth));
		let open = Policy { unattended: true, ..Policy::default() };
		assert_eq!(connect_as(&g, &a, &open, "", "", true).await, Ok(AuthVia::Unattended));
	}
}
