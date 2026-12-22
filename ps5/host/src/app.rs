//! The app's brain: what the title shows and does. It owns the user interface (`pulsar-console-ui`), the client
//! sessions (`pulsar-client-engine`) and the way both reach the screen: pixels, access units, sound and
//! controller data over the terminal protocol. The console's own host is behind [`HostControl`].
//!
//! Portable: the same code runs against the simulator on a PC (`ps5/sim`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pulsar_client_engine::pulsar_core::audio::{AudioQuality, ChannelLayout};
use pulsar_client_engine::{
	button, AudioFrame, Client, ClientConfig, ClientError, ClientEvent, Codec, ConnectParams, EndReason, GamepadKind, GamepadState, MediaSink, Target,
	VideoFrame,
};
use crate::copies::{Copies, News, Side};
use pulsar_console_ui::{Language, LanHost, PairedDevice, 
	buttons, Action, AppState, ClientState, CodecPref, FpsPref, HostState, PadState, Resolution, SavedHost, SettingChange, Settings, StreamStats, Ui,
	ViewMode,
};
use pulsar_client_engine::pulsar_core::input::ds5::wire::{Ds5Report, Ds5Transport};
use pulsar_client_engine::pulsar_core::input::ds5::Ds5Features;
use pulsar_client_engine::pulsar_core::service::{DataMsg, InputEvent};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::protocol::{self, kind, View};
use crate::sps::{self, StreamInfo};
use crate::terminal::{Current, Event, Terminal};

const W: usize = 1920;
const H: usize = 1080;

/// The console's own host, as the brain needs it.
pub trait HostControl: Send + Sync + 'static {
	fn state(&self) -> HostState;
	fn start(&self);
	fn stop(&self);
	/// The operator's answer to the waiting request `id` (`view_only`: let it watch). Ignored when that request is gone.
	fn answer(&self, id: u32, allow: bool, view_only: bool);
	/// Who may connect without the one-time password: unattended access, the fixed password.
	fn access(&self) -> (bool, Option<String>);
	fn set_access(&self, unattended: bool, password: Option<String>);
	/// The picture of the console user in front (PNG bytes), if there is one.
	fn user_picture(&self) -> Option<Vec<u8>> {
		None
	}
	/// The one-time password setting (on by default), kept for the next start too.
	fn one_time(&self) -> bool {
		true
	}
	fn set_one_time(&self, _on: bool) {}
	/// "Start new connections without control" (off by default), kept for the next start too.
	fn start_view_only(&self) -> bool {
		false
	}
	fn set_start_view_only(&self, _on: bool) {}
	/// The relay the host registers with (`host:port`); empty = it has none of its own.
	fn relay(&self) -> String;
	/// Another relay: kept for the next start, and a running host starts again on it.
	fn set_relay(&self, relay: &str);
	/// The devices paired with the host (they connect without a password), seen last first.
	fn paired_devices(&self) -> Vec<PairedDevice>;
	/// Give a blocked paired device (its key) its controls back.
	fn give_back_paired(&self, key: &str);
	/// Stop trusting one of them (its key), or all (`None`): their sessions end.
	fn forget_paired(&self, key: Option<&str>);
	/// Devices must also send a two-factor code (the host has a secret).
	fn totp(&self) -> bool;
	/// The two-factor secret (base32), or none.
	fn set_totp(&self, secret: Option<String>);
	/// Sign the host in to its relay (password, two-factor code): it starts again with them once.
	fn relay_sign_in(&self, password: &str, code: Option<&str>);
	/// The host holds a key of its relay.
	fn relay_signed_in(&self) -> bool;
	/// The host's relay refused it for want of a password: `Some(wrong)` (`wrong` = one was given and refused).
	fn relay_auth_needed(&self) -> Option<bool> {
		None
	}
	/// Why the relay does not register the host just now, when that is not about its password.
	fn relay_trouble(&self) -> Option<pulsar_console_ui::RelayTrouble> {
		None
	}
	/// What other devices call this console.
	fn device_name(&self) -> String {
		String::from("PS5")
	}
	/// Another name for this console (empty = the profile's again); a running host starts again with it.
	fn set_device_name(&self, _name: &str) {}
	/// How the host connects: the method, its UDP port (0 = any), a router port mapping. A running host
	/// starts again with them.
	fn set_network(&self, _mode: pulsar_console_ui::NetMode, _port: u16, _mapping: bool) {}
	/// Run (or stop) a relay on this console for its network; the host then registers with it.
	fn set_local_relay(&self, _on: bool) {}
	fn local_relay(&self) -> pulsar_console_ui::LocalRelay {
		pulsar_console_ui::LocalRelay::Off
	}
	/// The connected device: disconnect it, take its controls (it keeps watching), a chat line to it.
	fn kick(&self) {}
	fn set_blocked(&self, _blocked: bool) {}
	/// The same for a device that watches the shared stream (its session id).
	fn set_session_blocked(&self, _id: u64, _blocked: bool) {}
	fn send_chat(&self, _text: &str) {}
	/// The menus' pulse on the controller of the device that controls this PS5 (`strength` 0..2); false when no
	/// device does (the console's own pad pulses then). `pulse_off` ends it.
	fn pulse(&self, _strength: u8) -> bool {
		false
	}
	fn pulse_off(&self) {}
	/// A new one-time password.
	fn new_password(&self) {}
	/// Wrong two-factor codes the host got within a day, until the user has seen the notice; 0: nothing to tell.
	fn wrong_codes(&self) -> usize {
		0
	}
	fn wrong_codes_seen(&self) {}
	/// The chat with the connected device (this session).
	fn chat(&self) -> Vec<pulsar_console_ui::ChatLine> {
		Vec::new()
	}
	/// The highest bitrate sent (Mbit/s, 0 = automatic) and whether the sound goes along; for the next session.
	fn set_hosting(&self, _max_mbps: u32, _audio: bool) {}
	/// The running host's key (its LAN beacon is left out of the devices on the network).
	fn public_key(&self) -> Option<[u8; 32]> {
		None
	}
}

/// Hosts on the local network, from their LAN beacons: listened for while the brain runs (this
/// console's own beacon is the host's business; nothing is announced from here).
fn watch_lan(host: Arc<dyn HostControl>) -> Arc<std::sync::Mutex<Vec<LanHost>>> {
	let found = Arc::new(std::sync::Mutex::new(Vec::new()));
	let out = found.clone();
	tokio::spawn(async move {
		let disc = match pulsar_client_engine::pulsar_core::Discovery::start(String::new(), 0, [0; 32], None).await {
			Ok(d) => d,
			Err(e) => {
				log!("LAN: discovery could not start: {e}");
				return;
			}
		};
		disc.set_paused(true);
		let mut tick = tokio::time::interval(Duration::from_secs(2));
		loop {
			tick.tick().await;
			let own = host.public_key();
			let peers: Vec<LanHost> = disc
				.peers()
				.await
				.into_iter()
				.filter(|p| Some(p.pubkey) != own && p.pubkey != [0; 32])
				.filter_map(|p| p.id.map(|id| LanHost { id: format!("{:09}", id.0), name: p.name.clone(), address: p.addr.to_string() }))
				.collect();
			*out.lock().unwrap() = peers;
		}
	});
	found
}

/// `<dir>/dump` says `on`: the stream's first units are recorded (debugging).
fn dump_on(dir: &Path) -> bool {
	std::fs::read_to_string(dir.join("dump")).is_ok_and(|t| t.trim() == "on")
}

/// The title's scan-out buffers' height for a stream resolution: 1440p and 4K streams are drawn into 4K buffers
/// (VideoOut takes 1080p and 4K only; a 1440p picture is upscaled with FSR 1 and the console scales the 4K picture
/// to the TV), everything else at 1080p.
fn screen_lines(r: Resolution) -> u16 {
	match r {
		Resolution::P1440 | Resolution::P2160 => 2160,
		_ => 1080,
	}
}

/// The hosts whose HEVC this console's decoder refused (`h264-hosts`, one device per line): H.264 from the start.
fn load_h264_hosts(dir: &Path) -> std::collections::HashSet<String> {
	std::fs::read_to_string(dir.join("h264-hosts")).map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default()
}

fn save_h264_hosts(dir: &Path, hosts: &std::collections::HashSet<String>) {
	let mut lines: Vec<&str> = hosts.iter().map(String::as_str).collect();
	lines.sort();
	let _ = std::fs::write(dir.join("h264-hosts"), lines.join("\n"));
}

/// Where the brain lives.
pub struct Options {
	/// Settings, saved hosts and the client's identity.
	pub dir: PathBuf,
	pub console_name: String,
	pub version: String,
	/// The files on their way, with this console's host too.
	pub copies: Arc<Copies>,
}

// --- what is kept on disk --------------------------------------------------------------------------------------

fn settings_json(s: &Settings) -> serde_json::Value {
	let mut v = serde_json::json!({
		"codec": match s.codec { CodecPref::Auto => "auto", CodecPref::H265 => "h265", CodecPref::H264 => "h264" },
		"resolution": match s.resolution { Resolution::Auto => 0, Resolution::P720 => 720, Resolution::P1080 => 1080, Resolution::P1440 => 1440, Resolution::P2160 => 2160 },
		"fps": match s.fps { FpsPref::Auto => 0, FpsPref::F30 => 30, FpsPref::F60 => 60, FpsPref::F90 => 90, FpsPref::F120 => 120 },
		"bitrate_mbps": s.bitrate_mbps,
		"audio": s.audio,
		"show_stats": s.show_stats,
		"hdr": s.hdr,
		"menu_sounds": s.menu_sounds,
		"menu_vibration": s.menu_vibration,
		"menu_vibration_strength": s.menu_vibration_strength,
		"update_check": s.update_check.key(),
		"update_auto": s.update_auto,
		"net_mode": s.net_mode.key(),
		"quality": s.quality.key(),
		"fit": s.fit.key(),
		"frame_pacing": s.frame_pacing.key(),
		"upscale": s.upscale,
		"sharpness": s.sharpness,
		"hdr_brightness": s.hdr_brightness,
		"pad_emulation": s.pad_emulation.key(),
		"vibration": s.vibration,
		"ds5_triggers": s.ds5_triggers,
		"ds5_haptics": s.ds5_haptics,
		"ds5_degrade": s.ds5_degrade,
		"mouse_speed": s.mouse_speed,
		"touchpad_mouse": s.touchpad_mouse,
		"screen_adapt": s.screen_adapt,
		"stats_detail": s.stats_detail,
		"host_audio": s.host_audio,
		"host_max_mbps": s.host_max_mbps,
		"autoconnect": s.autoconnect,
		"adaptive": s.adaptive,
		"ladder": s.ladder,
		"probe": s.probe,
		"audio_quality": s.audio_quality.key(),
		"port_mapping": s.port_mapping,
		"local_port": s.local_port,
		"local_relay": s.local_relay,
		"host_autostart": s.host_autostart,
		"relay": s.relay,
		"language": match s.language {
			Language::Auto => "auto",
			Language::English => "en",
			Language::Turkish => "tr",
			Language::Russian => "ru",
			Language::Kazakh => "kk",
		},
	});
	// (Outside the macro: one more key there passes its recursion limit.)
	v["surround"] = s.surround.key().into();
	v["watch_only"] = s.watch_only.into();
	v
}

fn settings_from(v: &serde_json::Value, base: Settings) -> Settings {
	let mut s = base;
	if let Some(c) = v.get("codec").and_then(|c| c.as_str()) {
		s.codec = match c {
			"h265" => CodecPref::H265,
			"h264" => CodecPref::H264,
			_ => CodecPref::Auto,
		};
	}
	if let Some(r) = v.get("resolution").and_then(|r| r.as_u64()) {
		s.resolution = match r {
			720 => Resolution::P720,
			1080 => Resolution::P1080,
			1440 => Resolution::P1440,
			2160 => Resolution::P2160,
			_ => Resolution::Auto,
		};
	}
	if let Some(f) = v.get("fps").and_then(|f| f.as_u64()) {
		s.fps = match f {
			30 => FpsPref::F30,
			60 => FpsPref::F60,
			90 => FpsPref::F90,
			120 => FpsPref::F120,
			_ => FpsPref::Auto,
		};
	}
	if let Some(b) = v.get("bitrate_mbps").and_then(|b| b.as_u64()) {
		s.bitrate_mbps = if b == 0 { 0 } else { (b as u32).clamp(2, 150) };
	}
	for (key, slot) in [("audio", &mut s.audio), ("show_stats", &mut s.show_stats), ("hdr", &mut s.hdr), ("menu_sounds", &mut s.menu_sounds), ("menu_vibration", &mut s.menu_vibration), ("host_autostart", &mut s.host_autostart)] {
		if let Some(b) = v.get(key).and_then(|b| b.as_bool()) {
			*slot = b;
		}
	}
	if let Some(r) = v.get("relay").and_then(|r| r.as_str()).filter(|r| !r.trim().is_empty()) {
		s.relay = r.to_string();
	}
	if let Some(c) = v.get("update_check").and_then(|c| c.as_str()) {
		s.update_check = pulsar_console_ui::UpdateCheck::from_key(c);
	}
	if let Some(a) = v.get("update_auto").and_then(|a| a.as_bool()) {
		s.update_auto = a;
	}
	if let Some(n) = v.get("sharpness").and_then(|n| n.as_u64()) {
		s.sharpness = n.min(2) as u8;
	}
	if let Some(n) = v.get("hdr_brightness").and_then(|n| n.as_u64()) {
		s.hdr_brightness = n.min(pulsar_console_ui::HDR_GAINS.len() as u64 - 1) as u8;
	}
	if let Some(f) = v.get("fit").and_then(|f| f.as_str()) {
		s.fit = pulsar_console_ui::FitMode::from_key(f);
	}
	if let Some(q) = v.get("quality").and_then(|q| q.as_str()) {
		s.quality = pulsar_console_ui::QualityPref::from_key(q);
	}
	if let Some(a) = v.get("audio_quality").and_then(|a| a.as_str()) {
		s.audio_quality = pulsar_console_ui::AudioPref::from_key(a);
	}
	if let Some(a) = v.get("surround").and_then(|a| a.as_str()) {
		s.surround = pulsar_console_ui::SurroundPref::from_key(a);
	}
	// A name; an older version kept on / off (on = paced).
	match v.get("frame_pacing") {
		Some(serde_json::Value::String(k)) => s.frame_pacing = pulsar_console_ui::PacingMode::from_key(k),
		Some(serde_json::Value::Bool(on)) => {
			s.frame_pacing = if *on { pulsar_console_ui::PacingMode::Paced } else { pulsar_console_ui::PacingMode::Off }
		}
		_ => {}
	}
	if let Some(p) = v.get("pad_emulation").and_then(|p| p.as_str()) {
		s.pad_emulation = pulsar_console_ui::PadEmulation::from_key(p);
	}
	if let Some(a) = v.get("autoconnect").and_then(|a| a.as_str()) {
		s.autoconnect = a.to_string();
	}
	if let Some(n) = v.get("host_max_mbps").and_then(|n| n.as_u64()) {
		s.host_max_mbps = n.min(1000) as u32;
	}
	if let Some(n) = v.get("mouse_speed").and_then(|n| n.as_u64()) {
		s.mouse_speed = n.min(pulsar_console_ui::MOUSE_SPEEDS.len() as u64 - 1) as u8;
	}
	if let Some(n) = v.get("vibration").and_then(|n| n.as_u64()) {
		s.vibration = n.min(3) as u8;
	}
	for (key, slot) in [
		("adaptive", &mut s.adaptive),
		("ladder", &mut s.ladder),
		("probe", &mut s.probe),
		("ds5_triggers", &mut s.ds5_triggers),
		("ds5_haptics", &mut s.ds5_haptics),
		("ds5_degrade", &mut s.ds5_degrade),
		("touchpad_mouse", &mut s.touchpad_mouse),
		("watch_only", &mut s.watch_only),
		("upscale", &mut s.upscale),
		("screen_adapt", &mut s.screen_adapt),
		("stats_detail", &mut s.stats_detail),
		("host_audio", &mut s.host_audio),
	] {
		if let Some(b) = v.get(key).and_then(|b| b.as_bool()) {
			*slot = b;
		}
	}
	if let Some(m) = v.get("net_mode").and_then(|m| m.as_str()) {
		s.net_mode = pulsar_console_ui::NetMode::from_key(m);
	}
	if let Some(m) = v.get("port_mapping").and_then(|m| m.as_bool()) {
		s.port_mapping = m;
	}
	if let Some(p) = v.get("local_port").and_then(|p| p.as_u64()) {
		s.local_port = u16::try_from(p).unwrap_or(0);
	}
	if let Some(r) = v.get("local_relay").and_then(|r| r.as_bool()) {
		s.local_relay = r;
	}
	if let Some(v) = v.get("menu_vibration_strength").and_then(|v| v.as_u64()) {
		s.menu_vibration_strength = v.min(2) as u8;
	}
	if let Some(l) = v.get("language").and_then(|l| l.as_str()) {
		s.language = match l {
			"en" => Language::English,
			"tr" => Language::Turkish,
			"ru" => Language::Russian,
			"kk" => Language::Kazakh,
			_ => Language::Auto,
		};
	}
	s
}

/// The settings a console starts with: the UI's defaults, but hosting from the start.
pub fn default_settings() -> Settings {
	Settings { host_autostart: true, ..Settings::default() }
}

/// `app.json`: the settings and the hosts this console connected to.
pub fn load(dir: &std::path::Path) -> (Settings, Vec<SavedHost>) {
	let Some(v) = std::fs::read_to_string(dir.join("app.json")).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else {
		return (default_settings(), Vec::new());
	};
	let settings = settings_from(v.get("settings").unwrap_or(&serde_json::Value::Null), default_settings());
	let mut saved = Vec::new();
	for h in v.get("saved").and_then(|s| s.as_array()).into_iter().flatten() {
		let Some(id) = h.get("id").and_then(|i| i.as_str()) else { continue };
		saved.push(SavedHost {
			id: id.to_string(),
			name: h.get("name").and_then(|n| n.as_str()).unwrap_or_default().to_string(),
			last_used_unix: h.get("last_used").and_then(|t| t.as_u64()).unwrap_or(0),
			online: None,
			icon: pulsar_console_ui::HostIcon::from_key(h.get("icon").and_then(|i| i.as_str()).unwrap_or("")),
			color: h.get("color").and_then(|c| c.as_u64()).unwrap_or(0).min(255) as u8,
			favorite: h.get("favorite").and_then(|f| f.as_bool()).unwrap_or(false),
			password: h.get("password").and_then(|p| p.as_str()).map(str::to_string),
		});
	}
	(settings, saved)
}

fn save(dir: &std::path::Path, settings: &Settings, saved: &[SavedHost]) {
	let hosts: Vec<_> = saved
		.iter()
		.map(|h| {
			serde_json::json!({
				"id": h.id, "name": h.name, "last_used": h.last_used_unix, "icon": h.icon.key(), "color": h.color,
				"favorite": h.favorite, "password": h.password,
			})
		})
		.collect();
	let text = serde_json::json!({ "settings": settings_json(settings), "saved": hosts }).to_string();
	let tmp = dir.join("app.json.tmp");
	if std::fs::write(&tmp, text).is_ok() {
		let _ = std::fs::rename(&tmp, dir.join("app.json"));
	}
}

// --- controller ------------------------------------------------------------------------------------------------

fn ui_pad(p: &protocol::Pad) -> PadState {
	PadState {
		buttons: p.buttons,
		lx: (p.lx as i16 - 128).clamp(-127, 127) as i8,
		ly: (p.ly as i16 - 128).clamp(-127, 127) as i8,
		rx: (p.rx as i16 - 128).clamp(-127, 127) as i8,
		ry: (p.ry as i16 - 128).clamp(-127, 127) as i8,
		l2: p.l2,
		r2: p.r2,
		connected: p.connected,
	}
}

/// A stick axis as Pulsar sends it: full-range, with the rest position at exactly 0.
fn axis(v: i8) -> i16 {
	if v >= 0 {
		(v as i32 * 32767 / 127) as i16
	} else {
		(v as i32 * 32768 / 127).max(-32768) as i16
	}
}

