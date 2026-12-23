//! Scripted sessions: controller sequences in, actions and focus out.

mod support;

use pulsar_console_ui::*;
use support::*;

fn connect_to(id: &str, save: bool) -> Action {
	Action::Connect {
		id: id.to_string(),
		password: None,
		save,
	}
}

#[test]
fn typing_an_id_connects() {
	let mut rig = Rig::new(empty_state());
	assert_eq!(rig.ui.screen(), Screen::Home);
	assert_eq!(rig.ui.mode(), ViewMode::Ui);
	// The first card is "Enter ID" and has the focus.
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::EnterId);

	// Triangle with too few digits explains instead of connecting.
	rig.type_digits("1234");
	rig.press(buttons::TRIANGLE);
	assert!(rig.take().is_empty());
	assert_eq!(rig.ui.screen(), Screen::EnterId);

	// Square deletes; the rest of the ID follows.
	rig.press(buttons::SQUARE);
	rig.type_digits("456789");
	assert!(rig.take().is_empty(), "typing alone does nothing");
	// With all nine digits in, the focus sits on the Connect key (bottom right).
	rig.wait(320);
	let f = rig.ui.focus_rect().expect("a focused key");
	assert!(
		f.x > 1500 && f.y > 650,
		"focus on the Connect key, got {f:?}"
	);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![connect_to("123456789", true)]);
	assert_eq!(
		rig.ui.screen(),
		Screen::Connecting,
		"connecting shows before the app reacts"
	);

	// The app follows; then the stream starts and the UI gets out of the way.
	rig.set(|s| {
		s.client = ClientState::Connecting {
			id: String::from("123456789"),
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Connecting);
	rig.set(|s| s.client = ClientState::Streaming(stats()));
	assert_eq!(rig.ui.screen(), Screen::Stream);
	// The first seconds: how to open the menu and how to leave, over the stream; then the stream alone.
	assert_eq!(rig.ui.mode(), ViewMode::StreamWithOverlay);
	rig.wait(7200);
	assert_eq!(rig.ui.mode(), ViewMode::StreamOnly);
	rig.wait(100);
	assert!(rig.last_rects.is_empty());
}

#[test]
fn save_switch_and_triangle() {
	let mut rig = Rig::new(empty_state());
	rig.press(buttons::CROSS);
	rig.type_digits("987654321");
	// Left from the first column reaches "Save this host"; Cross turns it off.
	for _ in 0..3 {
		rig.press(buttons::LEFT);
	}
	let f = rig.ui.focus_rect().expect("focus on the switch row");
	assert!(f.x < 200 && f.w > 600, "{f:?}");
	rig.press(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.take(), vec![connect_to("987654321", false)]);

	// Circle on the connecting screen cancels and returns to the keypad.
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.take(), vec![Action::CancelConnect]);
	assert_eq!(rig.ui.screen(), Screen::EnterId);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Home);
}

