//! The UI state machine: what is on screen, what the pad does, and the frame loop.

use crate::entry::EntryState;
use crate::gfx::{clamp01, round_i, R, SH, SW};
use crate::home::HomeState;
use crate::i18n::{tr, trf};
use crate::keyboard::{KbPurpose, KbResult, Keyboard};
use crate::modal::{DialogKind, Modal};
use crate::pad::{Ev, PadTracker};
use crate::scene::{self, Scene};
use crate::settings::SettingsView;
use crate::stream::StreamUi;
use crate::text::{Face, Fonts};
use crate::theme::*;
use crate::types::*;
use crate::widgets;

/// Screens the user moves between on their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
	Home,
	EnterId,
	Settings,
	Split,
}

/// The connection attempt the UI started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
	pub id: String,
	pub save: bool,
}

/// An action was sent and the app has not reacted yet; the UI shows the expected next
/// state meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pending {
	Connect,
	Password,
	Pin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
	Connecting,
	/// Password or code sent, waiting for the verdict.
	Checking,
	Waiting,
	Failed(String),
	Ended(String),
}

/// What the client state puts in front of the browsing screens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum View {
	Browse,
	Status(Status),
	Password,
	Pin,
	Stream,
}

#[derive(Default)]
pub(crate) struct Flow {
	pub target: Option<Target>,
	pub pending: Option<Pending>,
	/// Client state when the pending action was sent.
	pub snapshot: ClientState,
	/// Ended / Failed was dismissed.
	pub acked: bool,
	/// The user cancelled; the attempt is hidden until the app leaves it.
	pub cancelling: bool,
	/// The user asked for the disconnect, so no "session ended" screen.
	pub user_disconnect: bool,
	/// Keyboard of the connect password prompt.
	pub kb: Option<Keyboard>,
	/// Focused button of the failed / ended screen.
	pub status_focus: usize,
	/// The incoming request that was already answered (its id).
	pub answered: Option<u32>,
	/// Focused button of the incoming request (0 = Deny).
	pub incoming_focus: usize,
	/// The request on screen and when it showed: unanswered for INCOMING_SECS, it is denied (as on the desktop).
	pub incoming_since: Option<(u32, u64)>,
	/// The request the prompt really shows (no stream or password screen over it) and since when.
	pub incoming_shown: Option<(u32, u64)>,
	/// Focused button of the two-factor sheet (0 = Cancel, 1 = Enter code).
	pub totp_focus: usize,
	/// The focus of an update / relay notice is on "Later" (it starts on the action, as the console does).
	pub notice_on_later: bool,
	/// "Later" was chosen for this update version / this relay.
	pub update_later: Option<String>,
	pub relay_later: Option<String>,
	/// The relay details are open (from the header's status).
	pub relay_details: bool,
	/// The update's step and when it began (ms), for its progress bar.
	pub update_step: (u8, u64),
	/// The download's speed: the last sample (ms, bytes) and the smoothed rate in bytes/s (0 = none yet).
	pub update_rate: (u64, u64, f32),
	/// The copies whose question came up by itself.
	pub asked: Vec<u64>,
}

/// Eased value that glides to a new target.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Anim {
	from: f32,
	to: f32,
	t0: u64,
	dur: u64,
}

impl Anim {
	pub fn new(v: f32, dur: u64) -> Anim {
		Anim {
			from: v,
			to: v,
			t0: 0,
			dur,
		}
	}

	pub fn set(&mut self, to: f32, now: u64) {
		if to != self.to {
			self.from = self.get(now);
			self.to = to;
			self.t0 = now;
		}
	}

	pub fn jump(&mut self, v: f32) {
		self.from = v;
		self.to = v;
	}

	pub fn get(&self, now: u64) -> f32 {
		let t = self.progress(now);
		self.from + (self.to - self.from) * ease(t)
	}

	fn progress(&self, now: u64) -> f32 {
		if self.dur == 0 || now >= self.t0 + self.dur {
			1.0
		} else if now <= self.t0 {
			0.0
		} else {
			(now - self.t0) as f32 / self.dur as f32
		}
	}

	pub fn active(&self, now: u64) -> bool {
		self.from != self.to && self.progress(now) < 1.0
	}
}

/// Ease-out cubic.
pub(crate) fn ease(t: f32) -> f32 {
	let u = 1.0 - clamp01(t);
	1.0 - u * u * u
}

/// The element that has the focus, as reported by the screen that drew it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FocusTarget {
	pub r: R,
	pub rad: i32,
	/// Identifies the screen or layer; the ring jumps instead of gliding when it changes.
	pub scope: u32,
}

/// What the home screen picks a device for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
	/// A split screen (0..=3).
	Split(u8),
	/// Settings › General › Connect at start.
	Autoconnect,
}

/// What the mouse pointer is over: the item that takes the focus there (see [`Ui::pointer_move`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
	Header(crate::home::HeaderItem),
	Card(usize),
	/// The home screen's lower row: 0 hosting, 1 Settings.
	Low(usize),
	/// A dialog's button or list row, a split layout, the incoming prompt's button.
	Choice(usize),
	/// A row of the value picker.
	Pick(usize),
	/// A key of the on-screen keyboard (row, column; the function row is the last).
	Key(usize, usize),
	/// A key of the ID / PIN keypad, and its Save switch.
	Pad(usize, usize),
	PadSave,
	/// Settings: a tab (a click switches to it), a row.
	Tab(usize),
	Row(usize),
	/// A row of the stream menu.
	Menu(usize),
	/// A button of the connecting / failed / ended screen.
	Status(usize),
	/// Split screen set-up: a screen, then Play and Leave.
	SplitTile(usize),
	/// A dialog's card where nothing else is: takes the pointer, does nothing.
	Panel,
}

/// An Allow / Deny request denies itself after this long unanswered (the desktop app does the same).
pub(crate) const INCOMING_SECS: u64 = 30;
/// A prompt takes no answer this long after it appears: the press was meant for what was there before.
pub(crate) const INCOMING_ARM_MS: u64 = 700;

/// The pointer is hidden after this long without a move.
const POINTER_SHOW_MS: u64 = 6000;

/// What a click of the mouse found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerClick {
	/// No pointer on screen: the click presses the focused item.
	NoPointer,
	/// The pointer is over an item: it has the focus now, the click presses it.
	Item,
	/// The pointer is over nothing: no press.
	Nothing,
	/// Beside the dialog in front, which a click there closes: the caller presses Circle.
	Outside,
}

/// The focus ring: one bright outline that glides between elements.
struct FocusRing {
	from: [f32; 5],
	to: [f32; 5],
	t0: u64,
	scope: u32,
	visible: bool,
}

impl FocusRing {
	fn new() -> FocusRing {
		FocusRing {
			from: [0.0; 5],
			to: [0.0; 5],
			t0: 0,
			scope: 0,
			visible: false,
		}
	}

	fn progress(&self, now: u64) -> f32 {
		if now >= self.t0 + FOCUS_ANIM_MS {
			1.0
		} else if now <= self.t0 {
			0.0
		} else {
			(now - self.t0) as f32 / FOCUS_ANIM_MS as f32
		}
	}

	fn current(&self, now: u64) -> [f32; 5] {
		let e = ease(self.progress(now));
		let mut out = [0.0; 5];
		for (i, o) in out.iter_mut().enumerate() {
			*o = self.from[i] + (self.to[i] - self.from[i]) * e;
		}
		out
	}

