//! The payload's life: one instance, the engine, what the user sees of it.

use std::ffi::{c_char, CString};
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pulsar_console_ui::{HostSession, HostState};
use pulsar_host_engine::{Approval, ApprovalRequest, Approver, Backends, EventSink, Host, HostConfig, HostEvent, HostExtras};

use crate::app::{HostControl, Options};
use crate::copies::{Copies, News, Side};

use crate::input::Ps5Input;
use crate::media::Ps5Media;

const DIR: &str = "/data/pulsar-ps5";
use crate::protocol::PORT;
/// The first message of a newer payload: quit.
const QUIT: [u8; 8] = [crate::protocol::kind::QUIT, 0, 0, 0, 0, 0, 0, 0];

extern "C" {
	fn pulsar_notify(msg: *const c_char);
}

fn notify(text: &str) {
	let c = CString::new(text).unwrap_or_default();
	// SAFETY: NUL-terminated; the C side copies it.
	unsafe { pulsar_notify(c.as_ptr()) };
}

/// A notification, unless the app is on screen: it shows these things itself.
fn toast(current: &crate::terminal::Current, text: &str) {
	if current.lock().unwrap().is_none() {
		notify(text);
	}
}

/// Uploads have no answer of their own: the sender reads it in the chat.
fn refuse_file(host: &std::sync::Weak<Mutex<Option<Host>>>, session: u64, why: &str) {
	if let Some(host) = host.upgrade() {
		if let Some(host) = host.lock().unwrap().as_ref() {
			host.say(session, pulsar_client_engine::pulsar_core::service::DataMsg::Chat(why.into()));
		}
	}
}

fn save(config: &HostConfig) {
	if let Err(e) = config.save() {
		log!("the settings could not be saved: {e}");
	}
}

fn group(id: u32) -> String {
	format!("{:03} {:03} {:03}", id / 1_000_000, id / 1000 % 1000, id % 1000)
}

/// The loopback port, taken over from an older instance if there is one.
fn claim_port() -> Option<TcpListener> {
	for attempt in 0..50 {
		match TcpListener::bind(("127.0.0.1", PORT)) {
			Ok(l) => return Some(l),
			Err(e) => {
				if attempt == 0 {
					log!("another instance holds port {PORT} ({e}): asking it to quit");
				}
				if attempt % 10 == 0 {
					if let Ok(mut s) = TcpStream::connect_timeout(&([127, 0, 0, 1], PORT).into(), Duration::from_millis(500)) {
						let _ = s.write_all(&QUIT);
					}
				}
				std::thread::sleep(Duration::from_millis(100));
			}
		}
	}
	None
}

/// What other devices call this console: the `name` in `access.json` when the user put one there, else
/// "<profile>'s PS5" after the profile in front (the console's first profile while nobody is signed in), else "PS5".
/// Worked out at every start: nothing on the console lets the user type a name, so a saved one is never a choice.
fn device_name() -> String {
	let chosen = std::fs::read_to_string(format!("{DIR}/access.json"))
		.ok()
		.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
		.and_then(|v| v.get("name").and_then(|n| n.as_str()).map(|n| n.trim().to_string()))
		.filter(|n| !n.is_empty());
	if let Some(name) = chosen {
		return name;
	}
	let profile = ps5_input::user::default_user()
		.and_then(|id| ps5_input::user::name(id).ok())
		.map(|n| n.trim().to_string())
		.filter(|n| !n.is_empty());
	match profile {
		Some(n) => format!("{n}'s PS5"),
		None => "PS5".to_string(),
	}
}

/// `access.json`: how a console without the app is told who may connect.
fn apply_access(config: &mut HostConfig) {
	let Ok(text) = std::fs::read_to_string(format!("{DIR}/access.json")) else { return };
	let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
		log!("access.json is not valid JSON, ignored");
		return;
	};
	if let Some(u) = v.get("unattended").and_then(|u| u.as_bool()) {
		config.core.unattended_access = u;
	}
	if let Some(p) = v.get("password").and_then(|p| p.as_str()) {
		config.core.connect_password = p.to_string();
	}
	log!("access.json: unattended {}, password {}", config.core.unattended_access, if config.core.connect_password.is_empty() { "none" } else { "set" });
}

/// What the events said last, for the app's home screen.
#[derive(Default)]
struct Status {
	starting: bool,
	running: bool,
	id: Option<u32>,
	relay_ok: bool,
	otp: String,
	session: Option<(u64, HostSession)>,
	/// The devices that came while `session` streams: they watch the same stream (BusyPolicy::Share).
	others: Vec<(u64, HostSession)>,
	/// The devices waiting for Allow / Deny (to connect or to pair).
	incoming: crate::approvals::Queue<pulsar_host_engine::Source, Approval>,
	failed: Option<String>,
	unattended: bool,
	password: String,
	name: String,
	/// Relay credentials for the next start only (the relay then issues a key that is kept).
	relay_creds: Option<(String, Option<String>)>,
	/// The node's UDP port and this console's address on the local network (`ip:port` for the host card).
	address: Option<String>,
	/// The relay refused registration for want of a password: `Some(wrong)`.
	relay_auth: Option<bool>,
	/// It refuses the registration for another reason, for now.
	relay_trouble: Option<pulsar_console_ui::RelayTrouble>,
	/// The chat with the connected device.
	chat: Vec<pulsar_console_ui::ChatLine>,
	blocked: bool,
	/// Wrong two-factor codes within a day, until the notice was closed in the app (it stays when the host stops).
	wrong_codes: usize,
}

/// The id and kind of the list's first card: the console's home screen, streamed whole (the desktop app's
/// "desktop" card; a client shows the kind as "Home screen").
const HOME_ID: &str = "desktop";
const HOME_KIND: &str = "console-home";
/// The card before it while a game is in front: that game, continued as it is (launching it does nothing).
const CONTINUE_ID: &str = "continue";
const CONTINUE_KIND: &str = "console-continue";
/// The kind of the game in front's own card.
const RUNNING_KIND: &str = "game-running";

