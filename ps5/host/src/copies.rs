//! Files and folders on their way between this console and other devices (pulsar-core's `transfer`), for the screens
//! and the notifications: with the devices connected to this console's host, and with the hosts it streams from.
//!
//! What comes in is saved in the folder a client chose in the file manager, else in `received/` in the app's folder:
//! folders with their structure, never over something that is there. What is needed to go on after a dropped connection, rest mode or a restart is in `transfers/`: apart for
//! the host and the client, and by the other device's key, so no device sees or finishes another one's copy.
//!
//! There is no limit on size or number: people copy whole games to their own console.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pulsar_client_engine::pulsar_core::transfer::{self, Config, Peer, Reason, State, Status, Transfers};
use pulsar_host_engine::{copies::stored_folder, journal, Place, Trouble};
use pulsar_console_ui::{CopyAction, CopyReason, CopyState, FileCopy, Received};

/// Copies shown. The ones under way come first; an old device sends a folder as thousands of single files.
const SHOWN: usize = 64;
/// Something that repeats per file (an old device's folder) is told once in this time.
const TELL_EVERY: Duration = Duration::from_secs(10);
/// What nobody went on with for this long is dropped, its half files too.
const KEPT: Duration = Duration::from_secs(14 * 24 * 3600);

/// Whom a copy is with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
	/// A device connected to this console's host.
	Host,
	/// A host this console is connected to.
	Client,
}

/// What an app does with a status besides showing the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
	/// A copy got into a new state.
	Copy(FileCopy),
	/// Single files came from a device that sends them one by one: how many since the last news, and the last one.
	Files(usize, String),
	/// That device learns only by a chat line that its file did not arrive.
	Tell(&'static str),
}

struct Session {
	/// The other device's name and key (hex).
	name: String,
	peer: String,
	transfers: Transfers,
	/// When its user was told of a lost file.
	told: Option<Instant>,
}

struct Entry {
	side: Side,
	/// The transfer's id, the other device's key, and the session that reported last.
	id: String,
	peer: String,
	session: Option<u64>,
	copy: FileCopy,
}

impl Entry {
	fn over(&self) -> bool {
		matches!(self.copy.state, CopyState::Done | CopyState::Failed(_))
	}
}

#[derive(Default)]
struct All {
	sessions: HashMap<(Side, u64), Session>,
	/// By the key the screens know a copy by; the newest has the highest.
	entries: BTreeMap<u64, Entry>,
	/// The same by who reports it.
	keys: HashMap<(Side, String, String), u64>,
	last: u64,
	/// Entries that are over.
	over: usize,
	/// What the screens show, made when they ask, and when that was.
	shown: Option<(Instant, Arc<Vec<FileCopy>>)>,
	received: HashMap<Side, Received>,
	/// Single files since the last news of them, and when that was.
	files: (usize, Option<Instant>),
	/// The other devices' names by their keys.
	names: BTreeMap<String, String>,
}

pub struct Copies {
	dir: PathBuf,
	all: Mutex<All>,
	next_session: AtomicU64,
}

impl Copies {
	/// `dir`: the app's folder. Lists what an earlier run left unfinished.
	pub fn new(dir: &Path) -> Arc<Self> {
		let copies = Copies { dir: dir.to_path_buf(), all: Mutex::default(), next_session: AtomicU64::new(0) };
		let mut all = All {
			names: std::fs::read(copies.names_file()).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default(),
			..All::default()
		};
		for side in [Side::Client, Side::Host] {
			let state = copies.state_dir(side);
			transfer::sweep(&state, KEPT);
			let folder = stored_folder(&state);
			for s in transfer::stored(&state) {
				let why = if s.paused { CopyReason::User } else { CopyReason::Connection };
				let peer = all.names.get(&s.peer).cloned().unwrap_or_default();
				let folder = if s.outgoing { None } else { Some(folder(&s.peer, &s.id).unwrap_or_else(|| copies.received_dir())) };
				let folder = shown(folder);
				let copy = FileCopy { name: s.name, peer, folder, outgoing: s.outgoing, state: CopyState::Paused(why), ..FileCopy::default() };
				all.add(side, &s.peer, &s.id, copy);
			}
		}
		*copies.all.lock().unwrap() = all;
		Arc::new(copies)
	}

