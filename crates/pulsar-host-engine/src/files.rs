//! The session file manager, host side: a client's `FsList` is answered with `FsEntries`, its `FsGet` with the
//! file as `FileBegin` / `FileChunk` / `FileEnd` (the desktop app's file manager speaks this).
//!
//! Paths are relative and start with the name of one of the host's roots (`data/homebrew`, `mnt/usb0/x.bin`);
//! "" lists the roots. Every path is resolved (`..` and links included) and must stay inside its root.

use std::path::{Component, Path, PathBuf};

use pulsar_core::service::{DataMsg, FsEntry};
use tokio::sync::mpsc::Sender;

/// One datagram per message, JSON-encoded bytes: 2 KiB of file per chunk keeps a chunk well under the UDP
/// limit (the desktop app uses the same size).
const CHUNK: usize = 2048;
/// A listing is one datagram too.
const LIST_BUDGET: usize = 48 * 1024;
const LIST_MAX: usize = 500;

/// The folders a client may browse: (name shown at the top, real path), and paths inside them it may never see
/// (secrets: keys, passwords). A denied path and everything under it is left out of listings and refused.
#[derive(Clone, Debug, Default)]
pub struct FsRoots(pub Vec<(String, PathBuf)>, pub Vec<PathBuf>);

impl FsRoots {
	/// `rel` as a real path inside its root, or `None` (unknown root, absolute path, escape, missing).
	pub fn resolve(&self, rel: &str) -> Option<PathBuf> {
		let rel = rel.trim_matches('/');
		let mut parts = rel.splitn(2, '/');
		let first = parts.next()?;
		let (_, root) = self.0.iter().find(|(name, _)| name == first)?;
		let root = std::fs::canonicalize(root).ok()?;
		let rest = Path::new(parts.next().unwrap_or(""));
		if rest.components().any(|c| !matches!(c, Component::Normal(_))) {
			return None;
		}
		let real = std::fs::canonicalize(root.join(rest)).ok()?;
		(real.starts_with(&root) && !self.denied(&real)).then_some(real)
	}

	fn denied(&self, real: &Path) -> bool {
		self.1.iter().any(|d| std::fs::canonicalize(d).map(|d| real.starts_with(d)).unwrap_or(false) || real.starts_with(d))
	}

	/// The entries of `rel` (the roots for ""), folders first; empty when refused.
	pub fn list(&self, rel: &str) -> Vec<FsEntry> {
		if rel.trim_matches('/').is_empty() {
			return self.0.iter().map(|(name, _)| FsEntry { name: name.clone(), dir: true, size: 0, sentinel: false }).collect();
		}
		let Some(dir) = self.resolve(rel) else { return Vec::new() };
		let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
		let mut out: Vec<FsEntry> = rd
			.filter_map(|e| e.ok())
			.filter_map(|e| {
				if self.denied(&std::fs::canonicalize(e.path()).unwrap_or_else(|_| e.path())) {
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
/// client's download ends at once).
async fn send_file(roots: &FsRoots, tx: &Sender<DataMsg>, rel: &str) -> Option<()> {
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
		tx.send(DataMsg::FileChunk { id, index, data: buf[..n].to_vec() }).await.ok()?;
		index += 1;
	}
	tx.send(DataMsg::FileEnd { id }).await.ok()?;
	Some(())
}

/// The per-session `on_fs` handler: listings and downloads go out through `out`.
pub(crate) fn on_fs(roots: FsRoots, out: Sender<DataMsg>) -> impl FnMut(DataMsg) + Send + 'static {
	move |m: DataMsg| match m {
		DataMsg::FsList { path } => {
			let (roots, tx) = (roots.clone(), out.clone());
			tokio::spawn(async move {
				let entries = tokio::task::spawn_blocking({
					let path = path.clone();
					move || roots.list(&path)
				})
				.await
				.unwrap_or_default();
				let _ = tx.send(DataMsg::FsEntries { path, entries }).await;
			});
		}
		DataMsg::FsGet { path } => {
			let (roots, tx) = (roots.clone(), out.clone());
			tokio::spawn(async move {
				if send_file(&roots, &tx, &path).await.is_none() {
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
}
