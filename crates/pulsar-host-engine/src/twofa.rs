//! The 2FA codes that let a session in: each works once (the desktop host's `twofa.rs`).

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What a client's code is worth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeCheck {
	Right,
	/// Right, but it already let a session in.
	Used,
	Wrong,
}

/// The codes that let a session in (secret, code), for as long as they could be sent again: a code is valid in its
/// own 30 s step and the ones next to it, 90 s.
struct UsedCodes(Mutex<Vec<(String, String, Instant)>>);

/// Of the whole process: a host that stops and starts again still knows them.
static USED: UsedCodes = UsedCodes(Mutex::new(Vec::new()));
const USED_FOR: Duration = Duration::from_secs(120);

/// Check a client's code against `secret`. Each code lets one session in.
pub(crate) fn check_code(secret: &str, code: &str) -> CodeCheck {
	let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
	USED.check(secret, code, unix, Instant::now())
}

impl UsedCodes {
	fn check(&self, secret: &str, code: &str, unix: u64, now: Instant) -> CodeCheck {
		if !pulsar_core::totp::code_valid(secret, code, unix) {
			return CodeCheck::Wrong;
		}
		// As `code_valid` reads it, so a space does not make it another code.
		let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
		// Looked up and noted under one lock: of two sessions sending it together one gets in.
		let mut used = self.0.lock().unwrap_or_else(|e| e.into_inner());
		used.retain(|(.., at)| now.saturating_duration_since(*at) < USED_FOR);
		if used.iter().any(|(s, c, _)| s == secret && *c == code) {
			return CodeCheck::Used;
		}
		used.push((secret.to_string(), code, now));
		CodeCheck::Right
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	// The RFC 6238 test secret; 287082 is its code at 59 s, 081804 at 1111111109 s.
	const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

	#[test]
	fn a_code_lets_one_session_in() {
		let used = UsedCodes(Mutex::new(Vec::new()));
		let t = Instant::now();
		assert_eq!(used.check(SECRET, "000000", 59, t), CodeCheck::Wrong);
		assert_eq!(used.check(SECRET, "287082", 30, t), CodeCheck::Right);
		assert_eq!(used.check(SECRET, "287082", 30, t), CodeCheck::Used);
		assert_eq!(used.check(SECRET, "287 082", 59, t), CodeCheck::Used);
		// The last second it is valid in.
		assert_eq!(used.check(SECRET, "287082", 89, t + Duration::from_secs(89)), CodeCheck::Used);
		assert_eq!(used.check(SECRET, "287082", 90, t + Duration::from_secs(90)), CodeCheck::Wrong);
		// Another code is not held back.
		assert_eq!(used.check(SECRET, "081804", 1_111_111_109, t), CodeCheck::Right);
	}

	#[test]
	fn sessions_sending_it_together_get_one_in() {
		let used = UsedCodes(Mutex::new(Vec::new()));
		let t = Instant::now();
		let right = std::thread::scope(|s| {
			let runs: Vec<_> = (0..8).map(|_| s.spawn(|| used.check(SECRET, "287082", 59, t))).collect();
			runs.into_iter().map(|r| r.join().unwrap()).filter(|c| *c == CodeCheck::Right).count()
		});
		assert_eq!(right, 1);
	}
}
