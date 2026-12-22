//! Paired devices: clients whose static key the host trusts, so they connect without a password
//! and without approval. The rules are the desktop host's (`pulsar-desktop/src-tauri/src/pairing.rs`):
//!
//! * a client is identified by its static X25519 public key (`Session::peer_pubkey`), never by
//!   its relay ID. Its post-quantum identity (`Session::peer_pq_key`) is bound to the pairing at the first connection
//!   that shows one (a pairing of before has none yet); from then on only a client with both is the paired device,
//!   any other needs a password or the approver, and pairing it again binds the identity it has then;
//! * a session that proved a password (fixed or one-time), or a paired one, pairs at once; one let
//!   in by unattended access, by the approver or by a reconnect grace pairs only after the person
//!   at the host says yes to a pairing prompt (the approver with `ApprovalRequest::pairing`);
//!   a host without an approver says no, and so does a view-only session. A session whose controls
//!   are blocked is asked for too, however it came in: a paired device comes back without a password;
//! * a paired key skips the password and the approver, not the host's 2FA;
//! * the host's user can block a paired device's control ([`crate::Host::set_blocked`]): kept here, so all its
//!   sessions start without control, however they came in, until the user gives it back or removes the pairing;
//! * the list is `paired_devices.json` next to `config.json`, read fresh for every connection,
//!   so a device forgotten in the app's settings is refused at its next connect.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pulsar_core::service::DataMsg;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::config::{Approval, AuthVia};

/// Asks the person at the host about pairing the device with this name (`None`: the host cannot ask).
pub(crate) type Ask = Box<
	dyn Fn(String) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = Approval> + Send>>> + Send,
>;

/// A device as its session proved it: the static X25519 key and, when it has one, the post-quantum identity (the
/// hash of its ML-DSA-87 key).
pub(crate) type DeviceKey = ([u8; 32], Option<[u8; 32]>);

/// The store's file name, next to `config.json`.
pub const FILE: &str = "paired_devices.json";
/// Keys of clients that once proved the connect password or a 2FA code here (same format). They get
/// NO access from it, only their own guess budget (`throttle`), so strangers' wrong guesses never
/// lock out the owner's devices.
const KNOWN_FILE: &str = "known_clients.json";

/// One trusted client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDevice {
	/// The client's static X25519 public key, lowercase hex (64 characters).
	pub key: String,
	/// The name the client gave when it paired.
	#[serde(default)]
	pub name: String,
	/// Its relay ID ("482 913 056") or address when it paired.
	#[serde(default)]
	pub id: String,
	/// Unix milliseconds.
	#[serde(default)]
	pub paired_at: u64,
	/// Unix milliseconds of the last connection the pairing let in (0 = none yet).
	#[serde(default)]
	pub last_seen: u64,
	/// The hash of its post-quantum identity (`pulsar_core::pq::key_hash`), lowercase hex; empty until it showed one.
	#[serde(default, skip_serializing_if = "String::is_empty")]
	pub pq: String,
	/// The host's user blocked its control: its sessions may only watch, until it is given back.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub blocked: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TrustStore {
	#[serde(default)]
	devices: Vec<PairedDevice>,
	/// Blocked devices that unpaired THEMSELVES. Not trusted; kept so that a client cannot shed the block by
	/// unpairing. A list of its own: a host that does not know it trusts nobody in it.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	left_blocked: Vec<PairedDevice>,
}

/// Longest name kept (the client chooses it) and most devices kept (one more drops the one seen
/// longest ago).
const NAME_MAX: usize = 64;
const MAX_DEVICES: usize = 64;

/// Serialises every read-modify-write of a store file in this process.
static LOCK: Mutex<()> = Mutex::new(());

fn key_hex(key: &[u8; 32]) -> String {
	key.iter().map(|b| format!("{b:02x}")).collect()
}

fn clip(s: &str) -> String {
	s.trim().chars().filter(|c| !c.is_control()).take(NAME_MAX).collect()
}

fn now_ms() -> u64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|d| d.as_millis() as u64)
		.unwrap_or(0)
}

impl TrustStore {
	/// A missing or unreadable file is an empty store: nobody is trusted.
	fn load(path: &Path) -> Self {
		std::fs::read_to_string(path).ok().and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
	}

