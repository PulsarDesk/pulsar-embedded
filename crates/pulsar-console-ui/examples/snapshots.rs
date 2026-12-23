//! Writes one PNG per screen and state to `snapshots/` in the crate directory.
//!
//! `cargo run -p pulsar-console-ui --example snapshots --release`
//!
//! `--example snapshots --release -- tr` draws the screens in Turkish into `snapshots/tr/` (`ru`, `kk` the same),
//! and lists the texts that have no translation (`MISSING: ...`) at the end.
//!
//! The screens are reached the way a user reaches them: by controller input and by app
//! state changes. Overlay screens are blended over a synthetic picture that stands in for
//! the stream.

#[path = "../tests/support/mod.rs"]
mod support;

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

use pulsar_console_ui::*;
use support::*;

/// The language asked for on the command line (`tr`), else English.
fn language() -> Language {
	match std::env::args().nth(1).as_deref() {
		Some("tr") => Language::Turkish,
		Some("ru") => Language::Russian,
		Some("kk") => Language::Kazakh,
		_ => Language::English,
	}
}

fn out_dir() -> PathBuf {
	let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("snapshots");
	match language() {
		Language::Turkish => dir.join("tr"),
		Language::Russian => dir.join("ru"),
		Language::Kazakh => dir.join("kk"),
		_ => dir,
	}
}

/// `st` in the language of this run.
fn lang(mut st: AppState) -> AppState {
	st.settings.language = language();
	st
}

fn write_png(name: &str, rgb: &[u8]) {
	let path = out_dir().join(format!("{name}.png"));
	let file = File::create(&path).expect("create png");
	let mut enc = png::Encoder::new(BufWriter::new(file), WIDTH, HEIGHT);
	enc.set_color(png::ColorType::Rgb);
	enc.set_depth(png::BitDepth::Eight);
	let mut w = enc.write_header().expect("png header");
	w.write_image_data(rgb).expect("png data");
	println!("{}", path.display());
}

/// Files on their way, one in every kind of state.
fn copies() -> std::sync::Arc<Vec<FileCopy>> {
	let copy = |key, name: &str, state, bytes, total| FileCopy {
		key,
		name: name.to_string(),
		peer: String::from("Alex\u{2019}s Laptop"),
		folder: String::from(if key == 1 { "/data/homebrew" } else { "/data/pulsar-ps5/received" }),
		hosting: true,
		state,
		bytes,
		bytes_total: Some(total),
		files: 9_120,
		files_total: Some(48_211),
		bytes_per_s: if state == CopyState::Running { 41_300_000 } else { 0 },
		can_pause: true,
		..FileCopy::default()
	};
	std::sync::Arc::new(vec![
		copy(1, "Elden Ring", CopyState::Running, 37_400_000_000, 98_300_000_000),
		copy(2, "Screenshots", CopyState::Waiting, 0, 740_000_000),
		copy(3, "The Witcher 3 Wild Hunt Complete Edition with all the extra content", CopyState::Paused(CopyReason::NoSpace), 21_000_000_000, 64_000_000_000),
		FileCopy { folder: String::from("/mnt/usb0/PS5 games/homebrew/a folder deep down in it"), ..copy(8, "Horizon", CopyState::Paused(CopyReason::NoDrive), 21_000_000_000, 64_000_000_000) },
		copy(4, "Saves", CopyState::Paused(CopyReason::Connection), 1_200_000, 5_600_000),
		FileCopy { left_out: 3, ..copy(5, "Mods", CopyState::Done, 2_300_000_000, 2_300_000_000) },
		FileCopy { outgoing: true, folder: String::new(), ..copy(6, "Videos", CopyState::Failed(CopyReason::Gone), 0, 1) },
		copy(7, "Notes.txt", CopyState::Done, 4_000, 4_000),
	])
}

