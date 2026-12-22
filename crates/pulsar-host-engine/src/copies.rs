//! File transfers with the clients (pulsar-core's `transfer`): who may copy, and into which folder.
//!
//! A client with control copies into any folder the file manager shows ([`FsRoots`]), without a limit on size. What it
//! names is resolved to the real folder and checked before anything is written: it is there, it is not one of the
//! private ones, it can be written to, and a drive it is on is connected. Without a named folder a copy goes to
//! [`Copies::received`].
//!
//! The core keeps a transfer's half files in the target folder, so finishing is a rename on the target's own file
//! system, and it asks that file system for free space. It goes on with a stored transfer without asking for the folder
//! again, though, and a mount point stays behind as an ordinary folder when its drive is pulled out. So the file system
//! a copy began on is remembered here ([`Volume`]), and a copy whose drive is gone is stopped, not continued next to it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use pulsar_core::transfer::{self, Config, Offer, Reason, State, Status, Transfers};
use pulsar_core::Session;
use serde::{Deserialize, Serialize};

use crate::files::FsRoots;
use crate::journal;

/// The file system a folder is on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Volume {
	/// Where it is mounted.
	pub mount: PathBuf,
	/// Its size in bytes: tells two drives in the same port apart.
	pub size: u64,
}

/// See [`Copies::volume`].
pub type VolumeOf = Arc<dyn Fn(&Path) -> Option<Volume> + Send + Sync>;

/// Why a target folder cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
	/// Nothing can be written there (a system partition, a mounted image).
	ReadOnly,
	/// There is no such folder for a client.
	NoFolder,
	/// The drive it is on is not connected.
	NoDrive,
}

/// Where a copy goes, next to its [`Status`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
	/// The target folder (incoming copies).
	pub folder: Option<PathBuf>,
	/// It was refused, or stands still, because of that folder. The status then only has a general reason.
	pub trouble: Option<Trouble>,
}

/// File transfers with the clients (`HostExtras::copies`; none without it). A client needs control for them, asked all
/// the time: taking it, or removing the device's pairing, stops them at once.
#[derive(Clone)]
pub struct Copies {
	/// A private folder for what is needed to go on after a dropped connection or a restart.
	pub state_dir: PathBuf,
	/// Where files and folders are saved that a client sends without naming a folder. Nothing, here or in a named
	/// folder, is saved over something that is there: it gets another name.
	pub received: PathBuf,
	/// The permissions received files get (`None`: the system's default).
	pub file_mode: Option<u32>,
	/// Where drives are mounted, as the start of a path: `/mnt/usb` stands for `/mnt/usb0`, `/mnt/usb1`, ... Without a
	/// drive such a folder is not written to.
	pub drives: Vec<PathBuf>,
	/// The file system a path is on ([`volume_of`]).
	pub volume: VolumeOf,
	/// A session (its id) with this device (its key, hex) has its transfers from now on, until
	/// [`crate::HostEvent::SessionEnded`]: drop them then.
	pub on_start: Arc<dyn Fn(u64, String, Transfers) + Send + Sync>,
	/// How a session's transfers go; from a thread of the transfer.
	pub on_status: Arc<dyn Fn(u64, Status, Place) + Send + Sync>,
}