	fn save(&self, path: &Path) {
		self.save_with(path, crate::store::write);
	}

	/// A removal or a block: it must last, also on a full disk.
	fn save_firmly(&self, path: &Path) {
		self.save_with(path, crate::store::write_in_place);
	}

	fn save_with(&self, path: &Path, write: fn(&Path, &str) -> std::io::Result<()>) {
		let Ok(json) = serde_json::to_string_pretty(self) else { return };
		if let Err(e) = write(path, &json) {
			tracing::warn!(error = %e, "{} could not be saved", path.display());
		}
	}

	fn is_trusted(&self, key: &[u8; 32]) -> bool {
		let k = key_hex(key);
		self.devices.iter().any(|d| d.key == k)
	}

	/// The device itself: the key, with the post-quantum identity bound to it, if there is one.
	fn is_device(&self, (key, pq): &DeviceKey) -> bool {
		let k = key_hex(key);
		self.devices.iter().any(|d| d.key == k && (d.pq.is_empty() || pq.is_some_and(|p| key_hex(&p) == d.pq)))
	}

	/// Trust the device (or refresh it), with the post-quantum identity it has now.
	fn add(&mut self, (key, pq): &DeviceKey, name: &str, id: &str, now: u64) {
		let k = key_hex(key);
		let pq = pq.map(|p| key_hex(&p)).unwrap_or_default();
		if let Some(d) = self.devices.iter_mut().find(|d| d.key == k) {
			if !name.trim().is_empty() {
				d.name = clip(name);
			}
			d.id = clip(id);
			d.pq = pq;
			return;
		}
		// Pairing again does not lift the block.
		let left = self.left_blocked.len();
		self.left_blocked.retain(|d| d.key != k);
		let blocked = self.left_blocked.len() != left;
		if self.devices.len() >= MAX_DEVICES {
			let oldest = |d: &PairedDevice| (d.blocked, d.last_seen.max(d.paired_at));
			if let Some(i) = self.devices.iter().enumerate().min_by_key(|(_, d)| oldest(d)).map(|(i, _)| i) {
				self.devices.remove(i);
			}
		}
		self.devices.push(PairedDevice { key: k, name: clip(name), id: clip(id), paired_at: now, last_seen: 0, pq, blocked });
	}

	/// The host's user removes the device: its block goes too.
	fn remove_hex(&mut self, key_hex: &str) -> bool {
		let k = key_hex.trim().to_ascii_lowercase();
		let before = self.devices.len() + self.left_blocked.len();
		self.devices.retain(|d| d.key != k);
		self.left_blocked.retain(|d| d.key != k);
		self.devices.len() + self.left_blocked.len() != before
	}

	/// The device asked to be forgotten: stop trusting it, but keep a block the host's user set.
	fn leave(&mut self, key: &[u8; 32]) -> bool {
		let k = key_hex(key);
		let Some(i) = self.devices.iter().position(|d| d.key == k) else { return false };
		let d = self.devices.remove(i);
		if d.blocked {
			self.left_blocked.push(d);
		}
		true
	}

	fn is_blocked(&self, key: &[u8; 32]) -> bool {
		let k = key_hex(key);
		self.devices.iter().any(|d| d.key == k && d.blocked) || self.left_blocked.iter().any(|d| d.key == k)
	}

	/// Is there an entry for this key, trusted or only blocked?
	fn is_listed(&self, key: &[u8; 32]) -> bool {
		self.is_trusted(key) || self.is_blocked(key)
	}

	/// Block a listed device's control or give it back; returns whether that changed anything.
	fn set_blocked(&mut self, key: &[u8; 32], on: bool) -> bool {
		if !self.is_listed(key) || self.is_blocked(key) == on {
			return false;
		}
		let k = key_hex(key);
		// Given back and not paired: nothing left to keep.
		self.left_blocked.retain(|d| d.key != k);
		if let Some(d) = self.devices.iter_mut().find(|d| d.key == k) {
			d.blocked = on;
		}
		true
	}
}

/// The store file of a host whose settings live in `dir`.
pub fn path_in(dir: impl AsRef<Path>) -> PathBuf {
	dir.as_ref().join(FILE)
}

/// The devices paired with the host whose settings live in `dir`.
pub fn paired_devices(dir: impl AsRef<Path>) -> Vec<PairedDevice> {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	TrustStore::load(&path_in(dir)).devices
}

