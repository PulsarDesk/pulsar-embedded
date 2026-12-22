//! Host configuration and the status events a UI can show.
//!
//! The persistent part is pulsar-core's own [`Config`] in its own JSON format (the same file
//! the desktop and mobile apps write): relay address, relay access keys, network mode, device
//! name, node port, port mapping, `unattended_access`, `connect_password`, `totp_secret`,
//! `transmit_audio`. The engine-only knobs are [`HostOptions`] (`host-engine.json` next to it).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pulsar_core::Config;
use serde::{Deserialize, Serialize};

/// What happens when a client asks for the stream while another one has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BusyPolicy {
	/// The newcomer's stream request is refused with an error line (`Stats("!…")`); its session
	/// stays open. A reconnect of the SAME device (same static key) still takes over.
	#[default]
	Refuse,
	/// The newcomer gets the stream; the previous client is sent `Bye`.
	Takeover,
	/// The newcomer watches the same stream: one capture and one encode, its packets copied to every client
	/// (the first one has the controls and sets the bitrate; the others watch). Any number of clients.
	Share,
}

/// Engine knobs that are not part of pulsar-core's `Config`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostOptions {
	/// Announce this host on the LAN (multicast beacon). Paused while unattended access is on,
	/// as the apps do.
	pub lan_discovery: bool,
	/// Generate a one-time password (reported through [`HostEvent::OneTimePassword`], rotated
	/// after each use) while unattended access is off.
	pub one_time_password: bool,
	/// See [`BusyPolicy`].
	pub busy: BusyPolicy,
	/// Bitrate when the client asks for "host default" (`bitrate_kbps: 0`), kbit/s.
	pub default_kbps: u32,
	/// The ceiling of a stream's bitrate: the encoder is opened with this as its peak
	/// (`VideoParams::max_kbps`) and no request is granted more. kbit/s.
	pub max_kbps: u32,
	/// Size when the client asks for "host default" (`width` / `height` 0); 0 = the codec's
	/// maximum.
	pub default_width: u32,
	pub default_height: u32,
	/// How often the input sink is polled for feedback while a client streams (ms).
	pub feedback_poll_ms: u64,
	/// Pace the video path (see `pulsar_core::adapt::pacer`). Off = every datagram leaves at once.
	pub pacing: bool,
	/// Whether a session starts with parity (15 %) before the client reported any loss:
	/// `None` = judged per session as the desktop host does (yes when relayed or the peer's
	/// address is not a LAN address), `Some(true)` / `Some(false)` = always / never. The
	/// policy re-judges the path from the client's reports either way.
	pub fec_from_start: Option<bool>,
	/// The host's mouse only takes relative motion (no pointer of its own, as on a console): each stream tells the
	/// client so (`DataMsg::PointerLock(true)`), and the client sends the device's own deltas, which do not stop at
	/// the edge of its screen.
	pub relative_mouse: bool,
}

impl Default for HostOptions {
	fn default() -> Self {
		Self {
			lan_discovery: true,
			one_time_password: true,
			busy: BusyPolicy::Refuse,
			default_kbps: 15_000,
			max_kbps: 50_000,
			default_width: 1920,
			default_height: 1080,
			feedback_poll_ms: 5,
			pacing: true,
			fec_from_start: None,
			relative_mouse: false,
		}
	}
}

/// Everything the engine needs to go online.
#[derive(Clone, Debug)]
pub struct HostConfig {
	/// pulsar-core's config (see the module documentation for the fields the engine reads).
	pub core: Config,
	/// Where `core` is saved when the relay issues an access key (`None` = never saved).
	pub config_path: Option<PathBuf>,
	/// The folder with the list of paired devices, their blocks and the clients known here (see [`crate::pairing`]);
	/// `None` = this host keeps none and nobody can pair.
	pub pairing_dir: Option<PathBuf>,
	/// The device identity: 32 raw X25519 secret bytes, created on first use. The relay maps
	/// the public key to the 9-digit ID, so keeping this file keeps the ID.
	pub identity_path: PathBuf,
	pub options: HostOptions,
	/// One-shot credentials for a relay that asks for them (never stored).
	pub relay_password: Option<String>,
	pub relay_totp: Option<String>,
}

impl HostConfig {
	/// The standard layout under `dir`: `config.json` (pulsar-core's format; defaults when
	/// missing), `identity.key`, `host-engine.json` ([`HostOptions`]; defaults when missing).
	pub fn load(dir: impl AsRef<Path>) -> Self {
		let dir = dir.as_ref();
		let config_path = dir.join("config.json");
		let options = std::fs::read_to_string(dir.join("host-engine.json"))
			.ok()
			.and_then(|s| serde_json::from_str(&s).ok())
			.unwrap_or_default();
		Self {
			core: Config::load(&config_path),
			config_path: Some(config_path),
			pairing_dir: Some(dir.to_path_buf()),
			identity_path: dir.join("identity.key"),
			options,
			relay_password: None,
			relay_totp: None,
		}
	}

	/// A config that touches no file but the identity (tests, embedders with their own
	/// settings store).
	pub fn in_memory(core: Config, identity_path: impl Into<PathBuf>) -> Self {
		Self {
			core,
			config_path: None,
			pairing_dir: None,
			identity_path: identity_path.into(),
			options: HostOptions::default(),
			relay_password: None,
			relay_totp: None,
		}
	}

	/// Write `core` and the options back under the directory of `config_path` (no-op without
	/// one).
	pub fn save(&self) -> std::io::Result<()> {
		let Some(path) = &self.config_path else { return Ok(()) };
		if self.core.save(path).is_err() {
			// The disk is full: a password that was removed must not be back after a restart.
			crate::store::write_in_place(path, &serde_json::to_string_pretty(&self.core).expect("config serializes"))?;
		}
		if let Some(dir) = path.parent() {
			let json = serde_json::to_string_pretty(&self.options).expect("options serialize");
			crate::store::write_in_place(&dir.join("host-engine.json"), &json)?;
		}
		Ok(())
	}
}