/// The file system `path` is on, `None` when that is not known (also: the path is not there).
#[cfg(unix)]
pub fn volume_of(path: &Path) -> Option<Volume> {
	use std::os::unix::ffi::OsStrExt;
	// The PS5 (a FreeBSD to Rust) has `statfs` only, as in pulsar-core's `free_space`.
	#[cfg(target_os = "freebsd")]
	use libc::statfs as stat;
	#[cfg(not(target_os = "freebsd"))]
	use libc::statvfs as stat;
	let mut mount = std::fs::canonicalize(path).ok()?;
	let dev = device(&mount)?;
	while let Some(up) = mount.parent().filter(|p| device(p) == Some(dev)) {
		mount = up.to_path_buf();
	}
	let c = std::ffi::CString::new(mount.as_os_str().as_bytes()).ok()?;
	let mut st = std::mem::MaybeUninit::<stat>::zeroed();
	// SAFETY: a C string and room for the struct, which is only read when the call filled it.
	let st = unsafe {
		if stat(c.as_ptr(), st.as_mut_ptr()) != 0 {
			return None;
		}
		st.assume_init()
	};
	#[cfg(target_os = "freebsd")]
	let block = st.f_bsize as u64;
	#[cfg(not(target_os = "freebsd"))]
	#[allow(clippy::unnecessary_cast)] // The field types differ between systems.
	let block = st.f_frsize as u64;
	#[allow(clippy::unnecessary_cast)]
	let size = (st.f_blocks as u64).saturating_mul(block);
	Some(Volume { mount, size })
}

#[cfg(not(unix))]
pub fn volume_of(_path: &Path) -> Option<Volume> {
	None
}

#[cfg(unix)]
fn device(path: &Path) -> Option<u64> {
	use std::os::unix::fs::MetadataExt;
	std::fs::metadata(path).ok().map(|m| m.dev())
}

#[cfg(not(unix))]
fn device(path: &Path) -> Option<u64> {
	path.exists().then_some(0)
}

/// A named target folder and the file system it was on when the copy began.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Target {
	folder: PathBuf,
	volume: Option<Volume>,
}

fn file(state_dir: &Path) -> PathBuf {
	state_dir.join("targets.json")
}

fn load(state_dir: &Path) -> HashMap<String, Target> {
	std::fs::read(file(state_dir)).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default()
}

fn key(peer: &str, id: &str) -> String {
	format!("{peer}/{id}")
}

/// The target folders of the unfinished copies in `state_dir` that go somewhere else than to the received files:
/// `(peer, id)` as in [`transfer::stored`].
pub fn stored_folder(state_dir: &Path) -> impl Fn(&str, &str) -> Option<PathBuf> {
	let all = load(state_dir);
	move |peer, id| all.get(&key(peer, id)).map(|t| t.folder.clone())
}

/// What `accept` decided, for the status that follows it.
enum Chosen {
	Received,
	Named(Target),
	Refused(Place),
}

thread_local! {
	/// A transfer writes on one thread of its own, which first asks `accept` (nameless) and then reports (with the id).
	static CHOSEN: RefCell<Option<Chosen>> = const { RefCell::new(None) };
	/// The target folder of the transfer this thread writes, and its device; without one nothing is written.
	static WRITING: RefCell<Option<(PathBuf, Option<u64>)>> = const { RefCell::new(None) };
}

/// Before every write of a copy: still the file system it began on? (An open file of a drive that is gone fails by
/// itself; the next small one would be made in the empty mount point.)
fn still_there(_len: usize) -> std::io::Result<()> {
	WRITING.with_borrow(|w| match w {
		Some((folder, dev)) if dev.is_none() || device(folder) != *dev => Err(std::io::Error::other("the target's drive is gone")),
		_ => Ok(()),
	})
}

/// The clients' copies of one host.
pub(crate) struct Desk {
	app: Copies,
	roots: Arc<FsRoots>,
	/// Unfinished copies into a named folder, by peer and id (the others go to `received`), and those given up while their
	/// drive was out: see [`Desk::sweep`].
	targets: Mutex<HashMap<String, Target>>,
	/// Stopped because of their folder, until they run again.
	troubles: Mutex<HashMap<String, Trouble>>,
}

