//! Public data types: controller input, application state, settings and actions.

/// Canvas width in pixels.
pub const WIDTH: u32 = 1920;
/// Canvas height in pixels.
pub const HEIGHT: u32 = 1080;

/// Holding Options this long while streaming opens the in-stream menu. A shorter press is
/// passed on to the remote host (see [`crate::Ui::stream_pad`]).
pub const OPTIONS_HOLD_MS: u64 = 1000;
/// The hold indicator ("Hold for menu") appears after this long.
pub const OPTIONS_HINT_MS: u64 = 250;
/// Length of the Options press that is replayed to the remote host after a short press.
pub const OPTIONS_TAP_MS: u64 = 100;
/// Holding Cross this long on a saved host opens its menu (the same as Options), so that
/// the menu is reachable with the D-pad and Cross alone. A shorter press connects.
pub const LONG_PRESS_MS: u64 = 600;
/// First repeat of a held direction (D-pad or left stick).
pub const REPEAT_INITIAL_MS: u64 = 350;
/// Following repeats of a held direction.
pub const REPEAT_INTERVAL_MS: u64 = 90;
/// Duration of the focus glide between two elements.
pub const FOCUS_ANIM_MS: u64 = 120;
/// Left-stick deflection (of 127) that counts as a direction.
pub const STICK_THRESHOLD: i8 = 64;
/// Analog trigger value (of 255) that counts as L2 / R2 pressed.
pub const TRIGGER_THRESHOLD: u8 = 96;
/// Digits in a Pulsar ID.
pub const ID_DIGITS: usize = 9;
/// Digits in a two-factor code.
pub const PIN_DIGITS: usize = 6;

/// Button bits of [`PadState::buttons`]. The values are the ones the console's pad
/// library reports, so the mask can be passed through unchanged.
pub mod buttons {
	pub const L3: u32 = 0x0000_0002;
	pub const R3: u32 = 0x0000_0004;
	pub const OPTIONS: u32 = 0x0000_0008;
	pub const UP: u32 = 0x0000_0010;
	pub const RIGHT: u32 = 0x0000_0020;
	pub const DOWN: u32 = 0x0000_0040;
	pub const LEFT: u32 = 0x0000_0080;
	pub const L2: u32 = 0x0000_0100;
	pub const R2: u32 = 0x0000_0200;
	pub const L1: u32 = 0x0000_0400;
	pub const R1: u32 = 0x0000_0800;
	pub const TRIANGLE: u32 = 0x0000_1000;
	pub const CIRCLE: u32 = 0x0000_2000;
	pub const CROSS: u32 = 0x0000_4000;
	pub const SQUARE: u32 = 0x0000_8000;
	pub const TOUCHPAD: u32 = 0x0010_0000;
	/// Set by the console while a system overlay owns the input; such a sample is treated
	/// as all-released.
	pub const INTERCEPTED: u32 = 0x8000_0000;
}

/// A changed rectangle of the framebuffer, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
	pub x: u32,
	pub y: u32,
	pub w: u32,
	pub h: u32,
}

/// One controller sample.
///
/// Sticks are centred: `0` is rest, negative `lx` is left, negative `ly` is **up** (the
/// console reports 0..=255 with 128 at rest and up = 0; subtract 128). `l2` / `r2` are the
/// analog trigger values; a trigger counts as pressed when its button bit is set or its
/// value passes [`TRIGGER_THRESHOLD`]. A sample with `connected == false` or with
/// [`buttons::INTERCEPTED`] set releases everything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadState {
	pub buttons: u32,
	pub lx: i8,
	pub ly: i8,
	pub rx: i8,
	pub ry: i8,
	pub l2: u8,
	pub r2: u8,
	pub connected: bool,
}

/// A key of a real (USB or remote) keyboard that edits text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKey {
	Char(char),
	Backspace,
	Enter,
}

/// Which layer the caller shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
	/// The UI is opaque and fills the screen (alpha is 255 everywhere).
	Ui,
	/// The stream is visible and the UI framebuffer is blended over it (straight alpha,
	/// alpha 0 = the stream shows through).
	StreamWithOverlay,
	/// The stream alone. `render` returns no rectangles and does not touch the framebuffer.
	StreamOnly,
}

/// What is in front of the user, for diagnostics and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
	Home,
	EnterId,
	Settings,
	/// A confirm dialog or the host menu.
	Dialog,
	/// The value list of a setting.
	Picker,
	/// Settings › About › Open source licences.
	Licenses,
	/// The list of files being copied.
	Copies,
	/// The on-screen keyboard for a setting or a rename.
	Keyboard,
	/// "Allow this device?" while hosting.
	Incoming,
	/// The two-factor setup: QR code and key.
	TwoFactor,
	/// An update offer or its progress, or a relay that asks for a password.
	Notice,
	/// Connecting, checking a password, or waiting for approval.
	Connecting,
	/// The on-screen keyboard for the connect password.
	Password,
	/// The keypad for the two-factor code.
	Pin,
	Failed,
	Ended,
	/// Streaming, menu closed.
	Stream,
	/// Streaming, menu open.
	StreamMenu,
	/// Split screen set-up: the screens, their devices, the controllers.
	Split,
}

