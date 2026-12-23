//! The session file manager, host side: a client's `FsList` is answered with `FsEntries`, its `FsGet` with the
//! file as `FileBegin` / `FileChunk` / `FileEnd` (the desktop app's file manager speaks this).
//!
//! Paths are relative and start with the name of one of the host's roots (`data/homebrew`, `mnt/usb0/x.bin`);
//! "" lists the roots. Every path is resolved (`..` and links included) and must stay inside its root.
//! While a client has no control it gets nothing, and is told so (see [`no_control`]).
//!
//! That is how older clients download. Newer ones, and everything a client sends, use pulsar-core's file transfers
//! (`pulsar_core::transfer`), see [`crate::copies`]. Both go by the same folders.

use std::path::{Component, Path, PathBuf};

use pulsar_core::service::{DataMsg, FsEntry};
use pulsar_core::transfer::Source;
use tokio::sync::mpsc::Sender;

/// One datagram per message, JSON-encoded bytes: 2 KiB of file per chunk keeps a chunk well under the UDP
/// limit (the desktop app uses the same size).
const CHUNK: usize = 2048;
/// A listing is one datagram too.
const LIST_BUDGET: usize = 48 * 1024;
const LIST_MAX: usize = 500;

/// The folders a client may browse and copy into: (name shown at the top, real path), and paths inside them it may
/// never see or write to (secrets: keys, passwords). A denied path and everything under it is left out of listings and
/// refused, also where the same folders show up below another one (a sandbox mount, a backup), and whatever another
/// mount, a link or other letter case calls it. A root that itself lies inside a denied folder is shared on purpose.
#[derive(Clone, Debug, Default)]
pub struct FsRoots(pub Vec<(String, PathBuf)>, pub Vec<PathBuf>);

/// What the clients of one root may not see: folder names in a row, and the files and folders themselves.
struct Denied {
	names: Vec<PathBuf>,
	ids: Vec<Id>,
}

impl Denied {
	/// Is `real` one of them, or in one? `known`: a folder above it that is not.
	fn hides(&self, known: &Path, real: &Path) -> bool {
		self.names.iter().any(|d| holds(real, d))
			|| real.ancestors().take_while(|p| *p != known).any(|p| id(p).is_some_and(|i| self.ids.contains(&i)))
	}
}

/// A file or folder whatever its path: the same through a second mount, which has another device number but passes on the
/// rest, and through a hard link.
#[derive(Clone, Copy, Debug)]
struct Id {
	ino: u64,
	dev: u64,
	/// Tells it from another file system's file with that number: the time it was made. Many file systems (a drive's)
	/// have none, or the same one for all: the last change then, and that this is what it is.
	stamp: (bool, i64, i64),
}

impl PartialEq for Id {
	fn eq(&self, other: &Self) -> bool {
		self.ino == other.ino && (self.dev == other.dev || self.stamp == other.stamp)
	}
}

#[cfg(unix)]
fn id(path: &Path) -> Option<Id> {
	use std::os::unix::fs::MetadataExt;
	let m = std::fs::symlink_metadata(path).ok()?;
	let made = m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).filter(|t| !t.is_zero());
	let stamp = made.map_or((false, m.ctime(), m.ctime_nsec()), |t| (true, t.as_secs() as i64, t.subsec_nanos() as i64));
	Some(Id { ino: m.ino(), dev: m.dev(), stamp })
}

#[cfg(not(unix))]
fn id(_path: &Path) -> Option<Id> {
	None
}