/// A session's transfers, for what their own callbacks have to do with them. Dropped with the session.
pub(crate) struct Held(#[allow(dead_code)] Arc<Mutex<Option<Transfers>>>);

impl Desk {
	pub fn new(app: Copies, roots: Option<FsRoots>) -> Arc<Self> {
		let targets = Mutex::new(load(&app.state_dir));
		let desk = Self { app, roots: Arc::new(roots.unwrap_or_default()), targets, troubles: Mutex::default() };
		desk.sweep();
		Arc::new(desk)
	}

	/// Copies that are not kept any more (cancelled, their pairing removed, too old; not always through this one) are
	/// forgotten. The core deletes their half files, but not from a drive that is out: those go here when it is back.
	fn sweep(&self) {
		let mut targets = self.targets.lock().unwrap();
		let before = targets.len();
		targets.retain(|key, t| {
			let Some((peer, id)) = key.split_once('/') else { return false };
			if journal::kept(&self.app.state_dir, peer, id) {
				return true;
			}
			let there = self.check(t);
			if there.is_ok() {
				journal::half_files(&t.folder, peer, id).iter().for_each(|p| drop(std::fs::remove_file(p)));
			}
			there == Err(Trouble::NoDrive)
		});
		if targets.len() != before {
			self.save(&targets);
		}
	}

	/// The transfers of an accepted session. `allowed`: the client has control.
	pub async fn start(self: &Arc<Self>, session: &Session, allowed: impl Fn() -> bool + Send + Sync + 'static) -> (Transfers, Held) {
		let sid = session.id();
		let desk = self.clone();
		tokio::task::spawn_blocking(move || desk.sweep());
		let mut config = Config::new(&self.app.state_dir);
		config.allowed = Arc::new(allowed);
		config.file_mode = self.app.file_mode;
		config.accept = {
			let desk = self.clone();
			Arc::new(move |offer| desk.accept(offer))
		};
		config.resolve = {
			let roots = self.roots.clone();
			Arc::new(move |path| roots.source(path))
		};
		config.before_write = Some(Arc::new(still_there));
		let held = Arc::new(Mutex::new(None));
		config.on_status = {
			let (desk, held) = (self.clone(), Arc::downgrade(&held));
			Arc::new(move |s| desk.status(sid, s, &held))
		};
		let transfers = Transfers::start(session, config).await;
		*held.lock().unwrap() = Some(transfers.clone());
		let key = session.peer_pubkey().await.map(|k| k.iter().map(|b| format!("{b:02x}")).collect()).unwrap_or_default();
		(self.app.on_start)(sid, key, transfers.clone());
		(transfers, Held(held))
	}

	/// Pairings were removed: nothing of these devices goes on, their half files go.
	pub fn forget(&self, keys: &[[u8; 32]]) {
		for k in keys {
			transfer::forget_peer(&self.app.state_dir, k);
			let peer: String = k.iter().map(|b| format!("{b:02x}")).collect();
			// (The core leaves a journal that it cannot read.)
			let of = |k: &String| k.split_once('/').filter(|(p, _)| *p == peer).map(|(_, id)| id.to_string());
			let left: Vec<String> = self.targets.lock().unwrap().keys().filter_map(of).collect();
			left.iter().for_each(|id| journal::remove(&self.app.state_dir, &peer, id));
		}
		self.sweep();
	}

	fn save(&self, targets: &HashMap<String, Target>) {
		let path = file(&self.app.state_dir);
		if targets.is_empty() && !path.exists() {
			return;
		}
		// (The folder may not be there yet: a transfer makes it, for this user only, before it reports.)
		let tmp = path.with_extension("tmp");
		let text = serde_json::to_vec(targets).unwrap_or_default();
		if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)) {
			tracing::warn!(%e, "the target folders of the copies could not be saved");
		}
	}

	fn accept(&self, offer: &Offer) -> Result<PathBuf, Reason> {
		self.sweep();
		let (chosen, answer) = match self.choose(&offer.dest) {
			Ok(None) => (Chosen::Received, Ok(self.app.received.clone())),
			Ok(Some(t)) => (Chosen::Named(t.clone()), Ok(t.folder)),
			Err(trouble) => {
				tracing::info!(dest = ?offer.dest, ?trouble, "a copy into this folder is refused");
				let place = Place { folder: self.roots.lexical(&offer.dest), trouble: Some(trouble) };
				(Chosen::Refused(place), Err(Reason::Refused))
			}
		};
		CHOSEN.set(Some(chosen));
		answer
	}

	/// The folder a client named, `None` for the received files.
	fn choose(&self, dest: &str) -> Result<Option<Target>, Trouble> {
		if dest.trim_matches('/').is_empty() {
			return Ok(None);
		}
		// The received files' own root: the folder is made with the first one.
		if !dest.trim_matches('/').contains('/') && self.roots.lexical(dest).as_ref() == Some(&self.app.received) {
			return Ok(None);
		}
		let folder = self.roots.resolve(dest).filter(|p| p.is_dir()).ok_or_else(|| {
			// The folder is on a drive that is not there: say that.
			match self.roots.lexical(dest) {
				Some(p) if self.unplugged(&p) => Trouble::NoDrive,
				_ => Trouble::NoFolder,
			}
		})?;
		if std::fs::canonicalize(&self.app.received).is_ok_and(|r| r == folder) {
			return Ok(None);
		}
		// First what is there, then the checks: a drive that goes meanwhile is missed by them, or by [`Desk::check`] later.
		let volume = (self.app.volume)(&folder);
		if self.unplugged(&folder) {
			return Err(Trouble::NoDrive);
		}
		writable(&folder)?;
		Ok(Some(Target { folder, volume }))
	}

	/// The path belongs to a drive, and none is mounted there.
	fn unplugged(&self, path: &Path) -> bool {
		self.app.drives.iter().any(|d| {
			let (Some(parent), Some(start)) = (d.parent(), d.file_name().map(|n| n.to_string_lossy())) else { return false };
			let Some(name) = path.strip_prefix(parent).ok().and_then(|p| p.components().next()) else { return false };
			let point = parent.join(name);
			let at = path.ancestors().find(|p| p.is_dir()).unwrap_or(path);
			name.as_os_str().to_string_lossy().starts_with(&*start)
				&& !(self.app.volume)(at).is_some_and(|v| v.mount.starts_with(&point))
		})
	}

	/// Can a copy that began here go on here?
	fn check(&self, t: &Target) -> Result<(), Trouble> {
		let there = t.folder.is_dir();
		if let Some(began) = &t.volume {
			// (Without the folder, the nearest one above it tells whether the drive is there.)
			let at = t.folder.ancestors().find(|p| p.is_dir()).unwrap_or(&t.folder);
			if (self.app.volume)(at).as_ref() != Some(began) {
				return Err(Trouble::NoDrive);
			}
		}
		if there && self.roots.allows(&t.folder) { Ok(()) } else { Err(Trouble::NoFolder) }
	}

	fn status(&self, session: u64, s: Status, held: &Weak<Mutex<Option<Transfers>>>) {
		let tell = |s, place| (self.app.on_status)(session, s, place);
		if s.outgoing {
			return tell(s, Place::default());
		}
		let key = key(&s.peer, &s.id);
		match CHOSEN.take() {
			Some(Chosen::Refused(place)) => return tell(s, place),
			Some(Chosen::Named(t)) => {
				let mut targets = self.targets.lock().unwrap();
				targets.insert(key.clone(), t);
				self.save(&targets);
			}
			_ => {}
		}
		let target = self.targets.lock().unwrap().get(&key).cloned();
		let folder = Some(target.as_ref().map_or_else(|| self.app.received.clone(), |t| t.folder.clone()));
		let mut trouble = None;
		match (s.state, &target) {
			(State::Running, Some(t)) => {
				if let Err(why) = self.check(t) {
					tracing::warn!(folder = %t.folder.display(), ?why, "a copy cannot go on");
					self.troubles.lock().unwrap().insert(key, why);
					WRITING.set(Some((t.folder.clone(), None)));
					// Not told: what follows is that it stands.
					return hold(&s.id, held);
				}
				self.troubles.lock().unwrap().remove(&key);
				WRITING.set(Some((t.folder.clone(), device(&t.folder))));
			}
			(State::Paused(why), t) => {
				trouble = self.troubles.lock().unwrap().get(&key).copied();
				if let (Some(t), Reason::DiskError, None) = (t, why, trouble) {
					trouble = self.check(t).err();
				}
				// What was written last may never have reached a drive that is pulled out now or while the copy stands. And
				// the core, when it finds such a loss after a restart, does not note it: a second go would trust it again.
				journal::distrust(&self.app.state_dir, &s.peer, &s.id);
			}
			(State::Failed(_), t) => {
				self.troubles.lock().unwrap().remove(&key);
				if t.is_some() {
					self.sweep();
				}
			}
			(State::Done, t) => {
				self.troubles.lock().unwrap().remove(&key);
				if t.is_some() {
					let mut targets = self.targets.lock().unwrap();
					targets.remove(&key);
					self.save(&targets);
				}
			}
			_ => {}
		}
		tell(s, Place { folder, trouble });
	}
}