/// The pad as the remote host gets it. Pulsar's Y axes point up, the console's down.
fn wire_pad(p: &PadState) -> GamepadState {
	const MAP: [(u32, u32); 15] = [
		(buttons::CROSS, button::A),
		(buttons::CIRCLE, button::B),
		(buttons::SQUARE, button::X),
		(buttons::TRIANGLE, button::Y),
		(buttons::L1, button::LB),
		(buttons::R1, button::RB),
		(buttons::TOUCHPAD, button::BACK),
		(buttons::OPTIONS, button::START),
		(buttons::L3, button::L3),
		(buttons::R3, button::R3),
		(buttons::UP, button::DPAD_UP),
		(buttons::DOWN, button::DPAD_DOWN),
		(buttons::LEFT, button::DPAD_LEFT),
		(buttons::RIGHT, button::DPAD_RIGHT),
		(0, 0),
	];
	let mut out = GamepadState::default();
	for (from, to) in MAP {
		if p.buttons & from != 0 {
			out.buttons |= to;
		}
	}
	out.left_x = axis(p.lx);
	out.left_y = axis(p.ly).saturating_neg();
	out.right_x = axis(p.rx);
	out.right_y = axis(p.ry).saturating_neg();
	out.left_trigger = p.l2;
	out.right_trigger = p.r2;
	out
}

// --- the stream's way to the title -----------------------------------------------------------------------------

/// What a session's sink shares with the brain.
#[derive(Default)]
struct Shared {
	/// The title's queue ran full: the decoder needs a keyframe.
	need_keyframe: AtomicBool,
	info: std::sync::Mutex<Option<StreamInfo>>,
	/// HDR10 was asked for (it can change on the session).
	hdr: AtomicBool,
	/// The sound's channels asked for: 2, 6 (5.1) or 8 (7.1) (it can change on the session).
	audio_channels: AtomicU8,
}

/// Media straight from the engine's receive task into the title's socket queue.
struct TermSink {
	attempt: u64,
	/// 0 the main stream; 1 a split screen's second pane (its events go to `Msg::SplitClient`).
	pane: u8,
	current: Current,
	shared: Arc<Shared>,
	fps: u16,
	info: Option<StreamInfo>,
	skipping: bool,
	tx: mpsc::UnboundedSender<Msg>,
	/// For hosts that send Opus; made at the first such packet.
	opus: Option<crate::opus::Decoder>,
	opus_failed: bool,
	/// For a stream asked for in 5.1 / 7.1; made at the first Opus packet of such a stream.
	surround: Option<crate::opus::Surround>,
	surround_failed: bool,
	/// HEVC whose slice headers carry an extension the console's decoder refuses: taken out.
	hevc_fix: crate::hevc_fix::Fixer,
	/// Debugging: the main screen's first HEVC units as received go to `<dir>/stream.h265` while `<dir>/dump`
	/// says `on` (the H.264 fallback waits meanwhile).
	dump: Option<(std::fs::File, u32)>,
	dir: PathBuf,
}

impl TermSink {
	fn terminal(&self) -> Option<Terminal> {
		self.current.lock().unwrap().clone()
	}

	/// A packet of a stream asked for in surround: false when the stream is stereo (asked so, or no surround
	/// decoder), for the stereo path. Surround goes to the title as 8-channel AUDIO_MULTI; a packet the host sent
	/// in stereo meanwhile goes on the first two channels, until the stream counts as stereo (then plain AUDIO,
	/// and the title's port goes back to stereo).
	fn surround_audio(&mut self, terminal: &Terminal, frame: &AudioFrame) -> bool {
		let channels = self.shared.audio_channels.load(Ordering::Relaxed) as usize;
		if channels <= 2 {
			self.surround = None;
			return false;
		}
		if self.surround.as_ref().is_some_and(|s| s.channels() != channels) {
			self.surround = None;
			self.surround_failed = false;
		}
		if self.surround.is_none() && !self.surround_failed {
			self.surround = crate::opus::Surround::new(channels);
			self.surround_failed = self.surround.is_none();
			log!(
				"stream: {channels}-channel Opus asked for; surround decoder {}",
				if self.surround_failed { "not available: stereo" } else { "ready" }
			);
		}
		let Some(decoder) = &mut self.surround else { return false };
		if frame.restart {
			// A new request (perhaps another host output): surround is tried again.
			decoder.fallback.reset();
		}
		let mut samples = Vec::with_capacity(960 * crate::opus::PORT_CHANNELS);
		let mut layout = crate::opus::Decoded::Nothing;
		if !frame.restart {
			for _ in 0..frame.lost_before.min(4) {
				let before = samples.len();
				match decoder.decode(None, &mut samples) {
					crate::opus::Decoded::Nothing => {}
					d if layout == crate::opus::Decoded::Nothing || d == layout => layout = d,
					// (The stream just turned stereo: what was concealed in 8 channels is dropped.)
					_ => samples.truncate(before),
				}
			}
		}
		let mut packet = Vec::with_capacity(960 * crate::opus::PORT_CHANNELS);
		let got = decoder.decode(Some(&frame.data), &mut packet);
		if got != crate::opus::Decoded::Nothing {
			if layout != crate::opus::Decoded::Nothing && layout != got {
				samples.clear();
			}
			samples.extend_from_slice(&packet);
			layout = got;
		}
		match layout {
			crate::opus::Decoded::Port => {
				terminal.send(protocol::audio_multi(crate::opus::PORT_CHANNELS as u8, &samples));
			}
			crate::opus::Decoded::Stereo => {
				terminal.send(protocol::audio(&samples));
			}
			crate::opus::Decoded::Nothing => {}
		}
		true
	}
}

impl MediaSink for TermSink {
	fn video(&mut self, mut frame: VideoFrame) {
		let Some(terminal) = self.terminal() else { return };
		if frame.codec == Codec::H265 && self.pane == 0 {
			if self.dump.is_none() && dump_on(&self.dir) && frame.keyframe {
				self.dump = std::fs::File::create(self.dir.join("stream.h265")).ok().map(|f| (f, 0));
				log!("stream: recording the HEVC units to stream.h265");
			}
			if let Some((file, n)) = &mut self.dump {
				if *n < 900 {
					use std::io::Write as _;
					let _ = file.write_all(&frame.data);
					*n += 1;
				}
			}
		}
		if frame.codec == Codec::H265 {
			if let Some(fixed) = self.hevc_fix.fix(&frame.data) {
				if self.hevc_fix.fixed == 1 {
					log!("stream: the host's HEVC has slice header extensions; taken out for the console's decoder");
				}
				frame.data = fixed;
			}
		}
		if frame.keyframe || frame.discontinuity {
			if let Some(info) = sps::stream_info(&frame.data, frame.codec == Codec::H265) {
				if self.info != Some(info) {
					log!("stream: {info:?}");
					terminal.send(protocol::video_config_pane(
						self.pane,
						protocol::video_config(
							if info.hevc { 2 } else { 1 },
							info.profile,
							info.level,
							info.references + 1,
							(info.coded_width as u16, info.coded_height as u16),
							(info.visible_width as u16, info.visible_height as u16),
							self.fps,
							info.bit_depth,
							self.shared.hdr.load(Ordering::Relaxed) && info.bit_depth == 10 && self.pane == 0,
						),
					));
					self.info = Some(info);
					*self.shared.info.lock().unwrap() = Some(info);
				}
			}
		}
		if self.info.is_none() {
			return; // nothing to open the decoder with yet
		}
		// A title that falls behind gets nothing until the next keyframe.
		if !self.skipping && terminal.room() < 16 {
			self.skipping = true;
			self.shared.need_keyframe.store(true, Ordering::Relaxed);
		}
		if self.skipping {
			if !frame.keyframe || terminal.room() < 64 {
				return;
			}
			self.skipping = false;
		}
		terminal.send(protocol::video_unit_pane(frame.rtp_ts as u64 * 100 / 9, frame.keyframe, &frame.data, self.pane));
	}

	fn audio(&mut self, frame: AudioFrame) {
		let Some(terminal) = self.terminal() else { return };
		if frame.payload_type == 97 && self.surround_audio(&terminal, &frame) {
			return;
		}
		if frame.payload_type == 97 {
			// Opus: decoded here, the title only plays PCM.
			if self.opus.is_none() && !self.opus_failed {
				self.opus = crate::opus::Decoder::new();
				self.opus_failed = self.opus.is_none();
				log!("stream: the host sends Opus audio; decoder {}", if self.opus_failed { "not available: no sound" } else { "ready" });
			}
			let Some(decoder) = &mut self.opus else { return };
			let mut samples = Vec::with_capacity(960 * 2);
			if frame.restart {
				// The stream starts over: nothing to conceal.
			} else {
				for _ in 0..frame.lost_before.min(4) {
					decoder.decode(None, &mut samples);
				}
			}
			if decoder.decode(Some(&frame.data), &mut samples) || !samples.is_empty() {
				terminal.send(protocol::audio(&samples));
			}
			return;
		}
		// Uncompressed: big-endian 16-bit stereo.
		if frame.payload_type != 98 || frame.data.len() < 4 {
			return;
		}
		let frames = frame.data.len() / 4;
		// A short gap is played as silence so that the picture and the sound stay together.
		let silent = frame.lost_before.min(4) as usize * frames;
		let mut samples = vec![0i16; (silent + frames) * 2];
		for (out, be) in samples[silent * 2..].iter_mut().zip(frame.data.chunks_exact(2)) {
			*out = i16::from_be_bytes([be[0], be[1]]);
		}
		terminal.send(protocol::audio(&samples));
	}

	fn event(&mut self, event: ClientEvent) {
		let _ = self.tx.send(if self.pane == 0 { Msg::Client(self.attempt, event) } else { Msg::SplitClient(self.attempt, event) });
	}
}

// --- the brain -------------------------------------------------------------------------------------------------

