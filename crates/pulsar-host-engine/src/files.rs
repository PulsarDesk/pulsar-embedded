//! The session file manager, host side: a client's `FsList` is answered with `FsEntries`, its `FsGet` with the
//! file as `FileBegin` / `FileChunk` / `FileEnd` (the desktop app's file manager speaks this).
//!
//! Paths are relative and start with the name of one of the host's roots (`data/homebrew`, `mnt/usb0/x.bin`);
//! "" lists the roots. Every path is resolved (`..` and links included) and must stay inside its root.
//! While a client has no control it gets nothing, and is told so (see [`no_control`]).
//!
//! That is how older clients download. Newer ones, and everything a client sends, use pulsar-core's file transfers
//! (`pulsar_core::transfer`): [`Copies`] says where they keep their state and what they may touch.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use pulsar_core::service::{DataMsg, FsEntry};
use pulsar_core::transfer::{Config, Source, Status, Transfers};
use pulsar_core::Session;
use tokio::sync::mpsc::Sender;

/// One datagram per message, JSON-encoded bytes: 2 KiB of file per chunk keeps a chunk well under the UDP
/// limit (the desktop app uses the same size).
const CHUNK: usize = 2048;
/// A listing is one datagram too.
const LIST_BUDGET: usize = 48 * 1024;
const LIST_MAX: usize = 500;

/// The folders a client may browse: (name shown at the top, real path), and paths inside them it may never see
/// (secrets: keys, passwords). A denied path and everything under it is left out of listings and refused, also
/// where the same folders show up below another one (a sandbox mount, a backup). A root that itself lies inside
/// a denied folder is shared on purpose.
#[derive(Clone, Debug, Default)]
pub struct FsRoots(pub Vec<(String, PathBuf)>, pub Vec<PathBuf>);

impl FsRoots {
	/// The real path of the root `rel` starts with.
	fn root(&self, rel: &str) -> Option<PathBuf> {
		let first = rel.trim_matches('/').split('/').next()?;
		let (_, root) = self.0.iter().find(|(name, _)| name == first)?;
		std::fs::canonicalize(root).ok()
	}

	/// `rel` as a real path inside its root, or `None` (unknown root, absolute path, escape, missing).
	pub fn resolve(&self, rel: &str) -> Option<PathBuf> {
		let root = self.root(rel)?;
		let rest = Path::new(rel.trim_matches('/').split_once('/').map_or("", |(_, rest)| rest));
		if rest.components().any(|c| !matches!(c, Component::Normal(_))) {
			return None;
		}
		let real = std::fs::canonicalize(root.join(rest)).ok()?;
		(real.starts_with(&root) && !self.denied(&root, &real)).then_some(real)
	}

	fn denied(&self, root: &Path, real: &Path) -> bool {
		self.1.iter().any(|d| {
			let hit = |d: &Path| holds(real, d) && !holds(root, d);
			hit(d) || std::fs::canonicalize(d).is_ok_and(|d| hit(&d))
		})
	}

	/// What a client gets that asks for `rel`: the file, or the folder without the paths it may not see.
	pub fn source(&self, rel: &str) -> Option<Source> {
		let real = self.resolve(rel)?;
		let root = self.root(rel)?;
		// Looked up once: a folder may hold tens of thousands of files. (Links below it are never followed.)
		let denied: Vec<PathBuf> = self
			.1
			.iter()
			.flat_map(|d| [Some(d.clone()), std::fs::canonicalize(d).ok()])
			.flatten()
			.filter(|d| !holds(&root, d))
			.collect();
		Some(Source::path(real).filter(move |p| !denied.iter().any(|d| holds(p, d))))
	}

	/// Where a client's files go: the folder it names when that is one below `received`, else `received` itself. A client
	/// reads in all of the roots, but it only ever wrote there.
	fn target(&self, received: &Path, dest: &str) -> PathBuf {
		let inside = |p: &PathBuf| p.is_dir() && std::fs::canonicalize(received).is_ok_and(|r| p.starts_with(r));
		self.resolve(dest).filter(inside).unwrap_or_else(|| received.to_path_buf())
	}

	/// The entries of `rel` (the roots for ""), folders first; empty when refused.
	pub fn list(&self, rel: &str) -> Vec<FsEntry> {
		if rel.trim_matches('/').is_empty() {
			return self.0.iter().map(|(name, _)| FsEntry { name: name.clone(), dir: true, size: 0, sentinel: false }).collect();
		}
		let Some(dir) = self.resolve(rel) else { return Vec::new() };
		let root = self.root(rel).unwrap_or_default();
		let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
		let mut out: Vec<FsEntry> = rd
			.filter_map(|e| e.ok())
			.filter_map(|e| {
				if self.denied(&root, &std::fs::canonicalize(e.path()).unwrap_or_else(|_| e.path())) {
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

/// Whether the folders of `dir` appear in `path`, in a row.
fn holds(path: &Path, dir: &Path) -> bool {
	let names = |p: &Path| p.components().filter(|c| matches!(c, Component::Normal(_))).map(|c| c.as_os_str().to_owned()).collect::<Vec<_>>();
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

/// File transfers with the clients (`HostExtras::copies`; none without it). A client needs control for them, asked all
/// the time: taking it, or removing the device's pairing, stops them at once.
#[derive(Clone)]
pub struct Copies {
	/// A private folder for what is needed to go on after a dropped connection or a restart.
	pub state_dir: PathBuf,
	/// Where the clients' files and folders are saved. Never over something that is there: they get another name.
	pub received: PathBuf,
	/// The permissions they get (`None`: the system's default).
	pub file_mode: Option<u32>,
	/// A session (its id) with this device (its key, hex) has its transfers from now on, until
	/// [`crate::HostEvent::SessionEnded`]: drop them then.
	pub on_start: Arc<dyn Fn(u64, String, Transfers) + Send + Sync>,
	/// How a session's transfers go; from a thread of the transfer.
	pub on_status: Arc<dyn Fn(u64, Status) + Send + Sync>,
}

impl Copies {
	/// The transfers of an accepted session. `allowed`: the client has control.
	pub(crate) async fn start(
		&self,
		session: &Session,
		roots: Option<FsRoots>,
		allowed: impl Fn() -> bool + Send + Sync + 'static,
	) -> Transfers {
		let sid = session.id();
		let roots = Arc::new(roots.unwrap_or_default());
		let mut config = Config::new(&self.state_dir);
		config.allowed = Arc::new(allowed);
		config.file_mode = self.file_mode;
		config.accept = {
			let (roots, received) = (roots.clone(), self.received.clone());
			Arc::new(move |offer| Ok(roots.target(&received, &offer.dest)))
		};
		config.resolve = Arc::new(move |path| roots.source(path));
		let on_status = self.on_status.clone();
		config.on_status = Arc::new(move |s| on_status(sid, s));
		let transfers = Transfers::start(session, config).await;
		let key = session.peer_pubkey().await.map(|k| k.iter().map(|b| format!("{b:02x}")).collect()).unwrap_or_default();
		(self.on_start)(sid, key, transfers.clone());
		transfers
	}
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
}
