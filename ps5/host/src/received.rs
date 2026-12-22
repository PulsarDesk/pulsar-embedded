//! Files the other side sends (`DataMsg::FileBegin` / `FileChunk` / `FileEnd`), written to `received/` in the app's
//! folder as they come.
//!
//! There is no limit on their size or number: people copy whole games to their own console. A file is refused when
//! it does not fit the free storage, and given up when it cannot be written. A transfer that is slow or paused is
//! kept as long as its sender is connected.
//!
//! The pieces travel as datagrams, which can be lost or change places, and nothing sends them again. So each piece is
//! written where its index says, and a file only counts as received when all of them are there. A file never grows
//! past the size it was announced with.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Files held open at the same time. More transfers than that take turns: a file is opened again for its next piece.
const HANDLES: usize = 32;
/// The room a transfer still needs is not kept for it once it is silent this long (the transfer itself stays).
const IDLE: Duration = Duration::from_secs(60);
/// How long pieces may still come in after the end was announced.
pub const LATE: Duration = Duration::from_secs(3);
/// A refusal is told once in this time.
const TELL_EVERY: Duration = Duration::from_secs(10);
/// Longest file name kept, in bytes (file systems take 255; room for a number in front).
const NAME_MAX: usize = 240;

pub const NO_SPACE: &str = "File not received: it does not fit the free storage of this PS5.";
pub const FAILED: &str = "File not received: this PS5 could not save it.";
pub const LOST: &str = "File not received: parts of it were lost on the way. Send it again.";

/// When to notify about received files.
#[derive(Default)]
pub struct Notices {
	told: Option<Instant>,
	since: usize,
}

impl Notices {
	/// A file came in: the notification to show, if any. A folder of thousands of files shows one now and then.
	pub fn received(&mut self, name: &str) -> Option<String> {
		self.since += 1;
		if self.told.is_some_and(|at| at.elapsed() < TELL_EVERY) {
			return None;
		}
		self.told = Some(Instant::now());
		let n = std::mem::take(&mut self.since);
		Some(if n > 1 { format!("Pulsar: received {n} files, last {name}") } else { format!("Pulsar: received {name}") })
	}
}

/// A step of a transfer that matters to somebody.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
	/// Nothing to say.
	Going,
	/// The file is there: its name.
	Received(String),
	/// It is not taken, or cannot go on: what to tell the sender.
	Refused(&'static str),
}

struct Transfer {
	name: String,
	path: PathBuf,
	/// Closed while other transfers need the handle.
	file: Option<File>,
	/// Where the next write goes without a seek.
	pos: u64,
	size: u64,
	chunks: u32,
	/// The length of every piece but the last, once one was seen.
	piece: Option<u64>,
	/// The pieces that are there: start -> end (exclusive), never touching.
	have: BTreeMap<u32, u32>,
	written: u64,
	at: Instant,
	/// Its end was announced.
	ended: Option<Instant>,
}

impl Transfer {
	fn left(&self) -> u64 {
		self.size - self.written
	}

	/// Where piece `index` of `len` bytes goes; `None`: it is not one of this file, or is there already.
	fn place(&mut self, index: u32, len: u64) -> Option<u64> {
		let last = self.chunks.checked_sub(1)?;
		if index > last || len == 0 || len > self.left() || self.has(index) {
			return None;
		}
		if index == last {
			let at = self.size - len;
			return (self.piece.is_none_or(|p| p * last as u64 == at)).then_some(at);
		}
		let piece = *self.piece.get_or_insert(len);
		// All pieces are as long as the first one, and that length fits the announced size and count.
		(len == piece && self.size.div_ceil(piece) == self.chunks as u64).then_some(index as u64 * piece)
	}

	fn has(&self, index: u32) -> bool {
		self.have.range(..=index).next_back().is_some_and(|(_, end)| index < *end)
	}

