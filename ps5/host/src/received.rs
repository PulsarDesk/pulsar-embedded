//! Files the other side sends (`DataMsg::FileBegin` / `FileChunk` / `FileEnd`), written to `received/` in the app's
//! folder as they come.
//!
//! The folder holds at most [`Limits::folder_bytes`] in [`Limits::files`] files, and a file is only taken when
//! [`Limits::keep_free`] of the console's storage stays free after it. A file never grows past the size it was
//! announced with.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const GIB: u64 = 1 << 30;
/// A transfer that is silent this long is over: its places are free again.
const IDLE: Duration = Duration::from_secs(60);
/// Free space is measured again after this much was written (games and downloads write too).
const MEASURE_EVERY: u64 = 64 << 20;
/// A refusal is told once in this time.
const TELL_EVERY: Duration = Duration::from_secs(10);

pub const FULL: &str = "File not received: the folder for received files on this PS5 is full (10 GB or 1000 files). Delete some of them first.";
pub const NO_SPACE: &str = "File not received: this PS5 is low on storage.";
pub const TOO_MANY: &str = "File not received: too many files at once. Send it again when the others are done.";
pub const FAILED: &str = "File not received: this PS5 could not save it.";

pub struct Limits {
	pub folder_bytes: u64,
	pub files: usize,
	pub keep_free: u64,
	/// The folder's limit when the free space cannot be measured.
	pub blind_bytes: u64,
	/// Transfers at the same time.
	pub open: usize,
}

const LIMITS: Limits = Limits { folder_bytes: 10 * GIB, files: 1000, keep_free: 2 * GIB, blind_bytes: GIB, open: 16 };

struct Transfer {
	name: String,
	path: PathBuf,
	file: std::fs::File,
	size: u64,
	written: u64,
	measured: u64,
	at: Instant,
}

impl Transfer {
	/// It ends without its `FileEnd`: a whole file stays, a part of one goes.
	fn give_up(self) {
		drop(self.file);
		if self.written < self.size {
			let _ = std::fs::remove_file(&self.path);
		}
	}
}

pub struct Incoming {
	limits: Limits,
	/// Free bytes of the storage a folder is on.
	free: fn(&Path) -> Option<u64>,
	/// By sender (the host's session id, 0 in the client) and its transfer id.
	open: HashMap<(u64, u32), Transfer>,
	told: Option<(u64, Instant)>,
}

impl Default for Incoming {
	fn default() -> Self {
		Incoming { limits: LIMITS, free: free_space, open: HashMap::new(), told: None }
	}
}