/// The game in front (not this app), with its list title.
fn front_game(cards: &[(String, String, String)]) -> Option<(String, String, String)> {
	let front = crate::games::launch::front_title().filter(|t| t != crate::games::OWN_TITLE && !t.starts_with("NPXS"))?;
	cards.iter().find(|c| c.0 == front).cloned()
}

/// The installed games for a client's game list; a launch runs on its own thread (closing what is in front and
/// waiting for it takes seconds).
struct Ps5Games {
	library: crate::games::Library,
	/// The console user's picture (JPEG): the home card's picture when no game is in front.
	avatar: Option<Vec<u8>>,
}

impl pulsar_host_engine::GameLibrary for Ps5Games {
	fn list(&self) -> Vec<pulsar_client_engine::pulsar_core::GameInfo> {
		use pulsar_client_engine::pulsar_core::GameInfo;
		let cards = self.library.cards();
		log!("games: {} listed for a client", cards.len());
		let front = front_game(&cards);
		let running = front.as_ref().map(|f| f.0.clone());
		let cont = front.map(|(_, title, image)| GameInfo { id: CONTINUE_ID.into(), title, kind: CONTINUE_KIND.into(), image });
		let home = GameInfo { id: HOME_ID.into(), title: "Home screen".into(), kind: HOME_KIND.into(), image: String::new() };
		// The game in front keeps its own card too, marked as running.
		let kind = |id: &str| if running.as_deref() == Some(id) { RUNNING_KIND } else { "game" };
		cont.into_iter()
			.chain(std::iter::once(home))
			.chain(cards.into_iter().map(|(id, title, image)| GameInfo { kind: kind(&id).into(), id, title, image }))
			.collect()
	}

	fn art(&self, id: &str) -> String {
		let t = std::time::Instant::now();
		// The home card: the art of the game in front (what the home screen shows behind it), else the user's picture.
		if id == HOME_ID {
			let front = crate::games::launch::front_title().filter(|t| t != crate::games::OWN_TITLE);
			let art = front.as_deref().map(|t| self.library.art(t)).filter(|a| !a.is_empty());
			let art = art.or_else(|| self.avatar.as_deref().map(crate::games::jpeg_data_url)).unwrap_or_default();
			log!("games: home art (front {front:?}): {} bytes in {} ms", art.len(), t.elapsed().as_millis());
			return art;
		}
		if id == CONTINUE_ID {
			let front = crate::games::launch::front_title().filter(|t| t != crate::games::OWN_TITLE);
			let art = front.as_deref().map(|t| self.library.art(t)).unwrap_or_default();
			log!("games: continue art (front {front:?}): {} bytes", art.len());
			return art;
		}
		let art = self.library.art(id);
		log!("games: art for {id}: {} bytes in {} ms", art.len(), t.elapsed().as_millis());
		art
	}

	fn launch(&self, id: &str) {
		let id = id.to_string();
		match id.as_str() {
			// Stream what is in front as it is.
			CONTINUE_ID | "" => {}
			HOME_ID => {
				log!("games: a client goes to the home screen");
				std::thread::spawn(crate::input::go_home);
			}
			// A game already in front is continued, not started again (a start closes what is in front first).
			_ if crate::games::launch::front_title().as_deref() == Some(id.as_str()) => {
				log!("games: {id} is already in front: continued");
			}
			_ => {
				log!("games: a client starts {id}");
				std::thread::spawn(move || crate::games::launch::launch(&id));
			}
		}
	}
}

/// This console's address on the local network: the source address the system picks for a public destination
/// (nothing is sent).
pub(crate) fn local_ip() -> Option<std::net::IpAddr> {
	let sock = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
	sock.connect(("8.8.8.8", 80)).ok()?;
	sock.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
}

/// Takes its request off the queue when it goes.
struct OpenRequest {
	status: Arc<Mutex<Status>>,
	id: u32,
}

impl Drop for OpenRequest {
	fn drop(&mut self) {
		self.status.lock().unwrap().incoming.remove(self.id);
	}
}

/// The console's host: started and stopped by the app, or just running when there is no app.
struct HostManager {
	status: Arc<Mutex<Status>>,
	host: Arc<Mutex<Option<Host>>>,
	/// The title is connected: somebody can answer an approval request.
	current: crate::terminal::Current,
	rt: tokio::runtime::Handle,
	/// The relay this console runs for its network (Settings › Network), and its task.
	local_relay: Arc<Mutex<(pulsar_console_ui::LocalRelay, Option<tokio::task::JoinHandle<()>>)>>,
	/// The files on their way.
	copies: Arc<Copies>,
}