	/// Where received files go that nobody chose a folder for.
	pub fn received_dir(&self) -> PathBuf {
		self.dir.join("received")
	}

	/// What is needed to go on with a copy. Private to the app.
	pub fn state_dir(&self, side: Side) -> PathBuf {
		self.dir.join("transfers").join(match side {
			Side::Host => "host",
			Side::Client => "client",
		})
	}

	fn names_file(&self) -> PathBuf {
		self.dir.join("transfers").join("names.json")
	}

	/// A session with the device `peer` (its key) can copy from now on.
	pub fn started(&self, side: Side, session: u64, peer: String, name: String, transfers: Transfers) {
		let mut all = self.all.lock().unwrap();
		all.sessions.insert((side, session), Session { name: name.clone(), peer: peer.clone(), transfers, told: None });
		all.shown = None;
		self.name(&mut all, &peer, name);
	}

	/// The device of a session said its name.
	pub fn named(&self, side: Side, session: u64, name: &str) {
		let mut all = self.all.lock().unwrap();
		let Some(s) = all.sessions.get_mut(&(side, session)) else { return };
		s.name = name.to_string();
		let peer = s.peer.clone();
		self.name(&mut all, &peer, name.to_string());
	}

	fn name(&self, all: &mut All, peer: &str, name: String) {
		if peer.is_empty() || name.is_empty() || all.names.get(peer) == Some(&name) {
			return;
		}
		all.names.insert(peer.to_string(), name.clone());
		all.shown = None;
		all.entries.values_mut().filter(|e| e.peer == peer).for_each(|e| e.copy.peer = name.clone());
		self.save_names(all);
	}

	/// Only names of devices with a copy: the file does not grow with every device ever seen.
	fn save_names(&self, all: &All) {
		let used: BTreeMap<_, _> = all.names.iter().filter(|(k, _)| all.entries.values().any(|e| e.peer == **k)).collect();
		let path = self.names_file();
		if used.is_empty() && !path.exists() {
			return;
		}
		let text = serde_json::to_vec(&used).unwrap_or_default();
		let _ = path.parent().map(std::fs::create_dir_all);
		if let Err(e) = std::fs::write(&path, text) {
			log!("files: the devices' names could not be saved: {e}");
		}
	}

	/// The session is over. (What it was copying says so itself.)
	pub fn ended(&self, side: Side, session: u64) {
		let mut all = self.all.lock().unwrap();
		all.sessions.remove(&(side, session));
		all.shown = None;
	}