	/// Moves towards `target` and returns where the ring is now.
	fn update(&mut self, target: Option<FocusTarget>, now: u64) -> Option<(R, i32)> {
		let Some(t) = target else {
			self.visible = false;
			return None;
		};
		let to = [
			t.r.x as f32,
			t.r.y as f32,
			t.r.w as f32,
			t.r.h as f32,
			t.rad as f32,
		];
		if !self.visible || self.scope != t.scope {
			self.from = to;
			self.to = to;
			self.t0 = now.saturating_sub(FOCUS_ANIM_MS);
			self.scope = t.scope;
			self.visible = true;
		} else if to != self.to {
			self.from = self.current(now);
			self.to = to;
			self.t0 = now;
		}
		let c = self.current(now);
		Some((
			R::new(round_i(c[0]), round_i(c[1]), round_i(c[2]), round_i(c[3])),
			round_i(c[4]),
		))
	}

	fn active(&self, now: u64) -> bool {
		self.visible && self.from != self.to && self.progress(now) < 1.0
	}
}

fn draw_ring(s: &mut Scene, r: R, rad: i32) {
	let rr = r.inset(-6);
	s.glow(rr, rad + 6, 26, ACCENT.a(120));
	s.stroke(rr, rad + 6, 4, FOCUS);
}

/// Duration of the content fade when the screen changes.
const SCREEN_FADE_MS: u64 = 140;

/// The console UI. See the crate documentation for the frame loop.
pub struct Ui {
	/// Split screen: the layout the device asked for on the keyboard goes into.
	/// Split screen set-up is on screen (over the stream too), its focus (screens, then Play, Leave), a note.
	pub(crate) split_open: bool,
	/// The home screen picks a device (for a split screen, for Connect at start): only its Connect row shows.
	pub(crate) pick: Option<Pick>,
	/// When the stream started (UI clock), and how long the last session streamed (the Ended screen shows it).
	pub(crate) stream_since: Option<u64>,
	pub(crate) last_session_ms: Option<u64>,
	pub(crate) split_focus: usize,
	pub(crate) split_note: Option<&'static str>,
	/// A screen after the first was just given a device: its connecting view shows until it plays or fails.
	pub(crate) split_connecting: Option<u8>,
	/// The launch splash began (see [`Ui::show_splash`]).
	splash_t0: Option<u64>,
	pub(crate) app: AppState,
	/// The settings as the UI shows them: the app's, with the user's latest changes applied.
	pub(crate) settings: Settings,
	pub(crate) actions: Vec<Action>,
	pub(crate) now: u64,
	pub(crate) pad: PadTracker,
	pub(crate) route: Route,
	pub(crate) home: HomeState,
	pub(crate) entry: EntryState,
	pub(crate) pin: EntryState,
	pub(crate) setv: SettingsView,
	pub(crate) modal: Option<Modal>,
	pub(crate) flow: Flow,
	pub(crate) stream: StreamUi,

	fonts: Option<Fonts>,
	bg: Vec<u8>,
	prev: Vec<(u64, R)>,
	prev_mode: Option<ViewMode>,
	force_full: bool,
	ring_main: FocusRing,
	ring_modal: FocusRing,
	screen_key: u32,
	screen_t0: u64,
	modal_open: bool,
	modal_t0: u64,
	last_focus: Option<R>,
	anim: bool,
	pub(crate) touched: bool,
	/// What the pointer can point at (the last frame's), where it is, when it last moved.
	hits: Vec<(R, Hit)>,
	pointer: Option<(f32, f32)>,
	pointer_at: u64,
	events: Vec<Ev>,
}

impl Ui {
	/// A new UI on the home screen. `settings` are shown until the first [`Ui::set_state`].
	pub fn new(settings: Settings) -> Ui {
		Ui {
			split_open: false,
			pick: None,
			stream_since: None,
			last_session_ms: None,
			split_focus: 0,
			split_note: None,
			split_connecting: None,
			splash_t0: None,
			app: AppState {
				settings: settings.clone(),
				..AppState::default()
			},
			settings,
			actions: Vec::new(),
			now: 0,
			pad: PadTracker::default(),
			route: Route::Home,
			home: HomeState::new(),
			entry: EntryState::new(ID_DIGITS),
			pin: EntryState::new(PIN_DIGITS),
			setv: SettingsView::new(),
			modal: None,
			flow: Flow::default(),
			stream: StreamUi::default(),
			fonts: Some(Fonts::new()),
			bg: Vec::new(),
			prev: Vec::new(),
			prev_mode: None,
			force_full: true,
			ring_main: FocusRing::new(),
			ring_modal: FocusRing::new(),
			screen_key: 0,
			screen_t0: 0,
			modal_open: false,
			modal_t0: 0,
			last_focus: None,
			anim: false,
			touched: true,
			hits: Vec::new(),
			pointer: None,
			pointer_at: 0,
			events: Vec::new(),
		}
	}

	/// Controller state as the console reports it (see [`PadState`]). Call once per input
	/// sample, also while streaming.
	pub fn input(&mut self, pad: &PadState, now_ms: u64) {
		self.now = now_ms;
		let mut events = std::mem::take(&mut self.events);
		events.clear();
		self.pad.sample(pad, now_ms, &mut events);
		// The splash takes no input; a press shortens it to its fade.
		if let Some(t0) = self.splash_t0 {
			if !events.is_empty() && now_ms.saturating_sub(t0) < SPLASH_MS {
				self.splash_t0 = Some(now_ms.saturating_sub(SPLASH_MS));
			}
			self.events = events;
			return;
		}
		if self.view() == View::Stream {
			self.stream_input(&events);
		} else {
			for ev in &events {
				self.touched = true;
				self.dispatch(*ev);
			}
		}
		self.home_tick();
		self.incoming_tick();
		self.update_tick();
		self.events = events;
	}

	fn dispatch(&mut self, ev: Ev) {
		match self.view() {
			View::Stream => {}
			View::Status(st) => self.status_input(&st, ev),
			View::Password => self.password_input(ev),
			View::Pin => self.pin_input(ev),
			View::Browse => {
				if self.incoming().is_some() {
					self.incoming_input(ev);
				} else if self.modal.is_some() {
					self.modal_input(ev);
				} else if self.totp_sheet().is_some() {
					self.totp_input(ev);
				} else if self.notice().is_some() {
					self.notice_input(ev);
				} else {
					match self.route {
						Route::Home => self.home_input(ev),
						Route::EnterId => self.entry_input(ev),
						Route::Settings => self.settings_input(ev),
						Route::Split => self.split_input(ev),
					}
				}
			}
		}
	}

	/// What the rest of the app is doing; the UI never performs I/O itself. Call it whenever
	/// something changed (calling it every frame is fine).
	pub fn set_state(&mut self, state: &AppState) {
		self.take_state(state);
		self.ask_about_copies();
	}