/// Stop the transfer this thread is about to go on with, before it writes: the core has no question for that, so it is
/// paused, which it looks at before the next thing that comes in. (Should that be late, [`still_there`] refuses the data.)
fn hold(id: &str, held: &Weak<Mutex<Option<Transfers>>>) {
	let until = Instant::now() + Duration::from_secs(2);
	// The first report may come before the session's transfers are at hand.
	while Instant::now() < until {
		let Some(held) = held.upgrade() else { return };
		let transfers = held.lock().unwrap().clone();
		if let Some(t) = transfers {
			t.pause(id);
			std::thread::sleep(Duration::from_millis(300));
			return;
		}
		std::thread::sleep(Duration::from_millis(10));
	}
}

/// Try it: rights, read-only mounts and drives that are going all look different, and this is what counts. (A full one
/// is the core's to tell: that can go on when there is room.)
fn writable(folder: &Path) -> Result<(), Trouble> {
	let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
	let path = folder.join(format!(".pulsar-{:x}-{nanos:x}", std::process::id()));
	match std::fs::File::options().write(true).create_new(true).open(&path) {
		Ok(_) => {
			let _ = std::fs::remove_file(&path);
			Ok(())
		}
		Err(e) if matches!(e.kind(), std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded | std::io::ErrorKind::AlreadyExists) => Ok(()),
		Err(e) => {
			tracing::info!(%e, folder = %folder.display(), "nothing can be written there");
			Err(Trouble::ReadOnly)
		}
	}
}

