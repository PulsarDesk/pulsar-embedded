//! Settings: tabs of rows with value pickers, and a help panel for the focused row.

use crate::gfx::R;
use crate::i18n::{tr, trf};
use crate::keyboard::{KbPurpose, Keyboard};
use crate::modal::{Modal, Picker};
use crate::pad::{Dir, Ev};
use crate::scene::Scene;
use crate::text::Face;
use crate::theme::*;
use crate::types::*;
use crate::ui::{title_bar, FocusTarget, Route, Ui};
use crate::widgets::{self, Glyph};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
	Codec,
	Resolution,
	Fps,
	Bitrate,
	Audio,
	ShowStats,
	Hdr,
	MenuSounds,
	MenuVibration,
	MenuVibrationStrength,
	UpdateCheck,
	UpdateAuto,
	UpdateNow,
	NetMode,
	PadEmulation,
	Vibration,
	VibrationTest,
	Ds5Triggers,
	Ds5Haptics,
	Ds5Degrade,
	TouchpadMouse,
	MouseSpeed,
	/// How a picture of another shape fills the TV.
	Fit,
	FramePacing,
	Upscale,
	Sharpness,
	HdrBrightness,
	ScreenAdapt,
	HostMaxMbps,
	HostAudio,
	Autoconnect,
	LogFile,
	Quality,
	Adaptive,
	Ladder,
	Probe,
	AudioQuality,
	/// 5.1 / 7.1 sound.
	Surround,
	PortMapping,
	LocalPort,
	LocalRelay,
	HostAutostart,
	HostUnattended,
	HostPassword,
	/// The one-time password on / off.
	HostOneTime,
	/// New connections start without control.
	HostStartViewOnly,
	/// Only watch when I connect.
	WatchOnly,
	HostTotp,
	HostPaired,
	Relay,
	RelaySignIn,
	Language,
	Version,
	Licence,
	Website,
	/// The open-source components (a list in a modal).
	OssLicenses,
	Console,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
	/// A list of values: left / right steps, Cross opens the picker.
	Choice,
	Toggle,
	/// Text typed on the on-screen keyboard.
	Text,
	/// Read-only.
	Info,
}

const TABS: [(&str, &[Row]); 7] = [
	(
		"Stream",
		&[
			Row::Codec,
			Row::Resolution,
			Row::Fps,
			Row::Bitrate,
			Row::Quality,
			Row::Adaptive,
			Row::Ladder,
			Row::Probe,
			Row::Hdr,
			Row::Fit,
			Row::FramePacing,
			Row::Upscale,
			Row::Sharpness,
			Row::HdrBrightness,
			Row::ScreenAdapt,
			Row::Audio,
			Row::AudioQuality,
			Row::Surround,
			Row::ShowStats,
		],
	),
	(
		"Hosting",
		&[
			Row::HostAutostart,
			Row::HostUnattended,
			Row::HostPassword,
			Row::HostOneTime,
			Row::HostTotp,
			Row::HostPaired,
			Row::HostStartViewOnly,
			Row::HostMaxMbps,
			Row::HostAudio,
		],
	),
	(
		"Network",
		&[Row::Relay, Row::RelaySignIn, Row::NetMode, Row::PortMapping, Row::LocalPort, Row::LocalRelay],
	),
	(
		"General",
		&[
			Row::Language,
			Row::MenuSounds,
			Row::MenuVibration,
			Row::MenuVibrationStrength,
			Row::Autoconnect,
		],
	),
	(
		"Controller",
		&[
			Row::PadEmulation,
			Row::Vibration,
			Row::VibrationTest,
			Row::Ds5Triggers,
			Row::Ds5Haptics,
			Row::Ds5Degrade,
			Row::TouchpadMouse,
			Row::MouseSpeed,
			Row::WatchOnly,
		],
	),
	("Updates", &[Row::UpdateCheck, Row::UpdateAuto, Row::UpdateNow]),
	(
		"About",
		&[
			Row::Version,
			Row::LogFile,
			Row::Licence,
			Row::OssLicenses,
			Row::Website,
			Row::Console,
		],
	),
];

/// The highest bitrate this console sends while hosting (Mbit/s; 0 = automatic).
const HOST_MBPS: [u32; 7] = [0, 5, 10, 20, 30, 50, 80];

/// Bitrate steps in Mbit/s; 0 = automatic.
const BITRATES: [u32; 20] = [
	0, 2, 3, 4, 5, 6, 8, 10, 12, 15, 20, 25, 30, 40, 50, 60, 80, 100, 120, 150,
];
const CODECS: [CodecPref; 3] = [CodecPref::Auto, CodecPref::H265, CodecPref::H264];
const RESOLUTIONS: [Resolution; 5] = [
	Resolution::Auto,
	Resolution::P720,
	Resolution::P1080,
	Resolution::P1440,
	Resolution::P2160,
];
const RATES: [FpsPref; 5] = [FpsPref::Auto, FpsPref::F30, FpsPref::F60, FpsPref::F90, FpsPref::F120];
const LANGUAGES: [Language; 5] = [Language::Auto, Language::English, Language::Turkish, Language::Russian, Language::Kazakh];

const ROW_X: i32 = SAFE_X;
const ROW_W: i32 = 1104;
const ROW_H: i32 = 92;
const ROW_GAP: i32 = 12;
const ROWS_Y: i32 = 276;
const TABS_CY: i32 = 214;
const HELP: R = R::new(
	ROW_X + ROW_W + 40,
	ROWS_Y,
	SAFE_R - (ROW_X + ROW_W + 40),
	6 * ROW_H + 5 * ROW_GAP,
);

pub(crate) struct SettingsView {
	pub tab: usize,
	pub row: usize,
	/// The focus is on the tab bar.
	pub in_tabs: bool,
	/// The first row on screen (the list scrolls when a tab has more than [`VISIBLE`]).
	pub first: usize,
	/// Words the rows of every tab are filtered by (Triangle); empty = the tabs.
	pub search: String,
}

/// Rows on screen at once.
const VISIBLE: usize = 6;

impl SettingsView {
	pub fn new() -> SettingsView {
		SettingsView {
			tab: 0,
			row: 0,
			in_tabs: false,
			first: 0,
			search: String::new(),
		}
	}

	/// Opening Settings starts on the first row of the first tab.
	pub fn enter(&mut self) {
		*self = SettingsView::new();
	}
}

pub(crate) fn kind(row: Row) -> Kind {
	match row {
		Row::Codec
		| Row::Resolution
		| Row::Fps
		| Row::Bitrate
		| Row::Language
		| Row::MenuVibrationStrength
		| Row::UpdateCheck
		| Row::NetMode
		| Row::Quality
		| Row::Fit
		| Row::Sharpness
		| Row::HdrBrightness
		| Row::AudioQuality
		| Row::Surround
		| Row::FramePacing
		| Row::PadEmulation
		| Row::Vibration
		| Row::MouseSpeed
		| Row::HostMaxMbps
		| Row::Autoconnect => Kind::Choice,
		Row::Audio
		| Row::ShowStats
		| Row::Hdr
		| Row::MenuSounds
		| Row::MenuVibration
		| Row::HostAutostart
		| Row::HostUnattended
		| Row::HostOneTime
		| Row::HostStartViewOnly
		| Row::WatchOnly
		| Row::UpdateAuto
		| Row::PortMapping
		| Row::LocalRelay
		| Row::Adaptive
		| Row::Ladder
		| Row::Probe
		| Row::Ds5Triggers
		| Row::Ds5Haptics
		| Row::Ds5Degrade
		| Row::TouchpadMouse
		| Row::Upscale
		| Row::ScreenAdapt
		| Row::HostAudio => Kind::Toggle,
		Row::HostPassword | Row::Relay | Row::RelaySignIn | Row::LocalPort => Kind::Text,
		Row::HostTotp | Row::HostPaired | Row::Version | Row::Licence | Row::OssLicenses | Row::Website | Row::Console | Row::UpdateNow | Row::VibrationTest | Row::LogFile => Kind::Info,
	}
}