/// The host's transfers: into the folder a client chose or the received files, on the screens' list, and as notifications.
fn host_copies(
	copies: &Arc<Copies>,
	status: &Arc<Mutex<Status>>,
	current: &crate::terminal::Current,
	host: std::sync::Weak<Mutex<Option<Host>>>,
) -> pulsar_host_engine::Copies {
	let current = current.clone();
	let news = move |session: u64, news: News| {
		// In the language chosen in the app; "Auto" is only known to the app itself.
		let language = || crate::app::load(std::path::Path::new(DIR)).0.language;
		// (With the app on screen it shows its list instead.)
		let away = || current.lock().unwrap().is_none();
		match news {
			News::Copy(c) => {
				if let Some(text) = away().then(|| pulsar_console_ui::copy_notice(language(), &c)).flatten() {
					toast(&current, &format!("Pulsar: {text}"));
				}
			}
			News::Files(n, last) => {
				if away() {
					toast(&current, &format!("Pulsar: {}", pulsar_console_ui::received_notice(language(), n, &last)));
				}
			}
			News::Tell(why) => refuse_file(&host, session, why),
		}
	};
	// (The session's own event came first, with the name; a later one is told as it comes.)
	let shown = status.clone();
	let name = move |session: u64| {
		let st = shown.lock().unwrap();
		let mut all = st.session.iter().chain(&st.others);
		all.find(|(id, _)| *id == session).map(|(_, s)| s.peer.clone()).unwrap_or_default()
	};
	let (started, status) = (copies.clone(), copies.clone());
	pulsar_host_engine::Copies {
		state_dir: copies.state_dir(Side::Host),
		received: copies.received_dir(),
		file_mode: Some(crate::copies::FILE_MODE),
		drives: vec!["/mnt/usb".into(), "/mnt/ext".into()],
		volume: Arc::new(pulsar_host_engine::volume_of),
		on_start: Arc::new(move |session, peer, transfers| started.started(Side::Host, session, peer, name(session), transfers)),
		on_status: Arc::new(move |session, s| status.status(Side::Host, session, s).into_iter().for_each(|n| news(session, n))),
	}
}

impl HostManager {
	/// A rumble on the first pad of the device of `session` (the menus' pulse).
	fn say_rumble(&self, session: u64, large: u8, small: u8) {
		if let Some(host) = self.host.lock().unwrap().as_ref() {
			host.say(session, pulsar_client_engine::pulsar_core::service::DataMsg::Rumble { slot: 0, large, small });
		}
	}
}

impl HostManager {
	fn events(&self) -> EventSink {
		let (status, current, copies) = (self.status.clone(), self.current.clone(), self.copies.clone());
		Arc::new(move |ev: HostEvent| {
			log!("{ev:?}");
			// With the app on screen its home screen says all of this: no toasts over it.
			let notify = |text: &str| toast(&current, text);
			let mut st = status.lock().unwrap();
			match ev {
				HostEvent::Listening { port } => {
					st.address = local_ip().map(|ip| format!("{ip}:{port}"));
				}
				HostEvent::Registered { id } => {
					st.relay_auth = None;
					st.relay_trouble = None;
					st.id = Some(id);
					st.relay_ok = true;
					notify(&if st.otp.is_empty() { format!("Pulsar host ready\nID {}", group(id)) } else { format!("Pulsar host ready\nID {}  ·  password {}", group(id), st.otp) });
				}
				HostEvent::OneTimePassword(p) => {
					if let Some(shown) = st.id.filter(|_| !p.is_empty() && st.otp != p) {
						notify(&format!("Pulsar  ID {}  ·  new password {p}", group(shown)));
					}
					st.otp = p;
				}
				HostEvent::RegisterFailed { error, fatal } => {
					st.relay_ok = false;
					if error.contains("relay requires authentication") {
						st.relay_auth = Some(false);
					} else if error.contains("relay authentication failed") {
						st.relay_auth = Some(true);
					}
					st.relay_trouble = crate::app::relay_trouble(&error);
					if fatal {
						notify(&format!("Pulsar host: {error}"));
					}
				}
				HostEvent::SessionStarted { peer, .. } => {
					let name = if peer.name.is_empty() { peer.peer.clone() } else { peer.name.clone() };
					let how = if peer.view_only {
						" (view only)"
					} else if peer.blocked {
						" (no control: Options to give it)"
					} else {
						""
					};
					notify(&format!("Pulsar: {name} connected{how}"));
					// `blocked`: "Start new connections without control"; the host tools give the controls.
					copies.named(Side::Host, peer.session, &name);
					let entry = (peer.session, HostSession { peer: name, view_only: peer.view_only, blocked: peer.blocked, ..HostSession::default() });
					if st.session.is_some() {
						st.others.push(entry);
					} else {
						st.session = Some(entry);
						st.chat.clear();
						copies.reset_received(Side::Host);
						st.blocked = peer.blocked;
					}
				}
				HostEvent::PeerName { session, name } => {
					copies.named(Side::Host, session, &name);
					let all = &mut *st;
					if let Some((_, s)) = all.session.iter_mut().chain(all.others.iter_mut()).find(|(id, _)| *id == session) {
						s.peer = name;
					}
				}
				HostEvent::StreamStarted { session, stream } => {
					let all = &mut *st;
					if let Some((_, s)) = all.session.iter_mut().chain(all.others.iter_mut()).find(|(id, _)| *id == session) {
						s.codec = format!("{:?}", stream.codec);
						(s.width, s.height, s.fps, s.kbps) = (stream.width, stream.height, stream.fps, stream.kbps);
					}
				}
				HostEvent::SessionEnded { session, .. } => {
					copies.ended(Side::Host, session);
					if st.session.as_ref().is_some_and(|(id, _)| *id == session) {
						// The first watcher (if any) is the one shown now; it gets the stream when it asks again.
						st.session = if st.others.is_empty() { None } else { Some(st.others.remove(0)) };
						st.blocked = st.session.as_ref().is_some_and(|(_, s)| s.blocked);
					} else {
						st.others.retain(|(id, _)| *id != session);
					}
				}
				HostEvent::WrongCodes { wrong } => {
					st.wrong_codes = wrong;
					// In the language chosen in the app; "Auto" is only known to the app itself.
					let (settings, _) = crate::app::load(std::path::Path::new(DIR));
					notify(&format!("Pulsar: {}", pulsar_console_ui::wrong_codes_title(settings.language)));
				}
				HostEvent::Error(e) => notify(&format!("Pulsar host: {e}")),
				HostEvent::Chat { text, .. } => {
					notify(&format!("Pulsar: {text}"));
					st.chat.push(pulsar_console_ui::ChatLine { mine: false, text });
				}
				// No clipboard on a PS5: the text shows in the chat.
				HostEvent::Clipboard { text, .. } => st.chat.push(pulsar_console_ui::ChatLine { mine: false, text }),
				_ => {}
			}
		})
	}

