//! A small harness shared by the tests and the examples: a `Ui`, its framebuffer, a clock
//! and a stand-in for the rest of the app.

#![allow(dead_code)]

use pulsar_console_ui::*;

pub const FRAME_MS: u64 = 16;

pub struct Rig {
	pub ui: Ui,
	pub fb: Vec<u8>,
	pub now: u64,
	pub state: AppState,
	/// Every action the UI emitted, in order.
	pub actions: Vec<Action>,
	/// Rectangles returned by the latest render.
	pub last_rects: Vec<Rect>,
	/// What a caller that uploads only the returned rectangles has on screen.
	pub uploaded: Vec<u8>,
	/// A second UI fed the same input and state that redraws everything on every frame;
	/// `uploaded` must always equal its picture.
	shadow: Option<(Ui, Vec<u8>)>,
	/// Frames compared so far.
	pub checked: usize,
}

impl Rig {
	pub fn new(state: AppState) -> Rig {
		let mut ui = Ui::new(state.settings.clone());
		ui.set_state(&state);
		let mut rig = Rig {
			ui,
			fb: vec![0u8; (WIDTH * HEIGHT * 4) as usize],
			now: 1000,
			state,
			actions: Vec::new(),
			last_rects: Vec::new(),
			uploaded: Vec::new(),
			shadow: None,
			checked: 0,
		};
		rig.frame(&pad(0));
		rig
	}

	/// Like `new`, and every frame is checked against a full redraw.
	pub fn checked(state: AppState) -> Rig {
		let mut ui = Ui::new(state.settings.clone());
		ui.set_state(&state);
		let n = (WIDTH * HEIGHT * 4) as usize;
		let mut rig = Rig {
			ui: Ui::new(state.settings.clone()),
			fb: vec![0u8; n],
			now: 1000,
			state,
			actions: Vec::new(),
			last_rects: Vec::new(),
			uploaded: vec![0u8; n],
			shadow: Some((ui, vec![0u8; n])),
			checked: 0,
		};
		rig.ui.set_state(&rig.state);
		rig.frame(&pad(0));
		rig
	}

	/// One frame: input, actions, render.
	pub fn frame(&mut self, p: &PadState) {
		self.now += FRAME_MS;
		self.ui.input(p, self.now);
		let mut acts = self.ui.take_actions();
		// The stand-in app applies settings at once, as the real one does.
		for a in &acts {
			if let Action::SetSetting(ch) = a {
				apply_setting(&mut self.state.settings, ch);
			}
		}
		if !acts.is_empty() {
			self.ui.set_state(&self.state);
		}
		let had_actions = !acts.is_empty();
		self.actions.append(&mut acts);
		let mode = self.ui.mode();
		self.last_rects = self.ui.render(&mut self.fb, self.now);

		let Some((shadow, sfb)) = self.shadow.as_mut() else {
			return;
		};
		// The caller uploads the returned rectangles and nothing else.
		let stride = WIDTH as usize * 4;
		for r in &self.last_rects {
			assert!(
				r.x + r.w <= WIDTH && r.y + r.h <= HEIGHT && r.w > 0 && r.h > 0,
				"bad rect {r:?}"
			);
			for y in r.y as usize..(r.y + r.h) as usize {
				let (a, b) = (
					y * stride + r.x as usize * 4,
					y * stride + (r.x + r.w) as usize * 4,
				);
				self.uploaded[a..b].copy_from_slice(&self.fb[a..b]);
			}
		}
		shadow.input(p, self.now);
		let _ = shadow.take_actions();
		if had_actions {
			shadow.set_state(&self.state);
		}
		assert_eq!(shadow.mode(), mode);
		shadow.invalidate();
		let full = shadow.render(sfb, self.now);
		if mode == ViewMode::StreamOnly {
			assert!(
				self.last_rects.is_empty() && full.is_empty(),
				"nothing is drawn in StreamOnly"
			);
			return;
		}
		assert_eq!(
			full,
			vec![Rect {
				x: 0,
				y: 0,
				w: WIDTH,
				h: HEIGHT
			}]
		);
		if self.uploaded != *sfb {
			let at =
				self.uploaded
					.iter()
					.zip(sfb.iter())
					.position(|(a, b)| a != b)
					.unwrap_or(0) / 4;
			panic!(
				"frame at {} ms: uploaded rectangles differ from a full redraw at pixel ({}, {}); rects {:?}",
				self.now,
				at % WIDTH as usize,
				at / WIDTH as usize,
				self.last_rects
			);
		}
		if mode == ViewMode::Ui && self.checked.is_multiple_of(16) {
			assert!(
				sfb.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
				"the opaque UI has alpha 255 everywhere"
			);
		}
		self.checked += 1;
	}

