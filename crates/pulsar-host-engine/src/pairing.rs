//! Paired devices: clients whose static key the host trusts, so they connect without a password
//! and without approval. The rules are the desktop host's (`pulsar-desktop/src-tauri/src/pairing.rs`):
//!
//! * a client is identified by its static X25519 public key (`Session::peer_pubkey`), never by
//!   its relay ID;
//! * a session that proved a password (fixed or one-time), or a paired one, pairs at once; one let
//!   in by unattended access, by the approver or by a reconnect grace pairs only after the person
//!   at the host says yes to a pairing prompt (the approver with `ApprovalRequest::pairing`);
//!   a host without an approver says no, and so does a view-only session. A session whose controls
//!   are blocked is asked for too, however it came in: a paired device comes back without a password;
//! * a paired key skips the password and the approver, not the host's 2FA;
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
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TrustStore {
	#[serde(default)]
	devices: Vec<PairedDevice>,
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
		let Ok(json) = serde_json::to_string_pretty(self) else { return };
		// Written next to the file and renamed, so a crash never leaves half a list.
		let tmp = path.with_extension("json.tmp");
		if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, path).is_err() {
			let _ = std::fs::remove_file(&tmp);
		}
	}

	fn is_trusted(&self, key: &[u8; 32]) -> bool {
		let k = key_hex(key);
		self.devices.iter().any(|d| d.key == k)
	}

	fn add(&mut self, key: &[u8; 32], name: &str, id: &str, now: u64) {
		let k = key_hex(key);
		if let Some(d) = self.devices.iter_mut().find(|d| d.key == k) {
			if !name.trim().is_empty() {
				d.name = clip(name);
			}
			d.id = clip(id);
			return;
		}
		if self.devices.len() >= MAX_DEVICES {
			if let Some(i) =
				self.devices.iter().enumerate().min_by_key(|(_, d)| d.last_seen.max(d.paired_at)).map(|(i, _)| i)
			{
				self.devices.remove(i);
			}
		}
		self.devices.push(PairedDevice { key: k, name: clip(name), id: clip(id), paired_at: now, last_seen: 0 });
	}

	fn remove(&mut self, key: &[u8; 32]) -> bool {
		let k = key_hex(key);
		let before = self.devices.len();
		self.devices.retain(|d| d.key != k);
		self.devices.len() != before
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

/// Forget every paired device; returns how many there were. Their next connect needs a password
/// (or the approver) again.
pub fn forget_all(dir: impl AsRef<Path>) -> usize {
	let path = path_in(dir);
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(&path);
	let n = s.devices.len();
	if n > 0 {
		s.devices.clear();
		s.save(&path);
		let _ = std::fs::remove_file(path.with_file_name(KNOWN_FILE));
		tracing::info!(n, "pairing: every paired device forgotten");
	}
	n
}

/// Forget one paired device by its key (hex, as [`PairedDevice::key`]); false when it was not
/// paired.
pub fn forget(dir: impl AsRef<Path>, key_hex: &str) -> bool {
	let path = path_in(dir);
	let k = key_hex.trim().to_ascii_lowercase();
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(&path);
	let before = s.devices.len();
	s.devices.retain(|d| d.key != k);
	let removed = s.devices.len() != before;
	if removed {
		s.save(&path);
		let known = path.with_file_name(KNOWN_FILE);
		let mut s = TrustStore::load(&known);
		s.devices.retain(|d| d.key != k);
		s.save(&known);
		tracing::info!("pairing: one paired device forgotten");
	}
	removed
}

pub(crate) fn is_paired(path: &Path, key: &[u8; 32]) -> bool {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	TrustStore::load(path).is_trusted(key)
}

/// Does this host know the device (paired, or see [`note_known`])? `path`: the paired list.
pub(crate) fn is_known(path: &Path, key: &[u8; 32]) -> bool {
	is_paired(path, key) || is_paired(&path.with_file_name(KNOWN_FILE), key)
}

/// This client proved the connect password or a 2FA code.
pub(crate) fn note_known(path: &Path, key: &[u8; 32]) {
	let path = path.with_file_name(KNOWN_FILE);
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(&path);
	s.add(key, "", "", now_ms());
	if let Some(d) = s.devices.iter_mut().find(|d| d.key == key_hex(key)) {
		d.last_seen = now_ms();
	}
	s.save(&path);
}

/// Stamp a connection the pairing let in.
pub(crate) fn touch(path: &Path, key: &[u8; 32]) {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(path);
	let k = key_hex(key);
	if let Some(d) = s.devices.iter_mut().find(|d| d.key == k) {
		d.last_seen = now_ms();
		s.save(path);
	}
}

fn add(path: &Path, key: &[u8; 32], name: &str, id: &str) {
	{
		let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
		let mut s = TrustStore::load(path);
		s.add(key, name, id, now_ms());
		s.save(path);
	}
	tracing::info!(%id, %name, "pairing: client key trusted");
}

pub(crate) fn remove(path: &Path, key: &[u8; 32]) {
	let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
	let mut s = TrustStore::load(path);
	if s.remove(key) {
		s.save(path);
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

/// The session's `DataHandlers::on_pair`. `path` = `None`: this host keeps no list (an
/// in-memory config). `via` = `None`: a view-only session (it never pairs). `control`: see [`may_pair`].
pub(crate) fn on_pair(
	path: Option<PathBuf>,
	peer: String,
	pubkey: Option<[u8; 32]>,
	via: Option<AuthVia>,
	control: impl Fn() -> bool + Send + 'static,
	out: mpsc::Sender<DataMsg>,
	ask: Ask,
) -> Box<dyn FnMut(DataMsg) + Send> {
	let state = Arc::new(Mutex::new(State::Idle));
	Box::new(move |m: DataMsg| {
		let reply = |paired: bool, reason: &str| {
			let _ = out.try_send(DataMsg::PairResult { paired, reason: reason.into() });
		};
		let (Some(path), Some(key)) = (path.as_deref(), pubkey) else {
			reply(false, "unsupported");
			return;
		};
		match m {
			DataMsg::Unpair => {
				remove(path, &key);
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
				if may_pair(via, control()) || is_paired(path, &key) {
					add(path, &key, &name, &peer);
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
				let (state, out, path, peer) = (state.clone(), out.clone(), path.to_path_buf(), peer.clone());
				tokio::spawn(async move {
					// The client waits about 60 s for the answer; the prompt is not left open longer.
					let yes = matches!(
						tokio::time::timeout(std::time::Duration::from_secs(55), answer).await,
						Ok(Approval::Allow | Approval::ViewOnly)
					);
					if yes {
						add(&path, &key, &name, &peer);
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
		remove(&p, &b);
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
		let mut h = on_pair(Some(p.clone()), "123 456 789".into(), Some(key), Some(AuthVia::OneTime), || true, tx.clone(), nobody());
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
		let mut h = on_pair(Some(p.clone()), "x".into(), Some(key), Some(AuthVia::Operator), || true, tx.clone(), nobody());
		h(DataMsg::PairRequest { name: String::new() });
		assert!(matches!(rx.try_recv(), Ok(DataMsg::PairResult { paired: false, ref reason }) if reason == "denied"));
		assert!(!is_paired(&p, &key));

		// No list, or a client without a static key.
		let mut h = on_pair(None, "x".into(), Some(key), Some(AuthVia::OneTime), || true, tx.clone(), nobody());
		h(DataMsg::PairRequest { name: String::new() });
		assert!(matches!(rx.try_recv(), Ok(DataMsg::PairResult { paired: false, ref reason }) if reason == "unsupported"));

		// Already paired: a session let in by the grace refreshes it without asking.
		add(&p, &key, "Laptop", "x");
		let mut h = on_pair(Some(p.clone()), "x".into(), Some(key), Some(AuthVia::PreAuth), || true, tx.clone(), nobody());
		h(DataMsg::PairRequest { name: "Laptop 2".into() });
		assert!(matches!(rx.try_recv(), Ok(DataMsg::PairResult { paired: true, .. })));
		remove(&p, &key);

		// A view-only session never pairs, even with a password behind it.
		let mut h = on_pair(Some(p.clone()), "x".into(), Some(key), None, || true, tx.clone(), nobody());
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
			let mut h = on_pair(Some(p.clone()), "1 2 3".into(), Some(key), Some(AuthVia::Unattended), || true, tx.clone(), ask);
			h(DataMsg::PairRequest { name: "Couch tablet".into() });
			let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap();
			assert!(matches!(got, Some(DataMsg::PairResult { paired: p, .. }) if p == paired));
			assert_eq!(asked.lock().unwrap().as_deref(), Some("Couch tablet"));
			assert_eq!(is_paired(&p, &key), paired);
		}
		let _ = std::fs::remove_dir_all(&d);
	}
}
