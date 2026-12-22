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

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use pulsar_client_engine::pulsar_core::service::DataMsg;

/// Files held open at the same time. More transfers than that take turns: a file is opened again for its next piece.
const HANDLES: usize = 32;
/// The room a transfer still needs is not kept for it once it is silent this long (the transfer itself stays).
const IDLE: Duration = Duration::from_secs(60);
/// How long pieces may still come in after the end was announced.
const LATE: Duration = Duration::from_secs(3);
/// Pieces kept that overtook the start of their file. (One is at most a datagram.)
const EARLY: usize = 256;
/// Refused files remembered, so that the rest of their pieces is not taken for early ones.
const REFUSED: usize = 4096;
/// Bytes waiting for the storage. More are dropped, which costs their files: the host must not run out of memory.
const QUEUE: usize = 64 << 20;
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
	handles: VecDeque<(u64, u32)>,
	/// Pieces of files that did not start yet, oldest first: their transfer, index, bytes and when they came.
	early: VecDeque<((u64, u32), u32, Vec<u8>, Instant)>,
	/// Files that were refused while their pieces may still come.
	refused: HashSet<(u64, u32)>,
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
			handles: VecDeque::new(),
			early: VecDeque::new(),
			refused: HashSet::new(),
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
		self.refused.remove(&(from, id));
		let name = file_name(name);
		let folder = dir.join("received");
		let _ = std::fs::create_dir_all(&folder);
		if !self.fits(&folder, size) {
			log!("files: {name} ({size} bytes) refused: it does not fit");
			return self.refuse_rest((from, id), NO_SPACE);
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
				if size == 0 {
					return self.done((from, id));
				}
				self.catch_up((from, id))
			}
			Err(e) => {
				log!("files: cannot save {name}: {e}");
				self.refuse_rest((from, id), reason(&e))
			}
		}
	}

	/// The pieces that came before the start of their file.
	fn catch_up(&mut self, key: (u64, u32)) -> Outcome {
		if self.early.is_empty() {
			return Outcome::Going;
		}
		type Early = VecDeque<((u64, u32), u32, Vec<u8>, Instant)>;
		let fresh = std::mem::take(&mut self.early).into_iter().filter(|p| p.3.elapsed() < LATE);
		let (mine, rest): (Early, Early) = fresh.partition(|p| p.0 == key);
		self.early = rest;
		for (_, index, data, _) in mine {
			match self.chunk(key.0, key.1, index, &data) {
				Outcome::Going => {}
				over => return over,
			}
		}
		Outcome::Going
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
		let Some(t) = self.open.get_mut(&key) else {
			if !self.refused.contains(&key) {
				if self.early.len() >= EARLY {
					self.early.pop_front();
				}
				self.early.push_back((key, index, data.to_vec(), Instant::now()));
			}
			return Outcome::Going;
		};
		let len = data.len() as u64;
		let Some(at) = t.place(index, len) else { return Outcome::Going };
		t.at = Instant::now();
		if t.file.is_none() {
			self.free_handle();
			self.handles.push_back(key);
		}
		let Some(t) = self.open.get_mut(&key) else { return Outcome::Going };
		if let Err(e) = t.write(at, data) {
			log!("files: cannot write {}: {e}; given up after {} of {} bytes", t.name, t.written, t.size);
			self.give_up(key);
			return self.refuse_rest(key, reason(&e));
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

	/// The sender is through with the file, which still lacks pieces. They may have been overtaken: see
	/// [`Incoming::overdue`].
	pub fn end(&mut self, from: u64, id: u32) {
		self.refused.remove(&(from, id));
		if let Some(t) = self.open.get_mut(&(from, id)) {
			t.ended.get_or_insert_with(Instant::now);
		}
	}

	/// Gives up the files whose missing pieces did not come within [`LATE`] of their end: they are lost. Returns the
	/// senders to tell. For a caller that comes by about once a second.
	pub fn overdue(&mut self) -> Vec<(u64, &'static str)> {
		// Pieces still arriving: not over.
		let over = |t: &Transfer| t.ended.is_some_and(|e| e.elapsed() >= LATE) && t.at.elapsed() >= LATE;
		let late: Vec<_> = self.open.iter().filter(|(_, t)| over(t)).map(|(k, _)| *k).collect();
		let mut tell = Vec::new();
		for key in late {
			if let Some(t) = self.open.get(&key) {
				log!("files: {} lacks {} of {} bytes: lost on the way", t.name, t.left(), t.size);
			}
			self.give_up(key);
			if let Outcome::Refused(why) = self.refuse(key.0, LOST) {
				tell.push((key.0, why));
			}
		}
		tell
	}

	fn take(&mut self, from: u64, msg: DataMsg, dir: &Path, queued: &AtomicUsize) -> Outcome {
		let cost = cost(&msg);
		let outcome = match msg {
			DataMsg::FileBegin { id, name, size, chunks } => self.begin(from, id, &name, size, chunks, dir),
			DataMsg::FileChunk { id, index, data } => self.chunk(from, id, index, &data),
			DataMsg::FileEnd { id } => {
				self.end(from, id);
				Outcome::Going
			}
			_ => Outcome::Going,
		};
		queued.fetch_sub(cost, Ordering::Relaxed);
		outcome
	}

	/// The sender left: what it did not finish goes.
	pub fn forget(&mut self, from: u64) {
		let gone: Vec<_> = self.open.keys().filter(|k| k.0 == from).copied().collect();
		for k in gone {
			self.give_up(k);
		}
		self.early.retain(|p| p.0 .0 != from);
		self.refused.retain(|k| k.0 != from);
		if self.open.is_empty() {
			self.numbers.clear();
		}
	}

	fn done(&mut self, key: (u64, u32)) -> Outcome {
		self.close(key).map_or(Outcome::Going, |t| Outcome::Received(t.name))
	}

	/// The transfer ends without the whole file: the part goes.
	fn give_up(&mut self, key: (u64, u32)) {
		if let Some(t) = self.close(key) {
			drop(t.file);
			let _ = std::fs::remove_file(&t.path);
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

	/// This file is not taken, though its sender goes on.
	fn refuse_rest(&mut self, key: (u64, u32), why: &'static str) -> Outcome {
		if self.refused.len() >= REFUSED {
			self.refused.clear();
		}
		self.refused.insert(key);
		self.early.retain(|p| p.0 != key);
		self.refuse(key.0, why)
	}

	fn refuse(&mut self, from: u64, why: &'static str) -> Outcome {
		if self.told.is_some_and(|(f, at)| f == from && at.elapsed() < TELL_EVERY) {
			return Outcome::Going;
		}
		self.told = Some((from, Instant::now()));
		Outcome::Refused(why)
	}
}

/// What a waiting message takes of [`QUEUE`], roughly.
fn cost(msg: &DataMsg) -> usize {
	64 + match msg {
		DataMsg::FileBegin { name, .. } => name.len(),
		DataMsg::FileChunk { data, .. } => data.len(),
		_ => 0,
	}
}

enum Job {
	File(u64, DataMsg),
	Left(u64),
	Finish(mpsc::Sender<()>),
}

/// Writes the files clients send, on a thread of its own: neither a session's input nor the screens wait for the
/// storage.
pub struct Writer {
	jobs: mpsc::Sender<Job>,
	/// Bytes the thread has not written yet.
	queued: Arc<AtomicUsize>,
}

impl Writer {
	/// `tell` gets what became of a file ([`Outcome::Received`] or [`Outcome::Refused`]) and its sender.
	pub fn start(dir: PathBuf, tell: impl Fn(u64, Outcome) + Send + 'static) -> Self {
		Self::with(Incoming::default(), dir, tell)
	}

	fn with(mut files: Incoming, dir: PathBuf, tell: impl Fn(u64, Outcome) + Send + 'static) -> Self {
		let (jobs, rx) = mpsc::channel();
		let queued = Arc::new(AtomicUsize::new(0));
		let left = queued.clone();
		std::thread::spawn(move || {
			let mut looked = Instant::now();
			loop {
				// Nothing under way: nothing can get overdue.
				let job = if files.open.is_empty() {
					rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
				} else {
					rx.recv_timeout(Duration::from_secs(1))
				};
				let (from, outcome) = match job {
					Ok(Job::File(from, msg)) => (from, files.take(from, msg, &dir, &left)),
					Ok(Job::Left(from)) => {
						files.forget(from);
						(from, Outcome::Going)
					}
					Ok(Job::Finish(done)) => {
						let senders: HashSet<u64> = files.open.keys().map(|k| k.0).collect();
						senders.into_iter().for_each(|from| files.forget(from));
						let _ = done.send(());
						continue;
					}
					Err(mpsc::RecvTimeoutError::Timeout) => (0, Outcome::Going),
					Err(mpsc::RecvTimeoutError::Disconnected) => return,
				};
				if outcome != Outcome::Going {
					tell(from, outcome);
				}
				if looked.elapsed() >= Duration::from_secs(1) {
					looked = Instant::now();
					for (from, why) in files.overdue() {
						tell(from, Outcome::Refused(why));
					}
				}
			}
		});
		Writer { jobs, queued }
	}

	/// A `FileBegin` / `FileChunk` / `FileEnd` of the session `from`.
	pub fn file(&self, from: u64, msg: DataMsg) {
		// An end has room of its own: it is what tells that pieces are missing.
		let room = if matches!(msg, DataMsg::FileEnd { .. }) { QUEUE * 2 } else { QUEUE };
		let cost = cost(&msg);
		if self.queued.load(Ordering::Relaxed) + cost > room {
			return;
		}
		self.queued.fetch_add(cost, Ordering::Relaxed);
		let _ = self.jobs.send(Job::File(from, msg));
	}

	/// The session `from` ended.
	pub fn left(&self, from: u64) {
		let _ = self.jobs.send(Job::Left(from));
	}

	/// The host is about to go: no unfinished file is left behind. Waits at most `limit`.
	pub fn finish(&self, limit: Duration) {
		let (tx, rx) = mpsc::channel();
		let _ = self.jobs.send(Job::Finish(tx));
		let _ = rx.recv_timeout(limit);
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
			r.end(7, id);
			assert_eq!(std::fs::read(dir.join("received").join(want)).unwrap(), b"abcde");
		}
		// The same transfer id of two senders is two files.
		r.begin(7, 3, "b", 1, 1, &dir);
		r.begin(8, 3, "c", 1, 1, &dir);
		assert_eq!((r.chunk(7, 3, 0, b"1"), r.chunk(8, 3, 0, b"2")), (Received("b".into()), Received("c".into())));
		// Empty files, as the apps announce them.
		for (id, chunks) in [(4, 0), (5, 1)] {
			assert!(matches!(r.begin(7, id, "empty", 0, chunks, &dir), Received(_)), "even if its end gets lost");
			r.end(7, id);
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
		r.end(1, 1);
		assert_eq!(r.overdue(), [], "they may still come");
		assert_eq!((r.chunk(1, 1, 1, pieces[1]), r.chunk(1, 1, 0, pieces[0])), (Going, Going));
		assert_eq!(r.chunk(1, 1, 2, pieces[2]), Received("a".into()));
		assert_eq!(std::fs::read(dir.join("received/a")).unwrap(), data);

		// One is lost: not a received file.
		r.begin(1, 2, "b", 95, 10, &dir);
		for i in (0..10).filter(|i| *i != 4) {
			r.chunk(1, 2, i, pieces[i as usize]);
		}
		r.end(1, 2);
		let t = r.open.get_mut(&(1, 2)).unwrap();
		(t.at, t.ended) = (ago(LATE), Some(ago(LATE)));
		// Neither what is there already nor another end puts it off.
		r.chunk(1, 2, 3, pieces[3]);
		r.end(1, 2);
		assert_eq!(r.overdue(), [(1, LOST)]);
		assert_eq!((files(&dir), r.coming), (1, 0));
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// Datagrams change places: the first pieces, or all of them and the end, may come before the start.
	#[test]
	fn pieces_that_overtake_the_start_are_kept() {
		let (mut r, dir) = rig("early", |_| Some(1000));
		assert_eq!((r.chunk(1, 1, 1, b"cd"), r.chunk(2, 1, 0, b"xx"), r.chunk(1, 1, 0, b"ab")), (Going, Going, Going));
		assert_eq!(r.begin(1, 1, "a", 5, 3, &dir), Going);
		assert_eq!(r.early.len(), 1, "the other sender's");
		assert_eq!(r.chunk(1, 1, 2, b"e"), Received("a".into()));
		assert_eq!(std::fs::read(dir.join("received/a")).unwrap(), b"abcde");
		r.chunk(1, 2, 0, b"x");
		r.end(1, 2);
		assert_eq!(r.begin(1, 2, "b", 1, 1, &dir), Received("b".into()));
		// Too old: of another time.
		r.chunk(1, 3, 0, b"x");
		r.early.back_mut().unwrap().3 = ago(LATE);
		assert_eq!(r.begin(1, 3, "c", 1, 1, &dir), Going);
		// Pieces without a file do not pile up, and those of a refused one are not kept at all.
		for i in 0..EARLY as u32 * 4 {
			r.chunk(1, 9, i, b"x");
		}
		assert_eq!(r.early.len(), EARLY);
		r.forget(1);
		assert_eq!(r.begin(1, 4, "d", 5000, 3, &dir), Refused(NO_SPACE));
		r.chunk(1, 4, 0, b"x");
		assert!(r.early.is_empty() && r.refused.len() == 1);
		r.end(1, 4);
		assert!(r.refused.is_empty());
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn the_writer_saves_tells_and_cleans_up() {
		let (r, dir) = rig("writer", |_| Some(1 << 30));
		let (tx, told) = mpsc::channel();
		let w = Writer::with(r, dir.clone(), move |from, outcome| tx.send((from, outcome)).unwrap());
		let begin = |id, name: &str, size, chunks| w.file(5, DataMsg::FileBegin { id, name: name.into(), size, chunks });
		let piece = |id, index, len| w.file(5, DataMsg::FileChunk { id, index, data: vec![index as u8; len] });
		let next = || told.recv_timeout(Duration::from_secs(20)).unwrap();
		begin(1, "a", 3000, 3);
		(0..3).for_each(|i| piece(1, i, 1000));
		assert_eq!(next(), (5, Received("a".into())));
		// One piece is lost: told without anybody asking, once.
		begin(2, "b", 3000, 3);
		piece(2, 0, 1000);
		(0..50).for_each(|_| w.file(5, DataMsg::FileEnd { id: 2 }));
		assert_eq!(next(), (5, Refused(LOST)));
		assert_eq!(files(&dir), 1);
		// The sender leaves, and the host stops: no part stays.
		begin(3, "c", 3000, 3);
		w.left(5);
		begin(4, "d", 3000, 3);
		w.finish(Duration::from_secs(20));
		assert_eq!((files(&dir), w.queued.load(Ordering::Relaxed)), (1, 0));
		// The storage does not keep up: what is too much is dropped, not kept in memory.
		begin(5, "e", 3000, 3);
		w.finish(Duration::from_secs(20));
		w.queued.store(QUEUE, Ordering::Relaxed);
		piece(5, 0, 1000);
		assert_eq!(w.queued.load(Ordering::Relaxed), QUEUE);
		w.finish(Duration::from_secs(20));
		assert!(told.try_recv().is_err());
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

	/// On a really full disk: `TMPDIR` on a file system of 2 MB, `cargo test -- --ignored storage_runs_out`.
	#[test]
	#[ignore = "needs a small file system"]
	fn storage_runs_out() {
		let (mut r, dir) = rig("full", |_| None);
		r.begin(1, 1, "small", 1000, 1, &dir);
		r.chunk(1, 1, 0, &[1; 1000]);
		r.begin(1, 2, "big", 100 << 20, 51200, &dir);
		let end = (0..51200).find_map(|i| Some(r.chunk(1, 2, i, &[2; 2048])).filter(|o| *o != Going));
		assert_eq!(end, Some(Refused(NO_SPACE)));
		assert_eq!((files(&dir), r.coming, r.early.len()), (1, 0, 0), "the part is gone, the whole file stays");
		// There is room again.
		r.begin(1, 3, "next", 4096, 2, &dir);
		r.chunk(1, 3, 0, &[3; 2048]);
		assert_eq!(r.chunk(1, 3, 1, &[3; 2048]), Received("next".into()));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_paused_transfer_goes_on() {
		let (mut r, dir) = rig("paused", |_| Some(1000));
		r.begin(1, 1, "a", 4, 2, &dir);
		r.chunk(1, 1, 0, b"ab");
		r.open.get_mut(&(1, 1)).unwrap().at = ago(Duration::from_secs(3600));
		r.begin(1, 2, "b", 1, 1, &dir);
		assert_eq!(r.overdue(), []);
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
		// Through the thread, as fast as it takes them.
		let (tx, told) = mpsc::channel();
		let w = Writer::with(r, dir.clone(), move |_, outcome| tx.send(outcome).unwrap());
		w.file(1, DataMsg::FileBegin { id: 2, name: "threaded".into(), size: N as u64 * 2048, chunks: N });
		let t = Instant::now();
		for index in 0..N {
			while w.queued.load(Ordering::Relaxed) > QUEUE / 2 {
				std::thread::yield_now();
			}
			w.file(1, DataMsg::FileChunk { id: 2, index, data: piece.to_vec() });
		}
		assert_eq!(told.recv().unwrap(), Received("threaded".into()));
		println!("through the writer: {:?}", t.elapsed());
		let _ = std::fs::remove_dir_all(&dir);
	}
}
