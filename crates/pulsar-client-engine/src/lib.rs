//! Pulsar client engine — a portable, headless Pulsar client.
//!
//! "Engine + decoder + UI = a client": the engine connects to a host by its 9-digit ID
//! through the relay (or by address), authenticates (unattended, password over PAKE, 2FA),
//! asks what the host can stream, requests the stream, and then keeps it healthy the way the
//! Pulsar desktop and mobile clients do — pulsar-core's repair loop (reorder wait, NACK, FEC
//! decode, write-off), reference-frame invalidation, paced keyframe requests, RTT from the
//! keepalives, and the adaptive bitrate controller. What comes out are complete video access
//! units (Annex-B) and Opus packets in play order; what goes in are input events.
//!
//! ```no_run
//! # async fn demo() -> Result<(), pulsar_client_engine::ClientError> {
//! use pulsar_client_engine::{ChannelSink, Client, ClientConfig, ConnectParams, Target};
//! let (sink, media) = ChannelSink::new(120, 200);
//! let params = ConnectParams::new(Target::parse("123 456 789").unwrap());
//! let client = Client::connect(&ClientConfig::default(), params, Box::new(sink)).await?;
//! while client.is_running() {
//!     if let Some(frame) = media.pop_video(std::time::Duration::from_millis(100)) {
//!         // hand frame.data to the decoder
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! The C API (`ffi.rs`, `include/pulsar_client.h`) wraps exactly this.
//!
//! Nothing here is platform specific: no C library, no OS API beyond what pulsar-core uses.

mod engine;
pub mod ffi;
mod sink;
mod types;

use std::sync::{Arc, Mutex};

use pulsar_core::service::{DataMsg, InputEvent};
use pulsar_core::SessionSender;
use tokio::sync::mpsc;

pub use engine::resolve_relay;
pub use sink::{ChannelSink, MediaQueue};
pub use types::{
	AudioFrame, ClientConfig, ClientError, ClientEvent, ConnectParams, ConnectProgress, Copies, EndReason, Restream, MediaSink, PasswordPrompt, SessionInfo, Stats,
	Target, VideoFrame, PROMPT_NEEDED, PROMPT_WRONG, STAGE_AUTHORIZING, STAGE_PREPARING, STAGE_REACHING,
};

/// Re-exported so an app needs no direct dependency for the types in the signatures.
pub use pulsar_core;
pub use pulsar_core::audio::{AudioQuality, ChannelLayout};
pub use pulsar_core::input::{button, GamepadKind, GamepadState};
pub use pulsar_rtp::Codec;

/// The input path to the host with its "Only watch" switch: while it is on nothing goes out, and turning it on
/// first lets go of what was held down (keys, mouse buttons, pads), so nothing stays pressed on the host. Turning it
/// off sends each pad's latest state at once, so a button held through the switch reaches the host without waiting
/// for a change.
struct InputGate {
	tx: mpsc::UnboundedSender<InputEvent>,
	watch: std::sync::atomic::AtomicBool,
	/// Also the lock that keeps a send and a switch apart.
	state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
	held: pulsar_core::input::held::HeldInput,
	/// While watching: each pad's latest state (`GamepadSlot` / `Ds5Input` by slot; the legacy `Gamepad` as
	/// `None`), sent when watching ends.
	pads: std::collections::BTreeMap<Option<u8>, InputEvent>,
}

impl InputGate {
	fn new(tx: mpsc::UnboundedSender<InputEvent>, watch: bool) -> Self {
		Self { tx, watch: std::sync::atomic::AtomicBool::new(watch), state: Mutex::new(GateState::default()) }
	}

	fn send(&self, event: InputEvent) {
		let mut st = self.state.lock().unwrap();
		if self.watch.load(std::sync::atomic::Ordering::SeqCst) {
			match event {
				InputEvent::GamepadSlot { slot, .. } | InputEvent::Ds5Input { slot, .. } => {
					st.pads.insert(Some(slot), event);
				}
				InputEvent::Gamepad(_) => {
					st.pads.insert(None, event);
				}
				InputEvent::GamepadDisconnect { slot } => {
					st.pads.remove(&Some(slot));
				}
				_ => {}
			}
			return;
		}
		st.held.observe(&event);
		let _ = self.tx.send(event);
	}

	fn set_watch(&self, on: bool) {
		let mut st = self.state.lock().unwrap();
		if self.watch.swap(on, std::sync::atomic::Ordering::SeqCst) == on {
			return;
		}
		if on {
			st.pads.clear();
			for ev in st.held.release() {
				let _ = self.tx.send(ev);
			}
		} else {
			for ev in std::mem::take(&mut st.pads).into_values() {
				st.held.observe(&ev);
				let _ = self.tx.send(ev);
			}
		}
	}