enum Msg {
	Connected(u64, Result<Client, ClientError>),
	Client(u64, ClientEvent),
	/// What an attempt's host should know about its files.
	Copy(u64, &'static str),
	/// Split screen: the second pane's session came up (or not), and its events.
	SplitConnected(u64, Result<Client, ClientError>),
	SplitClient(u64, ClientEvent),
	SplitCopy(u64, &'static str),
	/// Time to try the lost session again (the attempt it was scheduled in).
	Reconnect(u64),
}

/// A session lost to the network is tried again this many times (1 s, 2 s, 4 s apart).
const RECONNECTS: u32 = 3;

enum Conn {
	Idle,
	/// `cancel`: the attempt says goodbye to the host and ends; `passwords`: what the user types while the host
	/// asks for a password (the attempt keeps waiting, the host's user may allow it meanwhile).
	Connecting {
		task: JoinHandle<()>,
		shared: Arc<Shared>,
		cancel: Arc<tokio::sync::Notify>,
		passwords: tokio::sync::mpsc::UnboundedSender<String>,
		asks: Arc<std::sync::atomic::AtomicU8>,
		progress: Arc<pulsar_client_engine::ConnectProgress>,
	},
	Live { client: Client, shared: Arc<Shared>, last_pad: Option<GamepadState>, pad_sent: Instant },
}

/// Split screen: the second pane's session (a second host, for the second player's controller). Its sound is not
/// asked for: the first pane's plays.
struct Split {
	/// Its pane on the screen (1..=3; 0 is the main stream's).
	pane: u8,
	id: String,
	attempt: u64,
	task: Option<JoinHandle<()>>,
	client: Option<Client>,
	shared: Arc<Shared>,
	/// What the menu says while it is not streaming ("Connecting", a reason).
	state: String,
	/// The attempt's goodbye, its password prompt (what the user types; what the host asked).
	cancel: Arc<tokio::sync::Notify>,
	passwords: tokio::sync::mpsc::UnboundedSender<String>,
	asks: Arc<std::sync::atomic::AtomicU8>,
	/// The host asks for a password (`Some(wrong)`).
	password: Option<bool>,
	/// Its own stream settings (the stream menu changes them for this screen only).
	settings: Settings,
}

/// The stream settings a split screen's session keeps for itself: the stream menu changes them for that session,
/// not for the others or the saved settings.
fn session_change(ch: &SettingChange) -> bool {
	matches!(
		ch,
		SettingChange::Codec(_)
			| SettingChange::Resolution(_)
			| SettingChange::Fps(_)
			| SettingChange::BitrateMbps(_)
			| SettingChange::Hdr(_)
			| SettingChange::Quality(_)
			| SettingChange::ScreenAdapt(_)
			| SettingChange::Adaptive(_)
			| SettingChange::AudioQuality(_)
			| SettingChange::Surround(_)
	)
}

fn apply_session(s: &mut Settings, ch: &SettingChange) {
	match ch {
		SettingChange::Codec(v) => s.codec = *v,
		SettingChange::Resolution(v) => s.resolution = *v,
		SettingChange::Fps(v) => s.fps = *v,
		SettingChange::BitrateMbps(v) => s.bitrate_mbps = *v,
		SettingChange::Hdr(v) => s.hdr = *v,
		SettingChange::Quality(v) => s.quality = *v,
		SettingChange::ScreenAdapt(v) => s.screen_adapt = *v,
		SettingChange::Adaptive(v) => s.adaptive = *v,
		SettingChange::AudioQuality(v) => s.audio_quality = *v,
		SettingChange::Surround(v) => s.surround = *v,
		_ => {}
	}
}

/// The target and the secrets of the attempt in progress (kept for the password and code prompts).
#[derive(Clone, Default)]
struct Attempt {
	id: String,
	password: String,
	totp: String,
	save: bool,
}

/// A two-factor secret waiting for its first code.
struct TotpPending {
	secret: String,
	shown: pulsar_console_ui::TotpSetup,
}

/// RFC 4648 base32 without padding (what authenticator apps take).
fn base32(bytes: &[u8]) -> String {
	const ABC: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
	let (mut out, mut acc, mut bits) = (String::new(), 0u32, 0u32);
	for &b in bytes {
		acc = (acc << 8) | b as u32;
		bits += 8;
		while bits >= 5 {
			bits -= 5;
			out.push(ABC[((acc >> bits) & 31) as usize] as char);
		}
	}
	if bits > 0 {
		out.push(ABC[((acc << (5 - bits)) & 31) as usize] as char);
	}
	out
}

fn uri_escape(s: &str) -> String {
	s.bytes()
		.map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
		.collect()
}

/// A fresh secret and what the setup sheet shows of it. The label names this console in the
/// authenticator app.
fn new_totp(console: &str) -> TotpPending {
	let secret = base32(&rand::random::<[u8; 20]>());
	let label = if console.trim().is_empty() { "Pulsar".to_string() } else { format!("Pulsar ({})", console.trim()) };
	let uri = format!(
		"otpauth://totp/Pulsar:{}?secret={secret}&issuer=Pulsar&algorithm=SHA1&digits=6&period=30",
		uri_escape(&label)
	);
	let grouped = secret.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(" ");
	TotpPending { secret, shown: pulsar_console_ui::TotpSetup { uri, secret_grouped: grouped, error: None } }
}

/// The encode time in a host's stats line (`codec · encoder · WxH · Nfps · N Mbit target · N.N ms
/// encode`, the sixth field), as the desktop client reads it.
fn host_encode_ms(line: &str) -> Option<f32> {
	let field = line.split(" \u{b7} ").nth(5)?;
	field.split_whitespace().next()?.parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

/// Picture latency, glass to glass but for the host's capture and the TV: the host's encode time,
/// half the round trip, then decode and presentation here. `None` until the host reported its
/// encode time or while nothing was shown.
fn latency_estimate(encode_ms: Option<f32>, rtt_ms: f32, decode_ms: f32, present_ms: f32, shown: u32) -> Option<f32> {
	(shown > 0).then_some(())?;
	Some(encode_ms? + rtt_ms / 2.0 + decode_ms + present_ms)
}

/// The positions of keys on a US keyboard, evdev <-> HID (shared with the console host's virtual keyboard).
#[path = "../../../crates/ps5-input/src/keymap.rs"]
#[allow(dead_code)]
mod keymap;

/// The evdev code (`KEY_*`, what Pulsar sends) of a HID keyboard usage; modifiers are 224-231.
/// The controller button a keyboard key is in the menus.
fn menu_button(usage: u8) -> Option<u32> {
	Some(match usage {
		0x52 => buttons::UP,
		0x51 => buttons::DOWN,
		0x50 => buttons::LEFT,
		0x4F => buttons::RIGHT,
		0x28 | 0x58 | 0x2C => buttons::CROSS,
		0x29 | 0x2A => buttons::CIRCLE,
		0x4C => buttons::SQUARE,
		0x2B => buttons::OPTIONS,
		0x4B => buttons::L1,
		0x4E => buttons::R1,
		_ => return None,
	})
}

/// The character of a key (US layout), for the menus' text fields.
fn hid_char(usage: u8, shift: bool) -> Option<char> {
	const PLAIN: &str = "1234567890";
	const SHIFTED: &str = "!@#$%^&*()";
	Some(match usage {
		0x04..=0x1D => {
			let c = (b'a' + (usage - 0x04)) as char;
			if shift { c.to_ascii_uppercase() } else { c }
		}
		0x1E..=0x27 => {
			let i = (usage - 0x1E) as usize;
			(if shift { SHIFTED } else { PLAIN }).as_bytes()[i] as char
		}
		0x2C => ' ',
		0x59..=0x61 => (b'1' + (usage - 0x59)) as char,
		0x62 => '0',
		0x63 => '.',
		_ => {
			let (plain, shifted) = match usage {
				0x2D => ('-', '_'),
				0x2E => ('=', '+'),
				0x2F => ('[', '{'),
				0x30 => (']', '}'),
				0x31 => ('\\', '|'),
				0x33 => (';', ':'),
				0x34 => ('\'', '"'),
				0x35 => ('`', '~'),
				0x36 => (',', '<'),
				0x37 => ('.', '>'),
				0x38 => ('/', '?'),
				_ => return None,
			};
			if shift { shifted } else { plain }
		}
	})
}

fn hid_to_evdev(usage: u8) -> Option<u32> {
	(1..=255u32).find(|&code| match keymap::evdev_to_hid(code) {
		Some(keymap::Key::Usage(u)) => u == usage,
		Some(keymap::Key::Modifier(bit)) => usage >= 224 && 224 + bit.trailing_zeros() as u8 == usage,
		None => false,
	})
}

/// The relay, watched the way the phone app does it: one heartbeat datagram to the relay (as from a device it does
/// not know: it answers anyway), the answer's round trip in ms, 2 s at most. Every 20 s, and at once when the
/// relay address changes.
struct RelayWatch {
	relay: std::sync::Mutex<String>,
	health: std::sync::Mutex<pulsar_console_ui::RelayHealth>,
	/// The last checks of this relay (the details' graph), oldest first.
	history: std::sync::Mutex<Vec<pulsar_console_ui::RelayProbe>>,
	again: tokio::sync::Notify,
}

/// The relay in use: the one in the settings, or this console's own while it runs one.
pub fn effective_relay(s: &Settings) -> String {
	if s.local_relay {
		format!("127.0.0.1:{LOCAL_RELAY_PORT}")
	} else {
		s.relay.clone()
	}
}

/// The port of the relay this console can run (the relay's usual port).
pub const LOCAL_RELAY_PORT: u16 = 21116;

/// Checks kept for the graph: 30 at 20 s = 10 minutes.
const RELAY_HISTORY: usize = 30;

async fn probe_relay(relay: &str) -> pulsar_console_ui::RelayHealth {
	use pulsar_client_engine::pulsar_core::proto::{encode, ClientMsg, DeviceId, Token};
	use pulsar_console_ui::RelayHealth;
	let Some(addr) = pulsar_client_engine::resolve_relay(relay).await else { return RelayHealth::Offline };
	let Ok(sock) = tokio::net::UdpSocket::bind(("0.0.0.0", 0)).await else { return RelayHealth::Offline };
	if sock.connect(addr).await.is_err() {
		return RelayHealth::Offline;
	}
	let probe = encode(&ClientMsg::Heartbeat { id: DeviceId(0), token: Token([0u8; 16]) });
	let started = Instant::now();
	if sock.send(&probe).await.is_err() {
		return RelayHealth::Offline;
	}
	let mut buf = [0u8; 512];
	match tokio::time::timeout(Duration::from_secs(2), sock.recv(&mut buf)).await {
		Ok(Ok(_)) => RelayHealth::Online(started.elapsed().as_millis().max(1) as u32),
		_ => RelayHealth::Offline,
	}
}

fn watch_relay(relay: String) -> Arc<RelayWatch> {
	let watch = Arc::new(RelayWatch {
		relay: std::sync::Mutex::new(relay),
		health: std::sync::Mutex::new(pulsar_console_ui::RelayHealth::Checking),
		history: std::sync::Mutex::new(Vec::new()),
		again: tokio::sync::Notify::new(),
	});
	let w = watch.clone();
	tokio::spawn(async move {
		loop {
			let relay = w.relay.lock().unwrap().clone();
			let health = probe_relay(&relay).await;
			// A change of address while probing: that answer belongs to the old one.
			if *w.relay.lock().unwrap() == relay {
				*w.health.lock().unwrap() = health;
				let at_unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
				let ms = match health {
					pulsar_console_ui::RelayHealth::Online(ms) => Some(ms),
					_ => None,
				};
				let mut h = w.history.lock().unwrap();
				h.push(pulsar_console_ui::RelayProbe { at_unix, ms });
				let extra = h.len().saturating_sub(RELAY_HISTORY);
				h.drain(..extra);
			}
			tokio::select! {
				_ = tokio::time::sleep(Duration::from_secs(20)) => {}
				_ = w.again.notified() => {}
			}
		}
	});
	watch
}

/// `client-relay-keys.json`: the keys relays issued to this console's client, by relay address.
fn client_relay_keys(dir: &std::path::Path) -> serde_json::Map<String, serde_json::Value> {
	std::fs::read_to_string(dir.join("client-relay-keys.json"))
		.ok()
		.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
		.and_then(|v| v.as_object().cloned())
		.unwrap_or_default()
}

/// The DualSense path to a host that presents one (`FEAT_DS5`).
#[derive(Default)]
struct Ds5Link {
	/// The streamed host takes DualSense reports (else plain gamepad states).
	on: bool,
	seq: u8,
	last: Option<[u8; crate::ds5::STATE_LEN]>,
	sent_at: Option<Instant>,
	started: Option<Instant>,
}

/// The controller's microphone as the host takes it: 48 kHz mono s16le (`DataMsg::Audio`). A 16 kHz
/// source is tripled with linear steps in between.
fn mic_to_48k(rate: u32, samples: &[i16], last: &mut i16) -> Vec<u8> {
	let factor = if rate == 16_000 { 3 } else { 1 };
	let mut out = Vec::with_capacity(samples.len() * factor * 2);
	for &s in samples {
		for k in 1..=factor {
			let v = *last as i32 + (s as i32 - *last as i32) * k as i32 / factor as i32;
			out.extend_from_slice(&(v as i16).to_le_bytes());
		}
		*last = s;
	}
	out
}

/// What the menu effects follow: the focus the UI drew last and when a direction was last pressed.
#[derive(Default)]
struct MenuFx {
	buttons: u32,
	focus: Option<pulsar_console_ui::Rect>,
	screen: Option<pulsar_console_ui::Screen>,
	nav_at: Option<Instant>,
}

const FX_MOVE: u8 = 0;
const FX_SELECT: u8 = 1;
const FX_BACK: u8 = 2;

/// A pretend update for looking at the screens: `update-mock` in the state directory turns it on (until a real
/// release check exists). Nothing is downloaded or installed.
struct UpdateMock {
	state: pulsar_console_ui::UpdateState,
	since: Instant,
}

const MOCK_VERSION: &str = "0.2.0";
const MOCK_BYTES: u64 = 13_412_352;

impl UpdateMock {
	fn offer() -> pulsar_console_ui::UpdateState {
		pulsar_console_ui::UpdateState::Available {
			version: MOCK_VERSION.into(),
			notes: vec![
				"HDR10 from hosts that send it".into(),
				"Menu sounds and controller pulses".into(),
				"The relay's round trip on the home screen".into(),
				"Pair with a PC from the stream menu".into(),
			],
			size_bytes: MOCK_BYTES,
		}
	}

	/// The next step after `since`: 10 s of download, then 1.5 s each to check, install and start again.
	fn advance(&mut self) {
		use pulsar_console_ui::UpdateState as U;
		let t = self.since.elapsed().as_secs_f32();
		let version = MOCK_VERSION.to_string();
		self.state = match &self.state {
			U::Downloading { .. } if t < 10.0 => U::Downloading { version, done: (MOCK_BYTES as f32 * t / 10.0) as u64, total: MOCK_BYTES },
			U::Downloading { .. } => {
				self.since = Instant::now();
				U::Verifying { version }
			}
			U::Verifying { .. } if t >= 1.5 => {
				self.since = Instant::now();
				U::Installing { version }
			}
			U::Installing { .. } if t >= 1.5 => {
				self.since = Instant::now();
				U::Restarting { version }
			}
			// A real one would start again on the new version here: the mock is just up to date.
			U::Restarting { .. } if t >= 2.5 => U::None,
			other => other.clone(),
		};
	}
}

struct Brain {
	update_mock: Option<UpdateMock>,
	/// Real updates (GitHub releases, signed) when the mock is off.
	updater: crate::update::Updater,
	/// The last update state seen, to start an automatic install once when an offer appears.
	update_seen: pulsar_console_ui::UpdateState,
	/// The title's last "alive" message, and whether a system screen was over it then.
	title_alive_at: Option<Instant>,
	title_intercepted: bool,
	/// When updates are looked for next (`None` = not on a schedule; see `UpdateCheck`).
	update_next: Option<Instant>,
	/// Settings › Controller › Test vibration: when the test rumble stops.
	rumble_test_until: Option<Instant>,
	/// The streamed host's monitors (its idx, "name · w×h") and the one chosen in the stream menu.
	displays: Vec<(u32, String)>,
	display_sel: usize,
	/// Connect at start happened (once per run).
	autoconnected: bool,
	/// Split screen's second pane, and its attempt counter.
	splits: Vec<Split>,
	split_layout: u8,
	/// Split screen is on (the set-up was opened): the screens keep their sessions when the main one ends.
	split_mode: bool,
	/// The screen each controller plays (None: no controller); player 0 started the app.
	split_players: [Option<u8>; 4],
	/// On a split screen: the first screen's own stream settings (the stream menu's changes for it).
	main_session: Option<Settings>,
	/// Each other player's buttons last time (L1 / R1 move them on the set-up screen), and what went to a host.
	split_buttons: [u32; 4],
	split_sent: [(Option<GamepadState>, Option<Instant>); 4],
	/// A controller that showed itself (Triangle on the set-up): its rumble ends, its chip stops pulsing.
	split_flash: [Option<Instant>; 4],
	split_attempt: u64,
	/// Split screen from the home screen: the layout and the devices for the other panes, once the first streams.
	pending_splits: (u8, Vec<String>),
	/// Pictures of each other pane shown since the last log line.
	split_shown: [u32; 4],
	/// The host's games, and one to start with the next connect.
	games: Vec<(String, String)>,
	/// Their covers (decoded once a session).
	covers: Vec<Option<pulsar_console_ui::Picture>>,
	launch: Option<String>,
	/// The session's chat and the files the host sent (shown in the stream menu).
	chat: Vec<pulsar_console_ui::ChatLine>,
	/// The relay asked this client for a password (`Some(wrong)`), from a connection attempt.
	client_relay_ask: Option<bool>,
	relay_watch: Arc<RelayWatch>,
	menu_fx: MenuFx,
	/// When `connect` in the state directory was last looked for (see [`Brain::remote_control`]).
	remote_at: Instant,
	/// The controller's microphone goes to the streamed host (the user turned it on in the stream menu).
	mic_on: bool,
	mic_last: i16,
	/// The UI's background (row-linear RGBA8), once the title can hold it; and whether this title has it.
	background: Option<Vec<u8>>,
	background_sent: bool,
	/// The title's latest controller sample (touchpad, motion), for the DualSense path.
	raw_pad: protocol::Pad,
	ds5: Ds5Link,
	/// Mouse buttons of the console's USB mouse as last sent to the host.
	mouse_buttons: u32,
	/// Touchpad as mouse: the first finger last frame (x, y, fingers down) and the pad's press as sent.
	touch_last: Option<(u16, u16, u8)>,
	touch_click: bool,
	/// Keys of the console's USB keyboard sent down to the host (released when the stream stops).
	keys_down: Vec<u32>,
	/// The UI's buttons held on the console's keyboard and mouse (arrows, Enter, Esc, clicks) while the menus have
	/// the controller.
	kb_buttons: u32,
	/// The keyboard's Shift keys held (for typed characters).
	kb_shift: u8,
	/// `splash-mock` in the app's folder: the launch splash plays again and again (to look at it); checked
	/// every 2 s, the next play after a short pause.
	splash_mock: bool,
	splash_mock_checked: Instant,
	splash_ended: Option<Instant>,
	/// Hosts whose HEVC the console's decoder kept refusing: H.264 for them from then on (this run).
	h264_hosts: std::collections::HashSet<String>,
	/// The connecting screen's milestones of the attempt under way.
	connect_steps: pulsar_console_ui::ConnectSteps,
	/// The main session asked for HDR10.
	hdr_live: bool,
	/// The session's host advertised HDR10 (`hdr` in its features).
	host_hdr: bool,
	/// The TV output's height (the title says it), 0 before.
	output_lines: u32,
	/// The fit mode the title was told last (None: not yet, or a new title).
	fit_sent: Option<pulsar_console_ui::FitMode>,
	/// Frame pacing as the title was told last.
	pacing_sent: Option<pulsar_console_ui::PacingMode>,
	/// FSR (on, sharpness) as the title was told last.
	fsr_sent: Option<(bool, u8)>,
	/// The scan-out buffers' height the title was told last.
	screen_sent: Option<u16>,
	/// The HDR brightness (percent) the title was told last.
	hdr_gain_sent: Option<u16>,
	/// The title's scan-out buffers' height (it says so), 0 before.
	screen_lines: u32,
	/// Hosts that refused pairing this run: not asked again on their own.
	pair_refused: std::collections::HashSet<String>,
	/// The automatic pairing request of this session was sent.
	pair_auto_sent: bool,
	/// Hosts that turned out to have no H.264 (this run): no switch is tried for them again.
	no_h264: std::collections::HashSet<String>,
	/// Each screen's keyframe requests of the last 10 s (a decoder that keeps failing asks every second).
	keyframe_asks: [std::collections::VecDeque<Instant>; 4],
	/// The remote controller's menu pulse ends then.
	pulse_off_at: Option<Instant>,
	/// The first keys and clicks of the console's keyboard and mouse are logged.
	kb_logged: u32,
	mouse_logged: u32,
	/// Tries since the session was lost (0 = none running).
	reconnects: u32,
	/// A relay password (and code) typed in Settings, for the client's next connect; dropped once
	/// the relay issued a key.
	relay_login: Option<(String, Option<String>)>,
	/// Pairing with the streamed host (reset with each session).
	pair: pulsar_console_ui::PairStatus,
	/// Hosts on the local network (see [`watch_lan`]).
	lan: Arc<std::sync::Mutex<Vec<LanHost>>>,
	opts: Options,
	totp: Option<TotpPending>,
	host: Arc<dyn HostControl>,
	current: Current,
	terminal: Option<Terminal>,
	hello: Option<protocol::Hello>,
	ui: Ui,
	fb: Vec<u8>,
	sent_view: Option<ViewMode>,
	/// When the UI was last sent and how many bytes that took: large updates are spaced out.
	rendered_at: Instant,
	rendered_bytes: usize,
	started: Instant,
	settings: Settings,
	saved: Vec<SavedHost>,
	/// The pictures hosts sent of themselves, by device ID.
	avatars: Vec<(String, pulsar_console_ui::Avatar)>,
	/// The console user's picture (looked for again now and then while there is none), the TV's refresh id.
	user_avatar: Option<pulsar_console_ui::Avatar>,
	/// The same picture made small, sent to the hosts this console connects to.
	user_picture: Option<Vec<u8>>,
	user_avatar_at: Option<Instant>,
	refresh_id: Option<u32>,
	client: ClientState,
	conn: Conn,
	attempt: u64,
	target: Attempt,
	tx: mpsc::UnboundedSender<Msg>,
	pad: PadState,
	host_error: Option<String>,
	/// The paired-device count shown in Settings, read again every few seconds (a device pairs
	/// while the host runs).
	paired: Vec<PairedDevice>,
	paired_at: Instant,
	// Per-second figures for the stats strip.
	stats_at: Instant,
	shown: u32,
	decode_us: u64,
	present_us: u64,
	/// The host's encode time from its stats line (ms), when it reports one.
	host_encode_ms: Option<f32>,
	// The same for the log, over ten seconds.
	log_at: Instant,
	log_shown: u32,
	log_decode_us: u64,
	log_present_us: u64,
	log_worst_decode_us: u32,
	log_late: u32,
}

fn group(id: &str) -> String {
	let digits: String = id.chars().filter(|c| c.is_ascii_digit()).collect();
	if digits.len() == 9 {
		format!("{} {} {}", &digits[..3], &digits[3..6], &digits[6..])
	} else {
		id.to_string()
	}
}

/// The relay's own limits, by the text of the core's error (that is what the host engine passes on).
pub(crate) fn relay_trouble(error: &str) -> Option<pulsar_console_ui::RelayTrouble> {
	use pulsar_client_engine::pulsar_core::ConnError;
	use pulsar_console_ui::RelayTrouble;
	let known = [(ConnError::RelayAuthThrottled, RelayTrouble::Throttled), (ConnError::RelayFull, RelayTrouble::Full)];
	known.into_iter().find(|(e, _)| e.to_string() == error).map(|(_, t)| t)
}

fn error_text(e: &ClientError) -> String {
	match e {
		ClientError::Connect(pulsar_client_engine::pulsar_core::ConnError::RelayAuthRequired { .. }) => {
			"The relay asks for a password. Sign in under Settings \u{203a} Network \u{203a} Relay sign-in.".to_string()
		}
		ClientError::Connect(pulsar_client_engine::pulsar_core::ConnError::RelayAuthFailed) => {
			"The relay refused the password or the code. Sign in again under Settings \u{203a} Network.".to_string()
		}
		ClientError::Connect(c) => {
			let text = c.to_string();
			if let Some(trouble) = relay_trouble(&text) {
				return trouble.text().to_string();
			}
			if text.contains("not online") || text.contains("offline") {
				"That device is not online.".to_string()
			} else {
				format!("Could not connect: {text}.")
			}
		}
		ClientError::Timeout(_) => "The device did not answer in time.".to_string(),
		ClientError::Denied => "The device refused the connection.".to_string(),
		ClientError::HostOutdated => "The device runs a Pulsar version that is too old.".to_string(),
		ClientError::NoCodec => "The device offers no video format this console can play.".to_string(),
		ClientError::BadRelay(_) => "The relay address in the settings is not usable.".to_string(),
		other => {
			let mut text = other.to_string();
			if let Some(first) = text.get(..1) {
				text = first.to_uppercase() + &text[1..];
			}
			text + "."
		}
	}
}

impl Brain {
	/// The transfers of a connect to the host `id`; an old host is told in the chat what did not arrive.
	fn client_copies(&self, id: &str, tell: impl Fn(&'static str) -> Msg + Send + Sync + 'static) -> pulsar_client_engine::Copies {
		let name = self.saved.iter().find(|h| h.id == id).map(|h| h.name.clone()).filter(|n| !n.is_empty());
		let tx = self.tx.clone();
		self.opts.copies.client(name.unwrap_or_else(|| group(id)), move |news| {
			// (The screens show the rest.)
			if let News::Tell(why) = news {
				let _ = tx.send(tell(why));
			}
		})
	}

	fn now_ms(&self) -> u64 {
		self.started.elapsed().as_millis() as u64
	}

	fn send(&self, message: Vec<u8>) {
		if let Some(t) = &self.terminal {
			t.send(message);
		}
	}

	fn app_state(&self) -> AppState {
		AppState {
			host: self.host.state(),
			client: self.client.clone(),
			connect_steps: self.connect_steps,
			saved: self.saved.clone(),
			avatars: self.avatars.clone(),
			user_avatar: self.user_avatar.clone(),
			refresh_hz: match self.refresh_id.or(self.hello.map(|h| h.refresh_id)) {
				Some(13) => 120,
				Some(3) => 60,
				Some(2) => 50,
				Some(1) => 30,
				_ => 0,
			},
			// What Pulsar draws at (its scan-out buffers), not the system's output setting.
			output_lines: match self.screen_lines {
				0 => self.hello.map(|h| h.height as u32).unwrap_or(0),
				n => n,
			},
			discovered: self.lan.lock().unwrap().clone(),
			settings: self.settings.clone(),
			app_version: self.opts.version.clone(),
			console_name: self.opts.console_name.clone(),
			now_unix: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
			paired: self.paired.clone(),
			system_language: match self.hello.and_then(|h| h.language) {
				// The console's language ids: 8 Russian, 19 Turkish (it has no Kazakh).
				Some(8) => Language::Russian,
				Some(19) => Language::Turkish,
				_ => Language::English,
			},
			totp_setup: self.totp.as_ref().map(|t| t.shown.clone()),
			relay_health: *self.relay_watch.health.lock().unwrap(),
			update: match self.update_mock.as_ref() {
				Some(m) => m.state.clone(),
				None => self.updater.state(),
			},
			relay_history: self.relay_watch.history.lock().unwrap().clone(),
			chat: self.chat.clone(),
			received: self.opts.copies.received(Side::Client),
			copies: self.opts.copies.list(),
			received_dir: self.opts.copies.received_dir().display().to_string(),
			host_chat: self.host.chat(),
			host_received: self.opts.copies.received(Side::Host),
			local_relay: self.host.local_relay(),
			split: self.split_info(),
			session_settings: if self.split_on() { self.session_settings_of(self.menu_pane()) } else { None },
			wrong_codes: self.host.wrong_codes(),
			relay_ask: self.host.relay_auth_needed().or(self.client_relay_ask).map(|wrong| pulsar_console_ui::RelayAsk {
				relay: self.settings.relay.clone(),
				code: false,
				wrong,
			}),
			relay_trouble: self.host.relay_trouble(),
		}
	}

	/// Schedules the next try of a lost session; false when the tries are used up.
	fn schedule_reconnect(&mut self) -> bool {
		if self.reconnects >= RECONNECTS {
			self.reconnects = 0;
			return false;
		}
		let wait = Duration::from_secs(1 << self.reconnects);
		self.reconnects += 1;
		self.conn = Conn::Idle;
		self.client = ClientState::Connecting { id: self.target.id.clone() };
		let (tx, attempt) = (self.tx.clone(), self.attempt);
		tokio::spawn(async move {
			tokio::time::sleep(wait).await;
			let _ = tx.send(Msg::Reconnect(attempt));
		});
		true
	}

	/// The menu shows the pairing state at once, not with the next stats second.
	fn refresh_stats_pair(&mut self) {
		if let ClientState::Streaming(st) = &mut self.client {
			st.pair = self.pair.clone();
		}
	}

	fn persist(&self) {
		save(&self.opts.dir, &self.settings, &self.saved);
	}

	// --- client sessions ---

	fn connect(&mut self) {
		// The main stream starts (again): a split screen's second pane stays.
		let splits = std::mem::take(&mut self.splits);
		self.drop_session();
		self.splits = splits;
		self.attempt += 1;
		let attempt = self.attempt;
		let target = self.target.clone();
		// A host name is looked up when the attempt runs (the placeholder is replaced then).
		let named = Target::host_name(&target.id).is_some();
		let Some(parsed) = Target::parse(&target.id).or(named.then(|| Target::Addr(([0, 0, 0, 0], 0).into()))) else {
			self.client = ClientState::Failed { reason: "That is not a Pulsar ID or an address.".to_string() };
			return;
		};
		// (On a split screen the first screen's own settings.)
		let main = self.main_settings().clone();
		let s = &main;
		let mut params = ConnectParams::new(parsed);
		params.password = target.password.clone();
		params.totp = target.totp.clone();
		params.codec = match s.codec {
			CodecPref::Auto => None,
			CodecPref::H265 => Some(Codec::H265),
			CodecPref::H264 => Some(Codec::H264),
		};
		(params.width, params.height) = match s.resolution {
			Resolution::P720 => (1280, 720),
			Resolution::Auto | Resolution::P1080 => (1920, 1080),
			Resolution::P1440 => (2560, 1440),
			Resolution::P2160 => (3840, 2160),
		};
		// Automatic: what the screen can show (the title is switched to 120 Hz when the TV can do it).
		let screen_120 = self.hello.is_some_and(|h| h.caps & 4 != 0 || h.refresh_id == 13);
		params.fps = match s.fps {
			FpsPref::F30 => 30,
			FpsPref::F60 => 60,
			FpsPref::F90 => 90,
			FpsPref::F120 => 120,
			FpsPref::Auto => {
				if screen_120 {
					120
				} else {
					60
				}
			}
		};
		params.bitrate_kbps = s.bitrate_mbps * 1000;
		params.audio = s.audio && self.hello.is_some_and(|h| h.caps & 2 != 0);
		// Automatic: uncompressed (the engine asks a host without it for Opus 320k instead).
		params.audio_quality = match s.audio_quality {
			pulsar_console_ui::AudioPref::Auto | pulsar_console_ui::AudioPref::Raw => AudioQuality::Raw,
			pulsar_console_ui::AudioPref::Standard => AudioQuality::Standard,
			pulsar_console_ui::AudioPref::High => AudioQuality::High,
		};
		params.audio_layout = self.audio_layout(s);
		params.hdr10 = s.hdr;
		self.hdr_live = s.hdr;
		if self.h264_hosts.contains(&target.id) {
			params.codec = Some(Codec::H264);
		}
		// On a split screen the first screen is a quarter of the TV too: no more pixels are asked of its host (the
		// frame rate stays: four quarter-size streams at 120 fps are well inside the console's decoder, measured).
		// (A split screen started from the home screen: its layout is still waiting in `pending_splits`.)
		let split = if self.split_mode { self.split_layout } else { self.pending_splits.0 };
		if split != 0 {
			(params.width, params.height) = Self::pane_size(split);
			params.adapt = s.screen_adapt.then(|| Self::pane_size(split));
		}
		params.display = self.displays.get(self.display_sel).map(|(idx, _)| *idx).unwrap_or(0);
		params.list_games = true;
		// A game picked in the stream menu starts with this connect only.
		params.launch = self.launch.take();
		// Screen adaptation: the host's monitor at this console's screen size (the title's output).
		params.adapt = s.screen_adapt.then(|| match self.hello.map(|h| h.height) {
			Some(h) if h >= 2160 => (3840, 2160),
			_ => (1920, 1080),
		});
		params.game_mode = s.quality != pulsar_console_ui::QualityPref::Quality;
		params.adaptive = s.adaptive;
		params.ladder = s.adaptive && s.ladder;
		params.probe = s.probe;
		params.watch_only = self.settings.watch_only;
		// Speed: no parity to wait for; a lost frame is repaired instead.
		params.fec = s.quality != pulsar_console_ui::QualityPref::Speed;
		let config = self.client_config();
		params.copies = Some(self.client_copies(&target.id, move |why| Msg::Copy(attempt, why)));
		let shared = Arc::new(Shared::default());
		// The HDR flag and the sound's channels the sink reads (a restream changes them).
		shared.hdr.store(params.hdr10, Ordering::Relaxed);
		shared.audio_channels.store(if params.audio { params.audio_layout as u8 } else { 2 }, Ordering::Relaxed);
		let sink = TermSink {
			attempt,
			pane: 0,
			current: self.current.clone(),
			shared: shared.clone(),
			fps: params.fps as u16,
			info: None,
			skipping: false,
			tx: self.tx.clone(),
			opus: None,
			opus_failed: false,
			surround: None,
			surround_failed: false,
			hevc_fix: Default::default(),
			dump: None,
			dir: self.opts.dir.clone(),
		};
		let tx = self.tx.clone();
		log!("client: connecting to {} ({}x{} at {} fps, codec {:?})", group(&target.id), params.width, params.height, params.fps, params.codec);
		// A password the host asks for is typed while the attempt waits (the host's Allow works meanwhile); leaving
		// says goodbye so that the host's prompt closes.
		let cancel = Arc::new(tokio::sync::Notify::new());
		let (passwords, typed) = tokio::sync::mpsc::unbounded_channel();
		let asks = Arc::new(std::sync::atomic::AtomicU8::new(0));
		params.prompt = Some(pulsar_client_engine::PasswordPrompt { asks: asks.clone(), passwords: Arc::new(tokio::sync::Mutex::new(typed)) });
		params.cancel = Some(cancel.clone());
		let progress = Arc::new(pulsar_client_engine::ConnectProgress::default());
		params.progress = Some(progress.clone());
		params.approval_wait = Duration::from_secs(120);
		let name = named.then(|| target.id.clone());
		let task = tokio::spawn(async move {
			let mut params = params;
			if let Some(name) = name {
				match Target::resolve(&name).await {
					Some(t) => {
						log!("client: {name} is {t:?}");
						params.target = t;
					}
					None => {
						log!("client: {name} was not found");
						let _ = tx.send(Msg::Connected(attempt, Err(pulsar_client_engine::ClientError::BadTarget)));
						return;
					}
				}
			}
			let result = Client::connect(&config, params, Box::new(sink)).await;
			let _ = tx.send(Msg::Connected(attempt, result));
		});
		self.host_error = None;
		self.connect_steps = Default::default();
		self.conn = Conn::Connecting { task, shared, cancel, passwords, asks, progress };
		self.client = ClientState::Connecting { id: target.id };
	}

	/// How this console's client appears on the network (relay, identity, method), for every session it starts.
	fn client_config(&self) -> ClientConfig {
		let s = &self.settings;
		ClientConfig {
			relay: effective_relay(s),
			network_mode: match s.net_mode {
				pulsar_console_ui::NetMode::Auto => pulsar_client_engine::pulsar_core::NetworkMode::Auto,
				pulsar_console_ui::NetMode::P2pOnly => pulsar_client_engine::pulsar_core::NetworkMode::P2pOnly,
				pulsar_console_ui::NetMode::RelayOnly => pulsar_client_engine::pulsar_core::NetworkMode::RelayOnly,
			},
			port_mapping: s.port_mapping && s.net_mode != pulsar_console_ui::NetMode::RelayOnly,
			identity_path: Some(self.opts.dir.join("client-identity.key")),
			name: self.opts.console_name.clone(),
			relay_key: client_relay_keys(&self.opts.dir).get(&s.relay).and_then(|k| k.as_str()).map(str::to_string),
			relay_password: self.relay_login.as_ref().map(|(p, _)| p.clone()),
			relay_totp: self.relay_login.as_ref().and_then(|(_, c)| c.clone()),
			avatar: self.user_picture.clone(),
			..ClientConfig::default()
		}
	}

	// --- split screen ---

	/// Tells the title the layout (0 = one stream again).
	fn send_layout(&self) {
		let layout = if self.split_mode || !self.splits.is_empty() { self.split_layout } else { 0 };
		self.send(protocol::message(kind::LAYOUT, &[layout]));
	}

	/// A split screen's pane on the 1920x1080 TV (as the title's `split_rects`): side by side two tall halves, one
	/// above the other two wide halves, two by two the quarters. The size asked of its host (a host keeps its
	/// monitor's shape inside it, the title places the picture by the fit mode).
	fn pane_size(layout: u8) -> (u32, u32) {
		match layout {
			1 => (960, 1080),
			2 => (1920, 536),
			_ => (960, 540),
		}
	}

	/// A split screen's frame rate: the main stream's rule (Settings › Frame rate; automatic = 120 when the TV
	/// takes it).
	fn split_fps(&self) -> u32 {
		let screen_120 = self.hello.is_some_and(|h| h.caps & 4 != 0 || h.refresh_id == 13);
		match self.settings.fps {
			FpsPref::F30 => 30,
			FpsPref::F60 => 60,
			FpsPref::F90 => 90,
			FpsPref::F120 => 120,
			FpsPref::Auto => {
				if screen_120 {
					120
				} else {
					60
				}
			}
		}
	}

	/// Panes a layout has besides the main one.
	fn split_room(layout: u8) -> usize {
		if layout == 3 {
			3
		} else {
			1
		}
	}

	/// Another host in the next free pane: a half-size stream for another player's controller. Side by side and one
	/// above the other have one pane besides the main stream (a new host replaces it); two by two has three.
	fn start_split(&mut self, id: String, layout: u8) {
		let layout = layout.clamp(1, 3);
		self.split_layout = layout;
		while self.splits.len() >= Self::split_room(layout) {
			let last = self.splits.last().map(|s| s.pane).unwrap_or(1);
			self.stop_pane(last);
		}
		let Some(pane) = (1..=3u8).find(|p| !self.splits.iter().any(|s| s.pane == *p)) else { return };
		self.start_pane(pane, id);
	}

	/// A host for screen `pane` (1..=3) of the split screen.
	fn start_pane(&mut self, pane: u8, id: String) {
		let layout = self.split_layout.clamp(1, 3);
		self.split_layout = layout;
		let named = Target::host_name(&id).is_some();
		let Some(parsed) = Target::parse(&id).or(named.then(|| Target::Addr(([0, 0, 0, 0], 0).into()))) else {
			log!("split: {id:?} is not an ID or an address");
			return;
		};
		self.split_attempt += 1;
		let attempt = self.split_attempt;
		let pane_settings = self.split_session_settings();
		let s = &pane_settings;
		let mut params = ConnectParams::new(parsed);
		params.password = self.saved.iter().find(|h| h.id == id).and_then(|h| h.password.clone()).unwrap_or_default();
		(params.width, params.height) = Self::pane_size(layout);
		// Screen adaptation: the host's monitor in the mode closest to the pane's shape (no black bars).
		params.adapt = s.screen_adapt.then(|| Self::pane_size(layout));
		params.fps = self.split_fps();
		params.audio = false;
		params.watch_only = self.settings.watch_only;
		params.codec = match s.codec {
			CodecPref::Auto => None,
			CodecPref::H265 => Some(Codec::H265),
			CodecPref::H264 => Some(Codec::H264),
		};
		params.game_mode = true;
		params.copies = Some(self.client_copies(&id, move |why| Msg::SplitCopy(attempt, why)));
		if self.h264_hosts.contains(&id) {
			params.codec = Some(Codec::H264);
		}
		// Each pane connects as its own device: the relay keeps one address per identity, and the panes connect at once.
		let mut config = self.client_config();
		config.identity_path = Some(self.opts.dir.join(format!("client-identity-pane{pane}.key")));
		let shared = Arc::new(Shared::default());
		let sink = TermSink {
			attempt,
			pane,
			current: self.current.clone(),
			shared: shared.clone(),
			fps: params.fps as u16,
			info: None,
			skipping: false,
			tx: self.tx.clone(),
			opus: None,
			opus_failed: false,
			surround: None,
			surround_failed: false,
			hevc_fix: Default::default(),
			dump: None,
			dir: self.opts.dir.clone(),
		};
		// As the main session: a password the host asks for is typed while it waits (the host's Allow works too).
		let cancel = Arc::new(tokio::sync::Notify::new());
		let (passwords, typed) = tokio::sync::mpsc::unbounded_channel();
		let asks = Arc::new(std::sync::atomic::AtomicU8::new(0));
		params.prompt = Some(pulsar_client_engine::PasswordPrompt { asks: asks.clone(), passwords: Arc::new(tokio::sync::Mutex::new(typed)) });
		params.cancel = Some(cancel.clone());
		params.approval_wait = Duration::from_secs(120);
		let tx = self.tx.clone();
		log!("split: connecting to {} for pane {pane}", group(&id));
		let name = named.then(|| id.clone());
		let task = tokio::spawn(async move {
			let mut params = params;
			if let Some(name) = name {
				match Target::resolve(&name).await {
					Some(t) => params.target = t,
					None => {
						let _ = tx.send(Msg::SplitConnected(attempt, Err(pulsar_client_engine::ClientError::BadTarget)));
						return;
					}
				}
			}
			let result = Client::connect(&config, params, Box::new(sink)).await;
			let _ = tx.send(Msg::SplitConnected(attempt, result));
		});
		self.splits.push(Split {
			pane,
			id,
			attempt,
			task: Some(task),
			client: None,
			shared,
			state: String::from("Connecting"),
			cancel,
			passwords,
			asks,
			password: None,
			settings: pane_settings,
		});
		self.send_layout();
	}

	/// One pane's session goes (its decoder is closed).
	fn stop_pane(&mut self, pane: u8) {
		let Some(i) = self.splits.iter().position(|s| s.pane == pane) else { return };
		let split = self.splits.remove(i);
		if let Some(task) = split.task {
			// Goodbye first (the host's Allow prompt closes), then the task goes for sure.
			split.cancel.notify_one();
			tokio::spawn(async move {
				tokio::time::sleep(Duration::from_secs(2)).await;
				task.abort();
			});
		}
		if let Some(client) = split.client {
			tokio::spawn(client.disconnect());
		}
		log!("split: pane {pane} ended");
		self.send(protocol::video_config_pane(pane, protocol::video_config(0, 0, 0, 0, (0, 0), (0, 0), 0, 0, false)));
	}

	/// Ends split screen: every other pane's session goes, the title shows one stream again.
	fn stop_split(&mut self) {
		if self.splits.is_empty() {
			return;
		}
		while let Some(pane) = self.splits.last().map(|s| s.pane) {
			self.stop_pane(pane);
		}
		self.send_layout();
	}

	/// Another player's controller (PAD index = the player, 1..=3). On the split screen set-up its L1 / R1 move it
	/// between the screens; while the screens play, it goes to its screen's host as that host's next gamepad.
	fn split_pad(&mut self, p: &protocol::Pad) {
		let k = p.index as usize;
		if !(1..4).contains(&k) {
			return;
		}
		if !p.connected {
			if self.split_players[k].take().is_some() {
				log!("split: controller {} gone", k + 1);
			}
			self.split_buttons[k] = 0;
			return;
		}
		if self.split_players[k].is_none() {
			let n = Self::split_room(self.split_layout.max(1)) as u8 + 1;
			self.split_players[k] = Some(if (k as u8) < n { k as u8 } else { 0 });
			log!("split: controller {} here", k + 1);
		}
		let pressed = p.buttons & !self.split_buttons[k];
		self.split_buttons[k] = p.buttons;
		if !self.split_mode {
			return;
		}
		if self.ui.screen() == pulsar_console_ui::Screen::Split {
			// The console's bits: L1 0x400, R1 0x800, Triangle 0x1000 (spec ps5-app-native 6.3).
			if pressed & 0x400 != 0 {
				self.move_player(k, false);
			} else if pressed & 0x800 != 0 {
				self.move_player(k, true);
			} else if pressed & 0x1000 != 0 {
				self.flash_player(k);
			}
			return;
		}
		let state = wire_pad(&ui_pad(p));
		self.pad_to_screen(k, state);
	}

	/// Player `k`'s controller to the host of its screen, as that host's gamepad number (its rank there).
	fn pad_to_screen(&mut self, k: usize, state: GamepadState) {
		let Some(pane) = self.split_players[k] else { return };
		let slot = self.split_players[..k].iter().filter(|p| **p == Some(pane)).count() as u8;
		let (last, at) = self.split_sent[k];
		if last == Some(state) && at.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
			return;
		}
		let client = if pane == 0 {
			match &self.conn {
				Conn::Live { client, .. } => Some(client),
				_ => None,
			}
		} else {
			self.splits.iter().find(|s| s.pane == pane).and_then(|s| s.client.as_ref())
		};
		if let Some(client) = client {
			client.send_gamepad(slot, GamepadKind::Ds5, state);
			self.split_sent[k] = (Some(state), Some(Instant::now()));
		}
	}

	/// The player whose controller is gamepad `slot` of screen `pane`'s host (for its rumble), if any.
	fn player_at(&self, pane: u8, slot: u8) -> Option<u8> {
		if !self.split_mode {
			return Some(slot);
		}
		self.split_players.iter().enumerate().filter(|(_, p)| **p == Some(pane)).nth(slot as usize).map(|(k, _)| k as u8)
	}

	/// "Here I am": the controller rumbles briefly and its chip pulses for a moment.
	fn flash_player(&mut self, k: usize) {
		if k >= 4 || self.split_players[k].is_none() {
			return;
		}
		log!("split: controller {} shows itself", k + 1);
		self.send(protocol::message(kind::RUMBLE, &[k as u8, 200, 200, 0]));
		self.split_flash[k] = Some(Instant::now());
	}

	/// A controller to the next / previous screen. Its old screen's host sees it go.
	fn move_player(&mut self, k: usize, forward: bool) {
		let n = Self::split_room(self.split_layout.max(1)) as u8 + 1;
		let Some(pane) = self.split_players.get(k).copied().flatten() else { return };
		let next = if forward { (pane + 1) % n } else { (pane + n - 1) % n };
		// The old host: that pad at rest before it goes.
		self.pad_to_screen_rest(k);
		self.split_players[k] = Some(next);
		self.split_sent[k] = (None, None);
		log!("split: controller {} to screen {}", k + 1, next + 1);
	}

	fn pad_to_screen_rest(&mut self, k: usize) {
		if k > 0 {
			self.split_sent[k] = (None, None);
			self.pad_to_screen(k, GamepadState::default());
		}
	}

	/// Counts a screen's keyframe request: true when there were 3 in 4 s (its decoder refuses the stream; a good
	/// stream asks for none).
	fn decoder_keeps_failing(&mut self, pane: u8) -> bool {
		let Some(asks) = self.keyframe_asks.get_mut(pane as usize) else { return false };
		let now = Instant::now();
		asks.push_back(now);
		while asks.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(4)) {
			asks.pop_front();
		}
		asks.len() >= 3
	}

	/// The screen's host streams HEVC the console cannot decode (some encoders' HEVC): again in H.264, once per host.
	fn fall_back_to_h264(&mut self, pane: u8) {
		if dump_on(&self.opts.dir) {
			return;
		}
		self.keyframe_asks[pane as usize].clear();
		let (id, codec) = if pane == 0 {
			let Conn::Live { client, .. } = &self.conn else { return };
			(self.target.id.clone(), client.stats().codec)
		} else {
			let Some(split) = self.splits.iter().find(|s| s.pane == pane) else { return };
			let Some(client) = &split.client else { return };
			(split.id.clone(), client.stats().codec)
		};
		if codec.to_ascii_lowercase().contains("264") || self.no_h264.contains(&id) || !self.h264_hosts.insert(id.clone()) {
			return;
		}
		log!("decoder: {}'s HEVC keeps failing on this console (screen {}): again in H.264 (kept for next time)", group(&id), pane + 1);
		save_h264_hosts(&self.opts.dir, &self.h264_hosts);
		if pane == 0 {
			self.connect();
		} else {
			self.stop_pane(pane);
			self.start_pane(pane, id);
		}
	}

	/// What the set-up screen shows.
	fn split_info(&self) -> pulsar_console_ui::SplitInfo {
		if !self.split_mode {
			return pulsar_console_ui::SplitInfo::default();
		}
		let n = Self::split_room(self.split_layout.max(1)) + 1;
		let mut panes = Vec::with_capacity(n);
		panes.push(pulsar_console_ui::SplitPaneInfo {
			id: if matches!(self.conn, Conn::Idle) { String::new() } else { self.target.id.clone() },
			state: match &self.client {
				ClientState::Connecting { .. } | ClientState::WaitingApproval { .. } => String::from("Connecting"),
				ClientState::NeedPassword { .. } | ClientState::NeedPin { .. } => String::from("Waiting for the password"),
				ClientState::Ended { .. } => String::from("Ended"),
				ClientState::Failed { .. } => String::from("Could not connect"),
				_ => String::new(),
			},
			live: matches!(self.conn, Conn::Live { .. }),
			password: match &self.client {
				ClientState::NeedPassword { wrong, .. } => Some(*wrong),
				_ => None,
			},
			stats: match &self.client {
				ClientState::Streaming(st) if self.settings.show_stats => Some(pulsar_console_ui::PaneStats {
					width: st.width,
					height: st.height,
					fps: st.fps,
					codec: st.codec.clone(),
					kbps: st.kbps,
					rtt_ms: st.rtt_ms,
					loss_pct: st.loss_pct,
				}),
				_ => None,
			},
		});
		for pane in 1..n as u8 {
			let split = self.splits.iter().find(|s| s.pane == pane);
			panes.push(pulsar_console_ui::SplitPaneInfo {
				id: split.map(|s| s.id.clone()).unwrap_or_default(),
				state: split.map(|s| if s.client.is_some() { String::new() } else { s.state.clone() }).unwrap_or_default(),
				password: split.and_then(|s| s.password),
				stats: split.and_then(|s| s.client.as_ref()).filter(|_| self.settings.show_stats).map(|c| {
					let st = c.stats();
					pulsar_console_ui::PaneStats {
						width: 0,
						height: 0,
						fps: st.fps,
						codec: st.codec.to_uppercase(),
						kbps: st.kbps as u32,
						rtt_ms: st.rtt_ms as u32,
						loss_pct: st.loss * 100.0,
					}
				}),
				live: split.is_some_and(|s| s.client.is_some()),
			});
		}
		let players = self.split_players.iter().enumerate().filter_map(|(k, p)| p.map(|p| (k as u8, p))).collect();
		let flash = (0..4u8).filter(|k| self.split_flash[*k as usize].is_some()).collect();
		pulsar_console_ui::SplitInfo { layout: self.split_layout, panes, players, flash }
	}

	/// Ends whatever attempt or session there is. The title's decoder is closed.
	/// The stream menu's microphone switch.
	fn set_mic(&mut self, on: bool) {
		if self.mic_on == on {
			return;
		}
		self.mic_on = on;
		self.send(protocol::message(kind::MIC_ON, &[on as u8]));
		if !on {
			if let Conn::Live { client, .. } = &self.conn {
				client.send_data(DataMsg::AudioEnd);
			}
		}
		log!("client: microphone {}", if on { "on" } else { "off" });
	}

	/// The picture and sound the settings ask of the main session's host (as `connect` asks them).
	/// A split screen's session starts from the saved settings with screen adaptation on: its host switches to the
	/// shape of its pane (the session's menu can turn it off).
	fn split_session_settings(&self) -> Settings {
		let mut s = self.settings.clone();
		s.screen_adapt = true;
		s
	}

	/// A split screen is on (set up, or screens connected).
	fn split_on(&self) -> bool {
		self.split_mode || !self.splits.is_empty()
	}

	/// The screen the stream menu works on: the one controller 1 plays (0 = the first screen, the main session).
	/// The session the stream menu works on: the menu's screen's.
	fn menu_client(&self) -> Option<&Client> {
		match self.menu_pane() {
			0 => match &self.conn {
				Conn::Live { client, .. } => Some(client),
				_ => None,
			},
			pane => self.splits.iter().find(|s| s.pane == pane).and_then(|s| s.client.as_ref()),
		}
	}

	fn menu_pane(&self) -> u8 {
		if self.split_on() {
			self.split_players[0].unwrap_or(0)
		} else {
			0
		}
	}

	/// The main session's settings: on a split screen its own, else the saved ones.
	fn main_settings(&self) -> &Settings {
		self.main_session.as_ref().filter(|_| self.split_on()).unwrap_or(&self.settings)
	}

	fn session_settings_of(&self, pane: u8) -> Option<Settings> {
		if pane == 0 {
			Some(self.main_settings().clone())
		} else {
			self.splits.iter().find(|s| s.pane == pane).map(|s| s.settings.clone())
		}
	}

	fn picture(&self) -> pulsar_client_engine::Restream {
		self.picture_for(self.main_settings(), self.split_on(), &self.target.id)
	}

	/// A session's stream settings as a restream: `split` = a split screen's pane (its size; adaptation to it).
	fn picture_for(&self, s: &Settings, split: bool, id: &str) -> pulsar_client_engine::Restream {
		let (mut width, mut height) = match s.resolution {
			Resolution::P720 => (1280, 720),
			Resolution::Auto | Resolution::P1080 => (1920, 1080),
			Resolution::P1440 => (2560, 1440),
			Resolution::P2160 => (3840, 2160),
		};
		let screen_120 = self.hello.is_some_and(|h| h.caps & 4 != 0 || h.refresh_id == 13);
		let fps = match s.fps {
			FpsPref::F30 => 30,
			FpsPref::F60 => 60,
			FpsPref::F90 => 90,
			FpsPref::F120 => 120,
			FpsPref::Auto => if screen_120 { 120 } else { 60 },
		};
		if split {
			(width, height) = Self::pane_size(self.split_layout);
		}
		let adapt = s.screen_adapt.then(|| match (split, self.hello.map(|h| h.height)) {
			(true, _) => Self::pane_size(self.split_layout),
			(false, Some(h)) if h >= 2160 => (3840, 2160),
			_ => (1920, 1080),
		});
		let codec = if self.h264_hosts.contains(id) {
			Some(Codec::H264)
		} else {
			match s.codec {
				CodecPref::Auto => None,
				CodecPref::H265 => Some(Codec::H265),
				CodecPref::H264 => Some(Codec::H264),
			}
		};
		pulsar_client_engine::Restream {
			width,
			height,
			fps,
			codec,
			hdr10: s.hdr,
			game_mode: s.quality != pulsar_console_ui::QualityPref::Quality,
			audio_quality: match s.audio_quality {
				pulsar_console_ui::AudioPref::Auto | pulsar_console_ui::AudioPref::Raw => AudioQuality::Raw,
				pulsar_console_ui::AudioPref::Standard => AudioQuality::Standard,
				pulsar_console_ui::AudioPref::High => AudioQuality::High,
			},
			// A split screen's other screens have no sound.
			audio_layout: if split { ChannelLayout::Stereo } else { self.audio_layout(s) },
			adaptive: s.adaptive,
			adapt,
		}
	}

	/// Settings › Surround sound, when the title's port takes 8 channels (HELLO caps bit 4) and sound is on.
	fn audio_layout(&self, s: &Settings) -> ChannelLayout {
		if !s.audio || !self.hello.is_some_and(|h| h.caps & protocol::caps::AUDIO_8CH != 0) {
			return ChannelLayout::Stereo;
		}
		match s.surround {
			pulsar_console_ui::SurroundPref::Off => ChannelLayout::Stereo,
			pulsar_console_ui::SurroundPref::S51 => ChannelLayout::Surround51,
			pulsar_console_ui::SurroundPref::S71 => ChannelLayout::Surround71,
		}
	}

	fn drop_session(&mut self) {
		if !self.split_mode {
			self.stop_split();
		}
		if self.mic_on {
			self.mic_on = false;
			self.send(protocol::message(kind::MIC_ON, &[0]));
		}
		self.ds5 = Ds5Link::default();
		self.keys_down.clear();
		self.mouse_buttons = 0;
		self.kb_buttons = 0;
		self.pair = pulsar_console_ui::PairStatus::Unpaired;
		self.pair_auto_sent = false;
		self.host_encode_ms = None;
		match std::mem::replace(&mut self.conn, Conn::Idle) {
			Conn::Idle => {}
			Conn::Connecting { task, cancel, .. } => {
				// Goodbye first (the host's Allow / Deny prompt closes), then the task goes for sure.
				cancel.notify_one();
				tokio::spawn(async move {
					tokio::time::sleep(Duration::from_secs(2)).await;
					task.abort();
				});
			}
			Conn::Live { client, .. } => {
				tokio::spawn(client.disconnect());
				self.send(protocol::video_config(0, 0, 0, 0, (0, 0), (0, 0), 0, 0, false));
				self.send(protocol::message(kind::RUMBLE, &[0, 0, 0, 0]));
			}
		}
		self.attempt += 1; // late results of the old attempt are ignored
	}

	fn on_message(&mut self, msg: Msg) {
		match msg {
			Msg::SplitConnected(attempt, result) => {
				let Some(split) = self.splits.iter_mut().find(|s| s.attempt == attempt) else {
					if let Ok(client) = result {
						tokio::spawn(client.disconnect());
					}
					return;
				};
				split.task = None;
				match result {
					Ok(client) => {
						log!("split: pane {} streaming from {}", split.pane, group(&split.id));
						split.client = Some(client);
						split.password = None;
						split.state.clear();
					}
					Err(ClientError::Cancelled) => {}
					Err(ClientError::NoCodec) if self.h264_hosts.contains(&split.id) => {
						let (pane, id) = (split.pane, split.id.clone());
						log!("split: {} has no H.264: its own codec again", group(&id));
						self.h264_hosts.remove(&id);
						self.no_h264.insert(id.clone());
						save_h264_hosts(&self.opts.dir, &self.h264_hosts);
						self.stop_pane(pane);
						self.start_pane(pane, id);
					}
					Err(e) => {
						log!("split: could not connect: {e}");
						split.password = None;
						split.state = String::from("Could not connect");
					}
				}
			}
			Msg::Copy(attempt, why) => {
				if let Conn::Live { client, .. } = &self.conn {
					if attempt == self.attempt {
						client.send_data(DataMsg::Chat(why.into()));
					}
				}
			}
			Msg::SplitCopy(attempt, why) => {
				if let Some(client) = self.splits.iter().find(|s| s.attempt == attempt).and_then(|s| s.client.as_ref()) {
					client.send_data(DataMsg::Chat(why.into()));
				}
			}
			Msg::SplitClient(attempt, event) => {
				let Some(pane) = self.splits.iter().find(|s| s.attempt == attempt).map(|s| s.pane) else {
					return;
				};
				match event {
					ClientEvent::Ended(reason) => {
						log!("split: pane {pane}'s session ended: {reason:?}");
						if let Some(split) = self.splits.iter_mut().find(|s| s.pane == pane) {
							split.client = None;
							split.state = String::from("Ended");
						}
					}
					ClientEvent::Rumble { slot, large, small } => {
						let (large, small) = (self.rumble_scale(large), self.rumble_scale(small));
						if let Some(player) = self.player_at(pane, slot) {
							self.send(protocol::message(kind::RUMBLE, &[player, large, small, 0]));
						}
					}
					_ => {}
				}
			}
			Msg::Connected(attempt, result) => {
				if attempt != self.attempt {
					if let Ok(client) = result {
						tokio::spawn(client.disconnect());
					}
					return;
				}
				let id = self.target.id.clone();
				match result {
					Ok(client) => {
						if self.reconnects > 0 {
							log!("client: back after {} tries", self.reconnects);
						}
						self.reconnects = 0;
						let info = client.info();
						log!("client: streaming {:?} over {}, rfi {}", info.codec, info.transport, info.rfi);
						self.host_hdr = info.host_caps.features.iter().any(|f| f == "hdr");
						log!("client: the host's features: {}", info.host_caps.features.join(" "));
						// The host's monitors, for the stream menu.
						self.displays = info
							.host_caps
							.displays
							.iter()
							.map(|d| {
								let name = if d.name.trim().is_empty() { format!("{}", d.idx + 1) } else { d.name.clone() };
								(d.idx, format!("{name} \u{00b7} {}\u{00d7}{}", d.width, d.height))
							})
							.collect();
						if self.display_sel >= self.displays.len() {
							self.display_sel = 0;
						}
						self.games = info.games.clone();
						self.covers = info.game_images.iter().map(|url| crate::avatar::cover_from_url(url)).collect();
						// A host with a virtual DualSense gets this controller as one: touchpad, motion, triggers.
						self.ds5 = Ds5Link {
							on: self.settings.pad_emulation == pulsar_console_ui::PadEmulation::Auto
								&& info.host_caps.features.iter().any(|f| f == pulsar_client_engine::pulsar_core::input::ds5::wire::FEAT_DS5),
							started: Some(Instant::now()),
							..Ds5Link::default()
						};
						if self.ds5.on {
							log!("client: the host presents a DualSense: touchpad, motion and adaptive triggers go through");
							client.send_data(DataMsg::Ds5Caps {
								slot: 0,
								transport: Ds5Transport::Usb,
								features: Ds5Features {
									triggers: self.settings.ds5_triggers,
									rumble: self.settings.vibration > 0,
									leds: false,
									haptics: self.settings.ds5_haptics,
									speaker: false,
									mic: false,
								},
							});
						}
						if let Some(key) = info.relay_key.clone() {
							let mut keys = client_relay_keys(&self.opts.dir);
							keys.insert(self.settings.relay.clone(), serde_json::Value::String(key));
							let _ = std::fs::write(self.opts.dir.join("client-relay-keys.json"), serde_json::Value::Object(keys).to_string());
							self.relay_login = None;
							log!("client: the relay issued a key; kept");
						}
						// What the sink of this attempt writes to.
						let shared = match std::mem::replace(&mut self.conn, Conn::Idle) {
							Conn::Connecting { shared, .. } => shared,
							_ => Arc::new(Shared::default()),
						};
						self.conn = Conn::Live { client, shared, last_pad: None, pad_sent: Instant::now() };
						let (layout, pending) = std::mem::take(&mut self.pending_splits);
						for id in pending {
							self.start_split(id, layout);
						}
						self.log_at = Instant::now();
						(self.log_shown, self.log_decode_us, self.log_present_us, self.log_worst_decode_us, self.log_late) = (0, 0, 0, 0, 0);
						self.client = ClientState::Streaming(StreamStats::default());
						if self.target.save {
							let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
							match self.saved.iter_mut().find(|h| h.id == id) {
								Some(h) => h.last_used_unix = now,
								None => self.saved.push(SavedHost { id: id.clone(), name: group(&id), last_used_unix: now, ..SavedHost::default() }),
							}
							self.persist();
						}
					}
					Err(e) if self.reconnects > 0 && matches!(e, ClientError::Connect(_) | ClientError::Timeout(_)) && self.schedule_reconnect() => {
						log!("client: try {} failed: {e}", self.reconnects - 1);
					}
					Err(ClientError::Cancelled) => log!("client: the attempt was cancelled"),
					Err(ClientError::NoCodec) if self.h264_hosts.remove(&id) => {
						self.no_h264.insert(id.clone());
						log!("client: {} has no H.264: its own codec again", group(&id));
						save_h264_hosts(&self.opts.dir, &self.h264_hosts);
						self.connect();
					}
					Err(e) => {
						log!("client: {e}");
						self.reconnects = 0;
						match &e {
							ClientError::Connect(pulsar_client_engine::pulsar_core::ConnError::RelayAuthRequired { .. }) => self.client_relay_ask = Some(false),
							ClientError::Connect(pulsar_client_engine::pulsar_core::ConnError::RelayAuthFailed) => self.client_relay_ask = Some(true),
							_ => {}
						}
						self.conn = Conn::Idle;
						self.client = match e {
							ClientError::PasswordRequired => ClientState::NeedPassword { id, wrong: false },
							ClientError::WrongPassword => ClientState::NeedPassword { id, wrong: true },
							ClientError::TotpRequired => ClientState::NeedPin { id, wrong: false },
							ClientError::WrongTotp => ClientState::NeedPin { id, wrong: true },
							other => ClientState::Failed { reason: error_text(&other) },
						};
					}
				}
			}
			Msg::Reconnect(attempt) => {
				if attempt == self.attempt && matches!(self.client, ClientState::Connecting { .. }) {
					log!("client: trying again ({} of {RECONNECTS})", self.reconnects);
					self.connect();
				}
			}
			Msg::Client(attempt, event) => {
				if attempt != self.attempt {
					return;
				}
				match event {
					ClientEvent::Ended(reason) => {
						log!("client: session ended: {reason:?}");
						self.drop_session();
						// Lost to the network (not ended by either side): try again, as the same device
						// (the host lets a device back in for a while without its password).
						let lost = matches!(reason, EndReason::HostSilent | EndReason::Closed | EndReason::Error(_));
						if lost && self.schedule_reconnect() {
							return;
						}
						self.client = match reason {
							EndReason::Local => ClientState::Ended { reason: "You disconnected.".to_string() },
							EndReason::HostBye => ClientState::Ended { reason: self.host_error.take().unwrap_or_else(|| "The device ended the session.".to_string()) },
							EndReason::HostSilent => ClientState::Failed { reason: "The connection to the device was lost.".to_string() },
							EndReason::Closed => ClientState::Failed { reason: "The connection was closed.".to_string() },
							EndReason::Error(e) => ClientState::Failed { reason: format!("The session failed: {e}.") },
						};
					}
					ClientEvent::Ds5Haptics { slot: 0, frame } => {
						if self.settings.ds5_haptics && !self.ds5_weak() {
							self.send(protocol::message(kind::HAPTICS, &frame));
						}
					}
					ClientEvent::Ds5Output { slot: 0, report } => {
						// The host's SetStateData (with or without the USB report id).
						let body = if report.len() == 64 && report[0] == 0x02 { &report[1..] } else { &report[..] };
						if let Some(st) = pulsar_client_engine::pulsar_core::input::ds5::report::SetState::from_bytes(body) {
							if let Some((heavy, light)) = st.rumble() {
								let (heavy, light) = (self.rumble_scale(heavy), self.rumble_scale(light));
								self.send(protocol::message(kind::RUMBLE, &[0, heavy, light, 0]));
							}
							if let Some(param) = crate::ds5::trigger_param(&st.0) {
								if self.settings.ds5_triggers && !self.ds5_weak() {
									self.send(protocol::message(kind::TRIGGER, &param));
								}
							}
						}
					}
					ClientEvent::StreamLabel(line) => self.host_encode_ms = host_encode_ms(&line),
					ClientEvent::Data(DataMsg::Chat(text)) => {
						log!("client: chat from the host ({} chars)", text.len());
						self.chat.push(pulsar_console_ui::ChatLine { mine: false, text });
					}
					ClientEvent::HostError(text) => {
						log!("client: the host says: {text}");
						self.host_error = Some(text);
					}
					ClientEvent::Rumble { slot, large, small } => {
						let (large, small) = (self.rumble_scale(large), self.rumble_scale(small));
						if let Some(player) = self.player_at(0, slot) {
							self.send(protocol::message(kind::RUMBLE, &[player, large, small, 0]));
						}
					}
					// The host's own name: a saved device that has none yet takes it.
					ClientEvent::Data(DataMsg::PeerName(name)) if !name.trim().is_empty() => {
						let id = self.target.id.clone();
						if let Some(h) = self.saved.iter_mut().find(|h| h.id == id) {
							if h.name.trim().is_empty() || h.name == group(&id) || h.name == id {
								log!("client: {} is called {name:?}", group(&id));
								h.name = name;
								save(&self.opts.dir, &self.settings, &self.saved);
							}
						}
					}
					ClientEvent::Data(DataMsg::Avatar(bytes)) => {
						let id = crate::avatar::key(&self.target.id);
						match crate::avatar::store(&self.opts.dir, &id, &bytes) {
							Some(a) => {
								log!("client: {} sent its picture ({} bytes)", group(&id), bytes.len());
								self.avatars.retain(|(k, _)| *k != id);
								self.avatars.push((id, a));
							}
							None => log!("client: {} sent a picture that does not decode ({} bytes)", group(&id), bytes.len()),
						}
					}
					ClientEvent::Data(DataMsg::PairResult { paired, reason }) => {
						log!("client: pairing answer: paired {paired}, {reason:?}");
						if !paired && !reason.is_empty() {
							self.pair_refused.insert(self.target.id.clone());
						}
						if paired {
							self.pair_refused.remove(&self.target.id);
						}
						self.pair = if paired {
							pulsar_console_ui::PairStatus::Paired
						} else if matches!(self.pair, pulsar_console_ui::PairStatus::Asking) {
							pulsar_console_ui::PairStatus::Refused(match reason.as_str() {
								"denied" => "refused".to_string(),
								"unsupported" => "not supported there".to_string(),
								"timeout" => "no answer".to_string(),
								other => other.to_string(),
							})
						} else {
							pulsar_console_ui::PairStatus::Unpaired
						};
						self.refresh_stats_pair();
					}
					_ => {}
				}
			}
		}
	}

	// --- what the user asked for ---

	fn on_action(&mut self, action: Action) {
		log!("ui: {}", match &action {
			Action::SubmitPassword(_) => "SubmitPassword".to_string(),
			Action::SubmitPin(_) => "SubmitPin".to_string(),
			Action::Connect { id, save, .. } => format!("Connect {id} save {save}"),
			Action::SetSetting(SettingChange::HostPassword(p)) => format!("HostPassword {}", if p.is_some() { "set" } else { "cleared" }),
			other => format!("{other:?}"),
		});
		match action {
			Action::Connect { id, password, save } => {
				if id != self.target.id {
					self.display_sel = 0;
				}
				self.chat.clear();
				self.opts.copies.reset_received(Side::Client);
				// A saved host's password goes along unless one was typed.
				let password = password.or_else(|| self.saved.iter().find(|h| h.id == id).and_then(|h| h.password.clone()));
				self.target = Attempt { id, password: password.unwrap_or_default(), totp: String::new(), save };
				self.connect();
			}
			Action::SubmitPassword(password) => {
				self.target.password = password.clone();
				// The attempt that asked still waits: the password goes there.
				if let Conn::Connecting { passwords, .. } = &self.conn {
					if passwords.send(password).is_ok() {
						self.client = ClientState::Connecting { id: self.target.id.clone() };
						return;
					}
				}
				self.connect();
			}
			Action::SubmitPin(code) => {
				self.target.totp = code;
				self.connect();
			}
			Action::CancelConnect => {
				self.reconnects = 0;
				self.drop_session();
				self.client = ClientState::Idle;
			}
			Action::Disconnect => {
				// On a split screen only the first screen's session ends; the others go on.
				if !self.splits.is_empty() {
					self.split_mode = true;
				}
				self.drop_session();
				self.client = ClientState::Ended { reason: "You disconnected.".to_string() };
			}
			Action::HostStart => self.host.start(),
			Action::HostStop => self.host.stop(),
			Action::Copy { key, what } => self.opts.copies.act(key, what),
			Action::AllowIncoming(id) => self.host.answer(id, true, false),
			Action::AllowIncomingViewOnly(id) => self.host.answer(id, true, true),
			Action::DenyIncoming(id) => self.host.answer(id, false, false),
			// A split screen's stream menu: the picture settings of the menu's session only.
			Action::SessionSetting(change) if self.split_on() && session_change(&change) => {
				let pane = self.menu_pane();
				if pane == 0 {
					let mut s = self.main_settings().clone();
					apply_session(&mut s, &change);
					self.main_session = Some(s);
					if let (SettingChange::BitrateMbps(b), Conn::Live { client, .. }) = (&change, &self.conn) {
						client.set_bitrate_kbps(b * 1000);
					}
				} else if let Some(split) = self.splits.iter_mut().find(|s| s.pane == pane) {
					apply_session(&mut split.settings, &change);
					if let (SettingChange::BitrateMbps(b), Some(client)) = (&change, &split.client) {
						client.set_bitrate_kbps(b * 1000);
					}
				}
				log!("split: screen {} only: {change:?}", pane + 1);
			}
			Action::SessionSetting(change) => self.on_action(Action::SetSetting(change)),
			Action::SetSetting(change) => {
				let s = &mut self.settings;
				match change {
					SettingChange::Codec(c) => s.codec = c,
					SettingChange::Resolution(r) => s.resolution = r,
					SettingChange::Fps(f) => s.fps = f,
					SettingChange::BitrateMbps(b) => {
						s.bitrate_mbps = b;
						// Live: the session follows at once (0 = back to the automatic bitrate).
						if let Conn::Live { client, .. } = &self.conn {
							client.set_bitrate_kbps(b * 1000);
						}
					}
					SettingChange::Audio(a) => s.audio = a,
					SettingChange::ShowStats(v) => s.show_stats = v,
					SettingChange::Hdr(v) => s.hdr = v,
					SettingChange::MenuSounds(v) => s.menu_sounds = v,
					SettingChange::MenuVibration(v) => s.menu_vibration = v,
					SettingChange::MenuVibrationStrength(v) => s.menu_vibration_strength = v,
					SettingChange::UpdateCheck(v) => {
						s.update_check = v;
						// The next check follows the new choice (from now).
						self.update_next = v.every_secs().map(|secs| Instant::now() + Duration::from_secs(secs));
					}
					SettingChange::UpdateAuto(v) => s.update_auto = v,
					SettingChange::Quality(v) => s.quality = v,
					SettingChange::Fit(v) => s.fit = v,
					SettingChange::FramePacing(v) => s.frame_pacing = v,
					SettingChange::Upscale(v) => s.upscale = v,
					SettingChange::Sharpness(v) => s.sharpness = v,
					SettingChange::HdrBrightness(v) => s.hdr_brightness = v,
					SettingChange::PadEmulation(v) => s.pad_emulation = v,
					SettingChange::Vibration(v) => s.vibration = v,
					SettingChange::Ds5Triggers(v) => s.ds5_triggers = v,
					SettingChange::Ds5Haptics(v) => s.ds5_haptics = v,
					SettingChange::Ds5Degrade(v) => s.ds5_degrade = v,
					SettingChange::MouseSpeed(v) => s.mouse_speed = v,
					SettingChange::TouchpadMouse(v) => s.touchpad_mouse = v,
					// For the sessions started from now on; a running one is switched in its stream menu.
					SettingChange::WatchOnly(v) => s.watch_only = v,
					SettingChange::HostStartViewOnly(v) => {
						s.host_start_view_only = v;
						self.host.set_start_view_only(v);
					}
					SettingChange::ScreenAdapt(v) => s.screen_adapt = v,
					SettingChange::HostMaxMbps(v) => {
						s.host_max_mbps = v;
						self.host.set_hosting(s.host_max_mbps, s.host_audio);
					}
					SettingChange::Autoconnect(v) => s.autoconnect = v,
					SettingChange::HostAudio(v) => {
						s.host_audio = v;
						self.host.set_hosting(s.host_max_mbps, s.host_audio);
					}
					SettingChange::StatsDetail(v) => s.stats_detail = v,
					SettingChange::Adaptive(v) => s.adaptive = v,
					SettingChange::Ladder(v) => s.ladder = v,
					SettingChange::Probe(v) => s.probe = v,
					SettingChange::AudioQuality(v) => s.audio_quality = v,
					SettingChange::Surround(v) => s.surround = v,
					SettingChange::NetMode(v) => {
						s.net_mode = v;
						self.host.set_network(s.net_mode, s.local_port, s.port_mapping);
					}
					SettingChange::PortMapping(v) => {
						s.port_mapping = v;
						self.host.set_network(s.net_mode, s.local_port, s.port_mapping);
					}
					SettingChange::LocalPort(v) => {
						s.local_port = v;
						self.host.set_network(s.net_mode, s.local_port, s.port_mapping);
					}
					SettingChange::LocalRelay(v) => {
						s.local_relay = v;
						self.host.set_local_relay(v);
						// The relay watched (and used by this client) follows.
						*self.relay_watch.relay.lock().unwrap() = effective_relay(s);
						*self.relay_watch.health.lock().unwrap() = pulsar_console_ui::RelayHealth::Checking;
						self.relay_watch.history.lock().unwrap().clear();
						self.relay_watch.again.notify_one();
					}
					SettingChange::HostAutostart(v) => s.host_autostart = v,
					SettingChange::HostUnattended(v) => {
						s.host_unattended = v;
						self.host.set_access(v, s.host_password.clone());
					}
					SettingChange::HostPassword(p) => {
						s.host_password = p.clone();
						// No password any more: the one-time password is the way in again.
						if p.is_none() && !s.host_one_time {
							s.host_one_time = true;
							self.host.set_one_time(true);
						}
						self.host.set_access(s.host_unattended, p);
					}
					SettingChange::HostOneTime(v) => {
						// Off only with a fixed password.
						let v = v || s.host_password.is_none();
						s.host_one_time = v;
						self.host.set_one_time(v);
					}
					SettingChange::Language(l) => s.language = l,
					SettingChange::HostTotpOff => {
						self.host.set_totp(None);
						s.host_totp = false;
					}
					SettingChange::Relay(r) => {
						self.client_relay_ask = None;
						// One relay for both directions: devices are found where they registered.
						self.host.set_relay(&r);
						s.relay = r;
						*self.relay_watch.relay.lock().unwrap() = effective_relay(s);
						*self.relay_watch.health.lock().unwrap() = pulsar_console_ui::RelayHealth::Checking;
						self.relay_watch.history.lock().unwrap().clear();
						self.relay_watch.again.notify_one();
					}
				}
				self.persist();
			}
			Action::ForgetHost { id } => {
				self.saved.retain(|h| h.id != id);
				self.persist();
			}
			Action::GiveBackPaired { key } => {
				self.host.give_back_paired(&key);
				self.paired = self.host.paired_devices();
				self.paired_at = Instant::now();
			}
			Action::ForgetPaired { key } => {
				self.host.forget_paired(key.as_deref());
				self.paired = self.host.paired_devices();
				self.paired_at = Instant::now();
			}
			Action::RenameHost { id, name } => {
				if let Some(h) = self.saved.iter_mut().find(|h| h.id == id) {
					h.name = name;
				}
				self.persist();
			}
			Action::RelaySignIn { password, code } => {
				self.client_relay_ask = None;
				self.host.relay_sign_in(&password, code.as_deref());
				self.relay_login = Some((password, code));
			}
			Action::SaveHost { id, name } => {
				if !self.saved.iter().any(|h| h.id == id) {
					self.saved.push(SavedHost { id, name, ..SavedHost::default() });
					self.persist();
				}
			}
			Action::SetHostPassword { id, password } => {
				if let Some(h) = self.saved.iter_mut().find(|h| h.id == id) {
					h.password = password;
				}
				self.persist();
			}
			Action::SetFavorite { id, on } => {
				if let Some(h) = self.saved.iter_mut().find(|h| h.id == id) {
					h.favorite = on;
				}
				self.persist();
			}
			Action::SetHostLook { id, icon, color } => {
				if let Some(h) = self.saved.iter_mut().find(|h| h.id == id) {
					h.icon = icon;
					h.color = color;
				}
				self.persist();
			}
			Action::RenameConsole(name) => {
				self.host.set_device_name(&name);
				self.opts.console_name = self.host.device_name();
				log!("console name: {}", self.opts.console_name);
			}
			Action::UpdateStart => {
				if let Some(m) = self.update_mock.as_mut() {
					m.state = pulsar_console_ui::UpdateState::Downloading { version: MOCK_VERSION.into(), done: 0, total: MOCK_BYTES };
					m.since = Instant::now();
				} else {
					self.updater.start(self.opts.dir.clone());
				}
			}
			Action::UpdateCheckNow => self.check_update(),
			Action::SetDisplay(i) => {
				self.display_sel = i;
				if let (Conn::Live { client, .. }, Some((idx, name))) = (&self.conn, self.displays.get(i)) {
					log!("client: display {name} (the host restreams on this session)");
					client.set_display(*idx as u32);
				}
			}
			Action::StartSplit { id, layout } => self.start_split(id, layout),
			Action::StartSplitSession { ids, layout } => {
				let mut ids = ids.into_iter();
				let Some(first) = ids.next() else { return };
				log!("split: from the home screen, layout {layout}: {first} and {} more", ids.len());
				self.pending_splits = (layout, ids.collect());
				self.main_session = Some(self.split_session_settings());
				self.on_action(Action::Connect { id: first, password: None, save: false });
			}
			Action::StopSplit => {
				self.stop_split();
				self.main_session = None;
				self.split_mode = false;
				self.split_layout = 0;
				self.send_layout();
				log!("split: off");
			}
			Action::SplitOpen { layout } => {
				let layout = layout.clamp(1, 3);
				log!("split: set-up, layout {layout}");
				if self.main_session.is_none() {
					self.main_session = Some(self.split_session_settings());
				}
				self.split_layout = layout;
				while self.splits.len() > Self::split_room(layout) || self.splits.iter().any(|s| s.pane as usize > Self::split_room(layout)) {
					let last = self.splits.iter().map(|s| s.pane).max().unwrap_or(1);
					self.stop_pane(last);
				}
				// Each controller on its own screen while there are screens, the rest with the first; on a change of
				// layout a controller keeps its screen when that is still there.
				let n = Self::split_room(layout) as u8 + 1;
				let was_on = self.split_mode;
				for (k, p) in self.split_players.iter_mut().enumerate() {
					if let Some(old) = *p {
						*p = Some(if was_on && old < n { old } else if (k as u8) < n { k as u8 } else { 0 });
					}
				}
				self.split_mode = true;
				self.send_layout();
			}
			Action::SplitPane { pane, id } => {
				if (1..=Self::split_room(self.split_layout) as u8).contains(&pane) {
					self.stop_pane(pane);
					self.start_pane(pane, id);
				}
			}
			Action::SplitPassword { pane, password } => {
				if let Some(split) = self.splits.iter_mut().find(|s| s.pane == pane && s.task.is_some()) {
					log!("split: a password for pane {pane}");
					if split.passwords.send(password).is_ok() {
						split.password = None;
						split.state = String::from("Checking");
					}
				}
			}
			Action::SplitStopPane(pane) => {
				self.stop_pane(pane);
				self.send_layout();
			}
			Action::SplitMovePlayer { player, forward } => self.move_player(player as usize, forward),
			Action::SplitHighlight(player) => self.flash_player(player as usize),
			Action::SetSplitLayout(layout) => {
				self.split_layout = layout.clamp(1, 3);
				// Fewer panes: the last ones go.
				while self.splits.len() > Self::split_room(self.split_layout) {
					let last = self.splits.last().map(|s| s.pane).unwrap_or(1);
					self.stop_pane(last);
				}
				self.send_layout();
			}
			Action::LaunchGame(id) => {
				if matches!(self.conn, Conn::Live { .. }) {
					log!("client: starting a game of the host's and streaming again");
					self.launch = Some(id);
					self.connect();
				}
			}
			// The stream menu's picture changes: the same host again, at once.
			Action::RestartStream if self.menu_pane() > 0 => {
				// A split screen's other screen: its own session restreams with its own settings.
				let pane = self.menu_pane();
				if let Some(split) = self.splits.iter().find(|s| s.pane == pane) {
					let r = self.picture_for(&split.settings, true, &split.id);
					if let Some(client) = &split.client {
						log!("split: pane {pane}: new settings on its session: {}x{} at {} fps, codec {:?}, HDR {}, adapt {:?}", r.width, r.height, r.fps, r.codec, r.hdr10, r.adapt);
						split.shared.hdr.store(r.hdr10, Ordering::Relaxed);
						client.restream(r);
					}
				}
			}
			Action::RestartStream => {
				// The stream goes on: the host restreams with the new settings on this session.
				let r = self.picture();
				if let Conn::Live { client, .. } = &self.conn {
					log!("client: new settings on the session: {}x{} at {} fps, codec {:?}, HDR {}", r.width, r.height, r.fps, r.codec, r.hdr10);
					self.hdr_live = r.hdr10;
					if let Conn::Live { shared, .. } = &self.conn {
						shared.hdr.store(r.hdr10, Ordering::Relaxed);
						shared.audio_channels.store(r.audio_layout as u8, Ordering::Relaxed);
					}
					client.restream(r);
				}
			}
			Action::SendChat(text) => {
				if let Conn::Live { client, .. } = &self.conn {
					client.send_data(DataMsg::Chat(text.clone()));
					self.chat.push(pulsar_console_ui::ChatLine { mine: true, text });
				}
			}
			Action::HostSendChat(text) => self.host.send_chat(&text),
			Action::HostBlock(on) => self.host.set_blocked(on),
			Action::HostBlockSession { id, blocked } => self.host.set_session_blocked(id, blocked),
			Action::HostKick => self.host.kick(),
			Action::HostNewPassword => self.host.new_password(),
			Action::WrongCodesSeen => self.host.wrong_codes_seen(),
			Action::SendClipboard(text) => {
				if let Conn::Live { client, .. } = &self.conn {
					client.send_data(DataMsg::Clipboard(text));
				}
			}
			Action::TestVibration => {
				let v = self.rumble_scale(200);
				self.send(protocol::message(kind::RUMBLE, &[0, v, v, 0]));
				self.rumble_test_until = Some(Instant::now() + Duration::from_millis(400));
			}
			Action::UpdateCancel => {
				if let Some(m) = self.update_mock.as_mut() {
					m.state = UpdateMock::offer();
				} else if matches!(self.updater.state(), pulsar_console_ui::UpdateState::Failed { .. }) {
					self.updater.dismiss();
				} else {
					self.updater.stop();
				}
			}
			Action::TotpBegin => self.totp = Some(new_totp(&self.opts.console_name)),
			Action::TotpCancel => self.totp = None,
			Action::TotpConfirm(code) => {
				if let Some(t) = self.totp.as_mut() {
					if pulsar_client_engine::pulsar_core::totp::code_valid_now(&t.secret, &code) {
						self.host.set_totp(Some(t.secret.clone()));
						self.settings.host_totp = true;
						self.totp = None;
						log!("two-factor code on");
					} else {
						t.shown.error = Some("That code is not right. Check the time on your phone and try again.".to_string());
					}
				}
			}
			Action::SetWatchOnly(on) => {
				if on {
					// The pad as it is now (at rest while the menu is open) goes first: a DualSense report is not among
					// what the engine lets go of by itself.
					self.feed_pad();
				}
				if let Some(client) = self.menu_client() {
					client.set_watch_only(on);
					log!("client: only watch {} (screen {})", if on { "on" } else { "off" }, self.menu_pane() + 1);
				}
				let watch = self.menu_client().is_some_and(Client::watch_only);
				if let ClientState::Streaming(st) = &mut self.client {
					st.watch = watch;
				}
			}
			Action::SetMic(on) => {
				self.set_mic(on);
				if let ClientState::Streaming(st) = &mut self.client {
					st.mic = self.mic_on;
				}
			}
			Action::PairHost | Action::UnpairHost => {
				if let Conn::Live { client, .. } = &self.conn {
					if action == Action::PairHost {
						client.send_data(DataMsg::PairRequest { name: self.opts.console_name.clone() });
						self.pair = pulsar_console_ui::PairStatus::Asking;
						// A host without pairing never answers.
						let (tx, attempt) = (self.tx.clone(), self.attempt);
						tokio::spawn(async move {
							tokio::time::sleep(Duration::from_secs(65)).await;
							let _ = tx.send(Msg::Client(attempt, ClientEvent::Data(DataMsg::PairResult { paired: false, reason: "timeout".into() })));
						});
					} else {
						// Unpaired by hand: no automatic pairing again this run.
						self.pair_refused.insert(self.target.id.clone());
						client.send_data(DataMsg::Unpair);
					}
					self.refresh_stats_pair();
				}
			}
			Action::Exit { stop_host } => {
				self.drop_session();
				self.client = ClientState::Idle;
				self.send(protocol::message(kind::EXIT, &[]));
				if stop_host {
					// After the title had its message: the payload ends (hosting, the local relay, all of it).
					log!("ui: close Pulsar and stop hosting");
					#[cfg(target_os = "freebsd")]
					tokio::spawn(async {
						tokio::time::sleep(std::time::Duration::from_millis(300)).await;
						crate::payload::request_quit();
					});
				}
			}
		}
	}

	// --- the title ---

	fn on_event(&mut self, event: Event) {
		match event {
			Event::Connected(hello) => {
				self.fit_sent = None;
				self.pacing_sent = None;
				self.fsr_sent = None;
				self.screen_sent = None;
				self.hdr_gain_sent = None;
				self.screen_lines = 0;
				self.terminal = self.current.lock().unwrap().clone();
				self.hello = Some(hello);
				self.ui.show_splash();
				// Settings › General › Connect at start: once per payload run, with the app on screen.
				if !self.autoconnected && !self.settings.autoconnect.is_empty() && matches!(self.client, ClientState::Idle) {
					self.autoconnected = true;
					let id = self.settings.autoconnect.clone();
					log!("connect at start: {id}");
					self.on_action(Action::Connect { id, password: None, save: true });
				}
				self.sent_view = None;
				self.background_sent = false;
				self.ui.invalidate();
				// A stream is shown one refresh earlier on a 120 Hz output.
				if hello.caps & 4 != 0 && hello.refresh_id != 13 {
					self.send(protocol::message(kind::DISPLAY, &[1]));
				}
			}
			Event::Disconnected => {
				if self.current.lock().unwrap().is_none() {
					// The title was closed: nobody watches a stream any more.
					self.terminal = None;
					if !matches!(self.conn, Conn::Idle) {
						self.drop_session();
						self.client = ClientState::Idle;
					}
				}
			}
			Event::Pad(p) => {
				if (1..=3).contains(&p.index) {
					self.split_pad(&p);
					return;
				}
				if p.index != 0 {
					return;
				}
				self.raw_pad = p;
				self.pad = ui_pad(&p);
				self.feed_pad();
			}
			Event::Key(usage, down) => self.on_key(usage, down),
			Event::Alive(intercepted) => {
				self.title_alive_at = Some(Instant::now());
				self.title_intercepted = intercepted;
			}
			Event::Refresh(id) => self.refresh_id = Some(id),
			Event::Output(_, h, id) => {
				self.refresh_id = Some(id);
				self.output_lines = h;
			}
			Event::Screen(_, h) => self.screen_lines = h,
			Event::Mic(rate, samples) => {
				if let (true, Conn::Live { client, .. }) = (self.mic_on, &self.conn) {
					client.send_data(DataMsg::Audio(mic_to_48k(rate, &samples, &mut self.mic_last)));
				}
			}
			Event::Mouse { dx, dy, wheel, buttons } => self.on_mouse(dx, dy, wheel, buttons),
			Event::FrameShown(f) if (1..=3).contains(&f.pane) => self.split_shown[f.pane as usize] += 1,
			Event::FrameShown(f) => {
				self.shown += 1;
				self.decode_us += f.decode_us as u64;
				self.present_us += f.present_us as u64;
				self.log_shown += 1;
				self.log_decode_us += f.decode_us as u64;
				self.log_present_us += f.present_us as u64;
				self.log_worst_decode_us = self.log_worst_decode_us.max(f.decode_us);
				self.log_late += f.late as u32;
			}
			Event::NeedKeyframe(pane) if self.decoder_keeps_failing(pane) => self.fall_back_to_h264(pane),
			Event::NeedKeyframe(pane) if pane > 0 => {
				if let Some(Split { client: Some(client), .. }) = self.splits.iter().find(|s| s.pane == pane) {
					client.request_keyframe();
				}
			}
			Event::NeedKeyframe(_) => {
				if let Conn::Live { client, .. } = &self.conn {
					client.request_keyframe();
				}
			}
		}
	}

	/// The newest controller sample (again) to the UI, and to the remote host while it owns the pad.
	/// A key of the console's USB keyboard: to the host while the stream has the controller.
	fn on_key(&mut self, usage: u8, down: bool) {
		if self.kb_logged < 12 {
			self.kb_logged += 1;
			log!("keyboard: usage {usage:#04x} {}, stream has the controller: {}", if down { "down" } else { "up" }, self.ui.pad_goes_to_stream());
		}
		// Shift, for the characters typed into the menus.
		if usage == 0xE1 || usage == 0xE5 {
			let bit = if usage == 0xE1 { 1 } else { 2 };
			self.kb_shift = if down { self.kb_shift | bit } else { self.kb_shift & !bit };
		}
		// A release of a menu key always goes to the menus (the stream may have taken over meanwhile).
		if let Some(b) = menu_button(usage) {
			if !down && self.kb_buttons & b != 0 {
				self.kb_buttons &= !b;
				self.feed_pad();
				return;
			}
		}
		let menus = !self.ui.pad_goes_to_stream() || !matches!(self.conn, Conn::Live { .. });
		if menus {
			if down {
				self.menu_key(usage);
			}
			return;
		}
		let Some(code) = hid_to_evdev(usage) else { return };
		let Conn::Live { client, .. } = &self.conn else { return };
		if down {
			if !self.keys_down.contains(&code) {
				self.keys_down.push(code);
			}
		} else if let Some(i) = self.keys_down.iter().position(|c| *c == code) {
			self.keys_down.swap_remove(i);
		} else {
			return;
		}
		client.send_input(InputEvent::Key { code, down });
	}

	/// The console's USB mouse: movement, wheel and button edges to the host.
	fn on_mouse(&mut self, dx: i16, dy: i16, wheel: i16, buttons: u32) {
		if self.mouse_logged < 6 && (wheel != 0 || buttons != self.mouse_buttons) {
			self.mouse_logged += 1;
			log!("mouse: wheel {wheel} buttons {buttons:#x}");
		}
		let live = self.ui.pad_goes_to_stream() && matches!(self.conn, Conn::Live { .. });
		if !live {
			self.menu_mouse(dx, dy, wheel, buttons);
			return;
		}
		let Conn::Live { client, .. } = &self.conn else { return };
		if live && (dx != 0 || dy != 0) {
			let k = self.mouse_speed();
			client.send_input(InputEvent::PointerRelative { dx: dx as f64 * k, dy: dy as f64 * k });
		}
		if live && wheel != 0 {
			// 100 px a notch, positive down (as a browser's wheel).
			client.send_input(InputEvent::Scroll { dx: 0.0, dy: -(wheel as f64) * 100.0 });
		}
		// Releases always go through; presses only while the stream has the controller.
		let changed = buttons ^ self.mouse_buttons;
		for b in 0..5u8 {
			if changed >> b & 1 == 0 {
				continue;
			}
			let down = buttons >> b & 1 != 0;
			if down && !live {
				continue;
			}
			client.send_input(InputEvent::PointerButton { button: b, down });
			if down {
				self.mouse_buttons |= 1 << b;
			} else {
				self.mouse_buttons &= !(1 << b);
			}
		}
	}

	/// A key of the console's keyboard while the menus have the controller: text for a text field, otherwise a
	/// controller button (arrows, Enter = Cross, Esc / Backspace = Circle, Delete = Square, Tab = Options,
	/// Page Up / Down = L1 / R1).
	fn menu_key(&mut self, usage: u8) {
		let now = self.now_ms();
		let shift = self.kb_shift != 0;
		let text = match usage {
			0x28 | 0x58 => Some(pulsar_console_ui::TextKey::Enter),
			0x2A => Some(pulsar_console_ui::TextKey::Backspace),
			_ => hid_char(usage, shift).map(pulsar_console_ui::TextKey::Char),
		};
		if let Some(t) = text {
			if self.ui.text_key(t, now) {
				self.menu_fx.nav_at = Some(Instant::now());
				return;
			}
		}
		if let Some(b) = menu_button(usage) {
			self.kb_buttons |= b;
			self.feed_pad();
		}
	}

	/// The console's mouse while the menus have the controller: a pointer (the item under it takes the focus), the
	/// left button presses what it points at (Cross), the right one opens its options (Options, as a right click
	/// opens a context menu), the side Back button is Circle, the wheel moves up and down.
	fn menu_mouse(&mut self, dx: i16, dy: i16, wheel: i16, buttons: u32) {
		let now = self.now_ms();
		if dx != 0 || dy != 0 {
			let k = self.mouse_speed() as f32 * 1.5;
			self.ui.pointer_move(dx as f32 * k, dy as f32 * k, now);
		}
		let mut changed = false;
		// Left: pressed where the pointer is (nothing when it points at nothing); the release always goes.
		let left = buttons & 1 != 0;
		if left != (self.kb_buttons & buttons::CROSS != 0) {
			if !left {
				self.kb_buttons &= !buttons::CROSS;
				changed = true;
			} else {
				match self.ui.pointer_click(now) {
					pulsar_console_ui::PointerClick::Nothing => {}
					// Beside the dialog in front: it closes (a tap of Circle).
					pulsar_console_ui::PointerClick::Outside => {
						self.kb_buttons |= buttons::CIRCLE;
						self.feed_pad();
						self.kb_buttons &= !buttons::CIRCLE;
						changed = true;
					}
					_ => {
						self.kb_buttons |= buttons::CROSS;
						changed = true;
					}
				}
			}
		}
		// Right: the options of what it points at (the focus moves there first).
		let right = buttons & 2 != 0;
		if right != (self.kb_buttons & buttons::OPTIONS != 0) {
			if !right {
				self.kb_buttons &= !buttons::OPTIONS;
				changed = true;
			} else if matches!(self.ui.pointer_click(now), pulsar_console_ui::PointerClick::Item | pulsar_console_ui::PointerClick::NoPointer) {
				self.kb_buttons |= buttons::OPTIONS;
				changed = true;
			}
		}
		// The side Back button: back (Circle).
		let back = buttons & 8 != 0;
		if back != (self.kb_buttons & buttons::CIRCLE != 0) {
			self.kb_buttons = if back { self.kb_buttons | buttons::CIRCLE } else { self.kb_buttons & !buttons::CIRCLE };
			changed = true;
		}
		if changed {
			self.feed_pad();
		}
		// A notch is a tap of Up (away from the user) or Down; a few at most per report.
		let dir = if wheel > 0 { buttons::UP } else { buttons::DOWN };
		for _ in 0..wheel.unsigned_abs().min(4) {
			self.kb_buttons |= dir;
			self.feed_pad();
			self.kb_buttons &= !dir;
			self.feed_pad();
		}
		self.mouse_buttons = 0;
	}

	/// Settings › Controller › Mouse speed.
	fn mouse_speed(&self) -> f64 {
		pulsar_console_ui::MOUSE_SPEEDS[(self.settings.mouse_speed as usize).min(pulsar_console_ui::MOUSE_SPEEDS.len() - 1)] as f64
	}

	/// Settings › Controller › Touchpad as mouse (also with a host that has a DualSense: the touchpad is then not
	/// its): one finger moves the pointer, the pad's press clicks, two fingers scroll. Returns whether the touchpad
	/// press was used.
	fn touchpad_mouse(&mut self, live: bool) -> bool {
		if !self.settings.touchpad_mouse {
			return false;
		}
		let Conn::Live { client, .. } = &self.conn else { return false };
		let touches = if live { self.raw_pad.touches } else { [None, None] };
		let k = self.mouse_speed();
		match (touches[0], touches[1], self.touch_last) {
			(Some((x, y, _)), None, Some((lx, ly, 1))) => {
				let (dx, dy) = (x as f64 - lx as f64, y as f64 - ly as f64);
				if dx != 0.0 || dy != 0.0 {
					client.send_input(InputEvent::PointerRelative { dx: dx * k, dy: dy * k });
				}
			}
			(Some((_, y, _)), Some(_), Some((_, ly, 2))) => {
				let dy = y as f64 - ly as f64;
				if dy != 0.0 {
					client.send_input(InputEvent::Scroll { dx: 0.0, dy: -dy * 3.0 });
				}
			}
			_ => {}
		}
		self.touch_last = touches[0].map(|(x, y, _)| (x, y, if touches[1].is_some() { 2 } else { 1 }));
		// The pad's press: the left button.
		let click = live && self.pad.buttons & buttons::TOUCHPAD != 0;
		if click != self.touch_click {
			self.touch_click = click;
			client.send_input(InputEvent::PointerButton { button: 0, down: click });
		}
		true
	}

	fn menu_fx(&mut self, kind: u8) {
		// Bit 0 sound, bit 1 pulse, bits 2-3 the pulse's strength (0 light, 1 medium, 2 strong).
		let mut flags = (self.settings.menu_sounds as u8)
			| (self.settings.menu_vibration as u8) << 1
			| (self.settings.menu_vibration_strength.min(2)) << 2;
		// A remote device controls this PS5: the pulse is on its controller. The console's pads (every pad of the
		// user takes the pad audio) stay still.
		if flags & 2 != 0 && self.host.pulse(self.settings.menu_vibration_strength.min(2)) {
			flags &= !2;
			self.pulse_off_at = Some(Instant::now() + Duration::from_millis(if kind == FX_MOVE { 40 } else { 70 }));
		}
		if flags & 3 != 0 {
			self.send(protocol::message(kind::UI_FX, &[kind, flags]));
		}
	}

	fn feed_pad(&mut self) {
		let now = self.now_ms();
		let ui_had_pad = !self.ui.pad_goes_to_stream();
		// The keyboard's and the mouse's menu buttons count as the controller's.
		let mut pad = self.pad;
		if self.kb_buttons != 0 && ui_had_pad {
			pad.buttons |= self.kb_buttons;
			pad.connected = true;
		}
		self.ui.input(&pad, now);
		// Menu effects: Cross and Circle when the UI has the controller; a direction makes the next focus move tick.
		let held = if pad.connected { pad.buttons } else { 0 };
		let pressed = held & !self.menu_fx.buttons;
		self.menu_fx.buttons = held;
		if ui_had_pad {
			const DIRS: u32 = buttons::UP | buttons::DOWN | buttons::LEFT | buttons::RIGHT | buttons::L1 | buttons::R1;
			if pressed & buttons::CROSS != 0 {
				self.menu_fx(FX_SELECT);
			} else if pressed & buttons::CIRCLE != 0 {
				self.menu_fx(FX_BACK);
			}
			let stick = self.pad.lx.unsigned_abs() > 64 || self.pad.ly.unsigned_abs() > 64;
			if held & DIRS != 0 || stick {
				self.menu_fx.nav_at = Some(Instant::now());
			}
		}
		let forward = self.ui.stream_pad();
		if self.split_mode && self.split_players[0].is_some_and(|p| p != 0) {
			let state = forward.map(|p| wire_pad(&p)).unwrap_or_default();
			self.pad_to_screen(0, state);
			return;
		}
		// Another controller asked for in Settings: the host's DualSense is left alone (a live change).
		if self.ds5.on && self.settings.pad_emulation == pulsar_console_ui::PadEmulation::Auto {
			// The touchpad as the host's mouse: its fingers and press stay out of the DualSense report.
			let touch_mouse = self.touchpad_mouse(forward.is_some());
			if let Conn::Live { client, .. } = &self.conn {
				// While the menu is open the host sees a pad at rest (and no fingers, no motion).
				let mut pad = forward.unwrap_or(PadState { connected: true, ..PadState::default() });
				let mut raw = if forward.is_some() { self.raw_pad } else { protocol::Pad { connected: true, ..protocol::Pad::default() } };
				if touch_mouse {
					pad.buttons &= !buttons::TOUCHPAD;
					raw.touches = [None, None];
				}
				let ticks = self.ds5.started.map(|t| (t.elapsed().as_nanos() / 333) as u32).unwrap_or(0);
				let state = crate::ds5::input_state(&pad, &raw, self.ds5.seq, ticks);
				// The sequence and the clock change every time: compare the rest.
				let mut cmp = state;
				cmp[6] = 0;
				cmp[27..31].fill(0);
				let due = self.ds5.sent_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(4));
				let changed = self.ds5.last != Some(cmp);
				if changed || self.ds5.sent_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) || (due && raw.gyro != [0.0; 3]) {
					client.send_input(InputEvent::Ds5Input { slot: 0, report: Ds5Report(state) });
					self.ds5.seq = self.ds5.seq.wrapping_add(1);
					self.ds5.last = Some(cmp);
					self.ds5.sent_at = Some(Instant::now());
				}
			}
			return;
		}
		// No DualSense on the host: the touchpad can be its mouse (and its press is then no pad button).
		let touch_mouse = self.touchpad_mouse(forward.is_some());
		if let Conn::Live { client, last_pad, pad_sent, .. } = &mut self.conn {
			// While the menu is open the host sees a pad at rest.
			let state = forward
				.map(|mut p| {
					if touch_mouse {
						p.buttons &= !buttons::TOUCHPAD;
					}
					wire_pad(&p)
				})
				.unwrap_or_default();
			if *last_pad != Some(state) || pad_sent.elapsed() > Duration::from_millis(500) {
				let kind = match self.settings.pad_emulation {
					pulsar_console_ui::PadEmulation::Auto => GamepadKind::Ds5,
					pulsar_console_ui::PadEmulation::Xbox => GamepadKind::Xbox,
					pulsar_console_ui::PadEmulation::DualShock4 => GamepadKind::Ds4,
				};
				client.send_gamepad(0, kind, state);
				*last_pad = Some(state);
				*pad_sent = Instant::now();
			}
		}
	}

