//! File transfers with the clients (pulsar-core's `transfer`): who may copy, and into which folder.
//!
//! A client with control copies into any folder the file manager shows ([`FsRoots`]), without a limit on size. What it
//! names is resolved to the real folder and checked before anything is written: it is there, it is not one of the
//! private ones, it can be written to, and a drive it is on is connected. Without a named folder a copy goes to
//! [`Copies::received`].
//!
//! The core keeps a transfer's half files in the target folder, so finishing is a rename on the target's own file
//! system, and it asks that file system for free space. A mount point stays behind as an ordinary folder when its drive
//! is pulled out, so the file system a copy began on ([`Volume`]) is kept with it (`Target::note`) and compared whenever
//! it goes on and before each write: a copy whose drive is gone stops, and is not continued next to it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pulsar_core::transfer::{self, Config, Existing, Offer, Reason, Status, Target, Transfers};
use pulsar_core::Session;
use serde::{Deserialize, Serialize};

use crate::files::{FsRoots, Open};

/// What is hidden from the clients is looked up again after this long, while a copy runs.
const LOOK_AGAIN: Duration = Duration::from_millis(250);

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

/// File transfers with the clients (`HostExtras::copies`; none without it). A client needs control for them, asked all
/// the time: taking it, or removing the device's pairing, stops them at once.
#[derive(Clone)]
pub struct Copies {
	/// A private folder for what is needed to go on after a dropped connection or a restart.
	pub state_dir: PathBuf,
	/// Where files and folders are saved that a client sends without naming a folder. What is there, here or in a named
	/// folder, stays, and the new one gets another name; only a folder that the client's user wants updated is changed.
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
	/// How a session's transfers go; from a thread of the transfer. What this host itself sends may come back with a
	/// question ([`Status::question`]) for its user.
	pub on_status: Arc<dyn Fn(u64, Status) + Send + Sync>,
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

/// The note of a target folder that a client named. (The received files have none.)
#[derive(Serialize, Deserialize)]
struct Began {
	/// What the folder was on when the copy began, if that is known.
	volume: Option<Volume>,
}

/// The clients' copies of one host.
pub(crate) struct Desk {
	app: Copies,
	roots: Arc<FsRoots>,
	/// What the clients may touch, and when that was looked up.
	open: Mutex<Option<(Instant, Arc<Open>)>>,
}

impl Desk {
	pub fn new(app: Copies, roots: Option<FsRoots>) -> Arc<Self> {
		let desk = Self { app, roots: Arc::new(roots.unwrap_or_default()), open: Mutex::default() };
		desk.tidy();
		Arc::new(desk)
	}

	/// Half files that could not be deleted because their drive was out go, if it is back. (The core does this with each
	/// session, too.)
	fn tidy(&self) {
		transfer::sweep(&self.app.state_dir, Duration::MAX);
	}

	/// The transfers of an accepted session. `allowed`: the client has control.
	pub async fn start(self: &Arc<Self>, session: &Session, allowed: impl Fn() -> bool + Send + Sync + 'static) -> Transfers {
		let sid = session.id();
		let mut config = Config::new(&self.app.state_dir);
		config.allowed = Arc::new(allowed);
		config.file_mode = self.app.file_mode;
		config.existing = Existing::Ask;
		let desk = self.clone();
		config.accept = Arc::new(move |offer| desk.accept(offer));
		let desk = self.clone();
		config.before_write = Some(Arc::new(move |w| desk.check(w.target)));
		let desk = self.clone();
		config.overwrite = Some(Arc::new(move |path| desk.open().allows(path)));
		// What a client fetches is looked up again after a restart, by the same path.
		let (now, later) = (self.roots.clone(), self.roots.clone());
		config.resolve = Arc::new(move |path| now.source(path));
		config.restore = Arc::new(move |path| later.source(path));
		let on_status = self.app.on_status.clone();
		config.on_status = Arc::new(move |s| on_status(sid, s));
		let transfers = Transfers::start(session, config).await;
		let key = session.peer_pubkey().await.map(|k| k.iter().map(|b| format!("{b:02x}")).collect()).unwrap_or_default();
		(self.app.on_start)(sid, key, transfers.clone());
		transfers
	}

	/// Pairings were removed: nothing of these devices goes on, their half files go.
	pub fn forget(&self, keys: &[[u8; 32]]) {
		keys.iter().for_each(|k| transfer::forget_peer(&self.app.state_dir, k));
	}

	fn accept(&self, offer: &Offer) -> Result<Target, Reason> {
		let target = match &offer.target {
			// This host's own user chose the folder.
			Some(t) if offer.requested => return Ok(t.clone()),
			Some(t) if offer.going_on => self.check(t).and_then(|_| {
				if !t.note.is_empty() {
					writable(&t.folder)?;
				}
				Ok(t.clone())
			}),
			_ => {
				self.tidy();
				self.choose(&offer.dest)
			}
		};
		target.inspect_err(|why| tracing::info!(dest = ?offer.dest, folder = ?offer.target, ?why, "a copy cannot be saved there"))
	}