	fn watching(&self) -> bool {
		self.watch.load(std::sync::atomic::Ordering::SeqCst)
	}
}

/// A running session with a host.
pub struct Client {
	info: SessionInfo,
	cmds: mpsc::UnboundedSender<engine::Cmd>,
	input: InputGate,
	sender: SessionSender,
	stats: Arc<Mutex<Stats>>,
	task: Option<tokio::task::JoinHandle<()>>,
}

impl Client {
	/// Reach the host, authenticate, query its capabilities and request the stream. Media and
	/// events then arrive at `sink` from the engine's receive task until the session ends
	/// (`ClientEvent::Ended` is the last thing a sink sees). Must be called inside a tokio
	/// runtime; the session lives on that runtime.
	pub async fn connect(config: &ClientConfig, params: ConnectParams, sink: Box<dyn MediaSink>) -> Result<Client, ClientError> {
		let watch = params.watch_only;
		let c = engine::connect(config, params, sink).await?;
		Ok(Client { info: c.info, cmds: c.cmds, input: InputGate::new(c.input, watch), sender: c.sender, stats: c.stats, task: Some(c.task) })
	}

	/// The session as it was set up (codec, host capabilities, host key, …).
	pub fn info(&self) -> &SessionInfo {
		&self.info
	}

	/// Whether the session is still up.
	pub fn is_running(&self) -> bool {
		self.task.as_ref().is_some_and(|t| !t.is_finished())
	}

	/// A snapshot of the session's statistics.
	pub fn stats(&self) -> Stats {
		self.stats.lock().unwrap().clone()
	}

	/// Queue one input event for the host. Never blocks. Events go out in order; the engine
	/// repeats each pad's last state about once a second (hosts hold the last state).
	///
	/// Send only what the host advertises (`info().host_caps.features`): mouse buttons 3 / 4
	/// need `mouse_x`, `Ds5Input` needs `ds5`, pen / touch / pinch / gesture their feature.
	///
	/// Dropped while "Only watch" is on ([`set_watch_only`](Self::set_watch_only)).
	pub fn send_input(&self, event: InputEvent) {
		self.input.send(event);
	}

	/// "Only watch" on (this session sends the host no input; what was held down is let go first: key and button
	/// ups, pads at rest) or off (each pad's latest state, a DualSense report too, goes out at once). A DualSense
	/// report (`InputEvent::Ds5Input`) is not released by itself: send one at rest before turning this on.
	pub fn set_watch_only(&self, on: bool) {
		self.input.set_watch(on);
	}

	/// Whether "Only watch" is on.
	pub fn watch_only(&self) -> bool {
		self.input.watching()
	}

	/// Queue a pad's state (`slot` 0-based, up to 4 pads). `kind` is the physical pad's family.
	pub fn send_gamepad(&self, slot: u8, kind: GamepadKind, state: GamepadState) {
		self.send_input(InputEvent::GamepadSlot { slot, kind, target: Default::default(), state });
	}

	/// A pad was unplugged.
	pub fn send_gamepad_disconnect(&self, slot: u8) {
		self.send_input(InputEvent::GamepadDisconnect { slot });
	}

	/// Queue a side-channel message for the host (clipboard, chat, …).
	pub fn send_data(&self, msg: DataMsg) {
		let _ = self.cmds.send(engine::Cmd::Data(msg));
	}

	/// The decoder lost its state (a decode error, a frame it had to skip, a full queue):
	/// frames are dropped until a keyframe, and one is requested (paced).
	pub fn request_keyframe(&self) {
		let _ = self.cmds.send(engine::Cmd::Keyframe);
	}

	/// New picture / sound settings on this session (the host restreams; no reconnect).
	pub fn restream(&self, r: Restream) {
		let _ = self.cmds.send(engine::Cmd::Restream(r));
	}

	/// Stream another of the host's displays (index as the host lists them) on this session.
	pub fn set_display(&self, idx: u32) {
		let _ = self.cmds.send(engine::Cmd::Display(idx));
	}

	/// Pin the video bitrate (kbit/s); 0 = hand it back to the adaptive controller.
	pub fn set_bitrate_kbps(&self, kbps: u32) {
		let _ = self.cmds.send(engine::Cmd::Bitrate(kbps));
	}

	/// A send-only handle to the session, for callers that speak pulsar-core's service API
	/// themselves (`service::send_data_via`, `send_input_via`).
	pub fn sender(&self) -> SessionSender {
		self.sender.clone()
	}