/// Something the user asked for. The UI never performs I/O itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
	/// Connect to a host by its 9-digit Pulsar ID (digits only, no spaces).
	Connect {
		id: String,
		password: Option<String>,
		save: bool,
	},
	/// Stop a connection attempt (connecting, password / code prompt, waiting for approval).
	CancelConnect,
	/// End the running stream.
	Disconnect,
	/// The controller's microphone to the streamed host, or not (off at every session start).
	SetMic(bool),
	/// "Only watch" for the session the stream menu works on: no input goes to its host while on (what was held
	/// down is let go first). Starts as Settings › Controller › Only watch when I connect.
	SetWatchOnly(bool),
	/// Ask the streamed host to pair with this console.
	PairHost,
	/// Ask the streamed host to forget this console.
	UnpairHost,
	/// The password typed for `ClientState::NeedPassword`.
	SubmitPassword(String),
	/// The two-factor code typed for `ClientState::NeedPin`.
	SubmitPin(String),
	HostStart,
	HostStop,
	/// Answer to `HostState::Running { incoming: Some(..) }`: the id of the request that was on screen.
	AllowIncoming(u32),
	/// Let it in to watch: its controller does nothing here. Not offered for a pairing request.
	AllowIncomingViewOnly(u32),
	DenyIncoming(u32),
	SetSetting(SettingChange),
	/// A split screen's stream menu changed a setting of its own session only (`AppState::session_settings`).
	SessionSetting(SettingChange),
	ForgetHost {
		id: String,
	},
	RenameHost {
		id: String,
		name: String,
	},
	/// Give a blocked paired device (its key) its controls back.
	GiveBackPaired {
		key: String,
	},
	/// Stop trusting one device that paired with this console's host (its key), or all of them
	/// (`None`).
	ForgetPaired {
		key: Option<String>,
	},
	/// Turn the host's two-factor code on: the app mints a secret and shows it in
	/// [`AppState::totp_setup`].
	TotpBegin,
	/// The first code from the authenticator app, for the secret in [`AppState::totp_setup`].
	TotpConfirm(String),
	/// Leave the setup; the secret is dropped.
	TotpCancel,
	/// Download and install the update in [`AppState::update`].
	UpdateStart,
	/// Stop the download (or leave a failed update).
	UpdateCancel,
	/// Sign in to a relay that asks for a password (and perhaps a two-factor code). Used once:
	/// the relay hands out a key that is kept instead.
	RelaySignIn {
		password: String,
		code: Option<String>,
	},
	/// Keep a host seen on the network among the saved ones.
	SaveHost {
		id: String,
		name: String,
	},
	/// A saved host's tile: icon and colour (index below [`HOST_COLORS`]).
	SetHostLook {
		id: String,
		icon: HostIcon,
		color: u8,
	},
	/// A short rumble on this controller (Settings › Controller).
	TestVibration,
	/// Stream another host monitor (applied with [`Action::RestartStream`]).
	SetDisplay(usize),
	/// Start the stream again with the settings changed in the stream menu.
	RestartStream,
	/// Start one of the host's games (its id) and stream again.
	LaunchGame(String),
	/// Split screen: a second host (ID or address) in a second pane, for a second player's controller.
	StartSplit {
		id: String,
		layout: u8,
	},
	/// Split screen: side by side (1) or one above the other (2).
	SetSplitLayout(u8),
	/// Split screen ends: the second pane's session goes.
	StopSplit,
	/// Split screen set-up opens with a layout (1 side by side, 2 stacked, 3 two by two).
	SplitOpen {
		layout: u8,
	},
	/// A device for one of the other screens (1..=3; screen 0 is the main session's `Connect`).
	SplitPane {
		pane: u8,
		id: String,
	},
	/// One of the other screens' sessions ends.
	SplitStopPane(u8),
	/// The password for a screen whose host asks for one (its attempt waits for it).
	SplitPassword {
		pane: u8,
		password: String,
	},
	/// A player's controller shows itself: it rumbles and its chip pulses on the set-up screen.
	SplitHighlight(u8),
	/// A player's controller goes to the next / previous screen.
	SplitMovePlayer {
		player: u8,
		forward: bool,
	},
	/// Split screen from the home screen: connect to the first device, then the others into the next panes.
	StartSplitSession {
		ids: Vec<String>,
		layout: u8,
	},
	/// A chat message to the host.
	SendChat(String),
	/// Hosting: a chat message to the connected device.
	HostSendChat(String),
	/// Hosting: take the connected device's controls away (it keeps watching), or give them back.
	HostBlock(bool),
	/// Hosting: the same for a device that watches the shared stream (`HostWatcher::id`).
	HostBlockSession { id: u64, blocked: bool },
	/// Hosting: disconnect the connected device.
	HostKick,
	/// Something for one of [`AppState::copies`].
	Copy { key: u64, what: CopyAction },
	/// Hosting: a new one-time password.
	HostNewPassword,
	/// The notice about wrong two-factor codes was closed ([`AppState::wrong_codes`]).
	WrongCodesSeen,
	/// Text for the host's clipboard.
	SendClipboard(String),
	/// Look for an update now (Settings › Updates).
	UpdateCheckNow,
	/// A saved host's password (`None` = forget it).
	SetHostPassword {
		id: String,
		password: Option<String>,
	},
	/// A saved host is a favourite (first on the home screen) or not.
	SetFavorite {
		id: String,
		on: bool,
	},
	/// This console's name for other devices (empty = from the profile again).
	RenameConsole(String),
	/// Close the app; `stop_host`: the host (this console's sharing, its connections) stops too.
	Exit { stop_host: bool },
}