impl FsRoots {
	/// The real path of the root `rel` starts with, and the path below it.
	fn root<'a>(&self, rel: &'a str) -> Option<(PathBuf, &'a Path)> {
		let rel = rel.trim_matches('/');
		let (first, rest) = rel.split_once('/').unwrap_or((rel, ""));
		let (_, root) = self.0.iter().find(|(name, _)| name == first)?;
		let rest = Path::new(rest);
		if rest.components().any(|c| !matches!(c, Component::Normal(_))) {
			return None;
		}
		Some((root.clone(), rest))
	}

	fn denied(&self, root: &Path) -> Denied {
		let mut d = Denied { names: Vec::new(), ids: Vec::new() };
		for path in &self.1 {
			let real = std::fs::canonicalize(path).ok().filter(|_| path.is_absolute());
			d.names.extend([Some(path.clone()), real.clone()].into_iter().flatten().filter(|p| !holds(root, p)));
			// What is right in it too: a mount or a hard link of its own.
			let inside = real.iter().flat_map(|r| std::fs::read_dir(r).into_iter().flatten().flatten()).map(|e| e.path());
			let ids = real.iter().cloned().chain(inside).filter(|p| !root.starts_with(p)).filter_map(|p| id(&p));
			d.ids.extend(ids);
		}
		d
	}

	/// `rel` as a real path inside its root, or `None` (unknown root, absolute path, escape, missing, denied).
	pub fn resolve(&self, rel: &str) -> Option<PathBuf> {
		let (root, rest) = self.root(rel)?;
		let root = std::fs::canonicalize(root).ok()?;
		let real = std::fs::canonicalize(root.join(rest)).ok()?;
		(real.starts_with(&root) && !self.denied(&root).hides(&root, &real)).then_some(real)
	}

	/// The path `rel` stands for, whether it is there or not. Unchecked: never read or write there.
	pub(crate) fn lexical(&self, rel: &str) -> Option<PathBuf> {
		let (root, rest) = self.root(rel)?;
		Some(if rest.as_os_str().is_empty() { root } else { root.join(rest) })
	}

	/// The roots as they are now, and what is hidden in them: for many questions in a row. `more`: a folder that is
	/// shared besides them.
	pub(crate) fn open(&self, more: Option<&Path>) -> Open {
		let given = self.0.iter().map(|(_, root)| root.as_path()).chain(more);
		Open(given.filter_map(|g| std::fs::canonicalize(g).ok().map(|real| (g.to_path_buf(), self.denied(&real), real))).collect())
	}

	/// What a client gets that asks for `rel`: the file, or the folder without the paths it may not see.
	pub fn source(&self, rel: &str) -> Option<Source> {
		let real = self.resolve(rel)?;
		// Looked up once: a folder may hold tens of thousands of files. (Links below it are never followed.)
		let denied = self.denied(&std::fs::canonicalize(self.root(rel)?.0).ok()?);
		// (The key: after a restart it is looked up again, see `Config::restore`.)
		Some(Source::path(&real).filter(move |p| !denied.hides(&real, p)).key(rel))
	}

	/// The entries of `rel` (the roots for ""), folders first; empty when refused.
	pub fn list(&self, rel: &str) -> Vec<FsEntry> {
		if rel.trim_matches('/').is_empty() {
			return self.0.iter().map(|(name, _)| FsEntry { name: name.clone(), dir: true, size: 0, sentinel: false }).collect();
		}
		let Some(dir) = self.resolve(rel) else { return Vec::new() };
		let Some(root) = self.root(rel).and_then(|(root, _)| std::fs::canonicalize(root).ok()) else { return Vec::new() };
		let denied = self.denied(&root);
		let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
		let mut out: Vec<FsEntry> = rd
			.filter_map(|e| e.ok())
			.filter_map(|e| {
				let real = std::fs::canonicalize(e.path()).unwrap_or_else(|_| e.path());
				if denied.hides(if real.starts_with(&dir) { &dir } else { &root }, &real) {
					return None;
				}
				let md = std::fs::metadata(e.path()).ok()?;
				Some(FsEntry {
					name: e.file_name().to_string_lossy().into_owned(),
					dir: md.is_dir(),
					size: if md.is_dir() { 0 } else { md.len() },
					sentinel: false,
				})
			})
			.collect();
		out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
		cap(out)
	}
}

/// See [`FsRoots::open`]: each root as it was given, what it hides, and its real path.
pub(crate) struct Open(Vec<(PathBuf, Denied, PathBuf)>);