pub(crate) fn label(row: Row) -> &'static str {
	match row {
		Row::Codec => "Codec",
		Row::Resolution => "Resolution",
		Row::Fps => "Frame rate",
		Row::Bitrate => "Bitrate",
		Row::Audio => "Audio",
		Row::ShowStats => "Stats while streaming",
		Row::Hdr => "HDR",
		Row::MenuSounds => "Menu sounds",
		Row::MenuVibration => "Menu vibration",
		Row::MenuVibrationStrength => "Vibration strength",
		Row::UpdateCheck => "Check for updates",
		Row::UpdateAuto => "Install automatically",
		Row::UpdateNow => "Check now",
		Row::NetMode => "Connection method",
		Row::Quality => "Picture",
		Row::Fit => "Picture fit",
		Row::FramePacing => "Frame pacing",
		Row::Upscale => "Upscaling (FSR 1)",
		Row::Sharpness => "Sharpening",
		Row::HdrBrightness => "HDR brightness",
		Row::PadEmulation => "Controller on the host",
		Row::Vibration => "Vibration",
		Row::VibrationTest => "Test vibration",
		Row::Ds5Triggers => "Adaptive triggers",
		Row::Ds5Haptics => "HD haptics",
		Row::Ds5Degrade => "Turn down on a weak link",
		Row::TouchpadMouse => "Touchpad as mouse",
		Row::ScreenAdapt => "Screen adaptation",
		Row::HostMaxMbps => "Highest bitrate sent",
		Row::Autoconnect => "Connect at start",
		Row::LogFile => "Log file",
		Row::HostAudio => "Send this PS5\u{2019}s sound",
		Row::MouseSpeed => "Mouse speed",
		Row::Adaptive => "Automatic adjustment",
		Row::Ladder => "Lower the resolution on a weak link",
		Row::Probe => "Measure the link first",
		Row::AudioQuality => "Audio quality",
		Row::Surround => "Surround sound",
		Row::PortMapping => "Open a port on the router",
		Row::LocalPort => "Local port",
		Row::LocalRelay => "Run a relay on this PS5",
		Row::HostAutostart => "Start with the app",
		Row::HostUnattended => "Unattended access",
		Row::HostPassword => "Password",
		Row::HostOneTime => "One-time password",
		Row::HostStartViewOnly => "Start new connections without control",
		Row::WatchOnly => "Only watch when I connect",
		Row::HostTotp => "Two-factor code",
		Row::HostPaired => "Paired devices",
		Row::Relay => "Relay",
		Row::RelaySignIn => "Relay sign-in",
		Row::Language => "Language",
		Row::Version => "Version",
		Row::Licence => "Licence",
		Row::OssLicenses => "Open source licences",
		Row::Website => "Website",
		Row::Console => "This PS5",
	}
}

fn help(row: Row) -> &'static str {
	match row {
		Row::Codec => "The video format the host sends. HEVC looks sharper at the same bitrate, H.264 works with every host. Auto picks the best one both sides support.",
		Row::Resolution => "The picture size asked from the host. Auto follows the host\u{2019}s screen. With 1440p and 4K, Pulsar draws in 4K (the console scales it to your TV).",
		Row::Fps => "How many pictures per second are asked for. 90 and 120 need a 120 Hz TV and a fast network; 90 is smoothest with Frame pacing on Paced + VRR.",
		Row::Bitrate => "More bitrate gives a cleaner picture and needs a faster network. Auto adapts to the connection while you play.",
		Row::Audio => "Play the sound of the other device on this PS5.",
		Row::ShowStats => "Show resolution, frame rate, bitrate and ping in a small strip at the top of the stream.",
		Row::MenuSounds => "A short sound when you move through Pulsar\u{2019}s menus, choose something or go back.",
		Row::MenuVibrationStrength => "How strong the menu pulses feel on the controller.",
		Row::UpdateCheck => "How often Pulsar looks for a new version of itself on GitHub. Off: only when you choose Check now.",
		Row::UpdateAuto => "A new version found while nothing streams is downloaded and installed without asking; the app then starts again.",
		Row::UpdateNow => "Look for a new version now.",
		Row::PadEmulation => "What the host sees this controller as. Automatic: a DualSense where the host has one (touchpad, motion, adaptive triggers, haptics), else a gamepad. Xbox or DualShock 4 for games that only know those.",
		Row::Vibration => "How strongly the host\u{2019}s rumble shakes this controller.",
		Row::VibrationTest => "A short rumble at the strength above.",
		Row::Ds5Triggers => "The resistance a game puts on L2 and R2, from a host with a virtual DualSense.",
		Row::Ds5Haptics => "The fine vibrations of games made for the DualSense, from a host with a virtual DualSense.",
		Row::Autoconnect => "When Pulsar opens, it connects to this saved device at once (as a kiosk). Off: the home screen.",
		Row::LogFile => "What Pulsar on this PS5 writes down while it runs. Send it along when something goes wrong.",
		Row::HostMaxMbps => "The most this PS5 sends to a connected device. Automatic follows the link; a lower figure leaves room on a slow upload. Applies to the next session.",
		Row::HostAudio => "Off: devices get the picture only. Applies to the next session.",
		Row::ScreenAdapt => "The host switches its monitor to this screen\u{2019}s size for the session and back afterwards, so the picture fills the TV without black bars (Windows hosts).",
		Row::TouchpadMouse => "One finger moves the host\u{2019}s pointer, a press clicks, two fingers scroll. Off: the touchpad goes to the host\u{2019}s DualSense.",
		Row::MouseSpeed => "How far the pointer moves for the USB mouse and the touchpad.",
		Row::Ds5Degrade => "While the link loses packets, haptics and triggers pause so the picture and sound keep the bandwidth.",
		Row::Upscale => "A stream smaller than its place on the TV is upscaled on the console's GPU with AMD FidelityFX Super Resolution 1 instead of stretched.",
		Row::Sharpness => "How much FSR sharpens the upscaled picture.",
		Row::HdrBrightness => "Brightens an HDR stream on the TV. A computer desktop in HDR is shown at its SDR brightness and can look dim and pale; this raises it. The brightest parts may clip.",
		Row::FramePacing => "Paced shows the pictures one per refresh, in the order they came: less judder on an uneven link, one frame more delay. Paced + VRR also lets a VRR TV follow the stream\u{2019}s own frame rate (VRR on in the PS5\u{2019}s screen settings). Off shows the newest picture at once.",
		Row::Fit => "For a host screen of another shape than the TV: Fit shows it whole with black bars, Stretch fills the TV, Fill cuts off what does not fit.",
		Row::Quality => "Automatic and Speed keep the delay lowest, for games. Quality gives a sharper picture with a little more delay, for working on a desktop.",
		Row::Adaptive => "The bitrate follows the link: it goes down when packets are lost and back up when the link allows. Off: it stays where it started.",
		Row::Ladder => "On a weak link the resolution and the frame rate step down too, so the picture stays smooth.",
		Row::Probe => "Measures the link for about a second before the stream starts, so it begins at a bitrate the link can carry.",
		Row::Surround => "Asks the host for 5.1 or 7.1 sound for this PS5\u{2019}s surround output. A host that cannot send it sends stereo. Surround sound is always compressed.",
		Row::AudioQuality => "Automatic: uncompressed sound when the host can send it, else the best compressed. Standard (128 kbit/s) and High (320 kbit/s) are compressed; Raw is uncompressed (about 1.5 Mbit/s).",
		Row::NetMode => "Automatic connects directly when it can and through the relay otherwise. P2P only never uses the relay\u{2019}s traffic path; Relay only always does (it works behind any router, with a little more delay).",
		Row::PortMapping => "Asks the router (UPnP / NAT-PMP) to open this PS5\u{2019}s port, so devices outside this network can connect directly instead of through the relay.",
		Row::LocalPort => "The UDP port this PS5 hosts on. Empty: a free one each time. Set one to forward it on your router by hand.",
		Row::LocalRelay => "Runs a Pulsar relay on this PS5 for the devices on this network: they type the address shown here as their relay and need no internet to find each other. This PS5 then hosts on it.",
		Row::MenuVibration => "A short pulse on the controller when you move through Pulsar\u{2019}s menus, choose something or go back.",
		Row::Hdr => "Ask for HDR from hosts whose screen shows HDR. Needs an HDR TV and HDR turned on in the PS5\u{2019}s screen settings.",
		Row::HostAutostart => "Start hosting whenever Pulsar opens, so this PS5 can always be reached.",
		Row::HostUnattended => "Let devices connect without a password and without approval on this PS5. Turn it on only if you trust everyone who knows the ID.",
		Row::HostPassword => "A fixed password for connecting to this PS5. Without one, a new one-time password is shown each time you host.",
		Row::HostOneTime => "A new password shown on this PS5 for each connection. It can be turned off when a fixed password is set; it is not used with unattended access.",
		Row::HostStartViewOnly => "Someone who connects can only watch until you allow control: Options on the hosting card, then Give the controls back.",
		Row::WatchOnly => "Your controller, keyboard and mouse don\u{2019}t reach the other device until you turn Only watch off in the stream menu\u{2019}s settings.",
		Row::HostTotp => "Every device that connects must also enter the code of an authenticator app on your phone, paired devices too. A device you allow on this PS5 is not asked.",
		Row::HostPaired => "Devices that paired with this PS5 connect without a password and without approval. A device pairs from its own Pulsar, after it connected once with the password. Cross lists them, to forget one or all.",
		Row::RelaySignIn => "Only for a relay that asks for a password (and perhaps a two-factor code); Pulsar\u{2019}s own does not. You sign in once: the relay gives this PS5 a key that is kept instead of the password.",
		Row::Relay => "The relay lets devices reach this PS5 from anywhere, not only on this network: they find each other through it and connect directly when they can. Sessions are encrypted end to end. The figure in front is its round trip. Type the address of your own relay to use it; an empty address goes back to Pulsar\u{2019}s. Hosting starts again on the new relay, with the ID that relay gives this PS5.",
		Row::Language => "The language of Pulsar on this PS5. Auto follows the language of the console.",
		Row::Version => "Pulsar for PlayStation 5.",
		Row::Licence => "Pulsar is free software under the GNU General Public License, version 3 or later.",
		Row::OssLicenses => "The libraries, fonts and code Pulsar is built with: their versions and licences. Cross lists them.",
		Row::Website => "Downloads for every platform, documentation and the source code.",
		Row::Console => "The name other devices see for this PS5. Cross changes it; empty uses your profile\u{2019}s name.",
	}
}

