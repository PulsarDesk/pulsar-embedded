//! The client engine's public data types: configuration, connect parameters, what a sink
//! receives, statistics, errors.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use pulsar_core::audio::{AudioQuality, ChannelLayout};
use pulsar_core::proto::{DeviceId, DEFAULT_NODE_PORT};
use pulsar_core::service::{DataMsg, StreamCaps};
use pulsar_core::NetworkMode;
use pulsar_rtp::Codec;
use serde::Serialize;

/// How this device appears on the network.
#[derive(Clone, Debug)]
pub struct ClientConfig {
	/// Relay / rendezvous server, `host[:port]` (port 21116 implied).
	pub relay: String,
	/// The device identity file (32 raw X25519 secret bytes, created on first use). `None` =
	/// a fresh identity per connect (a new relay ID every time).
	pub identity_path: Option<PathBuf>,
	/// The name the host shows for this client.
	pub name: String,
	/// This device's picture for the host's lists (a small PNG or JPEG, at most 14 KB), sent with the name.
	pub avatar: Option<Vec<u8>>,
	pub network_mode: NetworkMode,
	/// Local UDP port (0 = any).
	pub node_port: u16,
	/// Ask the router for a port mapping (NAT-PMP / UPnP) so direct paths work.
	pub port_mapping: bool,
	/// For a relay that requires authentication: a stored access key, a password, a 2FA code.
	pub relay_key: Option<String>,
	pub relay_password: Option<String>,
	pub relay_totp: Option<String>,
}

impl Default for ClientConfig {
	fn default() -> Self {
		Self {
			relay: pulsar_core::config::DEFAULT_RELAY.to_string(),
			identity_path: None,
			name: "Pulsar Client".to_string(),
			avatar: None,
			network_mode: NetworkMode::Auto,
			node_port: 0,
			port_mapping: true,
			relay_key: None,
			relay_password: None,
			relay_totp: None,
		}
	}
}

/// See [`ConnectParams::prompt`].
#[derive(Clone, Debug)]
pub struct PasswordPrompt {
	/// Set by the attempt: [`PROMPT_NEEDED`] (the host wants a password) or [`PROMPT_WRONG`] (the one sent
	/// was refused); the app takes it (swaps 0 in).
	pub asks: std::sync::Arc<std::sync::atomic::AtomicU8>,
	/// The passwords the user types, in order.
	pub passwords: std::sync::Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<String>>>,
}

/// New picture / sound settings for a running session ([`crate::Client::restream`]): the host restreams on the
/// same session, nothing reconnects.
#[derive(Clone, Debug, PartialEq)]
pub struct Restream {
	pub width: u32,
	pub height: u32,
	pub fps: u32,
	/// `None` = the host's best one that the client decodes.
	pub codec: Option<Codec>,
	pub hdr10: bool,
	/// Low delay (game) or a sharper picture (desktop work).
	pub game_mode: bool,
	pub audio_quality: AudioQuality,
	/// The sound's channels (see [`ConnectParams::audio_layout`]).
	pub audio_layout: ChannelLayout,
	pub adaptive: bool,
	/// Screen adaptation: the host's monitor (or window) to this size for the session; `None` = off (a monitor
	/// it switched goes back).
	pub adapt: Option<(u32, u32)>,
}

/// Gets the host's key (hex) and the session's transfers, and `None` when the session is over: drop them then.
pub type OnCopySession = std::sync::Arc<dyn Fn(Option<(String, pulsar_core::transfer::Transfers)>) + Send + Sync>;

/// See [`ConnectParams::copies`].
#[derive(Clone)]
pub struct Copies {
	/// Where a transfer's state is kept, where the host's files go, who hears how it is going.
	pub config: pulsar_core::transfer::Config,
	pub on_session: OnCopySession,
}

impl std::fmt::Debug for Copies {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Copies({:?})", self.config.state_dir)
	}
}