/// One variant per setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingChange {
	Codec(CodecPref),
	Resolution(Resolution),
	Fps(FpsPref),
	/// 0 = automatic, else 2..=150.
	BitrateMbps(u32),
	Audio(bool),
	ShowStats(bool),
	/// Ask hosts for HDR10 (10-bit BT.2020 / PQ) when they offer it.
	Hdr(bool),
	/// A short sound when the focus moves, on Cross and on Circle.
	MenuSounds(bool),
	/// A short pulse on the controller for the same.
	MenuVibration(bool),
	/// How strong those pulses are: 0 light, 1 medium, 2 strong.
	MenuVibrationStrength(u8),
	/// How often updates are looked for (see [`UpdateCheck`]).
	UpdateCheck(UpdateCheck),
	/// A found update installs on its own (when nothing streams).
	UpdateAuto(bool),
	/// How connections are made (see [`NetMode`]).
	NetMode(NetMode),
	Quality(QualityPref),
	Fit(FitMode),
	FramePacing(PacingMode),
	Upscale(bool),
	Sharpness(u8),
	HdrBrightness(u8),
	/// What the host sees this controller as.
	PadEmulation(PadEmulation),
	/// Rumble strength: 0 off, 1 weak, 2 medium, 3 strong.
	Vibration(u8),
	Ds5Triggers(bool),
	Ds5Haptics(bool),
	/// HD haptics and triggers pause while the link loses packets.
	Ds5Degrade(bool),
	/// The USB mouse's speed: an index into [`MOUSE_SPEEDS`].
	MouseSpeed(u8),
	/// The touchpad moves the host's pointer (when the host has no DualSense for it).
	TouchpadMouse(bool),
	/// The host switches its monitor to this console's screen size for the session.
	ScreenAdapt(bool),
	/// The stream menu's stats with jitter, encode time and repairs.
	StatsDetail(bool),
	/// Hosting: the highest bitrate sent (Mbit/s; 0 = automatic).
	HostMaxMbps(u32),
	/// Hosting: send this console's sound.
	HostAudio(bool),
	/// A saved host to connect to when the app starts (empty = none).
	Autoconnect(String),
	/// The bitrate follows the link.
	Adaptive(bool),
	/// On a weak link the resolution and frame rate step down too.
	Ladder(bool),
	/// Measure the link before the stream starts.
	Probe(bool),
	AudioQuality(AudioPref),
	/// Ask hosts for 5.1 / 7.1 sound.
	Surround(SurroundPref),
	/// Ask the router to open a port (UPnP / NAT-PMP) for direct connections.
	PortMapping(bool),
	/// The host's UDP port (0 = any).
	LocalPort(u16),
	/// Run a relay on this console for the devices on this network.
	LocalRelay(bool),
	HostAutostart(bool),
	HostUnattended(bool),
	HostOneTime(bool),
	/// New connections start without control: their input is dropped until it is given in the host tools.
	HostStartViewOnly(bool),
	/// A session this console starts sends the host no input until "Only watch" is turned off in the stream menu.
	WatchOnly(bool),
	/// `None` clears the password.
	HostPassword(Option<String>),
	/// The relay address as typed (`host` or `host:port`); never empty.
	Relay(String),
	/// Turn the host's two-factor code off (it is turned on through [`Action::TotpBegin`]).
	HostTotpOff,
	/// The language of the UI.
	Language(Language),
}

/// The language of the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
	/// Follow the console's system language ([`AppState::system_language`]).
	#[default]
	Auto,
	English,
	Turkish,
	Russian,
	Kazakh,
}