	fn take_state(&mut self, state: &AppState) {
		// How far the copies are changes several times a second: nothing to draw for it over a bare stream.
		if state.copies != self.app.copies {
			let old = std::mem::replace(&mut self.app.copies, state.copies.clone());
			self.touched |= self.mode() != ViewMode::StreamOnly;
			self.copies_changed(&old);
		}
		if *state == self.app {
			return;
		}
		self.touched = true;
		let client_changed = state.client != self.app.client;
		let was_stream = matches!(self.app.client, ClientState::Streaming(_));
		let old = std::mem::replace(&mut self.app, state.clone());
		self.settings = self.menu_settings();
		// The options of a device that has left: its rows would act on the one that is connected now.
		if let Some(Modal::Dialog(d)) = &self.modal {
			if let DialogKind::HostTools { session: true, id, .. } = d.kind {
				let now = match &self.app.host {
					HostState::Running { session, .. } => session.as_ref().map(|s| s.id),
					_ => None,
				};
				if now != Some(id) {
					self.modal = None;
				}
			}
		}

		if client_changed {
			let new = self.app.client.clone();
			// A pending action is over once the app moved on. An attempt that goes back to
			// idle while a new connect is pending is the previous attempt winding down.
			if let Some(p) = self.flow.pending {
				let moved = new != self.flow.snapshot;
				let stale_idle = p == Pending::Connect && new == ClientState::Idle;
				if moved && !stale_idle {
					self.flow.pending = None;
				}
			}
			match &new {
				ClientState::Idle => {
					self.flow.cancelling = false;
					self.flow.user_disconnect = false;
					self.flow.acked = false;
					self.flow.kb = None;
				}
				ClientState::Ended { .. } | ClientState::Failed { .. } => {
					self.last_session_ms = self.stream_since.take().map(|t| self.now.saturating_sub(t));
					self.flow.acked = self.flow.cancelling || self.flow.user_disconnect;
					self.flow.cancelling = false;
					self.flow.user_disconnect = false;
					self.flow.status_focus = 0;
					self.flow.kb = None;
				}
				ClientState::Streaming(_) => {
					self.flow.cancelling = false;
					self.flow.acked = false;
					self.flow.kb = None;
					if !was_stream {
						self.stream_since = Some(self.now);
						self.stream = StreamUi::default();
						// Buttons still down from the UI must not reach the remote host.
						self.stream.suppress = self.pad.held;
						self.modal = None;
						// The split screen set-up stays: its first screen just connected.
						self.route = if self.split_open { Route::Split } else { Route::Home };
					}
				}
				ClientState::NeedPassword { wrong, id } => {
					self.flow.acked = false;
					self.unhide_other_target(id);
					let fresh = !matches!(old.client, ClientState::NeedPassword { .. })
						|| self.flow.kb.is_none();
					if fresh || *wrong {
						self.flow.kb = Some(self.password_keyboard(*wrong));
					}
				}
				ClientState::NeedPin { wrong, id } => {
					self.flow.acked = false;
					self.unhide_other_target(id);
					self.pin = EntryState::new(PIN_DIGITS);
					if *wrong {
						self.pin.notice =
							Some(tr(self.lang(), "That code was not accepted. Try again.").to_string());
					}
				}
				ClientState::Connecting { id } | ClientState::WaitingApproval { id } => {
					self.flow.acked = false;
					self.unhide_other_target(id);
				}
			}
			// (Only when the session's step changed: a running stream's numbers change every second, and the menu's
			// keyboard or dialog stays open over them.)
			let step_changed = std::mem::discriminant(&old.client) != std::mem::discriminant(&new);
			if step_changed && !matches!(new, ClientState::Idle) && self.view() != View::Browse {
				// A session view takes the screen: nothing modal stays open under it.
				self.modal = None;
			}
		}

		// The two-factor setup ended (taken or dropped by the app): its keyboard goes with it.
		if self.app.totp_setup.is_none() {
			if let Some(Modal::Keyboard(kb)) = &self.modal {
				if kb.purpose == KbPurpose::TotpCode {
					self.modal = None;
				}
			}
		}

		// The answered request is forgotten once it is gone, so that the next one shows.
		if let Some(done) = self.flow.answered {
			if self.raw_incoming().map(|r| r.id) != Some(done) {
				self.flow.answered = None;
			}
		}
		// A new request starts its countdown; none: no countdown.
		match self.incoming().map(|r| r.id) {
			Some(id) if self.flow.incoming_since.map(|s| s.0) != Some(id) => {
				self.flow.incoming_since = Some((id, self.now));
				// Never the last one's choice.
				self.flow.incoming_focus = 0;
			}
			Some(_) => {}
			None => self.flow.incoming_since = None,
		}
		self.home_sync();
	}

	/// The settings the screens show: a split screen's stream menu shows its session's own, everything else the
	/// saved ones.
	pub(crate) fn menu_settings(&self) -> Settings {
		match &self.app.session_settings {
			Some(s) if self.stream.menu_open => s.clone(),
			_ => self.app.settings.clone(),
		}
	}

	/// Things the user asked for since the last call.
	pub fn take_actions(&mut self) -> Vec<Action> {
		std::mem::take(&mut self.actions)
	}

	/// True while something moves or is about to be drawn: the caller renders again next
	/// frame. False = idle until the next input or state change.
	pub fn animating(&self) -> bool {
		self.anim || self.touched
	}

	/// The session's first-seconds hint (how to open the menu, how to leave) is on screen.
	pub(crate) fn start_hint_visible(&self) -> bool {
		self.stream_since.is_some_and(|t| self.now.saturating_sub(t) < crate::stream::HINT_MS) && self.app.split.layout == 0
	}

	/// Which layer the caller should show.
	pub fn mode(&self) -> ViewMode {
		if self.view() != View::Stream {
			ViewMode::Ui
		} else if self.stream.menu_open
			|| self.settings.show_stats
			|| self.stream.hold_visible(self.now)
			|| self.stream.toast.is_some()
			|| self.start_hint_visible()
			|| matches!(&self.app.client, ClientState::Streaming(st) if st.loss_pct >= 5.0)
			|| self.modal.is_some()
		{
			ViewMode::StreamWithOverlay
		} else {
			ViewMode::StreamOnly
		}
	}

	/// True while the controller belongs to the remote host (streaming, menu closed).
	pub fn pad_goes_to_stream(&self) -> bool {
		self.view() == View::Stream && !self.stream.menu_open
	}

	/// The controller state to forward to the remote host for the latest [`Ui::input`]
	/// sample, or `None` while the UI owns the pad.
	///
	/// Options is never forwarded as held: a short press is replayed as a
	/// [`OPTIONS_TAP_MS`] press after release, a long one opens the menu. Buttons that were
	/// down when the stream or the menu handed the pad back stay hidden until released.
	pub fn stream_pad(&self) -> Option<PadState> {
		if !self.pad_goes_to_stream() {
			return None;
		}
		let mut p = self.pad.last;
		let hide = self.stream.suppress | buttons::OPTIONS;
		p.buttons &= !hide;
		if hide & buttons::L2 != 0 {
			p.l2 = 0;
		}
		if hide & buttons::R2 != 0 {
			p.r2 = 0;
		}
		if self.now < self.stream.tap_until {
			p.buttons |= buttons::OPTIONS;
		}
		Some(p)
	}

	/// Shows the launch splash (the animated mark) from now: the app calls it when its screen appears.
	pub fn show_splash(&mut self) {
		self.splash_t0 = Some(self.now);
		self.force_full = true;
	}

	/// The launch splash is up.
	pub fn splash_active(&self) -> bool {
		self.splash_t0.is_some()
	}