/// See [`ConnectParams::progress`]: how far an attempt got, for a connecting screen.
#[derive(Debug, Default)]
pub struct ConnectProgress {
	/// One of the `STAGE_*` values.
	pub stage: std::sync::atomic::AtomicU8,
	/// The host was reached through the relay (not directly).
	pub relay: std::sync::atomic::AtomicBool,
	/// The session-start bandwidth probe's result, 0 before (or without) one.
	pub probe_kbps: std::sync::atomic::AtomicU32,
	/// The probe's result is a lower bound (the path carried all that was sent).
	pub probe_at_least: std::sync::atomic::AtomicBool,
}

/// Reaching the host (relay, rendezvous, hole punching).
pub const STAGE_REACHING: u8 = 0;
/// Reached; authorization (password, the host's approval) runs.
pub const STAGE_AUTHORIZING: u8 = 1;
/// Authorized: capabilities, the bandwidth probe, the stream request.
pub const STAGE_PREPARING: u8 = 2;

pub const PROMPT_NEEDED: u8 = 1;
pub const PROMPT_WRONG: u8 = 2;

/// Whom to connect to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
	/// A 9-digit relay ID (rendezvous through the relay, direct path when it can be punched).
	Id(u32),
	/// A direct address (LAN / port-forwarded host), no relay involved.
	Addr(SocketAddr),
}

impl Target {
	/// Parse `"123 456 789"` / `"123456789"` / `"192.168.1.5"` / `"192.168.1.5:21118"`. A bare
	/// IP gets the default node port.
	pub fn parse(s: &str) -> Option<Self> {
		let s = s.trim();
		if let Ok(a) = s.parse::<SocketAddr>() {
			return Some(Target::Addr(a));
		}
		if let Ok(ip) = s.parse::<IpAddr>() {
			return Some(Target::Addr(SocketAddr::new(ip, DEFAULT_NODE_PORT)));
		}
		DeviceId::parse(s).map(|d| Target::Id(d.0))
	}

	/// A host name with or without its port (`"pc.example.com"`, `"pc.lan:21118"`): the name and the port (the
	/// default node port when none). `None` for IDs, IP addresses and anything that is not a name.
	pub fn host_name(s: &str) -> Option<(String, u16)> {
		let s = s.trim();
		if Target::parse(s).is_some() {
			return None;
		}
		let (name, port) = match s.rsplit_once(':') {
			Some((n, p)) => (n, p.parse::<u16>().ok().filter(|p| *p > 0)?),
			None => (s, DEFAULT_NODE_PORT),
		};
		let ok = !name.is_empty()
			&& name.len() <= 253
			&& name.chars().any(|c| c.is_ascii_alphabetic())
			&& name.split('.').all(|l| {
				!l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
			});
		ok.then(|| (name.to_ascii_lowercase(), port))
	}

	/// [`Target::parse`], and a host name looked up (IPv4 first). `None`: not a target, or the name does not resolve.
	pub async fn resolve(s: &str) -> Option<Self> {
		if let Some(t) = Target::parse(s) {
			return Some(t);
		}
		let (name, port) = Target::host_name(s)?;
		let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), port)).await.ok()?.collect();
		found.iter().copied().find(SocketAddr::is_ipv4).or_else(|| found.first().copied()).map(Target::Addr)
	}
}

