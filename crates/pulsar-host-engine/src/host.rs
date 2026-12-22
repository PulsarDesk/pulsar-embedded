//! The host: owns the `Node`, registers it, announces it on the LAN, accepts sessions.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pulsar_core::proto::DEFAULT_RELAY_PORT;
use pulsar_core::{ConnError, Discovery, Identity, Node, RelayCreds};
use tokio::sync::Notify;

use crate::auth::{Gate, Policy};
use crate::backend::{AudioSource, Backends, InputSink, VideoSource};
use crate::config::{Approver, AuthVia, EventSink, HostConfig, HostEvent, HostOptions};
use crate::pairing::DeviceKey;
use crate::stream::{DropFilter, StreamCounters};

/// Why the host could not start.
#[derive(Debug)]
pub enum HostError {
	/// The relay address in the config is empty or does not resolve.
	BadRelay(String),
	/// The node's UDP socket could not be bound (the port is taken?).
	Bind(std::io::Error),
	/// The video source reports no codec.
	NoCodec,
}

impl std::fmt::Display for HostError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			HostError::BadRelay(r) => write!(f, "relay address \"{r}\" is not usable"),
			HostError::Bind(e) => write!(f, "could not bind the node socket: {e}"),
			HostError::NoCodec => write!(f, "the video source offers no codec"),
		}
	}
}

impl std::error::Error for HostError {}

/// Optional parts of a host.
#[derive(Default)]
pub struct HostExtras {
	/// Asks the person at the host about a client without a valid password (`None` = nobody
	/// to ask: only a password, or unattended access, lets a client in).
	pub approver: Option<Approver>,
	/// Test hook: drop outgoing media datagrams (see [`DropFilter`]).
	pub drop_filter: Option<DropFilter>,
	/// Folders a client's file manager may browse and download from (`None` = no file manager).
	pub files: Option<crate::files::FsRoots>,
	/// Copying files and folders to and from the clients (`None` = no transfers).
	pub copies: Option<crate::copies::Copies>,
	/// The games a client may list and start (`None` = none).
	pub games: Option<Arc<dyn GameLibrary>>,
	/// This host's picture for the clients' lists (a small PNG or JPEG, at most 14 KB).
	pub avatar: Option<Vec<u8>>,
	/// How a client wakes this host from rest mode (a PS5's Remote Play registration): asked at the start of each
	/// trusted session (paired, or let in with the password or the one-time password, never a view-only one) and,
	/// when it answers, sent to that client as `DataMsg::WakeInfo`. `None` = this host cannot be woken that way.
	pub wake_info: Option<WakeInfoFn>,
}

/// Answers the wake details of a host: its MAC address (as the console reports it) and the DDP `user-credential`
/// ([`pulsar_core::wake`]), or `None` while there are none (not registered yet).
pub type WakeInfoFn = Arc<dyn Fn() -> Option<(String, u64)> + Send + Sync>;

/// The stream the owner runs, for sessions that watch it.
#[derive(Clone)]
pub(crate) struct LiveStream {
	pub video: Arc<crate::stream::VideoShared>,
	pub codec: pulsar_rtp::Codec,
	pub kbps: u32,
	pub label: String,
	pub info: crate::config::StreamInfo,
}

/// A session watching the owner's stream: where its copies of the packets go.
pub(crate) struct Watcher {
	pub video: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
	pub audio: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
	/// Woken when the owner leaves: this session asks for its stream again and becomes the owner.
	pub promote: Arc<tokio::sync::Notify>,
}

/// The host's games for a client's game list (`ListGames`) and its `Launch`.
pub trait GameLibrary: Send + Sync {
	fn list(&self) -> Vec<pulsar_core::GameInfo>;
	/// One game's large art for the client's launcher (the `GameArt` reply): a `data:` URL that fits in one
	/// datagram, or empty when there is none.
	fn art(&self, _id: &str) -> String {
		String::new()
	}
	/// Start the game with this id (a running one is closed first, as the platform needs).
	fn launch(&self, id: &str);
}

/// The result of asking for the stream.
pub(crate) enum Claim {
	/// Nobody had it (or this session already did).
	Free,
	/// Another client has it and keeps it.
	Busy,
	/// It was taken from this session: tell it to go.
	TookOver(Arc<Notify>),
}

struct Owner {
	session: u64,
	pubkey: Option<[u8; 32]>,
	kick: Arc<Notify>,
}

/// An accepted session as [`Host`]'s calls reach it.
pub(crate) struct Link {
	pub out: tokio::sync::mpsc::Sender<pulsar_core::service::DataMsg>,
	/// The device's static key.
	pub key: Option<[u8; 32]>,
	/// Its controls are blocked: its input is dropped, and so are its files, clipboard and launches.
	pub blocked: Arc<std::sync::atomic::AtomicBool>,
	/// The wake details it may have (`session::sends_wake_info`): held back while it is blocked, sent when it is
	/// given the controls.
	pub wake: Option<pulsar_core::service::DataMsg>,
}