	/// Asks the person at the console, if the app is on screen. Without it the request stays open and the
	/// client's password prompt is the way in.
	fn approver(&self) -> Approver {
		let (status, current) = (self.status.clone(), self.current.clone());
		Arc::new(move |request: ApprovalRequest| {
			let (status, current) = (status.clone(), current.clone());
			Box::pin(async move {
				if current.lock().unwrap().is_none() {
					// Nobody to ask: a connect waits for its password, a pairing request is refused.
					if request.pairing.is_some() {
						return Approval::Deny;
					}
					return std::future::pending::<Approval>().await;
				}
				// A pairing device names itself: its ID or address stays next to that name.
				let pairing = request.pairing.is_some();
				let shown = match request.pairing.as_deref().map(crate::approvals::clean_name) {
					Some(name) if !name.is_empty() && name != request.peer => format!("{name} ({})", request.peer),
					_ => request.peer.clone(),
				};
				let known = request.source.known();
				let added = status.lock().unwrap().incoming.add(request.source, known, shown, pairing, std::time::Instant::now());
				let Some((id, rx)) = added else {
					log!("approval: too many requests, {} is not asked about", request.peer);
					if pairing {
						return Approval::Deny;
					}
					// Its password is still the way in.
					return std::future::pending::<Approval>().await;
				};
				// Off the screen however this ends (the engine drops the future when the client leaves).
				let _open = OpenRequest { status: status.clone(), id };
				let answer = rx.await.unwrap_or(Approval::Deny);
				log!("{} for {}: {answer:?}", if pairing { "pairing" } else { "approval" }, request.peer);
				answer
			})
		})
	}

	async fn start_now(status: Arc<Mutex<Status>>, slot: Arc<Mutex<Option<Host>>>, events: EventSink, approver: Approver, copies: pulsar_host_engine::Copies) {
		let mut config = HostConfig::load(DIR);
		if let Some((password, code)) = status.lock().unwrap().relay_creds.take() {
			config.relay_password = Some(password);
			config.relay_totp = code;
		}
		config.core.device_name = device_name();
		log!("device name: {}", config.core.device_name);
		apply_access(&mut config);
		save(&config);
		// More devices than one: they all watch the same stream (one capture, one encode); the first one plays.
		config.options.busy = pulsar_host_engine::BusyPolicy::Share;
		// The app's hosting settings: the highest bitrate sent.
		let (settings, _) = crate::app::load(std::path::Path::new(DIR));
		if settings.host_max_mbps > 0 {
			config.options.max_kbps = settings.host_max_mbps * 1000;
			config.options.default_kbps = config.options.default_kbps.min(config.options.max_kbps);
		}
		// The console's mouse is relative only: the client sends raw deltas (a game camera turns past the edge).
		config.options.relative_mouse = true;
		// With a relay of its own, the host registers there (the saved relay stays for later). The paired devices, their
		// blocks and removals are the same as with any relay (`pairing_dir` stays).
		if config.core.use_local_relay {
			config.core.relay = format!("127.0.0.1:{}", crate::app::LOCAL_RELAY_PORT);
			config.config_path = None;
		}
		{
			let mut st = status.lock().unwrap();
			st.unattended = config.core.unattended_access;
			st.password = config.core.connect_password.clone();
			st.name = config.core.device_name.clone();
		}
		let media = Ps5Media::new();
		// A DualSense client's HD haptics: the console's haptics channel, read on the running capture.
		crate::haptics::spawn(media.clone());
		// "ds5": the input sink takes a client's DualSense as is (`InputEvent::Ds5Input`: touchpad, motion, every
		// button on the virtual pad) and sends the game's rumble, light bar and trigger effects back as
		// `DataMsg::Ds5Output`. A client then drives its pad as a DualSense, which also turns on its headset jack route
		// (the session audio in the pad's headphones). No pad speaker, haptics or mic stream comes from the console.
		let input_features = vec![pulsar_client_engine::pulsar_core::input::ds5::wire::FEAT_DS5.to_string()];
		let backends = Backends { video: Arc::new(media.clone()), audio: Some(Arc::new(media)), input: Box::new(Ps5Input::new()), input_features };
		// A client's file manager sees these folders and copies into them (what the system mounted read-only refuses); its game list is the installed games.
		let files = pulsar_host_engine::FsRoots(vec![
			(String::from("data"), "/data".into()),
			(String::from("user"), "/user".into()),
			(String::from("mnt"), "/mnt".into()),
			(String::from("received"), std::path::Path::new(DIR).join("received")),
		], [
			// This app's folder (keys, passwords, wake credentials, logs, dumps of the screen); its received files are
			// the root above. Its name alone too: a mount can show it under another parent. And other tools' secrets.
			DIR, "pulsar-ps5", "/data/ps5upload/ava", "/data/ps5upload/smb",
		].map(std::path::PathBuf::from).to_vec());
		// Who this host is for the clients' lists: the console user's picture, small.
		let avatar = ps5_input::user::foreground()
			.ok()
			.flatten()
			.and_then(|u| std::fs::read(format!("/system_data/priv/cache/profile/0x{u:08X}/avatar.png")).ok())
			.and_then(|png| crate::avatar::for_peers(&png));
		let extras = HostExtras {
			approver: Some(approver),
			files: Some(files),
			copies: Some(copies),
			games: Some(Arc::new(Ps5Games { library: crate::games::Library::new(), avatar: avatar.clone() })),
			avatar,
			// Trusted clients learn how to wake the console from rest mode (`crate::wake`).
			wake_info: Some(Arc::new(crate::wake::current)),
			..HostExtras::default()
		};
		let result = Host::start(config, backends, events, extras).await;
		let mut st = status.lock().unwrap();
		st.starting = false;
		match result {
			Ok(host) => {
				st.running = true;
				st.failed = None;
				*slot.lock().unwrap() = Some(host);
			}
			Err(e) => {
				log!("host start failed: {e:?}");
				st.failed = Some(e.to_string());
			}
		}
	}