/// What to ask the host for.
#[derive(Clone, Debug)]
pub struct ConnectParams {
	pub target: Target,
	/// The host's one-time or connect password; empty = none (unattended host, or a host whose
	/// user approves the request).
	pub password: String,
	/// The host's 2FA code, if it asks for one; empty = none.
	pub totp: String,
	/// Without a password: how long to wait for the person at the host to approve the
	/// request after the host answered "password needed". Zero = fail at once.
	pub approval_wait: Duration,
	/// The host's static public key, when known from an earlier connect (TOFU pin): a host
	/// that answers with another key is refused.
	pub expected_host_key: Option<[u8; 32]>,
	/// A live password prompt: when the host asks for a password the attempt keeps waiting (up to
	/// `approval_wait`; the host's user may allow it meanwhile), says so on the prompt and takes the
	/// password typed from it. `None`: the attempt ends with `PasswordRequired` / `WrongPassword`.
	pub prompt: Option<PasswordPrompt>,
	/// Notified: the attempt says goodbye to the host (its approval prompt closes) and ends with
	/// [`ClientError::Cancelled`].
	pub cancel: Option<std::sync::Arc<tokio::sync::Notify>>,
	/// Updated as the attempt goes (see [`ConnectProgress`]).
	pub progress: Option<std::sync::Arc<ConnectProgress>>,
	/// The codec to ask for; `None` = the host's best one that is in `decode`.
	pub codec: Option<Codec>,
	/// The codecs this client can decode, best first.
	pub decode: Vec<Codec>,
	/// Picture size and frame rate; 0 = the host's default.
	pub width: u32,
	pub height: u32,
	pub fps: u32,
	/// Fixed bitrate (kbit/s); 0 = automatic (the adaptive controller picks and moves it).
	pub bitrate_kbps: u32,
	/// Ceiling of the automatic bitrate (kbit/s); 0 = pulsar-core's rule for the picture.
	pub max_kbps: u32,
	/// Where the automatic bitrate starts when the host cannot be probed (kbit/s); 0 = the
	/// controller's cautious start. An app that remembers the last good rate passes 60 % of it.
	pub start_kbps: u32,
	/// Ask for the host's audio (48 kHz stereo).
	pub audio: bool,
	/// How the host should encode the audio: `Standard` / `High` = Opus (payload type 97, 10 ms
	/// packets), `Raw` = uncompressed L16 (payload type 98, 5 ms packets of big-endian signed
	/// 16-bit samples, left then right — for a client without an Opus decoder). `Raw` is only
	/// asked from a host that advertises `audio_raw`; from any other host the engine asks for
	/// `High` instead (`SessionInfo::audio_quality` says what was asked) and the packets are
	/// Opus — check `AudioFrame::payload_type`.
	pub audio_quality: AudioQuality,
	/// The sound's channels. Surround (5.1 / 7.1) is Opus only: with it, `Raw` is asked as `High`. A host
	/// whose output has fewer channels sends stereo anyway, and the request does not say which one came: a client
	/// asking for surround must cope with either (Opus mapping family 1 multistream, or a plain stereo packet).
	pub audio_layout: ChannelLayout,
	/// Game session (latency first) rather than remote desktop.
	pub game_mode: bool,
	/// Use reference-frame invalidation when the host offers it: after a loss the decoder is
	/// resumed at the host's tagged recovery frame instead of a keyframe. The decoder must
	/// cope with a frame whose reference list names pictures it never got.
	pub rfi: bool,
	/// Ask for forward error correction parity.
	pub fec: bool,
	/// Run pulsar-core's adaptive controller on the bitrate. Off = the bitrate stays where it
	/// started; loss repair still runs.
	pub adaptive: bool,
	/// Let the controller also step the resolution / frame rate down on a thin path (the host
	/// then restarts its encoder with a new size mid-stream). Off = only the bitrate moves.
	pub ladder: bool,
	/// Measure the path with the host's bandwidth probe before the stream starts (~1 s).
	pub probe: bool,
	/// Ask for real HDR10 when the host offers it.
	pub hdr10: bool,
	/// The host monitor to stream ([`StreamCaps::displays`] `idx`); 0 = the host's first.
	pub display: u32,
	/// Ask the host to switch that monitor to this size for the session (screen adaptation).
	pub adapt: Option<(u32, u32)>,
	/// Ask for the host's games (`SessionInfo::games`).
	pub list_games: bool,
	/// Start this game of the host's (a `GameInfo::id`) before the stream.
	pub launch: Option<String>,
	/// Limit for reaching the host (rendezvous + punch).
	pub connect_timeout: Duration,
	/// The decoder shows nothing until a keyframe after a loss (true for a hardware decoder
	/// fed through this engine's gate): keyframe requests then back off to 1 s at most
	/// instead of 4 s.
	pub freezes_until_keyframe: bool,
	/// "Only watch": the session starts sending the host no input ([`crate::Client::set_watch_only`] turns it
	/// off).
	pub watch_only: bool,
	/// Copying files and folders with the host. `None`: the file messages of a host reach the sink as
	/// [`ClientEvent::Data`], and a newer host finds this client unable to take folders.
	pub copies: Option<Copies>,
}