/// State shared by every session of a host.
pub(crate) struct HostShared {
	/// Sent to each client with its first stream: who this host is.
	pub avatar: Option<Vec<u8>>,
	pub name: String,
	pub options: HostOptions,
	pub video: Arc<dyn VideoSource>,
	pub audio: Option<Arc<dyn AudioSource>>,
	pub input: Mutex<Box<dyn InputSink>>,
	pub input_features: Vec<String>,
	pub events: EventSink,
	pub gate: Gate,
	pub transmit_audio: bool,
	owner: Mutex<Option<Owner>>,
	/// Held by the session whose capture is open: there is one encoder.
	pub encoder: Arc<tokio::sync::Mutex<()>>,
	/// Every accepted session's kick handle.
	pub sessions: Mutex<HashMap<u64, Arc<Notify>>>,
	pub files: Option<crate::files::FsRoots>,
	pub copies: Option<Arc<crate::copies::Desk>>,
	pub games: Option<Arc<dyn GameLibrary>>,
	/// See [`HostExtras::wake_info`].
	pub wake_info: Option<WakeInfoFn>,
	/// [`BusyPolicy::Share`]: the stream that runs (its encoder side and what clients are told about it) and the
	/// sessions watching it (their video and audio forwarders' intakes).
	pub live: Mutex<Option<LiveStream>>,
	pub watchers: Mutex<HashMap<u64, Watcher>>,
	/// Every accepted session's side channel and its "control blocked" switch (see [`Host::say`],
	/// [`Host::set_blocked`]).
	pub links: Mutex<HashMap<u64, Link>>,
	pub drop_filter: Option<DropFilter>,
	pub counters: Arc<StreamCounters>,
	/// `paired_devices.json` in [`HostConfig::pairing_dir`]; `None`: no pairing.
	pub pairing: Option<std::path::PathBuf>,
	access: Mutex<Access>,
	/// Devices whose controls the host's user took and that are not on the paired list (it keeps its own). See
	/// [`HostShared::keeps_blocked`].
	blocked_keys: Mutex<std::collections::HashSet<[u8; 32]>>,
	/// Devices the host's user removed from the paired list, and when. See [`HostShared::revoked_since`].
	revoked: Mutex<HashMap<[u8; 32], std::time::Instant>>,
	/// Player numbers in use: the session that has each (see `session::player_for`).
	pub players: Mutex<[Option<u64>; crate::backend::MAX_PLAYERS]>,
	/// `Config::start_view_only`: a new session starts with its controls blocked until the host's user gives them
	/// ([`Host::set_blocked`]). See [`Host::set_start_view_only`].
	pub start_view_only: std::sync::atomic::AtomicBool,
}

/// How long a let-in device may connect again without the password (a reconnect after a drop, a
/// second window): as the desktop host.
const PREAUTH_RECENT: std::time::Duration = std::time::Duration::from_secs(90);

/// The access settings and who rides on having been let in under them: one lock, so that a change of the settings
/// and a session coming in never miss each other.
#[derive(Default)]
struct Access {
	policy: Policy,
	/// Devices let in. See [`Access::judge`].
	graces: HashMap<DeviceKey, Grace>,
	/// Counts the changes of `policy`.
	changes: u64,
}

struct Grace {
	/// The device's live sessions. By id: one whose grace was dropped must not touch that of a later one.
	live: std::collections::HashSet<u64>,
	/// Its last [`ENDED_KEPT`] sessions that ended. The host's user may still see one as connected.
	ended: std::collections::VecDeque<u64>,
	/// When the last one was let in or ended.
	at: std::time::Instant,
}

const ENDED_KEPT: usize = 16;

impl Grace {
	fn holds(&self) -> bool {
		!self.live.is_empty() || self.at.elapsed() < PREAUTH_RECENT
	}
}

impl Access {
	/// The settings a session of the device `key` is judged by (with its post-quantum identity: the static key alone
	/// does not ride on what another client was let in for). It is preauthorized with a live session here, or when
	/// it was let in within [`PREAUTH_RECENT`]. A view-only session never counts (it proved nothing).
	fn judge(&self, key: Option<&DeviceKey>) -> Judged {
		Judged {
			policy: self.policy.clone(),
			preauthorized: key.and_then(|k| self.graces.get(k)).is_some_and(Grace::holds),
			changes: self.changes,
		}
	}