/// A relay address as it was typed: `host` or `host:port` without blanks, the port a number from
/// 1 to 65535. Empty stands for Pulsar's own relay. `None`: this cannot be an address.
pub(crate) fn tidy_relay(text: &str) -> Option<String> {
	let t = text.trim();
	if t.is_empty() {
		return Some(Settings::default().relay);
	}
	if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
		return None;
	}
	// One colon separates a port; more of them are an IPv6 address, taken as it is.
	if t.matches(':').count() == 1 {
		let (host, port) = t.split_once(':')?;
		if host.is_empty() || port.parse::<u16>().ok().filter(|p| *p != 0).is_none() {
			return None;
		}
	}
	let host_like = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']');
	(t.chars().all(host_like) && t.chars().any(|c| c.is_ascii_alphanumeric())).then(|| t.to_string())
}

fn bitrate_label(l: Language, v: u32) -> String {
	if v == 0 {
		tr(l, "Auto").to_string()
	} else {
		format!("{v} Mbit/s")
	}
}

impl Ui {
	/// Stores a change the user made and reports it.
	pub(crate) fn apply_setting(&mut self, ch: SettingChange) {
		let st = &mut self.settings;
		match &ch {
			SettingChange::Codec(v) => st.codec = *v,
			SettingChange::Resolution(v) => st.resolution = *v,
			SettingChange::Fps(v) => st.fps = *v,
			SettingChange::BitrateMbps(v) => st.bitrate_mbps = *v,
			SettingChange::Audio(v) => st.audio = *v,
			SettingChange::ShowStats(v) => st.show_stats = *v,
			SettingChange::Hdr(v) => st.hdr = *v,
			SettingChange::MenuSounds(v) => st.menu_sounds = *v,
			SettingChange::MenuVibration(v) => st.menu_vibration = *v,
			SettingChange::MenuVibrationStrength(v) => st.menu_vibration_strength = *v,
			SettingChange::UpdateCheck(v) => st.update_check = *v,
			SettingChange::UpdateAuto(v) => st.update_auto = *v,
			SettingChange::NetMode(v) => st.net_mode = *v,
			SettingChange::Quality(v) => st.quality = *v,
			SettingChange::Fit(v) => st.fit = *v,
			SettingChange::FramePacing(v) => st.frame_pacing = *v,
			SettingChange::Upscale(v) => st.upscale = *v,
			SettingChange::Sharpness(v) => st.sharpness = *v,
			SettingChange::HdrBrightness(v) => st.hdr_brightness = *v,
			SettingChange::PadEmulation(v) => st.pad_emulation = *v,
			SettingChange::Vibration(v) => st.vibration = *v,
			SettingChange::Ds5Triggers(v) => st.ds5_triggers = *v,
			SettingChange::Ds5Haptics(v) => st.ds5_haptics = *v,
			SettingChange::Ds5Degrade(v) => st.ds5_degrade = *v,
			SettingChange::MouseSpeed(v) => st.mouse_speed = *v,
			SettingChange::TouchpadMouse(v) => st.touchpad_mouse = *v,
			SettingChange::ScreenAdapt(v) => st.screen_adapt = *v,
			SettingChange::HostMaxMbps(v) => st.host_max_mbps = *v,
			SettingChange::HostAudio(v) => st.host_audio = *v,
			SettingChange::Autoconnect(v) => st.autoconnect = v.clone(),
			SettingChange::StatsDetail(v) => st.stats_detail = *v,
			SettingChange::Adaptive(v) => st.adaptive = *v,
			SettingChange::Ladder(v) => st.ladder = *v,
			SettingChange::Probe(v) => st.probe = *v,
			SettingChange::AudioQuality(v) => st.audio_quality = *v,
			SettingChange::Surround(v) => st.surround = *v,
			SettingChange::PortMapping(v) => st.port_mapping = *v,
			SettingChange::LocalPort(v) => st.local_port = *v,
			SettingChange::LocalRelay(v) => st.local_relay = *v,
			SettingChange::HostAutostart(v) => st.host_autostart = *v,
			SettingChange::HostUnattended(v) => st.host_unattended = *v,
			SettingChange::HostOneTime(v) => st.host_one_time = *v,
			SettingChange::HostStartViewOnly(v) => st.host_start_view_only = *v,
			SettingChange::WatchOnly(v) => st.watch_only = *v,
			SettingChange::HostPassword(v) => st.host_password = v.clone(),
			SettingChange::Relay(v) => st.relay = v.clone(),
			SettingChange::HostTotpOff => st.host_totp = false,
			SettingChange::Language(v) => st.language = *v,
		}
		// A split screen's stream menu works on its own session (the app keeps the picture settings per screen).
		if self.stream.menu_open && self.app.session_settings.is_some() {
			self.act(Action::SessionSetting(ch));
		} else {
			self.act(Action::SetSetting(ch));
		}
	}