#[test]
fn password_flow() {
	let mut rig = Rig::new(busy_state());
	// Second card: the most recently used host.
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![connect_to("214365870", true)]);
	rig.set(|s| {
		s.client = ClientState::Connecting {
			id: String::from("214365870"),
		}
	});
	rig.set(|s| {
		s.client = ClientState::NeedPassword {
			id: String::from("214365870"),
			wrong: false,
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Password);

	// Triangle on an empty field does not submit.
	rig.press(buttons::TRIANGLE);
	assert!(rig.take().is_empty());

	// The keyboard starts on "t" (row 1, column 4). Type "tT5!".
	rig.tap(buttons::CROSS); // t
	rig.tap(buttons::L2); // shift
	rig.tap(buttons::CROSS); // T, shift is one-shot
	rig.tap(buttons::UP);
	rig.tap(buttons::CROSS); // 5
	rig.tap(buttons::R2); // symbols
	rig.tap(buttons::DOWN);
	for _ in 0..4 {
		rig.tap(buttons::LEFT);
	}
	rig.tap(buttons::CROSS); // !
	rig.tap(buttons::R2); // letters again
	rig.tap(buttons::CROSS); // q
	rig.tap(buttons::SQUARE); // delete it
	rig.press(buttons::TRIANGLE);
	assert_eq!(
		rig.take(),
		vec![Action::SubmitPassword(String::from("tT5!"))]
	);
	assert_eq!(
		rig.ui.screen(),
		Screen::Connecting,
		"a spinner while the password is checked"
	);

	// Wrong: the keyboard is back, empty, and a new password can be sent.
	rig.set(|s| {
		s.client = ClientState::Connecting {
			id: String::from("214365870"),
		}
	});
	rig.set(|s| {
		s.client = ClientState::NeedPassword {
			id: String::from("214365870"),
			wrong: true,
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Password);
	rig.tap(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.take(), vec![Action::SubmitPassword(String::from("t"))]);

	// Circle on the keyboard gives up.
	rig.set(|s| {
		s.client = ClientState::Connecting {
			id: String::from("214365870"),
		}
	});
	rig.set(|s| {
		s.client = ClientState::NeedPassword {
			id: String::from("214365870"),
			wrong: true,
		}
	});
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.take(), vec![Action::CancelConnect]);
	assert_eq!(rig.ui.screen(), Screen::Home);
	// The app winding the attempt down does not bring a screen back.
	rig.set(|s| {
		s.client = ClientState::Failed {
			reason: String::from("cancelled"),
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Home);
	rig.set(|s| s.client = ClientState::Idle);
	assert_eq!(rig.ui.screen(), Screen::Home);
}

#[test]
fn two_factor_code_flow() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.take();
	rig.set(|s| {
		s.client = ClientState::NeedPin {
			id: String::from("214365870"),
			wrong: false,
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Pin);
	rig.type_digits("12345");
	rig.press(buttons::TRIANGLE);
	assert!(rig.take().is_empty(), "five of six digits");
	rig.type_digits("6");
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::SubmitPin(String::from("123456"))]);
	assert_eq!(rig.ui.screen(), Screen::Connecting);
	rig.set(|s| {
		s.client = ClientState::NeedPin {
			id: String::from("214365870"),
			wrong: true,
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Pin);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.take(), vec![Action::CancelConnect]);
}

#[test]
fn failed_then_try_again_then_back() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.take();
	rig.set(|s| {
		s.client = ClientState::Connecting {
			id: String::from("214365870"),
		}
	});
	rig.set(|s| {
		s.client = ClientState::Failed {
			reason: String::from("The host did not answer."),
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Failed);
	// "Try again" has the focus.
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![connect_to("214365870", true)]);
	assert_eq!(rig.ui.screen(), Screen::Connecting);
	rig.set(|s| {
		s.client = ClientState::Connecting {
			id: String::from("214365870"),
		}
	});
	rig.set(|s| {
		s.client = ClientState::Failed {
			reason: String::from("The host did not answer."),
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Failed);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert!(rig.take().is_empty(), "Back only leaves the screen");
	assert_eq!(rig.ui.screen(), Screen::Home);
}

#[test]
fn hold_options_opens_the_menu_and_disconnects() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::RIGHT);
	// Cross is still down when the stream starts: the remote host must not see it.
	rig.frame(&pad(buttons::CROSS));
	rig.set_now(|s| s.client = ClientState::Streaming(stats()));
	rig.frame(&pad(buttons::CROSS));
	assert_eq!(rig.ui.screen(), Screen::Stream);
	assert!(rig.ui.pad_goes_to_stream());
	assert_eq!(rig.ui.stream_pad().expect("pad forwarded").buttons, 0);
	rig.frame(&pad(0));
	rig.frame(&pad(buttons::CROSS | buttons::L1));
	assert_eq!(
		rig.ui.stream_pad().expect("pad forwarded").buttons,
		buttons::CROSS | buttons::L1
	);
	rig.frame(&pad(0));
	rig.take();
	// Past the first seconds' hint.
	rig.wait(7200);

	// A short Options press goes to the remote host, as a press after the release.
	for _ in 0..10 {
		rig.frame(&pad(buttons::OPTIONS | buttons::SQUARE));
		assert_eq!(
			rig.ui.stream_pad().expect("pad forwarded").buttons,
			buttons::SQUARE,
			"Options is withheld"
		);
	}
	rig.frame(&pad(0));
	assert_eq!(
		rig.ui.stream_pad().expect("pad forwarded").buttons,
		buttons::OPTIONS
	);
	rig.wait(OPTIONS_TAP_MS + 32);
	assert_eq!(rig.ui.stream_pad().expect("pad forwarded").buttons, 0);
	assert_eq!(rig.ui.screen(), Screen::Stream);
	assert_eq!(rig.ui.mode(), ViewMode::StreamOnly);

	// Holding it: the indicator after a moment, the menu after a second.
	let start = rig.now;
	while rig.now < start + OPTIONS_HOLD_MS - 100 {
		rig.frame(&pad(buttons::OPTIONS));
	}
	assert_eq!(rig.ui.screen(), Screen::Stream);
	assert_eq!(
		rig.ui.mode(),
		ViewMode::StreamWithOverlay,
		"the hold indicator is an overlay"
	);
	while rig.now < start + OPTIONS_HOLD_MS + 64 {
		rig.frame(&pad(buttons::OPTIONS));
	}
	assert_eq!(rig.ui.screen(), Screen::StreamMenu);
	assert_eq!(rig.ui.mode(), ViewMode::StreamWithOverlay);
	assert!(!rig.ui.pad_goes_to_stream());
	assert!(rig.ui.stream_pad().is_none());
	rig.frame(&pad(0));
	rig.wait(320);

	// The buttons, three in a row (Disconnect, Send text, Chat / Microphone, Split, Games / Stats, Settings; no
	// pairing button, it is automatic): Stats on, the microphone on, then Disconnect.
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	assert_eq!(
		rig.take(),
		vec![
			Action::SetSetting(SettingChange::ShowStats(true)),
			Action::SetMic(true),
			Action::Disconnect
		]
	);
	// A second Cross does not disconnect twice.
	rig.press(buttons::CROSS);
	assert!(rig.take().is_empty());
	// The user asked for it: no "session ended" screen.
	rig.set(|s| {
		s.client = ClientState::Ended {
			reason: String::from("Disconnected."),
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Home);
	assert_eq!(rig.ui.mode(), ViewMode::Ui);
}

#[test]
fn stream_menu_tabs_picture_and_tools() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.take();
	rig.set(|s| s.client = ClientState::Streaming(stats()));
	rig.hold(buttons::OPTIONS, OPTIONS_HOLD_MS + 100);
	assert_eq!(rig.ui.screen(), Screen::StreamMenu);
	// Settings (the last button): right on the monitor picks the second one; the bitrate changes at once.
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.press(buttons::RIGHT);
	assert_eq!(rig.take(), vec![Action::SetDisplay(1)]);
	for _ in 0..4 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::RIGHT);
	let taken = rig.take();
	assert!(matches!(taken.as_slice(), [Action::SetSetting(SettingChange::BitrateMbps(_))]), "{taken:?}");
	// Circle: back to the buttons, then the menu closes; the monitor changed on the same session (no restart).
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::StreamMenu);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.take(), vec![]);
	// Tools: a chat message on the keyboard, over the stream.
	rig.hold(buttons::OPTIONS, OPTIONS_HOLD_MS + 100);
	// Games (right, right, down): the page shows them as tiles, three in a row; Cross starts the picked one.
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::LaunchGame(String::from("cp77"))]);
	assert_eq!(rig.ui.screen(), Screen::Stream);
	// Chat (the third button): a message on the keyboard, over the stream.
	rig.hold(buttons::OPTIONS, OPTIONS_HOLD_MS + 100);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	assert!(rig.ui.stream_pad().is_none(), "the keyboard keeps the controller");
	// The stream's numbers change every second: the keyboard stays open.
	rig.set(|s| {
		if let ClientState::Streaming(st) = &mut s.client {
			st.fps += 1.0;
			st.kbps += 100;
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.press(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	let taken = rig.take();
	assert!(matches!(taken.as_slice(), [Action::SendChat(t)] if !t.is_empty()), "{taken:?}");
	assert_eq!(rig.ui.screen(), Screen::StreamMenu);
	// A message from the host shows on the stream.
	rig.press(buttons::CIRCLE);
	rig.set(|s| s.chat = vec![ChatLine { mine: false, text: String::from("hello") }]);
	assert!(rig.ui.animating());
}

/// A split screen state as the app reports it: `layout`, the devices of the screens, the controllers' screens.
fn split_state(layout: u8, ids: &[&str], players: &[(u8, u8)], main_live: bool) -> SplitInfo {
	let n = if layout == 3 { 4 } else { 2 };
	SplitInfo {
		layout,
		panes: (0..n)
			.map(|i| SplitPaneInfo {
				id: ids.get(i).map(|s| s.to_string()).unwrap_or_default(),
				state: String::new(),
				live: i == 0 && main_live || i > 0 && ids.get(i).is_some(),
				password: None,
				stats: None,
			})
			.collect(),
		players: players.to_vec(),
		flash: Vec::new(),
	}
}

#[test]
fn split_screen_from_the_home_screen() {
	let mut rig = Rig::new(busy_state());
	// The small button left of the console's name (up to the name, left), then two by two (the third tile).
	rig.press(buttons::UP);
	rig.press(buttons::LEFT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::SplitOpen { layout: 3 }]);
	rig.set(|s| s.split = split_state(3, &[], &[(0, 0), (1, 1)], false));
	assert_eq!(rig.ui.screen(), Screen::Split);
	// Play needs the first screen's device.
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Split);
	assert!(rig.take().is_empty());
	// Screen 1 (up to the first tile): the home screen's Connect row picks its device (Circle goes back).
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Home);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Split);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Home);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![connect_to("214365870", false)]);
	rig.set(|s| {
		s.client = ClientState::Streaming(stats());
		s.split = split_state(3, &["214365870"], &[(0, 0), (1, 1)], true);
	});
	// Streaming, the set-up stays until Play; screen 2 (right): its device is another session.
	assert_eq!(rig.ui.screen(), Screen::Split);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Home);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::SplitPane { pane: 1, id: String::from("381927460") }]);
	assert_eq!(rig.ui.screen(), Screen::Split);
	// While it connects its connecting view shows (as the first screen's): Square does nothing, Circle gives it up.
	rig.set(|s| {
		s.split = split_state(3, &["214365870", "381927460"], &[(0, 0), (1, 1)], true);
		s.split.panes[1].live = false;
		s.split.panes[1].state = String::from("Connecting");
	});
	rig.press(buttons::SQUARE);
	assert_eq!(rig.take(), vec![]);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.take(), vec![Action::SplitStopPane(1)]);
	assert_eq!(rig.ui.screen(), Screen::Split);
	// Square on a screen with a device ends its session.
	rig.set(|s| s.split = split_state(3, &["214365870", "381927460"], &[(0, 0), (1, 1)], true));
	rig.press(buttons::SQUARE);
	assert_eq!(rig.take(), vec![Action::SplitStopPane(1)]);
	// R1 moves my controller; Options plays.
	rig.press(buttons::R1);
	assert_eq!(rig.take(), vec![Action::SplitMovePlayer { player: 0, forward: true }]);
	// Triangle: my controller shows itself; its chip pulses while the app says so.
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.take(), vec![Action::SplitHighlight(0)]);
	rig.set(|s| s.split.flash = vec![0]);
	assert!(rig.ui.animating());
	// Up from a top screen: the layout button; Cross offers the layouts with the one in force focused.
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::SplitOpen { layout: 3 }]);
	assert_eq!(rig.ui.screen(), Screen::Split);
	rig.press(buttons::OPTIONS);
	assert_eq!(rig.ui.screen(), Screen::Stream);
}

