//! The UI language: the setting row, the console's language, and the screens in Turkish.

mod support;

use pulsar_console_ui::*;
use support::*;

fn turkish(mut st: AppState) -> AppState {
	st.settings.language = Language::Turkish;
	st
}

/// Home, then Settings (Home: down, right, Cross), then the General tab (R1 three times).
fn open_about(rig: &mut Rig) {
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	for _ in 0..3 {
		rig.press(buttons::R1);
	}
}

#[test]
fn the_language_row_is_first_in_general() {
	let mut rig = Rig::new(busy_state());
	open_about(&mut rig);
	// Auto -> English -> Turkish -> Russian -> Kazakh with the D-pad, applied at once; it stops at the end.
	for _ in 0..5 {
		rig.press(buttons::RIGHT);
	}
	assert_eq!(
		rig.take(),
		vec![
			Action::SetSetting(SettingChange::Language(Language::English)),
			Action::SetSetting(SettingChange::Language(Language::Turkish)),
			Action::SetSetting(SettingChange::Language(Language::Russian)),
			Action::SetSetting(SettingChange::Language(Language::Kazakh)),
		]
	);
	assert_eq!(rig.state.settings.language, Language::Kazakh);
	// The picker: Cross, up to Auto, Cross.
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Picker);
	for _ in 0..4 {
		rig.press(buttons::UP);
	}
	rig.press(buttons::CROSS);
	assert_eq!(
		rig.take(),
		vec![Action::SetSetting(SettingChange::Language(Language::Auto))]
	);
	assert_eq!(rig.ui.screen(), Screen::Settings);
}

#[test]
fn turkish_draws_other_text_and_auto_follows_the_console() {
	let shot = |st: AppState| {
		let mut rig = Rig::new(st);
		rig.wait(320);
		rig.fb.clone()
	};
	let english = shot(busy_state());
	let chosen = shot(turkish(busy_state()));
	assert!(english != chosen, "the Turkish home screen looks like the English one");
	let mut by_console = busy_state();
	by_console.system_language = Language::Turkish;
	assert!(shot(by_console) == chosen, "Auto follows the console's language");
	let mut pinned = busy_state();
	pinned.settings.language = Language::English;
	pinned.system_language = Language::Turkish;
	assert!(shot(pinned) == english, "a chosen language wins over the console's");
}