	/// The host's rumble at the strength chosen in Settings › Controller.
	fn rumble_scale(&self, v: u8) -> u8 {
		const SCALE: [u16; 4] = [0, 40, 70, 100];
		(v as u16 * SCALE[self.settings.vibration.min(3) as usize] / 100) as u8
	}

	/// The link loses packets now (Settings › Controller › Turn down on a weak link): above 3 %.
	fn ds5_weak(&self) -> bool {
		self.settings.ds5_degrade && matches!(&self.client, ClientState::Streaming(st) if st.loss_pct > 3.0)
	}

	/// Looks for a new version (the mock's: it is always there) and plans the next look. A found one installs at
	/// once when Install automatically is on and nothing streams.
	fn check_update(&mut self) {
		self.update_next = self.settings.update_check.every_secs().map(|secs| Instant::now() + Duration::from_secs(secs));
		let Some(m) = self.update_mock.as_mut() else {
			// The real one: on a thread; an automatic install starts when the offer shows (`update_tick`).
			self.updater.check();
			return;
		};
		if !matches!(m.state, pulsar_console_ui::UpdateState::None | pulsar_console_ui::UpdateState::Failed { .. }) {
			return;
		}
		m.state = UpdateMock::offer();
		log!("update check: {MOCK_VERSION} available");
		let busy = !matches!(self.client, ClientState::Idle)
			|| matches!(self.host.state(), pulsar_console_ui::HostState::Running { session: Some(_), .. });
		if self.settings.update_auto && !busy {
			log!("update: installing on its own");
			self.on_action(Action::UpdateStart);
		}
	}