impl Language {
	/// The language to show: `self`, or `system` for [`Language::Auto`] (English when that
	/// is `Auto` too).
	pub fn resolve(self, system: Language) -> Language {
		match self {
			Language::Auto => match system {
				Language::Auto => Language::English,
				l => l,
			},
			l => l,
		}
	}
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CodecPref {
	#[default]
	Auto,
	H265,
	H264,
}

/// Settings › HDR brightness: the gain (percent of the light sent) per option.
pub const HDR_GAINS: [u16; 5] = [100, 125, 150, 200, 300];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Resolution {
	#[default]
	Auto,
	P720,
	P1080,
	P1440,
	P2160,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FpsPref {
	#[default]
	Auto,
	F30,
	F60,
	F90,
	F120,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
	pub codec: CodecPref,
	pub resolution: Resolution,
	pub fps: FpsPref,
	/// 0 = automatic, else 2..=150.
	pub bitrate_mbps: u32,
	pub audio: bool,
	/// Show the stats strip while streaming.
	pub show_stats: bool,
	/// Ask for HDR10 from hosts that offer it (the console's output must be set to HDR).
	pub hdr: bool,
	/// Menu sounds and controller pulses in the app's UI.
	pub menu_sounds: bool,
	pub menu_vibration: bool,
	/// 0 light, 1 medium, 2 strong.
	pub menu_vibration_strength: u8,
	pub update_check: UpdateCheck,
	pub update_auto: bool,
	pub quality: QualityPref,
	pub fit: FitMode,
	/// Pictures shown one per refresh, in order (a frame more delay, less judder); with VRR the TV follows the
	/// stream's own rate.
	pub frame_pacing: PacingMode,
	/// FSR 1 upscaling (GPU) for a stream smaller than its place on the screen.
	pub upscale: bool,
	/// FSR sharpening: 0 strong, 1 medium, 2 light.
	pub sharpness: u8,
	/// An HDR stream's brightness on the TV: index into [`HDR_GAINS`] (0 = as sent).
	pub hdr_brightness: u8,
	pub pad_emulation: PadEmulation,
	/// 0 off, 1 weak, 2 medium, 3 strong.
	pub vibration: u8,
	pub ds5_triggers: bool,
	pub ds5_haptics: bool,
	pub ds5_degrade: bool,
	/// Index into [`MOUSE_SPEEDS`].
	pub mouse_speed: u8,
	pub touchpad_mouse: bool,
	/// Only watch when I connect: a new session sends its host no input until turned off in the stream menu.
	pub watch_only: bool,
	pub screen_adapt: bool,
	pub stats_detail: bool,
	pub host_max_mbps: u32,
	pub host_audio: bool,
	/// A saved host's ID to connect to when the app starts; empty = none.
	pub autoconnect: String,
	pub adaptive: bool,
	pub ladder: bool,
	pub probe: bool,
	pub audio_quality: AudioPref,
	/// 5.1 / 7.1 sound from hosts that can send it.
	pub surround: SurroundPref,
	pub net_mode: NetMode,
	pub port_mapping: bool,
	/// 0 = any free port.
	pub local_port: u16,
	pub local_relay: bool,
	/// Start hosting when the app starts.
	pub host_autostart: bool,
	/// Unattended access: no approval and no password.
	pub host_unattended: bool,
	/// Fixed connect password (not used with unattended access).
	pub host_password: Option<String>,
	/// A one-time password is made for each connection (off only with a fixed password; not used with unattended
	/// access).
	pub host_one_time: bool,
	/// Start new connections without control (their input is dropped until it is given in the host tools).
	pub host_start_view_only: bool,
	/// Relay address, `host:port`.
	pub relay: String,
	/// Devices that connect must also send the code of an authenticator app.
	pub host_totp: bool,
	/// This console holds a key of the relay (it signed in there).
	pub relay_signed_in: bool,
	/// The language of the UI; `Auto` follows [`AppState::system_language`].
	pub language: Language,
}

impl Default for Settings {
	fn default() -> Self {
		Settings {
			codec: CodecPref::Auto,
			resolution: Resolution::Auto,
			fps: FpsPref::Auto,
			bitrate_mbps: 0,
			audio: true,
			show_stats: false,
			hdr: false,
			menu_sounds: true,
			menu_vibration: true,
			menu_vibration_strength: 1,
			update_check: UpdateCheck::Daily,
			update_auto: false,
			quality: QualityPref::Auto,
			fit: FitMode::Fit,
			frame_pacing: PacingMode::Off,
			upscale: true,
			sharpness: 1,
			hdr_brightness: 0,
			pad_emulation: PadEmulation::Auto,
			vibration: 3,
			ds5_triggers: true,
			ds5_haptics: true,
			ds5_degrade: true,
			mouse_speed: 3,
			touchpad_mouse: true,
			watch_only: false,
			screen_adapt: false,
			stats_detail: false,
			host_max_mbps: 0,
			host_audio: true,
			autoconnect: String::new(),
			adaptive: true,
			ladder: false,
			probe: true,
			audio_quality: AudioPref::Auto,
			surround: SurroundPref::Off,
			net_mode: NetMode::Auto,
			port_mapping: true,
			local_port: 0,
			local_relay: false,
			host_autostart: false,
			host_unattended: false,
			host_password: None,
			host_one_time: true,
			host_start_view_only: false,
			relay: String::from("relay.pulsardesk.com:21116"),
			host_totp: false,
			relay_signed_in: false,
			language: Language::Auto,
		}
	}
}

/// A client connected to this console while it hosts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostSession {
	/// The host's session id: another connection has another one, also of the same device.
	pub id: u64,
	pub peer: String,
	pub codec: String,
	pub width: u32,
	pub height: u32,
	pub fps: u32,
	pub kbps: u32,
	pub rtt_ms: u32,
	/// Let in to watch only.
	pub view_only: bool,
	/// Its controls are taken away for now (it keeps watching).
	pub blocked: bool,
	/// More devices watching the same stream.
	pub watchers: u32,
	/// Those devices, oldest first (each can be given or denied the controls).
	pub watching: Vec<HostWatcher>,
}

/// A device that watches the stream another one runs (a shared stream), as the host tools list it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostWatcher {
	/// The host's session id.
	pub id: u64,
	pub peer: String,
	/// Its controls are blocked (it only watches).
	pub blocked: bool,
}

/// A device that waits for Allow / Deny.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IncomingRequest {
	/// Another request has another id, also one of the same device.
	pub id: u32,
	/// The device's name or ID.
	pub peer: String,
	/// It asks to pair (connect without a password from now on), not to connect.
	pub pair: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HostState {
	#[default]
	Stopped,
	Starting,
	Running {
		/// This console's 9-digit ID once it is registered with the relay.
		id: Option<String>,
		name: String,
		relay_ok: bool,
		session: Option<HostSession>,
		/// One-time password to show next to the ID (attended access), if any.
		otp: Option<String>,
		/// The device that waits for the operator's Allow / Deny, if any.
		incoming: Option<IncomingRequest>,
		/// `ip:port` on the local network (devices there can connect by it), when known.
		address: Option<String>,
	},
	Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamStats {
	pub codec: String,
	pub width: u32,
	pub height: u32,
	pub fps: f32,
	pub kbps: u32,
	pub rtt_ms: u32,
	pub loss_pct: f32,
	pub decode_ms: f32,
	/// End-to-end latency estimate, when the host reports one.
	pub latency_ms: Option<f32>,
	pub relayed: bool,
	pub hdr: bool,
	/// The host can stream HDR10 (it advertised it); false: asking for HDR changes nothing.
	pub hdr_offered: bool,
	/// Pairing with the host this session goes to.
	pub pair: PairStatus,
	/// The controller's microphone goes to the host.
	pub mic: bool,
	/// "Only watch" is on for the session the stream menu works on: its host gets no input.
	pub watch: bool,
	/// The host's monitors ("name · w×h") and the one streamed (index into the list).
	pub displays: Vec<String>,
	pub display: usize,
	/// The host's games (id, title).
	pub games: Vec<(String, String)>,
	/// Their covers (16:9), in the same order; `None` (or missing): the game's initials are shown.
	pub covers: Vec<Option<Picture>>,
	/// Split screen: the layout (0 off, 1 side by side, 2 one above the other) and the second pane's host and state.
	pub split: u8,
	pub split_peer: String,
	pub split_state: String,
	/// Round-trip jitter and the host's encode time (ms).
	pub jitter_ms: f32,
	pub encode_ms: Option<f32>,
	/// Packets rebuilt from parity / resent.
	pub repaired: u64,
}

/// One chat message of the session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatLine {
	/// Sent from this console (else from the host).
	pub mine: bool,
	pub text: String,
}