	/// Session `sid` was let in by `via`: from now on it gives its device `key` a grace. False when the settings
	/// changed while it was being let in and what let it in no longer counts, or its grace ended meanwhile.
	fn enter(&mut self, sid: u64, key: Option<DeviceKey>, via: AuthVia, judged: &Judged) -> bool {
		if via == AuthVia::PreAuth && !key.is_some_and(|k| self.graces.contains_key(&k)) {
			return false;
		}
		if self.changes != judged.changes {
			let (now, then) = (&self.policy, &judged.policy);
			let counts = match via {
				AuthVia::PreAuth => false,
				AuthVia::Unattended => now.unattended,
				AuthVia::Password => now.connect_password == then.connect_password,
				AuthVia::OneTime | AuthVia::Operator | AuthVia::Paired => true,
			};
			if !counts || (now.needs_totp(via) && now.totp_secret != then.totp_secret) {
				return false;
			}
		}
		if let Some(key) = key {
			self.graces.retain(|_, g| g.holds());
			let g = self.graces.entry(key).or_insert_with(|| Grace { live: Default::default(), ended: Default::default(), at: std::time::Instant::now() });
			g.live.insert(sid);
			g.at = std::time::Instant::now();
		}
		true
	}

	/// Session `sid` ends. The device may come back within [`PREAUTH_RECENT`], unless its grace was dropped.
	fn leave(&mut self, sid: u64, key: &DeviceKey) {
		if let Some(g) = self.graces.get_mut(key) {
			if g.live.remove(&sid) {
				g.at = std::time::Instant::now();
				g.ended.truncate(ENDED_KEPT - 1);
				g.ended.push_front(sid);
			}
		}
	}

	/// The host's user disconnected this device or removed its pairing: it has to prove itself for its next session.
	/// The whole entry goes, also with another session of it still open: the end of that one starts no new grace.
	fn forget(&mut self, key: &[u8; 32]) {
		self.graces.retain(|(k, _), _| k != key);
	}

	/// The device a session that ended a moment ago belongs to.
	fn device_of_ended(&self, sid: u64) -> Option<[u8; 32]> {
		self.graces.iter().find(|(_, g)| g.ended.contains(&sid)).map(|((k, _), _)| *k)
	}

	/// New access settings. Nobody rides on having been let in under the old ones: every grace ends, also the one a
	/// session that is live now would leave behind.
	fn set(&mut self, policy: Policy) {
		if self.policy != policy {
			self.policy = policy;
			self.changes += 1;
			self.graces.clear();
		}
	}
}

/// The access settings a session is judged by, as they were when it came.
pub(crate) struct Judged {
	pub policy: Policy,
	/// The device was let in moments ago, or has a session that is.
	pub preauthorized: bool,
	changes: u64,
}

/// How long a removal is remembered for sessions still being let in (an approval or a 2FA code takes a minute or two).
const REVOKED_KEPT: std::time::Duration = std::time::Duration::from_secs(600);

impl HostShared {
	/// See [`Access::judge`].
	pub(crate) fn judge(&self, key: Option<&DeviceKey>) -> Judged {
		self.access.lock().unwrap().judge(key)
	}

	/// See [`Access::enter`].
	pub(crate) fn enter(&self, sid: u64, key: Option<DeviceKey>, via: AuthVia, judged: &Judged) -> bool {
		self.access.lock().unwrap().enter(sid, key, via, judged)
	}

	/// See [`Access::leave`].
	pub(crate) fn leave(&self, sid: u64, key: &DeviceKey) {
		self.access.lock().unwrap().leave(sid, key);
	}

	/// The device's controls were taken or given ([`Host::set_blocked`], or let in anew with them).
	pub(crate) fn note_blocked(&self, key: &[u8; 32], blocked: bool) {
		let mut g = self.blocked_keys.lock().unwrap();
		if blocked {
			g.insert(*key);
		} else {
			g.remove(key);
		}
	}

	/// The host's user removed these devices from the paired list: their sessions end, control first (nothing they
	/// still send counts), and no grace lets them in again. Returns the sessions.
	fn revoke(&self, keys: &[[u8; 32]]) -> Vec<u64> {
		let mut ended = Vec::new();
		for key in keys {
			let ids = self.switch_control(None, Some(*key), true);
			for id in &ids {
				// Gone from here at once, so the next session of the device does not take over their missing control.
				self.links.lock().unwrap().remove(id);
				if let Some(k) = self.sessions.lock().unwrap().get(id) {
					k.notify_one();
				}
			}
			ended.extend(ids);
			self.note_blocked(key, false);
			self.access.lock().unwrap().forget(key);
			// Last: a session that begins after this finds neither the grace nor the pairing.
			let mut g = self.revoked.lock().unwrap();
			g.retain(|_, at| at.elapsed() < REVOKED_KEPT);
			g.insert(*key, std::time::Instant::now());
		}
		ended
	}

	/// Was this device removed from the paired list since `began`, when its session started to connect?
	pub(crate) fn revoked_since(&self, key: &[u8; 32], began: std::time::Instant) -> bool {
		self.revoked.lock().unwrap().get(key).is_some_and(|at| *at >= began)
	}

	/// This device was noted as blocked: its pairing keeps that from now on (see [`crate::pairing`]).
	pub(crate) fn take_noted(&self, key: &[u8; 32]) -> bool {
		self.blocked_keys.lock().unwrap().remove(key)
	}