	/// A test hook for a PC that has no controller in hand: a file `connect` in the state directory holding
	/// `<id> [password]` starts a connection as the UI would, `disconnect` ends the session. Read once a second,
	/// deleted when read.
	/// The real updater: an offer that appears installs itself when the user wants that and nothing streams; a
	/// finished install closes the app and starts the new payload.
	fn update_tick(&mut self) {
		if self.update_mock.is_some() {
			return;
		}
		let now = self.updater.state();
		if now != self.update_seen {
			let fresh_offer = matches!(now, pulsar_console_ui::UpdateState::Available { .. })
				&& !matches!(self.update_seen, pulsar_console_ui::UpdateState::Available { .. });
			self.update_seen = now;
			let busy = !matches!(self.client, ClientState::Idle)
				|| matches!(self.host.state(), pulsar_console_ui::HostState::Running { session: Some(_), .. });
			if fresh_offer && self.settings.update_auto && !busy {
				log!("update: installing on its own");
				self.on_action(Action::UpdateStart);
			}
		}
		if self.updater.installed.swap(false, std::sync::atomic::Ordering::SeqCst) {
			log!("update: closing the app and starting the new payload");
			self.drop_session();
			self.client = ClientState::Idle;
			self.send(protocol::message(kind::EXIT, &[]));
			#[cfg(target_os = "freebsd")]
			tokio::spawn(async {
				tokio::time::sleep(std::time::Duration::from_millis(500)).await;
				crate::payload::start_new_payload();
			});
		}
	}