	/// Leave: the host is told (`Bye`) so it tears down at once. Waits for the session task.
	pub async fn disconnect(mut self) {
		let _ = self.cmds.send(engine::Cmd::Stop);
		if let Some(t) = self.task.take() {
			let _ = t.await;
		}
	}
}

impl Drop for Client {
	fn drop(&mut self) {
		// A dropped client still says goodbye; the task ends on its own.
		let _ = self.cmds.send(engine::Cmd::Stop);
	}
}

#[cfg(test)]
mod watch {
	use super::*;
	use pulsar_core::input::GamepadKind;

	#[test]
	fn only_watch_drops_input_and_releases_what_was_held() {
		let (tx, mut rx) = mpsc::unbounded_channel();
		let gate = InputGate::new(tx, false);
		let mut pad = GamepadState::default();
		pad.set(button::A, true);
		gate.send(InputEvent::Key { code: 30, down: true });
		gate.send(InputEvent::PointerButton { button: 0, down: true });
		gate.send(InputEvent::GamepadSlot { slot: 0, kind: GamepadKind::Ds5, target: Default::default(), state: pad });
		for _ in 0..3 {
			rx.try_recv().unwrap();
		}
		gate.set_watch(true);
		let released: Vec<InputEvent> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
		assert!(released.contains(&InputEvent::Key { code: 30, down: false }), "{released:?}");
		assert!(released.contains(&InputEvent::PointerButton { button: 0, down: false }), "{released:?}");
		assert!(released.iter().any(|e| matches!(e, InputEvent::GamepadSlot { slot: 0, state, .. } if *state == GamepadState::default())));
		// While watching nothing goes; a second "on" sends nothing again.
		gate.send(InputEvent::Key { code: 31, down: true });
		gate.set_watch(true);
		assert!(rx.try_recv().is_err());
		// Off: input flows again.
		gate.set_watch(false);
		assert!(rx.try_recv().is_err(), "no pad state was seen while watching");
		gate.send(InputEvent::Key { code: 32, down: true });
		assert_eq!(rx.try_recv().unwrap(), InputEvent::Key { code: 32, down: true });
	}

	#[test]
	fn watching_ends_with_each_pads_latest_state() {
		use pulsar_core::input::ds5::wire::Ds5Report;
		let (tx, mut rx) = mpsc::unbounded_channel();
		let gate = InputGate::new(tx, true);
		let mut pad = GamepadState::default();
		pad.set(button::A, true);
		let slot = |state| InputEvent::GamepadSlot { slot: 1, kind: GamepadKind::Ds5, target: Default::default(), state };
		gate.send(slot(GamepadState::default()));
		gate.send(slot(pad));
		let mut report = [0u8; 63];
		report[7] = 0x28;
		gate.send(InputEvent::Ds5Input { slot: 0, report: Ds5Report(report) });
		gate.send(InputEvent::GamepadSlot { slot: 2, kind: GamepadKind::Ds5, target: Default::default(), state: pad });
		gate.send(InputEvent::GamepadDisconnect { slot: 2 });
		gate.send(InputEvent::Key { code: 30, down: true });
		assert!(rx.try_recv().is_err());
		gate.set_watch(false);
		let sent: Vec<InputEvent> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
		assert_eq!(sent, vec![InputEvent::Ds5Input { slot: 0, report: Ds5Report(report) }, slot(pad)]);
		// What went out counts as held: watching again releases it.
		gate.set_watch(true);
		let released: Vec<InputEvent> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
		assert_eq!(released, vec![slot(GamepadState::default())]);
	}

	#[test]
	fn a_session_can_start_watching() {
		let (tx, mut rx) = mpsc::unbounded_channel();
		let gate = InputGate::new(tx, true);
		gate.send(InputEvent::Key { code: 30, down: true });
		assert!(rx.try_recv().is_err());
		assert!(gate.watching());
	}
}

#[cfg(test)]
mod pins {
	//! `pulsar-rtp` mirrors a few of pulsar-core's constants (it has no core dependency).
	#[test]
	fn rtp_constants_match_the_core() {
		use pulsar_core::service::media;
		assert_eq!(pulsar_rtp::RFI_RECOVERY_UUID, media::RFI_RECOVERY_UUID);
		assert_eq!(pulsar_rtp::reorder::MAX_DELAY_CAP_MS, pulsar_core::adapt::repair::RENDERER_WAIT_MAX_MS);
		assert_eq!(pulsar_rtp::OPUS_PAYLOAD_TYPE, pulsar_core::audio::OPUS_PAYLOAD_TYPE);
	}
}