	/// See [`Host::set_blocked`]. The paired list keeps it for its devices, `blocked_keys` for the others.
	fn change_block(&self, session: Option<u64>, key: Option<[u8; 32]>, blocked: bool) -> Vec<u64> {
		let mut changed = Vec::new();
		let mut live = |listed: bool| {
			if let Some(key) = &key {
				self.note_blocked(key, blocked && !listed);
			}
			changed = self.switch_control(session, key.filter(|_| listed), blocked);
		};
		match (&self.pairing, &key) {
			(Some(path), Some(k)) => crate::pairing::set_block(path, k, blocked, live),
			_ => live(false),
		}
		changed
	}

	/// Switch the controls of this session and of every session of the device `key`.
	fn switch_control(&self, session: Option<u64>, key: Option<[u8; 32]>, blocked: bool) -> Vec<u64> {
		use std::sync::atomic::Ordering;
		let links: Vec<_> = self
			.links
			.lock()
			.unwrap()
			.iter()
			.filter(|(id, l)| Some(**id) == session || (key.is_some() && l.key == key))
			.map(|(id, l)| (*id, l.blocked.clone(), l.out.clone(), l.wake.clone()))
			.collect();
		for (id, flag, out, wake) in &links {
			let player = self.players.lock().unwrap().iter().position(|p| *p == Some(*id));
			// Under the input lock: the session's input handler checks the flag under it too, so no event slips in
			// after the release.
			let mut input = self.input.lock().unwrap();
			let was = flag.swap(blocked, Ordering::SeqCst);
			if blocked && !was {
				if let Some(p) = player {
					input.release_player(p as u8);
				}
			}
			drop(input);
			if !blocked && was {
				if let Some(msg) = wake {
					let _ = out.try_send(msg.clone());
				}
			}
		}
		links.into_iter().map(|(id, ..)| id).collect()
	}

	/// A session of this device that nobody let in by hand (paired, unattended, here a moment ago) starts
	/// without control: it has a session without control, or the host's user took its controls and has not
	/// given them back. Otherwise connecting again would undo that.
	pub(crate) fn keeps_blocked(&self, key: &[u8; 32]) -> bool {
		let live = self.links.lock().unwrap().values().any(|l| l.key.as_ref() == Some(key) && l.blocked.load(std::sync::atomic::Ordering::SeqCst));
		live || self.blocked_keys.lock().unwrap().contains(key)
	}

	/// End the grace of every device that has no session now.
	fn drop_graces(&self) {
		self.access.lock().unwrap().graces.retain(|_, g| !g.live.is_empty());
	}

	/// `session` asks for the stream.
	pub(crate) fn claim(&self, session: u64, pubkey: Option<[u8; 32]>, kick: Arc<Notify>) -> Claim {
		let mut g = self.owner.lock().unwrap();
		let me = Owner { session, pubkey, kick };
		match g.as_ref() {
			None => {
				*g = Some(me);
				Claim::Free
			}
			Some(o) if o.session == session => Claim::Free,
			// The same device connecting again (its old session is most likely dead and still
			// waiting out its timeout), or the policy says the newcomer wins.
			Some(o) if (pubkey.is_some() && o.pubkey == pubkey) || self.options.busy.takes_over() => {
				let previous = o.kick.clone();
				*g = Some(me);
				Claim::TookOver(previous)
			}
			Some(_) => Claim::Busy,
		}
	}

	/// `session` gives the stream back (no-op when it is not the owner any more).
	pub(crate) fn release(&self, session: u64) {
		let mut g = self.owner.lock().unwrap();
		if g.as_ref().is_some_and(|o| o.session == session) {
			*g = None;
		}
	}
}

/// A running host. Dropping it does NOT stop it; call [`Host::stop`].
pub struct Host {
	shared: Arc<HostShared>,
	node: Arc<Node>,
	discovery: Option<Arc<Discovery>>,
	tasks: Vec<tokio::task::JoinHandle<()>>,
	registered: tokio::sync::watch::Receiver<Option<u32>>,
}

/// Resolve `host[:port]` (the default relay port is implied), IPv4 first.
pub async fn resolve_relay(relay: &str) -> Option<SocketAddr> {
	let s = relay.trim();
	if s.is_empty() {
		return None;
	}
	let with_port = if pulsar_core::config::split_relay_port(s).is_some() {
		s.to_string()
	} else {
		format!("{s}:{DEFAULT_RELAY_PORT}")
	};
	if let Ok(addr) = with_port.parse::<SocketAddr>() {
		return Some(addr);
	}
	let resolved: Vec<SocketAddr> = tokio::net::lookup_host(&with_port).await.ok()?.collect();
	resolved.iter().copied().find(SocketAddr::is_ipv4).or_else(|| resolved.first().copied())
}