impl ConnectParams {
	/// Defaults for a game session to `target`: automatic codec (H.265 preferred), the host's
	/// default size, automatic bitrate, audio, FEC, RFI, the adaptive controller on the bitrate.
	pub fn new(target: Target) -> Self {
		Self {
			target,
			password: String::new(),
			totp: String::new(),
			approval_wait: Duration::ZERO,
			expected_host_key: None,
			prompt: None,
			cancel: None,
			progress: None,
			codec: None,
			decode: vec![Codec::H265, Codec::H264],
			width: 0,
			height: 0,
			fps: 0,
			bitrate_kbps: 0,
			max_kbps: 0,
			start_kbps: 0,
			audio: true,
			audio_quality: AudioQuality::Standard,
			audio_layout: ChannelLayout::Stereo,
			game_mode: true,
			rfi: true,
			fec: true,
			adaptive: true,
			ladder: false,
			probe: true,
			hdr10: false,
			display: 0,
			adapt: None,
			list_games: false,
			launch: None,
			connect_timeout: Duration::from_secs(20),
			freezes_until_keyframe: true,
			watch_only: false,
			copies: None,
		}
	}
}

/// One complete video access unit for the decoder.
#[derive(Clone, Debug)]
pub struct VideoFrame {
	/// H.264 / H.265: Annex-B, a 4-byte start code before every NAL. EVERY keyframe carries
	/// its parameter sets in front (SPS + PPS; VPS + SPS + PPS): the engine remembers the last
	/// ones the host sent and inserts them when a keyframe comes without.
	pub data: Vec<u8>,
	pub codec: Codec,
	/// 90 kHz timestamp on the host's capture clock.
	pub rtp_ts: u32,
	pub keyframe: bool,
	/// The host's reference-frame-invalidation recovery frame.
	pub recovery_point: bool,
	/// Frames between the previous delivered one and this one were dropped (loss, stream
	/// start, a new stream after a re-request): the decoder may want to flush. Unless
	/// `recovery_point` is set, such a frame is a keyframe (with its parameter sets).
	pub discontinuity: bool,
	/// When the engine handed the frame to the sink (its last packet had arrived by then).
	pub delivered_at: Instant,
}

/// One audio packet for the decoder, in play order (reordered packets are put back, lost
/// ones rebuilt from the host's parity where possible, before anything is delivered).
#[derive(Clone, Debug)]
pub struct AudioFrame {
	/// Payload type 97: one Opus packet (48 kHz stereo, normally 10 ms = 480 samples per
	/// channel). Payload type 98: uncompressed L16 — big-endian signed 16-bit samples, left
	/// then right, normally 5 ms = 240 samples per channel = 960 bytes.
	pub data: Vec<u8>,
	pub payload_type: u8,
	/// 48 kHz sample clock: the position of this packet's first sample.
	pub rtp_ts: u32,
	pub seq: u16,
	/// PACKETS lost for good right before this one. Opus: run the decoder's loss concealment
	/// that many times. L16: insert that many packets of silence — each as long as this one
	/// (`data.len()` bytes; 5 ms) — or, exactly, `rtp_ts` minus the end of the previous packet
	/// in samples. A stretch of more than 64 packets comes as `restart` instead.
	pub lost_before: u16,
	/// A new audio stream starts here (reset the decoder).
	pub restart: bool,
}

/// Why a session ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum EndReason {
	/// [`crate::Client::disconnect`] was called.
	Local,
	/// The host said goodbye (it kicked this client or went offline).
	HostBye,
	/// Nothing came from the host for 8 s.
	HostSilent,
	/// The session's transport closed.
	Closed,
	/// A send failed.
	Error(String),
}

