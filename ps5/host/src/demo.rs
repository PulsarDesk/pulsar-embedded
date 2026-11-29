//! Bring-up for the title's terminal (on while `/data/pulsar-ps5/demo` holds `1`): a test picture on the UI
//! layer and, when `/data/pulsar-ps5/demo.h265` (or `.h264`) exists, that stream played to the title's decoder
//! at 60 fps with the overlay switched on and off. What the title reports back goes to the log.

use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use pulsar_rtp::annexb::{self, AccessUnitSplitter};
use pulsar_rtp::Codec;

use crate::protocol::{self, View};
use crate::sps;
use crate::terminal::{Current, Event, Terminal};

const W: usize = 1920;
const H: usize = 1080;

fn fill(fb: &mut [u8], x: usize, y: usize, w: usize, h: usize, rgba: [u8; 4]) {
	for row in y..(y + h).min(H) {
		for px in fb[row * W * 4 + x * 4..row * W * 4 + (x + w).min(W) * 4].chunks_exact_mut(4) {
			px.copy_from_slice(&rgba);
		}
	}
}

/// Colour bars, a grey ramp and a frame at the picture's edges: wrong tiling, colour order or geometry shows.
fn test_picture() -> Vec<u8> {
	let mut fb = vec![0u8; W * H * 4];
	fill(&mut fb, 0, 0, W, H, [12, 16, 28, 255]);
	let bars: [[u8; 4]; 8] = [[255, 255, 255, 255], [255, 255, 0, 255], [0, 255, 255, 255], [0, 255, 0, 255], [255, 0, 255, 255], [255, 0, 0, 255], [0, 0, 255, 255], [0, 0, 0, 255]];
	for (i, c) in bars.iter().enumerate() {
		fill(&mut fb, 160 + i * 200, 200, 200, 300, *c);
	}
	for i in 0..256 {
		fill(&mut fb, 160 + i * 6, 560, 6, 120, [i as u8, i as u8, i as u8, 255]);
	}
	for (x, y, w, h) in [(0, 0, W, 4), (0, H - 4, W, 4), (0, 0, 4, H), (W - 4, 0, 4, H)] {
		fill(&mut fb, x, y, w, h, [255, 96, 0, 255]);
	}
	fb
}

async fn session(terminal: Terminal) {
	let mut fb = test_picture();
	terminal.send(protocol::view(View::Ui));
	terminal.send(protocol::ui_rect(&fb, W * 4, 0, 0, W as u16, H as u16));
	// A box that moves: partial updates and the flip loop's pacing.
	let started = Instant::now();
	let mut x = 160usize;
	while started.elapsed() < Duration::from_secs(4) {
		fill(&mut fb, x, 760, 120, 120, [12, 16, 28, 255]);
		x = if x > 1600 { 160 } else { x + 12 };
		fill(&mut fb, x, 760, 120, 120, [96, 160, 255, 255]);
		let from = x.saturating_sub(12);
		terminal.send(protocol::ui_rect(&fb, W * 4, from as u16, 760, 132.min(W - from) as u16, 120));
		tokio::time::sleep(Duration::from_millis(33)).await;
	}
	let (path, codec) = if std::path::Path::new("/data/pulsar-ps5/demo-hdr.h265").exists() {
		("/data/pulsar-ps5/demo-hdr.h265", Codec::H265)
	} else if std::path::Path::new("/data/pulsar-ps5/demo10.h265").exists() {
		("/data/pulsar-ps5/demo10.h265", Codec::H265)
	} else if std::path::Path::new("/data/pulsar-ps5/demo.h265").exists() { ("/data/pulsar-ps5/demo.h265", Codec::H265) } else { ("/data/pulsar-ps5/demo.h264", Codec::H264) };
	let Ok(stream) = tokio::fs::read(path).await else {
		log!("demo: no demo stream, staying on the test picture");
		return;
	};
	let units = AccessUnitSplitter::split(codec, &stream);
	let Some(info) = units.first().and_then(|u| sps::stream_info(u, codec == Codec::H265)) else {
		log!("demo: {path} does not start with a sequence parameter set");
		return;
	};
	log!("demo: playing {path}: {} units, {info:?}", units.len());
	terminal.send(protocol::video_config(
		if info.hevc { 2 } else { 1 },
		info.profile,
		info.level,
		info.references + 1,
		(info.coded_width as u16, info.coded_height as u16),
		(info.visible_width as u16, info.visible_height as u16),
		60,
		info.bit_depth,
		path.ends_with("demo-hdr.h265"),
	));
	terminal.send(protocol::view(View::StreamOnly));
	// The overlay: a translucent panel on the right third of an otherwise transparent layer.
	let mut overlay = vec![0u8; W * H * 4];
	fill(&mut overlay, 1280, 0, 640, H, [10, 14, 24, 200]);
	fill(&mut overlay, 1320, 80, 560, 8, [255, 96, 0, 255]);
	let begin = Instant::now();
	let mut n = 0u64;
	let mut skipping = false;
	let mut overlay_on = false;
	loop {
		for unit in &units {
			let key = annexb::au_is_keyframe(codec, unit);
			// A title that falls behind gets nothing until the next keyframe.
			if terminal.room() < 8 {
				skipping = true;
			}
			if skipping && key {
				skipping = false;
			}
			if !skipping && !terminal.send(protocol::video_unit(n * 16_683, key, unit)) {
				return;
			}
			n += 1;
			let want_overlay = (n / 300) % 2 == 1;
			if want_overlay != overlay_on {
				overlay_on = want_overlay;
				if overlay_on {
					terminal.send(protocol::ui_rect(&overlay, W * 4, 0, 0, W as u16, H as u16));
				}
				terminal.send(protocol::view(if overlay_on { View::StreamWithOverlay } else { View::StreamOnly }));
			}
			tokio::time::sleep_until((begin + Duration::from_micros(n * 16_683)).into()).await;
		}
	}
}