	async fn stop_now(&self) {
		let host = self.host.lock().unwrap().take();
		if let Some(host) = host {
			host.stop().await;
		}
		let mut st = self.status.lock().unwrap();
		st.running = false;
		st.starting = false;
		st.id = None;
		st.session = None;
		st.others.clear();
		st.incoming.clear();
	}
}

/// The host switched the controls of these sessions.
fn mark_blocked(st: &mut Status, sessions: &[u64], blocked: bool) {
	for (_, s) in st.session.iter_mut().chain(st.others.iter_mut()).filter(|(id, _)| sessions.contains(id)) {
		s.blocked = blocked;
	}
	if st.session.as_ref().is_some_and(|(id, _)| sessions.contains(id)) {
		st.blocked = blocked;
	}
}

impl HostControl for HostManager {
	fn state(&self) -> HostState {
		let st = self.status.lock().unwrap();
		if let Some(error) = &st.failed {
			return HostState::Failed(error.clone());
		}
		if st.starting {
			return HostState::Starting;
		}
		if !st.running {
			return HostState::Stopped;
		}
		HostState::Running {
			id: st.id.map(|id| format!("{id:09}")),
			name: st.name.clone(),
			relay_ok: st.relay_ok,
			session: st.session.as_ref().map(|(id, s)| HostSession {
				id: *id,
				watchers: st.others.len() as u32,
				watching: st
					.others
					.iter()
					.map(|(id, o)| pulsar_console_ui::HostWatcher { id: *id, peer: o.peer.clone(), blocked: o.blocked })
					.collect(),
				..s.clone()
			}),
			otp: (!st.otp.is_empty()).then(|| st.otp.clone()),
			incoming: st.incoming.front().map(|r| pulsar_console_ui::IncomingRequest { id: r.id, peer: r.peer.clone(), pair: r.pair }),
			address: st.address.clone(),
		}
	}

	fn start(&self) {
		{
			let mut st = self.status.lock().unwrap();
			if st.starting || st.running {
				return;
			}
			st.starting = true;
			st.failed = None;
		}
		self.rt.spawn(Self::start_now(self.status.clone(), self.host.clone(), self.events(), self.approver(), host_copies(&self.copies, &self.status, &self.current, Arc::downgrade(&self.host))));
	}

	fn stop(&self) {
		let host = self.host.lock().unwrap().take();
		{
			let mut st = self.status.lock().unwrap();
			st.running = false;
			st.starting = false;
			st.failed = None;
			st.id = None;
			st.session = None;
		st.others.clear();
			st.incoming.clear();
		}
		if let Some(host) = host {
			self.rt.spawn(host.stop());
		}
	}

	fn answer(&self, id: u32, allow: bool, view_only: bool) {
		let answer = match (allow, view_only) {
			(false, _) => Approval::Deny,
			(true, false) => Approval::Allow,
			(true, true) => Approval::ViewOnly,
		};
		if !self.status.lock().unwrap().incoming.answer(id, answer, allow) {
			log!("approval: request {id} is over, its answer is ignored");
		}
	}

	fn access(&self) -> (bool, Option<String>) {
		let config = HostConfig::load(DIR);
		(config.core.unattended_access, (!config.core.connect_password.is_empty()).then(|| config.core.connect_password.clone()))
	}

	fn set_access(&self, unattended: bool, password: Option<String>) {
		let password = password.unwrap_or_default();
		{
			let mut st = self.status.lock().unwrap();
			st.unattended = unattended;
			st.password = password.clone();
		}
		// For the next start too.
		let mut config = HostConfig::load(DIR);
		config.core.unattended_access = unattended;
		config.core.connect_password = password.clone();
		let totp = config.core.totp_secret.clone();
		save(&config);
		let one_time = config.options.one_time_password;
		if let Some(host) = self.host.lock().unwrap().as_ref() {
			host.set_access(unattended, &password, &totp);
			// Unattended access asks for nothing: no one-time password then.
			host.set_one_time_password(one_time && !unattended);
		}
		log!("access: unattended {unattended}, password {}", if password.is_empty() { "none" } else { "set" });
	}

	fn user_picture(&self) -> Option<Vec<u8>> {
		let user = ps5_input::user::foreground().ok().flatten()?;
		std::fs::read(format!("/system_data/priv/cache/profile/0x{user:08X}/avatar.png")).ok()
	}

	fn one_time(&self) -> bool {
		HostConfig::load(DIR).options.one_time_password
	}

	fn start_view_only(&self) -> bool {
		HostConfig::load(DIR).core.start_view_only
	}

	fn set_start_view_only(&self, on: bool) {
		let mut config = HostConfig::load(DIR);
		config.core.start_view_only = on;
		save(&config);
		if let Some(host) = self.host.lock().unwrap().as_ref() {
			host.set_start_view_only(on);
		}
		log!("access: new connections start {}", if on { "without control" } else { "with control" });
	}

	fn set_one_time(&self, on: bool) {
		let mut config = HostConfig::load(DIR);
		config.options.one_time_password = on;
		let unattended = config.core.unattended_access;
		save(&config);
		if let Some(host) = self.host.lock().unwrap().as_ref() {
			host.set_one_time_password(on && !unattended);
		}
		log!("access: one-time password {}", if on { "on" } else { "off" });
	}

	fn relay(&self) -> String {
		HostConfig::load(DIR).core.relay
	}

	fn device_name(&self) -> String {
		device_name()
	}