/// Pairing with the streamed host (it then lets this console in without a password).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PairStatus {
	#[default]
	Unpaired,
	/// Asked; the host (or the person at it) decides.
	Asking,
	Paired,
	/// The host said no, or cannot pair (why, for the menu).
	Refused(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum ClientState {
	#[default]
	Idle,
	Connecting {
		id: String,
	},
	NeedPassword {
		id: String,
		wrong: bool,
	},
	/// The host asks for a two-factor code.
	NeedPin {
		id: String,
		wrong: bool,
	},
	WaitingApproval {
		id: String,
	},
	Streaming(StreamStats),
	Ended {
		reason: String,
	},
	Failed {
		reason: String,
	},
}

/// The connecting screen's real milestones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConnectSteps {
	/// The host was reached: `Some(true)` through the relay, `Some(false)` directly.
	pub reached: Option<bool>,
	/// Authorized (password / approval passed).
	pub authorized: bool,
	/// The bandwidth probe's result (kbps, at least), once there is one.
	pub probe: Option<(u32, bool)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedHost {
	pub id: String,
	pub name: String,
	/// Unix time of the last connection, 0 = never.
	pub last_used_unix: u64,
	/// `None` = unknown.
	pub online: Option<bool>,
	/// The tile's icon and colour.
	pub icon: HostIcon,
	pub color: u8,
	/// Shown first, with a star.
	pub favorite: bool,
	/// Sent when connecting, so the host does not ask (kept on this console).
	pub password: Option<String>,
}

/// A host seen on the local network.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanHost {
	pub id: String,
	pub name: String,
	/// `ip:port` it announced from.
	pub address: String,
}

/// Mouse speeds (× the mouse's own movement), Settings › Controller.
pub const MOUSE_SPEEDS: [f32; 7] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

/// What the host sees the console's controller as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PadEmulation {
	/// A DualSense where the host has one (touchpad, motion, triggers, haptics), else a gamepad.
	#[default]
	Auto,
	Xbox,
	DualShock4,
}

impl PadEmulation {
	pub const ALL: [PadEmulation; 3] = [PadEmulation::Auto, PadEmulation::Xbox, PadEmulation::DualShock4];

	pub fn key(self) -> &'static str {
		match self {
			PadEmulation::Auto => "auto",
			PadEmulation::Xbox => "xbox",
			PadEmulation::DualShock4 => "ds4",
		}
	}

	pub fn from_key(key: &str) -> PadEmulation {
		PadEmulation::ALL.into_iter().find(|p| p.key() == key).unwrap_or_default()
	}
}

/// How a picture of another shape than the TV fills it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FitMode {
	/// Whole, with black bars.
	#[default]
	Fit,
	/// Stretched to the whole screen.
	Stretch,
	/// Filling the screen; the overhang is cut off.
	Fill,
}

impl FitMode {
	pub const ALL: [FitMode; 3] = [FitMode::Fit, FitMode::Stretch, FitMode::Fill];

	pub fn key(self) -> &'static str {
		match self {
			FitMode::Fit => "fit",
			FitMode::Stretch => "stretch",
			FitMode::Fill => "fill",
		}
	}

	pub fn from_key(key: &str) -> FitMode {
		FitMode::ALL.into_iter().find(|q| q.key() == key).unwrap_or_default()
	}

	/// The title's FIT message value.
	pub fn wire(self) -> u8 {
		match self {
			FitMode::Stretch => 0,
			FitMode::Fit => 1,
			FitMode::Fill => 2,
		}
	}
}

/// What the stream favours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QualityPref {
	/// Low delay for games (the console's use).
	#[default]
	Auto,
	/// A sharper picture with a little more delay (remote desktop work).
	Quality,
	/// The lowest delay.
	Speed,
}

impl QualityPref {
	pub const ALL: [QualityPref; 3] = [QualityPref::Auto, QualityPref::Quality, QualityPref::Speed];

	pub fn key(self) -> &'static str {
		match self {
			QualityPref::Auto => "auto",
			QualityPref::Quality => "quality",
			QualityPref::Speed => "speed",
		}
	}

	pub fn from_key(key: &str) -> QualityPref {
		QualityPref::ALL.into_iter().find(|q| q.key() == key).unwrap_or_default()
	}
}

/// How the host's sound is sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioPref {
	/// Uncompressed when the host can, else Opus 320k.
	#[default]
	Auto,
	/// Opus 128 kbit/s.
	Standard,
	/// Opus 320 kbit/s.
	High,
	/// Uncompressed (about 1.5 Mbit/s).
	Raw,
}

impl AudioPref {
	pub const ALL: [AudioPref; 4] = [AudioPref::Auto, AudioPref::Standard, AudioPref::High, AudioPref::Raw];