	/// Idle frames for `ms` milliseconds.
	pub fn wait(&mut self, ms: u64) {
		let mut left = ms;
		while left > 0 {
			self.frame(&pad(0));
			left = left.saturating_sub(FRAME_MS);
		}
	}

	/// Press and release buttons, then let the animations finish.
	pub fn press(&mut self, buttons: u32) {
		self.frame(&pad(buttons));
		self.frame(&pad(0));
		self.wait(320);
	}

	/// Press and release without waiting for animations.
	pub fn tap(&mut self, buttons: u32) {
		self.frame(&pad(buttons));
		self.frame(&pad(0));
	}

	pub fn hold(&mut self, buttons: u32, ms: u64) {
		let mut left = ms;
		while left > 0 {
			self.frame(&pad(buttons));
			left = left.saturating_sub(FRAME_MS);
		}
		self.frame(&pad(0));
	}

	/// Changes the app state and shows it to the UI.
	pub fn set(&mut self, f: impl FnOnce(&mut AppState)) {
		f(&mut self.state);
		self.ui.set_state(&self.state);
		if let Some((shadow, _)) = self.shadow.as_mut() {
			shadow.set_state(&self.state);
		}
		self.wait(320);
	}

	/// Like `set`, without waiting for the animations.
	pub fn set_now(&mut self, f: impl FnOnce(&mut AppState)) {
		f(&mut self.state);
		self.ui.set_state(&self.state);
		if let Some((shadow, _)) = self.shadow.as_mut() {
			shadow.set_state(&self.state);
		}
	}

	pub fn take(&mut self) -> Vec<Action> {
		std::mem::take(&mut self.actions)
	}

	/// Types digits on the keypad of the Enter ID screen, starting from any key.
	pub fn type_digits(&mut self, digits: &str) {
		for d in digits.chars() {
			self.goto_key(d);
			self.tap(buttons::CROSS);
		}
	}

	/// Moves the keypad focus to a digit from wherever it is: to the top right corner
	/// first (the left edge would leave the keypad for the save switch), then to the key.
	fn goto_key(&mut self, d: char) {
		for _ in 0..3 {
			self.tap(buttons::RIGHT);
		}
		for _ in 0..3 {
			self.tap(buttons::UP);
		}
		let (row, col) = match d {
			'0' => (3, 1),
			_ => {
				let n = d as usize - '1' as usize;
				(n / 3, n % 3)
			}
		};
		for _ in 0..row {
			self.tap(buttons::DOWN);
		}
		for _ in 0..2 - col {
			self.tap(buttons::LEFT);
		}
	}
}

pub fn pad(buttons: u32) -> PadState {
	PadState {
		buttons,
		connected: true,
		..PadState::default()
	}
}

pub fn apply_setting(s: &mut Settings, ch: &SettingChange) {
	match ch {
		SettingChange::Codec(v) => s.codec = *v,
		SettingChange::Resolution(v) => s.resolution = *v,
		SettingChange::Fps(v) => s.fps = *v,
		SettingChange::BitrateMbps(v) => s.bitrate_mbps = *v,
		SettingChange::Audio(v) => s.audio = *v,
		SettingChange::ShowStats(v) => s.show_stats = *v,
		SettingChange::Hdr(v) => s.hdr = *v,
		SettingChange::MenuSounds(v) => s.menu_sounds = *v,
		SettingChange::MenuVibration(v) => s.menu_vibration = *v,
		SettingChange::MenuVibrationStrength(v) => s.menu_vibration_strength = *v,
		SettingChange::UpdateCheck(v) => s.update_check = *v,
		SettingChange::UpdateAuto(v) => s.update_auto = *v,
		SettingChange::NetMode(v) => s.net_mode = *v,
		SettingChange::Quality(v) => s.quality = *v,
		SettingChange::Fit(v) => s.fit = *v,
		SettingChange::FramePacing(v) => s.frame_pacing = *v,
		SettingChange::Surround(v) => s.surround = *v,
		SettingChange::Upscale(v) => s.upscale = *v,
		SettingChange::Sharpness(v) => s.sharpness = *v,
		SettingChange::HdrBrightness(v) => s.hdr_brightness = *v,
		SettingChange::PadEmulation(v) => s.pad_emulation = *v,
		SettingChange::Vibration(v) => s.vibration = *v,
		SettingChange::Ds5Triggers(v) => s.ds5_triggers = *v,
		SettingChange::Ds5Haptics(v) => s.ds5_haptics = *v,
		SettingChange::Ds5Degrade(v) => s.ds5_degrade = *v,
		SettingChange::MouseSpeed(v) => s.mouse_speed = *v,
		SettingChange::TouchpadMouse(v) => s.touchpad_mouse = *v,
		SettingChange::ScreenAdapt(v) => s.screen_adapt = *v,
		SettingChange::StatsDetail(v) => s.stats_detail = *v,
		SettingChange::HostMaxMbps(v) => s.host_max_mbps = *v,
		SettingChange::HostAudio(v) => s.host_audio = *v,
		SettingChange::Autoconnect(v) => s.autoconnect = v.clone(),
		SettingChange::Adaptive(v) => s.adaptive = *v,
		SettingChange::Ladder(v) => s.ladder = *v,
		SettingChange::Probe(v) => s.probe = *v,
		SettingChange::AudioQuality(v) => s.audio_quality = *v,
		SettingChange::PortMapping(v) => s.port_mapping = *v,
		SettingChange::LocalPort(v) => s.local_port = *v,
		SettingChange::LocalRelay(v) => s.local_relay = *v,
		SettingChange::HostAutostart(v) => s.host_autostart = *v,
		SettingChange::HostUnattended(v) => s.host_unattended = *v,
		SettingChange::HostOneTime(v) => s.host_one_time = *v,
		SettingChange::HostStartViewOnly(v) => s.host_start_view_only = *v,
		SettingChange::WatchOnly(v) => s.watch_only = *v,
		SettingChange::HostPassword(v) => s.host_password = v.clone(),
		SettingChange::Relay(v) => s.relay = v.clone(),
		SettingChange::HostTotpOff => s.host_totp = false,
		SettingChange::Language(v) => s.language = *v,
	}
}