	/// The folder a client named, or the one for the received files.
	fn choose(&self, dest: &str) -> Result<Target, Reason> {
		let received = || Ok(Target::from(self.app.received.clone()));
		if dest.trim_matches('/').is_empty() {
			return received();
		}
		// The received files' own root: the folder is made with the first one.
		if !dest.trim_matches('/').contains('/') && self.roots.lexical(dest).as_ref() == Some(&self.app.received) {
			return received();
		}
		let folder = self.roots.resolve(dest).filter(|p| p.is_dir()).ok_or_else(|| {
			// The folder is on a drive that is not there: say that.
			match self.roots.lexical(dest) {
				Some(p) if self.unplugged(&p) => Reason::NoDrive,
				_ => Reason::NoFolder,
			}
		})?;
		if std::fs::canonicalize(&self.app.received).is_ok_and(|r| r == folder) {
			return received();
		}
		// First what is there, then the checks: a drive that goes meanwhile is missed by them, or by [`Desk::check`] later.
		let volume = (self.app.volume)(&folder);
		if self.unplugged(&folder) {
			return Err(Reason::NoDrive);
		}
		writable(&folder)?;
		let note = serde_json::to_string(&Began { volume }).map_err(|_| Reason::Other)?;
		Ok(Target { folder, note })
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

	fn open(&self) -> Arc<Open> {
		let mut open = self.open.lock().unwrap();
		if let Some((_, known)) = open.as_ref().filter(|(at, _)| at.elapsed() < LOOK_AGAIN) {
			return known.clone();
		}
		let now = Arc::new(self.roots.open(Some(&self.app.received)));
		*open = Some((Instant::now(), now.clone()));
		now
	}

	/// Can a copy that began here write here? Asked before each write, and never answered from memory: the next file
	/// would be made in the empty mount point. When it is not known what the copy began on, a drive has to be there.
	fn check(&self, t: &Target) -> Result<(), Reason> {
		if t.note.is_empty() && t.folder == self.app.received {
			return Ok(());
		}
		let began: Began = match &t.note[..] {
			"" => Began { volume: None },
			note => serde_json::from_str(note).map_err(|_| Reason::NoDrive)?,
		};
		if let Some(began) = began.volume {
			// (Without the folder, the nearest one above it tells whether the drive is there.)
			let at = t.folder.ancestors().find(|p| p.is_dir()).unwrap_or(&t.folder);
			if (self.app.volume)(at).as_ref() != Some(&began) {
				return Err(Reason::NoDrive);
			}
		} else if self.unplugged(&t.folder) {
			return Err(Reason::NoDrive);
		}
		if t.folder.is_dir() && self.open().allows(&t.folder) { Ok(()) } else { Err(Reason::NoFolder) }
	}
}

/// Try it: rights, read-only mounts and drives that are going all look different, and this is what counts. (A full one
/// is the core's to tell: that can go on when there is room.)
fn writable(folder: &Path) -> Result<(), Reason> {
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
			Err(Reason::ReadOnly)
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
			on_status: Arc::new(|_, _| {}),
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
		let folder = |dest: &str| {
			let t = desk.choose(dest)?;
			assert_eq!(t.note.is_empty(), t.folder == desk.app.received, "{dest:?}");
			Ok(t.folder.strip_prefix(&dir).unwrap().display().to_string())
		};
		for dest in ["", "/", "received", "received/"] {
			assert_eq!(folder(dest), Ok("data/app/received".into()), "{dest:?}");
		}
		for dest in ["data", "data/homebrew", "mnt/usb0", "mnt/usb0/games", "/data/homebrew/"] {
			assert_eq!(folder(dest), Ok(dest.trim_matches('/').to_string()));
		}
		assert_eq!(folder("received/sub"), Ok("data/app/received/sub".into()));
		for dest in ["data/none", "data/file", "data/app", "data/app/transfers", "data/link", "data/../data/app", "data/homebrew/..", "..", "etc", "none/x"] {
			assert_eq!(folder(dest), Err(Reason::NoFolder), "{dest}");
		}
		for dest in ["mnt/usb1", "mnt/usb1/games", "mnt/usb2/games"] {
			assert_eq!(folder(dest), Err(Reason::NoDrive), "{dest}");
		}
		assert_eq!(folder("mnt/usb0/gone"), Err(Reason::NoFolder), "the drive is there");
		// (Root may write anywhere but on a read-only mount.)
		if std::fs::write(dir.join("data/system/x"), b"").is_err() {
			assert_eq!(folder("data/system"), Err(Reason::ReadOnly));
		}
		assert_eq!(std::fs::read_dir(dir.join("data/homebrew")).unwrap().count(), 0, "trying leaves nothing");
		let _ = std::fs::set_permissions(dir.join("data/system"), std::fs::Permissions::from_mode(0o755));
		let _ = std::fs::remove_dir_all(&dir);
	}

	fn offer(dest: &str, target: Option<&Target>, going_on: bool) -> Offer {
		Offer { dest: dest.into(), target: target.cloned(), going_on, ..Offer::default() }
	}