#[test]
fn split_screen_from_the_stream_menu() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.take();
	rig.set(|s| s.client = ClientState::Streaming(stats()));
	rig.hold(buttons::OPTIONS, OPTIONS_HOLD_MS + 100);
	// Split screen (right, down): Cross asks for the layout while it is off.
	rig.press(buttons::RIGHT);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::SplitOpen { layout: 1 }]);
	rig.set(|s| s.split = split_state(1, &["214365870"], &[(0, 0)], true));
	assert_eq!(rig.ui.screen(), Screen::Split);
	// Leave split screen (down, right): it ends, the stream shows alone.
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::StopSplit]);
	assert_eq!(rig.ui.screen(), Screen::Stream);
}

#[test]
fn a_split_screens_menu_works_on_its_own_session() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.take();
	// Two screens side by side; controller 1 plays the second one, whose settings are its own.
	rig.set(|s| {
		s.client = ClientState::Streaming(stats());
		s.split = split_state(1, &["214365870", "381927460"], &[(0, 1)], true);
		s.session_settings = Some(s.settings.clone());
	});
	rig.hold(buttons::OPTIONS, OPTIONS_HOLD_MS + 100);
	assert_eq!(rig.ui.screen(), Screen::StreamMenu);
	// Settings (left of the last row: down, down, right), its first row is the resolution (no monitor row):
	// a change is that session's only, applied when the menu closes.
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.press(buttons::RIGHT);
	let taken = rig.take();
	assert!(matches!(taken.as_slice(), [Action::SessionSetting(SettingChange::Resolution(_))]), "{taken:?}");
	rig.press(buttons::CIRCLE);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.take(), vec![Action::RestartStream]);
	// Disconnect (the first button) ends that screen only, and the set-up comes back.
	rig.hold(buttons::OPTIONS, OPTIONS_HOLD_MS + 100);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::SplitStopPane(1)]);
	assert_eq!(rig.ui.screen(), Screen::Split);
}

#[test]
fn l1_r1_options_opens_the_menu_at_once() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.take();
	rig.set(|s| s.client = ClientState::Streaming(stats()));
	rig.frame(&pad(buttons::L1 | buttons::R1));
	rig.frame(&pad(buttons::L1 | buttons::R1 | buttons::OPTIONS));
	assert_eq!(rig.ui.screen(), Screen::StreamMenu);
	assert!(rig.ui.stream_pad().is_none());
}

#[test]
fn menu_closes_without_leaking_buttons() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.take();
	rig.set(|s| s.client = ClientState::Streaming(stats()));
	rig.hold(buttons::OPTIONS, OPTIONS_HOLD_MS + 100);
	assert_eq!(rig.ui.screen(), Screen::StreamMenu);
	// Circle closes; while it is still down the remote host sees nothing.
	rig.frame(&pad(buttons::CIRCLE));
	assert_eq!(rig.ui.screen(), Screen::Stream);
	assert_eq!(rig.ui.stream_pad().expect("pad forwarded").buttons, 0);
	rig.frame(&pad(buttons::CIRCLE | buttons::CROSS));
	assert_eq!(
		rig.ui.stream_pad().expect("pad forwarded").buttons,
		buttons::CROSS
	);
	rig.frame(&pad(0));
	rig.frame(&pad(buttons::CIRCLE));
	assert_eq!(
		rig.ui.stream_pad().expect("pad forwarded").buttons,
		buttons::CIRCLE
	);
	rig.frame(&pad(0));

	// The host ending the session shows why, and offers to reconnect.
	rig.set(|s| {
		s.client = ClientState::Ended {
			reason: String::from("The host closed the session."),
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Ended);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![connect_to("214365870", true)]);
}

#[test]
fn paired_devices_are_forgotten_from_settings() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	// Hosting: the sixth row. With nothing paired, Cross does nothing.
	rig.press(buttons::R1);
	for _ in 0..5 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	assert!(rig.take().is_empty());

	let device = |key: &str, name: &str| PairedDevice {
		key: key.to_string(),
		name: name.to_string(),
		id: String::from("214 365 870"),
		last_seen_unix: NOW_UNIX - 7200,
		blocked: false,
		left: false,
	};
	rig.set(|s| s.paired = vec![device("aa", "Laptop"), device("bb", "Tablet")]);
	// The list: Laptop, Tablet, Forget all.
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	// "Keep" has the focus.
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	assert!(rig.take().is_empty());
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(
		rig.take(),
		vec![Action::ForgetPaired {
			key: Some(String::from("bb"))
		}]
	);
	// Forget all.
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::ForgetPaired { key: None }]);
	assert_eq!(rig.ui.screen(), Screen::Settings);

	// The Tablet's controls are blocked: it is listed first, with a menu of its own.
	rig.set(|s| s.paired = vec![device("aa", "Laptop"), PairedDevice { blocked: true, ..device("bb", "Tablet") }]);
	rig.press(buttons::CROSS);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	// "Keep" has the focus.
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	assert!(rig.take().is_empty());
	rig.press(buttons::CROSS);
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::GiveBackPaired { key: String::from("bb") }]);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	// Forgetting it is asked as for any other.
	rig.press(buttons::CROSS);
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	assert!(rig.take().is_empty());
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::ForgetPaired { key: Some(String::from("bb")) }]);
	// The other device: only forgetting.
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::ForgetPaired { key: Some(String::from("aa")) }]);
}

#[test]
fn the_two_factor_code_is_set_up_and_turned_off() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	// Hosting: the fifth row.
	rig.press(buttons::R1);
	for _ in 0..4 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::TotpBegin]);
	rig.set(|s| {
		s.totp_setup = Some(TotpSetup {
			uri: String::from("otpauth://totp/Pulsar:PS5?secret=JBSWY3DPEHPK3PXP&issuer=Pulsar"),
			secret_grouped: String::from("JBSW Y3DP EHPK 3PXP"),
			error: None,
		})
	});
	assert_eq!(rig.ui.screen(), Screen::TwoFactor);
	// "Enter code" has the focus: the keyboard, six digits.
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::TwoFactor, "back on the sheet");
	rig.press(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	let taken = rig.take();
	assert!(
		matches!(taken.as_slice(), [] | [Action::TotpConfirm(_)]),
		"{taken:?}"
	);
	// The app took it: the sheet goes, the row says On; Cross offers to turn it off.
	rig.set(|s| {
		s.totp_setup = None;
		s.settings.host_totp = true;
	});
	assert_eq!(rig.ui.screen(), Screen::Settings);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(
		rig.take(),
		vec![Action::SetSetting(SettingChange::HostTotpOff)]
	);

	// Cancel on the sheet.
	rig.set(|s| s.settings.host_totp = false);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::TotpBegin]);
	rig.set(|s| {
		s.totp_setup = Some(TotpSetup::default());
	});
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.take(), vec![Action::TotpCancel]);
}

