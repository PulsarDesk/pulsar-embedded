//! The list of files being copied: opened from the hosting card and the stream menu, its actions, its notes over a
//! stream, and that its numbers cost a bare stream nothing.

mod support;

use std::sync::Arc;

use pulsar_console_ui::*;
use support::*;

fn copy(key: u64, name: &str, state: CopyState) -> FileCopy {
	FileCopy {
		key,
		name: name.into(),
		peer: "Laptop".into(),
		folder: "/data/homebrew".into(),
		hosting: true,
		state,
		files: 1200,
		files_total: Some(48_211),
		bytes: 12_500_000_000,
		bytes_total: Some(98_300_000_000),
		bytes_per_s: 41_000_000,
		can_pause: true,
		..FileCopy::default()
	}
}

/// Every state a copy can be in.
fn all() -> Vec<FileCopy> {
	use CopyReason::*;
	let reasons = [Cancelled, User, Connection, NoControl, NoSpace, Refused, ReadOnly, NoFolder, NoDrive, Busy, Disk, Gone, Damaged, Lost, PeerTooOld, Other];
	let states = [CopyState::Running, CopyState::Waiting, CopyState::Done]
		.into_iter()
		.chain(reasons.map(CopyState::Paused))
		.chain(reasons.map(CopyState::Failed));
	states
		.flat_map(|s| [(s, true, false), (s, false, true)])
		.enumerate()
		.map(|(i, (state, hosting, outgoing))| FileCopy { hosting, outgoing, folder: if outgoing { String::new() } else { "/mnt/usb0".into() }, left_out: i as u64 % 2, ..copy(i as u64, &format!("Copy {i}"), state) })
		.collect()
}

fn hosting() -> AppState {
	let mut st = busy_state();
	if let HostState::Running { session, .. } = &mut st.host {
		*session = Some(HostSession { peer: "Laptop".into(), ..HostSession::default() });
	}
	st.received_dir = "/data/pulsar-ps5/received".into();
	st
}

fn open_from_tools(rig: &mut Rig, downs: usize) {
	rig.press(buttons::OPTIONS);
	for _ in 0..downs {
		rig.press(buttons::DOWN);
	}
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Copies);
}

#[test]
fn pause_continue_cancel_and_remove() {
	let mut st = hosting();
	st.copies = Arc::new(vec![copy(7, "Big Game", CopyState::Running), copy(3, "Old", CopyState::Done)]);
	let mut rig = Rig::checked(st);
	rig.press(buttons::DOWN);
	// Message, block, disconnect, then the files.
	open_from_tools(&mut rig, 3);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::Copy { key: 7, what: CopyAction::Pause }]);
	assert_eq!(rig.ui.screen(), Screen::Copies, "back on the list");

	// A new copy in front: the focus stays on the one it was on.
	rig.set(|s| s.copies = Arc::new(vec![copy(9, "New", CopyState::Running), copy(7, "Big Game", CopyState::Paused(CopyReason::User)), copy(3, "Old", CopyState::Done)]));
	rig.press(buttons::CROSS);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::Copy { key: 7, what: CopyAction::Resume }]);

	// Cancel asks first; the safe answer has the focus, Circle goes back to the list.
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Dialog);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![]);
	assert_eq!(rig.ui.screen(), Screen::Copies);
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::Copy { key: 7, what: CopyAction::Cancel }]);

	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::Copy { key: 3, what: CopyAction::Remove }]);
	// Its row is gone: the focus is on one that is there.
	rig.set(|s| s.copies = Arc::new(vec![copy(9, "New", CopyState::Running)]));
	assert!(rig.ui.focus_rect().is_some());
	rig.set(|s| s.copies = Arc::new(Vec::new()));
	rig.press(buttons::CROSS);
	assert_eq!(rig.ui.screen(), Screen::Copies);
	rig.press(buttons::CIRCLE);
	assert_eq!(rig.ui.screen(), Screen::Home);
}