	pub(crate) fn row_options(&self, row: Row) -> Vec<String> {
		let l = self.lang();
		let names = |v: &[&str]| v.iter().map(|s| tr(l, s).to_string()).collect();
		match row {
			Row::Codec => names(&["Auto", "HEVC (H.265)", "H.264"]),
			Row::Resolution => names(&["Auto", "720p", "1080p", "1440p", "4K"]),
			Row::Fps => names(&["Auto", "30 fps", "60 fps", "90 fps", "120 fps"]),
			Row::Bitrate => BITRATES.iter().map(|v| bitrate_label(l, *v)).collect(),
			// Each language by its own name; "Auto" in the language shown now.
			Row::Language => vec![
				tr(l, "Auto (console)").to_string(),
				String::from("English"),
				String::from("T\u{00fc}rk\u{00e7}e"),
				String::from("\u{0420}\u{0443}\u{0441}\u{0441}\u{043a}\u{0438}\u{0439}"),
				String::from("\u{049a}\u{0430}\u{0437}\u{0430}\u{049b}\u{0448}\u{0430}"),
			],
			Row::MenuVibrationStrength => names(&["Light", "Medium", "Strong"]),
			Row::UpdateCheck => names(&["Off", "At start", "Every 6 hours", "Daily", "Weekly"]),
			Row::NetMode => names(&["Automatic", "P2P only", "Relay only"]),
			Row::Quality => names(&["Automatic", "Quality", "Speed"]),
			Row::Fit => names(&["Fit", "Stretch", "Fill"]),
			Row::Sharpness => names(&["Strong", "Medium", "Light"]),
			Row::HdrBrightness => names(&["Normal", "+25%", "+50%", "+100%", "+200%"]),
			Row::PadEmulation => names(&["Automatic", "Xbox", "DualShock 4"]),
			Row::Vibration => names(&["Off", "Weak", "Medium", "Strong"]),
			Row::MouseSpeed => MOUSE_SPEEDS.iter().map(|v| format!("{v}\u{00d7}")).collect(),
			Row::HostMaxMbps => HOST_MBPS.iter().map(|v| bitrate_label(l, *v)).collect(),
			Row::Autoconnect => std::iter::once(tr(l, "Off").to_string())
				.chain(self.app.saved.iter().map(|h| if h.name.trim().is_empty() { widgets::group_id(&h.id) } else { h.name.clone() }))
				.collect(),
			Row::AudioQuality => names(&["Automatic", "Standard", "High", "Raw"]),
			Row::Surround => names(&["Off", "5.1", "7.1"]),
			Row::FramePacing => names(&["Off", "Paced", "Paced + VRR"]),
			_ => Vec::new(),
		}
	}

	/// Index of the value in effect within `row_options`.
	pub(crate) fn row_index(&self, row: Row) -> usize {
		let st = &self.settings;
		match row {
			Row::Codec => CODECS.iter().position(|v| *v == st.codec).unwrap_or(0),
			Row::Resolution => RESOLUTIONS
				.iter()
				.position(|v| *v == st.resolution)
				.unwrap_or(0),
			Row::Fps => RATES.iter().position(|v| *v == st.fps).unwrap_or(0),
			Row::Language => LANGUAGES.iter().position(|v| *v == st.language).unwrap_or(0),
			Row::MenuVibrationStrength => st.menu_vibration_strength.min(2) as usize,
			Row::UpdateCheck => UpdateCheck::ALL.iter().position(|v| *v == st.update_check).unwrap_or(0),
			Row::NetMode => NetMode::ALL.iter().position(|v| *v == st.net_mode).unwrap_or(0),
			Row::Quality => QualityPref::ALL.iter().position(|v| *v == st.quality).unwrap_or(0),
			Row::Fit => FitMode::ALL.iter().position(|v| *v == st.fit).unwrap_or(0),
			Row::Sharpness => (st.sharpness as usize).min(2),
			Row::HdrBrightness => (st.hdr_brightness as usize).min(crate::types::HDR_GAINS.len() - 1),
			Row::PadEmulation => PadEmulation::ALL.iter().position(|v| *v == st.pad_emulation).unwrap_or(0),
			Row::Vibration => st.vibration.min(3) as usize,
			Row::MouseSpeed => (st.mouse_speed as usize).min(MOUSE_SPEEDS.len() - 1),
			Row::HostMaxMbps => HOST_MBPS.iter().position(|v| *v == st.host_max_mbps).unwrap_or(0),
			Row::Autoconnect => self.app.saved.iter().position(|h| h.id == st.autoconnect).map(|i| i + 1).unwrap_or(0),
			Row::AudioQuality => AudioPref::ALL.iter().position(|v| *v == st.audio_quality).unwrap_or(0),
			Row::Surround => SurroundPref::ALL.iter().position(|v| *v == st.surround).unwrap_or(0),
			Row::FramePacing => PacingMode::ALL.iter().position(|v| *v == st.frame_pacing).unwrap_or(0),
			// A value between two steps counts as the step above it.
			Row::Bitrate => BITRATES
				.iter()
				.position(|v| *v >= st.bitrate_mbps)
				.unwrap_or(BITRATES.len() - 1),
			_ => 0,
		}
	}

	pub(crate) fn set_row_index(&mut self, row: Row, idx: usize) {
		let ch = match row {
			Row::Codec => SettingChange::Codec(CODECS[idx.min(CODECS.len() - 1)]),
			Row::Resolution => {
				SettingChange::Resolution(RESOLUTIONS[idx.min(RESOLUTIONS.len() - 1)])
			}
			Row::Fps => SettingChange::Fps(RATES[idx.min(RATES.len() - 1)]),
			Row::Bitrate => SettingChange::BitrateMbps(BITRATES[idx.min(BITRATES.len() - 1)]),
			Row::Language => SettingChange::Language(LANGUAGES[idx.min(LANGUAGES.len() - 1)]),
			Row::MenuVibrationStrength => SettingChange::MenuVibrationStrength(idx.min(2) as u8),
			Row::UpdateCheck => SettingChange::UpdateCheck(UpdateCheck::ALL[idx.min(UpdateCheck::ALL.len() - 1)]),
			Row::NetMode => SettingChange::NetMode(NetMode::ALL[idx.min(NetMode::ALL.len() - 1)]),
			Row::Quality => SettingChange::Quality(QualityPref::ALL[idx.min(QualityPref::ALL.len() - 1)]),
			Row::Fit => SettingChange::Fit(FitMode::ALL[idx.min(FitMode::ALL.len() - 1)]),
			Row::Sharpness => SettingChange::Sharpness(idx.min(2) as u8),
			Row::HdrBrightness => SettingChange::HdrBrightness(idx.min(crate::types::HDR_GAINS.len() - 1) as u8),
			Row::PadEmulation => SettingChange::PadEmulation(PadEmulation::ALL[idx.min(PadEmulation::ALL.len() - 1)]),
			Row::Vibration => SettingChange::Vibration(idx.min(3) as u8),
			Row::MouseSpeed => SettingChange::MouseSpeed(idx.min(MOUSE_SPEEDS.len() - 1) as u8),
			Row::HostMaxMbps => SettingChange::HostMaxMbps(HOST_MBPS[idx.min(HOST_MBPS.len() - 1)]),
			Row::Autoconnect => SettingChange::Autoconnect(match idx {
				0 => String::new(),
				i => self.app.saved.get(i - 1).map(|h| h.id.clone()).unwrap_or_default(),
			}),
			Row::AudioQuality => SettingChange::AudioQuality(AudioPref::ALL[idx.min(AudioPref::ALL.len() - 1)]),
			Row::Surround => SettingChange::Surround(SurroundPref::ALL[idx.min(SurroundPref::ALL.len() - 1)]),
			Row::FramePacing => SettingChange::FramePacing(PacingMode::ALL[idx.min(PacingMode::ALL.len() - 1)]),
			_ => return,
		};
		let same = match &ch {
			SettingChange::Codec(v) => *v == self.settings.codec,
			SettingChange::Resolution(v) => *v == self.settings.resolution,
			SettingChange::Fps(v) => *v == self.settings.fps,
			SettingChange::BitrateMbps(v) => *v == self.settings.bitrate_mbps,
			SettingChange::Language(v) => *v == self.settings.language,
			SettingChange::MenuVibrationStrength(v) => *v == self.settings.menu_vibration_strength,
			SettingChange::UpdateCheck(v) => *v == self.settings.update_check,
			SettingChange::NetMode(v) => *v == self.settings.net_mode,
			SettingChange::Quality(v) => *v == self.settings.quality,
			SettingChange::Fit(v) => *v == self.settings.fit,
			SettingChange::Sharpness(v) => *v == self.settings.sharpness,
			SettingChange::HdrBrightness(v) => *v == self.settings.hdr_brightness,
			SettingChange::PadEmulation(v) => *v == self.settings.pad_emulation,
			SettingChange::Vibration(v) => *v == self.settings.vibration,
			SettingChange::MouseSpeed(v) => *v == self.settings.mouse_speed,
			SettingChange::HostMaxMbps(v) => *v == self.settings.host_max_mbps,
			SettingChange::Autoconnect(v) => *v == self.settings.autoconnect,
			SettingChange::AudioQuality(v) => *v == self.settings.audio_quality,
			SettingChange::Surround(v) => *v == self.settings.surround,
			SettingChange::FramePacing(v) => *v == self.settings.frame_pacing,
			_ => false,
		};
		if !same {
			self.apply_setting(ch);
		}
	}

