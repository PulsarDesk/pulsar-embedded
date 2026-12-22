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
	let reasons = [Cancelled, User, Connection, NoControl, NoSpace, Refused, ReadOnly, NoFolder, NoDrive, Busy, Disk, Gone, Damaged, Lost, PeerTooOld, RelayLimit, SourceLost, Other];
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

fn hosting_state() -> AppState {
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
	let mut st = hosting_state();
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
	let mut st = hosting_state();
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

fn asks(key: u64, name: &str, outgoing: bool, answer_here: bool) -> FileCopy {
	let question = Some(CopyQuestion { folders: vec![name.into()], answer_here });
	FileCopy { question, outgoing, bytes: 0, folder: String::new(), ..copy(key, name, CopyState::Waiting) }
}

/// A folder is there already, and the copy was started on this console: its three answers, for this console's host and
/// for the host it is connected to.
#[test]
fn a_folder_that_exists_is_asked_about() {
	for hosting in [true, false] {
		let question = FileCopy { hosting, ..asks(7, "Saves", true, true) };
		let mut st = hosting_state();
		st.copies = Arc::new(vec![copy(9, "Other", CopyState::Running)]);
		let mut rig = Rig::checked(st);
		let ask = |rig: &mut Rig| rig.set(|s| s.copies = Arc::new(vec![copy(9, "Other", CopyState::Running), question.clone()]));
		// It comes by itself on the home screen; the focus is on the answer that changes nothing.
		ask(&mut rig);
		assert_eq!(rig.ui.screen(), Screen::Dialog);
		rig.press(buttons::CROSS);
		assert_eq!(rig.take(), vec![Action::Copy { key: 7, what: CopyAction::NewCopy }]);
		assert_eq!(rig.ui.screen(), Screen::Copies);
		// Not told yet: Cross on its row opens it again.
		rig.press(buttons::CROSS);
		rig.press(buttons::UP);
		rig.press(buttons::CROSS);
		assert_eq!(rig.take(), vec![Action::Copy { key: 7, what: CopyAction::Update }]);
		rig.press(buttons::CROSS);
		rig.press(buttons::DOWN);
		rig.press(buttons::CROSS);
		assert_eq!(rig.take(), vec![Action::Copy { key: 7, what: CopyAction::Cancel }]);
		// Circle answers nothing, and it does not come by itself again.
		rig.press(buttons::CROSS);
		rig.press(buttons::CIRCLE);
		rig.press(buttons::CIRCLE);
		rig.wait(1000);
		ask(&mut rig);
		assert_eq!((rig.ui.screen(), rig.take()), (Screen::Home, vec![]));
		// The list opens on it. Answered or given up meanwhile, the question closes.
		rig.press(buttons::DOWN);
		open_from_tools(&mut rig, 3);
		rig.press(buttons::CROSS);
		assert_eq!(rig.ui.screen(), Screen::Dialog);
		rig.set(|s| s.copies = Arc::new(vec![copy(7, "Saves", CopyState::Running)]));
		assert_ne!(rig.ui.screen(), Screen::Dialog);
	}
}

/// The other device started it: this console says so, and may only give it up.
#[test]
fn the_other_devices_question_is_only_shown() {
	let mut st = hosting_state();
	st.copies = Arc::new(vec![asks(7, "Saves", false, false)]);
	let mut rig = Rig::checked(st);
	rig.wait(1000);
	assert_eq!(rig.ui.screen(), Screen::Home, "nothing to answer");
	rig.press(buttons::DOWN);
	open_from_tools(&mut rig, 3);
	rig.press(buttons::CROSS);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![], "cancel asks first");
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	assert_eq!(rig.take(), vec![Action::Copy { key: 7, what: CopyAction::Cancel }]);
}