/// Blocked devices that removed the pairing themselves: not trusted, only their block is left.
pub fn left_blocked(dir: impl AsRef<Path>) -> Vec<PairedDevice> {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	TrustStore::load(&path_in(dir)).left_blocked
}

/// Forget every paired device, and the blocks with them; returns how many there were. Their next connect needs a password
/// (or the approver) again.
pub fn forget_all(dir: impl AsRef<Path>) -> usize {
	forget_with(&path_in(dir), None, |_| {})
}

/// Forget one paired device by its key (hex, as [`PairedDevice::key`]), its block too; false when it
/// was not listed. While a host runs, use [`crate::Host::forget_paired`]: it also ends the device's sessions.
pub fn forget(dir: impl AsRef<Path>, key_hex: &str) -> bool {
	forget_with(&path_in(dir), Some(key_hex), |_| {}) > 0
}

/// The host's user removes one device (its key) or all (`None`); returns how many were listed. `live` gets their
/// keys and ends their sessions, under the store's lock: a session being let in is refused by [`list_session`]'s
/// caller, and one that asks to pair finds itself without control.
pub(crate) fn forget_with(path: &Path, key_hex: Option<&str>, live: impl FnOnce(&[[u8; 32]])) -> usize {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(path);
	let wanted = key_hex.map(|k| k.trim().to_ascii_lowercase());
	let gone: Vec<String> = s
		.devices
		.iter()
		.chain(&s.left_blocked)
		.map(|d| d.key.clone())
		.filter(|k| wanted.as_ref().is_none_or(|w| w == k))
		.collect();
	if gone.is_empty() {
		return 0;
	}
	for k in &gone {
		s.remove_hex(k);
	}
	s.save_firmly(path);
	let known = path.with_file_name(KNOWN_FILE);
	if wanted.is_none() {
		let _ = std::fs::remove_file(known);
	} else {
		let mut s = TrustStore::load(&known);
		for k in &gone {
			s.remove_hex(k);
		}
		s.save(&known);
	}
	live(&gone.iter().filter_map(|k| parse_key(k)).collect::<Vec<_>>());
	tracing::info!(n = gone.len(), "pairing: paired devices forgotten");
	gone.len()
}

/// Give a blocked device its control back while no host runs (else [`crate::Host::give_back`]).
pub fn give_back(dir: impl AsRef<Path>, key_hex: &str) {
	if let Some(key) = parse_key(key_hex) {
		set_block(&path_in(dir), &key, false, |_| {});
	}
}

pub(crate) fn parse_key(hex: &str) -> Option<[u8; 32]> {
	let hex = hex.trim();
	if hex.len() != 64 {
		return None;
	}
	let mut k = [0u8; 32];
	for (i, b) in k.iter_mut().enumerate() {
		*b = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
	}
	Some(k)
}

/// The host's user blocks a device's control (`on`) or gives it back. A listed device keeps that across
/// reconnects and restarts. `live` changes the live sessions, under the store's lock: all of the device's when it
/// is told `true`, else (nothing to keep) only the one the user chose.
pub(crate) fn set_block(path: &Path, key: &[u8; 32], on: bool, live: impl FnOnce(bool)) {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(path);
	if !s.is_listed(key) || !(on || s.is_blocked(key)) {
		live(false);
		return;
	}
	let changed = s.set_blocked(key, on);
	if changed {
		s.save_firmly(path);
		tracing::info!(on, "pairing: control block of a device changed");
	}
	live(true);
	if changed && TrustStore::load(path).is_blocked(key) != on {
		tracing::warn!("pairing: the control block could not be saved");
	}
}

/// List a new session under the store's lock. `list` gets whether the host's user blocked this device's control:
/// a block set at the same moment is either seen here or finds the session listed.
pub(crate) fn list_session<T>(path: Option<&Path>, key: Option<&[u8; 32]>, list: impl FnOnce(bool) -> T) -> T {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	list(path.zip(key).is_some_and(|(p, k)| TrustStore::load(p).is_blocked(k)))
}

pub(crate) fn is_paired(path: &Path, device: &DeviceKey) -> bool {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	TrustStore::load(path).is_device(device)
}