#[cfg(all(test, unix))]
mod tests {
	use super::*;
	use std::os::unix::fs::{symlink, PermissionsExt};

	fn desk(name: &str, volume: VolumeOf) -> (PathBuf, Desk) {
		let dir = std::env::temp_dir().join(format!("pulsar-desk-{}-{name}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		for d in ["data/homebrew", "data/app/received/sub", "data/app/transfers", "mnt/usb0/games", "mnt/usb1"] {
			std::fs::create_dir_all(dir.join(d)).unwrap();
		}
		let dir = std::fs::canonicalize(dir).unwrap();
		let app = Copies {
			state_dir: dir.join("data/app/transfers"),
			received: dir.join("data/app/received"),
			file_mode: None,
			drives: vec![dir.join("mnt/usb")],
			volume,
			on_start: Arc::new(|_, _, _| {}),
			on_status: Arc::new(|_, _, _| {}),
		};
		let root = |n: &str, p: &str| (n.to_string(), dir.join(p));
		let roots = FsRoots(vec![root("data", "data"), root("mnt", "mnt"), root("received", "data/app/received")], vec![dir.join("data/app")]);
		let desk = Arc::into_inner(Desk::new(app, Some(roots))).unwrap();
		(dir, desk)
	}

	#[test]
	fn a_named_folder_is_checked_before_anything_is_written() {
		// A drive in port 0, none in port 1.
		let (dir, desk) = desk("choose", Arc::new(|p| {
			let mount = p.ancestors().find(|a| a.ends_with("usb0")).unwrap_or(Path::new("/"));
			Some(Volume { mount: mount.into(), size: 7 })
		}));
		std::fs::write(dir.join("data/file"), b"x").unwrap();
		symlink(dir.join("data/app"), dir.join("data/link")).unwrap();
		std::fs::create_dir_all(dir.join("data/system")).unwrap();
		std::fs::set_permissions(dir.join("data/system"), std::fs::Permissions::from_mode(0o555)).unwrap();
		let folder = |dest: &str| desk.choose(dest).map(|t| t.map(|t| t.folder.strip_prefix(&dir).unwrap().display().to_string()));
		for dest in ["", "/", "received", "received/"] {
			assert_eq!(folder(dest), Ok(None), "{dest:?}");
		}
		for dest in ["data", "data/homebrew", "mnt/usb0", "mnt/usb0/games", "/data/homebrew/"] {
			assert_eq!(folder(dest), Ok(Some(dest.trim_matches('/').to_string())));
		}
		assert_eq!(folder("received/sub"), Ok(Some("data/app/received/sub".into())));
		for dest in ["data/none", "data/file", "data/app", "data/app/transfers", "data/link", "data/../data/app", "data/homebrew/..", "..", "etc", "none/x"] {
			assert_eq!(folder(dest), Err(Trouble::NoFolder), "{dest}");
		}
		for dest in ["mnt/usb1", "mnt/usb1/games", "mnt/usb2/games"] {
			assert_eq!(folder(dest), Err(Trouble::NoDrive), "{dest}");
		}
		assert_eq!(folder("mnt/usb0/gone"), Err(Trouble::NoFolder), "the drive is there");
		// (Root may write anywhere but on a read-only mount.)
		if std::fs::write(dir.join("data/system/x"), b"").is_err() {
			assert_eq!(folder("data/system"), Err(Trouble::ReadOnly));
		}
		assert_eq!(std::fs::read_dir(dir.join("data/homebrew")).unwrap().count(), 0, "trying leaves nothing");
		let _ = std::fs::set_permissions(dir.join("data/system"), std::fs::Permissions::from_mode(0o755));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_copy_goes_on_only_where_it_began() {
		let now = Arc::new(Mutex::new(Some(Volume { mount: "/".into(), size: 1 })));
		let (dir, desk) = desk("check", Arc::new({
			let now = now.clone();
			move |_| now.lock().unwrap().clone()
		}));
		let t = desk.choose("data/homebrew").unwrap().unwrap();
		assert_eq!(desk.check(&t), Ok(()));
		for other in [None, Some(Volume { mount: "/".into(), size: 2 }), Some(Volume { mount: "/mnt".into(), size: 1 })] {
			*now.lock().unwrap() = other;
			assert_eq!(desk.check(&t), Err(Trouble::NoDrive));
		}
		*now.lock().unwrap() = t.volume.clone();
		std::fs::remove_dir(&t.folder).unwrap();
		assert_eq!(desk.check(&t), Err(Trouble::NoFolder));
		symlink(dir.join("data/app"), &t.folder).unwrap();
		assert_eq!(desk.check(&t), Err(Trouble::NoFolder), "a link into the private folder took its place");
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_write_after_the_drive_went_is_refused() {
		let dir = std::env::temp_dir();
		assert!(still_there(1).is_ok(), "nothing is known: received files");
		WRITING.set(Some((dir.clone(), device(&dir))));
		assert!(still_there(1).is_ok());
		WRITING.set(Some((dir.clone(), device(&dir).map(|d| d + 1))));
		assert!(still_there(1).is_err());
		WRITING.set(Some((dir.join("no such folder"), Some(1))));
		assert!(still_there(1).is_err());
		WRITING.set(Some((dir.join("no such folder"), None)));
		assert!(still_there(1).is_err(), "gone before its device was known");
		WRITING.set(None);
	}

	/// The journal and the half file of an unfinished copy of the peer "ab" into `t`, as the core leaves them.
	fn unfinished(desk: &Desk, id: &str, t: &Target) -> (PathBuf, PathBuf) {
		unfinished_of(desk, "ab", id, t)
	}

	fn unfinished_of(desk: &Desk, peer: &str, id: &str, t: &Target) -> (PathBuf, PathBuf) {
		use sha2::{Digest, Sha256};
		let sum: String = Sha256::digest(format!("{peer}/{id}"))[..12].iter().map(|b| format!("{b:02x}")).collect();
		let (log, part) = (desk.app.state_dir.join(format!("in-{sum}.log")), t.folder.join(format!(".pulsar-{sum}.part")));
		let head = serde_json::json!({"head": {"peer": peer, "id": id, "name": "x", "root": t.folder}});
		// (The name ends inside the last 16 bytes, where the core looks for the end.)
		std::fs::write(&log, format!("{head}\n{{\"run\":1}}\n{{\"d\":[\"\u{418}\u{433}\u{440}\u{430}\",\"\u{418}\u{433}\u{440}\u{430}\"]}}\n")).unwrap();
		std::fs::write(&part, b"half").unwrap();
		let mut targets = desk.targets.lock().unwrap();
		targets.insert(key(peer, id), t.clone());
		desk.save(&targets);
		(log, part)
	}

	fn status(id: &str, state: State) -> Status {
		Status {
			id: id.into(),
			peer: "ab".into(),
			outgoing: false,
			name: "x".into(),
			state,
			files: 0,
			bytes: 0,
			files_total: None,
			bytes_total: None,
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
	fn the_received_files_can_be_named_before_the_first_one_came() {
		let (dir, desk) = desk("first", Arc::new(|_| None));
		std::fs::remove_dir_all(dir.join("data/app/received")).unwrap();
		assert_eq!(desk.choose("received"), Ok(None));
		assert_eq!(desk.choose("received/none"), Err(Trouble::NoFolder));
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// The pause that stops a copy without its drive may come late, or not at all: nothing is written until then.
	#[test]
	fn a_copy_without_its_drive_writes_nothing_even_when_the_pause_is_late() {
		let there = Arc::new(std::sync::atomic::AtomicBool::new(true));
		let (dir, desk) = desk("late", Arc::new({
			let there = there.clone();
			move |_| there.load(std::sync::atomic::Ordering::SeqCst).then(|| Volume { mount: "/".into(), size: 1 })
		}));
		let t = desk.choose("data/homebrew").unwrap().unwrap();
		unfinished(&desk, "a", &t);
		there.store(false, std::sync::atomic::Ordering::SeqCst);
		// (No transfers at hand: nobody pauses it.)
		desk.status(1, status("a", State::Running), &Weak::new());
		assert!(still_there(1).is_err());
		there.store(true, std::sync::atomic::Ordering::SeqCst);
		desk.status(1, status("a", State::Running), &Weak::new());
		assert!(still_there(1).is_ok());
		WRITING.set(None);
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// Pulled out while the folder is looked at: what is behind it is not taken for the drive.
	#[test]
	fn a_drive_that_goes_while_it_is_chosen_is_noticed() {
		let asked = Arc::new(Mutex::new(0));
		let (dir, desk) = desk("going", Arc::new({
			let asked = asked.clone();
			move |p: &Path| {
				*asked.lock().unwrap() += 1;
				let drive = p.ancestors().find(|a| a.ends_with("usb0")).filter(|_| *asked.lock().unwrap() == 1);
				Some(Volume { mount: drive.unwrap_or(Path::new("/")).into(), size: 7 })
			}
		}));
		match desk.choose("mnt/usb0/games") {
			Err(Trouble::NoDrive) => {}
			Ok(Some(t)) => assert_eq!(desk.check(&t), Err(Trouble::NoDrive), "{t:?}"),
			t => panic!("{t:?}"),
		}
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_target_is_kept_over_a_restart_whatever_its_journal_ends_with() {
		let (dir, desk) = desk("restart", Arc::new(|_| Some(Volume { mount: "/".into(), size: 1 })));
		let t = desk.choose("data/homebrew").unwrap().unwrap();
		let (_, part) = unfinished(&desk, "a", &t);
		let again = Desk::new(desk.app.clone(), Some((*desk.roots).clone()));
		assert_eq!(again.targets.lock().unwrap().get("ab/a"), Some(&t));
		assert!(part.exists());
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// Given up while the drive is out, by whatever way (cancelled, its pairing removed, too old): the half file goes when
	/// the drive is back, also after a restart.
	#[test]
	fn a_half_file_on_a_drive_that_is_out_goes_when_it_is_back() {
		let there = Arc::new(std::sync::atomic::AtomicBool::new(true));
		let (dir, mut desk) = desk("rest", Arc::new({
			let there = there.clone();
			move |p: &Path| {
				let there = there.load(std::sync::atomic::Ordering::SeqCst);
				let mount = p.ancestors().find(|a| a.ends_with("usb0")).filter(|_| there).unwrap_or(Path::new("/"));
				Some(Volume { mount: mount.into(), size: 7 })
			}
		}));
		let (usb, out) = (dir.join("mnt/usb0"), dir.join("drive"));
		for restart in [false, true] {
			let t = desk.choose("mnt/usb0/games").unwrap().unwrap();
			let (log, part) = unfinished(&desk, "a", &t);
			let (_, other) = unfinished(&desk, "b", &t);
			// The drive goes; an empty mount point stays.
			there.store(false, std::sync::atomic::Ordering::SeqCst);
			std::fs::rename(&usb, &out).unwrap();
			std::fs::create_dir_all(usb.join("games")).unwrap();
			transfer::discard(&desk.app.state_dir, "ab", "a");
			let _ = std::fs::remove_file(&log);
			desk.sweep();
			std::fs::remove_dir_all(&usb).unwrap();
			std::fs::rename(&out, &usb).unwrap();
			there.store(true, std::sync::atomic::Ordering::SeqCst);
			assert!(part.exists());
			if restart {
				desk = Arc::into_inner(Desk::new(desk.app.clone(), Some((*desk.roots).clone()))).unwrap();
			}
			desk.sweep();
			assert!(!part.exists(), "restart: {restart}");
			assert!(other.exists(), "that one can go on");
			assert_eq!(desk.targets.lock().unwrap().keys().collect::<Vec<_>>(), ["ab/b"]);
		}
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// A removed device leaves nothing, also when the core cannot read the end of its journal.
	#[test]
	fn a_removed_pairing_leaves_no_half_file() {
		let (dir, desk) = desk("forget", Arc::new(|_| Some(Volume { mount: "/".into(), size: 1 })));
		let t = desk.choose("data/homebrew").unwrap().unwrap();
		let peer = "ab".repeat(32);
		let (log, part) = unfinished_of(&desk, &peer, "a", &t);
		let (_, other) = unfinished(&desk, "a", &t);
		desk.forget(&[[0xab; 32]]);
		assert!(!log.exists() && !part.exists());
		assert!(other.exists());
		assert_eq!(desk.targets.lock().unwrap().keys().collect::<Vec<_>>(), ["ab/a"]);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn volumes_differ() {
		let v = volume_of(&std::env::temp_dir()).unwrap();
		assert!(std::env::temp_dir().canonicalize().unwrap().starts_with(&v.mount) && v.size > 0);
		assert_eq!(volume_of(Path::new("/no/such")), None);
		if Path::new("/dev/shm").is_dir() && device(Path::new("/dev/shm")) != device(Path::new("/dev")) {
			assert_eq!(volume_of(Path::new("/dev/shm")).unwrap().mount, Path::new("/dev/shm"));
		}
	}
}
