//! Render timings on this machine, single thread.
//!
//! `cargo run -p pulsar-console-ui --example bench --release`

#[path = "../tests/support/mod.rs"]
mod support;

use std::time::Instant;

use pulsar_console_ui::*;
use support::*;

struct Stat {
	n: u32,
	total_ms: f64,
	max_ms: f64,
	area: u64,
	rects: u64,
}

impl Stat {
	fn new() -> Stat {
		Stat {
			n: 0,
			total_ms: 0.0,
			max_ms: 0.0,
			area: 0,
			rects: 0,
		}
	}

	fn add(&mut self, ms: f64, rects: &[Rect]) {
		self.n += 1;
		self.total_ms += ms;
		self.max_ms = self.max_ms.max(ms);
		self.area += rects.iter().map(|r| r.w as u64 * r.h as u64).sum::<u64>();
		self.rects += rects.len() as u64;
	}

	fn print(&self, name: &str) {
		let n = self.n.max(1) as f64;
		let screen = (WIDTH * HEIGHT) as f64;
		println!(
			"{name:<44} avg {:>7.3} ms   max {:>7.3} ms   {:>5.1} % of the screen in {:.1} rects   ({} frames)",
			self.total_ms / n,
			self.max_ms,
			self.area as f64 / n / screen * 100.0,
			self.rects as f64 / n,
			self.n
		);
	}
}

/// Times one render of the rig's UI.
fn render(rig: &mut Rig, stat: &mut Stat) {
	let t = Instant::now();
	let rects = rig.ui.render(&mut rig.fb, rig.now);
	stat.add(t.elapsed().as_secs_f64() * 1000.0, &rects);
}

fn full_redraw(rig: &mut Rig, name: &str) {
	let mut stat = Stat::new();
	for _ in 0..200 {
		rig.ui.invalidate();
		render(rig, &mut stat);
	}
	stat.print(name);
}

/// Feeds one input sample and times the render that follows, until the UI is idle again.
fn animate(rig: &mut Rig, first: u32, stat: &mut Stat) {
	rig.now += FRAME_MS;
	rig.ui.input(&pad(first), rig.now);
	render(rig, stat);
	let mut guard = 0;
	while rig.ui.animating() && guard < 120 {
		rig.now += FRAME_MS;
		rig.ui.input(&pad(0), rig.now);
		render(rig, stat);
		guard += 1;
	}
}

fn main() {
	let t = Instant::now();
	let mut rig = Rig::new(busy_state());
	println!(
		"first frame (fonts, background, glyphs)      {:>7.3} ms",
		t.elapsed().as_secs_f64() * 1000.0
	);
	rig.press(buttons::RIGHT);

	full_redraw(&mut rig, "full redraw: home");

	let mut stat = Stat::new();
	for i in 0..60 {
		animate(
			&mut rig,
			if i % 2 == 0 {
				buttons::RIGHT
			} else {
				buttons::LEFT
			},
			&mut stat,
		);
	}
	stat.print("focus move: home, card to card");

	let mut stat = Stat::new();
	for i in 0..40 {
		animate(
			&mut rig,
			if i % 2 == 0 {
				buttons::DOWN
			} else {
				buttons::UP
			},
			&mut stat,
		);
	}
	stat.print("focus move: home, row to row");

	let mut stat = Stat::new();
	for _ in 0..500 {
		rig.now += FRAME_MS;
		rig.ui.input(&pad(0), rig.now);
		render(&mut rig, &mut stat);
	}
	stat.print("idle frame (nothing changed)");

	// Settings.
	rig.press(buttons::DOWN);
	rig.press(buttons::RIGHT);
	rig.press(buttons::CROSS);
	full_redraw(&mut rig, "full redraw: settings");
	let mut stat = Stat::new();
	for i in 0..60 {
		animate(
			&mut rig,
			if i % 2 == 0 {
				buttons::DOWN
			} else {
				buttons::UP
			},
			&mut stat,
		);
	}
	stat.print("focus move: settings, row to row");
	let mut stat = Stat::new();
	for i in 0..60 {
		animate(
			&mut rig,
			if i % 2 == 0 {
				buttons::RIGHT
			} else {
				buttons::LEFT
			},
			&mut stat,
		);
	}
	stat.print("value change: settings, left / right");
	rig.press(buttons::CIRCLE);

	// Enter ID and the keyboard.
	rig.press(buttons::UP);
	for _ in 0..6 {
		rig.press(buttons::LEFT);
	}
	rig.press(buttons::CROSS);
	full_redraw(&mut rig, "full redraw: enter ID");
	let mut stat = Stat::new();
	for i in 0..60 {
		animate(
			&mut rig,
			if i % 2 == 0 {
				buttons::CROSS
			} else {
				buttons::SQUARE
			},
			&mut stat,
		);
	}
	stat.print("type / delete a digit");
	rig.type_digits("381927460");
	rig.press(buttons::TRIANGLE);
	let mut stat = Stat::new();
	for _ in 0..300 {
		rig.now += FRAME_MS;
		rig.ui.input(&pad(0), rig.now);
		render(&mut rig, &mut stat);
	}
	stat.print("spinner frame: connecting");
	full_redraw(&mut rig, "full redraw: connecting");
	rig.set(|st| {
		st.client = ClientState::NeedPassword {
			id: String::from("381927460"),
			wrong: false,
		}
	});
	full_redraw(&mut rig, "full redraw: keyboard");
	let mut stat = Stat::new();
	for i in 0..60 {
		animate(
			&mut rig,
			if i % 2 == 0 {
				buttons::RIGHT
			} else {
				buttons::LEFT
			},
			&mut stat,
		);
	}
	stat.print("focus move: keyboard, key to key");

	// Streaming.
	rig.set(|st| st.client = ClientState::Streaming(stats()));
	for _ in 0..70 {
		rig.frame(&pad(buttons::OPTIONS));
	}
	rig.wait(320);
	full_redraw(&mut rig, "full redraw: in-stream menu (overlay)");
	let mut stat = Stat::new();
	for i in 0..60 {
		animate(
			&mut rig,
			if i % 2 == 0 {
				buttons::DOWN
			} else {
				buttons::UP
			},
			&mut stat,
		);
	}
	stat.print("focus move: in-stream menu");
	rig.press(buttons::CROSS);
	rig.press(buttons::CIRCLE);
	let mut stat = Stat::new();
	for i in 0..200u32 {
		let mut v = stats();
		v.kbps = 20_000 + i * 37;
		v.rtt_ms = 4 + i % 3;
		rig.state.client = ClientState::Streaming(v);
		rig.ui.set_state(&rig.state);
		rig.now += FRAME_MS;
		rig.ui.input(&pad(0), rig.now);
		render(&mut rig, &mut stat);
	}
	stat.print("stats strip update (overlay)");
}
