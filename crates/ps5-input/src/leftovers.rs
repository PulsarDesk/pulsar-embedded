//! Devices a killed predecessor left behind (spec 3.5).
//!
//! A process that ends without deleting its devices (SIGKILL, a crash) leaves them on the console: measured for
//! keyboard and mouse on firmware 13.60, assumed for the pad. They keep their user's first slot, and a leftover pad
//! makes the console ask who uses the next one. A new process can delete them by handle.
//!
//! So the handles this process holds are kept in a small journal file. [`cleanup_leftovers`], called once at start
//! and before any device is opened, deletes what the last run still had listed and starts the journal for this run.
//!
//! Handles start over when the console restarts, and an old handle could then name a real controller. The journal
//! therefore carries the boot time (wall clock minus monotonic clock); a journal from another boot is thrown away
//! without deleting anything, as a restart removed those devices anyway.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::error::{Error, Result};
use crate::hid::{self, DeviceKind};
use crate::sys;

/// Where the journal lives unless the host chooses another place.
pub const DEFAULT_JOURNAL: &str = "/data/pulsar-ps5/input-devices";
/// Two boot times this close are the same boot. The wall clock can be corrected while the console runs; a restart
/// (minutes, with the exploit) moves the boot time by far more.
pub const BOOT_TOLERANCE_SECS: i64 = 30;

const MAGIC: &str = "pulsar-ps5-input 1";

/// The devices one run holds, and when the console was started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Journal {
	/// Seconds since the epoch at which the console booted, as the run that wrote the journal saw it.
	pub boot_epoch: i64,
	/// Kind and handle of every open device, in the order they were added.
	pub devices: Vec<(DeviceKind, u32)>,
}

impl Journal {
	/// Reads a journal's text. `None` when it is not one (another version, a damaged file): nothing in it is
	/// trusted then.
	pub fn parse(text: &str) -> Option<Self> {
		let mut lines = text.lines();
		let boot = lines
			.next()?
			.strip_prefix(MAGIC)?
			.trim()
			.strip_prefix("boot=")?;
		let mut journal = Self {
			boot_epoch: boot.parse().ok()?,
			devices: Vec::new(),
		};
		for line in lines.filter(|line| !line.trim().is_empty()) {
			let (kind, handle) = line.trim().split_once(' ')?;
			journal
				.devices
				.push((DeviceKind::from_name(kind)?, handle.parse().ok()?));
		}
		Some(journal)
	}

	pub fn render(&self) -> String {
		let mut text = format!("{MAGIC} boot={}\n", self.boot_epoch);
		for (kind, handle) in &self.devices {
			let _ = writeln!(text, "{} {handle}", kind.name());
		}
		text
	}

	fn add(&mut self, kind: DeviceKind, handle: u32) {
		self.remove(handle);
		self.devices.push((kind, handle));
	}

	fn remove(&mut self, handle: u32) {
		self.devices.retain(|&(_, h)| h != handle);
	}
}

/// Whether a journal written at `journal_boot` describes this boot.
pub fn same_boot(journal_boot: i64, boot_now: i64) -> bool {
	(journal_boot - boot_now).abs() <= BOOT_TOLERANCE_SECS
}

/// What [`cleanup_leftovers`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleanup {
	/// Leftovers the console removed.
	pub removed: Vec<(DeviceKind, u32)>,
	/// Leftovers it refused to remove (already gone, most likely), with the error.
	pub failed: Vec<(DeviceKind, u32, Error)>,
	/// Devices listed by a journal from before the console's last restart: not touched.
	pub stale: usize,
	/// Why this run's journal could not be written, if it could not. The leftovers above were still dealt with,
	/// but what this run opens will not be found by the next one.
	pub journal_error: Option<String>,
}

struct Active {
	path: PathBuf,
	journal: Journal,
}

/// This run's journal; `None` until [`cleanup_leftovers`] ran (devices are then not recorded).
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

fn store(path: &Path, journal: &Journal) -> std::io::Result<()> {
	if let Some(parent) = path.parent() {
		std::fs::create_dir_all(parent)?;
	}
	// Written whole and moved into place, so a kill in the middle leaves the old journal, not half of a new one.
	let scratch = path.with_extension("new");
	std::fs::write(&scratch, journal.render())?;
	std::fs::rename(&scratch, path)
}

/// The devices to delete given the journal found on disk and this boot's time, and how many entries are stale.
fn leftovers_of(found: Option<Journal>, boot_now: i64) -> (Vec<(DeviceKind, u32)>, usize) {
	match found {
		Some(journal) if same_boot(journal.boot_epoch, boot_now) => (journal.devices, 0),
		Some(journal) => (Vec::new(), journal.devices.len()),
		None => (Vec::new(), 0),
	}
}

/// [`cleanup_leftovers_at`] with [`DEFAULT_JOURNAL`].
pub fn cleanup_leftovers() -> Result<Cleanup> {
	cleanup_leftovers_at(Path::new(DEFAULT_JOURNAL))
}