	fn note(&mut self, index: u32) {
		let (mut start, mut end) = (index, index + 1);
		if let Some((s, e)) = self.have.range(..index).next_back().map(|(s, e)| (*s, *e)) {
			if e == index {
				start = s;
			}
		}
		if let Some(e) = self.have.remove(&end) {
			end = e;
		}
		self.have.insert(start, end);
	}

	fn write(&mut self, at: u64, data: &[u8]) -> std::io::Result<()> {
		if self.file.is_none() {
			self.file = Some(File::options().write(true).open(&self.path)?);
			self.pos = 0;
		}
		let Some(file) = &mut self.file else { return Ok(()) };
		if self.pos != at {
			file.seek(SeekFrom::Start(at))?;
		}
		// Unknown until the write is through.
		self.pos = u64::MAX;
		file.write_all(data)?;
		self.pos = at + data.len() as u64;
		Ok(())
	}
}

pub struct Incoming {
	/// Free bytes of the storage a folder is on.
	free: fn(&Path) -> Option<u64>,
	/// By sender (the host's session id, 0 in the client) and its transfer id.
	open: HashMap<(u64, u32), Transfer>,
	/// What the open transfers still bring.
	coming: u128,
	/// Transfers with an open file, the one opened last at the end.
	handles: std::collections::VecDeque<(u64, u32)>,
	/// The number to try next for a name that is taken: a game has thousands of files with one name.
	numbers: HashMap<String, u32>,
	told: Option<(u64, Instant)>,
}

impl Default for Incoming {
	fn default() -> Self {
		Incoming {
			free: free_space,
			open: HashMap::new(),
			coming: 0,
			handles: Default::default(),
			numbers: HashMap::new(),
			told: None,
		}
	}
}

impl Incoming {
	/// A file starts, in `chunks` pieces.
	pub fn begin(&mut self, from: u64, id: u32, name: &str, size: u64, chunks: u32, dir: &Path) -> Outcome {
		// Another file with this id replaces the one before.
		self.give_up((from, id));
		let name = file_name(name);
		let folder = dir.join("received");
		let _ = std::fs::create_dir_all(&folder);
		if !self.fits(&folder, size) {
			log!("files: {name} ({size} bytes) refused: it does not fit");
			return self.refuse(from, NO_SPACE);
		}
		self.free_handle();
		match self.create(&folder, &name) {
			Ok((name, path, file)) => {
				log!("files: receiving {name} ({size} bytes)");
				self.coming += size as u128;
				self.handles.push_back((from, id));
				let t = Transfer {
					name,
					path,
					file: Some(file),
					pos: 0,
					size,
					chunks,
					piece: None,
					have: BTreeMap::new(),
					written: 0,
					at: Instant::now(),
					ended: None,
				};
				self.open.insert((from, id), t);
				Outcome::Going
			}
			Err(e) => {
				log!("files: cannot save {name}: {e}");
				self.refuse(from, reason(&e))
			}
		}
	}

	/// Does it fit the free storage, next to what the open transfers still bring? Unknown: it does, and a write
	/// tells.
	fn fits(&self, folder: &Path, size: u64) -> bool {
		let Some(free) = (self.free)(folder) else { return true };
		let free = free as u128;
		size as u128 + self.coming <= free
			// One that is silent may never go on: its room is not kept.
			|| self.open.values().filter(|t| t.at.elapsed() < IDLE).fold(size as u128, |n, t| n + t.left() as u128) <= free
	}

	/// A new file under this name, or with a number in front when there is one.
	fn create(&mut self, folder: &Path, name: &str) -> std::io::Result<(String, PathBuf, File)> {
		let mut n = 0;
		loop {
			let shown = if n == 0 { name.to_string() } else { format!("{n}-{name}") };
			let path = folder.join(&shown);
			match File::options().write(true).create_new(true).open(&path) {
				Ok(file) => {
					if n > 0 {
						self.numbers.insert(name.to_string(), n + 1);
					}
					return Ok((shown, path, file));
				}
				Err(e) if e.kind() == ErrorKind::AlreadyExists => {
					n = if n == 0 { self.numbers.get(name).copied().unwrap_or(1) } else { n + 1 };
				}
				Err(e) => return Err(e),
			}
		}
	}

