//! The dirty-rectangle contract: a caller that uploads only the rectangles `render` returns
//! always has exactly the picture a full redraw would give.
//!
//! The harness keeps such a caller's copy and compares it, frame by frame, with a second
//! UI that gets the same input and state and redraws everything every time.

mod support;

use pulsar_console_ui::*;
use support::*;

#[test]
fn uploaded_rectangles_always_equal_a_full_redraw() {
	let mut rig = Rig::checked(busy_state());

	// Home: glide along the row (it scrolls), down and back, a dialog over it.
	for _ in 0..5 {
		rig.tap(buttons::RIGHT);
		rig.frame(&pad(0));
		rig.frame(&pad(0));
	}
	rig.wait(200);
	rig.tap(buttons::DOWN);
	rig.wait(100);
	rig.tap(buttons::LEFT);
	rig.wait(100);
	rig.tap(buttons::UP);
	for _ in 0..4 {
		rig.tap(buttons::LEFT);
	}
	rig.wait(200);
	rig.tap(buttons::OPTIONS);
	rig.wait(100);
	rig.tap(buttons::DOWN);
	rig.tap(buttons::DOWN);
	rig.tap(buttons::CROSS);
	rig.wait(100);
	rig.tap(buttons::CIRCLE);
	rig.tap(buttons::CIRCLE);
	rig.wait(60);
	rig.tap(buttons::CIRCLE);

	// Hosting changes under the UI: starting (a spinner), a client, a request.
	rig.set_now(|s| s.host = HostState::Starting);
	rig.wait(100);
	rig.set_now(|s| s.host = HostState::Failed(String::from("The relay did not answer.")));
	rig.wait(48);
	rig.set_now(|s| {
		*s = AppState {
			client: s.client.clone(),
			..busy_state()
		}
	});
	rig.set_now(|s| {
		if let HostState::Running { incoming, .. } = &mut s.host {
			*incoming = Some(IncomingRequest { id: 1, peer: String::from("Gaming PC"), pair: false });
		}
	});
	rig.wait(100);
	rig.tap(buttons::RIGHT);
	rig.tap(buttons::CROSS);
	rig.wait(60);

	// Enter ID, connecting, password, wrong password, code, failure.
	for _ in 0..6 {
		rig.tap(buttons::LEFT);
	}
	rig.tap(buttons::CROSS);
	rig.wait(160);
	rig.type_digits("858");
	rig.tap(buttons::TRIANGLE);
	rig.tap(buttons::SQUARE);
	rig.type_digits("8547154");
	rig.wait(60);
	rig.tap(buttons::TRIANGLE);
	rig.wait(200);
	rig.set_now(|s| {
		s.client = ClientState::WaitingApproval {
			id: String::from("381927460"),
		}
	});
	rig.wait(60);
	rig.set_now(|s| {
		s.client = ClientState::NeedPassword {
			id: String::from("381927460"),
			wrong: false,
		}
	});
	rig.wait(160);
	for b in [
		buttons::CROSS,
		buttons::L2,
		buttons::CROSS,
		buttons::R2,
		buttons::DOWN,
		buttons::CROSS,
		buttons::RIGHT,
	] {
		rig.tap(b);
	}
	for _ in 0..4 {
		rig.tap(buttons::DOWN);
	}
	rig.tap(buttons::LEFT);
	rig.tap(buttons::CROSS);
	rig.wait(60);
	rig.tap(buttons::TRIANGLE);
	rig.wait(60);
	rig.set_now(|s| {
		s.client = ClientState::Connecting {
			id: String::from("381927460"),
		}
	});
	rig.set_now(|s| {
		s.client = ClientState::NeedPassword {
			id: String::from("381927460"),
			wrong: true,
		}
	});
	rig.wait(60);
	rig.set_now(|s| {
		s.client = ClientState::NeedPin {
			id: String::from("381927460"),
			wrong: false,
		}
	});
	rig.wait(60);
	rig.type_digits("12");
	rig.set_now(|s| {
		s.client = ClientState::Failed {
			reason: String::from("The host did not answer."),
		}
	});
	rig.wait(160);
	rig.tap(buttons::RIGHT);
	rig.wait(60);
	rig.tap(buttons::CROSS);
	rig.set_now(|s| s.client = ClientState::Idle);
	rig.tap(buttons::CIRCLE);
	rig.wait(160);

	// Settings: values, toggles, the picker scrolling, tabs, the keyboard.
	rig.tap(buttons::DOWN);
	rig.tap(buttons::RIGHT);
	rig.tap(buttons::CROSS);
	rig.wait(160);
	rig.tap(buttons::RIGHT);
	for _ in 0..3 {
		rig.tap(buttons::DOWN);
	}
	rig.tap(buttons::CROSS);
	for _ in 0..11 {
		rig.tap(buttons::DOWN);
	}
	rig.wait(60);
	rig.tap(buttons::CROSS);
	rig.tap(buttons::DOWN);
	rig.tap(buttons::CROSS);
	rig.tap(buttons::R1);
	rig.wait(60);
	rig.tap(buttons::DOWN);
	rig.tap(buttons::DOWN);
	rig.tap(buttons::CROSS);
	rig.wait(60);
	rig.tap(buttons::CROSS);
	rig.tap(buttons::TRIANGLE);
	rig.tap(buttons::R1);
	rig.tap(buttons::R1);
	rig.tap(buttons::UP);
	rig.wait(60);
	rig.tap(buttons::CIRCLE);
	rig.wait(160);

	// Streaming: nothing drawn, the hold indicator, the menu, the stats strip changing.
	rig.tap(buttons::UP);
	rig.tap(buttons::RIGHT);
	rig.tap(buttons::CROSS);
	rig.set_now(|s| s.client = ClientState::Streaming(stats()));
	rig.wait(60);
	for _ in 0..70 {
		rig.frame(&pad(buttons::OPTIONS));
	}
	rig.frame(&pad(0));
	rig.wait(200);
	// The menu's buttons: down twice to Stats (on), right to Pair, then the Settings page and back; Circle closes.
	rig.tap(buttons::DOWN);
	rig.wait(60);
	rig.tap(buttons::DOWN);
	rig.tap(buttons::CROSS);
	rig.tap(buttons::RIGHT);
	rig.tap(buttons::RIGHT);
	rig.tap(buttons::CROSS);
	rig.wait(60);
	rig.tap(buttons::DOWN);
	rig.tap(buttons::CIRCLE);
	rig.wait(60);
	rig.tap(buttons::CIRCLE);
	rig.wait(60);
	for i in 0..6u32 {
		rig.set_now(|s| {
			let mut v = stats();
			v.kbps = 9_000 + i * 2_713;
			v.relayed = i % 2 == 0;
			s.client = ClientState::Streaming(v);
		});
		rig.frame(&pad(0));
	}
	// The host ends the session: back to the opaque UI.
	rig.set_now(|s| {
		s.client = ClientState::Ended {
			reason: String::from("The host closed the session."),
		}
	});
	rig.wait(200);
	rig.tap(buttons::CIRCLE);
	rig.wait(60);

	println!("{} frames compared", rig.checked);
	assert!(
		rig.checked > 400,
		"only {} frames were compared",
		rig.checked
	);
	assert_eq!(rig.ui.screen(), Screen::Home);
}