#[test]
fn the_relay_sign_in_asks_the_password_then_the_code() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.press(buttons::R1);
	rig.press(buttons::R1);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	// An empty password is not taken.
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	// One letter (the key under the cursor), then the code keyboard; empty = no code.
	rig.press(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	assert!(rig.take().is_empty());
	rig.press(buttons::TRIANGLE);
	let taken = rig.take();
	assert!(
		matches!(taken.as_slice(), [Action::RelaySignIn { password, code: None }] if password.len() == 1),
		"{taken:?}"
	);
	assert_eq!(rig.ui.screen(), Screen::Settings);
}

#[test]
fn an_update_under_way_keeps_its_sheet_and_one_rising_bar() {
	let mut rig = Rig::new(busy_state());
	let v = || String::from("0.2.0");
	rig.set(|s| s.update = UpdateState::Downloading { version: v(), done: 0, total: 1000 });
	assert_eq!(rig.ui.screen(), Screen::Notice);
	let mut last = rig.ui.update_progress();
	let mut seen = vec![last];
	for done in [250u64, 500, 1000] {
		rig.set(|s| s.update = UpdateState::Downloading { version: v(), done, total: 1000 });
		seen.push(rig.ui.update_progress());
	}
	assert!((seen[3] - 0.70).abs() < 0.01, "the download ends at 70 %: {seen:?}");
	// The speed: 1 MB a second.
	rig.set(|s| s.update = UpdateState::Downloading { version: v(), done: 0, total: 10_000_000 });
	for tick in 1..=40u64 {
		rig.wait(100);
		rig.set_now(|s| s.update = UpdateState::Downloading { version: v(), done: tick * 100_000, total: 10_000_000 });
	}
	let speed = rig.ui.update_speed().expect("a speed");
	assert!((speed - 1_000_000.0).abs() < 150_000.0, "{speed}");
	// Checking, installing, starting again: Circle and Cross do nothing, the bar only rises.
	let steps: [fn(String) -> UpdateState; 3] = [
		|version| UpdateState::Verifying { version },
		|version| UpdateState::Installing { version },
		|version| UpdateState::Restarting { version },
	];
	last = seen[3];
	for step in steps {
		rig.set(|s| s.update = step(v()));
		for _ in 0..30 {
			rig.wait(100);
			let now = rig.ui.update_progress();
			assert!(now >= last - 1e-4, "the bar went back: {last} -> {now}");
			last = now;
		}
		rig.press(buttons::CIRCLE);
		rig.press(buttons::CROSS);
		assert!(rig.take().is_empty());
		assert_eq!(rig.ui.screen(), Screen::Notice);
	}
	assert!(last > 0.95 && last < 1.0, "{last}");
	// A failure can be closed.
	rig.set(|s| s.update = UpdateState::Failed { version: v(), reason: String::from("No network") });
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.take(), vec![Action::UpdateCancel]);
}

#[test]
fn the_update_pill_takes_the_focus_and_offers_the_update() {
	let mut rig = Rig::new(busy_state());
	let offer = UpdateState::Available {
		version: String::from("0.2.0"),
		notes: vec![String::from("Faster")],
		size_bytes: 1_000_000,
	};
	rig.set(|s| s.update = offer.clone());
	// The offer shows by itself; Later puts it away.
	assert_eq!(rig.ui.screen(), Screen::Notice);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Home);
	assert!(rig.take().is_empty());
	// Up from the Connect row: the pill in the header; Cross offers it again, and Cross there updates.
	// Up from the cards: the pill.
	rig.press(buttons::UP);
	let pill = rig.ui.focus_rect().expect("focus");
	assert!(pill.y < 150, "the focus is in the header: {pill:?}");
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Notice);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::UpdateStart]);
	// Down leaves the header; without an update the header starts on the console's name.
	rig.set(|s| s.update = UpdateState::None);
	rig.press(buttons::DOWN);
	assert!(rig.ui.focus_rect().expect("focus").y > 200);
	// Up: the name (no pill now); Cross renames this PS5.
	rig.press(buttons::UP);
	let name = rig.ui.focus_rect().expect("focus");
	assert!(name.y < 150, "{name:?}");
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard, "rename this PS5");
	rig.press(buttons::CIRCLE);
	// Down: the relay status below it; Cross opens its details, Circle closes them.
	rig.press(buttons::DOWN);
	assert!(rig.ui.focus_rect().expect("focus").y > name.y);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Notice);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Home);
}

#[test]
fn the_relay_is_typed_on_the_keyboard() {
	let mut rig = Rig::new(busy_state());
	rig.set(|s| s.settings.relay = String::from("relay.pulsardesk.com:21116"));
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	// R1 twice: Network. Its row opens the keyboard with the address in it.
	rig.press(buttons::R1);
	rig.press(buttons::R1);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);

	// Square deletes the port: "relay.pulsardesk.com:" is not an address, the keyboard stays.
	for _ in 0..5 {
		rig.tap(buttons::SQUARE);
	}
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	assert!(rig.take().is_empty());
	// Without the colon it is one.
	rig.tap(buttons::SQUARE);
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	assert_eq!(
		rig.take(),
		vec![Action::SetSetting(SettingChange::Relay(String::from(
			"relay.pulsardesk.com"
		)))]
	);

	// The same address again changes nothing.
	rig.press(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	assert!(rig.take().is_empty());

	// An empty address goes back to Pulsar's relay.
	rig.press(buttons::CROSS);
	for _ in 0..20 {
		rig.tap(buttons::SQUARE);
	}
	rig.press(buttons::TRIANGLE);
	assert_eq!(
		rig.take(),
		vec![Action::SetSetting(SettingChange::Relay(String::from(
			"relay.pulsardesk.com:21116"
		)))]
	);

	// Circle leaves the keyboard without a change.
	rig.press(buttons::CROSS);
	rig.tap(buttons::SQUARE);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	assert!(rig.take().is_empty());
}