	#[test]
	fn a_copy_goes_on_only_where_it_began() {
		let volume = |mount: &str, size| Some(Volume { mount: mount.into(), size });
		let now = Arc::new(Mutex::new(volume("/", 1)));
		let (dir, desk) = desk("check", Arc::new({
			let now = now.clone();
			move |_| now.lock().unwrap().clone()
		}));
		let t = desk.accept(&offer("data/homebrew", None, false)).unwrap();
		// Before each write, and when it goes on. (What the client names then changes nothing.)
		let answers = || (desk.check(&t), desk.accept(&offer("data", Some(&t), true)).map(|again| assert_eq!(again, t)));
		assert_eq!(answers(), (Ok(()), Ok(())));
		for other in [None, volume("/", 2), volume("/mnt", 1)] {
			*now.lock().unwrap() = other;
			assert_eq!(answers(), (Err(Reason::NoDrive), Err(Reason::NoDrive)));
		}
		*now.lock().unwrap() = volume("/", 1);
		assert_eq!(answers(), (Ok(()), Ok(())), "it is back");
		let broken = Target { note: "{".into(), ..t.clone() };
		assert_eq!(desk.check(&broken), Err(Reason::NoDrive));
		std::fs::remove_dir(&t.folder).unwrap();
		assert_eq!(answers(), (Err(Reason::NoFolder), Err(Reason::NoFolder)));
		symlink(dir.join("data/app"), &t.folder).unwrap();
		assert_eq!(answers(), (Err(Reason::NoFolder), Err(Reason::NoFolder)), "a link into the private folder took its place");
		// One without a note goes nowhere but to the received files.
		assert_eq!(desk.check(&desk.app.received.clone().into()), Ok(()));
		assert_eq!(desk.check(&dir.join("data/app/transfers").into()), Err(Reason::NoFolder));
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// Not even the volume of the moment before counts: the next file would be made in the empty mount point.
	#[test]
	fn a_write_after_the_drive_went_is_refused_at_once() {
		let there = Arc::new(std::sync::atomic::AtomicBool::new(true));
		let (dir, desk) = desk("late", Arc::new({
			let there = there.clone();
			move |_| there.load(std::sync::atomic::Ordering::SeqCst).then(|| Volume { mount: "/".into(), size: 1 })
		}));
		let t = desk.choose("data/homebrew").unwrap();
		for _ in 0..3 {
			assert_eq!(desk.check(&t), Ok(()));
			there.store(false, std::sync::atomic::Ordering::SeqCst);
			assert_eq!(desk.check(&t), Err(Reason::NoDrive));
			there.store(true, std::sync::atomic::Ordering::SeqCst);
		}
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_folder_that_became_read_only_is_named_when_it_goes_on() {
		let (dir, desk) = desk("read-only", Arc::new(|_| Some(Volume { mount: "/".into(), size: 1 })));
		let t = desk.choose("data/homebrew").unwrap();
		std::fs::set_permissions(&t.folder, std::fs::Permissions::from_mode(0o555)).unwrap();
		// (Root may write anywhere but on a read-only mount.)
		if std::fs::write(t.folder.join("x"), b"").is_err() {
			assert_eq!(desk.accept(&offer("", Some(&t), true)), Err(Reason::ReadOnly));
		}
		std::fs::set_permissions(&t.folder, std::fs::Permissions::from_mode(0o755)).unwrap();
		assert_eq!(desk.accept(&offer("", Some(&t), true)), Ok(t));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn the_received_files_can_be_named_before_the_first_one_came() {
		let (dir, desk) = desk("first", Arc::new(|_| None));
		std::fs::remove_dir_all(dir.join("data/app/received")).unwrap();
		assert_eq!(desk.choose("received"), Ok(desk.app.received.clone().into()));
		assert_eq!(desk.choose("received/none"), Err(Reason::NoFolder));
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
			Err(Reason::NoDrive) => {}
			Ok(t) => assert_eq!(desk.check(&t), Err(Reason::NoDrive), "{t:?}"),
			t => panic!("{t:?}"),
		}
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// The drive came and went while its folder was looked at, so nothing is known of it: then at least one has to be there.
	#[test]
	fn a_drive_nothing_is_known_of_is_still_watched() {
		let answers = Arc::new(Mutex::new(Vec::new()));
		let (dir, desk) = desk("unknown", Arc::new({
			let answers = answers.clone();
			move |_| answers.lock().unwrap().pop().flatten()
		}));
		let drive = Some(Volume { mount: dir.join("mnt/usb0"), size: 7 });
		let bare = Some(Volume { mount: "/".into(), size: 1 });
		*answers.lock().unwrap() = vec![drive.clone(), None];
		let t = desk.choose("mnt/usb0/games").unwrap();
		*answers.lock().unwrap() = vec![drive];
		assert_eq!(desk.check(&t), Ok(()));
		for gone in [bare, None] {
			*answers.lock().unwrap() = vec![gone];
			assert_eq!(desk.check(&t), Err(Reason::NoDrive));
		}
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
