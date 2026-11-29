//! A remote client's keys for this console's own Pulsar menus.
//!
//! The virtual keyboard the host makes for a remote client does not reach the Pulsar app on 13.60 (measured
//! 2026-11-29: the app's keyboard handles for every signed-in user read only "not connected" records while the
//! client typed). So while the Pulsar app is in front and shows its menus, the host hands the client's keys to the
//! brain instead of the virtual keyboard: an Allow / Deny prompt, the home screen and the settings answer the PC's
//! keyboard. Behind a game, or while the app streams, the keys go to the virtual keyboard as before.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static TAKES_KEYS: AtomicBool = AtomicBool::new(false);
static KEYS: Mutex<VecDeque<(u8, bool)>> = Mutex::new(VecDeque::new());

/// Set by the brain every tick: the app is in front and its menus have the input.
pub fn set_takes_keys(on: bool) {
	let was = TAKES_KEYS.swap(on, Ordering::SeqCst);
	// Keys queued for menus that no longer have the input are dropped.
	if was && !on {
		KEYS.lock().unwrap().clear();
	}
}

pub fn takes_keys() -> bool {
	TAKES_KEYS.load(Ordering::SeqCst)
}

/// A key for the menus (HID usage, modifiers 224-231).
pub fn push(usage: u8, down: bool) {
	let mut q = KEYS.lock().unwrap();
	if q.len() < 256 {
		q.push_back((usage, down));
	}
}

/// The keys since the last call, oldest first.
pub fn drain() -> Vec<(u8, bool)> {
	KEYS.lock().unwrap().drain(..).collect()
}