	/// A real keyboard's key for the text field in front (the on-screen keyboard, the password, the ID or PIN
	/// keypad). False when no text field is in front: the caller uses the key to navigate instead.
	pub fn text_key(&mut self, key: crate::types::TextKey, now_ms: u64) -> bool {
		use crate::types::TextKey;
		self.now = now_ms;
		if self.splash_t0.is_some() {
			return false;
		}
		// The on-screen keyboard (a modal, or the password view's own).
		let password = self.modal.is_none() && self.view() == View::Password;
		if password && self.flow.kb.is_none() {
			self.flow.kb = Some(self.password_keyboard(false));
		}
		let kb = match self.modal.as_mut() {
			Some(Modal::Keyboard(kb)) => Some(kb),
			_ if password => self.flow.kb.as_mut(),
			_ => None,
		};
		if let Some(kb) = kb {
			self.touched = true;
			match key {
				TextKey::Char(c) => kb.type_char(c),
				TextKey::Backspace => kb.backspace(),
				// Enter is the keyboard's Done: the same path as Triangle.
				TextKey::Enter => {
					if password {
						self.password_input(Ev::Press(buttons::TRIANGLE));
					} else {
						self.modal_input(Ev::Press(buttons::TRIANGLE));
					}
				}
			}
			return true;
		}
		// The digit keypads.
		let pin = self.modal.is_none() && self.view() == View::Pin;
		let entry = self.modal.is_none() && self.view() == View::Browse && self.route == Route::EnterId;
		if !(pin || entry) {
			return false;
		}
		self.touched = true;
		let st = if pin { &mut self.pin } else { &mut self.entry };
		match key {
			TextKey::Char(c) if c.is_ascii_digit() => {
				if st.digits.len() < st.max {
					st.digits.push(c);
					st.notice = None;
				}
				true
			}
			TextKey::Char(c) if entry && (c.is_ascii_alphabetic() || c == '.' || c == ':' || c == '-') => {
				let start = format!("{}{c}", st.digits);
				let lang = self.lang();
				self.modal = Some(Modal::Keyboard(crate::entry::address_keyboard(lang, &start)));
				true
			}
			TextKey::Char(_) => true,
			TextKey::Backspace => {
				st.digits.pop();
				st.notice = None;
				true
			}
			TextKey::Enter => {
				self.dispatch(Ev::Press(buttons::TRIANGLE));
				true
			}
		}
	}

	/// The console's mouse in the menus: the pointer moves (`dx`, `dy` in screen pixels) and the item under it takes
	/// the focus.
	pub fn pointer_move(&mut self, dx: f32, dy: f32, now_ms: u64) {
		self.now = now_ms;
		let (x, y) = self.pointer.unwrap_or((SW as f32 / 2.0, SH as f32 / 2.0));
		let p = ((x + dx).clamp(0.0, SW as f32 - 1.0), (y + dy).clamp(0.0, SH as f32 - 1.0));
		self.pointer = Some(p);
		self.pointer_at = now_ms;
		self.touched = true;
		if let Some(hit) = self.hit_at(p) {
			self.apply_hit(hit, false);
		}
	}

	/// A left click: the item under the pointer takes the focus (a tab is switched to); the caller presses Cross
	/// unless this says `Nothing`.
	pub fn pointer_click(&mut self, now_ms: u64) -> PointerClick {
		self.now = now_ms;
		let Some(p) = self.pointer.filter(|_| self.pointer_shown(now_ms)) else {
			return PointerClick::NoPointer;
		};
		self.pointer_at = now_ms;
		match self.hit_at(p) {
			Some(hit @ Hit::Tab(_)) => {
				self.apply_hit(hit, true);
				// The tab is the click's whole effect.
				PointerClick::Nothing
			}
			Some(Hit::Panel) => PointerClick::Nothing,
			Some(hit) => {
				self.apply_hit(hit, true);
				PointerClick::Item
			}
			None if self.closes_beside() => PointerClick::Outside,
			None => PointerClick::Nothing,
		}
	}

	/// The card in front closes with a click beside it (as with Circle): a dialog, a list, the value picker, the
	/// licences, a notice. Not the incoming prompt (Circle denies), the keyboards (whole screens), the two-factor
	/// sheet, or an update under way (Circle stops the download).
	fn closes_beside(&self) -> bool {
		if self.view() != View::Browse || self.incoming().is_some() {
			return false;
		}
		match &self.modal {
			Some(Modal::Dialog(_)) | Some(Modal::Picker(_)) | Some(Modal::Licenses(_)) | Some(Modal::Copies(_)) => true,
			Some(_) => false,
			None => {
				self.totp_sheet().is_none()
					&& self.notice().is_some()
					&& !self.app.update.busy()
			}
		}
	}

	/// Where the pointer is, once it moved.
	pub fn pointer_pos(&self) -> Option<(f32, f32)> {
		self.pointer
	}

	/// The pointer is on screen (it moved in the last seconds).
	pub fn pointer_shown(&self, now_ms: u64) -> bool {
		self.pointer.is_some() && now_ms.saturating_sub(self.pointer_at) < POINTER_SHOW_MS
	}