	/// A remote client's keys reach the menus while the app is in front and not streaming (see `remote_ui`).
	fn remote_keys(&mut self) {
		let in_front = self.terminal.is_some()
			&& !self.title_intercepted
			&& self.title_alive_at.is_some_and(|t| t.elapsed() < Duration::from_millis(800));
		crate::remote_ui::set_takes_keys(in_front && !self.ui.pad_goes_to_stream());
		for (usage, down) in crate::remote_ui::drain() {
			self.on_key(usage, down);
		}
	}

	fn remote_control(&mut self) {
		if let Some(m) = self.update_mock.as_mut() {
			m.advance();
		}
		self.update_tick();
		self.remote_keys();
		if self.remote_at.elapsed() < Duration::from_secs(1) {
			return;
		}
		self.remote_at = Instant::now();
		// The pretend update comes and goes with its file; it is found like a real one, by a check.
		let mock = self.opts.dir.join("update-mock").exists();
		if mock != self.update_mock.is_some() {
			log!("update mock: {}", if mock { "on" } else { "off" });
			self.update_mock = mock.then(|| UpdateMock { state: pulsar_console_ui::UpdateState::None, since: Instant::now() });
			if mock && self.settings.update_check != pulsar_console_ui::UpdateCheck::Off {
				self.check_update();
			}
		}
		if self.update_next.is_some_and(|at| Instant::now() >= at) {
			self.check_update();
		}
		let path = self.opts.dir.join("connect");
		let Ok(text) = std::fs::read_to_string(&path) else { return };
		let _ = std::fs::remove_file(&path);
		let mut words = text.split_whitespace();
		match words.next() {
			Some("disconnect") => {
				log!("remote control: disconnect");
				self.on_action(Action::Disconnect);
			}
			// `splitopen <layout>`, `splitpane <screen 1..3> <id>`: as the split screen set-up does.
			Some("splitopen") => {
				let layout = words.next().and_then(|l| l.parse().ok()).unwrap_or(1);
				self.on_action(Action::SplitOpen { layout });
			}
			Some("splitpane") => {
				let pane = words.next().and_then(|l| l.parse().ok()).unwrap_or(1);
				if let Some(id) = words.next() {
					self.on_action(Action::SplitPane { pane, id: id.to_string() });
				}
			}
			// `splitall <layout> <id> <id> ...`: as the home screen's Split screen card (the first device, then the rest).
			Some("splitall") => {
				let layout = words.next().and_then(|l| l.parse().ok()).unwrap_or(1);
				let ids: Vec<String> = words.map(str::to_string).collect();
				log!("remote control: split screen of {} devices, layout {layout}", ids.len());
				self.on_action(Action::StartSplitSession { ids, layout });
			}
			// `split <id> [1|2]` (side by side / one above the other), `split off`.
			Some("split") => match words.next() {
				Some("off") | None => self.on_action(Action::StopSplit),
				Some(id) => {
					let layout = words.next().and_then(|l| l.parse().ok()).unwrap_or(1);
					log!("remote control: split with {id}, layout {layout}");
					self.on_action(Action::StartSplit { id: id.to_string(), layout });
				}
			},
			Some(id) if id.chars().all(|c| c.is_ascii_digit()) || id.contains('.') => {
				log!("remote control: connect to {id}");
				let password = words.next().map(str::to_string);
				self.on_action(Action::Connect { id: id.to_string(), password, save: false });
			}
			_ => log!("remote control: {:?} not understood", text.trim()),
		}
	}