/// Things a UI may want besides the media.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientEvent {
	/// The host's encode summary for a stats panel (`"H.265 · ps5 · 1920x1080 · 60fps · …"`).
	StreamLabel(String),
	/// The host reports a stream error (its capture failed, it is busy, …).
	HostError(String),
	/// A game's rumble command for the pad at `slot` (0–255 heavy / light motor; 0, 0 = stop).
	Rumble { slot: u8, large: u8, small: u8 },
	/// DualSense output state for the pad at `slot` (the 63 bytes after USB report id 0x02).
	Ds5Output { slot: u8, report: Vec<u8> },
	/// DualSense haptics for the pad at `slot`: one 10.667 ms frame, 32 stereo samples at 3 kHz, signed 8-bit
	/// (only from a host that was told `Ds5Caps { features.haptics }`).
	Ds5Haptics { slot: u8, frame: [u8; 64] },
	/// The host's pointer is captured by a game: send relative mouse motion while `true`.
	PointerLock(bool),
	/// The media path changed (`"direct"` / `"relay"`).
	Transport(&'static str),
	/// Any other side-channel message from the host (clipboard, chat, cursor, …).
	Data(DataMsg),
	/// The session is over. Nothing follows.
	Ended(EndReason),
}

/// Where the engine delivers. Called from the engine's receive task: return quickly (queue,
/// do not decode here).
pub trait MediaSink: Send + 'static {
	fn video(&mut self, frame: VideoFrame);
	fn audio(&mut self, frame: AudioFrame);
	fn event(&mut self, _event: ClientEvent) {}
}

/// What a session looks like after connect.
#[derive(Clone, Debug)]
pub struct SessionInfo {
	/// This client's relay ID (`None` when it could not register: direct connects still work).
	pub my_id: Option<u32>,
	/// The codec the stream was requested with.
	pub codec: Codec,
	/// `"direct"` or `"relay"` at connect time.
	pub transport: &'static str,
	/// The host's capability answer.
	pub host_caps: StreamCaps,
	/// The host's static public key (store it and pass it as `expected_host_key` next time).
	pub host_key: Option<[u8; 32]>,
	/// The stream runs with reference-frame invalidation.
	pub rfi: bool,
	/// The audio quality that was asked for (`Raw` only when the host advertises it).
	pub audio_quality: AudioQuality,
	/// The bandwidth probe's estimate (kbit/s), when it ran.
	pub probe_kbps: Option<u32>,
	/// An access key the relay issued after a password sign-in: keep it (per relay) and pass it
	/// as `ClientConfig::relay_key` next time instead of the password.
	pub relay_key: Option<String>,
	/// The host's games (id, title), when asked for.
	pub games: Vec<(String, String)>,
	/// Their cover images, in the same order, as the host sent them (a `data:` URL, an http URL, or empty).
	pub game_images: Vec<String>,
}

/// Counters and gauges of a session.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Stats {
	pub running: bool,
	/// Why it ended (`None` while running).
	pub ended: Option<EndReason>,
	/// `"direct"` / `"relay"` now.
	pub transport: String,
	pub codec: String,
	/// Access units delivered, and how many were keyframes.
	pub frames: u64,
	pub keyframes: u64,
	/// Bytes of the delivered access units.
	pub video_bytes: u64,
	/// Video RTP datagrams received (every copy).
	pub video_packets: u64,
	/// Audio packets delivered / reported lost.
	pub audio_packets: u64,
	pub audio_lost: u64,
	/// Frame rate and video bitrate over the last second.
	pub fps: f32,
	pub kbps: f32,
	/// Video packets written off (never repaired).
	pub lost_packets: u64,
	/// Post-repair loss of the last 2 s window (0..1).
	pub loss: f32,
	/// Packets rebuilt from FEC parity / got back by NACK retransmit.
	pub fec_recovered: u64,
	pub nack_recovered: u64,
	/// Sequence numbers NACKed (re-NACKs included).
	pub nacks_sent: u64,
	/// Keyframe requests (`MediaNack([0])`) and loss reports (`MediaRfi`) sent.
	pub keyframe_requests: u64,
	pub rfi_requests: u64,
	/// Holes the receiver gave up on / access units it dropped / stream restarts it saw.
	pub gaps: u64,
	pub frames_dropped: u64,
	pub restarts: u64,
	/// Latest and smoothed round-trip time, and its jitter (ms).
	pub rtt_ms: f32,
	pub rtt_avg_ms: f32,
	pub jitter_ms: f32,
	/// The controller's wire target and the encoder bitrate asked for (kbit/s).
	pub target_kbps: u32,
	pub encoder_kbps: u32,
	/// Stream requests sent (the first one included).
	pub stream_requests: u64,
	/// From `connect` being called / from the stream request to the first delivered frame (ms).
	pub time_to_first_frame_ms: Option<u64>,
	pub request_to_first_frame_ms: Option<u64>,
	pub uptime_ms: u64,
}