/// A connected client as the events name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
	/// The session id (unique per connection).
	pub session: u64,
	/// The client's relay ID grouped (`"123 456 789"`), or `ip:port` for a direct connect.
	pub peer: String,
	/// The name the client pushed (`DataMsg::PeerName`); empty until it did.
	pub name: String,
	/// `"direct"` or `"relay"` at connect time.
	pub transport: &'static str,
	/// Let in to watch only: its input is dropped.
	pub view_only: bool,
	/// Its controls start blocked ("Start new connections without control", `Config::start_view_only`, or the host's
	/// user took this device's controls before): its input, files, clipboard and launches are refused until the host's user gives them ([`crate::Host::set_blocked`] with `false`).
	pub blocked: bool,
}

/// How a client got in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthVia {
	/// Unattended access is on: no password, no approval.
	Unattended,
	/// The persistent connect password.
	Password,
	/// The one-time password (now rotated).
	OneTime,
	/// The approver said yes.
	Operator,
	/// A paired device: its key is in `paired_devices.json` (see `pairing`).
	Paired,
	/// The same device has a session that is let in, or was let in within the last 90 s
	/// (a reconnect, a second window). With unattended access only while the host asks for 2FA codes.
	PreAuth,
}

/// What a running stream looks like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
	pub codec: pulsar_rtp::Codec,
	pub width: u32,
	pub height: u32,
	pub fps: u32,
	pub kbps: u32,
	pub rfi: bool,
	pub audio: bool,
}

/// Status callbacks: everything a UI or a notification needs.
#[derive(Clone, Debug, PartialEq)]
pub enum HostEvent {
	/// The node is bound (LAN / typed-IP connects work from here on).
	Listening { port: u16 },
	/// Registered with the relay: this is the ID clients type. Sent again when the relay
	/// hands out a new ID (it restarted).
	Registered { id: u32 },
	/// Registration failed; the engine retries unless `fatal` (the relay wants a password /
	/// 2FA code, or speaks another protocol version).
	RegisterFailed { error: String, fatal: bool },
	/// The one-time password to show (again after every use or rotation). Empty = none (unattended).
	OneTimePassword(String),
	/// A client was let in.
	SessionStarted { peer: PeerInfo, via: AuthVia },
	/// A client was refused (wrong password, locked out, denied, timed out).
	SessionRejected { peer: String, reason: &'static str },
	/// The client pushed its display name.
	PeerName { session: u64, name: String },
	/// The capture opened and frames are flowing to this client.
	StreamStarted { session: u64, stream: StreamInfo },
	/// The stream stopped (the session may go on).
	StreamStopped { session: u64, reason: String },
	/// The client is gone.
	SessionEnded { session: u64, reason: &'static str },
	/// A chat message from the client.
	Chat { session: u64, text: String },
	/// Text the client put on this host's clipboard.
	Clipboard { session: u64, text: String },
	/// A file transfer message from the client (`FileBegin` / `FileChunk` / `FileEnd`), as it came: pieces can be
	/// missing, out of order, ahead of their start, or of a file whose start was refused.
	File { session: u64, msg: pulsar_core::service::DataMsg },
	/// Many wrong 2FA codes came in (`wrong` within a day): somebody may be guessing them. Sent once a day at most.
	WrongCodes { wrong: usize },
	/// Something went wrong that the user should see.
	Error(String),
}

/// The status callback. Called from the engine's tasks: return quickly.
pub type EventSink = Arc<dyn Fn(HostEvent) + Send + Sync>;

/// An approval request: a client that has no valid password, or a let-in client that asks to
/// pair.
#[derive(Clone, Debug)]
pub struct ApprovalRequest {
	pub peer: String,
	/// Whom the request counts against, for a limit on open requests.
	pub source: crate::throttle::Source,
	/// The client sent a (wrong) password before the prompt.
	pub tried_password: bool,
	/// `Some(name)`: not a connection but a pairing request from a session that is already in
	/// (let in by unattended access or by an earlier Allow). Only Allow / Deny make sense then.
	pub pairing: Option<String>,
}

/// The answer of the person at the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
	Deny,
	Allow,
	/// Let it in to watch: its input is dropped.
	ViewOnly,
}

/// Asks the person at the host whether to let a client in. The future is dropped when the
/// client gives up, types a correct password, or the request times out (60 s idle, 120 s in
/// all). A host without a way to ask passes `None`: then only a password lets a client in (and
/// only a password session pairs).
pub type Approver = Arc<
	dyn Fn(ApprovalRequest) -> std::pin::Pin<Box<dyn std::future::Future<Output = Approval> + Send>> + Send + Sync,
>;

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn settings_are_saved_without_room_for_a_second_file() {
		let dir = std::env::temp_dir().join(format!("pulsar-config-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		let mut c = HostConfig::load(&dir);
		c.core.connect_password = "old".into();
		c.save().unwrap();
		for tmp in [format!("config.json.{}.tmp", std::process::id()), "config.json.tmp".into(), "host-engine.json.tmp".into()] {
			std::fs::create_dir(dir.join(tmp)).unwrap();
		}
		c.core.connect_password.clear();
		c.options.one_time_password = false;
		c.save().unwrap();
		let c = HostConfig::load(&dir);
		assert!(c.core.connect_password.is_empty() && !c.options.one_time_password);
		let _ = std::fs::remove_dir_all(&dir);
	}
}