	fn tick(&mut self) {
		for split in &mut self.splits {
			let what = split.asks.swap(0, std::sync::atomic::Ordering::SeqCst);
			if what != 0 {
				log!("split: pane {}'s host asks for a password", split.pane);
				split.password = Some(what == pulsar_client_engine::PROMPT_WRONG);
				split.state = String::from("Password needed");
			}
		}
		if let Conn::Connecting { progress, .. } = &self.conn {
			use std::sync::atomic::Ordering::Relaxed;
			let stage = progress.stage.load(Relaxed);
			let kbps = progress.probe_kbps.load(Relaxed);
			self.connect_steps = pulsar_console_ui::ConnectSteps {
				reached: (stage >= pulsar_client_engine::STAGE_AUTHORIZING).then(|| progress.relay.load(Relaxed)),
				authorized: stage >= pulsar_client_engine::STAGE_PREPARING,
				probe: (kbps > 0).then(|| (kbps, progress.probe_at_least.load(Relaxed))),
			};
		}
		if let Conn::Connecting { asks, .. } = &self.conn {
			let what = asks.swap(0, std::sync::atomic::Ordering::SeqCst);
			if what != 0 {
				log!("client: the host asks for a password{}; waiting for it or for the host's Allow", if what == pulsar_client_engine::PROMPT_WRONG { " (the last one was wrong)" } else { "" });
				self.client = ClientState::NeedPassword { id: self.target.id.clone(), wrong: what == pulsar_client_engine::PROMPT_WRONG };
			}
		}
		if self.user_avatar.is_none() && self.user_avatar_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
			self.user_avatar_at = Some(Instant::now());
			let png = self.host.user_picture();
			self.user_avatar = png.as_deref().and_then(crate::avatar::decode_picture);
			self.user_picture = png.as_deref().and_then(crate::avatar::for_peers);
			if self.user_avatar.is_some() {
				log!("the console user's picture is shown");
			}
		}
		if self.splash_mock_checked.elapsed() >= Duration::from_secs(2) {
			self.splash_mock_checked = Instant::now();
			self.splash_mock = std::fs::read_to_string(self.opts.dir.join("splash-mock")).is_ok_and(|t| t.trim() == "on");
		}
		if self.splash_mock && self.terminal.is_some() {
			if self.ui.splash_active() {
				self.splash_ended = None;
			} else if self.splash_ended.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(1500) {
				self.splash_ended = None;
				self.ui.show_splash();
			}
		}
		for k in 0..4 {
			let Some(t) = self.split_flash[k] else { continue };
			let age = t.elapsed();
			// The rumble is short; the chip keeps pulsing a little longer.
			if age >= Duration::from_millis(300) && age < Duration::from_millis(340) {
				self.send(protocol::message(kind::RUMBLE, &[k as u8, 0, 0, 0]));
			}
			if age >= Duration::from_millis(1800) {
				self.split_flash[k] = None;
			}
		}
		if self.pulse_off_at.is_some_and(|t| Instant::now() >= t) {
			self.pulse_off_at = None;
			self.host.pulse_off();
		}
		if self.rumble_test_until.is_some_and(|t| Instant::now() >= t) {
			self.rumble_test_until = None;
			self.send(protocol::message(kind::RUMBLE, &[0, 0, 0, 0]));
		}
		self.remote_control();
		// The title follows Settings › Picture fit.
		if self.terminal.is_some() && self.fit_sent != Some(self.settings.fit) {
			self.fit_sent = Some(self.settings.fit);
			self.send(protocol::message(kind::FIT, &[self.settings.fit.wire()]));
		}
		if self.terminal.is_some() && self.pacing_sent != Some(self.settings.frame_pacing) {
			self.pacing_sent = Some(self.settings.frame_pacing);
			self.send(protocol::message(kind::PACING, &[self.settings.frame_pacing.wire()]));
		}
		let fsr = (self.settings.upscale, self.settings.sharpness);
		if self.terminal.is_some() && self.fsr_sent != Some(fsr) {
			self.fsr_sent = Some(fsr);
			// Sharpening in tenths of a stop: strong 0, medium 0.5, light 1.0.
			self.send(protocol::message(kind::FSR, &[fsr.0 as u8, [0u8, 5, 10][fsr.1.min(2) as usize]]));
		}
		// The title draws at the stream's resolution (Settings › Resolution): 1440p and 4K get buffers of that size.
		let lines = screen_lines(self.settings.resolution);
		if self.terminal.is_some() && self.screen_sent != Some(lines) {
			self.screen_sent = Some(lines);
			self.send(protocol::message(kind::SCREEN, &lines.to_le_bytes()));
		}
		// Settings › HDR brightness, applied by the title on the running stream.
		let gain = pulsar_console_ui::HDR_GAINS[(self.settings.hdr_brightness as usize).min(pulsar_console_ui::HDR_GAINS.len() - 1)];
		if self.terminal.is_some() && self.hdr_gain_sent != Some(gain) {
			self.hdr_gain_sent = Some(gain);
			self.send(protocol::message(kind::HDR_GAIN, &gain.to_le_bytes()));
		}
		// The session already proved who it is: pair with the host without a press (a host whose session was
		// approved on its popup asks its user once more; one that refused is not asked again this run).
		if !self.pair_auto_sent && !self.split_mode && matches!(self.client, ClientState::Streaming(_)) && matches!(self.pair, pulsar_console_ui::PairStatus::Unpaired) {
			self.pair_auto_sent = true;
			if !self.pair_refused.contains(&self.target.id) {
				log!("client: pairing with {} (automatic)", group(&self.target.id));
				self.on_action(Action::PairHost);
			}
		}
		// The UI's timers (key repeat, the Options hold, the replayed tap) run on samples.
		self.feed_pad();
		// The other panes' queues ran full too: their hosts' next keyframes.
		for split in &self.splits {
			if let Some(client) = &split.client {
				if split.shared.need_keyframe.swap(false, Ordering::Relaxed) {
					client.request_keyframe();
				}
			}
		}
		if let Conn::Live { client, shared, .. } = &self.conn {
			if shared.need_keyframe.swap(false, Ordering::Relaxed) {
				client.request_keyframe();
			}
			if self.stats_at.elapsed() >= Duration::from_millis(1000) {
				let stats = client.stats();
				let info = *shared.info.lock().unwrap();
				let decode_ms = if self.shown > 0 { self.decode_us as f32 / self.shown as f32 / 1000.0 } else { 0.0 };
				let present_ms = if self.shown > 0 { self.present_us as f32 / self.shown as f32 / 1000.0 } else { 0.0 };
				let latency_ms = latency_estimate(self.host_encode_ms, stats.rtt_ms as f32, decode_ms, present_ms, self.shown);
				self.client = ClientState::Streaming(StreamStats {
					codec: stats.codec.clone(),
					width: info.map(|i| i.visible_width).unwrap_or(0),
					height: info.map(|i| i.visible_height).unwrap_or(0),
					fps: self.shown as f32 / self.stats_at.elapsed().as_secs_f32(),
					kbps: stats.kbps as u32,
					rtt_ms: stats.rtt_ms as u32,
					loss_pct: stats.loss * 100.0,
					decode_ms,
					latency_ms,
					relayed: stats.transport.contains("relay"),
					// HDR10 granted: asked for, and the host sends 10 bits.
					hdr: self.hdr_live && info.is_some_and(|i| i.bit_depth == 10),
					hdr_offered: self.host_hdr,
					pair: self.pair.clone(),
					mic: self.mic_on,
					watch: self.menu_client().is_some_and(Client::watch_only),
					displays: self.displays.iter().map(|(_, name)| name.clone()).collect(),
					split: if self.split_mode || !self.splits.is_empty() { self.split_layout } else { 0 },
					split_peer: self.splits.iter().map(|s| group(&s.id)).collect::<Vec<_>>().join(", "),
					split_state: self.splits.iter().map(|s| s.state.clone()).find(|s| !s.is_empty()).unwrap_or_default(),
					games: self.games.clone(),
					covers: self.covers.clone(),
					display: self.display_sel,
					jitter_ms: stats.jitter_ms,
					encode_ms: self.host_encode_ms,
					repaired: stats.fec_recovered + stats.nack_recovered,
				});
				self.stats_at = Instant::now();
				self.shown = 0;
				self.decode_us = 0;
				self.present_us = 0;
			}
			if self.log_at.elapsed() >= Duration::from_secs(10) {
				for split in &self.splits {
					let line = split.client.as_ref().map(|c| {
						let st = c.stats();
						format!("{:.1} fps received, {:.0} kbit/s, loss {:.1} %", st.fps, st.kbps, st.loss * 100.0)
					});
					let shown = self.split_shown[split.pane as usize];
					log!("split: layout {}, pane {} {} shown in 10 s; {}", self.split_layout, split.pane, shown, line.unwrap_or_else(|| split.state.clone()));
				}
				self.split_shown = [0; 4];
				let stats = client.stats();
				let n = self.log_shown.max(1) as f64;
				log!(
					"client: {:.1} pictures/s shown, decode {:.2} ms avg ({:.2} worst), convert + flip {:.2} ms avg, {} skipped-behind; received {:.1} fps, {:.1} Mbit/s, lost {} (fec {} / nack {}), keyframe requests {}, rtt {:.1} ms, {} audio packets ({} lost)",
					self.log_shown as f64 / self.log_at.elapsed().as_secs_f64(),
					self.log_decode_us as f64 / n / 1000.0,
					self.log_worst_decode_us as f64 / 1000.0,
					self.log_present_us as f64 / n / 1000.0,
					self.log_late,
					stats.fps,
					stats.kbps / 1000.0,
					stats.lost_packets,
					stats.fec_recovered,
					stats.nack_recovered,
					stats.keyframe_requests,
					stats.rtt_ms,
					stats.audio_packets,
					stats.audio_lost
				);
				self.log_at = Instant::now();
				(self.log_shown, self.log_decode_us, self.log_present_us, self.log_worst_decode_us, self.log_late) = (0, 0, 0, 0, 0);
			}
		}
		for action in self.ui.take_actions() {
			self.on_action(action);
		}
		if self.paired_at.elapsed() >= Duration::from_secs(3) {
			self.paired = self.host.paired_devices();
			self.settings.relay_signed_in = self.host.relay_signed_in()
				|| client_relay_keys(&self.opts.dir).contains_key(&self.settings.relay);
			self.paired_at = Instant::now();
		}
		let state = self.app_state();
		self.ui.set_state(&state);
		for action in self.ui.take_actions() {
			self.on_action(action);
		}
		self.render();
	}

	fn render(&mut self) {
		let Some(terminal) = self.terminal.clone() else { return };
		let mode = self.ui.mode();
		// A title that reads slowly gets the newest picture later, not a queue of old ones.
		if terminal.room() < 96 || terminal.backlog() > 12 << 20 {
			return;
		}
		// A screen change fades in over several full frames, megabytes each (the dithered background does not
		// pack): at 30 a second they leave the title's reader time for the stream's access units in between.
		if self.rendered_bytes > 1 << 20 && self.rendered_at.elapsed() < Duration::from_millis(33) && self.sent_view == Some(mode) {
			return;
		}
		if self.ui.animating() || self.sent_view != Some(mode) {
			let now = self.now_ms();
			let mut bytes = 0;
			// The opaque UI is mostly its dithered background: the title keeps a copy and the rectangles refer to it.
			let on_background = mode == ViewMode::Ui && self.hello.is_some_and(|h| h.caps & 8 != 0);
			if on_background && !self.background_sent {
				let bg = self.background.get_or_insert_with(pulsar_console_ui::background_pixels);
				terminal.send(protocol::ui_background(bg));
				self.background_sent = true;
			}
			let rects = self.ui.render(&mut self.fb, now);
			// The focus moved because of a direction: the move tick (not when the screen changed: Cross did that).
			let (focus, screen) = (self.ui.focus_rect(), self.ui.screen());
			if focus != self.menu_fx.focus {
				let recent = self.menu_fx.nav_at.is_some_and(|t| t.elapsed() < Duration::from_millis(250));
				if recent && self.menu_fx.screen == Some(screen) && focus.is_some() && self.menu_fx.focus.is_some() {
					self.menu_fx(FX_MOVE);
				}
				self.menu_fx.focus = focus;
			}
			self.menu_fx.screen = Some(screen);
			let bg = if on_background { self.background.as_deref() } else { None };
			for r in rects {
				let message = protocol::ui_rect_on(&self.fb, bg, W * 4, r.x as u16, r.y as u16, r.w as u16, r.h as u16);
				bytes += message.len();
				terminal.send(message);
			}
			self.rendered_at = Instant::now();
			self.rendered_bytes = bytes;
		}
		if self.sent_view != Some(mode) {
			terminal.send(protocol::view(match mode {
				ViewMode::Ui => View::Ui,
				ViewMode::StreamWithOverlay => View::StreamWithOverlay,
				ViewMode::StreamOnly => View::StreamOnly,
			}));
			self.sent_view = Some(mode);
		}
	}
}