/// Over a stream the buttons belong to the game: a note says it, and the menu's Files row has the question.
#[test]
fn a_question_does_not_take_the_controller_from_a_stream() {
	let mut st = busy_state();
	st.client = ClientState::Streaming(StreamStats::default());
	let mut rig = Rig::new(st);
	rig.wait(12_000);
	assert_eq!(rig.ui.mode(), ViewMode::StreamOnly);
	rig.set(|s| s.copies = Arc::new(vec![FileCopy { hosting: false, ..asks(7, "Saves", true, true) }]));
	assert_eq!((rig.ui.screen(), rig.ui.mode()), (Screen::Stream, ViewMode::StreamWithOverlay));
	rig.wait(12_000);
	assert_eq!(rig.ui.mode(), ViewMode::StreamOnly);
}

/// A device's copy that could not begin here (no drive, no such folder): nothing of it is on this console, so "Continue"
/// would do nothing here. The row says where it goes on.
#[test]
fn a_copy_that_could_not_begin_goes_on_at_the_other_device() {
	use CopyReason::*;
	for reason in [NoDrive, NoFolder, ReadOnly, Connection] {
		let c = FileCopy { folder: String::new(), ..copy(7, "Big Game", CopyState::Paused(reason)) };
		let text = copy_notice(Language::English, &c).unwrap();
		assert!(!text.ends_with("then continue.") && !text.contains("goes on"), "{text}");
		let mut st = hosting_state();
		st.copies = Arc::new(vec![c.clone()]);
		let mut rig = Rig::checked(st);
		rig.press(buttons::DOWN);
		open_from_tools(&mut rig, 3);
		rig.press(buttons::CROSS);
		rig.press(buttons::CROSS);
		assert_eq!((rig.ui.screen(), rig.take()), (Screen::Dialog, vec![]), "its only row is Cancel, which asks");
		// One that began can go on from here, and so can this console's own.
		for c in [FileCopy { folder: "/mnt/usb0".into(), ..c.clone() }, FileCopy { hosting: false, ..c.clone() }, FileCopy { outgoing: true, ..c }] {
			rig.press(buttons::CIRCLE);
			rig.set(|s| s.copies = Arc::new(vec![c.clone()]));
			rig.press(buttons::CROSS);
			rig.press(buttons::CROSS);
			assert_eq!(rig.take(), vec![Action::Copy { key: 7, what: CopyAction::Resume }]);
			rig.press(buttons::CROSS);
		}
	}
}

/// The notifications of the console, when the app is not on screen.
#[test]
fn a_question_is_news_only_where_it_is_asked() {
	let text = |c: &FileCopy| copy_notice(Language::English, c);
	assert!(text(&asks(1, "Saves", true, true)).is_some_and(|t| t.contains("on the other device") && t.contains("Choose")));
	assert!(text(&asks(1, "Saves", false, true)).is_some_and(|t| t.contains("on this PS5")));
	assert_eq!(text(&asks(1, "Saves", false, false)), None);
}

/// Every line of the list exists in Turkish (the tables' own test holds the other languages to it).
#[test]
fn every_state_is_translated() {
	i18n_record_misses();
	let mut st = hosting_state();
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
	let not_begun = |reason| FileCopy { folder: String::new(), ..copy(899, "Copy n", CopyState::Paused(reason)) };
	for q in [not_begun(CopyReason::NoDrive), not_begun(CopyReason::Connection), asks(900, "Copy q", true, true), asks(901, "Copy q", false, true), asks(902, "Copy q", false, false)] {
		rig.set(|s| s.copies = Arc::new(vec![q.clone()]));
		rig.press(buttons::CROSS);
		assert_eq!(rig.ui.screen(), Screen::Dialog);
		rig.press(buttons::CIRCLE);
	}
	for trouble in [RelayTrouble::Throttled, RelayTrouble::Full] {
		rig.set(|s| s.client = ClientState::Failed { reason: trouble.text().into() });
		assert_eq!(rig.ui.screen(), Screen::Failed);
		rig.press(buttons::CIRCLE);
		rig.set(|s| s.client = ClientState::Idle);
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