#[test]
fn settings_changes() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);

	// Codec: right steps to HEVC, left back to Auto; nothing beyond the ends.
	rig.press(buttons::RIGHT);
	rig.press(buttons::LEFT);
	rig.press(buttons::LEFT);
	assert_eq!(
		rig.take(),
		vec![
			Action::SetSetting(SettingChange::Codec(CodecPref::H265)),
			Action::SetSetting(SettingChange::Codec(CodecPref::Auto))
		]
	);

	// Resolution through the picker: third entry is 1080p.
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Picker);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	assert_eq!(
		rig.take(),
		vec![Action::SetSetting(SettingChange::Resolution(
			Resolution::P1080
		))]
	);
	// Circle leaves the picker without a change.
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CIRCLE);
	assert!(rig.take().is_empty());

	// Frame rate, bitrate, audio, stats.
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	// Past picture, adjustment, ladder, link check, HDR, picture fit, frame pacing, upscaling, sharpening, HDR
	// brightness and screen adaptation to the audio switch, then past audio quality and surround to the stats.
	for _ in 0..12 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	assert_eq!(
		rig.take(),
		vec![
			Action::SetSetting(SettingChange::Fps(FpsPref::F30)),
			Action::SetSetting(SettingChange::Fps(FpsPref::F60)),
			Action::SetSetting(SettingChange::BitrateMbps(2)),
			Action::SetSetting(SettingChange::Audio(false)),
			Action::SetSetting(SettingChange::ShowStats(true)),
		]
	);

	// R1: Hosting. The password goes through the on-screen keyboard.
	rig.press(buttons::R1);
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.tap(buttons::CROSS);
	rig.tap(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	assert_eq!(
		rig.take(),
		vec![
			Action::SetSetting(SettingChange::HostAutostart(true)),
			Action::SetSetting(SettingChange::HostPassword(Some(String::from("tt")))),
		]
	);
	// Unattended access turns the password row off.
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(
		rig.ui.screen(),
		Screen::Settings,
		"the disabled row opens nothing"
	);
	assert_eq!(
		rig.take(),
		vec![Action::SetSetting(SettingChange::HostUnattended(true))]
	);

	// The tab bar is reachable with the D-pad too.
	rig.press(buttons::UP);
	rig.press(buttons::UP);
	rig.press(buttons::UP);
	let tab = rig.ui.focus_rect().expect("focus on a tab");
	assert!(tab.y < 260, "{tab:?}");
	rig.press(buttons::RIGHT);
	let next = rig.ui.focus_rect().expect("focus on a tab");
	assert!(next.x > tab.x);
	rig.press(buttons::L1);
	rig.press(buttons::L1);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Home);
	assert!(rig.take().is_empty());
}

#[test]
fn host_menu_rename_and_forget() {
	let mut rig = Rig::new(busy_state());
	// "Enter ID" has no menu.
	rig.press(buttons::OPTIONS);
	assert_eq!(rig.ui.screen(), Screen::Home);
	rig.press(buttons::RIGHT);
	rig.press(buttons::OPTIONS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	// The name is prefilled; add a letter.
	rig.tap(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	assert_eq!(
		rig.take(),
		vec![Action::RenameHost {
			id: String::from("214365870"),
			name: String::from("Alex\u{2019}s Laptopt")
		}]
	);

	// Edit look: an icon, then a colour.
	rig.press(buttons::OPTIONS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(
		rig.take(),
		vec![Action::SetHostLook {
			id: String::from("214365870"),
			icon: HostIcon::Laptop,
			color: 1,
		}]
	);

	// Save a password: the keyboard, masked; the app keeps it.
	rig.press(buttons::OPTIONS);
	for _ in 0..3 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.press(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	let taken = rig.take();
	assert!(matches!(taken.as_slice(), [Action::SetHostPassword { password: Some(p), .. }] if !p.is_empty()), "{taken:?}");
	// A favourite.
	rig.press(buttons::OPTIONS);
	for _ in 0..4 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::SetFavorite { id: String::from("214365870"), on: true }]);

	rig.press(buttons::OPTIONS);
	for _ in 0..5 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	// "Keep" has the focus: Cross changes nothing.
	rig.press(buttons::CROSS);
	assert!(rig.take().is_empty());
	assert_eq!(rig.ui.screen(), Screen::Home);
	rig.press(buttons::OPTIONS);
	for _ in 0..5 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::CROSS);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(
		rig.take(),
		vec![Action::ForgetHost {
			id: String::from("214365870")
		}]
	);

	// The app drops the host: the focus stays in range.
	rig.set(|s| s.saved.retain(|h| h.id != "214365870"));
	assert_eq!(rig.ui.screen(), Screen::Home);
	assert!(rig.ui.focus_rect().is_some());
	// A host seen only on the network: Options offers to save it.
	for _ in 0..6 {
		rig.press(buttons::RIGHT);
	}
	rig.press(buttons::OPTIONS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	let taken = rig.take();
	assert!(matches!(taken.as_slice(), [Action::SaveHost { .. }]), "{taken:?}");
}

#[test]
fn connect_by_address_and_search() {
	let mut rig = Rig::new(busy_state());
	// Enter ID, then Options: an address on the keyboard; a bad one is refused with a note.
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::EnterId);
	rig.press(buttons::OPTIONS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.ui.keyboard_text("pc..lan");
	rig.press(buttons::TRIANGLE);
	assert!(rig.take().is_empty(), "an empty label is not a name");
	assert_eq!(rig.ui.screen(), Screen::EnterId);
	// A name with its port connects.
	rig.press(buttons::OPTIONS);
	rig.ui.keyboard_text("gaming-pc.example.com:21118");
	rig.press(buttons::TRIANGLE);
	assert!(
		matches!(rig.take().as_slice(), [Action::Connect { id, .. }] if id == "gaming-pc.example.com:21118"),
		"a host name and port"
	);
	rig.set(|s| s.client = ClientState::Idle);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::EnterId);
	// Search from the home screen: Triangle, a word, Triangle; the hosts are filtered.
	rig.press(buttons::CIRCLE);
	let all = rig.ui.focus_rect();
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Home);
	assert_eq!(rig.ui.focus_rect(), all);
}

#[test]
fn host_tools_for_the_connected_device() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::DOWN);
	// Nobody connected: Options offers a new one-time password only.
	rig.press(buttons::OPTIONS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::HostNewPassword]);
	rig.set(|s| {
		if let HostState::Running { session, .. } = &mut s.host {
			*session = Some(HostSession { peer: String::from("Laptop"), ..HostSession::default() });
		}
	});
	// Connected: message, block, disconnect.
	rig.press(buttons::OPTIONS);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.press(buttons::CROSS);
	rig.press(buttons::TRIANGLE);
	assert!(matches!(rig.take().as_slice(), [Action::HostSendChat(_)]));
	rig.press(buttons::OPTIONS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::HostBlock(true)]);
	rig.press(buttons::OPTIONS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::HostKick]);
	// Devices watching the shared stream: a row each after Disconnect, giving or taking that one's controls.
	rig.set(|s| {
		if let HostState::Running { session: Some(sess), .. } = &mut s.host {
			sess.watchers = 2;
			sess.watching = vec![
				HostWatcher { id: 7, peer: String::from("Phone"), blocked: true },
				HostWatcher { id: 9, peer: String::from("Tablet"), blocked: false },
			];
		}
	});
	for (downs, want) in [(3, Action::HostBlockSession { id: 7, blocked: false }), (4, Action::HostBlockSession { id: 9, blocked: true })] {
		rig.press(buttons::OPTIONS);
		for _ in 0..downs {
			rig.press(buttons::DOWN);
		}
		rig.press(buttons::CROSS);
		assert_eq!(rig.take(), vec![want]);
	}
	// The one-time password stays last.
	rig.press(buttons::OPTIONS);
	for _ in 0..5 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::HostNewPassword]);
}