impl Host {
	/// Bind the node, start accepting (LAN / typed-IP connects work at once) and start
	/// registering with the relay in the background ([`HostEvent::Registered`] reports the ID;
	/// [`Host::wait_registered`] waits for it).
	pub async fn start(config: HostConfig, backends: Backends, events: EventSink, extras: HostExtras) -> Result<Host, HostError> {
		if backends.video.caps().codecs.is_empty() {
			return Err(HostError::NoCodec);
		}
		let core = &config.core;
		let relay = resolve_relay(&core.relay).await.ok_or_else(|| HostError::BadRelay(core.relay.clone()))?;
		let identity = Identity::load_or_create(&config.identity_path);
		let creds = RelayCreds {
			key: core.relay_key_for(&core.relay).map(str::to_string),
			password: config.relay_password.clone().filter(|s| !s.trim().is_empty()),
			totp: config.relay_totp.clone().filter(|s| !s.trim().is_empty()),
		};
		let local: SocketAddr = ([0, 0, 0, 0], core.node_port).into();
		let name = if core.device_name.trim().is_empty() { "Pulsar Host".to_string() } else { core.device_name.clone() };
		let node = Node::bind_with_identity_creds(local, relay, core.network_mode, name.clone(), identity, creds)
			.await
			.map_err(HostError::Bind)?;
		node.set_port_mapping(core.port_mapping);
		let port = node.local_addr().map(|a| a.port()).unwrap_or(0);

		let unattended = core.unattended_access;
		let gate = Gate::new(config.options.one_time_password && !unattended, extras.approver, events.clone());
		let shared = Arc::new(HostShared {
			options: config.options.clone(),
			video: backends.video,
			audio: backends.audio,
			input: Mutex::new(backends.input),
			input_features: backends.input_features,
			events: events.clone(),
			gate,
			transmit_audio: core.transmit_audio,
			access: Mutex::new(Access {
				policy: Policy {
					unattended,
					connect_password: core.connect_password.clone(),
					totp_secret: core.totp_secret.clone(),
				},
				..Access::default()
			}),
			owner: Mutex::new(None),
			encoder: Arc::new(tokio::sync::Mutex::new(())),
			sessions: Mutex::new(HashMap::new()),
			links: Mutex::new(HashMap::new()),
			drop_filter: extras.drop_filter,
			copies: extras.copies.map(|c| crate::copies::Desk::new(c, extras.files.clone())),
			files: extras.files,
			games: extras.games,
			avatar: extras.avatar,
			wake_info: extras.wake_info,
			name: name.clone(),
			live: Mutex::new(None),
			watchers: Mutex::new(HashMap::new()),
			counters: Arc::new(StreamCounters::default()),
			pairing: config.pairing_dir.as_ref().map(crate::pairing::path_in),
			blocked_keys: Mutex::default(),
			revoked: Mutex::default(),
			players: Mutex::new([None; crate::backend::MAX_PLAYERS]),
			start_view_only: std::sync::atomic::AtomicBool::new(core.start_view_only),
		});
		events(HostEvent::Listening { port });
		events(HostEvent::OneTimePassword(shared.gate.otp()));

		// LAN beacon (best effort). Silent while unattended access is on: no password and no
		// approval must not be advertised to a shared network (as the apps).
		let discovery = if config.options.lan_discovery {
			match Discovery::start(name, port, node.public_key(), None).await {
				Ok(d) => {
					d.set_paused(unattended);
					Some(d)
				}
				Err(e) => {
					tracing::warn!(error = %e, "LAN discovery could not start");
					None
				}
			}
		} else {
			None
		};

		let mut tasks = Vec::new();
		// Accept loop: one task per session. Started before registration so LAN / typed-IP
		// connects work while the relay is down.
		tasks.push(tokio::spawn({
			let (node, shared) = (node.clone(), shared.clone());
			async move {
				while let Some(session) = node.next_incoming().await {
					tokio::spawn(crate::session::run(shared.clone(), session));
				}
			}
		}));

		// Registration with retry, then the ID-rotation and version-error watchers.
		let (reg_tx, registered) = tokio::sync::watch::channel(None::<u32>);
		tasks.push(tokio::spawn({
			let (node, events, discovery) = (node.clone(), events.clone(), discovery.clone());
			let mut config = config.clone();
			async move {
				let mut wait = Duration::from_secs(3);
				loop {
					match node.register().await {
						Ok(id) => {
							tracing::info!(id = %id.grouped(), "registered with the relay");
							// Keep the access key an authenticated relay issued.
							if let Some(key) = node.issued_relay_key().await {
								let relay = config.core.relay.clone();
								config.core.set_relay_key(&relay, Some(key));
								if let Err(e) = config.save() {
									tracing::warn!(error = %e, "could not save the relay access key");
								}
							}
							if let Some(d) = &discovery {
								d.set_id(Some(id)).await;
							}
							let _ = reg_tx.send(Some(id.0));
							events(HostEvent::Registered { id: id.0 });
							break;
						}
						Err(e) => {
							let fatal = matches!(
								e,
								ConnError::RelayAuthRequired { .. } | ConnError::RelayAuthFailed | ConnError::IncompatibleVersion
							);
							tracing::warn!(error = %e, fatal, "relay registration failed");
							events(HostEvent::RegisterFailed { error: e.to_string(), fatal });
							if fatal {
								return;
							}
							// (The relay is at a limit of its own: asking often does not help.)
							let limit = matches!(e, ConnError::RelayAuthThrottled | ConnError::RelayFull);
							tokio::time::sleep(if limit { Duration::from_secs(60) } else { wait }).await;
							wait = (wait * 2).min(Duration::from_secs(12));
						}
					}
				}
				// The relay restarted and handed out a new ID / speaks a newer protocol now.
				let id_changed = node.id_changed_handle();
				let version_error = node.version_error_handle();
				let weak = Arc::downgrade(&node);
				drop(node);
				loop {
					tokio::select! {
						_ = id_changed.notified() => {
							let Some(node) = weak.upgrade() else { return };
							if let Some(id) = node.self_id().await {
								if let Some(d) = &discovery {
									d.set_id(Some(id)).await;
								}
								let _ = reg_tx.send(Some(id.0));
								events(HostEvent::Registered { id: id.0 });
							}
						}
						_ = version_error.notified() => {
							if weak.upgrade().is_none() {
								return;
							}
							let _ = reg_tx.send(None);
							events(HostEvent::RegisterFailed {
								error: "the relay speaks a newer protocol version: update this host".into(),
								fatal: true,
							});
							return;
						}
					}
				}
			}
		}));

		Ok(Host { shared, node, discovery, tasks, registered })
	}

