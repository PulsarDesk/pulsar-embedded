//! What pulsar-core's journal of an incoming transfer says (`transfer/store.rs`), for two things its interface does not
//! have yet: every item at the top of a transfer ([`Status::saved_as`] names the first only), and that the last blocks
//! are to be read back before going on. Reads and appends lines; the tests fail when the format changes.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use pulsar_core::transfer::Status;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn path(state_dir: &Path, peer: &str, id: &str) -> PathBuf {
	let sum = Sha256::digest(format!("{peer}/{id}"));
	let key: String = sum[..12].iter().map(|b| format!("{b:02x}")).collect();
	state_dir.join(format!("in-{key}.log"))
}

/// Is this incoming transfer still kept?
pub fn kept(state_dir: &Path, peer: &str, id: &str) -> bool {
	path(state_dir, peer, id).exists()
}

/// Its journal goes, whatever is in it.
pub fn remove(state_dir: &Path, peer: &str, id: &str) {
	let _ = std::fs::remove_file(path(state_dir, peer, id));
}

/// The half files it has in its target folder: of a large file, and of a small one.
pub fn half_files(folder: &Path, peer: &str, id: &str) -> [PathBuf; 2] {
	let log = path(folder, peer, id);
	let key = log.file_stem().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("in-")).unwrap_or_default();
	["part", "tmp"].map(|end| folder.join(format!(".pulsar-{key}.{end}")))
}

/// The hash the journal has instead of a file's path.
fn hash(name: &str) -> u64 {
	let mut h = Sha256::new();
	h.update((name.len() as u64).to_be_bytes());
	h.update(name);
	u64::from_be_bytes(h.finalize()[..8].try_into().expect("32 bytes"))
}

/// Everything the incoming transfer `s` saved right in its target folder, under the names it has there.
pub fn top_items(state_dir: &Path, s: &Status) -> Vec<PathBuf> {
	let mut out: HashSet<PathBuf> = s.saved_as.iter().cloned().collect();
	let text = std::fs::read(path(state_dir, &s.peer, &s.id)).unwrap_or_default();
	let (mut root, mut dirs) = (None, HashMap::new());
	// Files: all of them by the hash of the path they were sent with, and the names of those that got another one.
	let (mut files, mut renamed) = (HashSet::new(), HashMap::new());
	for line in text.split(|b| *b == b'\n') {
		let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
		let pair = |v: &Value| Some((v.get(0)?.clone(), v.get(1)?.as_str()?.to_string()));
		if let Some(r) = v.pointer("/head/root").and_then(Value::as_str) {
			root = Some(PathBuf::from(r));
		} else if let Some((sent, here)) = v.get("d").and_then(pair) {
			if !here.contains('/') {
				dirs.insert(sent.to_string(), here);
			}
		} else if let Some((of, here)) = v.get("n").and_then(pair) {
			renamed.extend(of.as_u64().map(|of| (of, here)));
		} else if let Some(of) = v.pointer("/f/0").and_then(Value::as_u64) {
			files.insert(of);
		}
	}
	let Some(root) = root else { return out.into_iter().collect() };
	out.extend(dirs.into_values().map(|d| root.join(d)));
	// A renamed file's own name belongs to what was there before.
	files.retain(|of| !renamed.contains_key(of));
	out.extend(renamed.into_values().filter(|here| !here.contains('/')).map(|here| root.join(here)));
	let there = std::fs::read_dir(&root).into_iter().flatten().flatten();
	out.extend(there.filter(|e| e.file_name().to_str().is_some_and(|n| files.contains(&hash(n)))).map(|e| e.path()));
	out.into_iter().collect()
}

/// Going on with this transfer reads the last blocks back first and sends the last small files again, as after a restart
/// of the app: the journal then looks like one of another run.
pub fn distrust(state_dir: &Path, peer: &str, id: &str) {
	let file = std::fs::File::options().append(true).open(path(state_dir, peer, id));
	// (Not there: given up, or never begun.) The empty lines: the core reads the last 16 bytes as text and takes a
	// transfer for a broken one when they start inside a letter, as after a folder with a name that is not ASCII.
	let _ = file.and_then(|mut f| f.write_all(b"\n\n\n\n\n\n{\"run\":0}\n"));
}