/// The device whose options are open leaves and another one is connected: the options close, so Disconnect cannot
/// hit the other one.
#[test]
fn host_tools_close_when_their_device_leaves() {
	let mut rig = Rig::new(busy_state());
	let connect = |rig: &mut Rig, id: Option<u64>| {
		rig.set(|s| {
			if let HostState::Running { session, .. } = &mut s.host {
				*session = id.map(|id| HostSession { id, peer: String::from("Laptop"), ..HostSession::default() });
			}
		})
	};
	rig.press(buttons::DOWN);
	for next in [None, Some(2)] {
		connect(&mut rig, Some(1));
		rig.press(buttons::OPTIONS);
		assert_eq!(rig.ui.screen(), Screen::Dialog);
		// News of the same session changes nothing.
		rig.set(|s| {
			if let HostState::Running { session: Some(s), .. } = &mut s.host {
				s.rtt_ms += 1;
			}
		});
		assert_eq!(rig.ui.screen(), Screen::Dialog);
		connect(&mut rig, next);
		assert_eq!(rig.ui.screen(), Screen::Home);
		assert!(rig.take().is_empty());
	}
}

#[test]
fn settings_scroll_and_search() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	// The Stream tab has more rows than the screen: the focus stays on screen to the last one.
	for _ in 0..20 {
		rig.press(buttons::DOWN);
		let f = rig.ui.focus_rect().expect("focus");
		assert!(f.y + f.h < 1000, "the focused row is on screen: {f:?}");
	}
	// Triangle: search every tab. "vibration" finds the controller rows; Circle clears it.
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.ui.keyboard_text("vibration");
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	// The first hit is General › Menu vibration (a switch): Cross turns it off.
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::SetSetting(SettingChange::MenuVibration(false))]);
	// A search nothing matches says so; Circle ends it.
	rig.press(buttons::TRIANGLE);
	rig.ui.keyboard_text("zzzz");
	rig.press(buttons::TRIANGLE);
	assert!(rig.ui.focus_rect().is_none());
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Settings, "Circle clears the search first");
	// About › This PS5: Cross renames it, as the home screen's header does.
	rig.press(buttons::TRIANGLE);
	rig.ui.keyboard_text("profile");
	rig.press(buttons::TRIANGLE);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.ui.keyboard_text("Den PS5");
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.take(), vec![Action::RenameConsole(String::from("Den PS5"))]);
	rig.press(buttons::CIRCLE);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Home);
}

#[test]
fn hosting_and_exit() {
	let mut rig = Rig::new(empty_state());
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::HostStart]);
	rig.set(|s| s.host = HostState::Starting);
	rig.set(|s| {
		s.host = HostState::Running {
			id: Some(String::from("482915736")),
			name: String::from("Living Room PS5"),
			relay_ok: true,
			session: None,
			otp: None,
			incoming: None,
			address: None,
		}
	});
	// Nobody connected: stopping needs no question.
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::HostStop]);

	// Somebody asks to connect: Deny has the focus, Right + Cross allows.
	rig.set(|s| {
		if let HostState::Running { incoming, .. } = &mut s.host {
			*incoming = Some(IncomingRequest { id: 1, peer: String::from("Gaming PC"), pair: false });
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Incoming);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::AllowIncoming(1)]);
	assert_eq!(
		rig.ui.screen(),
		Screen::Home,
		"answered: the prompt is gone before the app reacts"
	);

	// With a client connected, stopping asks first.
	rig.set(|s| {
		if let HostState::Running {
			incoming, session, ..
		} = &mut s.host
		{
			*incoming = None;
			*session = Some(HostSession {
				peer: String::from("Gaming PC"),
				..HostSession::default()
			});
		}
	});
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CIRCLE);
	assert!(rig.take().is_empty());
	rig.press(buttons::CROSS);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::HostStop]);

	// A second request, denied with Circle.
	rig.set(|s| {
		if let HostState::Running { incoming, .. } = &mut s.host {
			*incoming = Some(IncomingRequest { id: 2, peer: String::from("Steam Deck"), pair: false });
		}
	});
	rig.wait(700);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.take(), vec![Action::DenyIncoming(2)]);

	// A third one, let in to watch: the middle button.
	rig.set(|s| {
		if let HostState::Running { incoming, .. } = &mut s.host {
			*incoming = Some(IncomingRequest { id: 3, peer: String::from("Phone"), pair: false });
		}
	});
	rig.wait(700);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::AllowIncomingViewOnly(3)]);

	// A pairing request: Deny / Pair, no view only.
	rig.set(|s| {
		if let HostState::Running {
			incoming,
			..
		} = &mut s.host
		{
			*incoming = Some(IncomingRequest { id: 4, peer: String::from("Tablet"), pair: true });
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Incoming);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::AllowIncoming(4)]);
	rig.set(|s| {
		if let HostState::Running {
			incoming,
			..
		} = &mut s.host
		{
			*incoming = None;
		}
	});

	// Exit: Circle on Home asks, "Stay" is the default.
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CROSS);
	assert!(rig.take().is_empty());
	rig.press(buttons::CIRCLE);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::Exit { stop_host: false }]);
}

#[test]
fn left_stick_mirrors_the_dpad_with_repeat() {
	let mut rig = Rig::new(busy_state());
	let start = rig.ui.focus_rect().expect("focus");
	let stick = |lx: i8, ly: i8| PadState {
		lx,
		ly,
		connected: true,
		..PadState::default()
	};
	rig.frame(&stick(110, 5));
	rig.frame(&stick(0, 0));
	rig.wait(320);
	let one = rig.ui.focus_rect().expect("focus");
	assert_eq!(one.x, start.x + 344, "one card to the right");

	// Held: one step at once, the first repeat after 350 ms, the next 90 ms later.
	let t0 = rig.now;
	while rig.now < t0 + REPEAT_INITIAL_MS + REPEAT_INTERVAL_MS + 32 {
		rig.frame(&stick(120, 0));
	}
	rig.frame(&stick(0, 0));
	rig.wait(400);
	// Three more steps: the focus is on the fifth card of six.
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![connect_to("604813275", true)]);

	// A disconnected controller does nothing.
	rig.press(buttons::CIRCLE);
	rig.take();
	rig.frame(&PadState {
		buttons: buttons::CROSS,
		connected: false,
		..PadState::default()
	});
	rig.frame(&pad(buttons::CROSS | buttons::INTERCEPTED));
	rig.wait(64);
	assert!(rig.take().is_empty());
}

#[test]
fn idle_ui_draws_nothing() {
	let mut rig = Rig::new(busy_state());
	rig.wait(400);
	// Hosting: the waves keep the UI animating with nothing else going on, in a small part of the screen.
	rig.wait(3000);
	assert!(rig.ui.animating(), "the hosting waves stopped");
	rig.frame(&pad(0));
	let ring: u64 = rig.last_rects.iter().map(|r| r.w as u64 * r.h as u64).sum();
	assert!(ring > 0 && ring < 140 * 140, "{ring} px: {:?}", rig.last_rects);
	rig.set(|s| s.host = HostState::Stopped);
	rig.wait(400);
	assert!(!rig.ui.animating(), "home at rest is idle");
	rig.frame(&pad(0));
	assert!(rig.last_rects.is_empty());
	// A focus move touches a small part of the screen.
	rig.frame(&pad(buttons::RIGHT));
	assert!(rig.ui.animating());
	let area: u64 = rig.last_rects.iter().map(|r| r.w as u64 * r.h as u64).sum();
	assert!(
		area > 0 && area < (WIDTH * HEIGHT / 4) as u64,
		"damage {area} px in {:?}",
		rig.last_rects
	);
	rig.frame(&pad(0));
	rig.wait(400);
	assert!(!rig.ui.animating());
	// The same state again is not a change.
	rig.ui.set_state(&rig.state.clone());
	assert!(!rig.ui.animating());
	// A spinner keeps the UI animating, in a small rectangle.
	rig.press(buttons::CROSS);
	rig.frame(&pad(0));
	assert!(rig.ui.animating());
	let area: u64 = rig.last_rects.iter().map(|r| r.w as u64 * r.h as u64).sum();
	assert!(area > 0 && area < 40_000, "spinner damage {area} px");
}