	/// How a copy is going, and into which folder. Called from its thread, a few times a second.
	pub fn status(&self, side: Side, session: u64, s: Status, place: Place) -> Vec<News> {
		let mut all = self.all.lock().unwrap();
		let all = &mut *all;
		let at = (side, s.peer.clone(), s.id.clone());
		let known = all.keys.get(&at).copied();
		// A last word of a dead session about a copy that goes on in a new one.
		if let Some(now) = known.and_then(|k| all.entries[&k].session) {
			if now != session && all.sessions.contains_key(&(side, now)) && !all.sessions.contains_key(&(side, session)) {
				return Vec::new();
			}
		}
		let live = all.sessions.get(&(side, session));
		// (It is only looked into what a device can do when something is to be sent to it.)
		let single = !s.outgoing && live.is_some_and(|l| l.transfers.peer() != Peer::New);
		let copy = FileCopy {
			key: known.unwrap_or_default(),
			name: s.name.clone(),
			peer: live.map(|l| l.name.clone()).or_else(|| all.names.get(&s.peer).cloned()).unwrap_or_default(),
			folder: shown(place.folder),
			outgoing: s.outgoing,
			hosting: side == Side::Host,
			state: match (state(s.state), place.trouble) {
				(CopyState::Paused(_), Some(t)) => CopyState::Paused(trouble(t)),
				(CopyState::Failed(_), Some(t)) => CopyState::Failed(trouble(t)),
				(state, _) => state,
			},
			files: s.files,
			bytes: s.bytes,
			files_total: s.files_total,
			bytes_total: s.bytes_total,
			bytes_per_s: s.bytes_per_s,
			left_out: s.problem_count + s.links,
			can_pause: false,
		};
		all.shown = None;
		let (key, before) = match known {
			Some(key) => (key, all.entries.get(&key).map(|e| e.copy.state)),
			None => {
				let key = all.add(side, &s.peer, &s.id, copy.clone());
				self.save_names(all);
				(key, None)
			}
		};
		let was_over = all.entries.get(&key).is_some_and(Entry::over);
		let mut news = Vec::new();
		let now = copy.state;
		if let Some(e) = all.entries.get_mut(&key) {
			e.copy = FileCopy { key, ..copy.clone() };
			e.session = Some(session);
			all.over = all.over + e.over() as usize - was_over as usize;
		}
		// Its user reads why in the chat, each time it is tried: the transfer itself has only a general reason.
		if let (Some(t), CopyState::Paused(_) | CopyState::Failed(_)) = (place.trouble, now) {
			news.push(News::Tell(cannot_save(t, matches!(now, CopyState::Paused(_)))));
		}
		if before == Some(now) {
			return news;
		}
		// (Single files are logged when they are over: there may be thousands.)
		if !single || !matches!(now, CopyState::Waiting | CopyState::Running) {
			log!("files: {:?} {} {}: {now:?}, {} bytes, {} left out", side, if s.outgoing { "to" } else { "from" }, copy.name, s.bytes, copy.left_out);
			for p in s.problems.iter().filter(|_| matches!(now, CopyState::Done)) {
				log!("files: left out: {p:?}");
			}
		}
		if now == CopyState::Done && !s.outgoing {
			let received = all.received.entry(side).or_default();
			received.count += s.files.max(1) as usize;
			received.last = Some(copy.name.clone());
			// Windows has no such bit to send along, and the console starts nothing without it.
			let state_dir = self.state_dir(side);
			std::thread::spawn(move || journal::top_items(&state_dir, &s).iter().for_each(|p| executable(p)));
			if single {
				// One of many, perhaps: counted, and told now and then.
				all.remove(key);
				all.files.0 += 1;
				if all.files.1.is_none_or(|at| at.elapsed() >= TELL_EVERY) {
					all.files.1 = Some(Instant::now());
					news.push(News::Files(std::mem::take(&mut all.files.0), copy.name));
				}
				return news;
			}
		}
		if single {
			if let (CopyState::Failed(why), Some(l)) = (now, all.sessions.get_mut(&(side, session))) {
				if l.told.is_none_or(|at| at.elapsed() >= TELL_EVERY) {
					l.told = Some(Instant::now());
					news.push(News::Tell(not_received(why)));
					news.push(News::Copy(copy));
				}
			}
		} else if !(before.is_some_and(|b| b != CopyState::Waiting) && now == CopyState::Running) {
			// (Going on after a pause is no news.)
			news.push(News::Copy(copy));
		}
		all.trim();
		news
	}

