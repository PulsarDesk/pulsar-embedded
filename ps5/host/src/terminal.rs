//! The payload's end of the terminal protocol (docs/spec/terminal-protocol.md): the loopback listener, the one
//! title connected to it, and the quit message of a newer payload.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};

use crate::protocol::{self, kind, FrameShown, Hello, Pad};

/// What the title tells the payload.
#[derive(Debug)]
pub enum Event {
	Connected(Hello),
	Pad(Pad),
	/// A key of a USB keyboard on the console: HID usage, down.
	Key(u8, bool),
	/// The controller's microphone: sample rate, s16 mono samples.
	Mic(u32, Vec<i16>),
	/// A USB mouse on the console: movement, wheel notches (up positive), buttons now.
	Mouse { dx: i16, dy: i16, wheel: i16, buttons: u32 },
	FrameShown(FrameShown),
	/// The pane whose stream needs one (0 unless split screen).
	NeedKeyframe(u8),
	/// The TV output's refresh id now (3 = 59.94 Hz, 13 = 119.88 Hz).
	Refresh(u32),
	/// The title runs (in front); `true` while a system screen is over it.
	Alive(bool),
	/// The TV output's size (`display: output WxH, refresh id N`).
	Output(u32, u32, u32),
	/// The title's scan-out buffers (`display: screen WxH`).
	Screen(u32, u32),
	Disconnected,
}

/// The way to the connected title. Cloning is cheap; messages to a title that left go nowhere.
#[derive(Clone)]
pub struct Terminal {
	tx: mpsc::Sender<Vec<u8>>,
	/// Bytes queued and not yet written to the socket.
	queued: Arc<AtomicUsize>,
}

impl Terminal {
	/// Queues a message; `false` when the title is gone or reads too slowly (its queue is full).
	pub fn send(&self, message: Vec<u8>) -> bool {
		let len = message.len();
		self.queued.fetch_add(len, Ordering::Relaxed);
		let sent = self.tx.try_send(message).is_ok();
		if !sent {
			self.queued.fetch_sub(len, Ordering::Relaxed);
		}
		sent
	}

	/// Bytes waiting for the title to read them.
	pub fn backlog(&self) -> usize {
		self.queued.load(Ordering::Relaxed)
	}

	/// How many more messages the queue takes: video is dropped rather than queued behind a stalled title.
	pub fn room(&self) -> usize {
		self.tx.capacity()
	}
}

/// The title that is connected now, if any.
pub type Current = Arc<Mutex<Option<Terminal>>>;

/// Serves the loopback port until a quit message arrives. Events of the connected title go to `events`.
pub async fn serve(listener: TcpListener, current: Current, events: mpsc::Sender<Event>, quit: Arc<Notify>) {
	loop {
		let Ok((stream, _)) = listener.accept().await else { continue };
		let _ = stream.set_nodelay(true);
		let (current, events, quit) = (current.clone(), events.clone(), quit.clone());
		tokio::spawn(async move {
			connection(stream, current, events, quit).await;
		});
	}
}

async fn read_message(stream: &mut tokio::net::tcp::OwnedReadHalf, payload: &mut Vec<u8>) -> Option<u8> {
	let mut head = [0u8; protocol::HEADER];
	stream.read_exact(&mut head).await.ok()?;
	let (kind, len) = protocol::parse_header(&head);
	if len > protocol::MAX_PAYLOAD {
		return None;
	}
	payload.resize(len, 0);
	stream.read_exact(payload).await.ok()?;
	Some(kind)
}