/// Does this host know the device (paired, or see [`note_known`])? `path`: the paired list.
pub(crate) fn is_known(path: &Path, device: &DeviceKey) -> bool {
	// (The known list holds no post-quantum identities.)
	is_paired(path, device) || is_paired(&path.with_file_name(KNOWN_FILE), device)
}

/// This client proved the connect password or a 2FA code.
pub(crate) fn note_known(path: &Path, key: &[u8; 32]) {
	let path = path.with_file_name(KNOWN_FILE);
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(&path);
	s.add(&(*key, None), "", "", now_ms());
	if let Some(d) = s.devices.iter_mut().find(|d| d.key == key_hex(key)) {
		d.last_seen = now_ms();
	}
	s.save(&path);
}

/// Stamp a connection the pairing let in, and bind the device's post-quantum identity if none is bound yet.
pub(crate) fn touch(path: &Path, (key, pq): &DeviceKey) {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(path);
	let k = key_hex(key);
	if let Some(d) = s.devices.iter_mut().find(|d| d.key == k) {
		d.last_seen = now_ms();
		if let Some(p) = pq.filter(|_| d.pq.is_empty()) {
			d.pq = key_hex(&p);
		}
		s.save(path);
	}
}

/// Trust the key. `blocked`: the host's user blocked this device before it paired, so the block is kept with the
/// pairing from now on.
fn add(path: &Path, device: &DeviceKey, name: &str, id: &str, blocked: impl FnOnce() -> bool) {
	{
		let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
		let mut s = TrustStore::load(path);
		s.add(device, name, id, now_ms());
		if blocked() {
			s.set_blocked(&device.0, true);
		}
		s.save(path);
	}
	tracing::info!(%id, %name, "pairing: client key trusted");
}

/// Trust `device` when its session may pair without asking, or refresh it when it is on the list. Decided and stored
/// under one lock, so a removal happens before it (and is seen) or after it (and takes the key off again).
fn add_unasked(
	path: &Path,
	device: &DeviceKey,
	name: &str,
	id: &str,
	via: AuthVia,
	control: impl Fn() -> bool,
	blocked: impl FnOnce() -> bool,
) -> bool {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(path);
	if !may_pair(via, control()) && !s.is_device(device) {
		return false;
	}
	s.add(device, name, id, now_ms());
	if blocked() {
		s.set_blocked(&device.0, true);
	}
	s.save(path);
	tracing::info!(%id, %name, "pairing: client key trusted");
	true
}

/// The device's own wish (`Unpair`): it must not lift a block (`TrustStore::leave`).
fn leave(path: &Path, key: &[u8; 32]) {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(path);
	if s.leave(key) {
		s.save_firmly(path);
		tracing::info!("pairing: client key no longer trusted");
	}
}

/// May a session that came in by `via` pair without anybody being asked? `control`: it has the
/// controls now.
pub(crate) fn may_pair(via: AuthVia, control: bool) -> bool {
	match via {
		AuthVia::Password | AuthVia::OneTime => control,
		// It is on the list already, or the host's user took it off since: then only they put it back.
		AuthVia::Paired | AuthVia::Unattended | AuthVia::Operator | AuthVia::PreAuth => false,
	}
}