	pub fn key(self) -> &'static str {
		match self {
			AudioPref::Auto => "auto",
			AudioPref::Standard => "standard",
			AudioPref::High => "high",
			AudioPref::Raw => "raw",
		}
	}

	pub fn from_key(key: &str) -> AudioPref {
		AudioPref::ALL.into_iter().find(|a| a.key() == key).unwrap_or_default()
	}
}

/// How many sound channels are asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SurroundPref {
	/// Stereo.
	#[default]
	Off,
	/// 5.1 (6 channels).
	S51,
	/// 7.1 (8 channels).
	S71,
}

impl SurroundPref {
	pub const ALL: [SurroundPref; 3] = [SurroundPref::Off, SurroundPref::S51, SurroundPref::S71];

	pub fn key(self) -> &'static str {
		match self {
			SurroundPref::Off => "off",
			SurroundPref::S51 => "5.1",
			SurroundPref::S71 => "7.1",
		}
	}

	pub fn from_key(key: &str) -> SurroundPref {
		SurroundPref::ALL.into_iter().find(|a| a.key() == key).unwrap_or_default()
	}
}

/// How decoded pictures reach the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PacingMode {
	/// The newest picture at each refresh (older ones are skipped).
	#[default]
	Off,
	/// One picture per refresh, in the order they came (a frame more delay, less judder).
	Paced,
	/// Paced, and the TV's refresh follows the pictures (variable refresh rate, needs a VRR TV).
	PacedVrr,
}

impl PacingMode {
	pub const ALL: [PacingMode; 3] = [PacingMode::Off, PacingMode::Paced, PacingMode::PacedVrr];

	pub fn key(self) -> &'static str {
		match self {
			PacingMode::Off => "off",
			PacingMode::Paced => "paced",
			PacingMode::PacedVrr => "paced-vrr",
		}
	}

	pub fn from_key(key: &str) -> PacingMode {
		PacingMode::ALL.into_iter().find(|a| a.key() == key).unwrap_or_default()
	}

	/// The terminal protocol's PACING byte (0 off, 1 paced, 2 paced with VRR).
	pub fn wire(self) -> u8 {
		match self {
			PacingMode::Off => 0,
			PacingMode::Paced => 1,
			PacingMode::PacedVrr => 2,
		}
	}
}

/// How connections are made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetMode {
	/// Direct when it can, else through the relay.
	#[default]
	Auto,
	P2pOnly,
	RelayOnly,
}

impl NetMode {
	pub const ALL: [NetMode; 3] = [NetMode::Auto, NetMode::P2pOnly, NetMode::RelayOnly];

	pub fn key(self) -> &'static str {
		match self {
			NetMode::Auto => "auto",
			NetMode::P2pOnly => "p2p-only",
			NetMode::RelayOnly => "relay-only",
		}
	}

	pub fn from_key(key: &str) -> NetMode {
		NetMode::ALL.into_iter().find(|m| m.key() == key).unwrap_or_default()
	}
}

/// The relay this console runs for its network (Settings › Network).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LocalRelay {
	#[default]
	Off,
	Starting,
	/// Running; the address other devices on this network type as their relay.
	On(String),
	Failed(String),
}

/// When the app looks for a new version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateCheck {
	/// Never (Settings › Updates › Check now still works).
	Off,
	/// Once, when the app starts.
	AtStart,
	/// At start, then every 6 hours.
	Every6h,
	#[default]
	Daily,
	Weekly,
}

impl UpdateCheck {
	pub const ALL: [UpdateCheck; 5] = [UpdateCheck::Off, UpdateCheck::AtStart, UpdateCheck::Every6h, UpdateCheck::Daily, UpdateCheck::Weekly];

	/// Seconds between checks after the one at start (`None` = no more).
	pub fn every_secs(self) -> Option<u64> {
		match self {
			UpdateCheck::Off | UpdateCheck::AtStart => None,
			UpdateCheck::Every6h => Some(6 * 3600),
			UpdateCheck::Daily => Some(24 * 3600),
			UpdateCheck::Weekly => Some(7 * 24 * 3600),
		}
	}

	pub fn key(self) -> &'static str {
		match self {
			UpdateCheck::Off => "off",
			UpdateCheck::AtStart => "start",
			UpdateCheck::Every6h => "6h",
			UpdateCheck::Daily => "daily",
			UpdateCheck::Weekly => "weekly",
		}
	}

	pub fn from_key(key: &str) -> UpdateCheck {
		UpdateCheck::ALL.into_iter().find(|c| c.key() == key).unwrap_or_default()
	}
}

/// What a saved host's card shows in its tile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostIcon {
	/// The first letter of its name.
	#[default]
	Letter,
	Pc,
	Laptop,
	Console,
	Tv,
	Phone,
	Gamepad,
}

impl HostIcon {
	pub const ALL: [HostIcon; 7] =
		[HostIcon::Letter, HostIcon::Pc, HostIcon::Laptop, HostIcon::Console, HostIcon::Tv, HostIcon::Phone, HostIcon::Gamepad];

	/// The word kept in the app's file.
	pub fn key(self) -> &'static str {
		match self {
			HostIcon::Letter => "letter",
			HostIcon::Pc => "pc",
			HostIcon::Laptop => "laptop",
			HostIcon::Console => "console",
			HostIcon::Tv => "tv",
			HostIcon::Phone => "phone",
			HostIcon::Gamepad => "gamepad",
		}
	}

	pub fn from_key(key: &str) -> HostIcon {
		HostIcon::ALL.into_iter().find(|i| i.key() == key).unwrap_or_default()
	}
}