	/// Closes the file opened longest ago when too many are open. Its transfer goes on.
	fn free_handle(&mut self) {
		while self.handles.len() >= HANDLES {
			let Some(key) = self.handles.pop_front() else { return };
			if let Some(t) = self.open.get_mut(&key) {
				t.file = None;
			}
		}
	}

	/// The next piece.
	pub fn chunk(&mut self, from: u64, id: u32, index: u32, data: &[u8]) -> Outcome {
		let key = (from, id);
		let Some(t) = self.open.get_mut(&key) else { return Outcome::Going };
		t.at = Instant::now();
		let len = data.len() as u64;
		let Some(at) = t.place(index, len) else { return Outcome::Going };
		if t.file.is_none() {
			self.free_handle();
			self.handles.push_back(key);
		}
		let Some(t) = self.open.get_mut(&key) else { return Outcome::Going };
		if let Err(e) = t.write(at, data) {
			log!("files: cannot write {}: {e}; given up after {} of {} bytes", t.name, t.written, t.size);
			self.give_up(key);
			return self.refuse(from, reason(&e));
		}
		t.note(index);
		t.written += len;
		self.coming -= len as u128;
		if t.left() == 0 {
			// Whole, whether its end comes or gets lost.
			return self.done(key);
		}
		Outcome::Going
	}

	/// The sender is through with the file. Pieces that were overtaken may still come: see [`Incoming::overdue`].
	pub fn end(&mut self, from: u64, id: u32) -> Outcome {
		let key = (from, id);
		match self.open.get_mut(&key) {
			Some(t) if t.left() == 0 => self.done(key),
			Some(t) => {
				t.ended = Some(Instant::now());
				Outcome::Going
			}
			None => Outcome::Going,
		}
	}

	/// Is a file waiting for pieces though its end was announced?
	pub fn waiting(&self, from: u64, id: u32) -> bool {
		self.open.get(&(from, id)).is_some_and(|t| t.ended.is_some())
	}

	/// Gives up this file when the pieces it lacked at its end are not here after [`LATE`]: they are lost.
	pub fn overdue(&mut self, from: u64, id: u32) -> Outcome {
		let key = (from, id);
		// Pieces still arriving: not over.
		let Some(t) = self.open.get(&key).filter(|t| t.ended.is_some() && t.at.elapsed() >= LATE) else {
			return Outcome::Going;
		};
		log!("files: {} lacks {} of {} bytes: lost on the way", t.name, t.left(), t.size);
		self.give_up(key);
		self.refuse(from, LOST)
	}

	/// [`Incoming::overdue`] for every file, for a caller that comes by often.
	pub fn all_overdue(&mut self) -> Option<&'static str> {
		if self.open.is_empty() {
			return None;
		}
		let late: Vec<_> = self.open.iter().filter(|(_, t)| t.ended.is_some()).map(|(k, _)| *k).collect();
		late.into_iter().fold(None, |told, (from, id)| match self.overdue(from, id) {
			Outcome::Refused(why) => Some(why),
			_ => told,
		})
	}

	/// The sender left: what it did not finish goes.
	pub fn forget(&mut self, from: u64) {
		let gone: Vec<_> = self.open.keys().filter(|k| k.0 == from).copied().collect();
		for k in gone {
			self.give_up(k);
		}
		if self.open.is_empty() {
			self.numbers.clear();
		}
	}

	fn done(&mut self, key: (u64, u32)) -> Outcome {
		self.close(key).map_or(Outcome::Going, |t| Outcome::Received(t.name))
	}

	/// The transfer ends without the whole file: the part goes. (An empty file is whole, its end is missing.)
	fn give_up(&mut self, key: (u64, u32)) {
		if let Some(t) = self.close(key) {
			if t.left() > 0 {
				drop(t.file);
				let _ = std::fs::remove_file(&t.path);
			}
		}
	}

	fn close(&mut self, key: (u64, u32)) -> Option<Transfer> {
		let t = self.open.remove(&key)?;
		self.coming -= t.left() as u128;
		if t.file.is_some() {
			self.handles.retain(|k| *k != key);
		}
		Some(t)
	}

	fn refuse(&mut self, from: u64, why: &'static str) -> Outcome {
		if self.told.is_some_and(|(f, at)| f == from && at.elapsed() < TELL_EVERY) {
			return Outcome::Going;
		}
		self.told = Some((from, Instant::now()));
		Outcome::Refused(why)
	}
}