impl Incoming {
	/// A file starts. `Some`: refused, and this is what to tell the sender.
	pub fn begin(&mut self, from: u64, id: u32, name: &str, size: u64, dir: &Path) -> Option<&'static str> {
		// Another file with this id replaces the one before.
		if let Some(old) = self.open.remove(&(from, id)) {
			old.give_up();
		}
		let stale: Vec<_> = self.open.iter().filter(|(_, t)| t.at.elapsed() >= IDLE).map(|(k, _)| *k).collect();
		for k in stale {
			if let Some(t) = self.open.remove(&k) {
				t.give_up();
			}
		}
		// Only the file's own name, never a path from the other side.
		let name: String = name.rsplit(['/', '\\']).next().unwrap_or("file").chars().filter(|c| !c.is_control()).take(120).collect();
		let name = if name.is_empty() || name == "." || name == ".." { String::from("file") } else { name };
		let folder = dir.join("received");
		let _ = std::fs::create_dir_all(&folder);
		if let Err(why) = self.room(&folder, size) {
			log!("files: {name} ({size} bytes) refused: {why}");
			return self.tell(from, why);
		}
		let mut path = folder.join(&name);
		let mut n = 1;
		while path.exists() {
			path = folder.join(format!("{n}-{name}"));
			n += 1;
		}
		match std::fs::File::create(&path) {
			Ok(file) => {
				log!("files: receiving {name} ({size} bytes)");
				let name = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or(name);
				self.open.insert((from, id), Transfer { name, path, file, size, written: 0, measured: 0, at: Instant::now() });
				None
			}
			Err(e) => {
				log!("files: cannot save {name}: {e}");
				self.tell(from, FAILED)
			}
		}
	}

	/// Is there room for `size` more bytes, next to what the open transfers still bring?
	fn room(&self, folder: &Path, size: u64) -> Result<(), &'static str> {
		if self.open.len() >= self.limits.open {
			return Err(TOO_MANY);
		}
		let (mut files, mut used) = (0usize, 0u64);
		for e in std::fs::read_dir(folder).map_err(|_| FAILED)?.flatten() {
			files += 1;
			used = used.saturating_add(e.metadata().map(|m| m.len()).unwrap_or(0));
		}
		let coming = self.open.values().fold(size, |n, t| n.saturating_add(t.size - t.written));
		let free = (self.free)(folder);
		let most = if free.is_some() { self.limits.folder_bytes } else { self.limits.blind_bytes };
		if files >= self.limits.files || used.saturating_add(coming) > most {
			return Err(FULL);
		}
		if free.is_some_and(|f| f < coming.saturating_add(self.limits.keep_free)) {
			return Err(NO_SPACE);
		}
		Ok(())
	}

	/// The next piece. `Some`: the file cannot go on, and this is what to tell the sender.
	pub fn chunk(&mut self, from: u64, id: u32, data: &[u8]) -> Option<&'static str> {
		let t = self.open.get_mut(&(from, id))?;
		let data = &data[..data.len().min((t.size - t.written).min(usize::MAX as u64) as usize)];
		let mut why = None;
		if t.written - t.measured >= MEASURE_EVERY {
			t.measured = t.written;
			if (self.free)(&t.path).is_some_and(|f| f < self.limits.keep_free) {
				why = Some(NO_SPACE);
			}
		}
		if why.is_none() {
			match t.file.write_all(data) {
				Ok(()) => {
					t.written += data.len() as u64;
					t.at = Instant::now();
					return None;
				}
				Err(e) => {
					log!("files: cannot write {}: {e}", t.name);
					why = Some(FAILED);
				}
			}
		}
		let t = self.open.remove(&(from, id))?;
		log!("files: {} given up after {} of {} bytes", t.name, t.written, t.size);
		// Always a part: a whole file has no more bytes to fail on.
		drop(t.file);
		let _ = std::fs::remove_file(&t.path);
		self.tell(from, why?)
	}

	/// The file is there: its name.
	pub fn end(&mut self, from: u64, id: u32) -> Option<String> {
		self.open.remove(&(from, id)).map(|t| t.name)
	}

	/// The sender left.
	pub fn forget(&mut self, from: u64) {
		let gone: Vec<_> = self.open.keys().filter(|k| k.0 == from).copied().collect();
		for k in gone {
			if let Some(t) = self.open.remove(&k) {
				t.give_up();
			}
		}
	}

	fn tell(&mut self, from: u64, why: &'static str) -> Option<&'static str> {
		if self.told.is_some_and(|(f, at)| f == from && at.elapsed() < TELL_EVERY) {
			return None;
		}
		self.told = Some((from, Instant::now()));
		Some(why)
	}
}

#[cfg(target_os = "freebsd")]
fn free_space(path: &Path) -> Option<u64> {
	use std::os::unix::ffi::OsStrExt;
	let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
	let mut st = std::mem::MaybeUninit::<libc::statfs>::zeroed();
	// SAFETY: a C string and room for the struct, which is only read when the call filled it.
	let st = unsafe {
		if libc::statfs(path.as_ptr(), st.as_mut_ptr()) != 0 {
			return None;
		}
		st.assume_init()
	};
	Some((st.f_bavail.max(0) as u64).saturating_mul(st.f_bsize as u64))
}

/// The simulator on a PC: not measured.
#[cfg(not(target_os = "freebsd"))]
fn free_space(_: &Path) -> Option<u64> {
	None
}

#[cfg(test)]
mod tests {
	use super::*;