#[test]
fn a_lost_connection_goes_on_by_itself_and_an_old_peer_cannot_pause() {
	let mut st = hosting();
	let old = FileCopy { can_pause: false, ..copy(2, "Old peer", CopyState::Running) };
	st.copies = Arc::new(vec![FileCopy { can_pause: false, ..copy(1, "Lost", CopyState::Paused(CopyReason::Connection)) }, old]);
	let mut rig = Rig::new(st);
	rig.press(buttons::DOWN);
	open_from_tools(&mut rig, 3);
	for downs in [0, 1] {
		for _ in 0..downs {
			rig.press(buttons::DOWN);
		}
		// Their only row is Cancel, which asks.
		rig.press(buttons::CROSS);
		rig.press(buttons::CROSS);
		assert_eq!(rig.ui.screen(), Screen::Dialog);
		assert_eq!(rig.take(), vec![]);
		rig.press(buttons::CIRCLE);
		assert_eq!(rig.ui.screen(), Screen::Copies);
	}
}

#[test]
fn copies_can_be_seen_with_nobody_connected() {
	let mut st = busy_state();
	st.copies = Arc::new(vec![copy(1, "Lost", CopyState::Paused(CopyReason::Connection))]);
	let mut rig = Rig::new(st);
	rig.press(buttons::DOWN);
	open_from_tools(&mut rig, 0);
	rig.press(buttons::CIRCLE);
	rig.press(buttons::OPTIONS);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::HostNewPassword]);
}

/// Every line of the list exists in Turkish (the tables' own test holds the other languages to it).
#[test]
fn every_state_is_translated() {
	i18n_record_misses();
	let mut st = hosting();
	st.settings.language = Language::Turkish;
	st.copies = Arc::new(all());
	let n = st.copies.len();
	let mut rig = Rig::new(st);
	rig.press(buttons::DOWN);
	open_from_tools(&mut rig, 3);
	for _ in 0..n {
		rig.press(buttons::CROSS);
		assert_eq!(rig.ui.screen(), Screen::Dialog);
		rig.press(buttons::CIRCLE);
		rig.press(buttons::DOWN);
	}
	rig.set(|s| s.copies = Arc::new(Vec::new()));
	for c in all() {
		let _ = copy_notice(Language::Turkish, &c);
	}
	let _ = received_notice(Language::Turkish, 3, "x");
	let known = ["Laptop", "Copy "];
	let missing: Vec<String> = i18n_misses().into_iter().filter(|m| !known.iter().any(|k| m.starts_with(k))).collect();
	assert!(missing.is_empty(), "not translated: {missing:?}");
}

#[test]
fn a_bare_stream_is_not_redrawn_for_progress() {
	let mut st = busy_state();
	st.client = ClientState::Streaming(StreamStats::default());
	let c = |bytes, state| FileCopy { hosting: false, bytes, ..copy(5, "Game", state) };
	st.copies = Arc::new(vec![c(1, CopyState::Running)]);
	let mut rig = Rig::new(st);
	rig.wait(12_000);
	assert_eq!(rig.ui.mode(), ViewMode::StreamOnly);
	assert!(!rig.ui.animating());
	for i in 0..50 {
		rig.state.copies = Arc::new(vec![c(i * 1_000_000, CopyState::Running)]);
		rig.ui.set_state(&rig.state);
		assert!(!rig.ui.animating(), "nothing to draw");
		assert_eq!(rig.ui.mode(), ViewMode::StreamOnly);
	}
	// The end of it shows for a while, then the stream is alone again.
	rig.set(|s| s.copies = Arc::new(vec![c(98_300_000_000, CopyState::Done)]));
	assert_eq!(rig.ui.mode(), ViewMode::StreamWithOverlay);
	rig.wait(12_000);
	assert_eq!(rig.ui.mode(), ViewMode::StreamOnly);
	// What a device does with this console's host is not told over somebody else's stream.
	rig.set(|s| s.copies = Arc::new(vec![copy(6, "Other", CopyState::Running)]));
	rig.set(|s| s.copies = Arc::new(vec![copy(6, "Other", CopyState::Done)]));
	assert_eq!(rig.ui.mode(), ViewMode::StreamOnly);
}