	pub(crate) fn row_toggle(&self, row: Row) -> bool {
		match row {
			Row::Audio => self.settings.audio,
			Row::ShowStats => self.settings.show_stats,
			Row::Hdr => self.settings.hdr,
			Row::MenuSounds => self.settings.menu_sounds,
			Row::UpdateAuto => self.settings.update_auto,
			Row::PortMapping => self.settings.port_mapping,
			Row::Adaptive => self.settings.adaptive,
			Row::Ds5Triggers => self.settings.ds5_triggers,
			Row::Ds5Haptics => self.settings.ds5_haptics,
			Row::Ds5Degrade => self.settings.ds5_degrade,
			Row::TouchpadMouse => self.settings.touchpad_mouse,
			Row::Upscale => self.settings.upscale,
			Row::ScreenAdapt => self.settings.screen_adapt,
			Row::HostAudio => self.settings.host_audio,
			Row::Ladder => self.settings.ladder,
			Row::Probe => self.settings.probe,
			Row::LocalRelay => self.settings.local_relay,
			Row::MenuVibration => self.settings.menu_vibration,
			Row::HostAutostart => self.settings.host_autostart,
			Row::HostUnattended => self.settings.host_unattended,
			// Not used with unattended access.
			Row::HostOneTime => self.settings.host_one_time && !self.settings.host_unattended,
			Row::HostStartViewOnly => self.settings.host_start_view_only,
			Row::WatchOnly => self.settings.watch_only,
			_ => false,
		}
	}

	pub(crate) fn set_row_toggle(&mut self, row: Row, on: bool) {
		if self.row_toggle(row) == on {
			return;
		}
		let ch = match row {
			Row::Audio => SettingChange::Audio(on),
			Row::ShowStats => SettingChange::ShowStats(on),
			Row::Hdr => SettingChange::Hdr(on),
			Row::MenuSounds => SettingChange::MenuSounds(on),
			Row::MenuVibration => SettingChange::MenuVibration(on),
			Row::UpdateAuto => SettingChange::UpdateAuto(on),
			Row::PortMapping => SettingChange::PortMapping(on),
			Row::Adaptive => SettingChange::Adaptive(on),
			Row::Ds5Triggers => SettingChange::Ds5Triggers(on),
			Row::Ds5Haptics => SettingChange::Ds5Haptics(on),
			Row::Ds5Degrade => SettingChange::Ds5Degrade(on),
			Row::TouchpadMouse => SettingChange::TouchpadMouse(on),
			Row::Upscale => SettingChange::Upscale(on),
			Row::ScreenAdapt => SettingChange::ScreenAdapt(on),
			Row::HostAudio => SettingChange::HostAudio(on),
			Row::Ladder => SettingChange::Ladder(on),
			Row::Probe => SettingChange::Probe(on),
			Row::LocalRelay => SettingChange::LocalRelay(on),
			Row::HostAutostart => SettingChange::HostAutostart(on),
			Row::HostUnattended => SettingChange::HostUnattended(on),
			Row::HostOneTime => SettingChange::HostOneTime(on),
			Row::HostStartViewOnly => SettingChange::HostStartViewOnly(on),
			Row::WatchOnly => SettingChange::WatchOnly(on),
			_ => return,
		};
		self.apply_setting(ch);
	}

	/// The fixed password is not used with unattended access.
	fn row_enabled(&self, row: Row) -> bool {
		match row {
			// Unattended access asks for nothing: the password, the one-time password and the code are not used.
			Row::HostPassword | Row::HostTotp => !self.settings.host_unattended,
			// The one-time password goes only when there is another way in (a fixed password).
			Row::HostOneTime => !self.settings.host_unattended && self.settings.host_password.is_some(),
			// Relay only: no direct path to open a port for.
			Row::PortMapping => self.settings.net_mode != NetMode::RelayOnly,
			// A fixed bitrate does not move: nothing to adjust.
			Row::Adaptive | Row::Ladder => self.settings.bitrate_mbps == 0,
			Row::AudioQuality | Row::Surround => self.settings.audio,
			// The DualSense's own features need the DualSense.
			Row::Ds5Triggers | Row::Ds5Haptics | Row::Ds5Degrade => self.settings.pad_emulation == PadEmulation::Auto,
			Row::VibrationTest => self.settings.vibration > 0,
			// The relay on this PS5 is the relay while it runs.
			Row::Relay | Row::RelaySignIn => !self.settings.local_relay,
			_ => true,
		}
	}