	fn hit_at(&self, (x, y): (f32, f32)) -> Option<Hit> {
		let (x, y) = (x as i32, y as i32);
		// A notice in front (an update, the relay) takes the mouse alone: what lies under it is not pointed at.
		let notice_only = self.notice_in_front();
		// The last drawn is on top.
		self.hits
			.iter()
			.rev()
			.filter(|(_, h)| !notice_only || matches!(h, Hit::Choice(_)))
			.find(|(r, _)| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
			.map(|(_, h)| *h)
	}

	/// A notice takes the input (nothing over it: no incoming prompt, modal or two-factor sheet).
	fn notice_in_front(&self) -> bool {
		self.view() == View::Browse
			&& self.incoming().is_none()
			&& self.modal.is_none()
			&& self.totp_sheet().is_none()
			&& self.notice().is_some()
	}

	fn apply_hit(&mut self, hit: Hit, click: bool) {
		match hit {
			Hit::Header(item) => {
				self.home.row = crate::home::TOP;
				self.home.top = item;
			}
			Hit::Card(i) => self.home_focus_card(i),
			Hit::Low(i) => {
				self.home.row = 1;
				self.home.low = i;
			}
			Hit::Choice(i) => {
				if self.incoming().is_some() {
					self.flow.incoming_focus = i;
				} else if let Some(Modal::Dialog(d)) = self.modal.as_mut() {
					// The switch row is `buttons.len()` (a click flips it); other rows are buttons.
					if i < d.buttons.len() || d.check.is_some() {
						d.focus = i;
					}
				} else if self.notice_in_front() {
					// Two buttons: Later (0) and the action (1); a lone Stop is the action.
					let lone = matches!(self.app.update, crate::types::UpdateState::Downloading { .. })
						&& self.notice() == Some(crate::notices::Notice::Update);
					self.flow.notice_on_later = i == 0 && !lone;
				}
			}
			Hit::Pick(i) => {
				let now = self.now;
				match self.modal.as_mut() {
					Some(Modal::Picker(p)) if p.sel != i => p.move_to(i, now),
					Some(Modal::Copies(v)) => v.focus(&self.app.copies, i),
					_ => {}
				}
			}
			Hit::Key(r, c) => {
				let kb = match self.modal.as_mut() {
					Some(Modal::Keyboard(kb)) => Some(kb),
					_ => self.flow.kb.as_mut(),
				};
				if let Some(kb) = kb {
					kb.row = r;
					kb.col = c;
				}
			}
			Hit::Pad(r, c) => {
				let st = if self.view() == View::Pin { &mut self.pin } else { &mut self.entry };
				st.on_save = false;
				st.row = r;
				st.col = c;
			}
			Hit::PadSave => self.entry.on_save = true,
			Hit::Tab(i) => {
				if click {
					self.setv.in_tabs = true;
					self.switch_tab(i);
				}
			}
			Hit::Row(i) => {
				self.setv.in_tabs = false;
				self.setv.row = i;
			}
			Hit::Menu(i) => self.stream.focus = i,
			Hit::Status(i) => self.flow.status_focus = i,
			Hit::SplitTile(i) => self.split_focus = i,
			Hit::Panel => {}
		}
	}

	/// For tests: the text in the open on-screen keyboard.
	#[doc(hidden)]
	pub fn keyboard_text(&mut self, text: &str) {
		if let Some(Modal::Keyboard(kb)) = self.modal.as_mut() {
			kb.text = text.to_string();
		}
	}

	/// What is in front of the user right now.
	pub fn screen(&self) -> Screen {
		match self.view() {
			View::Stream if matches!(self.modal, Some(Modal::Keyboard(_))) => Screen::Keyboard,
			View::Stream if matches!(self.modal, Some(Modal::Dialog(_))) => Screen::Dialog,
			View::Stream if matches!(self.modal, Some(Modal::Copies(_))) => Screen::Copies,
			View::Stream if self.stream.menu_open => Screen::StreamMenu,
			View::Stream => Screen::Stream,
			View::Status(Status::Failed(_)) => Screen::Failed,
			View::Status(Status::Ended(_)) => Screen::Ended,
			View::Status(_) => Screen::Connecting,
			View::Password => Screen::Password,
			View::Pin => Screen::Pin,
			View::Browse => {
				if self.incoming().is_some() {
					return Screen::Incoming;
				}
				if self.modal.is_none() && self.totp_sheet().is_some() {
					return Screen::TwoFactor;
				}
				if self.modal.is_none() && self.notice().is_some() {
					return Screen::Notice;
				}
				match (&self.modal, self.route) {
					(Some(Modal::Dialog(_)), _) => Screen::Dialog,
					(Some(Modal::Picker(_)), _) => Screen::Picker,
					(Some(Modal::Licenses(_)), _) => Screen::Licenses,
					(Some(Modal::Copies(_)), _) => Screen::Copies,
					(Some(Modal::Keyboard(_)), _) => Screen::Keyboard,
					(None, Route::Home) => Screen::Home,
					(None, Route::EnterId) => Screen::EnterId,
					(None, Route::Settings) => Screen::Settings,
					(None, Route::Split) => Screen::Split,
				}
			}
		}
	}

	/// The element that had the focus in the latest [`Ui::render`] (where the focus ring is
	/// heading), if any.
	pub fn focus_rect(&self) -> Option<Rect> {
		let r = self.last_focus?.intersect(&SCREEN);
		if r.is_empty() {
			None
		} else {
			Some(Rect {
				x: r.x as u32,
				y: r.y as u32,
				w: r.w as u32,
				h: r.h as u32,
			})
		}
	}

	/// Forces the next [`Ui::render`] to redraw everything (the caller lost or replaced its
	/// framebuffer).
	pub fn invalidate(&mut self) {
		self.force_full = true;
		self.touched = true;
	}

	/// The language the UI is shown in.
	pub(crate) fn lang(&self) -> Language {
		self.settings.language.resolve(self.app.system_language)
	}

	pub(crate) fn act(&mut self, a: Action) {
		self.actions.push(a);
	}

	/// The view the client state asks for.
	pub(crate) fn view(&self) -> View {
		if let Some(p) = self.flow.pending {
			return View::Status(if p == Pending::Connect {
				Status::Connecting
			} else {
				Status::Checking
			});
		}
		let hidden = self.flow.cancelling;
		match &self.app.client {
			ClientState::Idle => View::Browse,
			ClientState::Connecting { .. } if hidden => View::Browse,
			ClientState::NeedPassword { .. } if hidden => View::Browse,
			ClientState::NeedPin { .. } if hidden => View::Browse,
			ClientState::WaitingApproval { .. } if hidden => View::Browse,
			ClientState::Connecting { .. } => View::Status(Status::Connecting),
			ClientState::NeedPassword { .. } => View::Password,
			ClientState::NeedPin { .. } => View::Pin,
			ClientState::WaitingApproval { .. } => View::Status(Status::Waiting),
			// The split screen set-up stays over the stream until Play.
			ClientState::Streaming(_) if self.split_open => View::Browse,
			ClientState::Streaming(_) => View::Stream,
			ClientState::Ended { reason } if !self.flow.acked => {
				View::Status(Status::Ended(reason.clone()))
			}
			ClientState::Failed { reason } if !self.flow.acked => {
				View::Status(Status::Failed(reason.clone()))
			}
			ClientState::Ended { .. } | ClientState::Failed { .. } => View::Browse,
		}
	}

	/// Starts a connection attempt.
	pub(crate) fn connect(&mut self, id: &str, save: bool) {
		self.flow.target = Some(Target {
			id: id.to_string(),
			save,
		});
		self.flow.pending = Some(Pending::Connect);
		self.flow.snapshot = self.app.client.clone();
		self.flow.acked = false;
		self.flow.cancelling = false;
		self.flow.user_disconnect = false;
		self.flow.kb = None;
		self.modal = None;
		self.act(Action::Connect {
			id: id.to_string(),
			password: None,
			save,
		});
	}

	/// Leaves a connection attempt. Until the app has left it too, its states are hidden:
	/// the user is back on the screen they came from at once.
	pub(crate) fn cancel_connect(&mut self) {
		self.flow.pending = None;
		self.flow.kb = None;
		self.flow.cancelling = !matches!(
			self.app.client,
			ClientState::Ended { .. } | ClientState::Failed { .. } | ClientState::Streaming(_)
		);
		self.flow.acked = true;
		self.act(Action::CancelConnect);
	}

	/// A cancelled attempt hides only itself: an attempt on another host shows again. An
	/// attempt the app started on its own becomes the one "Try again" repeats.
	fn unhide_other_target(&mut self, id: &str) {
		let other = self.flow.target.as_ref().is_none_or(|t| t.id != id);
		if other && self.flow.pending != Some(Pending::Connect) {
			self.flow.cancelling = false;
			let save = self.app.saved.iter().any(|h| h.id == id);
			self.flow.target = Some(Target {
				id: id.to_string(),
				save,
			});
		}
	}

	/// The ID of the attempt on screen: the app's, else the one the UI asked for.
	pub(crate) fn flow_id(&self) -> Option<String> {
		let from_state = match &self.app.client {
			ClientState::Connecting { id }
			| ClientState::NeedPassword { id, .. }
			| ClientState::NeedPin { id, .. }
			| ClientState::WaitingApproval { id } => Some(id.clone()),
			_ => None,
		};
		if self.flow.pending == Some(Pending::Connect) {
			// The app may still show the previous attempt.
			return self
				.flow
				.target
				.as_ref()
				.map(|t| t.id.clone())
				.or(from_state);
		}
		from_state.or_else(|| self.flow.target.as_ref().map(|t| t.id.clone()))
	}

	/// Display name of a host, when it is known.
	pub(crate) fn host_name(&self, id: &str) -> Option<String> {
		let saved = self
			.app
			.saved
			.iter()
			.find(|h| h.id == id)
			.map(|h| h.name.clone());
		let lan = || {
			self.app
				.discovered
				.iter()
				.find(|h| h.id == id)
				.map(|h| h.name.clone())
		};
		saved
			.filter(|n| !n.trim().is_empty())
			.or_else(lan)
			.filter(|n| !n.trim().is_empty())
	}

	/// (title, subtitle) for the attempt on screen: the name with the ID under it, or the ID
	/// alone.
	pub(crate) fn flow_names(&self) -> (String, String) {
		match self.flow_id() {
			// A "name" that is the ID itself is no name: the ID once.
			Some(id) => match self.host_name(&id).filter(|n| *n != widgets::group_id(&id) && *n != id) {
				Some(name) => (name, widgets::group_id(&id)),
				None => (widgets::group_id(&id), String::new()),
			},
			None => (String::from("Pulsar"), String::new()),
		}
	}

	fn password_keyboard(&self, wrong: bool) -> Keyboard {
		let (name, _) = self.flow_names();
		let lang = self.lang();
		let mut kb = Keyboard::new(
			KbPurpose::ConnectPassword,
			tr(lang, "Enter password"),
			&trf(lang, "{} asks for its password.", &[&name]),
			"",
			true,
		);
		if wrong {
			kb.error = Some(tr(lang, "Wrong password. Try again.").to_string());
		}
		kb
	}

	fn password_input(&mut self, ev: Ev) {
		if self.flow.kb.is_none() {
			self.flow.kb = Some(self.password_keyboard(false));
		}
		let Some(kb) = self.flow.kb.as_mut() else {
			return;
		};
		match kb.input(ev) {
			KbResult::Submit(text) => {
				self.flow.pending = Some(Pending::Password);
				self.flow.snapshot = self.app.client.clone();
				self.act(Action::SubmitPassword(text));
			}
			KbResult::Cancel => self.cancel_connect(),
			KbResult::None => {}
		}
	}

	fn raw_incoming(&self) -> Option<&IncomingRequest> {
		match &self.app.host {
			HostState::Running { incoming, .. } => incoming.as_ref(),
			_ => None,
		}
	}

	/// The prompt is up long enough to be answered.
	pub(crate) fn incoming_armed(&self) -> bool {
		let shown = self.flow.incoming_shown.filter(|s| self.incoming().is_some_and(|r| r.id == s.0));
		shown.is_some_and(|s| self.now.saturating_sub(s.1) >= INCOMING_ARM_MS)
	}

	/// Seconds left before the request on screen denies itself.
	pub(crate) fn incoming_secs_left(&self) -> u64 {
		let since = self.flow.incoming_since.as_ref().map_or(self.now, |s| s.1);
		INCOMING_SECS.saturating_sub(self.now.saturating_sub(since) / 1000)
	}

	/// An unanswered request is denied when its countdown runs out (like the desktop's Allow / Deny window).
	fn incoming_tick(&mut self) {
		let id = self.incoming().map(|r| r.id);
		let shown = id.filter(|_| self.view() == View::Browse);
		if self.flow.incoming_shown.map(|s| s.0) != shown {
			self.flow.incoming_shown = shown.map(|id| (id, self.now));
		}
		let Some(id) = id else { return };
		if self.flow.incoming_since.is_some() && self.incoming_secs_left() == 0 {
			self.flow.answered = Some(id);
			self.flow.incoming_focus = 0;
			self.flow.incoming_since = None;
			self.act(Action::DenyIncoming(id));
		}
	}

	/// A device waiting for Allow / Deny that was not answered yet.
	pub(crate) fn incoming(&self) -> Option<&IncomingRequest> {
		self.raw_incoming().filter(|r| self.flow.answered != Some(r.id))
	}

	/// Identity of what fills the screen, for the content fade.
	fn screen_id(&self, view: &View) -> u32 {
		match view {
			View::Browse => match self.route {
				Route::Home => 1,
				Route::EnterId => 2,
				Route::Settings => 3,
				Route::Split => 10,
			},
			View::Status(Status::Failed(_)) => 5,
			View::Status(Status::Ended(_)) => 6,
			View::Status(_) => 4,
			View::Password => 7,
			View::Pin => 8,
			View::Stream => 9,
		}
	}

	/// Advances animations and draws.
	///
	/// `fb` is `WIDTH * HEIGHT` RGBA8 pixels (R first), row-linear, stride `WIDTH * 4`. It
	/// must be the same buffer on every call: only the returned rectangles are rewritten,
	/// everything else is left as the previous call drew it (use [`Ui::invalidate`] after
	/// replacing it). Returns the rectangles that changed since the previous call; empty =
	/// nothing to upload. In [`ViewMode::StreamOnly`] nothing is drawn.
	pub fn render(&mut self, fb: &mut [u8], now_ms: u64) -> Vec<Rect> {
		self.now = now_ms;
		self.incoming_tick();
		self.touched = false;
		if fb.len() < (WIDTH * HEIGHT * 4) as usize {
			return Vec::new();
		}
		let mode = self.mode();
		if mode == ViewMode::StreamOnly {
			// The buffer is not shown; whatever comes next starts from scratch.
			self.prev_mode = Some(mode);
			self.force_full = true;
			self.last_focus = None;
			self.anim = self.stream.hold_pending();
			return Vec::new();
		}
		if self.prev_mode != Some(mode) {
			self.force_full = true;
		}
		self.prev_mode = Some(mode);

		let Some(fonts) = self.fonts.take() else {
			return Vec::new();
		};
		let mut s = Scene::new(fonts);
		s.lang = self.lang();
		let mut anim = false;

		if mode == ViewMode::Ui {
			if self.bg.is_empty() {
				self.bg = build_background();
			}
			s.background();
			let view = self.view();
			let key = self.screen_id(&view);
			if key != self.screen_key {
				self.screen_key = key;
				self.screen_t0 = if self.prev.is_empty() {
					now_ms.saturating_sub(SCREEN_FADE_MS)
				} else {
					now_ms
				};
			}
			let fade = fade_in(self.screen_t0, now_ms, SCREEN_FADE_MS);
			anim |= fade < 1.0;
			s.alpha = fade;

			// No ring and no hints under a dialog: one clear focus at a time.
			let layered = view == View::Browse
				&& (self.modal.is_some()
					|| self.incoming().is_some()
					|| self.totp_sheet().is_some()
					|| self.notice().is_some());
			s.hints = !layered;
			let focus = match &view {
				View::Browse => match self.route {
					Route::Home => self.draw_home(&mut s, &mut anim),
					Route::EnterId => self.draw_entry(&mut s, false),
					Route::Settings => self.draw_settings(&mut s),
					Route::Split => self.draw_split(&mut s, &mut anim),
				},
				View::Status(st) => self.draw_status(&mut s, st, &mut anim),
				View::Password => match &self.flow.kb {
					Some(kb) => kb.draw(&mut s),
					None => self.password_keyboard(false).draw(&mut s),
				},
				View::Pin => self.draw_entry(&mut s, true),
				View::Stream => None,
			};
			s.hints = true;
			self.last_focus = focus.map(|f| f.r);
			if let Some((r, rad)) = self
				.ring_main
				.update(if layered { None } else { focus }, now_ms)
			{
				draw_ring(&mut s, r, rad);
			}
			anim |= self.ring_main.active(now_ms);

			if layered {
				if !self.modal_open {
					self.modal_open = true;
					self.modal_t0 = now_ms;
				}
				let mfade = fade_in(self.modal_t0, now_ms, SCREEN_FADE_MS);
				anim |= mfade < 1.0;
				s.alpha = mfade;
				s.fill(SCREEN, BLACK.a(150));
				s.hits.clear();
				let mfocus = self.draw_modal(&mut s);
				self.last_focus = mfocus.map(|f| f.r);
				if let Some((r, rad)) = self.ring_modal.update(mfocus, now_ms) {
					draw_ring(&mut s, r, rad);
				}
				anim |= self.ring_modal.active(now_ms) || self.modal_animating();
			} else {
				self.modal_open = false;
				self.ring_modal.update(None, now_ms);
			}
			s.alpha = 1.0;
		} else {
			s.clear();
			let focus = self.draw_stream(&mut s, &mut anim);
			self.last_focus = focus.map(|f| f.r);
			if let Some((r, rad)) = self.ring_main.update(if self.modal.is_some() { None } else { focus }, now_ms) {
				draw_ring(&mut s, r, rad);
			}
			anim |= self.ring_main.active(now_ms);
			// The keyboard of the stream menu (chat, text for the clipboard), over the stream.
			if self.modal.is_some() {
				s.fill(SCREEN, BLACK.a(150));
				s.hits.clear();
				let mfocus = self.draw_modal(&mut s);
				self.last_focus = mfocus.map(|f| f.r);
				if let Some((r, rad)) = self.ring_modal.update(mfocus, now_ms) {
					draw_ring(&mut s, r, rad);
				}
				anim |= self.ring_modal.active(now_ms);
			}
			self.screen_key = 9;
		}

		self.hits = std::mem::take(&mut s.hits);
		// The mouse pointer, over everything but the splash, while it moves now and then.
		if let Some((x, y)) = self.pointer.filter(|_| self.pointer_shown(now_ms) && self.splash_t0.is_none()) {
			draw_pointer(&mut s, x, y);
			anim = true;
		}

		// The launch splash over everything, fading out at its end.
		if let Some(t0) = self.splash_t0 {
			let t = now_ms.saturating_sub(t0);
			if t >= SPLASH_MS + SPLASH_FADE_MS {
				self.splash_t0 = None;
			} else {
				draw_splash(&mut s, t);
				anim = true;
			}
		}

		let damage = if self.force_full {
			vec![SCREEN]
		} else {
			scene::merge(scene::diff(&self.prev, &s.items))
		};
		self.force_full = false;
		scene::paint(
			fb,
			&s.items,
			&damage,
			&mut s.fonts,
			&self.bg,
			mode == ViewMode::StreamWithOverlay,
		);
		self.prev.clear();
		self.prev.extend(s.items.iter().map(|i| (i.hash, i.bounds)));
		self.fonts = Some(s.fonts);
		self.anim = anim;
		damage
			.iter()
			.map(|d| d.intersect(&SCREEN))
			.filter(|d| !d.is_empty())
			.map(|d| Rect {
				x: d.x as u32,
				y: d.y as u32,
				w: d.w as u32,
				h: d.h as u32,
			})
			.collect()
	}
}

fn fade_in(t0: u64, now: u64, dur: u64) -> f32 {
	if now >= t0 + dur {
		1.0
	} else if now <= t0 {
		0.0
	} else {
		ease((now - t0) as f32 / dur as f32)
	}
}

/// Header of the home screen: the mark, the wordmark and the console name.
/// Where the header's focusable items are drawn.
pub(crate) struct HeaderRects {
	pub update: Option<R>,
	pub quit: R,
	pub split: R,
	pub name: R,
	pub relay: R,
}

pub(crate) fn header(
	s: &mut Scene,
	console: &str,
	version: &str,
	relay: RelayHealth,
	update: &UpdateState,
	split_on: bool,
	user: Option<&crate::types::Avatar>,
	hz: u32,
	lines: u32,
) -> HeaderRects {
	widgets::mark(s, SAFE_X as f32 + 30.0, 100.0, 60.0, MARK);
	let w = s.text(SAFE_X + 78, 117, Face::Display, 48, TEXT, "Pulsar");
	let mut x = SAFE_X + 78 + w + 16;
	if !version.trim().is_empty() {
		x += s.text(x, 117, Face::Body, T_SMALL, FAINT, &format!("v{}", version.trim())) + 20;
	}
	// A newer version: a pill (About › Version offers it again after "Later").
	let pill = update.version().map(|v| {
		let label = crate::i18n::trf(s.lang, "Update {}", &[v]);
		let w = widgets::pill(s, x, 84, &label, ACCENT_FG, ACCENT_SOFT, Some(ACCENT_FG));
		R::new(x, 84, w, widgets::PILL_H)
	});
	// The console's name, the TV's refresh rate after it, the user's picture before it.
	// What the TV shows now: "4K @ 120 Hz", "1080p @ 60 Hz".
	let res = match lines {
		0 => String::new(),
		2160 => String::from("4K "),
		l => format!("{l}p "),
	};
	let hz_w = if hz > 0 { s.text_r(SAFE_R, 104, Face::Body, T_BODY, FAINT, &format!("{res}@ {hz} Hz")) + 14 } else { 0 };
	let right = SAFE_R - hz_w;
	let name = s.fonts.fit(Face::Body, T_BODY, if console.trim().is_empty() { "PS5" } else { console }, 640);
	let nw = s.text_r(right, 104, Face::Body, T_BODY, MUTED, &name);
	let mut name_r = R::new(right - nw - 12, 74, nw + 24, 42);
	if let Some(img) = user {
		let pic = R::new(name_r.x - 46, 74, 42, 42);
		s.image(pic, 21, img);
		name_r = R::new(pic.x - 6, 74, name_r.right() - pic.x + 6, 42);
	}
	// Split screen: a small button left of the name, four panes in it.
	let split = R::new(name_r.x - 16 - 56, 74, 56, 42);
	// Lit while split screen is on.
	s.rrect(split, 12, if split_on { ACCENT_SOFT } else { SURFACE2 });
	s.stroke(split, 12, 2, if split_on { ACCENT } else { BORDER });
	for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
		s.rrect(R::new(split.x + 15 + dx * 14, split.y + 9 + dy * 13, 12, 11), 3, if split_on { ACCENT_FG } else { MUTED });
	}
	// Close Pulsar: a power sign left of the Split screen button.
	let quit = R::new(split.x - 12 - 56, 74, 56, 42);
	s.rrect(quit, 12, SURFACE2);
	s.stroke(quit, 12, 2, BORDER);
	let (qx, qy) = (quit.cx() as f32, quit.cy() as f32 + 1.0);
	s.circle(qx, qy, 12.0, MUTED);
	s.circle(qx, qy, 9.0, SURFACE2);
	s.rrect(R::new(quit.cx() - 6, quit.y + 6, 12, 14), 2, SURFACE2);
	s.rrect(R::new(quit.cx() - 2, quit.y + 7, 4, 15), 2, MUTED);
	// The relay: a dot and the round trip, under the console's name.
	let l = s.lang;
	let (ink, label) = match relay {
		RelayHealth::Checking => (FAINT, crate::i18n::tr(l, "Checking\u{2026}").to_string()),
		RelayHealth::Online(ms) => (OK_FG, format!("{} \u{00b7} {ms} ms", crate::i18n::tr(l, "Online"))),
		RelayHealth::Offline => (DANGER_FG, crate::i18n::tr(l, "Offline").to_string()),
	};
	let tw = s.text_r(SAFE_R, 146, Face::Body, T_SMALL, MUTED, &label);
	s.circle((SAFE_R - tw - 18) as f32, 139.0, 6.0, ink);
	HeaderRects { update: pill, quit, split, name: name_r, relay: R::new(SAFE_R - tw - 36, 120, tw + 48, 38) }
}