	fn rig(name: &str, free: fn(&Path) -> Option<u64>) -> (Incoming, PathBuf) {
		let dir = std::env::temp_dir().join(format!("pulsar-received-{name}-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		let limits = Limits { folder_bytes: 100, files: 5, keep_free: 50, blind_bytes: 20, open: 3 };
		(Incoming { limits, free, ..Incoming::default() }, dir)
	}

	fn files(dir: &Path) -> usize {
		std::fs::read_dir(dir.join("received")).map(|d| d.count()).unwrap_or(0)
	}

	#[test]
	fn files_arrive_under_their_own_names() {
		let (mut r, dir) = rig("names", |_| Some(1000));
		for (id, want) in [(1, "a.txt"), (2, "1-a.txt")] {
			assert_eq!(r.begin(7, id, "../x/a.txt", 4, &dir), None);
			assert_eq!(r.chunk(7, id, b"ab"), None);
			assert_eq!(r.chunk(7, id, b"cd"), None);
			assert_eq!(r.end(7, id).as_deref(), Some(want));
			assert_eq!(std::fs::read(dir.join("received").join(want)).unwrap(), b"abcd");
		}
		// The same transfer id of two senders is two files.
		assert_eq!(r.begin(7, 3, "b", 1, &dir), None);
		assert_eq!(r.begin(8, 3, "c", 1, &dir), None);
		r.chunk(7, 3, b"1");
		r.chunk(8, 3, b"2");
		assert_eq!((r.end(7, 3), r.end(8, 3)), (Some("b".into()), Some("c".into())));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn the_folder_has_a_size_and_a_count() {
		let (mut r, dir) = rig("full", |_| Some(1000));
		assert_eq!(r.begin(1, 1, "a", 60, &dir), None);
		// What is still to come counts.
		assert_eq!(r.begin(2, 1, "b", 41, &dir), Some(FULL));
		assert_eq!(r.begin(2, 1, "b", 41, &dir), None, "told once");
		assert_eq!(r.begin(3, 1, "b", u64::MAX, &dir), Some(FULL));
		assert_eq!(files(&dir), 1);
		assert_eq!(r.chunk(1, 1, &[0; 60]), None);
		r.end(1, 1);
		for id in 0..4 {
			assert_eq!(r.begin(4, id, "c", 0, &dir), None);
			r.end(4, id);
		}
		assert_eq!(r.begin(4, 9, "c", 0, &dir), Some(FULL));
		assert_eq!(files(&dir), 5);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn storage_stays_free() {
		let (mut r, dir) = rig("space", |_| Some(90));
		assert_eq!(r.begin(1, 1, "a", 40, &dir), None);
		assert_eq!(r.begin(1, 2, "b", 1, &dir), Some(NO_SPACE));
		let _ = std::fs::remove_dir_all(&dir);
		// Not measurable: the small limit.
		let (mut r, dir) = rig("blind", |_| None);
		assert_eq!(r.begin(1, 1, "a", 20, &dir), None);
		assert_eq!(r.begin(1, 2, "b", 1, &dir), Some(FULL));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_file_never_outgrows_its_size() {
		let (mut r, dir) = rig("liar", |_| Some(1000));
		r.begin(1, 1, "a", 3, &dir);
		for _ in 0..10 {
			assert_eq!(r.chunk(1, 1, &[1; 50]), None);
		}
		r.end(1, 1);
		assert_eq!(std::fs::metadata(dir.join("received/a")).unwrap().len(), 3);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn storage_running_out_ends_a_transfer() {
		let (mut r, dir) = rig("out", |p| Some(if p.ends_with("a") { 0 } else { u64::MAX }));
		r.limits.folder_bytes = u64::MAX;
		r.begin(1, 1, "a", 1 << 30, &dir);
		let piece = vec![0; 32 << 20];
		assert_eq!(r.chunk(1, 1, &piece), None);
		assert_eq!(r.chunk(1, 1, &piece), None);
		assert_eq!(r.chunk(1, 1, &piece), Some(NO_SPACE));
		assert_eq!(r.end(1, 1), None);
		assert_eq!(files(&dir), 0, "no part is left");
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_sender_that_leaves_leaves_no_parts() {
		let (mut r, dir) = rig("left", |_| Some(1000));
		for id in 0..3 {
			assert_eq!(r.begin(1, id, "a", 2, &dir), None);
		}
		assert_eq!(r.begin(2, 1, "b", 2, &dir), Some(TOO_MANY));
		r.chunk(1, 0, b"ab");
		r.chunk(1, 1, b"a");
		r.forget(1);
		// The whole one stays, though its end never came.
		assert_eq!(files(&dir), 1);
		assert_eq!(r.begin(2, 1, "b", 2, &dir), None);
		let _ = std::fs::remove_dir_all(&dir);
	}
}