	/// What the screens show, newest first.
	pub fn list(&self) -> Arc<Vec<FileCopy>> {
		let mut all = self.all.lock().unwrap();
		// (What the other side can do turns up without a word.)
		if let Some((_, shown)) = all.shown.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(1)) {
			return shown.clone();
		}
		let going = all.entries.values().rev().filter(|e| !e.over());
		let over = all.entries.values().rev().filter(|e| e.over());
		let mut list: Vec<FileCopy> = going
			.chain(over)
			.take(SHOWN)
			.map(|e| {
				let can_pause = !e.over() && all.session_of(e).is_some_and(|s| s.transfers.peer() == Peer::New);
				FileCopy { can_pause, ..e.copy.clone() }
			})
			.collect();
		list.sort_by_key(|c| std::cmp::Reverse(c.key));
		let list = Arc::new(list);
		all.shown = Some((Instant::now(), list.clone()));
		list
	}

	/// The files that came in with the devices connected now.
	pub fn received(&self, side: Side) -> Received {
		self.all.lock().unwrap().received.get(&side).cloned().unwrap_or_default()
	}

	/// Counts from none again, for another device.
	pub fn reset_received(&self, side: Side) {
		self.all.lock().unwrap().received.remove(&side);
	}

	/// What the user asked for.
	pub fn act(&self, key: u64, what: CopyAction) {
		let mut all = self.all.lock().unwrap();
		let Some(e) = all.entries.get(&key) else { return };
		log!("files: {what:?} {}", e.copy.name);
		let session = all.session_of(e);
		match (what, session) {
			(CopyAction::Pause, Some(s)) => s.transfers.pause(&e.id),
			(CopyAction::Resume, Some(s)) => s.transfers.resume(&e.id),
			(CopyAction::Cancel, Some(s)) => {
				s.transfers.cancel(&e.id);
				// One left from before may not be known to the session, which then says nothing about it.
				if matches!(e.copy.state, CopyState::Paused(_)) {
					all.remove(key);
				}
			}
			(CopyAction::Cancel, None) => {
				transfer::discard(&self.state_dir(e.side), &e.peer, &e.id);
				all.remove(key);
			}
			(CopyAction::Remove, _) if e.over() => all.remove(key),
			_ => {}
		}
		all.shown = None;
	}

	/// The pairing of the device with this key (hex) was removed while no host ran: nothing of it goes on.
	pub fn forget_peer(&self, peer: &str) {
		let key: Option<Vec<u8>> = (0..peer.len()).step_by(2).map(|i| u8::from_str_radix(peer.get(i..i + 2)?, 16).ok()).collect();
		if let Some(key) = key.and_then(|k| <[u8; 32]>::try_from(k).ok()) {
			transfer::forget_peer(&self.state_dir(Side::Host), &key);
		}
	}

	/// Pairings with this console's host were removed, and what their devices were copying with them: off the list with
	/// what is not kept any more.
	pub fn forgotten(&self) {
		let kept = transfer::stored(&self.state_dir(Side::Host));
		let mut all = self.all.lock().unwrap();
		let gone = |e: &Entry| {
			e.side == Side::Host && !e.over() && all.session_of(e).is_none() && !kept.iter().any(|s| s.id == e.id && s.peer == e.peer)
		};
		let gone: Vec<u64> = all.entries.iter().filter(|(_, e)| gone(e)).map(|(k, _)| *k).collect();
		gone.into_iter().for_each(|k| all.remove(k));
		all.shown = None;
	}

	/// The transfers of one connect to a host. `name`: how the user knows it. `news`: from a thread of the transfer.
	pub fn client(self: &Arc<Self>, name: String, news: impl Fn(News) + Send + Sync + 'static) -> pulsar_client_engine::Copies {
		let session = self.next_session.fetch_add(1, Ordering::Relaxed);
		// Whether this console may copy is the host's to say; what the host sends is taken, as ever.
		let mut config = Config::new(self.state_dir(Side::Client));
		let received = self.received_dir();
		config.accept = Arc::new(move |_| Ok(received.clone()));
		let copies = self.clone();
		let into = self.received_dir();
		config.on_status = Arc::new(move |s| {
			let folder = (!s.outgoing).then(|| into.clone());
			copies.status(Side::Client, session, s, Place { folder, trouble: None }).into_iter().for_each(&news)
		});
		let copies = self.clone();
		let on_session = Arc::new(move |s| match s {
			Some((peer, transfers)) => copies.started(Side::Client, session, peer, name.clone(), transfers),
			None => copies.ended(Side::Client, session),
		});
		pulsar_client_engine::Copies { config, on_session }
	}
}

impl All {
	fn add(&mut self, side: Side, peer: &str, id: &str, copy: FileCopy) -> u64 {
		self.last += 1;
		let key = self.last;
		self.keys.insert((side, peer.to_string(), id.to_string()), key);
		let copy = FileCopy { key, hosting: side == Side::Host, ..copy };
		let entry = Entry { side, id: id.to_string(), peer: peer.to_string(), session: None, copy };
		self.over += entry.over() as usize;
		self.entries.insert(key, entry);
		key
	}

	fn remove(&mut self, key: u64) {
		if let Some(e) = self.entries.remove(&key) {
			self.over -= e.over() as usize;
			self.keys.remove(&(e.side, e.peer, e.id));
		}
		self.shown = None;
	}

	/// The oldest ones that are over go when there are too many.
	fn trim(&mut self) {
		while self.over > SHOWN {
			let Some(key) = self.entries.iter().find(|(_, e)| e.over()).map(|(k, _)| *k) else { return };
			self.remove(key);
		}
	}

	/// A session through which something can be done about a copy: its own, or a later one with the same device.
	fn session_of(&self, e: &Entry) -> Option<&Session> {
		let own = e.session.and_then(|s| self.sessions.get(&(e.side, s)));
		own.or_else(|| self.sessions.iter().find(|(k, s)| k.0 == e.side && !e.peer.is_empty() && s.peer == e.peer).map(|(_, s)| s))
	}
}