impl Open {
	/// May clients read and write `path`? It need not be there yet; then this holds for what is made there. Nothing on
	/// the way to it may be a link.
	pub fn allows(&self, path: &Path) -> bool {
		self.0.iter().any(|(given, denied, root)| {
			let Ok(rest) = path.strip_prefix(root).or_else(|_| path.strip_prefix(given)) else { return false };
			if rest.components().any(|c| !matches!(c, Component::Normal(_))) {
				return false;
			}
			let path = root.join(rest);
			let there = path.ancestors().find(|p| std::fs::symlink_metadata(p).is_ok());
			there.is_some_and(|p| std::fs::canonicalize(p).is_ok_and(|real| real == p)) && !denied.hides(root, &path)
		})
	}
}

/// Whether the folders of `dir` appear in `path`, in a row (in any letter case: a drive may not tell them apart).
fn holds(path: &Path, dir: &Path) -> bool {
	let names = |p: &Path| p.components().filter(|c| matches!(c, Component::Normal(_))).map(|c| c.as_os_str().to_ascii_lowercase()).collect::<Vec<_>>();
	let (path, dir) = (names(path), names(dir));
	!dir.is_empty() && path.windows(dir.len()).any(|w| w == dir)
}

/// The listing a client without control gets: one inert line that says why (the desktop host's text, which its
/// file manager shows in the user's language).
fn no_control() -> Vec<FsEntry> {
	vec![FsEntry { name: "No permission: the other device has not given you control".into(), dir: false, size: 0, sentinel: true }]
}

/// A listing cut to one datagram, with an inert "… N more" entry at the cut.
fn cap(mut entries: Vec<FsEntry>) -> Vec<FsEntry> {
	let mut used = 0;
	let mut keep = 0;
	for e in &entries {
		used += e.name.len() + 48;
		if used > LIST_BUDGET || keep == LIST_MAX {
			break;
		}
		keep += 1;
	}
	if keep < entries.len() {
		let more = entries.len() - keep;
		entries.truncate(keep);
		entries.push(FsEntry { name: format!("\u{2026} {more} more"), dir: false, size: 0, sentinel: true });
	}
	entries
}