/// Runs the demo for whichever title is connected and logs what it reports.
pub async fn run(current: Current, mut events: mpsc::Receiver<Event>) {
	let mut task: Option<JoinHandle<()>> = None;
	let (mut shown, mut decode_us, mut present_us, mut late, mut worst_decode) = (0u32, 0u64, 0u64, 0u32, 0u32);
	let mut buttons = 0u32;
	while let Some(event) = events.recv().await {
		match event {
			Event::Connected(_) => {
				if let Some(t) = task.take() {
					t.abort();
				}
				if let Some(terminal) = current.lock().unwrap().clone() {
					task = Some(tokio::spawn(session(terminal)));
				}
			}
			Event::Pad(pad) => {
				if pad.buttons != buttons {
					buttons = pad.buttons;
					log!("demo: pad {} buttons {:#x} sticks {},{} {},{} triggers {},{}", pad.index, pad.buttons, pad.lx, pad.ly, pad.rx, pad.ry, pad.l2, pad.r2);
				}
			}
			Event::FrameShown(f) => {
				shown += 1;
				decode_us += f.decode_us as u64;
				present_us += f.present_us as u64;
				late += f.late as u32;
				worst_decode = worst_decode.max(f.decode_us);
				if shown == 300 {
					log!("demo: 300 pictures shown: decode {:.2} ms avg ({:.2} worst), convert + flip {:.2} ms avg, {late} late, queue {}", decode_us as f64 / 300_000.0, worst_decode as f64 / 1000.0, present_us as f64 / 300_000.0, f.queue_len);
					(shown, decode_us, present_us, late, worst_decode) = (0, 0, 0, 0, 0);
				}
			}
			Event::NeedKeyframe(_) => log!("demo: the title asks for a keyframe"),
			Event::Key(..) | Event::Mouse { .. } | Event::Mic(..) | Event::Refresh(_) | Event::Output(..) | Event::Screen(..) | Event::Alive(_) => {}
			Event::Disconnected => {
				if let Some(t) = task.take() {
					t.abort();
				}
			}
		}
	}
}

/// Tells the title that is running to close (`/data/pulsar-ps5/demo` holds `exit`): the way to close the app from
/// a PC when nobody holds a controller. Returns once it was told, or after five seconds without a title; the
/// payload then goes on as usual.
pub async fn close_title(current: &Current, events: &mut mpsc::Receiver<Event>) {
	let wait = async {
		while let Some(event) = events.recv().await {
			if let Event::Connected(_) = event {
				if let Some(terminal) = current.lock().unwrap().clone() {
					log!("demo: telling the title to close");
					terminal.send(protocol::message(protocol::kind::EXIT, &[]));
					return;
				}
			}
		}
	};
	let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
}