	pub(crate) fn row_value(&self, row: Row) -> String {
		let l = self.lang();
		match row {
			Row::Bitrate => bitrate_label(l, self.settings.bitrate_mbps),
			Row::Codec | Row::Resolution | Row::Fps | Row::Language | Row::MenuVibrationStrength | Row::UpdateCheck | Row::NetMode | Row::Quality | Row::Fit | Row::Sharpness | Row::HdrBrightness | Row::AudioQuality | Row::Surround | Row::FramePacing | Row::PadEmulation | Row::Vibration | Row::MouseSpeed | Row::HostMaxMbps | Row::Autoconnect => self
				.row_options(row)
				.get(self.row_index(row))
				.cloned()
				.unwrap_or_default(),
			Row::Relay => match self.app.relay_health {
				RelayHealth::Online(ms) => format!("{ms} ms \u{00b7} {}", self.settings.relay),
				RelayHealth::Offline => format!("{} \u{00b7} {}", tr(l, "Offline"), self.settings.relay),
				RelayHealth::Checking => self.settings.relay.clone(),
			},
			Row::RelaySignIn => tr(
				l,
				if self.settings.relay_signed_in {
					"Signed in"
				} else if self.app.relay_ask.is_some() {
					"Needed"
				} else {
					"Not needed"
				},
			)
			.to_string(),
			Row::HostTotp => tr(l, if self.settings.host_totp { "On" } else { "Off" }).to_string(),
			Row::HostPaired => match self.app.paired.len() {
				0 => tr(l, "None").to_string(),
				1 => tr(l, "1 device").to_string(),
				n => trf(l, "{} devices", &[&n.to_string()]),
			},
			Row::Version => {
				if self.app.app_version.is_empty() {
					tr(l, "Unknown").to_string()
				} else {
					self.app.app_version.clone()
				}
			}
			Row::LocalPort => {
				// The port in use now (from the host's address), when it was left to chance.
				let live = match &self.app.host {
					HostState::Running { address: Some(a), .. } => a.rsplit(':').next().map(str::to_string),
					_ => None,
				};
				match (self.settings.local_port, live) {
					(0, Some(p)) => trf(l, "Auto ({})", &[&p]),
					(0, None) => tr(l, "Auto").to_string(),
					(p, _) => p.to_string(),
				}
			}
			Row::UpdateNow => match &self.app.update {
				UpdateState::None => tr(l, "Up to date").to_string(),
				UpdateState::Available { version, .. } => trf(l, "{} available", &[version]),
				UpdateState::Failed { .. } => tr(l, "Failed").to_string(),
				_ => tr(l, "Updating\u{2026}").to_string(),
			},
			Row::LogFile => String::from("/data/pulsar-ps5/host.log"),
			Row::Licence => String::from("GPL-3.0-or-later"),
			Row::OssLicenses => trf(l, "{} components", &[&crate::modal::licenses().len().to_string()]),
			Row::Website => String::from("pulsardesk.com"),
			Row::Console => self.app.console_name.clone(),
			_ => String::new(),
		}
	}

	pub(crate) fn switch_tab(&mut self, tab: usize) {
		// A tab ends a search.
		if !self.setv.search.is_empty() {
			self.setv.search.clear();
			self.setv.row = 0;
			self.setv.first = 0;
		}
		if tab != self.setv.tab {
			self.setv.tab = tab;
			self.setv.row = 0;
			self.setv.first = 0;
		}
	}

	/// The rows on the list: the tab's, or those of every tab whose name or help has the words searched for.
	pub(crate) fn settings_rows(&self) -> Vec<Row> {
		if self.setv.search.trim().is_empty() {
			return TABS[self.setv.tab].1.to_vec();
		}
		let l = self.lang();
		let words: Vec<String> = self.setv.search.split_whitespace().map(|w| w.to_lowercase()).collect();
		let mut out: Vec<Row> = Vec::new();
		for (_, rows) in TABS.iter() {
			for row in rows.iter() {
				let hay = format!("{} {} {} {}", tr(l, label(*row)), label(*row), tr(l, help(*row)), help(*row)).to_lowercase();
				if words.iter().all(|w| hay.contains(w.as_str())) && !out.contains(row) {
					out.push(*row);
				}
			}
		}
		out
	}

	/// Keeps the focused row on screen.
	fn settings_scroll(&mut self) {
		let n = self.settings_rows().len();
		self.setv.row = self.setv.row.min(n.saturating_sub(1));
		if self.setv.row < self.setv.first {
			self.setv.first = self.setv.row;
		} else if self.setv.row >= self.setv.first + VISIBLE {
			self.setv.first = self.setv.row + 1 - VISIBLE;
		}
		self.setv.first = self.setv.first.min(n.saturating_sub(VISIBLE));
	}

	pub(crate) fn settings_input(&mut self, ev: Ev) {
		self.settings_input_inner(ev);
		self.settings_scroll();
	}

	fn settings_input_inner(&mut self, ev: Ev) {
		let l = self.lang();
		let rows = self.settings_rows();
		// Nothing found: Triangle searches again, Circle (or a tab) ends the search.
		if rows.is_empty() {
			match ev {
				Ev::Press(buttons::TRIANGLE) => self.open_settings_search(),
				Ev::Press(buttons::CIRCLE) => {
					self.setv.search.clear();
					self.setv.row = 0;
				}
				Ev::Press(buttons::L1) => self.switch_tab(self.setv.tab.saturating_sub(1)),
				Ev::Press(buttons::R1) => self.switch_tab((self.setv.tab + 1).min(TABS.len() - 1)),
				_ => {}
			}
			return;
		}
		let row = rows[self.setv.row.min(rows.len() - 1)];
		match ev {
			Ev::Press(buttons::TRIANGLE) => self.open_settings_search(),
			// Circle ends a search first, then leaves Settings.
			Ev::Press(buttons::CIRCLE) if !self.setv.search.is_empty() => {
				self.setv.search.clear();
				self.setv.row = 0;
				self.setv.first = 0;
			}
			Ev::Press(buttons::L1) => self.switch_tab(self.setv.tab.saturating_sub(1)),
			Ev::Press(buttons::R1) => self.switch_tab((self.setv.tab + 1).min(TABS.len() - 1)),
			Ev::Press(buttons::CIRCLE) => self.route = Route::Home,
			Ev::Nav(dir) if self.setv.in_tabs => match dir {
				Dir::Left => self.switch_tab(self.setv.tab.saturating_sub(1)),
				Dir::Right => self.switch_tab((self.setv.tab + 1).min(TABS.len() - 1)),
				Dir::Down => {
					self.setv.in_tabs = false;
					self.setv.row = 0;
				}
				Dir::Up => {}
			},
			Ev::Press(buttons::CROSS) if self.setv.in_tabs => {
				self.setv.in_tabs = false;
				self.setv.row = 0;
			}
			Ev::Nav(Dir::Up) => {
				if self.setv.row == 0 {
					self.setv.in_tabs = true;
				} else {
					self.setv.row -= 1;
				}
			}
			Ev::Nav(Dir::Down) => self.setv.row = (self.setv.row + 1).min(rows.len() - 1),
			Ev::Nav(dir) => match kind(row) {
				Kind::Choice => {
					let (i, n) = (self.row_index(row), self.row_options(row).len());
					// From a value between two steps, left goes to the step below it.
					let exact =
						row != Row::Bitrate || BITRATES.contains(&self.settings.bitrate_mbps);
					let next = match dir {
						Dir::Left => i.saturating_sub(1),
						_ if exact => (i + 1).min(n - 1),
						_ => i,
					};
					self.set_row_index(row, next);
				}
				Kind::Toggle if self.row_enabled(row) => self.set_row_toggle(row, dir == Dir::Right),
				_ => {}
			},
			Ev::Press(buttons::CROSS) if row == Row::Autoconnect => self.start_pick(crate::ui::Pick::Autoconnect),
			// A row that does not apply now (dimmed) takes no press.
			Ev::Press(buttons::CROSS) if !self.row_enabled(row) => {}
			Ev::Press(buttons::CROSS) => match kind(row) {
				Kind::Choice => {
					let p =
						Picker::new(row, tr(l, label(row)), self.row_options(row), self.row_index(row));
					self.modal = Some(Modal::Picker(p));
				}
				Kind::Toggle if self.row_enabled(row) => self.set_row_toggle(row, !self.row_toggle(row)),
				Kind::Text if row == Row::LocalPort => {
					let current = match self.settings.local_port {
						0 => String::new(),
						p => p.to_string(),
					};
					let mut kb = Keyboard::new(
						KbPurpose::LocalPort,
						tr(l, "Local port"),
						tr(l, "A port from 1024 to 65535. Leave it empty for any free port."),
						&current,
						false,
					);
					kb.allow_empty = true;
					kb.max_len = 5;
					self.modal = Some(Modal::Keyboard(kb));
				}
				Kind::Text if !self.row_enabled(row) => {}
				Kind::Text if row == Row::RelaySignIn => {
					self.modal = Some(Modal::Keyboard(Keyboard::new(
						KbPurpose::RelayPassword,
						tr(l, "Relay password"),
						&trf(l, "The password of {}.", &[&self.settings.relay]),
						"",
						true,
					)));
				}
				Kind::Text if row == Row::Relay => {
					let mut kb = Keyboard::new(
						KbPurpose::Relay,
						tr(l, "Relay"),
						tr(l, "The address of a Pulsar relay, like relay.example.com:21116. Leave it empty for Pulsar\u{2019}s own."),
						&self.settings.relay,
						false,
					);
					kb.allow_empty = true;
					self.modal = Some(Modal::Keyboard(kb));
				}
				Kind::Info if row == Row::VibrationTest && self.row_enabled(row) => self.act(Action::TestVibration),
				Kind::Info if row == Row::Console => self.rename_console(),
				Kind::Info if row == Row::UpdateNow => {
					if self.app.update.version().is_some() {
						self.show_update();
					} else {
						self.act(Action::UpdateCheckNow);
					}
				}
				Kind::Info if row == Row::HostTotp && !self.settings.host_totp => {
					self.flow.totp_focus = 1;
					self.act(Action::TotpBegin);
				}
				Kind::Info if row == Row::HostTotp => {
					self.modal = Some(Modal::Dialog(crate::modal::Dialog::new(
						crate::modal::DialogKind::TotpOff,
						tr(l, "Turn the two-factor code off?"),
						tr(l, "Devices connect with the password alone again."),
						&[
							(tr(l, "Keep"), crate::widgets::Btn::Neutral),
							(tr(l, "Turn off"), crate::widgets::Btn::Danger),
						],
					)));
				}
				Kind::Info if row == Row::OssLicenses => self.modal = Some(Modal::Licenses(crate::modal::Licenses::default())),
				Kind::Info if row == Row::HostPaired && !self.app.paired.is_empty() => {
					self.modal = Some(Modal::Dialog(crate::modal::Dialog::paired_list(
						l,
						&self.app.paired,
						self.app.now_unix,
					)));
				}
				Kind::Text if self.row_enabled(row) => {
					let current = self.settings.host_password.clone().unwrap_or_default();
					let mut kb = Keyboard::new(
						KbPurpose::HostPassword,
						tr(l, "Hosting password"),
						tr(l, "Devices type this to connect. Leave it empty to remove the password."),
						&current,
						true,
					);
					kb.allow_empty = true;
					self.modal = Some(Modal::Keyboard(kb));
				}
				_ => {}
			},
			_ => {}
		}
	}