fn transfer_id() -> u32 {
	use std::sync::atomic::{AtomicU32, Ordering};
	static NEXT: AtomicU32 = AtomicU32::new(1);
	NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Streams the file at `rel`; `None` when refused or failed (the caller then sends an empty transfer so the
/// client's download ends at once). `allowed` is asked before every chunk: a transfer stops when the client loses
/// control half way.
async fn send_file(roots: &FsRoots, tx: &Sender<DataMsg>, rel: &str, allowed: &(impl Fn() -> bool + Sync)) -> Option<()> {
	let path = roots.resolve(rel)?;
	let md = std::fs::metadata(&path).ok()?;
	if !md.is_file() {
		return None;
	}
	let name = path.file_name()?.to_string_lossy().into_owned();
	let size = md.len();
	let chunks = size.div_ceil(CHUNK as u64).max(1) as u32;
	let id = transfer_id();
	tx.send(DataMsg::FileBegin { id, name, size, chunks }).await.ok()?;
	// Small reads from a local disk: plain file reads, the send awaits pace them.
	let mut file = std::fs::File::open(&path).ok()?;
	let mut buf = vec![0u8; CHUNK];
	let mut index = 0u32;
	loop {
		use std::io::Read;
		let n = file.read(&mut buf).ok()?;
		if n == 0 {
			break;
		}
		if !allowed() {
			return None;
		}
		tx.send(DataMsg::FileChunk { id, index, data: buf[..n].to_vec() }).await.ok()?;
		index += 1;
	}
	tx.send(DataMsg::FileEnd { id }).await.ok()?;
	Some(())
}

/// The per-session `on_fs` handler: listings and downloads go out through `out`. `allowed`: the client has control.
pub(crate) fn on_fs(
	roots: FsRoots,
	out: Sender<DataMsg>,
	allowed: impl Fn() -> bool + Clone + Send + Sync + 'static,
) -> impl FnMut(DataMsg) + Send + 'static {
	move |m: DataMsg| match m {
		DataMsg::FsList { path } => {
			let (roots, tx, allowed) = (roots.clone(), out.clone(), allowed.clone());
			tokio::spawn(async move {
				let entries = tokio::task::spawn_blocking({
					let (path, allowed) = (path.clone(), allowed.clone());
					move || if allowed() { roots.list(&path) } else { Vec::new() }
				})
				.await
				.unwrap_or_default();
				// A slow listing may outlive the permission it started with.
				let entries = if allowed() { entries } else { no_control() };
				let _ = tx.send(DataMsg::FsEntries { path, entries }).await;
			});
		}
		DataMsg::FsGet { path } => {
			let (roots, tx, allowed) = (roots.clone(), out.clone(), allowed.clone());
			tokio::spawn(async move {
				let sent = allowed() && send_file(&roots, &tx, &path, &allowed).await.is_some();
				if !allowed() {
					let folder = path.rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
					let _ = tx.send(DataMsg::FsEntries { path: folder, entries: no_control() }).await;
				}
				if !sent {
					let name = Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(path);
					let id = transfer_id();
					let _ = tx.send(DataMsg::FileBegin { id, name, size: 0, chunks: 1 }).await;
					let _ = tx.send(DataMsg::FileEnd { id }).await;
				}
			});
		}
		_ => {}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn paths_stay_inside_their_root() {
		let dir = std::env::temp_dir().join(format!("pulsar-fs-{}", std::process::id()));
		let _ = std::fs::create_dir_all(dir.join("a/b"));
		std::fs::write(dir.join("a/b/f.txt"), b"hi").unwrap();
		std::fs::write(dir.join("a/b/key"), b"secret").unwrap();
		let roots = FsRoots(vec![(String::from("data"), dir.join("a"))], vec![dir.join("a/b/key")]);
		assert!(roots.resolve("data/b/key").is_none(), "a denied file");
		assert_eq!(roots.list("").len(), 1);
		assert!(roots.resolve("data/b/f.txt").is_some());
		assert!(roots.resolve("data/../a/b/f.txt").is_none(), "no ..");
		assert!(roots.resolve("/etc").is_none());
		assert!(roots.resolve("other/x").is_none());
		let l = roots.list("data/b");
		assert_eq!(l.len(), 1);
		assert_eq!(l[0].name, "f.txt");
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// The app's own folder is hidden wherever it shows up; only what is shared on purpose is not.
	#[test]
	fn a_denied_folder_is_hidden_except_a_root_inside_it() {
		let dir = std::env::temp_dir().join(format!("pulsar-fs-own-{}", std::process::id()));
		let own = dir.join("data/app");
		let copy = dir.join("mnt/sandbox").join(own.strip_prefix("/").unwrap_or(&own));
		for d in [&own.join("received"), &copy] {
			std::fs::create_dir_all(d).unwrap();
			std::fs::write(d.join("x"), b"x").unwrap();
		}
		std::fs::write(own.join("wake.json"), b"secret").unwrap();
		let root = |name: &str, d: PathBuf| (name.to_string(), d);
		let roots = FsRoots(
			vec![root("data", dir.join("data")), root("mnt", dir.join("mnt")), root("received", own.join("received"))],
			vec![own.clone()],
		);
		assert!(roots.list("data").is_empty());
		for p in ["data/app", "data/app/wake.json", "data/app/received/x"] {
			assert!(roots.resolve(p).is_none(), "{p}");
		}
		let inside = format!("mnt/sandbox/{}", own.strip_prefix("/").unwrap_or(&own).display());
		assert!(roots.resolve(&inside).is_none() && roots.resolve(&format!("{inside}/x")).is_none());
		assert_eq!(roots.list("received").len(), 1);
		assert!(roots.resolve("received/x").is_some());
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[tokio::test]
	async fn a_client_without_control_gets_no_files() {
		use std::sync::atomic::{AtomicBool, Ordering};
		use std::sync::Arc;
		let dir = std::env::temp_dir().join(format!("pulsar-fs-control-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		// Larger than the outbound queue holds, so the transfer waits for its reader.
		std::fs::write(dir.join("big"), vec![7u8; CHUNK * 100]).unwrap();
		let roots = FsRoots(vec![(String::from("d"), dir.clone())], Vec::new());
		let (tx, mut rx) = tokio::sync::mpsc::channel(4);
		let control = Arc::new(AtomicBool::new(false));
		let mut h = on_fs(roots, tx, {
			let control = control.clone();
			move || control.load(Ordering::SeqCst)
		});
		let refused = |m: Option<DataMsg>| matches!(m, Some(DataMsg::FsEntries { entries, .. }) if entries.len() == 1 && entries[0].sentinel);

		h(DataMsg::FsList { path: "d".into() });
		assert!(refused(rx.recv().await));
		h(DataMsg::FsGet { path: "d/big".into() });
		assert!(refused(rx.recv().await));
		assert!(matches!(rx.recv().await, Some(DataMsg::FileBegin { size: 0, .. })));
		assert!(matches!(rx.recv().await, Some(DataMsg::FileEnd { .. })));

		control.store(true, Ordering::SeqCst);
		h(DataMsg::FsList { path: "d".into() });
		assert!(matches!(rx.recv().await, Some(DataMsg::FsEntries { entries, .. }) if entries[0].name == "big"));
		h(DataMsg::FsGet { path: "d/big".into() });
		assert!(matches!(rx.recv().await, Some(DataMsg::FileBegin { chunks: 100, .. })));
		// Control taken half way: the transfer stops.
		control.store(false, Ordering::SeqCst);
		let mut chunks = 0;
		loop {
			match rx.recv().await {
				Some(DataMsg::FileChunk { .. }) => chunks += 1,
				m => {
					assert!(refused(m));
					break;
				}
			}
		}
		assert!(chunks < 10, "{chunks}");
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// Whatever a private folder is called: a link, a hard link, another letter case, a second mount (which passes on the
	/// number and the birth time of what it shows, as a hard link does).
	#[cfg(unix)]
	#[test]
	fn no_other_name_leads_into_a_denied_folder() {
		use std::os::unix::fs::symlink;
		let dir = std::env::temp_dir().join(format!("pulsar-fs-alias-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		let own = dir.join("data/app");
		for d in ["received", "transfers"] {
			std::fs::create_dir_all(own.join(d)).unwrap();
		}
		std::fs::write(own.join("identity.key"), b"secret").unwrap();
		std::fs::create_dir_all(dir.join("data/games/App")).unwrap();
		std::fs::create_dir_all(dir.join("mnt/usb0/PULSAR-APP/transfers")).unwrap();
		symlink(&own, dir.join("data/games/link")).unwrap();
		symlink(own.join("transfers"), dir.join("mnt/usb0/state")).unwrap();
		std::fs::hard_link(own.join("identity.key"), dir.join("mnt/usb0/photo.png")).unwrap();
		let roots = FsRoots(
			vec![("data".into(), dir.join("data")), ("mnt".into(), dir.join("mnt")), ("received".into(), own.join("received"))],
			vec![own.clone(), "pulsar-app".into()],
		);
		for p in [
			"data/app", "data/app/transfers", "data/games/link", "data/games/link/transfers", "data/games/../app", "mnt/usb0/state",
			"mnt/usb0/photo.png", "mnt/usb0/PULSAR-APP", "mnt/usb0/PULSAR-APP/transfers", "received/../transfers", "../data/app",
		] {
			assert!(roots.resolve(p).is_none() && roots.source(p).is_none(), "{p}");
		}
		assert!(roots.list("mnt/usb0").is_empty(), "{:?}", roots.list("mnt/usb0"));
		let open = roots.open(None);
		for p in ["data", "data/games", "data/games/App", "mnt/usb0", "received"] {
			let real = roots.resolve(p).unwrap_or_else(|| panic!("{p}"));
			assert!(open.allows(&real) && open.allows(&real.join("new")) && open.allows(&real.join("new/deep.txt")), "{p}");
		}
		assert!(!open.allows(&dir) && !open.allows(Path::new("data")) && !open.allows(Path::new("/")));
		// Neither what is there under another name, nor what would be made there.
		for p in [
			"data/app", "data/app/new", "data/app/identity.key", "data/games/link", "data/games/link/new", "data/games/../app/new",
			"mnt/usb0/photo.png", "mnt/usb0/state/new", "mnt/usb0/PULSAR-APP/new", "mnt/usb0/pulsar-APP", "mnt/usb1/Pulsar-App/transfers/x",
			"data/app/received/../identity.key", "none/x",
		] {
			assert!(!open.allows(&dir.join(p)), "{p}");
		}
		// A folder shared besides the roots, also when it was given through a link.
		let link = dir.join("way");
		symlink(own.join("transfers"), &link).unwrap();
		assert!(roots.open(Some(&link)).allows(&link.join("Game/new")));
		assert!(!roots.open(Some(&link)).allows(&own.join("identity.key")));
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// Folders of file systems that keep no birth time (as many a drive's) often have the same number: both of these
	/// are number 1. Only one of them is private. (A machine that mounted both within one clock tick gives them the
	/// same time too: they cannot be told apart then, and both stay hidden.)
	#[cfg(target_os = "linux")]
	#[test]
	fn another_file_systems_folder_with_the_same_number_is_not_denied() {
		let roots = FsRoots(vec![("all".into(), "/".into())], vec!["/proc".into()]);
		assert!(roots.resolve("all/proc").is_none());
		let (proc, sys) = (id(Path::new("/proc")).unwrap(), id(Path::new("/sys")).unwrap());
		if proc.ino == sys.ino {
			assert_eq!(roots.resolve("all/sys").is_some(), proc.stamp != sys.stamp);
		}
	}

	#[cfg(unix)]
	#[test]
	fn a_second_mount_shows_the_same_file_and_another_drive_does_not() {
		let a = Id { ino: 5, dev: 1, stamp: (true, 100, 7) };
		assert_eq!(a, Id { dev: 2, ..a }, "nullfs passes on all but the device");
		assert_eq!(a, Id { stamp: (true, 100, 8), ..a }, "changed in between");
		assert_ne!(a, Id { dev: 2, stamp: (true, 200, 7), ..a });
		assert_ne!(a, Id { dev: 2, stamp: (false, 100, 7), ..a }, "a time of another kind");
		assert_ne!(a, Id { ino: 6, ..a });
	}

	/// `unshare -rm cargo test -p pulsar-host-engine -- --ignored mounted_again`
	#[cfg(target_os = "linux")]
	#[ignore = "needs the right to mount"]
	#[test]
	fn a_denied_folder_mounted_again_is_still_denied() {
		let dir = std::env::temp_dir().join(format!("pulsar-fs-mount-{}", std::process::id()));
		let own = dir.join("data/app");
		for d in ["data/app/transfers/host", "data/homebrew", "mnt/data", "mnt/app", "mnt/state", "mnt/key", "mnt/usb0/games"] {
			std::fs::create_dir_all(dir.join(d)).unwrap();
		}
		std::fs::write(own.join("identity.key"), b"secret").unwrap();
		std::fs::write(dir.join("mnt/key/file"), b"").unwrap();
		let bind = |from: &str, to: &str| {
			let ok = std::process::Command::new("mount").arg("--bind").args([dir.join(from), dir.join(to)]).status().unwrap().success();
			assert!(ok, "{from} {to}");
		};
		bind("data", "mnt/data");
		bind("data/app", "mnt/app");
		bind("data/app/transfers", "mnt/state");
		bind("data/app/identity.key", "mnt/key/file");
		let roots = FsRoots(vec![("data".into(), dir.join("data")), ("mnt".into(), dir.join("mnt"))], vec![own.clone()]);
		for p in ["mnt/data/app", "mnt/data/app/transfers", "mnt/app", "mnt/app/transfers/host", "mnt/state", "mnt/state/host", "mnt/key/file"] {
			assert!(roots.resolve(p).is_none(), "{p}");
		}
		let names = |p: &str| roots.list(p).into_iter().map(|e| e.name).collect::<Vec<_>>();
		assert_eq!(names("mnt"), ["data", "key", "usb0"]);
		assert!(names("mnt/key").is_empty());
		for p in ["data/homebrew", "mnt/data/homebrew", "mnt/usb0/games"] {
			assert!(roots.resolve(p).is_some(), "{p}");
		}
		for m in ["mnt/key/file", "mnt/state", "mnt/app", "mnt/data"] {
			assert!(std::process::Command::new("umount").arg(dir.join(m)).status().unwrap().success());
		}
		let _ = std::fs::remove_dir_all(&dir);
	}
}
