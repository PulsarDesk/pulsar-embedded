//! The payload's log file: one line per event, stamped with seconds since start.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::Mutex;
use std::time::Instant;

struct Log {
	file: Option<File>,
	path: String,
	started: Instant,
	written: u64,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);

/// Keeps the file from growing without bound on a console that streams for days.
const MAX_BYTES: u64 = 1 << 20;

/// Opens (appends to) the log at `path`, keeping the previous run as `<path>.1` when it is large.
pub fn start(path: &str) {
	if std::fs::metadata(path).map(|m| m.len() > MAX_BYTES / 2).unwrap_or(false) {
		let _ = std::fs::rename(path, format!("{path}.1"));
	}
	let file = OpenOptions::new().create(true).append(true).open(path).ok();
	*LOG.lock().unwrap() = Some(Log { file, path: path.to_string(), started: Instant::now(), written: 0 });
}

pub fn line(text: &str) {
	let mut guard = LOG.lock().unwrap();
	let Some(log) = guard.as_mut() else { return };
	if log.written > MAX_BYTES {
		let _ = std::fs::rename(&log.path, format!("{}.1", log.path));
		log.file = OpenOptions::new().create(true).append(true).open(&log.path).ok();
		log.written = 0;
	}
	if let Some(f) = log.file.as_mut() {
		let s = format!("[{:10.3}] {text}\n", log.started.elapsed().as_secs_f64());
		if f.write_all(s.as_bytes()).is_ok() {
			log.written += s.len() as u64;
		}
	}
}