/// The mouse pointer: an arrow with a dark edge, its tip at (`x`, `y`).
fn draw_pointer(s: &mut Scene, x: f32, y: f32) {
	let edge = [(x - 2.0, y - 3.5), (x - 2.0, y + 35.0), (x + 27.0, y + 26.0)];
	s.tri(edge, BLACK.a(220));
	s.tri([(x, y), (x, y + 30.0), (x + 22.0, y + 23.0)], TEXT);
}

/// Header of every other screen: a title, a line under it, and the brand at the right.
pub(crate) fn title_bar(s: &mut Scene, title: &str, subtitle: &str) {
	s.text_fit(SAFE_X, 128, Face::Display, T_TITLE, TEXT, title, 1300);
	if !subtitle.is_empty() {
		s.text_fit(SAFE_X, 180, Face::Body, T_BODY, MUTED, subtitle, 1500);
	}
	brand(s);
}

/// The mark and the wordmark at the top left, as on the home screen (the connecting and ended screens).
pub(crate) fn brand_left(s: &mut Scene) {
	widgets::mark(s, SAFE_X as f32 + 24.0, 105.0, 48.0, MARK);
	s.text(SAFE_X + 62, 117, Face::Display, 36, MUTED, "Pulsar");
}

/// "1 h 05 min", "12 min 30 s", "45 s".
pub(crate) fn duration_label(lang: Language, ms: u64) -> String {
	let s = ms / 1000;
	let (h, m, sec) = (s / 3600, s / 60 % 60, s % 60);
	if h > 0 {
		trf(lang, "{} h {} min", &[&h.to_string(), &format!("{m:02}")])
	} else if m > 0 {
		trf(lang, "{} min {} s", &[&m.to_string(), &format!("{sec:02}")])
	} else {
		trf(lang, "{} s", &[&sec.to_string()])
	}
}