/// The colours a saved host's tile can have (index into this list; 0 = the accent).
pub const HOST_COLORS: usize = 6;

/// The relay's round trip at one check (Unix seconds; `None` = no answer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelayProbe {
	pub at_unix: u64,
	pub ms: Option<u32>,
}

/// What the rest of the app is doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppState {
	pub host: HostState,
	pub client: ClientState,
	/// How far the connection attempt got (the connecting screen's steps).
	pub connect_steps: ConnectSteps,
	pub saved: Vec<SavedHost>,
	pub discovered: Vec<LanHost>,
	pub settings: Settings,
	pub app_version: String,
	pub console_name: String,
	/// Wall-clock time (Unix seconds) for "last used" labels; 0 = unknown, the labels are
	/// left out.
	pub now_unix: u64,
	/// The devices paired with this console's host (they connect without a password), the one
	/// seen last first.
	pub paired: Vec<PairedDevice>,
	/// The two-factor setup in progress, if any.
	pub totp_setup: Option<TotpSetup>,
	/// The console's system language as the UI knows it (`English` or `Turkish`; any other
	/// system language is `English`). Used while [`Settings::language`] is `Auto`.
	pub system_language: Language,
	/// Whether the relay answers, and how fast (checked every 20 s and when it changes).
	pub relay_health: RelayHealth,
	/// A newer Pulsar for this console, and how far its installation got.
	pub update: UpdateState,
	/// The relay asks for a password (shown once per relay until the user signs in or says later).
	pub relay_ask: Option<RelayAsk>,
	/// Why the relay does not register this console's host just now. It is tried again.
	pub relay_trouble: Option<RelayTrouble>,
	/// Wrong two-factor codes sent to this console's host within a day, while the user should be told; 0: nothing.
	pub wrong_codes: usize,
	/// The relay checks of the last minutes, oldest first (for the relay details).
	pub relay_history: Vec<RelayProbe>,
	pub local_relay: LocalRelay,
	/// The session's chat, oldest first.
	pub chat: Vec<ChatLine>,
	/// Files the host sent this session (saved under the app's folder).
	pub received: Received,
	/// While hosting: the chat with the connected device, and the files it sent.
	pub host_chat: Vec<ChatLine>,
	pub host_received: Received,
	/// Files and folders on their way, and the last ones that ended: newest first.
	pub copies: std::sync::Arc<Vec<FileCopy>>,
	/// The folder received files are saved in, as shown.
	pub received_dir: String,
	/// Split screen (layout 0: off).
	pub split: SplitInfo,
	/// On a split screen: the settings of the session the stream menu works on (the screen controller 1 plays);
	/// its picture settings are that session's own. `None` without a split screen.
	pub session_settings: Option<Settings>,
	/// The pictures hosts sent of themselves, by device ID (shown on their cards).
	pub avatars: Vec<(String, Avatar)>,
	/// The picture of the console user the app runs for (the header shows it).
	pub user_avatar: Option<Avatar>,
	/// The TV output's refresh rate in Hz (0: not known).
	pub refresh_hz: u32,
	/// The TV output's height in lines (2160, 1440, 1080…), 0 when not known.
	pub output_lines: u32,
}

/// A square picture, `size` x `size` straight RGBA; `key` identifies its pixels (for redraws).
#[derive(Clone, PartialEq)]
pub struct Avatar {
	pub size: u32,
	pub rgba: std::sync::Arc<Vec<u8>>,
	pub key: u64,
}

impl std::fmt::Debug for Avatar {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Avatar({}x{}, {:x})", self.size, self.size, self.key)
	}
}

impl Avatar {
	/// From `size` x `size` RGBA pixels.
	pub fn new(size: u32, rgba: Vec<u8>) -> Avatar {
		let mut key: u64 = 0xcbf2_9ce4_8422_2325;
		for b in &rgba {
			key = (key ^ *b as u64).wrapping_mul(0x100_0000_01b3);
		}
		Avatar { size, rgba: std::sync::Arc::new(rgba), key }
	}
}

/// A `w` x `h` straight RGBA picture (a game's cover); `key` identifies its pixels (redraws, equality: the pixels
/// are not compared).
#[derive(Clone)]
pub struct Picture {
	pub w: u32,
	pub h: u32,
	pub rgba: std::sync::Arc<Vec<u8>>,
	pub key: u64,
}

impl PartialEq for Picture {
	fn eq(&self, other: &Picture) -> bool {
		self.key == other.key && self.w == other.w && self.h == other.h
	}
}

impl std::fmt::Debug for Picture {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Picture({}x{}, {:x})", self.w, self.h, self.key)
	}
}

impl Picture {
	/// From `w` x `h` RGBA pixels.
	pub fn new(w: u32, h: u32, rgba: Vec<u8>) -> Picture {
		let mut key: u64 = 0xcbf2_9ce4_8422_2325 ^ ((w as u64) << 32 | h as u64);
		for b in &rgba {
			key = (key ^ *b as u64).wrapping_mul(0x100_0000_01b3);
		}
		Picture { w, h, rgba: std::sync::Arc::new(rgba), key }
	}
}

/// One split screen's stream, for its own stats strip.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaneStats {
	/// 0 when not known.
	pub width: u32,
	pub height: u32,
	pub fps: f32,
	pub codec: String,
	pub kbps: u32,
	pub rtt_ms: u32,
	pub loss_pct: f32,
}