pub const NOW_UNIX: u64 = 1_795_000_000;

/// An app with nothing in it yet.
pub fn empty_state() -> AppState {
	AppState {
		app_version: String::from("0.1.0"),
		console_name: String::from("Living Room PS5"),
		now_unix: NOW_UNIX,
		..AppState::default()
	}
}

/// An app with saved hosts, hosts on the network and hosting ready.
pub fn busy_state() -> AppState {
	let saved = |id: &str, name: &str, ago: u64, online: Option<bool>| SavedHost {
		id: id.to_string(),
		name: name.to_string(),
		last_used_unix: NOW_UNIX - ago,
		online,
		..SavedHost::default()
	};
	AppState {
		host: HostState::Running {
			id: Some(String::from("482915736")),
			name: String::from("Living Room PS5"),
			relay_ok: true,
			session: None,
			otp: Some(String::from("kfw3-9hpa")),
			incoming: None,
			incoming_pair: false,
			address: Some(String::from("192.168.1.20:52310")),
		},
		saved: vec![
			saved("214365870", "Alex\u{2019}s Laptop", 2 * 3600, Some(true)),
			saved("381927460", "Gaming PC", 3 * 86_400, Some(true)),
			saved(
				"735190248",
				"Oturma Odas\u{0131} Orange Pi 5B",
				16 * 86_400,
				Some(false),
			),
			saved(
				"604813275",
				"Studio Workstation With A Very Long Name",
				200 * 86_400,
				None,
			),
		],
		discovered: vec![
			LanHost {
				id: String::from("381927460"),
				name: String::from("Gaming PC"),
				address: String::from("192.168.1.30:52311"),
			},
			LanHost {
				id: String::from("301775420"),
				name: String::from("Steam Deck"),
				address: String::from("192.168.1.41:49320"),
			},
		],
		..empty_state()
	}
}

pub fn stats() -> StreamStats {
	StreamStats {
		codec: String::from("HEVC"),
		width: 1920,
		height: 1080,
		fps: 59.9,
		kbps: 24_500,
		rtt_ms: 4,
		loss_pct: 0.2,
		decode_ms: 2.1,
		latency_ms: Some(18.0),
		relayed: false,
		hdr: true,
		pair: PairStatus::Paired,
		mic: false,
		watch: false,
		displays: vec![String::from("DELL U2723 \u{00b7} 2560\u{00d7}1440"), String::from("LG TV \u{00b7} 3840\u{00d7}2160")],
		display: 0,
		split: 0,
		split_peer: String::new(),
		split_state: String::new(),
		hdr_offered: true,
		games: vec![(String::from("desktop"), String::from("Desktop")), (String::from("steam"), String::from("Steam Big Picture")), (String::from("cp77"), String::from("Cyberpunk 2077"))],
		// A cover for the first game (a gradient), none for the others (their initials show).
		covers: vec![Some(cover()), None],
		jitter_ms: 0.8,
		encode_ms: Some(3.2),
		repaired: 12,
	}
}

/// A 16:9 test cover: a diagonal gradient.
pub fn cover() -> Picture {
	let (w, h) = (64u32, 36u32);
	let mut rgba = Vec::with_capacity((w * h * 4) as usize);
	for y in 0..h {
		for x in 0..w {
			rgba.extend_from_slice(&[(40 + x * 3) as u8, (60 + y * 4) as u8, 200, 255]);
		}
	}
	Picture::new(w, h, rgba)
}