/// A stand-in for the stream: sky, sun, hills and a road.
fn picture() -> Vec<u8> {
	let (w, h) = (WIDTH as usize, HEIGHT as usize);
	let mut out = vec![0u8; w * h * 3];
	for y in 0..h {
		for x in 0..w {
			let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
			let mut c = [70.0 + 120.0 * fy, 130.0 + 70.0 * fy, 230.0 - 60.0 * fy];
			let (dx, dy) = (fx - 0.3, (fy - 0.32) * 0.5625);
			let d = (dx * dx + dy * dy).sqrt();
			if d < 0.06 {
				c = [255.0, 244.0, 200.0];
			} else {
				let g = (0.25 - d).max(0.0) * 2.4;
				c = [c[0] + 160.0 * g, c[1] + 120.0 * g, c[2] + 20.0 * g];
			}
			let far = 0.52 + 0.06 * (fx * 9.0).sin() + 0.03 * (fx * 23.0 + 1.0).sin();
			let near = 0.66 + 0.05 * (fx * 5.0 + 2.0).sin() + 0.02 * (fx * 31.0).sin();
			if fy > far {
				c = [60.0, 96.0, 120.0];
			}
			if fy > near {
				c = [44.0, 110.0, 70.0];
				let stripe = ((fx * 60.0 + fy * 40.0).sin() * 8.0).round();
				c = [c[0] + stripe, c[1] + stripe, c[2] + stripe];
			}
			let road = ((fx - 0.5).abs() - (fy - 0.6) * 0.8).min(0.0);
			if fy > 0.7 && road < 0.0 {
				c = [58.0, 58.0, 66.0];
				if (fx - 0.5).abs() < 0.006 * (1.0 + (fy - 0.7) * 8.0)
					&& ((fy * 30.0) as i32) % 2 == 0
				{
					c = [230.0, 220.0, 150.0];
				}
			}
			let i = (y * w + x) * 3;
			out[i] = c[0].clamp(0.0, 255.0) as u8;
			out[i + 1] = c[1].clamp(0.0, 255.0) as u8;
			out[i + 2] = c[2].clamp(0.0, 255.0) as u8;
		}
	}
	out
}

struct Shots {
	picture: Vec<u8>,
	count: usize,
}

impl Shots {
	/// Saves what the caller would show now.
	fn shot(&mut self, rig: &mut Rig, name: &str) {
		// A full redraw of the same state must give the same picture as the incremental one.
		let before = rig.fb.clone();
		let mode = rig.ui.mode();
		let mut rgb = vec![0u8; (WIDTH * HEIGHT * 3) as usize];
		match mode {
			ViewMode::Ui => {
				let (dst, src) = (rgb.as_chunks_mut::<3>().0, rig.fb.as_chunks::<4>().0);
				for (d, s) in dst.iter_mut().zip(src) {
					d.copy_from_slice(&s[..3]);
					assert_eq!(
						s[3], 255,
						"{name}: the opaque UI must have alpha 255 everywhere"
					);
				}
			}
			ViewMode::StreamWithOverlay => {
				let (dst, src) = (rgb.as_chunks_mut::<3>().0, rig.fb.as_chunks::<4>().0);
				let pic = self.picture.as_chunks::<3>().0;
				for ((d, s), p) in dst.iter_mut().zip(src).zip(pic) {
					let a = s[3] as u32;
					for k in 0..3 {
						d[k] = ((s[k] as u32 * a + p[k] as u32 * (255 - a) + 127) / 255) as u8;
					}
				}
			}
			ViewMode::StreamOnly => rgb.copy_from_slice(&self.picture),
		}
		if mode != ViewMode::StreamOnly {
			rig.ui.invalidate();
			rig.ui.render(&mut rig.fb, rig.now);
			assert!(
				before == rig.fb,
				"{name}: incremental and full redraw differ"
			);
		}
		self.count += 1;
		write_png(&format!("{:02}_{name}", self.count), &rgb);
	}
}