	fn open_settings_search(&mut self) {
		let l = self.lang();
		let mut kb = Keyboard::new(
			KbPurpose::SettingsSearch,
			tr(l, "Search settings"),
			tr(l, "A word from a setting\u{2019}s name or its help. Leave it empty to see the tabs again."),
			&self.setv.search,
			false,
		);
		kb.allow_empty = true;
		self.modal = Some(Modal::Keyboard(kb));
	}

	pub(crate) fn draw_settings(&self, s: &mut Scene) -> Option<FocusTarget> {
		let l = s.lang;
		title_bar(s, tr(l, "Settings"), "");
		let mut focus = None;

		// Tab bar, with the shoulder buttons that switch it.
		let mut x = SAFE_X;
		x += widgets::glyph(s, Glyph::L1, x, TABS_CY, MUTED) + 20;
		for (i, (name, _)) in TABS.iter().enumerate() {
			let name = tr(l, name);
			let tw = s.measure(Face::Strong, T_BODY, name);
			let r = R::new(x, TABS_CY - 30, tw + 56, 60);
			s.hit(r, crate::ui::Hit::Tab(i));
			let active = i == self.setv.tab && self.setv.search.is_empty();
			if active {
				s.rrect(r, 30, ACCENT_SOFT);
				if self.setv.in_tabs {
					focus = Some(FocusTarget {
						r,
						rad: 30,
						scope: 0x70,
					});
				}
			}
			s.text(
				r.x + 28,
				base(r.y, r.h, T_BODY),
				Face::Strong,
				T_BODY,
				if active { TEXT } else { MUTED },
				name,
			);
			// Something to look at in this tab: a small dot in the Pulsar colour at the top right of its name
			// (an update offered; unattended access on).
			let notable = match TABS[i].0 {
				"Updates" => self.app.update.version().is_some(),
				"Hosting" => self.settings.host_unattended,
				_ => false,
			};
			if notable {
				// Right at the end of the word, a little above it.
				let (dx, dy) = ((r.x + 28 + tw + 9) as f32, (r.y + 17) as f32);
				s.circle(dx, dy, 7.0, SURFACE);
				s.circle(dx, dy, 5.0, ACCENT_HI);
			}
			x += r.w + 8;
		}
		widgets::glyph(s, Glyph::R1, x + 12, TABS_CY, MUTED);

		// Rows (the ones on screen), with a scroll bar when there are more.
		let rows = self.settings_rows();
		if !self.setv.search.is_empty() {
			let label = trf(l, "Search: {}", &[&self.setv.search]);
			let pw = widgets::pill_width(s, &label, false);
			widgets::pill(s, SAFE_R - pw, TABS_CY - widgets::PILL_H / 2, &label, ACCENT_FG, ACCENT_SOFT, None);
		}
		if rows.is_empty() {
			s.text(ROW_X, ROWS_Y + 60, Face::Body, T_BODY, MUTED, tr(l, "No setting has these words."));
			widgets::hint_bar(s, &[(Glyph::Triangle, tr(l, "Search")), (Glyph::Circle, tr(l, "Back"))]);
			return None;
		}
		let sel = self.setv.row.min(rows.len() - 1);
		let first = self.setv.first.min(rows.len().saturating_sub(1));
		if rows.len() > VISIBLE {
			let track = R::new(ROW_X + ROW_W + 14, ROWS_Y, 6, VISIBLE as i32 * (ROW_H + ROW_GAP) - ROW_GAP);
			s.rrect(track, 3, SURFACE);
			let h = (track.h * VISIBLE as i32 / rows.len() as i32).max(40);
			let y = track.y + (track.h - h) * first as i32 / (rows.len() - VISIBLE).max(1) as i32;
			s.rrect(R::new(track.x, y, track.w, h), 3, MUTED);
		}
		for (i, row) in rows.iter().enumerate().skip(first).take(VISIBLE) {
			let r = R::new(ROW_X, ROWS_Y + (i - first) as i32 * (ROW_H + ROW_GAP), ROW_W, ROW_H);
			let focused = !self.setv.in_tabs && i == sel;
			self.draw_row(s, *row, r, focused);
			s.hit(r, crate::ui::Hit::Row(i));
			if focused {
				focus = Some(FocusTarget {
					r,
					rad: 20,
					scope: 0x70,
				});
			}
		}

		// Help for the focused row (or the first one while the tab bar has the focus).
		let shown = rows[sel];
		s.rrect(HELP, RADIUS, SURFACE.a(150));
		s.stroke(HELP, RADIUS, 2, BORDER);
		let hx = HELP.x + 40;
		let hw = HELP.w - 80;
		let mut hy = HELP.y + 76;
		if self.setv.tab == TABS.len() - 1 && self.setv.search.is_empty() {
			widgets::mark(s, hx as f32 + 34.0, HELP.y as f32 + 78.0, 68.0, MARK);
			s.text(hx + 86, HELP.y + 96, Face::Display, 48, TEXT, "Pulsar");
			hy = s.text_wrap(
				hx,
				HELP.y + 176,
				Face::Body,
				T_SMALL,
				MUTED,
				tr(l, "Free, open-source remote desktop and game streaming."),
				hw,
				40,
				3,
				false,
			) + 44;
		}
		s.text_fit(hx, hy, Face::Display, T_CARD, TEXT, tr(l, label(shown)), hw);
		let text = tr(
			l,
			if self.row_enabled(shown) || shown != Row::HostPassword {
				help(shown)
			} else {
				"Not used while unattended access is on: nobody is asked for a password."
			},
		);
		s.text_wrap(
			hx,
			hy + 52,
			Face::Body,
			T_SMALL,
			MUTED,
			text,
			hw,
			40,
			8,
			false,
		);

		let mut hints: Vec<(Glyph, &str)> = Vec::new();
		if self.setv.in_tabs {
			hints.push((Glyph::Dpad, tr(l, "Switch tab")));
		} else {
			match kind(shown) {
				Kind::Choice => {
					hints.push((Glyph::Dpad, tr(l, "Change")));
					hints.push((Glyph::Cross, tr(l, "Choose")));
				}
				Kind::Toggle => hints.push((Glyph::Cross, tr(l, "Switch"))),
				Kind::Text if self.row_enabled(shown) => hints.push((Glyph::Cross, tr(l, "Edit"))),
				Kind::Info if shown == Row::UpdateNow => hints.push((Glyph::Cross, tr(l, "Check"))),
				Kind::Info if shown == Row::Console => hints.push((Glyph::Cross, tr(l, "Rename"))),
				Kind::Info if shown == Row::VibrationTest => hints.push((Glyph::Cross, tr(l, "Test"))),
				Kind::Info if shown == Row::HostTotp => hints.push((
					Glyph::Cross,
					tr(
						l,
						if self.settings.host_totp {
							"Turn off"
						} else {
							"Set up"
						},
					),
				)),
				Kind::Info if shown == Row::HostPaired && !self.app.paired.is_empty() => {
					hints.push((Glyph::Cross, tr(l, "Manage")))
				}
				Kind::Info if shown == Row::OssLicenses => hints.push((Glyph::Cross, tr(l, "View"))),
				_ => {}
			}
		}
		hints.push((Glyph::Triangle, tr(l, "Search")));
		hints.push((Glyph::Circle, tr(l, if self.setv.search.is_empty() { "Back" } else { "Clear search" })));
		widgets::hint_bar(s, &hints);
		focus
	}

