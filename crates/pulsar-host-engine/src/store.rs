//! Writing the small settings files so that neither a crash nor a full disk costs what they hold.

use std::fs::File;
use std::io::Write;
use std::path::Path;

/// Written next to the file, flushed and renamed over it: a crash or a power loss leaves the old one or the new one.
pub(crate) fn write(path: &Path, text: &str) -> std::io::Result<()> {
	let tmp = path.with_extension("json.tmp");
	let done = File::create(&tmp).and_then(|mut f| {
		f.write_all(text.as_bytes())?;
		f.sync_all()
	});
	let done = done.and_then(|()| std::fs::rename(&tmp, path));
	if done.is_err() {
		let _ = std::fs::remove_file(&tmp);
	}
	done
}

/// [`write`], and when there is no room for a second file, over the old one in the room that has. For changes that
/// must last: received files may fill the disk, and a removed pairing or password must not come back with a restart.
pub(crate) fn write_in_place(path: &Path, text: &str) -> std::io::Result<()> {
	let Err(e) = write(path, text) else { return Ok(()) };
	tracing::warn!(error = %e, "no room for a new {}: written over the old one", path.display());
	// Not truncated first: another writer could take the room.
	let mut f = File::options().write(true).create(true).truncate(false).open(path)?;
	f.write_all(text.as_bytes())?;
	f.set_len(text.len() as u64)?;
	f.sync_all()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_change_lasts_without_room_for_a_second_file() {
		let dir = std::env::temp_dir().join(format!("pulsar-store-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("a.json");
		write(&path, "a long first text").unwrap();
		assert_eq!(std::fs::read_to_string(&path).unwrap(), "a long first text");
		assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing is left next to it");
		// No second file can be made.
		std::fs::create_dir(dir.join("a.json.tmp")).unwrap();
		assert!(write(&path, "short").is_err());
		assert_eq!(std::fs::read_to_string(&path).unwrap(), "a long first text");
		write_in_place(&path, "short").unwrap();
		assert_eq!(std::fs::read_to_string(&path).unwrap(), "short");
		let _ = std::fs::remove_dir_all(&dir);
	}
}