/// Split screen: the layout, each screen's device and state, and which controller plays which screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SplitInfo {
	/// 0 off, 1 side by side, 2 stacked, 3 two by two.
	pub layout: u8,
	/// Every screen of the layout, the first being the main session's.
	pub panes: Vec<SplitPaneInfo>,
	/// The controllers there are, as (player, screen); player 0 started the app.
	pub players: Vec<(u8, u8)>,
	/// The controllers asked to show themselves just now (Triangle): their chips pulse.
	pub flash: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SplitPaneInfo {
	/// The device (empty: none chosen yet).
	pub id: String,
	/// "Connecting", a reason it ended, or empty.
	pub state: String,
	/// The host asks for a password (`Some(wrong)`): the attempt waits for it, or for the host's Allow.
	pub password: Option<bool>,
	/// Its stream's numbers while it plays and the stats are on.
	pub stats: Option<PaneStats>,
	/// Streaming.
	pub live: bool,
}

/// A relay that wants a password before it lets this console in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayAsk {
	pub relay: String,
	/// It asks for a two-factor code as well.
	pub code: bool,
	/// The password (or the code) given was refused.
	pub wrong: bool,
}

/// An update of Pulsar for this console.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateState {
	#[default]
	None,
	/// Found, not started: what it brings and its size.
	Available {
		version: String,
		notes: Vec<String>,
		size_bytes: u64,
	},
	Downloading {
		version: String,
		done: u64,
		total: u64,
	},
	/// The download's checksum and signature.
	Verifying {
		version: String,
	},
	/// Written into the app's folder.
	Installing {
		version: String,
	},
	/// The payload and the app start again on the new version.
	Restarting {
		version: String,
	},
	Failed {
		version: String,
		reason: String,
	},
}

/// The relay as the app last found it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RelayHealth {
	#[default]
	Checking,
	/// It answered after this many milliseconds.
	Online(u32),
	Offline,
}

/// A new two-factor secret waiting for its first code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TotpSetup {
	/// The `otpauth://` URI the QR code shows.
	pub uri: String,
	/// The secret in groups of four, to type by hand.
	pub secret_grouped: String,
	/// The last code was not right.
	pub error: Option<String>,
}

/// The files that came in during a session. Not their list: a game has many thousands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Received {
	pub count: usize,
	/// The name of the newest one.
	pub last: Option<String>,
}

impl Received {
	pub fn add(&mut self, name: String) {
		self.count += 1;
		self.last = Some(name);
	}
}

/// See [`AppState::relay_trouble`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayTrouble {
	/// It checks no logins from this address for a while: too many failed.
	Throttled,
	/// It takes no more devices from this address.
	Full,
}

impl RelayTrouble {
	/// The text for the user, in English; the screens show it in their language.
	pub fn text(self) -> &'static str {
		match self {
			RelayTrouble::Throttled => "Too many failed relay sign-ins from this network. Try again in a few minutes.",
			RelayTrouble::Full => "The relay has too many devices from this network. Close Pulsar on one of them, or try again later.",
		}
	}
}

/// A file or folder on its way between this console and another device, or the end of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileCopy {
	pub key: u64,
	/// The file or folder.
	pub name: String,
	/// The other device, by its name.
	pub peer: String,
	pub outgoing: bool,
	/// The folder it is saved in ("": not known, or `outgoing`).
	pub folder: String,
	/// With a device connected to this console's host; else with the host this console streams from.
	pub hosting: bool,
	pub state: CopyState,
	/// Nothing is copied until somebody says what to do about a folder that exists (while [`CopyState::Waiting`]).
	pub question: Option<CopyQuestion>,
	pub files: u64,
	pub bytes: u64,
	/// `None` while the sender still counts.
	pub files_total: Option<u64>,
	pub bytes_total: Option<u64>,
	pub bytes_per_s: u64,
	/// Files that could not be copied, and links (which are not).
	pub left_out: u64,
	/// It can be paused and continued: the other device is connected, and its Pulsar is new enough.
	pub can_pause: bool,
}

/// See [`FileCopy::question`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CopyQuestion {
	/// The folders that are there already.
	pub folders: Vec<String>,
	/// The copy was started on this console, so it asks here; else the other device asks its user.
	pub answer_here: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CopyState {
	#[default]
	Waiting,
	Running,
	/// Can go on.
	Paused(CopyReason),
	Failed(CopyReason),
	Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyReason {
	Cancelled,
	/// Somebody pressed Pause, here or there.
	User,
	Connection,
	NoControl,
	NoSpace,
	Refused,
	/// The target folder cannot be written to.
	ReadOnly,
	/// That folder is not there.
	NoFolder,
	/// The drive that folder is on is not connected.
	NoDrive,
	Busy,
	Disk,
	Gone,
	Damaged,
	Lost,
	PeerTooOld,
	/// The relay lets no more copies through in this connection.
	RelayLimit,
	/// What was sent cannot be reached any more.
	SourceLost,
	Other,
}

/// See [`Action::Copy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyAction {
	Pause,
	Resume,
	Cancel,
	/// Answers to [`FileCopy::question`]: change the folder that is there, or leave it and make another one.
	Update,
	NewCopy,
	/// Off the list; for one that is over.
	Remove,
}

/// A device paired with this console's host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PairedDevice {
	/// Its key (hex): what forgetting it names.
	pub key: String,
	pub name: String,
	/// Its relay ID or address when it paired.
	pub id: String,
	/// Unix seconds of its last connection (else when it paired); 0 = unknown.
	pub last_seen_unix: u64,
	/// Its controls are blocked until they are given back.
	pub blocked: bool,
	/// It removed the pairing itself: only its block is left.
	pub left: bool,
}