#[test]
fn long_press_on_a_saved_host_opens_its_menu() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::RIGHT);
	// Held: nothing until the long-press time, then the menu; no connect on release.
	let t0 = rig.now;
	while rig.now < t0 + LONG_PRESS_MS - 100 {
		rig.frame(&pad(buttons::CROSS));
	}
	assert_eq!(rig.ui.screen(), Screen::Home);
	assert!(rig.take().is_empty());
	while rig.now < t0 + LONG_PRESS_MS + 64 {
		rig.frame(&pad(buttons::CROSS));
	}
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.frame(&pad(0));
	rig.wait(200);
	assert!(rig.take().is_empty());
	// The first entry of the menu is Connect.
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![connect_to("214365870", true)]);
	rig.press(buttons::CIRCLE);
	rig.take();

	// Moving away while Cross is down drops the press.
	rig.frame(&pad(buttons::CROSS));
	rig.frame(&pad(buttons::CROSS | buttons::RIGHT));
	rig.frame(&pad(0));
	rig.wait(200);
	assert!(rig.take().is_empty());
	assert_eq!(rig.ui.screen(), Screen::Home);

	// A host that is only on the network has no menu: Cross connects at once.
	for _ in 0..5 {
		rig.press(buttons::RIGHT);
	}
	rig.frame(&pad(buttons::CROSS));
	assert_eq!(rig.take(), vec![connect_to("301775420", true)]);
}

#[test]
fn a_real_keyboard_types_into_text_fields() {
	let mut rig = Rig::new(busy_state());
	// No text field on the home screen: the caller navigates with the key instead.
	assert!(!rig.ui.text_key(TextKey::Char('1'), rig.now));
	// The ID keypad takes digits, Backspace and Enter.
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::EnterId);
	for c in "214365871".chars() {
		assert!(rig.ui.text_key(TextKey::Char(c), rig.now));
	}
	assert!(rig.ui.text_key(TextKey::Backspace, rig.now));
	assert!(rig.ui.text_key(TextKey::Char('0'), rig.now));
	assert!(rig.ui.text_key(TextKey::Enter, rig.now));
	rig.frame(&pad(0));
	assert_eq!(rig.take(), vec![connect_to("214365870", true)]);
	// The password view's keyboard: letters, then Enter submits.
	rig.set(|s| s.client = ClientState::NeedPassword { id: String::from("214365870"), wrong: false });
	assert_eq!(rig.ui.screen(), Screen::Password);
	for c in "ab-1".chars() {
		assert!(rig.ui.text_key(TextKey::Char(c), rig.now));
	}
	assert!(rig.ui.text_key(TextKey::Enter, rig.now));
	rig.frame(&pad(0));
	assert_eq!(rig.take(), vec![Action::SubmitPassword(String::from("ab-1"))]);
}

#[test]
fn the_mouse_pointer_focuses_and_clicks_what_it_points_at() {
	let mut rig = Rig::new(busy_state());
	// Where the Settings card is: down and right with the D-pad, then back.
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	let settings = rig.ui.focus_rect().expect("settings focused");
	rig.press(buttons::LEFT);
	assert_ne!(rig.ui.focus_rect(), Some(settings));
	// The pointer starts at the centre of the screen; over the card it takes the focus.
	let (cx, cy) = ((settings.x + settings.w / 2) as f32, (settings.y + settings.h / 2) as f32);
	rig.ui.pointer_move(cx - 960.0, cy - 540.0, rig.now);
	rig.wait(320);
	assert_eq!(rig.ui.focus_rect(), Some(settings));
	assert!(rig.ui.pointer_shown(rig.now));
	// A click there presses it.
	assert_eq!(rig.ui.pointer_click(rig.now), PointerClick::Item);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Settings);
	// Over nothing (the empty top left corner), a click presses nothing.
	rig.ui.pointer_move(-5000.0, -5000.0, rig.now);
	rig.frame(&pad(0));
	assert_eq!(rig.ui.pointer_click(rig.now), PointerClick::Nothing);
}

#[test]
fn unattended_access_turns_off_the_password_rows_and_the_one_time_password_needs_a_password() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.press(buttons::R1);
	// Hosting, the fourth row: the one-time password. Without a fixed password it stays on.
	for _ in 0..3 {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::LEFT);
	rig.press(buttons::CROSS);
	assert!(rig.take().is_empty(), "no other way in: it stays on");
	// With a password it goes off.
	rig.set(|s| s.settings.host_password = Some(String::from("secret")));
	rig.press(buttons::LEFT);
	assert_eq!(rig.take(), vec![Action::SetSetting(SettingChange::HostOneTime(false))]);
	// Unattended access: the password, the one-time password and the code take no press.
	rig.set(|s| s.settings.host_unattended = true);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert!(rig.take().is_empty(), "nothing is used with unattended access");
	assert_eq!(rig.ui.screen(), Screen::Settings);
}

#[test]
fn connect_at_start_is_picked_on_the_home_row() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	// General (R1 three times), Connect at start: Cross shows the Connect row; a card sets it.
	for _ in 0..3 {
		rig.press(buttons::R1);
	}
	rig.ui.keyboard_text("");
	let row = (0..12).find(|_| {
		rig.press(buttons::CROSS);
		if rig.ui.screen() == Screen::Home {
			return true;
		}
		if rig.ui.screen() != Screen::Settings {
			rig.press(buttons::CIRCLE);
		}
		rig.take();
		rig.press(buttons::DOWN);
		false
	});
	assert!(row.is_some(), "Connect at start found");
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::SetSetting(SettingChange::Autoconnect(String::from("214365870")))]);
	assert_eq!(rig.ui.screen(), Screen::Settings);
}

#[test]
fn a_split_screen_whose_host_asks_takes_the_password_typed() {
	let mut rig = Rig::new(busy_state());
	rig.press(buttons::UP);
	rig.press(buttons::LEFT);
	rig.press(buttons::CROSS);
	rig.press(buttons::CROSS);
	rig.take();
	rig.set(|s| {
		let mut split = split_state(1, &["214365870", "381927460"], &[(0, 0)], true);
		split.panes[1].live = false;
		split.panes[1].password = Some(false);
		s.client = ClientState::Streaming(stats());
		s.split = split;
	});
	assert_eq!(rig.ui.screen(), Screen::Split);
	// Screen 2 asks: Cross is its password (not another device).
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Keyboard);
	rig.ui.keyboard_text("sesame");
	rig.press(buttons::TRIANGLE);
	assert_eq!(rig.take(), vec![Action::SplitPassword { pane: 1, password: String::from("sesame") }]);
}