	/// The relay ID, once registered.
	pub fn id(&self) -> Option<u32> {
		*self.registered.borrow()
	}

	/// Wait until the relay assigned an ID (`None` on timeout).
	pub async fn wait_registered(&self, timeout: Duration) -> Option<u32> {
		let mut rx = self.registered.clone();
		tokio::time::timeout(timeout, async move {
			loop {
				if let Some(id) = *rx.borrow_and_update() {
					return Some(id);
				}
				if rx.changed().await.is_err() {
					return None;
				}
			}
		})
		.await
		.ok()
		.flatten()
	}

	/// The node's bound UDP address (clients can connect to `ip:port` directly).
	pub fn local_addr(&self) -> Option<SocketAddr> {
		self.node.local_addr().ok()
	}

	/// The node's static public key (what clients pin).
	pub fn public_key(&self) -> [u8; 32] {
		self.node.public_key()
	}

	/// The current one-time password (empty = none).
	pub fn one_time_password(&self) -> String {
		self.shared.gate.otp()
	}

	/// One-time passwords on (a new one is reported) or off (an empty one is reported; none is accepted).
	pub fn set_one_time_password(&self, on: bool) {
		self.shared.gate.set_otp_enabled(on);
	}

	/// Replace the one-time password now (reported through [`HostEvent::OneTimePassword`]).
	pub fn new_one_time_password(&self) {
		self.shared.gate.rotate_otp();
	}

	/// Change the access settings for connections from now on (the settings screen changed). Live sessions go on, but
	/// once the settings are different, a device that is not paired has to prove itself for its next one.
	pub fn set_access(&self, unattended: bool, connect_password: &str, totp_secret: &str) {
		self.shared.access.lock().unwrap().set(Policy {
			unattended,
			connect_password: connect_password.to_string(),
			totp_secret: totp_secret.to_string(),
		});
		if let Some(d) = &self.discovery {
			d.set_paused(unattended);
		}
	}

	/// Remove one paired device (its key, hex) or all (`None`). Their live sessions end, and the next connect needs a
	/// password (or the approver) again. Returns how many devices were listed.
	pub fn forget_paired(&self, key_hex: Option<&str>) -> usize {
		let Some(path) = &self.shared.pairing else { return 0 };
		crate::pairing::forget_with(path, key_hex, |keys| {
			let ended = self.shared.revoke(keys);
			tracing::info!(sessions = ended.len(), "pairing removed: ending the device's sessions");
			if let Some(copies) = &self.shared.copies {
				tokio::spawn(forget_copies(self.shared.clone(), copies.clone(), keys.to_vec(), ended));
			}
		})
	}

	/// End the reconnect grace of every device that is not connected now.
	pub fn forget_grace(&self) {
		self.shared.drop_graces();
	}

	/// Counters of the video path (keyframes, RFI) since the host started.
	pub fn counters(&self) -> Arc<StreamCounters> {
		self.shared.counters.clone()
	}

	/// How many clients are connected (accepted sessions).
	pub fn sessions(&self) -> usize {
		self.shared.sessions.lock().unwrap().len()
	}