/// One session's pairing state: one decision per session, a repeated request gets the same answer.
#[derive(Clone, Copy)]
enum State {
	Idle,
	Asking,
	Done(bool, &'static str),
}

/// The session's `DataHandlers::on_pair`. `path` = `None`: this host keeps no list. `via` = `None`: a view-only session (it never pairs). `control`: see [`may_pair`];
/// `blocked`: see [`add`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_pair(
	path: Option<PathBuf>,
	peer: String,
	device: Option<DeviceKey>,
	via: Option<AuthVia>,
	control: impl Fn() -> bool + Send + 'static,
	blocked: impl Fn() -> bool + Clone + Send + 'static,
	out: mpsc::Sender<DataMsg>,
	ask: Ask,
) -> Box<dyn FnMut(DataMsg) + Send> {
	let state = Arc::new(Mutex::new(State::Idle));
	Box::new(move |m: DataMsg| {
		let reply = |paired: bool, reason: &str| {
			let _ = out.try_send(DataMsg::PairResult { paired, reason: reason.into() });
		};
		let (Some(path), Some(device)) = (path.as_deref(), device) else {
			reply(false, "unsupported");
			return;
		};
		match m {
			DataMsg::Unpair => {
				leave(path, &device.0);
				*state.lock().unwrap() = State::Done(false, "");
				reply(false, "");
			}
			DataMsg::PairRequest { name } => {
				let mut st = state.lock().unwrap();
				match *st {
					State::Asking => return,
					State::Done(paired, reason) => {
						reply(paired, reason);
						return;
					}
					State::Idle => {}
				}
				let name = if name.trim().is_empty() { peer.clone() } else { name };
				let Some(via) = via else {
					*st = State::Done(false, "denied");
					reply(false, "denied");
					return;
				};
				// A key that is paired already only refreshes its name (it may have come in by the reconnect
				// grace, which by itself would ask the person at the host).
				if add_unasked(path, &device, &name, &peer, via, &control, &blocked) {
					*st = State::Done(true, "");
					reply(true, "");
					return;
				}
				let Some(answer) = ask(name.clone()) else {
					tracing::info!(%peer, ?via, "pairing refused: no password and nobody to ask");
					*st = State::Done(false, "denied");
					reply(false, "denied");
					return;
				};
				*st = State::Asking;
				drop(st);
				let (state, out, path, peer, blocked) = (state.clone(), out.clone(), path.to_path_buf(), peer.clone(), blocked.clone());
				tokio::spawn(async move {
					// The client waits about 60 s for the answer; the prompt is not left open longer.
					let yes = matches!(
						tokio::time::timeout(std::time::Duration::from_secs(55), answer).await,
						Ok(Approval::Allow | Approval::ViewOnly)
					);
					if yes {
						add(&path, &device, &name, &peer, blocked);
					} else {
						tracing::info!(%peer, "pairing refused at the host");
					}
					let reason = if yes { "" } else { "denied" };
					*state.lock().unwrap() = State::Done(yes, reason);
					let _ = out.try_send(DataMsg::PairResult { paired: yes, reason: reason.into() });
				});
			}
			_ => {}
		}
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn add(path: &Path, key: &[u8; 32], name: &str, id: &str) {
		super::add(path, &(*key, None), name, id, || false);
	}

	// Most tests are about the static key alone.
	fn is_paired(path: &Path, key: &[u8; 32]) -> bool {
		super::is_paired(path, &(*key, None))
	}

	fn is_known(path: &Path, key: &[u8; 32]) -> bool {
		super::is_known(path, &(*key, None))
	}

	fn touch(path: &Path, key: &[u8; 32]) {
		super::touch(path, &(*key, None));
	}

	fn dir(name: &str) -> PathBuf {
		let d = std::env::temp_dir().join(format!("pulsar-pairing-{name}-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&d);
		std::fs::create_dir_all(&d).unwrap();
		d
	}

	#[test]
	fn the_store_trusts_adds_and_forgets() {
		let d = dir("store");
		let p = path_in(&d);
		let (a, b) = ([1u8; 32], [2u8; 32]);
		assert!(!is_paired(&p, &a));
		add(&p, &a, "Laptop", "111 222 333");
		add(&p, &a, "Laptop again", "111 222 333");
		add(&p, &b, "  ", "10.0.0.2:1");
		assert!(is_paired(&p, &a) && is_paired(&p, &b));
		let list = paired_devices(&d);
		assert_eq!(list.len(), 2);
		assert_eq!(list[0].name, "Laptop again");
		assert_eq!(list[0].key.len(), 64);
		touch(&p, &a);
		assert!(paired_devices(&d)[0].last_seen > 0);
		leave(&p, &b);
		assert!(!is_paired(&p, &b));
		add(&p, &b, "again", "x");
		assert!(forget(&d, &key_hex(&b).to_uppercase()));
		assert!(!forget(&d, &key_hex(&b)));
		assert!(!is_paired(&p, &b));
		assert_eq!(forget_all(&d), 1);
		assert!(!is_paired(&p, &a));
		assert_eq!(forget_all(&d), 0);
		let _ = std::fs::remove_dir_all(&d);
	}

	#[test]
	fn a_block_is_kept_for_listed_devices_only() {
		let d = dir("block");
		let p = path_in(&d);
		let (a, b) = ([1u8; 32], [2u8; 32]);
		let set = |key: &[u8; 32], on| {
			let mut all = None;
			set_block(&p, key, on, |every| all = Some(every));
			all.expect("the live sessions are always changed")
		};
		let blocked = |key: &[u8; 32]| list_session(Some(&p), Some(key), |b| b);
		assert!(!set(&a, true), "not paired: only the one session");
		assert!(!p.exists(), "and nothing is written");
		add(&p, &a, "Laptop", "x");
		add(&p, &b, "Tablet", "x");
		assert!(!set(&a, false), "not blocked by the user: only the one session");
		assert!(set(&a, true) && blocked(&a) && !blocked(&b));
		assert!(paired_devices(&d)[0].blocked);
		// Connecting and pairing again keep it.
		touch(&p, &a);
		add(&p, &a, "Laptop 2", "y");
		assert!(blocked(&a));
		assert!(set(&a, false) && !blocked(&a) && is_paired(&p, &a));
		// Removing the pairing removes the block.
		set(&a, true);
		assert!(forget(&d, &key_hex(&a)) && !blocked(&a));
		add(&p, &a, "Laptop", "x");
		assert!(!blocked(&a));
		// Blocked before it paired: kept from then on.
		super::add(&p, &(a, None), "Laptop", "x", || true);
		assert!(blocked(&a));
		assert!(!list_session(None, Some(&a), |b| b) && !list_session(Some(&p), None, |b| b));
		let _ = std::fs::remove_dir_all(&d);
	}

	#[test]
	fn a_client_cannot_shed_its_block() {
		let d = dir("leave");
		let p = path_in(&d);
		let (a, b) = ([1u8; 32], [2u8; 32]);
		let blocked = |key: &[u8; 32]| list_session(Some(&p), Some(key), |b| b);
		add(&p, &a, "Laptop", "x");
		add(&p, &b, "Tablet", "x");
		set_block(&p, &a, true, |_| {});
		leave(&p, &a);
		leave(&p, &b);
		assert!(!is_paired(&p, &a) && blocked(&a) && !blocked(&b));
		assert!(paired_devices(&d).is_empty());
		assert_eq!(left_blocked(&d).len(), 1);
		add(&p, &a, "Laptop", "x");
		assert!(is_paired(&p, &a) && blocked(&a) && left_blocked(&d).is_empty());
		// The host's user lifts it, by the key alone too.
		leave(&p, &a);
		give_back(&d, "nonsense");
		give_back(&d, &key_hex(&a));
		assert!(!blocked(&a) && left_blocked(&d).is_empty());
		add(&p, &a, "Laptop", "x");
		set_block(&p, &a, true, |_| {});
		leave(&p, &a);
		assert_eq!(forget_all(&d), 1);
		assert!(!blocked(&a));
		// Many new pairings do not push a blocked device out.
		let mut s = TrustStore::default();
		s.add(&(a, None), "Laptop", "x", 1);
		s.set_blocked(&a, true);
		for i in 0..MAX_DEVICES as u8 + 3 {
			s.add(&([i.wrapping_add(2); 32], None), "d", "x", 100 + i as u64);
		}
		assert!(s.is_blocked(&a) && s.devices.len() == MAX_DEVICES);
		let _ = std::fs::remove_dir_all(&d);
	}

	/// Received files may fill the disk: what the host's user takes away stays taken away.
	#[test]
	fn a_removal_and_a_block_last_on_a_full_disk() {
		let d = dir("full");
		let p = path_in(&d);
		let (a, b) = ([1u8; 32], [2u8; 32]);
		add(&p, &a, "Laptop", "x");
		add(&p, &b, "Tablet", "x");
		// No room for a second file.
		std::fs::create_dir(p.with_extension("json.tmp")).unwrap();
		set_block(&p, &a, true, |_| {});
		assert!(forget(&d, &key_hex(&b)));
		assert!(list_session(Some(&p), Some(&a), |blocked| blocked));
		assert!(is_paired(&p, &a) && !is_paired(&p, &b));
		let _ = std::fs::remove_dir_all(&d);
	}

	/// A file of an older Pulsar loads as it is and is written back the same.
	#[test]
	fn an_old_store_loads_unchanged() {
		let a = [1u8; 32];
		let old = format!(r#"{{"devices":[{{"key":"{}","name":"PC","id":"1","paired_at":5,"last_seen":6}}]}}"#, key_hex(&a));
		let s: TrustStore = serde_json::from_str(&old).unwrap();
		assert!(s.is_trusted(&a) && !s.is_blocked(&a) && s.left_blocked.is_empty());
		assert_eq!(serde_json::to_string(&s).unwrap(), old);
	}

	#[test]
	fn a_post_quantum_identity_is_bound_once_and_must_match() {
		let d = dir("pq");
		let p = path_in(&d);
		let a = [1u8; 32];
		let (old, mine, other) = ((a, None), (a, Some([5u8; 32])), (a, Some([6u8; 32])));
		let paired = |device: &DeviceKey| super::is_paired(&p, device);
		// A pairing of before: the static key is enough, until a connection shows an identity.
		add(&p, &a, "Laptop", "x");
		assert!(paired(&old) && paired(&mine));
		super::touch(&p, &old);
		assert!(paired_devices(&d)[0].pq.is_empty());
		super::touch(&p, &mine);
		assert!(paired(&mine) && !paired(&other) && !paired(&old));
		assert!(!super::is_known(&p, &other), "nor the paired device's own guesses");
		// Another one is not taken by a connection, nor by a request that nobody proved or allowed.
		super::touch(&p, &other);
		for via in [AuthVia::Paired, AuthVia::PreAuth, AuthVia::Unattended, AuthVia::Operator] {
			assert!(!add_unasked(&p, &other, "Laptop", "x", via, || true, || false));
			assert!(add_unasked(&p, &mine, "Laptop", "x", via, || true, || false));
		}
		assert!(paired(&mine) && !paired(&other));
		// Its block and its removal go by the key: another identity does not get around them.
		set_block(&p, &a, true, |_| {});
		// With the password it pairs again, as it is now; still blocked.
		assert!(add_unasked(&p, &other, "Laptop", "x", AuthVia::Password, || true, || false));
		assert!(paired(&other) && !paired(&mine));
		assert!(list_session(Some(&p), Some(&a), |b| b) && paired_devices(&d).len() == 1);
		assert!(forget(&d, &key_hex(&a)) && !paired(&other));
		let _ = std::fs::remove_dir_all(&d);
	}

	#[test]
	fn a_removed_device_does_not_pair_itself_again() {
		let d = dir("removed");
		let p = path_in(&d);
		let (a, b) = ([1u8; 32], [2u8; 32]);
		add(&p, &a, "Laptop", "x");
		add(&p, &b, "Tablet", "x");
		let mut told = Vec::new();
		assert_eq!(forget_with(&p, Some(&key_hex(&a)), |k| told = k.to_vec()), 1);
		assert_eq!(told, [a]);
		// Its session lost control with the removal: asking to pair again is up to the person at the host.
		for via in [AuthVia::Paired, AuthVia::PreAuth, AuthVia::Password, AuthVia::OneTime] {
			assert!(!add_unasked(&p, &(a, None), "Laptop", "x", via, || false, || false));
		}
		assert!(!is_paired(&p, &a) && is_paired(&p, &b));
		assert_eq!(forget_with(&p, Some(&key_hex(&a)), |_| panic!("nothing to end")), 0);
		let _ = std::fs::remove_dir_all(&d);
	}

	#[test]
	fn only_a_password_session_pairs() {
		assert!(may_pair(AuthVia::OneTime, true));
		assert!(may_pair(AuthVia::Password, true));
		assert!(!may_pair(AuthVia::Paired, true), "taken off the list meanwhile");
		assert!(!may_pair(AuthVia::Unattended, true));
		assert!(!may_pair(AuthVia::Operator, true));
		// Its controls are blocked: the person at the host is asked.
		assert!(!may_pair(AuthVia::OneTime, false));
		assert!(!may_pair(AuthVia::Password, false));
	}

	#[test]
	fn a_known_client_is_not_a_paired_one() {
		let d = dir("known");
		let p = path_in(&d);
		let (a, b) = ([1u8; 32], [2u8; 32]);
		note_known(&p, &a);
		assert!(is_known(&p, &a) && !is_paired(&p, &a));
		assert!(!is_known(&p, &b));
		add(&p, &b, "Laptop", "x");
		assert!(is_known(&p, &b));
		note_known(&p, &b);
		assert!(forget(&d, &key_hex(&b)));
		assert!(!is_known(&p, &b) && is_known(&p, &a));
		add(&p, &b, "Laptop", "x");
		forget_all(&d);
		assert!(!is_known(&p, &a));
		let _ = std::fs::remove_dir_all(&d);
	}

	#[test]
	fn the_handler_answers_once_per_session() {
		let d = dir("handler");
		let p = path_in(&d);
		let key = [7u8; 32];
		let (tx, mut rx) = mpsc::channel(8);
		let nobody = || -> Ask { Box::new(|_| None) };
		let mut h = on_pair(Some(p.clone()), "123 456 789".into(), Some((key, None)), Some(AuthVia::OneTime), || true, || false, tx.clone(), nobody());
		h(DataMsg::PairRequest { name: "Laptop".into() });
		h(DataMsg::PairRequest { name: "Laptop".into() });
		for _ in 0..2 {
			assert!(matches!(rx.try_recv(), Ok(DataMsg::PairResult { paired: true, .. })));
		}
		assert!(is_paired(&p, &key));
		h(DataMsg::Unpair);
		assert!(matches!(rx.try_recv(), Ok(DataMsg::PairResult { paired: false, .. })));
		assert!(!is_paired(&p, &key));

		// Let in by the approver, and nobody to ask now: no pairing.
		let mut h = on_pair(Some(p.clone()), "x".into(), Some((key, None)), Some(AuthVia::Operator), || true, || false, tx.clone(), nobody());
		h(DataMsg::PairRequest { name: String::new() });
		assert!(matches!(rx.try_recv(), Ok(DataMsg::PairResult { paired: false, ref reason }) if reason == "denied"));
		assert!(!is_paired(&p, &key));

		// No list, or a client without a static key.
		let mut h = on_pair(None, "x".into(), Some((key, None)), Some(AuthVia::OneTime), || true, || false, tx.clone(), nobody());
		h(DataMsg::PairRequest { name: String::new() });
		assert!(matches!(rx.try_recv(), Ok(DataMsg::PairResult { paired: false, ref reason }) if reason == "unsupported"));

		// Already paired: a session let in by the grace refreshes it without asking.
		add(&p, &key, "Laptop", "x");
		let mut h = on_pair(Some(p.clone()), "x".into(), Some((key, None)), Some(AuthVia::PreAuth), || true, || false, tx.clone(), nobody());
		h(DataMsg::PairRequest { name: "Laptop 2".into() });
		assert!(matches!(rx.try_recv(), Ok(DataMsg::PairResult { paired: true, .. })));
		leave(&p, &key);

		// A view-only session never pairs, even with a password behind it.
		let mut h = on_pair(Some(p.clone()), "x".into(), Some((key, None)), None, || true, || false, tx.clone(), nobody());
		h(DataMsg::PairRequest { name: String::new() });
		assert!(matches!(rx.try_recv(), Ok(DataMsg::PairResult { paired: false, .. })));
		assert!(!is_paired(&p, &key));
		let _ = std::fs::remove_dir_all(&d);
	}

	#[tokio::test]
	async fn the_person_at_the_host_decides_for_a_session_without_a_password() {
		let d = dir("ask");
		let p = path_in(&d);
		let key = [9u8; 32];
		let (tx, mut rx) = mpsc::channel(8);
		for (answer, paired) in [(Approval::Deny, false), (Approval::Allow, true)] {
			let asked = Arc::new(Mutex::new(None));
			let ask: Ask = {
				let asked = asked.clone();
				Box::new(move |name: String| {
					*asked.lock().unwrap() = Some(name);
					Some(Box::pin(async move { answer }))
				})
			};
			let mut h = on_pair(Some(p.clone()), "1 2 3".into(), Some((key, None)), Some(AuthVia::Unattended), || true, || false, tx.clone(), ask);
			h(DataMsg::PairRequest { name: "Couch tablet".into() });
			let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap();
			assert!(matches!(got, Some(DataMsg::PairResult { paired: p, .. }) if p == paired));
			assert_eq!(asked.lock().unwrap().as_deref(), Some("Couch tablet"));
			assert_eq!(is_paired(&p, &key), paired);
		}
		let _ = std::fs::remove_dir_all(&d);
	}
}