/// Why a connect failed.
#[derive(Debug)]
pub enum ClientError {
	/// The relay address is empty or does not resolve.
	BadRelay(String),
	/// The target is not a valid ID.
	BadTarget,
	/// The local socket could not be bound.
	Bind(std::io::Error),
	/// Registering with the relay or reaching the host failed.
	Connect(pulsar_core::ConnError),
	/// The host did not answer in time (connect or authentication).
	Timeout(&'static str),
	/// The host refused (wrong password, denied, locked out).
	Denied,
	/// The app cancelled the attempt ([`ConnectParams::cancel`]).
	Cancelled,
	/// The host wants a password and none was given.
	PasswordRequired,
	/// The password was not accepted.
	WrongPassword,
	/// The host wants a 2FA code and none was given / the code was wrong.
	TotpRequired,
	WrongTotp,
	/// The host runs a Pulsar too old for secure password authentication.
	HostOutdated,
	/// The host did not answer the capability query.
	NoCaps,
	/// The host offers no encrypted media path (`mos`): streaming is refused.
	NoEncryptedMedia,
	/// The host and this client have no codec in common.
	NoCodec,
}

impl std::fmt::Display for ClientError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			ClientError::BadRelay(r) => write!(f, "relay address \"{r}\" is not usable"),
			ClientError::BadTarget => write!(f, "the target is not a 9-digit ID or an address, or its name was not found"),
			ClientError::Bind(e) => write!(f, "could not bind the local socket: {e}"),
			ClientError::Connect(e) => write!(f, "{e}"),
			ClientError::Timeout(what) => write!(f, "timed out: {what}"),
			ClientError::Denied => write!(f, "the host refused the connection"),
			ClientError::Cancelled => write!(f, "the attempt was cancelled"),
			ClientError::PasswordRequired => write!(f, "the host requires a password"),
			ClientError::WrongPassword => write!(f, "the password was not accepted"),
			ClientError::TotpRequired => write!(f, "the host requires a two-factor code"),
			ClientError::WrongTotp => write!(f, "the two-factor code was not accepted"),
			ClientError::HostOutdated => write!(f, "the host is too old for secure password authentication"),
			ClientError::NoCaps => write!(f, "the host did not answer the capability query"),
			ClientError::NoEncryptedMedia => write!(f, "the host offers no encrypted media path"),
			ClientError::NoCodec => write!(f, "no video codec in common with the host"),
		}
	}
}

impl std::error::Error for ClientError {}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn targets_parse() {
		assert_eq!(Target::parse("123 456 789"), Some(Target::Id(123_456_789)));
		assert_eq!(Target::parse(" 123456789 "), Some(Target::Id(123_456_789)));
		assert_eq!(Target::parse("192.168.1.5"), Some(Target::Addr("192.168.1.5:21118".parse().unwrap())));
		assert_eq!(Target::parse("10.0.0.2:4000"), Some(Target::Addr("10.0.0.2:4000".parse().unwrap())));
		assert_eq!(Target::host_name("PC.example.com"), Some((String::from("pc.example.com"), DEFAULT_NODE_PORT)));
		assert_eq!(Target::host_name("gaming-pc.lan:4000"), Some((String::from("gaming-pc.lan"), 4000)));
		assert_eq!(Target::host_name("localhost"), Some((String::from("localhost"), DEFAULT_NODE_PORT)));
		assert_eq!(Target::host_name("10.0.0.2:4000"), None);
		assert_eq!(Target::host_name("123 456 789"), None);
		assert_eq!(Target::host_name("pc..lan"), None);
		assert_eq!(Target::host_name("pc.lan:0"), None);
		assert_eq!(Target::host_name("-pc.lan"), None);
		assert_eq!(Target::parse("12345"), None);
		assert_eq!(Target::parse("hello"), None);
	}
}