/// The mark and the wordmark at the top right of every screen but Home.
pub(crate) fn brand(s: &mut Scene) {
	let w = s.measure(Face::Display, 32, "Pulsar");
	s.text(SAFE_R - w, 116, Face::Display, 32, MUTED, "Pulsar");
	widgets::mark(s, (SAFE_R - w - 34) as f32, 105.0, 40.0, MARK);
}

/// "3 h ago" style distance between two Unix times; empty when either is unknown.
pub(crate) fn ago(lang: Language, now: u64, then: u64) -> String {
	if now == 0 || then == 0 || then > now {
		return String::new();
	}
	let d = now - then;
	let (n, template) = if d < 60 {
		return tr(lang, "just now").to_string();
	} else if d < 3600 {
		(d / 60, "{} min ago")
	} else if d < 86_400 {
		(d / 3600, "{} h ago")
	} else if d < 7 * 86_400 {
		(d / 86_400, "{} d ago")
	} else if d < 60 * 86_400 {
		(d / (7 * 86_400), "{} wk ago")
	} else if d < 365 * 86_400 {
		(d / (30 * 86_400), "{} mo ago")
	} else {
		(d / (365 * 86_400), "{} y ago")
	};
	trf(lang, template, &[&n.to_string()])
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn ago_labels() {
		assert_eq!(ago(Language::English, 0, 100), "");
		assert_eq!(ago(Language::English, 1000, 0), "");
		assert_eq!(ago(Language::English, 1000, 990), "just now");
		assert_eq!(ago(Language::English, 10_000, 10_000 - 300), "5 min ago");
		assert_eq!(ago(Language::English, 100_000, 100_000 - 7200), "2 h ago");
		assert_eq!(ago(Language::English, 1_000_000, 1_000_000 - 3 * 86_400), "3 d ago");
		assert_eq!(ago(Language::English, 10_000_000, 10_000_000 - 15 * 86_400), "2 wk ago");
		assert_eq!(ago(Language::English, 100_000_000, 100_000_000 - 90 * 86_400), "3 mo ago");
		assert_eq!(ago(Language::English, 1_000_000_000, 1_000_000_000 - 800 * 86_400), "2 y ago");
		assert_eq!(ago(Language::Turkish, 1000, 990), "az önce");
		assert_eq!(ago(Language::Turkish, 100_000, 100_000 - 7200), "2 sa önce");
		assert_eq!(ago(Language::Turkish, 1_000_000, 1_000_000 - 3 * 86_400), "3 gün önce");
	}

	#[test]
	fn anim_glides_and_settles() {
		let mut a = Anim::new(0.0, 100);
		assert!(!a.active(0));
		a.set(10.0, 1000);
		assert!(a.active(1000));
		assert_eq!(a.get(1000), 0.0);
		assert!(
			a.get(1050) > 5.0,
			"ease-out is past the middle at half time"
		);
		assert_eq!(a.get(1100), 10.0);
		assert!(!a.active(1100));
	}
}