async fn connection(stream: TcpStream, current: Current, events: mpsc::Sender<Event>, quit: Arc<Notify>) {
	let (mut reader, mut writer) = stream.into_split();
	let mut payload = Vec::new();
	// The first message says who this is.
	let first = tokio::time::timeout(Duration::from_secs(3), read_message(&mut reader, &mut payload)).await;
	match first {
		Ok(Some(kind::QUIT)) => {
			log!("terminal: asked to quit");
			quit.notify_waiters();
			quit.notify_one();
			return;
		}
		Ok(Some(kind::HELLO)) => {}
		_ => return,
	}
	let Some(hello) = Hello::parse(&payload) else { return };
	if should_replace(&hello) {
		// The title ships a newer payload: it starts that one, which asks this one to quit.
		log!(
			"terminal: the title ships build {} (protocol {}), this payload is build {} (protocol {}): asking it to start its own",
			hello.bundled_build,
			hello.version,
			protocol::BUILD_ID,
			protocol::VERSION
		);
		let _ = writer.write_all(&protocol::message(kind::REPLACE, &[])).await;
		return;
	}
	if hello.version != protocol::VERSION {
		log!("terminal: the title speaks version {}, this payload {}", hello.version, protocol::VERSION);
		let _ = writer.write_all(&protocol::message(kind::EXIT, &[])).await;
		return;
	}
	log!("terminal: title connected, {}x{}, refresh id {}, caps {:#x}", hello.width, hello.height, hello.refresh_id, hello.caps);
	// 256 messages: a second of video and audio. More than that waiting means the title is stuck.
	let (tx, mut rx) = mpsc::channel::<Vec<u8>>(256);
	let queued = Arc::new(AtomicUsize::new(0));
	let me = Terminal { tx, queued: queued.clone() };
	*current.lock().unwrap() = Some(me.clone());
	let _ = events.send(Event::Connected(hello)).await;
	let write = tokio::spawn(async move {
		while let Some(message) = rx.recv().await {
			let written = writer.write_all(&message).await;
			queued.fetch_sub(message.len(), Ordering::Relaxed);
			if written.is_err() {
				break;
			}
		}
	});
	loop {
		let Some(kind) = read_message(&mut reader, &mut payload).await else { break };
		let event = match kind {
			kind::PAD => Pad::parse(&payload).map(Event::Pad),
			kind::KEY if payload.len() >= 2 => Some(Event::Key(payload[0], payload[1] != 0)),
			kind::ALIVE if !payload.is_empty() => Some(Event::Alive(payload[0] != 0)),
			kind::MIC if payload.len() > 4 => {
				let rate = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
				Some(Event::Mic(rate, payload[4..].chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]])).collect()))
			}
			kind::MOUSE if payload.len() >= 12 => {
				let i16_at = |i: usize| i16::from_le_bytes([payload[i], payload[i + 1]]);
				Some(Event::Mouse {
					dx: i16_at(0),
					dy: i16_at(2),
					wheel: i16_at(4),
					buttons: u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]),
				})
			}
			kind::FRAME_SHOWN => FrameShown::parse(&payload).map(Event::FrameShown),
			kind::NEED_KEYFRAME => Some(Event::NeedKeyframe(payload.first().copied().unwrap_or(0))),
			kind::LOG => {
				let line = String::from_utf8_lossy(&payload);
				log!("title: {line}");
				// "display: output 3840x2160, refresh id 13": the TV's output and refresh rate.
				let output = line.strip_prefix("display: output ").and_then(|l| {
					let (size, rest) = l.split_once(',')?;
					let (w, h) = size.trim().split_once('x')?;
					let id = rest.rsplit_once("refresh id ")?.1.trim().parse().ok()?;
					Some(Event::Output(w.parse().ok()?, h.parse().ok()?, id))
				});
				// "display: screen 2560x1440": the size Pulsar draws at.
				let output = output.or_else(|| {
					let (w, h) = line.strip_prefix("display: screen ")?.trim().split_once('x')?;
					Some(Event::Screen(w.parse().ok()?, h.parse().ok()?))
				});
				// "display: ... refresh id 13": the TV's refresh rate changed.
				output.or_else(|| line.strip_prefix("display:")
					.and_then(|l| l.rsplit_once("refresh id "))
					.and_then(|(_, n)| n.trim().parse().ok())
					.map(Event::Refresh))
			}
			kind::BYE => break,
			_ => None,
		};
		if let Some(e) = event {
			if events.send(e).await.is_err() {
				break;
			}
		}
	}
	// Only if this connection is still the current one (a newer title may have replaced it).
	{
		let mut cur = current.lock().unwrap();
		if cur.as_ref().is_some_and(|t| t.tx.same_channel(&me.tx)) {
			*cur = None;
		}
	}
	write.abort();
	log!("terminal: title gone");
	let _ = events.send(Event::Disconnected).await;
}

/// The title ships a newer payload than this one (a newer build, or the same build id with another
/// protocol). An older title (no build id) or an older bundled payload never replaces this one:
/// a payload sent by hand stays.
fn should_replace(hello: &Hello) -> bool {
	hello.bundled_build > protocol::BUILD_ID || (hello.bundled_build != 0 && hello.bundled_build == protocol::BUILD_ID && hello.version != protocol::VERSION)
}

#[cfg(test)]
mod build_tests {
	use super::*;

	fn hello(version: u32, bundled_build: u64) -> Hello {
		Hello { version, width: 1920, height: 1080, refresh_id: 3, caps: 0, bundled_build, language: None }
	}

	#[test]
	fn only_a_newer_bundled_payload_replaces_the_running_one() {
		let me = protocol::BUILD_ID;
		assert!(should_replace(&hello(protocol::VERSION, me + 1)));
		assert!(!should_replace(&hello(protocol::VERSION, me)));
		assert!(!should_replace(&hello(protocol::VERSION, 0)), "an older title says nothing");
		if me > 0 {
			assert!(!should_replace(&hello(protocol::VERSION, me - 1)), "a payload sent by hand stays");
		}
	}

	#[test]
	fn the_hello_carries_the_bundled_build() {
		let mut p = vec![0u8; 24];
		p[0..4].copy_from_slice(&1u32.to_le_bytes());
		p[16..24].copy_from_slice(&0x65a1_b2c3u64.to_le_bytes());
		assert_eq!(Hello::parse(&p).unwrap().bundled_build, 0x65a1_b2c3);
		assert_eq!(Hello::parse(&p[..16]).unwrap().bundled_build, 0);
	}
}