#[test]
fn the_update_offer_takes_the_mouse() {
	let mut rig = Rig::new(busy_state());
	rig.set(|s| {
		s.update = UpdateState::Available { version: String::from("0.2.0"), notes: vec![String::from("Faster")], size_bytes: 1_000_000 }
	});
	assert_eq!(rig.ui.screen(), Screen::Notice);
	rig.frame(&pad(0));
	// "Update now" has the focus; the pointer over the other button (Later, to its left) moves the focus there.
	let now_btn = rig.ui.focus_rect().expect("update now focused");
	let (cx, cy) = ((now_btn.x - 140) as f32, (now_btn.y + now_btn.h / 2) as f32);
	rig.ui.pointer_move(cx - 960.0, cy - 540.0, rig.now);
	rig.frame(&pad(0));
	let later = rig.ui.focus_rect().expect("later focused");
	assert!(later.x < now_btn.x, "{later:?} vs {now_btn:?}");
	assert_eq!(rig.ui.pointer_click(rig.now), PointerClick::Item);
	rig.press(buttons::CROSS);
	assert!(rig.take().is_empty(), "Later starts nothing");
	assert_eq!(rig.ui.screen(), Screen::Home);
	// Offered again: a click on "Update now" updates.
	rig.set(|s| s.update = UpdateState::None);
	rig.set(|s| {
		s.update = UpdateState::Available { version: String::from("0.3.0"), notes: vec![String::from("More")], size_bytes: 1_000_000 }
	});
	rig.frame(&pad(0));
	let now_btn = rig.ui.focus_rect().expect("update now focused");
	let (x, y) = rig.ui.pointer_pos().unwrap_or((960.0, 540.0));
	rig.ui.pointer_move((now_btn.x + now_btn.w / 2) as f32 - x, (now_btn.y + now_btn.h / 2) as f32 - y, rig.now);
	rig.frame(&pad(0));
	assert_eq!(rig.ui.pointer_click(rig.now), PointerClick::Item);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::UpdateStart]);
	// What lies under the notice is not clickable: a click beside it closes it (the caller presses Circle).
	rig.set(|s| s.update = UpdateState::None);
	rig.set(|s| {
		s.update = UpdateState::Available { version: String::from("0.4.0"), notes: vec![String::from("More")], size_bytes: 1_000_000 }
	});
	rig.frame(&pad(0));
	rig.ui.pointer_move(-5000.0, 0.0, rig.now);
	rig.frame(&pad(0));
	assert_eq!(rig.ui.pointer_click(rig.now), PointerClick::Outside);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Home);
	assert!(rig.take().is_empty());
}

#[test]
fn the_notice_about_wrong_codes_stays_until_it_is_closed() {
	for (language, button) in [
		(Language::English, buttons::CROSS),
		(Language::Turkish, buttons::CIRCLE),
		(Language::Russian, buttons::CROSS),
		(Language::Kazakh, buttons::CIRCLE),
	] {
		let mut rig = Rig::checked(busy_state());
		rig.set(|s| {
			s.settings.language = language;
			s.wrong_codes = 10;
			// An offer waits behind it.
			s.update = UpdateState::Available { version: String::from("0.2.0"), notes: Vec::new(), size_bytes: 1 };
		});
		assert_eq!(rig.ui.screen(), Screen::Notice);
		rig.wait(1000);
		rig.press(buttons::LEFT);
		assert_eq!(rig.ui.screen(), Screen::Notice);
		assert!(rig.take().is_empty());
		rig.press(button);
		assert_eq!(rig.take(), vec![Action::WrongCodesSeen]);
		rig.set(|s| s.wrong_codes = 0);
		rig.press(buttons::CROSS);
		assert_eq!(rig.take(), vec![Action::UpdateStart], "the offer, with its own button in focus");
	}
}

#[test]
fn a_click_beside_a_dialog_closes_it_and_on_it_does_nothing() {
	let mut rig = Rig::new(busy_state());
	// The split layout dialog: up to the console's name, left, Cross.
	rig.press(buttons::UP);
	rig.press(buttons::LEFT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.frame(&pad(0));
	let tile = rig.ui.focus_rect().expect("focus in the dialog");
	// On the card, just above the tiles (its title area): nothing.
	let (x, y) = rig.ui.pointer_pos().unwrap_or((960.0, 540.0));
	rig.ui.pointer_move((tile.x + tile.w / 2) as f32 - x, (tile.y - 40) as f32 - y, rig.now);
	rig.frame(&pad(0));
	assert_eq!(rig.ui.pointer_click(rig.now), PointerClick::Nothing, "on the card");
	// Far beside it: closes (the caller presses Circle).
	rig.ui.pointer_move(-5000.0, -5000.0, rig.now);
	rig.frame(&pad(0));
	assert_eq!(rig.ui.pointer_click(rig.now), PointerClick::Outside);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Home);
	assert!(rig.take().is_empty());
}

#[test]
fn the_quit_button_asks_and_can_stop_hosting_too() {
	let mut rig = Rig::new(busy_state());
	// Up to the name, left past Split screen: the power button.
	rig.press(buttons::UP);
	rig.press(buttons::LEFT);
	rig.press(buttons::LEFT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	// Close without the switch: the app only.
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::Exit { stop_host: false }]);
	// Again, with "Also stop hosting" (up to the switch, Cross flips it, down to the buttons, Close).
	rig.press(buttons::UP);
	rig.press(buttons::LEFT);
	rig.press(buttons::LEFT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog, "flipping the switch keeps the dialog");
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::Exit { stop_host: true }]);
}

#[test]
fn an_unanswered_request_denies_itself_after_30_seconds() {
	let mut rig = Rig::new(busy_state());
	rig.set(|s| {
		s.host = HostState::Running {
			id: Some(String::from("482915736")),
			name: String::from("Living Room PS5"),
			relay_ok: true,
			session: None,
			otp: None,
			incoming: Some(IncomingRequest { id: 1, peer: String::from("Phone"), pair: false }),
			address: None,
		}
	});
	assert_eq!(rig.ui.screen(), Screen::Incoming);
	rig.wait(29_000);
	assert!(rig.take().is_empty(), "not yet");
	assert_eq!(rig.ui.screen(), Screen::Incoming);
	rig.wait(1_500);
	assert_eq!(rig.take(), vec![Action::DenyIncoming(1)]);
	assert_eq!(rig.ui.screen(), Screen::Home);
}

fn ask(rig: &mut Rig, id: u32, peer: &str) {
	rig.set_now(|s| {
		s.host = HostState::Running {
			id: None,
			name: String::from("PS5"),
			relay_ok: true,
			session: None,
			otp: None,
			incoming: Some(IncomingRequest { id, peer: peer.into(), pair: false }),
			address: None,
		}
	});
}

/// A request that takes another one's place just before the press gets neither its answer nor its focus.
#[test]
fn an_answer_is_for_the_request_on_screen() {
	let mut rig = Rig::new(empty_state());
	ask(&mut rig, 1, "Laptop");
	rig.wait(1000);
	// Allow has the focus for the laptop.
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	// The laptop leaves, a stranger is next, and the press comes right then.
	ask(&mut rig, 2, "Stranger");
	rig.tap(buttons::CROSS);
	rig.tap(buttons::CIRCLE);
	assert!(rig.take().is_empty(), "the press was not for this one");
	assert_eq!(rig.ui.screen(), Screen::Incoming);
	// Later: the focus starts on Deny again.
	rig.wait(1000);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::DenyIncoming(2)]);

	// The same device asks again: a new request, not the one answered.
	ask(&mut rig, 3, "Stranger");
	assert_eq!(rig.ui.screen(), Screen::Incoming);
	rig.wait(1000);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::AllowIncoming(3)]);

	// Nobody answers: denied by its own id.
	ask(&mut rig, 4, "Stranger");
	rig.wait(31_000);
	assert_eq!(rig.take(), vec![Action::DenyIncoming(4)]);
}