	fn set_device_name(&self, name: &str) {
		// The name lives in access.json (other keys there stay as they are).
		let path = format!("{DIR}/access.json");
		let mut v = std::fs::read_to_string(&path)
			.ok()
			.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
			.filter(|v| v.is_object())
			.unwrap_or_else(|| serde_json::json!({}));
		let name = name.trim();
		if name.is_empty() {
			v.as_object_mut().unwrap().remove("name");
		} else {
			v["name"] = serde_json::Value::String(name.chars().take(32).collect());
		}
		let _ = std::fs::write(&path, v.to_string());
		let now = device_name();
		self.status.lock().unwrap().name = now.clone();
		log!("device name: {now}");
		// Registration and the LAN beacon carry the name: the host starts again with it.
		self.restart();
	}

	fn set_network(&self, mode: pulsar_console_ui::NetMode, port: u16, mapping: bool) {
		use pulsar_client_engine::pulsar_core::NetworkMode as M;
		let mut config = HostConfig::load(DIR);
		let mode = match mode {
			pulsar_console_ui::NetMode::Auto => M::Auto,
			pulsar_console_ui::NetMode::P2pOnly => M::P2pOnly,
			pulsar_console_ui::NetMode::RelayOnly => M::RelayOnly,
		};
		if config.core.network_mode == mode && config.core.node_port == port && config.core.port_mapping == mapping {
			return;
		}
		config.core.network_mode = mode;
		config.core.node_port = port;
		config.core.port_mapping = mapping;
		save(&config);
		log!("network: {mode:?}, port {port}, port mapping {mapping}");
		self.restart();
	}

	fn set_local_relay(&self, on: bool) {
		let mut config = HostConfig::load(DIR);
		config.core.use_local_relay = on;
		save(&config);
		self.run_local_relay(on);
		self.restart();
	}

	fn kick(&self) {
		let session = self.status.lock().unwrap().session.as_ref().map(|(id, _)| *id);
		if let (Some(id), Some(host)) = (session, self.host.lock().unwrap().as_ref()) {
			host.kick(id);
		}
	}

	fn set_blocked(&self, blocked: bool) {
		let mut st = self.status.lock().unwrap();
		let id = st.session.as_ref().map(|(id, _)| *id);
		if let (Some(id), Some(host)) = (id, self.host.lock().unwrap().as_ref()) {
			let changed = host.set_blocked(id, blocked);
			mark_blocked(&mut st, &changed, blocked);
			log!("hosting: controls {}", if blocked { "blocked" } else { "given back" });
		}
		st.blocked = blocked;
	}

	fn set_session_blocked(&self, id: u64, blocked: bool) {
		let mut st = self.status.lock().unwrap();
		let all = &mut *st;
		let Some((_, s)) = all.session.iter_mut().chain(all.others.iter_mut()).find(|(sid, _)| *sid == id) else { return };
		if let Some(host) = self.host.lock().unwrap().as_ref() {
			// A watcher given the controls plays on devices of its own (the engine seats it at its first input).
			log!("hosting: controls of {} {}", s.peer, if blocked { "blocked" } else { "given" });
			let changed = host.set_blocked(id, blocked);
			mark_blocked(all, &changed, blocked);
		}
	}

	fn send_chat(&self, text: &str) {
		let mut st = self.status.lock().unwrap();
		// Everybody connected reads it: the one who plays and those who watch.
		if let Some(host) = self.host.lock().unwrap().as_ref() {
			for (id, _) in st.session.iter().chain(st.others.iter()) {
				host.say(*id, pulsar_client_engine::pulsar_core::service::DataMsg::Chat(text.to_string()));
			}
		}
		st.chat.push(pulsar_console_ui::ChatLine { mine: true, text: text.to_string() });
	}

	fn pulse(&self, strength: u8) -> bool {
		let st = self.status.lock().unwrap();
		let Some((id, s)) = st.session.as_ref() else { return false };
		if s.view_only || st.blocked {
			return false;
		}
		let (large, small) = [(70, 40), (140, 90), (230, 160)][strength.min(2) as usize];
		self.say_rumble(*id, large, small);
		true
	}

	fn pulse_off(&self) {
		let id = self.status.lock().unwrap().session.as_ref().map(|(id, _)| *id);
		if let Some(id) = id {
			self.say_rumble(id, 0, 0);
		}
	}

	fn new_password(&self) {
		if let Some(host) = self.host.lock().unwrap().as_ref() {
			host.new_one_time_password();
		}
	}

	fn wrong_codes(&self) -> usize {
		self.status.lock().unwrap().wrong_codes
	}

	fn wrong_codes_seen(&self) {
		self.status.lock().unwrap().wrong_codes = 0;
	}

	fn chat(&self) -> Vec<pulsar_console_ui::ChatLine> {
		self.status.lock().unwrap().chat.clone()
	}

	fn set_hosting(&self, max_mbps: u32, audio: bool) {
		let mut config = HostConfig::load(DIR);
		if config.core.transmit_audio == audio {
			// The bitrate cap is read at start (see `start_now`): nothing to save for it.
			log!("hosting: highest bitrate {max_mbps} Mbit/s (next start)");
			return;
		}
		config.core.transmit_audio = audio;
		save(&config);
		log!("hosting: sound {}", if audio { "on" } else { "off" });
	}

	fn local_relay(&self) -> pulsar_console_ui::LocalRelay {
		self.local_relay.lock().unwrap().0.clone()
	}

	fn relay_auth_needed(&self) -> Option<bool> {
		self.status.lock().unwrap().relay_auth
	}

	fn relay_trouble(&self) -> Option<pulsar_console_ui::RelayTrouble> {
		self.status.lock().unwrap().relay_trouble
	}

	fn relay_signed_in(&self) -> bool {
		let config = HostConfig::load(DIR);
		config.core.relay_key_for(&config.core.relay).is_some()
	}