/// Deletes the devices the previous run left listed in the journal at `path`, then starts this run's journal
/// there: every device opened afterwards is recorded until it is removed.
///
/// Call it once, at start, **before opening any device** (one opened earlier is not recorded) and only when no
/// other instance of the host is alive: its devices would be deleted under it. A second call in the same process
/// does nothing, as the journal then lists this process's own devices.
pub fn cleanup_leftovers_at(path: &Path) -> Result<Cleanup> {
	let boot_now = sys::boot_epoch_secs()?;
	let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
	if active.is_some() {
		return Ok(Cleanup::default());
	}
	let found = std::fs::read_to_string(path)
		.ok()
		.and_then(|text| Journal::parse(&text));
	let (leftovers, stale) = leftovers_of(found, boot_now);
	let mut cleanup = Cleanup {
		stale,
		..Cleanup::default()
	};
	for (kind, handle) in leftovers {
		match hid::delete_foreign(handle) {
			Ok(()) => cleanup.removed.push((kind, handle)),
			Err(e) => cleanup.failed.push((kind, handle, e)),
		}
	}
	let journal = Journal {
		boot_epoch: boot_now,
		devices: Vec::new(),
	};
	cleanup.journal_error = store(path, &journal).err().map(|e| e.to_string());
	*active = Some(Active {
		path: path.to_path_buf(),
		journal,
	});
	Ok(cleanup)
}

/// A device was added. Best effort: input must not stop because a file could not be written.
pub(crate) fn record(kind: DeviceKind, handle: u32) {
	let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
	if let Some(active) = active.as_mut() {
		active.journal.add(kind, handle);
		let _ = store(&active.path, &active.journal);
	}
}

/// A device was removed.
pub(crate) fn forget(handle: u32) {
	let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
	if let Some(active) = active.as_mut() {
		active.journal.remove(handle);
		let _ = store(&active.path, &active.journal);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sample() -> Journal {
		Journal {
			boot_epoch: 1_795_000_000,
			devices: vec![
				(DeviceKind::Pad, 1_770_253),
				(DeviceKind::Keyboard, 0x66_0100),
				(DeviceKind::Mouse, 0x67_0000),
			],
		}
	}

	#[test]
	fn journal_round_trip() {
		let journal = sample();
		let text = journal.render();
		assert_eq!(
			text,
			"pulsar-ps5-input 1 boot=1795000000\npad 1770253\nkeyboard 6684928\nmouse 6750208\n"
		);
		assert_eq!(Journal::parse(&text), Some(journal));
		assert_eq!(
			Journal::parse("pulsar-ps5-input 1 boot=5\n"),
			Some(Journal {
				boot_epoch: 5,
				devices: vec![]
			})
		);
		assert_eq!(
			Journal::parse("pulsar-ps5-input 1 boot=-3\r\npad 7\r\n\r\n")
				.unwrap()
				.devices,
			[(DeviceKind::Pad, 7)]
		);
	}

	#[test]
	fn a_damaged_journal_is_not_trusted() {
		for text in [
			"",
			"pad 1\n",
			"pulsar-ps5-input 2 boot=5\npad 1\n",
			"pulsar-ps5-input 1 boot=soon\n",
			"pulsar-ps5-input 1 boot=5\nwheel 1\n",
			"pulsar-ps5-input 1 boot=5\npad -1\n",
			"pulsar-ps5-input 1 boot=5\npad\n",
			"pulsar-ps5-input 1 boot=5\npad 12 extra\n",
		] {
			assert_eq!(Journal::parse(text), None, "{text:?}");
		}
	}

	#[test]
	fn adding_and_removing() {
		let mut journal = Journal::default();
		journal.add(DeviceKind::Pad, 10);
		journal.add(DeviceKind::Mouse, 11);
		journal.add(DeviceKind::Keyboard, 10); // the console reused a handle: the old entry goes
		assert_eq!(
			journal.devices,
			[(DeviceKind::Mouse, 11), (DeviceKind::Keyboard, 10)]
		);
		journal.remove(11);
		journal.remove(99);
		assert_eq!(journal.devices, [(DeviceKind::Keyboard, 10)]);
	}

	#[test]
	fn only_this_boots_devices_are_deleted() {
		let journal = sample();
		let boot = journal.boot_epoch;
		assert_eq!(
			leftovers_of(Some(journal.clone()), boot),
			(journal.devices.clone(), 0)
		);
		// The wall clock was corrected a little while the console ran.
		assert_eq!(leftovers_of(Some(journal.clone()), boot + 30).0.len(), 3);
		assert_eq!(leftovers_of(Some(journal.clone()), boot - 30).0.len(), 3);
		// The console was restarted: old handles may name real controllers now.
		assert_eq!(leftovers_of(Some(journal.clone()), boot + 31), (vec![], 3));
		assert_eq!(leftovers_of(Some(journal), boot + 86_400), (vec![], 3));
		assert_eq!(leftovers_of(None, boot), (vec![], 0));
	}

	#[test]
	fn the_journal_file_is_replaced_whole() {
		let dir = std::env::temp_dir().join(format!("ps5-input-journal-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		let path = dir.join("deep").join("input-devices");
		let mut journal = sample();
		store(&path, &journal).unwrap();
		assert_eq!(
			Journal::parse(&std::fs::read_to_string(&path).unwrap()),
			Some(journal.clone())
		);
		journal.remove(1_770_253);
		store(&path, &journal).unwrap();
		assert_eq!(
			Journal::parse(&std::fs::read_to_string(&path).unwrap())
				.unwrap()
				.devices
				.len(),
			2
		);
		assert!(!path.with_extension("new").exists());
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn no_console_here() {
		if cfg!(not(target_os = "freebsd")) {
			let path = std::env::temp_dir().join("ps5-input-journal-never-written");
			assert_eq!(cleanup_leftovers_at(&path).unwrap_err(), Error::NotPs5);
			assert!(!path.exists());
			// Without a journal nothing is recorded, and nothing fails.
			record(DeviceKind::Pad, 1);
			forget(1);
		}
	}
}