fn reason(e: &std::io::Error) -> &'static str {
	match e.kind() {
		ErrorKind::StorageFull | ErrorKind::QuotaExceeded => NO_SPACE,
		_ => FAILED,
	}
}

/// Only the file's own name, never a path from the other side.
fn file_name(name: &str) -> String {
	let mut out = String::new();
	for c in name.rsplit(['/', '\\']).next().unwrap_or("").chars().filter(|c| !c.is_control()) {
		if out.len() + c.len_utf8() > NAME_MAX {
			break;
		}
		out.push(c);
	}
	if out.is_empty() || out == "." || out == ".." {
		out = String::from("file");
	}
	out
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
	use super::Outcome::*;
	use super::*;

	fn rig(name: &str, free: fn(&Path) -> Option<u64>) -> (Incoming, PathBuf) {
		let dir = std::env::temp_dir().join(format!("pulsar-received-{name}-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		(Incoming { free, ..Incoming::default() }, dir)
	}

	fn files(dir: &Path) -> usize {
		std::fs::read_dir(dir.join("received")).map(|d| d.count()).unwrap_or(0)
	}

	fn ago(d: Duration) -> Instant {
		Instant::now().checked_sub(d).unwrap()
	}

	#[test]
	fn files_arrive_under_their_own_names() {
		let (mut r, dir) = rig("names", |_| Some(1000));
		for (id, want) in [(1, "a.txt"), (2, "1-a.txt"), (3, "2-a.txt")] {
			assert_eq!(r.begin(7, id, "../x/a.txt", 5, 3, &dir), Going);
			assert_eq!(r.chunk(7, id, 0, b"ab"), Going);
			assert_eq!(r.chunk(7, id, 1, b"cd"), Going);
			assert_eq!(r.chunk(7, id, 2, b"e"), Received(want.into()));
			assert_eq!(r.end(7, id), Going, "said once");
			assert_eq!(std::fs::read(dir.join("received").join(want)).unwrap(), b"abcde");
		}
		// The same transfer id of two senders is two files.
		r.begin(7, 3, "b", 1, 1, &dir);
		r.begin(8, 3, "c", 1, 1, &dir);
		assert_eq!((r.chunk(7, 3, 0, b"1"), r.chunk(8, 3, 0, b"2")), (Received("b".into()), Received("c".into())));
		// Empty files, as the apps announce them.
		for (id, chunks) in [(4, 0), (5, 1)] {
			assert_eq!(r.begin(7, id, "empty", 0, chunks, &dir), Going);
			assert!(matches!(r.end(7, id), Received(_)));
		}
		assert_eq!(files(&dir), 7);
		assert_eq!(file_name(&"\u{4e2d}".repeat(200)).len(), NAME_MAX);
		assert_eq!((file_name("a/.."), file_name("c:\\x\\y\n")), ("file".into(), "y".into()));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn pieces_find_their_place() {
		let (mut r, dir) = rig("order", |_| None);
		let data: Vec<u8> = (0..95).collect();
		let pieces: Vec<&[u8]> = data.chunks(10).collect();
		// Backwards, one twice, and the end before the last ones.
		r.begin(1, 1, "a", 95, 10, &dir);
		for i in (3..10).rev().chain([5]) {
			assert_eq!(r.chunk(1, 1, i, pieces[i as usize]), Going);
		}
		assert_eq!(r.end(1, 1), Going);
		assert!(r.waiting(1, 1));
		assert_eq!(r.overdue(1, 1), Going, "they may still come");
		assert_eq!((r.chunk(1, 1, 1, pieces[1]), r.chunk(1, 1, 0, pieces[0])), (Going, Going));
		assert_eq!(r.chunk(1, 1, 2, pieces[2]), Received("a".into()));
		assert_eq!(std::fs::read(dir.join("received/a")).unwrap(), data);

		// One is lost: not a received file.
		r.begin(1, 2, "b", 95, 10, &dir);
		for i in (0..10).filter(|i| *i != 4) {
			r.chunk(1, 2, i, pieces[i as usize]);
		}
		r.end(1, 2);
		r.open.get_mut(&(1, 2)).unwrap().at = ago(LATE);
		assert_eq!(r.all_overdue(), Some(LOST));
		assert_eq!((files(&dir), r.coming), (1, 0));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_file_never_outgrows_its_size() {
		let (mut r, dir) = rig("liar", |_| Some(1000));
		r.begin(1, 1, "a", 30, 3, &dir);
		assert_eq!(r.chunk(1, 1, 0, &[1; 10]), Going);
		for (index, len) in [(0, 10), (1, 50), (1, 9), (2, 11), (3, 10), (u32::MAX, 10), (1, 0)] {
			assert_eq!(r.chunk(1, 1, index, &vec![1; len]), Going);
		}
		assert_eq!(std::fs::metadata(dir.join("received/a")).unwrap().len(), 10);
		assert_eq!(r.open[&(1, 1)].written, 10);
		// A count that does not go with the size.
		r.begin(1, 2, "b", 30, u32::MAX, &dir);
		r.chunk(1, 2, 7, &[1; 10]);
		assert_eq!(std::fs::metadata(dir.join("received/b")).unwrap().len(), 0);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn only_what_does_not_fit_is_refused() {
		const TB: u64 = 1 << 40;
		let (mut r, dir) = rig("space", |_| Some(TB));
		assert_eq!(r.begin(1, 1, "game", TB - 10, 1 << 29, &dir), Going, "to the last byte");
		// What is still to come counts.
		assert_eq!(r.begin(1, 2, "b", 11, 1, &dir), Refused(NO_SPACE));
		assert_eq!(r.begin(1, 2, "b", 11, 1, &dir), Going, "told once");
		assert!(!r.open.contains_key(&(1, 2)));
		assert_eq!(r.begin(2, 1, "b", u64::MAX, 1, &dir), Refused(NO_SPACE));
		assert_eq!(r.begin(2, 2, "b", 10, 1, &dir), Going);
		// A silent transfer keeps its place, but not the room.
		r.open.get_mut(&(1, 1)).unwrap().at = ago(IDLE);
		assert_eq!(r.begin(3, 1, "c", 500, 1, &dir), Going);
		assert!(r.open.contains_key(&(1, 1)));
		let _ = std::fs::remove_dir_all(&dir);
		// Not measurable: taken.
		let (mut r, dir) = rig("blind", |_| None);
		assert_eq!(r.begin(1, 1, "a", u64::MAX, u32::MAX, &dir), Going);
		assert_eq!(r.begin(1, 2, "b", u64::MAX, u32::MAX, &dir), Going);
		r.forget(1);
		assert_eq!((files(&dir), r.coming), (0, 0));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_write_error_ends_a_transfer() {
		let (mut r, dir) = rig("error", |_| None);
		r.begin(1, 1, "a", 4, 2, &dir);
		// A file that cannot be written.
		let path = dir.join("received/a");
		r.open.get_mut(&(1, 1)).unwrap().file = Some(File::open(&path).unwrap());
		assert_eq!(r.chunk(1, 1, 0, b"ab"), Refused(FAILED));
		assert_eq!((files(&dir), r.coming, r.handles.len()), (0, 0, 0), "no part is left");
		assert_eq!(reason(&ErrorKind::StorageFull.into()), NO_SPACE);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_paused_transfer_goes_on() {
		let (mut r, dir) = rig("paused", |_| Some(1000));
		r.begin(1, 1, "a", 4, 2, &dir);
		r.chunk(1, 1, 0, b"ab");
		r.open.get_mut(&(1, 1)).unwrap().at = ago(Duration::from_secs(3600));
		r.begin(1, 2, "b", 1, 1, &dir);
		assert_eq!((r.all_overdue(), r.overdue(1, 1)), (None, Going));
		assert_eq!(r.chunk(1, 1, 1, b"cd"), Received("a".into()));
		assert_eq!(std::fs::read(dir.join("received/a")).unwrap(), b"abcd");
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// All at the same time, all with the same name; more than there are file handles.
	#[test]
	fn a_folder_of_thousands_of_files() {
		const N: u32 = 3000;
		let (mut r, dir) = rig("many", |_| Some(1 << 40));
		for id in 0..N {
			assert_eq!(r.begin(1, id, "data.bin", 8, 2, &dir), Going);
		}
		assert!(r.handles.len() <= HANDLES);
		assert_eq!(r.open.values().filter(|t| t.file.is_some()).count(), r.handles.len());
		let mut names = std::collections::HashSet::new();
		for index in 0..2 {
			for id in 0..N {
				if let Received(name) = r.chunk(1, id, index, &id.to_le_bytes()) {
					let want = [id.to_le_bytes(), id.to_le_bytes()].concat();
					assert_eq!(std::fs::read(dir.join("received").join(&name)).unwrap(), want);
					names.insert(name);
				}
			}
		}
		assert_eq!((names.len(), files(&dir)), (N as usize, N as usize));
		assert!(r.open.is_empty() && r.handles.is_empty() && r.coming == 0);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_sender_that_leaves_leaves_no_parts() {
		let (mut r, dir) = rig("left", |_| Some(1000));
		r.begin(1, 0, "whole", 2, 1, &dir);
		r.chunk(1, 0, 0, b"ab");
		r.begin(1, 1, "part", 2, 2, &dir);
		r.chunk(1, 1, 0, b"a");
		r.begin(1, 2, "nothing", 2, 1, &dir);
		r.begin(2, 2, "other", 2, 1, &dir);
		r.forget(1);
		assert_eq!(files(&dir), 2);
		assert_eq!(r.chunk(2, 2, 0, b"ab"), Received("other".into()));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn thousands_of_files_do_not_mean_thousands_of_notifications() {
		let mut n = Notices::default();
		assert_eq!(n.received("a").as_deref(), Some("Pulsar: received a"));
		assert!((0..5000).all(|_| n.received("b").is_none()));
		n.told = Some(ago(TELL_EVERY));
		assert_eq!(n.received("c").as_deref(), Some("Pulsar: received 5001 files, last c"));
	}

	/// How much time the bookkeeping takes: `cargo test --release -- --ignored --nocapture received_speed`.
	#[test]
	#[ignore = "a measurement"]
	fn received_speed() {
		let (mut r, dir) = rig("speed", |p| {
			let _ = std::fs::metadata(p);
			Some(1 << 40)
		});
		const N: u32 = 1 << 19;
		let piece = [7u8; 2048];
		r.begin(1, 1, "big", N as u64 * 2048, N, &dir);
		let t = Instant::now();
		for i in 0..N {
			r.chunk(1, 1, i, &piece);
		}
		let ours = t.elapsed();
		let mut f = File::create(dir.join("plain")).unwrap();
		let t = Instant::now();
		for _ in 0..N {
			f.write_all(&piece).unwrap();
		}
		println!("1 GiB in 2 KiB pieces: {ours:?}, plain writes {:?}", t.elapsed());
		let _ = std::fs::remove_dir_all(&dir);
	}
}