	/// Disconnect one client (it is sent `Bye`). Its device's reconnect grace ends too, also when another session of
	/// it stays open: unless it is paired or access is unattended, its next session needs the password (or the
	/// approver) again, and with 2FA on every one needs a code.
	pub fn kick(&self, session: u64) {
		let key = self.shared.links.lock().unwrap().get(&session).and_then(|l| l.key);
		{
			let mut access = self.shared.access.lock().unwrap();
			// It may have ended by itself while the user still saw it: closing its stream can take seconds.
			if let Some(key) = key.or_else(|| access.device_of_ended(session)) {
				access.forget(&key);
			}
		}
		if let Some(k) = self.shared.sessions.lock().unwrap().get(&session) {
			k.notify_one();
		}
	}

	/// A side-channel message to one client (a chat line, clipboard text).
	pub fn say(&self, session: u64, msg: pulsar_core::service::DataMsg) {
		if let Some(link) = self.shared.links.lock().unwrap().get(&session) {
			let _ = link.out.try_send(msg);
		}
	}

	/// Take the controls away from one client (it keeps watching) or give them back. Without them its files,
	/// clipboard and game launches are refused too, and it cannot pair unasked. Taking them releases what it
	/// holds down (keys, buttons, pads), so nothing stays pressed on this host; giving them sends the wake details
	/// a trusted session may have (held back while it had no control). A session that watches a shared stream
	/// plays on devices of its own once it has the controls (with a sink that takes several players).
	///
	/// For a paired device this covers all its sessions, and a block stays until the controls are given back, here
	/// or with [`Host::give_back`]: across reconnects and restarts, however the device comes in. Returns the sessions
	/// changed.
	pub fn set_blocked(&self, session: u64, blocked: bool) -> Vec<u64> {
		let Some(key) = self.shared.links.lock().unwrap().get(&session).map(|l| l.key) else { return Vec::new() };
		self.shared.change_block(Some(session), key, blocked)
	}

	/// Give a blocked paired device (its key, hex) its controls back. Returns the live sessions changed.
	pub fn give_back(&self, key_hex: &str) -> Vec<u64> {
		match crate::pairing::parse_key(key_hex) {
			Some(key) => self.shared.change_block(None, Some(key), false),
			None => Vec::new(),
		}
	}

	/// "Start new connections without control" (`Config::start_view_only`) for the sessions let in from now on.
	pub fn set_start_view_only(&self, on: bool) {
		self.shared.start_view_only.store(on, std::sync::atomic::Ordering::SeqCst);
	}

	/// Disconnect every client, as [`Host::kick`] does with one.
	pub fn kick_all(&self) {
		self.shared.access.lock().unwrap().graces.clear();
		for k in self.shared.sessions.lock().unwrap().values() {
			k.notify_one();
		}
	}

	/// Go offline: every client is told `Bye`, captures close, the node is dropped.
	pub async fn stop(self) {
		if let Some(d) = &self.discovery {
			d.set_id(None).await;
			d.set_paused(true);
		}
		self.kick_all();
		// Let the sessions say goodbye and close their captures.
		let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
		while self.sessions() > 0 && tokio::time::Instant::now() < deadline {
			tokio::time::sleep(Duration::from_millis(20)).await;
		}
		for t in &self.tasks {
			t.abort();
		}
	}
}