/// The main screens in Turkish, every frame checked against a full redraw.
#[test]
fn turkish_walkthrough() {
	let mut rig = Rig::checked(turkish(busy_state()));
	assert_eq!(rig.ui.screen(), Screen::Home);

	// The split screen: the layout, the set-up with two controllers, a screen's devices, then back home.
	rig.press(buttons::UP);
	rig.press(buttons::LEFT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CROSS);
	rig.set(|st| {
		st.split = SplitInfo {
			layout: 1,
			panes: vec![SplitPaneInfo::default(), SplitPaneInfo { id: String::from("381927460"), state: String::from("Connecting"), live: false, password: None, stats: None }],
			players: vec![(0, 0), (1, 1)],
			flash: Vec::new(),
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Split);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Home, "the Connect row picks screen 1's device");
	rig.press(buttons::CIRCLE);
	rig.press(buttons::CIRCLE);
	rig.set(|st| st.split = SplitInfo::default());
	assert_eq!(rig.ui.screen(), Screen::Home);
	// Host menu, rename keyboard, forget dialog, exit dialog.
	rig.press(buttons::RIGHT);
	rig.press(buttons::OPTIONS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.press(buttons::CIRCLE);
	rig.press(buttons::OPTIONS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CIRCLE);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Dialog, "exit");
	rig.press(buttons::CIRCLE);

	// Incoming request, then a pairing request.
	rig.set(|st| {
		if let HostState::Running { incoming, .. } = &mut st.host {
			*incoming = Some(IncomingRequest { id: 1, peer: String::from("Gaming PC"), pair: false });
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Incoming);
	rig.set(|st| {
		if let HostState::Running { incoming: Some(incoming), .. } = &mut st.host {
			incoming.pair = true;
		}
	});
	rig.press(buttons::CIRCLE);
	rig.set(|st| {
		if let HostState::Running {
			incoming,
			session,
			..
		} = &mut st.host
		{
			*incoming = None;
			*session = Some(HostSession {
				id: 1,
				peer: String::from("Gaming PC"),
				codec: String::from("HEVC"),
				width: 1920,
				height: 1080,
				fps: 60,
				kbps: 20_000,
				rtt_ms: 5,
				view_only: true,
				blocked: false,
				watchers: 0,
				watching: Vec::new(),
			});
		}
	});
	rig.press(buttons::LEFT);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog, "stop hosting?");
	rig.press(buttons::CIRCLE);

	// Enter ID, connecting, approval, password, code, failed, ended.
	rig.press(buttons::UP);
	for _ in 0..6 {
		rig.press(buttons::LEFT);
	}
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::EnterId);
	rig.type_digits("1234");
	rig.press(buttons::TRIANGLE);
	rig.type_digits("56789");
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Connecting);
	let id = String::from("123456789");
	rig.set(|st| st.client = ClientState::WaitingApproval { id: id.clone() });
	rig.set(|st| {
		st.client = ClientState::NeedPassword {
			id: id.clone(),
			wrong: true,
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Password);
	rig.press(buttons::TRIANGLE);
	rig.set(|st| {
		st.client = ClientState::NeedPin {
			id: id.clone(),
			wrong: true,
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Pin);
	rig.set(|st| {
		st.client = ClientState::Failed {
			reason: String::new(),
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Failed);
	rig.set(|st| {
		st.client = ClientState::Ended {
			reason: String::new(),
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Ended);
	rig.press(buttons::CIRCLE);
	rig.set(|st| st.client = ClientState::Idle);

	// Streaming: stats strip, hold indicator, menu.
	rig.set(|st| {
		st.settings.show_stats = true;
		let mut s = stats();
		s.relayed = true;
		s.pair = PairStatus::Paired;
		st.client = ClientState::Streaming(s);
	});
	assert_eq!(rig.ui.screen(), Screen::Stream);
	rig.hold(buttons::OPTIONS, OPTIONS_HOLD_MS + 100);
	rig.wait(320);
	assert_eq!(rig.ui.screen(), Screen::StreamMenu);
	rig.press(buttons::CIRCLE);
	rig.set(|st| st.client = ClientState::Idle);

	// Settings, every tab and row, with paired devices and a two-factor setup.
	rig.set(|st| {
		st.paired = vec![PairedDevice {
			key: String::from("ab"),
			name: String::from("Laptop"),
			id: String::from("214365870"),
			last_seen_unix: NOW_UNIX - 7200,
			blocked: false,
			left: false,
		}];
	});
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	for tab in 0..4 {
		for _ in 0..6 {
			rig.tap(buttons::DOWN);
		}
		if tab < 3 {
			rig.press(buttons::R1);
		}
	}
	rig.press(buttons::L1);
	rig.press(buttons::L1);
	for _ in 0..5 {
		rig.tap(buttons::DOWN);
	}
	// Hosting: paired devices lists them.
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog, "forget one?");
	rig.press(buttons::CIRCLE);
	// Blocked, still paired and not.
	for left in [false, true] {
		rig.set(|st| (st.paired[0].blocked, st.paired[0].left) = (true, left));
		rig.press(buttons::CROSS);
		assert_eq!(rig.ui.screen(), Screen::Dialog);
		rig.press(buttons::CROSS);
		assert_eq!(rig.ui.screen(), Screen::Dialog, "its menu");
		rig.press(buttons::CIRCLE);
	}
	rig.set(|st| {
		st.totp_setup = Some(TotpSetup {
			uri: String::from("otpauth://totp/Pulsar:PS5?secret=JBSWY3DPEHPK3PXP&issuer=Pulsar"),
			secret_grouped: String::from("JBSW Y3DP EHPK 3PXP"),
			error: Some(String::from("Bu kod tutmadı.")),
		})
	});
	assert_eq!(rig.ui.screen(), Screen::TwoFactor);
	// Right to Enter code.
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.press(buttons::CIRCLE);
	rig.set(|st| st.totp_setup = None);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	assert!(rig.checked > 100);
}