/// The launch splash: shown this long, then faded out over the screen behind it.
const SPLASH_MS: u64 = 1300;
const SPLASH_FADE_MS: u64 = 350;

/// The launch splash at `t` ms: the page with the brand's soft glows, the mark sending out waves while it
/// breathes (as the desktop and phone apps' splash), and the name coming in under it.
fn draw_splash(s: &mut Scene, t: u64) {
	let fade = if t > SPLASH_MS { 1.0 - (t - SPLASH_MS) as f32 / SPLASH_FADE_MS as f32 } else { 1.0 };
	s.alpha = fade.clamp(0.0, 1.0);
	s.fill(SCREEN, BG_BOTTOM);
	let (cx, cy) = (crate::gfx::SW as f32 / 2.0, crate::gfx::SH as f32 / 2.0 - 40.0);
	// Soft glows: many faint discs, smaller ones on top, so the edge melts away.
	for i in 0..18 {
		let k = 1.0 - i as f32 / 18.0;
		s.circle(cx - 140.0, cy - 40.0, 40.0 + 560.0 * k, MARK.fade(0.011));
		s.circle(cx + 260.0, cy + 160.0, 30.0 + 360.0 * k, CYAN_FG.fade(0.008));
	}
	// Breathing: 1 to 1.08 and back in 1.6 s, as the other apps' splash.
	let b = (1.0 - crate::gfx::cos_turns((t % 1600) as f32 / 1600.0)) / 2.0;
	let size = 220.0 * (1.0 + 0.08 * b);
	crate::widgets::mark_waves(s, cx, cy, size, MARK.fade(0.82 + 0.18 * b), t, 2100);
	let name_in = ((t as f32 - 250.0) / 450.0).clamp(0.0, 1.0);
	s.text_c(crate::gfx::SW / 2, cy as i32 + 200 + ((1.0 - name_in) * 16.0) as i32, Face::Display, 72, TEXT.fade(name_in), "Pulsar");
	s.alpha = 1.0;
}