fn main() {
	std::fs::create_dir_all(out_dir()).expect("snapshot dir");
	// Old files would survive a renumbering.
	for e in std::fs::read_dir(out_dir()).expect("read dir").flatten() {
		if e.path().extension().is_some_and(|x| x == "png") {
			let _ = std::fs::remove_file(e.path());
		}
	}
	let mut s = Shots {
		picture: picture(),
		count: 0,
	};
	i18n_record_misses();

	// Every settings row once (each shows its help), with an update offered and the local relay on.
	let mut rig = Rig::new(lang(busy_state()));
	rig.set(|st| {
		st.update = UpdateState::Available { version: String::from("0.2.0"), notes: vec![String::from("x")], size_bytes: 1 };
		st.local_relay = LocalRelay::On(String::from("192.168.1.20:21116"));
	});
	rig.press(buttons::CIRCLE);
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	for _ in 0..8 {
		for _ in 0..12 {
			rig.press(buttons::DOWN);
		}
		for _ in 0..12 {
			rig.press(buttons::UP);
		}
		rig.press(buttons::R1);
	}

	// The launch splash, as the waves go out.
	let mut rig = Rig::new(lang(busy_state()));
	rig.ui.show_splash();
	rig.wait(700);
	s.shot(&mut rig, "splash");
	rig.wait(2000);

	// Home, nothing saved, hosting off.
	let mut rig = Rig::new(lang(empty_state()));
	s.shot(&mut rig, "home_empty");
	rig.press(buttons::DOWN);
	s.shot(&mut rig, "home_empty_host_focus");
	rig.set(|st| st.host = HostState::Starting);
	s.shot(&mut rig, "home_host_starting");
	rig.set(|st| {
		st.host = HostState::Failed(String::from(
			"The relay did not answer. Check the network connection of this PS5.",
		))
	});
	s.shot(&mut rig, "home_host_failed");

	// Home with hosts, hosting ready; the user's picture and the TV's 120 Hz in the header.
	let mut st = lang(busy_state());
	st.refresh_hz = 120;
	st.output_lines = 2160;
	st.user_avatar = Some(Avatar::new(4, (0..64u32).map(|i| [200u8, 90, 40, 255][(i % 4) as usize].wrapping_add((i * 3) as u8)).collect()));
	let mut rig = Rig::new(st);
	// The Split screen button left of the console's name, and its layout picker.
	{
		let mut rig = Rig::new(lang(busy_state()));
		rig.press(buttons::UP);
		rig.press(buttons::LEFT);
		s.shot(&mut rig, "home_split_button");
		rig.press(buttons::CROSS);
		rig.press(buttons::RIGHT);
		s.shot(&mut rig, "split_layout");
		// Two by two: the set-up, one screen playing, one connecting, two to choose; three controllers.
		rig.press(buttons::RIGHT);
		rig.press(buttons::CROSS);
		rig.set(|st| {
			st.client = ClientState::Streaming(stats());
			st.split = SplitInfo {
				layout: 3,
				panes: vec![
					SplitPaneInfo { id: String::from("214365870"), state: String::new(), live: true, password: None, stats: None },
					SplitPaneInfo { id: String::from("381927460"), state: String::from("Connecting"), live: false, password: None, stats: None },
					SplitPaneInfo::default(),
					SplitPaneInfo::default(),
				],
				players: vec![(0, 0), (1, 0), (2, 1)],
				flash: vec![1],
			};
		});
		rig.press(buttons::RIGHT);
		s.shot(&mut rig, "split_setup");
		// Cross on screen 2: the home screen's Connect row picks its device.
		rig.press(buttons::CROSS);
		rig.press(buttons::RIGHT);
		s.shot(&mut rig, "split_pick");
		// The device picked: screen 2's connecting view (as the first screen's), then back to the set-up.
		rig.press(buttons::CROSS);
		s.shot(&mut rig, "split_connecting");
		rig.press(buttons::CIRCLE);
	}
	rig.press(buttons::RIGHT);
	s.shot(&mut rig, "home_hosts");
	// Search: its keyboard says what to type.
	rig.press(buttons::TRIANGLE);
	s.shot(&mut rig, "search_keyboard");
	rig.press(buttons::CIRCLE);
	// The focus ring half way between two cards.
	rig.frame(&pad(buttons::RIGHT));
	rig.frame(&pad(0));
	rig.frame(&pad(0));
	rig.frame(&pad(0));
	s.shot(&mut rig, "home_focus_gliding");
	rig.wait(320);
	for _ in 0..3 {
		rig.press(buttons::RIGHT);
	}
	s.shot(&mut rig, "home_scrolled");
	rig.press(buttons::DOWN);
	s.shot(&mut rig, "home_settings_focus");
	rig.press(buttons::LEFT);
	s.shot(&mut rig, "home_host_ready");
	rig.set(|st| {
		if let HostState::Running { session, .. } = &mut st.host {
			*session = Some(HostSession {
				id: 1,
				peer: String::from("Alex\u{2019}s Laptop"),
				codec: String::from("HEVC"),
				width: 3840,
				height: 2160,
				fps: 60,
				kbps: 42_300,
				view_only: false,
				blocked: false,
				watchers: 0,
				watching: Vec::new(),
				rtt_ms: 6,
			});
		}
	});
	s.shot(&mut rig, "home_host_streaming");
	rig.set(|st| st.host_chat = vec![ChatLine { mine: false, text: String::from("Can you start the game?") }]);
	s.shot(&mut rig, "home_host_message");
	rig.press(buttons::OPTIONS);
	s.shot(&mut rig, "dialog_host_tools");
	rig.press(buttons::CIRCLE);
	rig.set(|st| {
		st.host_chat.clear();
		st.received_dir = String::from("/data/pulsar-ps5/received");
		st.copies = copies();
	});
	s.shot(&mut rig, "home_host_copying");
	rig.press(buttons::OPTIONS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "copies");
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "copies_menu");
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "copies_cancel");
	rig.press(buttons::CIRCLE);
	rig.set(|st| {
		let ask = |key, outgoing, answer_here| FileCopy {
			key,
			name: String::from("Elden Ring saves"),
			peer: String::from("Alex\u{2019}s Laptop"),
			hosting: true,
			outgoing,
			question: Some(CopyQuestion { folders: vec![String::from("Elden Ring saves")], answer_here }),
			..FileCopy::default()
		};
		st.copies = std::sync::Arc::new(vec![ask(20, true, true), ask(21, false, false)]);
	});
	s.shot(&mut rig, "copies_waiting");
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "copies_question");
	rig.press(buttons::CIRCLE);
	rig.set(|st| st.copies = Default::default());
	s.shot(&mut rig, "copies_empty");
	rig.press(buttons::CIRCLE);
	rig.take();
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "dialog_stop_hosting");
	rig.press(buttons::CIRCLE);
	rig.set(|st| {
		if let HostState::Running {
			session, incoming, ..
		} = &mut st.host
		{
			*session = None;
			*incoming = Some(IncomingRequest { id: 1, peer: String::from("Gaming PC"), pair: false });
		}
	});
	s.shot(&mut rig, "dialog_incoming");
	rig.press(buttons::CIRCLE);
	rig.set(|st| {
		if let HostState::Running { incoming, .. } = &mut st.host {
			*incoming = None;
		}
	});

	// Host menu, rename, forget, exit.
	rig.press(buttons::UP);
	for _ in 0..4 {
		rig.press(buttons::LEFT);
	}
	rig.press(buttons::RIGHT);
	rig.press(buttons::OPTIONS);
	s.shot(&mut rig, "host_menu");
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "keyboard_rename");
	rig.press(buttons::CIRCLE);
	rig.press(buttons::OPTIONS);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "dialog_forget");
	rig.press(buttons::CIRCLE);
	rig.press(buttons::CIRCLE);
	rig.press(buttons::RIGHT);
	s.shot(&mut rig, "dialog_exit");
	// The switch: up to it, Cross ticks it.
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "dialog_exit_stop_hosting");
	rig.press(buttons::CIRCLE);

	// Enter ID.
	for _ in 0..4 {
		rig.press(buttons::LEFT);
	}
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "enter_id_empty");
	rig.type_digits("85854");
	rig.wait(320);
	s.shot(&mut rig, "enter_id_half");
	rig.press(buttons::TRIANGLE);
	s.shot(&mut rig, "enter_id_incomplete_notice");
	rig.type_digits("7154");
	rig.wait(320);
	s.shot(&mut rig, "enter_id_complete");
	rig.press(buttons::LEFT);
	rig.press(buttons::LEFT);
	rig.press(buttons::LEFT);
	s.shot(&mut rig, "enter_id_save_switch");
	rig.press(buttons::RIGHT);
	rig.press(buttons::TRIANGLE);
	rig.wait(500);
	rig.set(|st| st.connect_steps.reached = Some(false));
	s.shot(&mut rig, "connecting");
	rig.set(|st| {
		st.client = ClientState::WaitingApproval {
			id: String::from("381927460"),
		}
	});
	s.shot(&mut rig, "waiting_approval");
	rig.set(|st| {
		st.client = ClientState::NeedPassword {
			id: String::from("381927460"),
			wrong: false,
		}
	});
	s.shot(&mut rig, "password_empty");
	for (dx, dy) in [(0, 0), (2, 0), (0, 1), (3, 0), (0, 1)] {
		for _ in 0..dx {
			rig.tap(buttons::RIGHT);
		}
		for _ in 0..dy {
			rig.tap(buttons::DOWN);
		}
		rig.tap(buttons::CROSS);
	}
	rig.wait(320);
	s.shot(&mut rig, "password_typed");
	rig.press(buttons::L2);
	s.shot(&mut rig, "password_shift");
	rig.press(buttons::R2);
	rig.tap(buttons::CROSS);
	rig.wait(320);
	s.shot(&mut rig, "password_symbols");
	// Down to the function row (it lands on Done), one left to Show.
	for _ in 0..4 {
		rig.tap(buttons::DOWN);
	}
	rig.press(buttons::LEFT);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "password_shown");
	rig.press(buttons::TRIANGLE);
	s.shot(&mut rig, "password_checking");
	rig.set(|st| {
		st.client = ClientState::Connecting {
			id: String::from("381927460"),
		}
	});
	rig.set(|st| {
		st.client = ClientState::NeedPassword {
			id: String::from("381927460"),
			wrong: true,
		}
	});
	s.shot(&mut rig, "password_wrong");
	rig.set(|st| {
		st.client = ClientState::NeedPin {
			id: String::from("381927460"),
			wrong: false,
		}
	});
	rig.type_digits("4071");
	rig.wait(320);
	s.shot(&mut rig, "two_factor_code");
	rig.set(|st| {
		st.client = ClientState::Failed {
			reason: String::from("The host did not answer. It may be turned off, asleep, or not connected to the relay."),
		}
	});
	s.shot(&mut rig, "failed");
	rig.press(buttons::RIGHT);
	s.shot(&mut rig, "failed_back_focus");
	// A session of 12 min 30 s, then the host closes it.
	rig.set(|st| st.client = ClientState::Streaming(stats()));
	rig.now += 750_000;
	rig.frame(&pad(0));
	rig.set(|st| {
		st.client = ClientState::Ended {
			reason: String::from("The host closed the session."),
		}
	});
	s.shot(&mut rig, "ended");
	rig.press(buttons::CIRCLE);
	rig.set(|st| st.client = ClientState::Idle);
	rig.press(buttons::CIRCLE);

	// Settings.
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "settings_stream");
	rig.press(buttons::RIGHT);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::RIGHT);
	s.shot(&mut rig, "settings_bitrate");
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "settings_bitrate_picker");
	for _ in 0..12 {
		rig.tap(buttons::DOWN);
	}
	rig.wait(320);
	s.shot(&mut rig, "settings_bitrate_picker_scrolled");
	rig.press(buttons::CIRCLE);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "settings_toggle");
	rig.press(buttons::R1);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	s.shot(&mut rig, "settings_hosting");
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "keyboard_host_password");
	for _ in 0..6 {
		rig.tap(buttons::CROSS);
	}
	rig.press(buttons::TRIANGLE);
	s.shot(&mut rig, "settings_hosting_password_set");
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	rig.press(buttons::DOWN);
	s.shot(&mut rig, "settings_hosting_unattended");
	rig.press(buttons::R1);
	s.shot(&mut rig, "settings_network");
	rig.press(buttons::R1);
	s.shot(&mut rig, "settings_about");
	rig.press(buttons::UP);
	s.shot(&mut rig, "settings_tab_focus");
	rig.press(buttons::L1);
	rig.press(buttons::L1);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	s.shot(&mut rig, "settings_hosting_two_factor");
	rig.set(|st| {
		st.totp_setup = Some(TotpSetup {
			uri: String::from("otpauth://totp/Pulsar:Living%20Room%20PS5?secret=JBSWY3DPEHPK3PXP&issuer=Pulsar"),
			secret_grouped: String::from("JBSW Y3DP EHPK 3PXP"),
			error: None,
		})
	});
	s.shot(&mut rig, "two_factor_setup");
	rig.set(|st| st.totp_setup = None);
	rig.press(buttons::CIRCLE);

	// Streaming: nothing, the stats strip, the hold indicator, the menu.
	let mut rig = Rig::new(lang(busy_state()));
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	rig.set(|st| st.client = ClientState::Streaming(stats()));
	rig.wait(1000);
	s.shot(&mut rig, "stream_start_hint");
	rig.wait(8000);
	s.shot(&mut rig, "stream_only");
	// Options held for 0.65 s: the indicator is up, the menu is not yet.
	for _ in 0..40 {
		rig.frame(&pad(buttons::OPTIONS));
	}
	s.shot(&mut rig, "stream_hold_indicator");
	for _ in 0..30 {
		rig.frame(&pad(buttons::OPTIONS));
	}
	rig.wait(320);
	s.shot(&mut rig, "stream_menu");
	// The Settings page (the last button), a value changed there.
	for b in [buttons::DOWN, buttons::DOWN, buttons::RIGHT, buttons::RIGHT, buttons::CROSS] {
		rig.press(b);
	}
	s.shot(&mut rig, "stream_menu_settings");
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	s.shot(&mut rig, "stream_menu_settings_changed");
	// Further down: the page scrolls.
	for _ in 0..12 {
		rig.press(buttons::DOWN);
	}
	s.shot(&mut rig, "stream_menu_settings_scrolled");
	for _ in 0..13 {
		rig.press(buttons::UP);
	}
	// Back to the buttons; the Games page.
	rig.press(buttons::CIRCLE);
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "stream_menu_games");
	rig.press(buttons::CIRCLE);
	// Chat (top right) on the keyboard.
	rig.press(buttons::UP);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "stream_menu_chat_keyboard");
	rig.press(buttons::CIRCLE);
	rig.take();
	// Stats on (bottom left), then Disconnect (top left) focused.
	rig.press(buttons::DOWN);
	rig.press(buttons::DOWN);
	rig.press(buttons::LEFT);
	rig.press(buttons::LEFT);
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "stream_menu_stats_on");
	rig.press(buttons::UP);
	rig.press(buttons::UP);
	s.shot(&mut rig, "stream_menu_disconnect_focus");
	rig.press(buttons::CIRCLE);
	s.shot(&mut rig, "stream_stats_strip");
	// A chat message from the host: a toast over the stream.
	rig.set(|st| st.chat = vec![ChatLine { mine: false, text: String::from("Yemek hazır, 5 dakikaya gel") }]);
	rig.frame(&pad(0));
	s.shot(&mut rig, "stream_chat_toast");
	rig.set(|st| {
		let mut v = stats();
		v.relayed = true;
		v.kbps = 8_200;
		v.loss_pct = 2.4;
		v.rtt_ms = 48;
		st.client = ClientState::Streaming(v);
	});
	s.shot(&mut rig, "stream_stats_strip_relay");
	// Split screen, two by two: each screen's own numbers in its corner.
	rig.set(|st| {
		let pane = |id: &str, fps: f32, codec: &str, kbps: u32, rtt: u32| SplitPaneInfo {
			id: id.to_string(),
			state: String::new(),
			live: true,
			password: None,
			stats: Some(PaneStats { width: 960, height: 540, fps, codec: codec.to_string(), kbps, rtt_ms: rtt, loss_pct: 0.0 }),
		};
		st.settings.show_stats = true;
		st.split = SplitInfo {
			layout: 3,
			panes: vec![
				pane("214365870", 59.8, "HEVC", 7400, 4),
				pane("381927460", 60.0, "H.264", 9100, 6),
				SplitPaneInfo::default(),
				pane("735190248", 30.0, "HEVC", 3200, 38),
			],
			players: vec![(0, 0), (1, 1)],
			flash: Vec::new(),
		};
	});
	s.shot(&mut rig, "stream_split_stats");

	// Settings › About › Open source licences: the list in a modal, then a page further.
	let mut rig = Rig::new(lang(busy_state()));
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	for _ in 0..6 {
		rig.press(buttons::R1);
	}
	for _ in 0..3 {
		rig.press(buttons::DOWN);
	}
	s.shot(&mut rig, "settings_about_licences_row");
	rig.press(buttons::CROSS);
	s.shot(&mut rig, "settings_licences");
	rig.press(buttons::R1);
	s.shot(&mut rig, "settings_licences_page");
	println!("{} snapshots in {}", s.count, out_dir().display());
	if language() != Language::English {
		for m in i18n_misses() {
			println!("MISSING: {m:?}");
		}
	}
}