	fn draw_row(&self, s: &mut Scene, row: Row, r: R, focused: bool) {
		let l = s.lang;
		let enabled = self.row_enabled(row);
		s.rrect(r, 20, if focused { SURFACE3 } else { SURFACE });
		let by = base(r.y, r.h, T_BODY);
		let ink = if enabled { TEXT } else { FAINT };
		let lw = s.text(r.x + 32, by, Face::Strong, T_BODY, ink, tr(l, label(row)));
		let right = r.right() - 32;
		let room = r.w - 64 - lw - 40;
		match kind(row) {
			Kind::Choice => {
				let value = self.row_value(row);
				if focused {
					let (i, n) = (self.row_index(row), self.row_options(row).len());
					let vw = s.measure(Face::Strong, T_BODY, &value);
					let cy = r.cy() as f32;
					widgets::icon_chevron(
						s,
						right as f32 - 8.0,
						cy,
						1.0,
						if i + 1 < n { TEXT } else { FAINT },
					);
					s.text(right - 40 - vw, by, Face::Strong, T_BODY, TEXT, &value);
					widgets::icon_chevron(
						s,
						(right - 40 - vw - 32) as f32,
						cy,
						-1.0,
						if i > 0 { TEXT } else { FAINT },
					);
				} else {
					s.text_r(right, by, Face::Body, T_BODY, MUTED, &value);
				}
			}
			Kind::Toggle => {
				let on = self.row_toggle(row);
				widgets::switch(
					s,
					right - widgets::SWITCH_W,
					r.cy() - widgets::SWITCH_H / 2,
					on,
					enabled,
				);
				// The relay on this PS5: where the other devices find it.
				if row == Row::LocalRelay {
					let (text, ink) = match &self.app.local_relay {
						LocalRelay::Off => (String::new(), MUTED),
						LocalRelay::Starting => (tr(l, "Starting\u{2026}").to_string(), MUTED),
						LocalRelay::On(addr) => (addr.clone(), OK_FG),
						LocalRelay::Failed(e) => (e.clone(), DANGER_FG),
					};
					if !text.is_empty() {
						let room = right - widgets::SWITCH_W - 32 - (r.x + lw + 64);
						let text = s.fonts.fit(Face::Body, T_BODY, &text, room.max(80));
						s.text_r(right - widgets::SWITCH_W - 32, by, Face::Body, T_BODY, ink, &text);
					}
				}
			}
			Kind::Text if row == Row::Relay || row == Row::RelaySignIn => {
				widgets::icon_chevron(
					s,
					right as f32 - 8.0,
					r.cy() as f32,
					1.0,
					if focused { TEXT } else { FAINT },
				);
				let value = s
					.fonts
					.fit(Face::Body, T_BODY, &self.row_value(row), room - 40);
				s.text_r(
					right - 40,
					by,
					Face::Body,
					T_BODY,
					if focused { TEXT } else { MUTED },
					&value,
				);
			}
			Kind::Text => {
				let set = self
					.settings
					.host_password
					.as_ref()
					.is_some_and(|p| !p.is_empty());
				let cx = right as f32 - 8.0;
				widgets::icon_chevron(
					s,
					cx,
					r.cy() as f32,
					1.0,
					if enabled && focused { TEXT } else { FAINT },
				);
				if set && enabled {
					for d in 0..6 {
						s.circle(
							(right - 52 - d * 22) as f32,
							r.cy() as f32,
							6.0,
							if focused { TEXT } else { MUTED },
						);
					}
				} else {
					let label = tr(l, if set { "Set" } else { "Not set" });
					s.text_r(
						right - 40,
						by,
						Face::Body,
						T_BODY,
						if enabled { MUTED } else { FAINT },
						label,
					);
				}
			}
			// An update offered: the version in use, then a button for the update (Cross on the row opens it).
			Kind::Info if row == Row::UpdateNow && self.app.update.version().is_some() => {
				let v = self.app.update.version().unwrap_or_default();
				let label = trf(l, "Update {}", &[v]);
				let bw = s.measure(Face::Strong, T_BODY, &label) + 64;
				let b = R::new(right - bw, r.y + (r.h - 60) / 2, bw, 60);
				widgets::button(s, b, &label, widgets::Btn::Primary, false, true);
			}
			Kind::Info => {
				let value = s.fonts.fit(Face::Body, T_BODY, &self.row_value(row), room);
				s.text_r(right, by, Face::Body, T_BODY, MUTED, &value);
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::tidy_relay;

	#[test]
	fn relay_addresses() {
		let some = |t: &str| Some(t.to_string());
		assert_eq!(tidy_relay("relay.example.com:21116"), some("relay.example.com:21116"));
		assert_eq!(tidy_relay("  my-relay.lan  "), some("my-relay.lan"));
		assert_eq!(tidy_relay("192.168.1.20:4000"), some("192.168.1.20:4000"));
		assert_eq!(tidy_relay("[fe80::1]:21116"), some("[fe80::1]:21116"));
		// Empty goes back to Pulsar's relay.
		assert_eq!(tidy_relay(""), some("relay.pulsardesk.com:21116"));
		assert_eq!(tidy_relay("   "), some("relay.pulsardesk.com:21116"));
		for bad in ["relay.example.com:", ":21116", "relay.example.com:0", "relay.example.com:70000", "relay.example.com:port", "my relay", "relay/path", "...", "http://relay"] {
			assert_eq!(tidy_relay(bad), None, "{bad}");
		}
	}
}