	fn relay_sign_in(&self, password: &str, code: Option<&str>) {
		log!("relay sign-in: password given, code {}", if code.is_some() { "given" } else { "none" });
		{
			let mut st = self.status.lock().unwrap();
			st.relay_creds = Some((password.to_string(), code.map(str::to_string)));
			st.relay_auth = None;
			st.relay_trouble = None;
		}
		self.restart();
	}

	fn paired_devices(&self) -> Vec<pulsar_console_ui::PairedDevice> {
		use pulsar_host_engine::pairing;
		let left = pairing::left_blocked(DIR).into_iter().map(|d| (d, true));
		let mut list: Vec<_> = pairing::paired_devices(DIR)
			.into_iter()
			.map(|d| (d, false))
			.chain(left)
			.map(|(d, left)| pulsar_console_ui::PairedDevice {
				last_seen_unix: d.last_seen.max(d.paired_at) / 1000,
				key: d.key,
				name: d.name,
				id: d.id,
				blocked: d.blocked,
				left,
			})
			.collect();
		list.sort_by(|a, b| b.last_seen_unix.cmp(&a.last_seen_unix));
		list
	}

	fn public_key(&self) -> Option<[u8; 32]> {
		self.host.lock().unwrap().as_ref().map(|h| h.public_key())
	}

	fn totp(&self) -> bool {
		!HostConfig::load(DIR).core.totp_secret.trim().is_empty()
	}

	fn set_totp(&self, secret: Option<String>) {
		let mut config = HostConfig::load(DIR);
		config.core.totp_secret = secret.unwrap_or_default();
		save(&config);
		let (unattended, password, totp) =
			(config.core.unattended_access, config.core.connect_password.clone(), config.core.totp_secret.clone());
		if let Some(host) = self.host.lock().unwrap().as_ref() {
			host.set_access(unattended, &password, &totp);
		}
		log!("two-factor code: {}", if totp.is_empty() { "off" } else { "on" });
	}

	fn give_back_paired(&self, key: &str) {
		let mut st = self.status.lock().unwrap();
		match self.host.lock().unwrap().as_ref() {
			Some(host) => {
				let changed = host.give_back(key);
				mark_blocked(&mut st, &changed, false);
			}
			None => pulsar_host_engine::pairing::give_back(DIR, key),
		}
		log!("paired device: controls given back");
	}

	fn forget_paired(&self, key: Option<&str>) {
		use pulsar_host_engine::pairing;
		let n = match (self.host.lock().unwrap().as_ref(), key) {
			// Ends their sessions too.
			(Some(host), key) => {
				let n = host.forget_paired(key);
				// "Forget all" starts over with everybody; one removal leaves the other devices alone.
				if key.is_none() {
					host.forget_grace();
				}
				n
			}
			(None, key) => {
				// What they were copying goes along (a running host sees to that itself).
				match key {
					Some(k) => self.copies.forget_peer(k),
					None => pairing::paired_devices(DIR).iter().for_each(|d| self.copies.forget_peer(&d.key)),
				}
				match key {
					Some(k) => pairing::forget(DIR, k) as usize,
					None => pairing::forget_all(DIR),
				}
			}
		};
		// Off the list once the sessions are over, which may take a while.
		let copies = self.copies.clone();
		self.rt.spawn(async move {
			for secs in [2, 12] {
				tokio::time::sleep(Duration::from_secs(secs)).await;
				let copies = copies.clone();
				let _ = tokio::task::spawn_blocking(move || copies.forgotten()).await;
			}
		});
		log!("paired devices forgotten: {n}");
	}

	fn set_relay(&self, relay: &str) {
		let mut config = HostConfig::load(DIR);
		if config.core.relay == relay {
			return;
		}
		config.core.relay = relay.to_string();
		save(&config);
		log!("relay: {relay}");
		self.restart();
	}
}

impl HostManager {
	/// Starts or stops the relay on this console (on its usual port, for the whole network).
	fn run_local_relay(&self, on: bool) {
		let mut slot = self.local_relay.lock().unwrap();
		if let Some(task) = slot.1.take() {
			task.abort();
		}
		if !on {
			slot.0 = pulsar_console_ui::LocalRelay::Off;
			log!("local relay: off");
			return;
		}
		slot.0 = pulsar_console_ui::LocalRelay::Starting;
		let state = self.local_relay.clone();
		let task = self.rt.spawn(async move {
			let port = crate::app::LOCAL_RELAY_PORT;
			match pulsar_relay::Relay::bind(([0, 0, 0, 0], port).into()).await {
				Ok(relay) => {
					let bound = relay.local_addr().map(|a| a.port()).unwrap_or(port);
					let addr = match local_ip() {
						Some(ip) => format!("{ip}:{bound}"),
						None => format!("port {bound}"),
					};
					log!("local relay: on at {addr}");
					state.lock().unwrap().0 = pulsar_console_ui::LocalRelay::On(addr);
					if let Err(e) = relay.run().await {
						log!("local relay stopped: {e}");
						state.lock().unwrap().0 = pulsar_console_ui::LocalRelay::Failed(e.to_string());
					}
				}
				Err(e) => {
					log!("local relay: bind failed: {e}");
					state.lock().unwrap().0 = pulsar_console_ui::LocalRelay::Failed(e.to_string());
				}
			}
		});
		slot.1 = Some(task);
	}

	/// A host that runs, or that failed (perhaps on the old relay), starts again with the saved
	/// settings.
	fn restart(&self) {
		{
			let mut st = self.status.lock().unwrap();
			if !(st.running || st.starting || st.failed.is_some()) {
				return;
			}
			st.running = false;
			st.starting = true;
			st.failed = None;
			st.id = None;
			st.relay_ok = false;
			// (Of the relay before, perhaps: this start hears for itself.)
			st.relay_trouble = None;
			st.session = None;
		st.others.clear();
			st.incoming.clear();
		}
		let old = self.host.lock().unwrap().take();
		let (status, slot, events, approver) = (self.status.clone(), self.host.clone(), self.events(), self.approver());
		let copies = host_copies(&self.copies, &self.status, &self.current, Arc::downgrade(&self.host));
		self.rt.spawn(async move {
			// The old host first: it holds the node's port.
			if let Some(old) = old {
				old.stop().await;
			}
			Self::start_now(status, slot, events, approver, copies).await;
		});
	}
}