/// Nothing a removed device was copying goes on, whoever holds its key next: the half files and what is known of them go,
/// once its sessions (stopped already, they lost control) let go of them.
async fn forget_copies(shared: Arc<HostShared>, copies: Arc<crate::copies::Desk>, keys: Vec<[u8; 32]>, sessions: Vec<u64>) {
	let until = tokio::time::Instant::now() + Duration::from_secs(10);
	let open = || sessions.iter().any(|s| shared.sessions.lock().unwrap().contains_key(s));
	while open() && tokio::time::Instant::now() < until {
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
	// The threads that write end a moment after their session.
	tokio::time::sleep(Duration::from_secs(1)).await;
	let _ = tokio::task::spawn_blocking(move || copies.forget(&keys)).await;
}

/// Run a host until the process ends: the simple entry point. Returns only when the host
/// cannot start. Status goes to `events` (registered ID, sessions, errors).
pub async fn run(config: HostConfig, backends: Backends, events: EventSink) -> Result<(), HostError> {
	let _host = Host::start(config, backends, events, HostExtras::default()).await?;
	std::future::pending::<()>().await;
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn with(password: &str, totp: &str) -> Access {
		Access { policy: policy(false, password, totp), ..Access::default() }
	}

	fn policy(unattended: bool, password: &str, totp: &str) -> Policy {
		Policy { unattended, connect_password: password.into(), totp_secret: totp.into() }
	}

	const A: DeviceKey = ([1; 32], Some([9; 32]));

	#[test]
	fn a_device_let_in_has_a_grace_until_the_settings_change() {
		let mut a = with("old", "");
		let j = a.judge(Some(&A));
		assert!(!j.preauthorized && !a.judge(None).preauthorized);
		assert!(a.enter(1, Some(A), AuthVia::Password, &j) && a.enter(2, Some(A), AuthVia::PreAuth, &j));
		a.leave(1, &A);
		a.leave(2, &A);
		assert!(a.judge(Some(&A)).preauthorized, "it left a moment ago");
		// Saved again as they were: nothing happens.
		a.set(policy(false, "old", ""));
		assert!(a.judge(Some(&A)).preauthorized);
		// Changed or removed: over, for a session that is live now too, also once it ends.
		for (i, password) in ["new", ""].into_iter().enumerate() {
			let sid = 10 + i as u64;
			let j = a.judge(Some(&A));
			assert!(a.enter(sid, Some(A), AuthVia::OneTime, &j) && a.judge(Some(&A)).preauthorized);
			a.set(policy(false, password, ""));
			assert!(!a.judge(Some(&A)).preauthorized);
			a.leave(sid, &A);
			assert!(!a.judge(Some(&A)).preauthorized, "its end starts no new grace");
		}
		// The end of an older session does not touch a later one.
		let j = a.judge(Some(&A));
		a.enter(20, Some(A), AuthVia::OneTime, &j);
		a.leave(10, &A);
		assert_eq!(a.graces[&A].live.len(), 1);
	}

	#[test]
	fn a_disconnected_device_has_no_grace_and_the_others_keep_theirs() {
		const B: DeviceKey = ([2; 32], None);
		let mut a = with("p", "");
		let j = a.judge(None);
		assert!(a.enter(1, Some(A), AuthVia::Password, &j) && a.enter(2, Some(A), AuthVia::PreAuth, &j));
		assert!(a.enter(3, Some(B), AuthVia::Password, &j));
		a.leave(3, &B);
		// Being let in on the grace at that moment.
		let riding = a.judge(Some(&A));
		assert!(riding.preauthorized);
		a.forget(&A.0);
		assert!(!a.enter(4, Some(A), AuthVia::PreAuth, &riding));
		// Its other session goes on, but neither that nor its end lets the device in.
		assert!(!a.judge(Some(&A)).preauthorized);
		a.leave(2, &A);
		assert!(!a.judge(Some(&A)).preauthorized);
		assert!(a.judge(Some(&B)).preauthorized);
		// Proved anew: a grace again.
		let j = a.judge(Some(&A));
		assert!(a.enter(5, Some(A), AuthVia::Password, &j) && a.judge(Some(&A)).preauthorized);
	}

	#[test]
	fn a_session_that_ended_still_names_its_device() {
		const B: DeviceKey = ([2; 32], None);
		let mut a = with("p", "");
		let j = a.judge(None);
		assert!(a.enter(1, Some(A), AuthVia::Password, &j) && a.enter(2, Some(B), AuthVia::Password, &j));
		assert_eq!(a.device_of_ended(1), None, "it is live");
		a.leave(1, &A);
		a.leave(2, &B);
		// Also after the device connected again.
		assert!(a.enter(3, Some(A), AuthVia::PreAuth, &j));
		assert_eq!(a.device_of_ended(1), Some(A.0));
		assert_eq!(a.device_of_ended(2), Some(B.0));
		for sid in 10..100 {
			assert!(a.enter(sid, Some(A), AuthVia::PreAuth, &j));
			a.leave(sid, &A);
		}
		assert_eq!(a.graces[&A].ended.len(), ENDED_KEPT);
		assert_eq!((a.device_of_ended(99), a.device_of_ended(1)), (Some(A.0), None));
	}

	#[test]
	fn a_grace_is_for_one_identity() {
		let mut a = with("p", "");
		let j = a.judge(None);
		assert!(a.enter(1, Some(A), AuthVia::Password, &j));
		// The same static key without that post-quantum identity, or with another one.
		for other in [(A.0, None), (A.0, Some([8; 32]))] {
			assert!(!a.judge(Some(&other)).preauthorized);
			assert!(!a.enter(2, Some(other), AuthVia::PreAuth, &j));
		}
		assert!(a.judge(Some(&A)).preauthorized);
	}

	#[test]
	fn what_let_a_session_in_must_still_count_when_it_enters() {
		use AuthVia::*;
		let enters = |from: Policy, to: Policy, via| {
			let mut a = Access { policy: from, ..Access::default() };
			let j = a.judge(Some(&A));
			a.set(to);
			let entered = a.enter(1, Some(A), via, &j);
			assert_eq!(entered, a.graces.contains_key(&A));
			entered
		};
		let changed = |via| enters(policy(false, "old", ""), policy(false, "new", ""), via);
		assert!(!changed(Password) && !changed(PreAuth));
		assert!(changed(OneTime) && changed(Operator) && changed(Paired));
		assert!(enters(policy(false, "same", ""), policy(true, "same", ""), Password));
		assert!(!enters(policy(true, "", ""), policy(false, "", ""), Unattended));
		// Two-factor turned on meanwhile: only the person at the host may let it in without a code.
		let totp = |via| enters(policy(false, "x", ""), policy(false, "x", "S"), via);
		assert!(!totp(Password) && !totp(Paired) && totp(Operator));
	}
}