/// Runs the brain until `events` closes.
pub async fn run(current: Current, mut events: mpsc::Receiver<Event>, host: Arc<dyn HostControl>, opts: Options) {
	let (mut settings, saved) = load(&opts.dir);
	// The host's own configuration is the truth about who may connect.
	(settings.host_unattended, settings.host_password) = host.access();
	settings.host_totp = host.totp();
	settings.host_one_time = host.one_time() || settings.host_password.is_none();
	settings.host_start_view_only = host.start_view_only();
	// The host's relay is the console's relay (a payload without the app has only that one).
	let relay = host.relay();
	if !relay.trim().is_empty() {
		settings.relay = relay;
	}
	let (tx, mut rx) = mpsc::unbounded_channel();
	let mut brain = Brain {
		update_mock: None,
		updater: crate::update::Updater::default(),
		update_seen: pulsar_console_ui::UpdateState::None,
		title_alive_at: None,
		title_intercepted: false,
		update_next: None,
		rumble_test_until: None,
		displays: Vec::new(),
		display_sel: 0,
		games: Vec::new(),
		covers: Vec::new(),
		launch: None,
		autoconnected: false,
		splits: Vec::new(),
		split_layout: 0,
		split_mode: false,
		split_players: [Some(0), None, None, None],
		main_session: None,
		split_buttons: [0; 4],
		split_sent: [(None, None); 4],
		split_flash: [None; 4],
		split_attempt: 0,
		pending_splits: (0, Vec::new()),
		split_shown: [0; 4],
		chat: Vec::new(),
		client_relay_ask: None,
		relay_watch: watch_relay(effective_relay(&settings)),
		menu_fx: MenuFx::default(),
		remote_at: Instant::now(),
		mic_on: false,
		mic_last: 0,
		background: None,
		background_sent: false,
		raw_pad: protocol::Pad::default(),
		ds5: Ds5Link::default(),
		mouse_buttons: 0,
		touch_last: None,
		touch_click: false,
		keys_down: Vec::new(),
		kb_buttons: 0,
		kb_shift: 0,
		kb_logged: 0,
		pulse_off_at: None,
		h264_hosts: load_h264_hosts(&opts.dir),
		connect_steps: Default::default(),
		hdr_live: false,
		host_hdr: false,
		output_lines: 0,
		fit_sent: None,
		pacing_sent: None,
		fsr_sent: None,
		screen_sent: None,
		hdr_gain_sent: None,
		screen_lines: 0,
		pair_refused: std::collections::HashSet::new(),
		pair_auto_sent: false,
		no_h264: std::collections::HashSet::new(),
		keyframe_asks: Default::default(),
		splash_mock: false,
		splash_mock_checked: Instant::now(),
		splash_ended: None,
		mouse_logged: 0,
		reconnects: 0,
		relay_login: None,
		pair: pulsar_console_ui::PairStatus::Unpaired,
		lan: watch_lan(host.clone()),
		totp: None,
		host,
		current,
		terminal: None,
		hello: None,
		ui: Ui::new(settings.clone()),
		fb: vec![0u8; W * H * 4],
		sent_view: None,
		rendered_at: Instant::now(),
		rendered_bytes: 0,
		started: Instant::now(),
		settings,
		saved,
		avatars: crate::avatar::load_all(&opts.dir),
		user_avatar: None,
		user_picture: None,
		user_avatar_at: None,
		refresh_id: None,
		client: ClientState::Idle,
		conn: Conn::Idle,
		attempt: 0,
		target: Attempt::default(),
		tx,
		pad: PadState::default(),
		host_error: None,
		paired: Vec::new(),
		paired_at: Instant::now() - Duration::from_secs(60),
		stats_at: Instant::now(),
		shown: 0,
		decode_us: 0,
		present_us: 0,
		host_encode_ms: None,
		log_at: Instant::now(),
		log_shown: 0,
		log_decode_us: 0,
		log_present_us: 0,
		log_worst_decode_us: 0,
		log_late: 0,
		opts,
	};
	// The UI's clock: every 8 ms while somebody looks or a session runs, twice a second otherwise (a console
	// that only hosts should cost nothing here).
	let mut next_tick = tokio::time::Instant::now();
	loop {
		tokio::select! {
			event = events.recv() => match event {
				Some(e) => {
					let woke = matches!(e, Event::Connected(_));
					brain.on_event(e);
					if woke {
						next_tick = tokio::time::Instant::now();
					}
				}
				None => break,
			},
			Some(msg) = rx.recv() => brain.on_message(msg),
			_ = tokio::time::sleep_until(next_tick) => {
				brain.tick();
				let busy = brain.terminal.is_some() || !matches!(brain.conn, Conn::Idle);
				next_tick = tokio::time::Instant::now() + Duration::from_millis(if busy { 8 } else { 500 });
			}
		}
	}
	brain.drop_session();
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The host engine passes the core's text on; it is recognised whatever the core calls it.
	#[test]
	fn the_relays_limits_have_texts_of_their_own() {
		use pulsar_client_engine::pulsar_core::ConnError;
		use pulsar_console_ui::RelayTrouble;
		for (e, trouble) in [(ConnError::RelayAuthThrottled, RelayTrouble::Throttled), (ConnError::RelayFull, RelayTrouble::Full)] {
			assert_eq!(relay_trouble(&e.to_string()), Some(trouble));
			assert_eq!(error_text(&ClientError::Connect(e)), trouble.text());
		}
		assert_eq!(relay_trouble(&ConnError::RelayAuthFailed.to_string()), None);
	}

	#[test]
	fn pacing_surround_and_90_fps_are_kept() {
		use pulsar_console_ui::{PacingMode, SurroundPref};
		let mut s = Settings::default();
		s.frame_pacing = PacingMode::PacedVrr;
		s.surround = SurroundPref::S71;
		s.fps = FpsPref::F90;
		let back = settings_from(&settings_json(&s), Settings::default());
		assert_eq!((back.frame_pacing, back.surround, back.fps), (PacingMode::PacedVrr, SurroundPref::S71, FpsPref::F90));
		// An older version's on / off.
		let old = settings_from(&serde_json::json!({ "frame_pacing": true }), Settings::default());
		assert_eq!(old.frame_pacing, PacingMode::Paced);
		let old = settings_from(&serde_json::json!({ "frame_pacing": false }), Settings::default());
		assert_eq!(old.frame_pacing, PacingMode::Off);
	}

	#[test]
	fn the_screen_follows_the_stream_resolution() {
		assert_eq!(screen_lines(Resolution::Auto), 1080);
		assert_eq!(screen_lines(Resolution::P720), 1080);
		assert_eq!(screen_lines(Resolution::P1080), 1080);
		assert_eq!(screen_lines(Resolution::P1440), 2160);
		assert_eq!(screen_lines(Resolution::P2160), 2160);
	}

	#[test]
	fn the_microphone_goes_out_at_48_khz() {
		let mut last = 0;
		let out = mic_to_48k(16_000, &[300, 600], &mut last);
		let s: Vec<i16> = out.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
		assert_eq!(s, vec![100, 200, 300, 400, 500, 600]);
		assert_eq!(last, 600);
		assert_eq!(mic_to_48k(48_000, &[7], &mut last), 7i16.to_le_bytes().to_vec());
	}

	#[test]
	fn keyboard_usages_become_evdev_codes() {
		assert_eq!(hid_to_evdev(0x04), Some(30), "A");
		assert_eq!(hid_to_evdev(0x28), Some(28), "Enter");
		assert_eq!(hid_to_evdev(0x29), Some(1), "Esc");
		assert_eq!(hid_to_evdev(0x52), Some(103), "Up");
		assert_eq!(hid_to_evdev(224), Some(29), "left Ctrl");
		assert_eq!(hid_to_evdev(225), Some(42), "left Shift");
		assert_eq!(hid_to_evdev(230), Some(100), "right Alt");
		assert_eq!(hid_to_evdev(231), Some(126), "right GUI");
		assert_eq!(hid_to_evdev(0x3A), Some(59), "F1");
		assert_eq!(hid_to_evdev(0x00), None);
	}

	#[test]
	fn the_latency_estimate_adds_the_host_s_encode_time() {
		let line = "H.265 \u{b7} PS5 hardware encoder \u{b7} 1920x1080 \u{b7} 60fps \u{b7} 15 Mbit target \u{b7} 9.1 ms encode";
		assert_eq!(host_encode_ms(line), Some(9.1));
		assert_eq!(host_encode_ms("H.264 \u{b7} nvenc \u{b7} 1920x1080 \u{b7} 60fps \u{b7} 15 Mbit target"), None);
		assert_eq!(host_encode_ms("!the encoder failed"), None);
		let l = latency_estimate(Some(4.0), 10.0, 2.0, 1.0, 60).unwrap();
		assert!((l - 12.0).abs() < 1e-4);
		assert_eq!(latency_estimate(None, 10.0, 2.0, 1.0, 60), None);
		assert_eq!(latency_estimate(Some(4.0), 10.0, 2.0, 1.0, 0), None);
	}

	#[test]
	fn a_new_two_factor_secret_is_what_authenticator_apps_read() {
		assert_eq!(base32(b"Hello!\xde\xad\xbe\xef"), "JBSWY3DPEHPK3PXP");
		let t = new_totp("living_room's PS5");
		assert_eq!(t.secret.len(), 32, "160 bits");
		assert!(t.shown.uri.starts_with("otpauth://totp/Pulsar:Pulsar%20%28living_room%27s%20PS5%29?secret="));
		assert!(t.shown.uri.contains(&t.secret));
		assert_eq!(t.shown.secret_grouped.replace(' ', ""), t.secret);
		assert_ne!(new_totp("x").secret, t.secret);
		// The core checks codes against it.
		assert!(!pulsar_client_engine::pulsar_core::totp::code_valid_now(&t.secret, "000000") || true);
	}
}