/// The payload's stop signal (set while it runs): the app's "Close Pulsar" with "Also stop hosting" uses it.
static QUIT_SIGNAL: std::sync::OnceLock<Arc<tokio::sync::Notify>> = std::sync::OnceLock::new();

/// After an update: the installed `host.elf` goes to the ELF loader, which starts it; the new payload asks this
/// one to quit (as any newer payload does).
pub(crate) fn start_new_payload() {
	let path = format!("{}/payloads/host.elf", crate::update::APP_DIR);
	let elf = match std::fs::read(&path) {
		Ok(b) => b,
		Err(e) => {
			log!("update: cannot read {path}: {e}");
			return;
		}
	};
	match std::net::TcpStream::connect(("127.0.0.1", 9021)) {
		Ok(mut s) => {
			use std::io::Write;
			match s.write_all(&elf) {
				Ok(()) => log!("update: the new payload ({} bytes) went to the loader", elf.len()),
				Err(e) => log!("update: sending the new payload: {e}"),
			}
		}
		Err(e) => log!("update: no ELF loader on port 9021 ({e}); the app starts the new payload when it opens"),
	}
}

/// Stops this payload: hosting, the local relay, everything (the title starts it again when it opens).
pub(crate) fn request_quit() {
	if let Some(q) = QUIT_SIGNAL.get() {
		q.notify_waiters();
		q.notify_one();
	}
}

async fn run(listener: TcpListener) -> Result<(), String> {
	listener.set_nonblocking(true).map_err(|e| e.to_string())?;
	let listener = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
	// The title's terminal connects here; a newer payload says quit here.
	let quit = Arc::new(tokio::sync::Notify::new());
	let _ = QUIT_SIGNAL.set(quit.clone());
	let current: crate::terminal::Current = Arc::new(Mutex::new(None));
	let status = Arc::new(Mutex::new(Status::default()));
	let host = Arc::new(Mutex::new(None));
	let copies = Copies::new(std::path::Path::new(DIR));
	let manager = Arc::new(HostManager {
		copies: copies.clone(),
		status,
		host,
		current: current.clone(),
		rt: tokio::runtime::Handle::current(),
		local_relay: Arc::new(Mutex::new((pulsar_console_ui::LocalRelay::Off, None))),
	});
	// The Remote Play registration that lets clients wake the console (its own thread when one is needed).
	crate::wake::start(std::path::Path::new(DIR));
	if HostConfig::load(DIR).core.use_local_relay {
		manager.run_local_relay(true);
	}
	// A payload sent on its own is a host; with the app, its "host when the app starts" setting decides.
	let (settings, _) = crate::app::load(std::path::Path::new(DIR));
	if settings.host_autostart {
		manager.start();
	} else {
		log!("hosting is off in the app's settings: not started");
	}
	let (events_tx, events_rx) = tokio::sync::mpsc::channel(256);
	let serve = tokio::spawn(crate::terminal::serve(listener, current.clone(), events_tx, quit.clone()));
	let mode = std::fs::read_to_string(format!("{DIR}/demo")).map(|t| t.trim().to_string()).unwrap_or_default();
	let demo = mode == "1";
	let mut events_rx = events_rx;
	if mode == "exit" {
		log!("{DIR}/demo holds exit: the running title is told to close");
		crate::demo::close_title(&current, &mut events_rx).await;
	}
	let brain: tokio::task::JoinHandle<()> = if demo {
		log!("demo mode ({DIR}/demo holds 1): the app shows the test pattern and the demo stream");
		tokio::spawn(crate::demo::run(current, events_rx))
	} else {
		let options = Options { dir: DIR.into(), console_name: device_name(), version: env!("CARGO_PKG_VERSION").to_string(), copies };
		tokio::spawn(crate::app::run(current, events_rx, manager.clone(), options))
	};
	quit.notified().await;
	serve.abort();
	brain.abort();
	manager.stop_now().await;
	Ok(())
}

#[no_mangle]
pub extern "C" fn pulsar_main(summary: *mut c_char, cap: usize) -> i32 {
	let _ = std::fs::create_dir_all(DIR);
	crate::logging::start(&format!("{DIR}/host.log"));
	log!("pulsar host {} starting, firmware {:#x}", env!("CARGO_PKG_VERSION"), ps5_avcap::firmware());
	ps5_avcap::set_logger(|line| crate::logging::line(line));
	let result = match claim_port() {
		None => Err("another Pulsar payload is running and did not quit".to_string()),
		// `demo` holding `quit`: take the port from a running payload and leave, so that nothing runs.
		Some(_) if std::fs::read_to_string(format!("{DIR}/demo")).is_ok_and(|t| t.trim() == "quit") => Ok(()),
		Some(listener) => match tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build() {
			Ok(rt) => rt.block_on(run(listener)),
			Err(e) => Err(format!("runtime: {e}")),
		},
	};
	let text = match &result {
		Ok(()) => "Pulsar host stopped".to_string(),
		Err(e) => format!("Pulsar host: {e}"),
	};
	log!("{text}");
	let bytes = text.as_bytes();
	if !summary.is_null() && cap > 0 {
		let n = bytes.len().min(cap - 1);
		// SAFETY: the caller's buffer holds `cap` bytes.
		unsafe {
			std::ptr::copy_nonoverlapping(bytes.as_ptr(), summary as *mut u8, n);
			*summary.add(n) = 0;
		}
	}
	result.is_err() as i32
}