fn state(s: State) -> CopyState {
	match s {
		State::Waiting => CopyState::Waiting,
		State::Running => CopyState::Running,
		State::Paused(r) => CopyState::Paused(reason(r)),
		State::Failed(r) => CopyState::Failed(reason(r)),
		State::Done => CopyState::Done,
	}
}

fn reason(r: Reason) -> CopyReason {
	match r {
		Reason::Cancelled => CopyReason::Cancelled,
		Reason::Paused => CopyReason::User,
		Reason::Disconnected => CopyReason::Connection,
		Reason::NoControl => CopyReason::NoControl,
		Reason::NoSpace => CopyReason::NoSpace,
		Reason::Refused => CopyReason::Refused,
		Reason::Busy => CopyReason::Busy,
		Reason::DiskError => CopyReason::Disk,
		Reason::NotFound => CopyReason::Gone,
		Reason::Corrupt => CopyReason::Damaged,
		Reason::Incomplete => CopyReason::Lost,
		Reason::PeerTooOld => CopyReason::PeerTooOld,
		Reason::Protocol | Reason::Unreadable | Reason::Changed | Reason::BadName | Reason::Other => CopyReason::Other,
	}
}

fn shown(folder: Option<PathBuf>) -> String {
	folder.map(|f| f.display().to_string()).unwrap_or_default()
}

fn trouble(t: Trouble) -> CopyReason {
	match t {
		Trouble::ReadOnly => CopyReason::ReadOnly,
		Trouble::NoFolder => CopyReason::NoFolder,
		Trouble::NoDrive => CopyReason::NoDrive,
	}
}

/// For the user whose copy does not go into the folder they chose (English, as below).
fn cannot_save(t: Trouble, paused: bool) -> &'static str {
	match (t, paused) {
		(Trouble::ReadOnly, _) => "Not copied: nothing can be saved in this folder of the PS5. Choose another one.",
		(Trouble::NoFolder, false) => "Not copied: the PS5 has no such folder. Choose another one.",
		(Trouble::NoFolder, true) => "The copy stopped: its folder on the PS5 is gone. Put it back, then continue.",
		(Trouble::NoDrive, false) => "Not copied: that drive is not connected to the PS5.",
		(Trouble::NoDrive, true) => "The copy stopped: the drive is not connected to the PS5. Connect it again, then continue.",
	}
}

/// For the user of an older Pulsar that sent a file (English, as everything a host says to its clients).
fn not_received(why: CopyReason) -> &'static str {
	match why {
		CopyReason::NoSpace => "File not received: it does not fit the free storage of this PS5.",
		CopyReason::Lost => "File not received: parts of it were lost on the way. Send it again.",
		CopyReason::Refused | CopyReason::NoControl => "File not received: you have no control of this PS5.",
		CopyReason::Cancelled => "File not received: it was cancelled on this PS5.",
		CopyReason::Busy => "File not received: too many files at once. Send it again later.",
		_ => "File not received: this PS5 could not save it.",
	}
}

/// Every file of a received copy may be started, as installers on the console expect. (Links are left alone.)
#[cfg(unix)]
fn executable(path: &Path) {
	use std::os::unix::fs::PermissionsExt;
	let mut left = vec![path.to_path_buf()];
	while let Some(path) = left.pop() {
		let Ok(m) = std::fs::symlink_metadata(&path) else { continue };
		if m.is_dir() {
			left.extend(std::fs::read_dir(&path).into_iter().flatten().flatten().map(|e| e.path()));
		} else if m.is_file() && m.permissions().mode() & 0o111 != 0o111 {
			let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
		}
	}
}

#[cfg(not(unix))]
fn executable(_path: &Path) {}

#[cfg(test)]
mod tests {
	use super::*;

	fn dir(name: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("pulsar-copies-{}-{name}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		dir
	}

	fn status(id: &str, state: State) -> Status {
		Status {
			id: id.into(),
			peer: "ab".repeat(32),
			outgoing: false,
			name: format!("Game {id}"),
			state,
			files: 3,
			bytes: 10,
			files_total: Some(5),
			bytes_total: Some(20),
			bytes_per_s: 0,
			current: String::new(),
			problems: Vec::new(),
			problem_count: 0,
			links: 0,
			saved_as: None,
			confirmed: true,
		}
	}

	#[test]
	fn a_copy_is_one_row_and_tells_its_changes_once() {
		let dir = dir("row");
		let copies = Copies::new(&dir);
		let mut news = Vec::new();
		for state in [State::Waiting, State::Running, State::Running, State::Paused(Reason::Disconnected), State::Running, State::Done] {
			news.extend(copies.status(Side::Host, 1, status("a", state), Place::default()));
			assert_eq!(copies.list().len(), 1);
		}
		let states: Vec<CopyState> = news.iter().map(|n| if let News::Copy(c) = n { c.state } else { panic!("{n:?}") }).collect();
		assert_eq!(states, [CopyState::Waiting, CopyState::Running, CopyState::Paused(CopyReason::Connection), CopyState::Done]);
		assert_eq!(copies.received(Side::Host), Received { count: 3, last: Some("Game a".into()) });
		assert_eq!(copies.received(Side::Client), Received::default());
		let key = copies.list()[0].key;
		copies.act(key, CopyAction::Remove);
		assert!(copies.list().is_empty());
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn the_list_is_bounded_and_never_drops_one_under_way() {
		let dir = dir("bounded");
		let copies = Copies::new(&dir);
		copies.status(Side::Host, 1, status("first", State::Running), Place::default());
		for i in 0..1000 {
			copies.status(Side::Host, 1, status(&i.to_string(), State::Failed(Reason::DiskError)), Place::default());
		}
		let list = copies.list();
		assert_eq!(list.len(), SHOWN);
		assert_eq!(list.last().map(|c| c.state), Some(CopyState::Running), "the oldest, and still there");
		assert_eq!(copies.all.lock().unwrap().entries.len(), SHOWN + 1);
		assert_eq!(copies.all.lock().unwrap().keys.len(), SHOWN + 1);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn the_two_sides_and_other_devices_do_not_mix() {
		let dir = dir("sides");
		let copies = Copies::new(&dir);
		copies.status(Side::Host, 1, status("a", State::Running), Place::default());
		copies.status(Side::Client, 1, status("a", State::Running), Place::default());
		copies.status(Side::Host, 2, Status { peer: "cd".repeat(32), ..status("a", State::Running) }, Place::default());
		assert_eq!(copies.list().len(), 3);
		assert_ne!(copies.state_dir(Side::Host), copies.state_dir(Side::Client));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[cfg(unix)]
	#[test]
	fn a_received_game_can_be_started_and_links_are_left_alone() {
		use std::os::unix::fs::{symlink, PermissionsExt};
		let dir = dir("mode");
		let game = dir.join("game/sub");
		std::fs::create_dir_all(&game).unwrap();
		let outside = dir.join("outside");
		for f in [&outside, &game.join("eboot.bin")] {
			std::fs::write(f, b"x").unwrap();
			std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o644)).unwrap();
		}
		symlink(&outside, game.join("link")).unwrap();
		executable(&dir.join("game"));
		let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
		assert_eq!((mode(&game.join("eboot.bin")), mode(&outside)), (0o755, 0o644));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_copy_shows_its_folder_and_what_is_wrong_with_it() {
		let dir = dir("place");
		let copies = Copies::new(&dir);
		let usb = |trouble| Place { folder: Some("/mnt/usb0/games".into()), trouble };
		copies.status(Side::Host, 1, status("a", State::Running), usb(None));
		assert_eq!(copies.list()[0].folder, "/mnt/usb0/games");
		// The core's reason is a general one; the user of the other device reads this one in the chat, each time.
		for _ in 0..2 {
			let news = copies.status(Side::Host, 1, status("a", State::Paused(Reason::DiskError)), usb(Some(Trouble::NoDrive)));
			assert!(matches!(news[0], News::Tell(t) if t.contains("drive is not connected")), "{news:?}");
			assert_eq!(copies.list()[0].state, CopyState::Paused(CopyReason::NoDrive));
		}
		let news = copies.status(Side::Host, 1, status("b", State::Failed(Reason::Refused)), usb(Some(Trouble::ReadOnly)));
		assert!(matches!(&news[..], [News::Tell(_), News::Copy(c)] if c.state == CopyState::Failed(CopyReason::ReadOnly)), "{news:?}");
		let _ = std::fs::remove_dir_all(&dir);
	}
}
