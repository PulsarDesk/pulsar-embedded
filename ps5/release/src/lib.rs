//! Releases of `PulsarDesk/pulsar-embedded`: finding the latest, checking it and installing the app from it. Used
//! by the host payload (the app's in-app updates) and by the app installers (`ps5/installer`: a first install from one payload).
//!
//! A release carries `update.json` (version, notes, the app archive and every file in it with its size and
//! SHA-256), `update.json.sig` (its minisign signature, as the Tauri signer writes it: base64 of the signature
//! file) and the archive `pulsar-ps5-v<version>.zip` (the app folder under `PPSA78572/`). Nothing is installed
//! unless the manifest's signature verifies against the key built in here and every byte matches the manifest:
//! the payload runs with the console's full rights, so an unsigned or altered file never reaches the app folder.
//!
//! Everything here blocks (HTTPS through rustls with bundled root certificates): call it from a thread of its own.
//! Without the `net` feature only [`install_archive`] is left: the offline installer carries the archive itself.

use std::io::Read;
use std::path::{Path, PathBuf};

#[cfg(feature = "net")]
use std::sync::atomic::{AtomicBool, Ordering};

/// Where the releases are.
pub const REPO: &str = "PulsarDesk/pulsar-embedded";
/// The release signing key (minisign public key, base64 of its text file as the Tauri signer prints it).
pub const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDgxMjk3RkVEMkMzRTY4ODUKUldTRmFENHM3WDhwZ2JQMDR6bTB5U0Y1RWlxTnBvMzRES0VTODBScmZXWVhCbFhYV2lpZVpsS3oK";
/// The app folder the archive's `PPSA78572/` goes into.
pub const APP_DIR: &str = "/data/homebrew/PPSA78572";
const ARCHIVE_PREFIX: &str = "PPSA78572/";
#[cfg(feature = "net")]
const AGENT: &str = concat!("pulsar-embedded/", env!("CARGO_PKG_VERSION"));
/// The largest manifest, signature and archive taken (a bigger answer is not ours).
#[cfg(feature = "net")]
const MANIFEST_MAX: u64 = 1 << 20;
#[cfg(feature = "net")]
const ARCHIVE_MAX: u64 = 256 << 20;

/// This payload's version: the release's (set by CI at build time), else the crate's.
pub fn current_version() -> &'static str {
	option_env!("PULSAR_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileEntry {
	pub install: String,
	pub size: u64,
	pub sha256: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
	pub version: String,
	pub notes: Vec<String>,
	pub archive_name: String,
	pub archive_size: u64,
	pub archive_sha256: String,
	pub files: Vec<FileEntry>,
}

/// A release found newer than this one, with where its archive is.
#[cfg(feature = "net")]
#[derive(Clone, Debug)]
pub struct Release {
	pub manifest: Manifest,
	pub archive_url: String,
}

/// The manifest's fields; `None` when something is missing or a path could leave the app folder.
pub fn parse_manifest(text: &str) -> Option<Manifest> {
	let v: serde_json::Value = serde_json::from_str(text).ok()?;
	let archive = v.get("archive")?;
	let files = v
		.get("files")?
		.as_array()?
		.iter()
		.map(|f| {
			let install = f.get("install")?.as_str()?.to_string();
			if !safe_relative(&install) {
				return None;
			}
			Some(FileEntry { install, size: f.get("size")?.as_u64()?, sha256: f.get("sha256")?.as_str()?.to_ascii_lowercase() })
		})
		.collect::<Option<Vec<_>>>()?;
	if files.is_empty() {
		return None;
	}
	Some(Manifest {
		version: v.get("version")?.as_str()?.trim_start_matches('v').to_string(),
		notes: note_lines(v.get("notes").and_then(|n| n.as_str()).unwrap_or("")),
		archive_name: archive.get("name")?.as_str()?.to_string(),
		archive_size: archive.get("size")?.as_u64()?,
		archive_sha256: archive.get("sha256")?.as_str()?.to_ascii_lowercase(),
		files,
	})
}

/// A path inside the app folder: relative, no `..`, no backslashes or drive letters.
fn safe_relative(p: &str) -> bool {
	!p.is_empty()
		&& !p.starts_with('/')
		&& !p.contains('\\')
		&& !p.contains(':')
		&& p.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// The release notes' bullet points, without markdown (links, bold), at most five.
fn note_lines(notes: &str) -> Vec<String> {
	notes
		.lines()
		.filter_map(|l| l.trim().strip_prefix("* ").or_else(|| l.trim().strip_prefix("- ")))
		.map(|l| {
			// "**scope:** text ([abc1234](url))" -> "text"
			let mut t = l.to_string();
			if let Some(i) = t.find(" ([") {
				t.truncate(i);
			}
			if let Some(rest) = t.strip_prefix("**").and_then(|r| r.split_once(":** ")) {
				t = rest.1.to_string();
			}
			t.replace("**", "").trim().to_string()
		})
		.filter(|l| !l.is_empty())
		.take(5)
		.collect()
}

/// `a` is a newer version than `b` (major.minor.patch, a pre-release below its release).
pub fn newer(a: &str, b: &str) -> bool {
	fn key(v: &str) -> (u64, u64, u64, bool, String) {
		let v = v.trim().trim_start_matches('v');
		let (core, pre) = v.split_once('-').map_or((v, None), |(c, p)| (c, Some(p)));
		let mut n = core.split('.').map(|x| x.parse::<u64>().unwrap_or(0));
		(n.next().unwrap_or(0), n.next().unwrap_or(0), n.next().unwrap_or(0), pre.is_none(), pre.unwrap_or("").to_string())
	}
	key(a) > key(b)
}

/// Verifies a minisign signature (`sig_b64`: base64 of the signature file, as the Tauri signer writes it) of
/// `data` against `pubkey_b64` (base64 of the public key file). Both the signature and the global signature over
/// the trusted comment must hold; the key ids must match.
pub fn verify(pubkey_b64: &str, data: &[u8], sig_b64: &str) -> Result<(), String> {
	use base64::Engine as _;
	use ed25519_dalek::{Signature, Verifier, VerifyingKey};
	let b64 = base64::engine::general_purpose::STANDARD;
	let text = |s: &str| -> Result<String, String> {
		let raw = b64.decode(s.trim()).map_err(|_| "not base64".to_string())?;
		String::from_utf8(raw).map_err(|_| "not text".to_string())
	};
	let pk_text = text(pubkey_b64)?;
	let pk_line = pk_text.lines().find(|l| !l.starts_with("untrusted comment:") && !l.trim().is_empty()).ok_or("empty public key")?;
	let pk = b64.decode(pk_line.trim()).map_err(|_| "bad public key")?;
	if pk.len() != 42 || &pk[..2] != b"Ed" {
		return Err("not a minisign Ed25519 public key".into());
	}
	let key = VerifyingKey::from_bytes(pk[10..42].try_into().unwrap()).map_err(|_| "bad public key")?;

	let sig_text = text(sig_b64)?;
	let mut lines = sig_text.lines().filter(|l| !l.trim().is_empty());
	let _untrusted = lines.next().ok_or("empty signature")?;
	let sig = b64.decode(lines.next().ok_or("no signature line")?.trim()).map_err(|_| "bad signature")?;
	let trusted = lines.next().ok_or("no trusted comment")?;
	let comment = trusted.strip_prefix("trusted comment: ").ok_or("no trusted comment")?;
	let global = b64.decode(lines.next().ok_or("no global signature")?.trim()).map_err(|_| "bad global signature")?;
	if sig.len() != 74 || global.len() != 64 {
		return Err("bad signature size".into());
	}
	if sig[2..10] != pk[2..10] {
		return Err("signed with another key".into());
	}
	let prehashed = match &sig[..2] {
		b"ED" => true,
		b"Ed" => false,
		_ => return Err("unknown signature algorithm".into()),
	};
	let message: Vec<u8> = if prehashed {
		use blake2::Digest;
		blake2::Blake2b512::digest(data).to_vec()
	} else {
		data.to_vec()
	};
	let signature = Signature::from_bytes(sig[10..74].try_into().unwrap());
	key.verify(&message, &signature).map_err(|_| "the signature does not match".to_string())?;
	let mut signed = sig[10..74].to_vec();
	signed.extend_from_slice(comment.as_bytes());
	let global = Signature::from_bytes(global[..].try_into().unwrap());
	key.verify(&signed, &global).map_err(|_| "the trusted comment's signature does not match".to_string())?;
	Ok(())
}

#[cfg(feature = "net")]
fn sha256_hex(data: &[u8]) -> String {
	use sha2::Digest;
	sha2::Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(feature = "net")]
fn agent() -> ureq::Agent {
	ureq::Agent::config_builder()
		.timeout_global(Some(std::time::Duration::from_secs(600)))
		.timeout_connect(Some(std::time::Duration::from_secs(15)))
		.user_agent(AGENT)
		.build()
		.into()
}

#[cfg(feature = "net")]
fn get_bytes(agent: &ureq::Agent, url: &str, max: u64) -> Result<Vec<u8>, String> {
	let mut res = agent.get(url).call().map_err(|e| format!("{url}: {e}"))?;
	res.body_mut().with_config().limit(max).read_to_vec().map_err(|e| format!("{url}: {e}"))
}

#[cfg(feature = "net")]
/// The latest release when it is newer than this payload and its manifest verifies.
pub fn check() -> Result<Option<Release>, String> {
	let rel = latest()?;
	Ok(newer(&rel.manifest.version, current_version()).then_some(rel))
}

#[cfg(feature = "net")]
/// The latest release, whatever its version, once its manifest verifies.
pub fn latest() -> Result<Release, String> {
	// The release's own download links, not the GitHub API: the API allows 60 requests an hour per address
	// without a login (every console behind one router or a carrier NAT shares them) and then answers 403.
	let agent = agent();
	let base = format!("https://github.com/{REPO}/releases/latest/download");
	let manifest_bytes = get_bytes(&agent, &format!("{base}/update.json"), MANIFEST_MAX)?;
	let sig = get_bytes(&agent, &format!("{base}/update.json.sig"), MANIFEST_MAX)?;
	verify(PUBLIC_KEY, &manifest_bytes, &String::from_utf8_lossy(&sig))?;
	let text = String::from_utf8_lossy(&manifest_bytes);
	let manifest = parse_manifest(&text).ok_or("update.json is not complete")?;
	// The signed manifest names the archive of its own release (a newer release may be published meanwhile);
	// only this repository's downloads are taken.
	let signed_url = serde_json::from_str::<serde_json::Value>(&text)
		.ok()
		.and_then(|v| v.get("archive")?.get("url")?.as_str().map(str::to_string))
		.filter(|u| u.starts_with(&format!("https://github.com/{REPO}/releases/download/")));
	let archive_url = signed_url.unwrap_or_else(|| format!("{base}/{}", manifest.archive_name));
	Ok(Release { manifest, archive_url })
}

/// Where an install is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
	Downloading { done: u64, total: u64 },
	Verifying,
	Installing,
}

#[cfg(feature = "net")]
/// Downloads, checks and installs `rel` into `app_dir` (staging in `state_dir`), telling `progress` where it is.
/// `cancel` stops the download (the error is then "stopped"). `fresh`: the folder may not exist yet (a first
/// install); otherwise it must hold the app. The files go in one by one through a temporary name and a rename, so
/// a failure leaves each file either old or new, never half written.
pub fn install(
	rel: &Release,
	app_dir: &Path,
	state_dir: &Path,
	fresh: bool,
	progress: &mut dyn FnMut(Step),
	cancel: &AtomicBool,
) -> Result<(), String> {
	let m = &rel.manifest;
	if !fresh && !app_dir.join("eboot.bin").is_file() {
		return Err(format!("Pulsar is not in {} (install this update by hand)", app_dir.display()));
	}
	progress(Step::Downloading { done: 0, total: m.archive_size });
	let agent = agent();
	let mut res = agent.get(&rel.archive_url).call().map_err(|e| format!("download: {e}"))?;
	let mut reader = res.body_mut().with_config().limit(ARCHIVE_MAX).reader();
	let mut zip = Vec::with_capacity(m.archive_size.min(ARCHIVE_MAX) as usize);
	let mut chunk = vec![0u8; 256 * 1024];
	loop {
		if cancel.load(Ordering::SeqCst) {
			return Err("stopped".into());
		}
		let n = reader.read(&mut chunk).map_err(|e| format!("download: {e}"))?;
		if n == 0 {
			break;
		}
		zip.extend_from_slice(&chunk[..n]);
		progress(Step::Downloading { done: zip.len() as u64, total: m.archive_size });
	}

	progress(Step::Verifying);
	if zip.len() as u64 != m.archive_size || sha256_hex(&zip) != m.archive_sha256 {
		return Err("the download does not match the signed manifest".into());
	}
	let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| format!("archive: {e}"))?;
	let staging = state_dir.join("update-staging");
	let _ = std::fs::remove_dir_all(&staging);
	let mut ready: Vec<(PathBuf, PathBuf)> = Vec::new();
	for f in &m.files {
		let mut entry = archive.by_name(&format!("{ARCHIVE_PREFIX}{}", f.install)).map_err(|_| format!("{} is not in the archive", f.install))?;
		let mut data = Vec::with_capacity(f.size as usize);
		entry.read_to_end(&mut data).map_err(|e| format!("{}: {e}", f.install))?;
		if data.len() as u64 != f.size || sha256_hex(&data) != f.sha256 {
			return Err(format!("{} does not match the signed manifest", f.install));
		}
		let tmp = staging.join(&f.install);
		if let Some(dir) = tmp.parent() {
			std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
		}
		std::fs::write(&tmp, &data).map_err(|e| format!("{}: {e}", tmp.display()))?;
		ready.push((tmp, app_dir.join(&f.install)));
	}

	progress(Step::Installing);
	place(&ready, &staging)
}

/// Moves the staged files to their places, each through a temporary name and a rename, then drops the staging.
fn place(ready: &[(PathBuf, PathBuf)], staging: &Path) -> Result<(), String> {
	for (tmp, dest) in ready {
		if let Some(dir) = dest.parent() {
			std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
		}
		// Same file system (the app folder and the state directory are both under /data): a rename; else a copy.
		let next = dest.with_extension("pulsar-new");
		std::fs::copy(tmp, &next).map_err(|e| format!("{}: {e}", next.display()))?;
		executable(&next)?;
		std::fs::rename(&next, dest).map_err(|e| format!("{}: {e}", dest.display()))?;
	}
	let _ = std::fs::remove_dir_all(staging);
	Ok(())
}

/// Every app file gets 0755: the console refuses to launch a title whose `eboot.bin` is not executable
/// (`launch_sony_error_0x80aa001a`, measured on 13.60), and a plain write leaves 0666.
fn executable(path: &Path) -> Result<(), String> {
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", path.display()))?;
	}
	#[cfg(not(unix))]
	let _ = path;
	Ok(())
}

/// Installs the app from an archive in hand (the release's `pulsar-ps5-v<version>.zip`, built into the offline
/// installer): every file under `PPSA78572/` goes into `app_dir` (staging in `state_dir`). There is no manifest
/// to check it against: the archive came inside the payload itself, and each entry's CRC-32 is checked as it is
/// read. A path that could leave the app folder is refused.
pub fn install_archive(zip: &[u8], app_dir: &Path, state_dir: &Path, progress: &mut dyn FnMut(Step)) -> Result<usize, String> {
	progress(Step::Verifying);
	let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| format!("archive: {e}"))?;
	let staging = state_dir.join("install-staging");
	let _ = std::fs::remove_dir_all(&staging);
	let mut ready: Vec<(PathBuf, PathBuf)> = Vec::new();
	for i in 0..archive.len() {
		let mut entry = archive.by_index(i).map_err(|e| format!("archive: {e}"))?;
		if entry.is_dir() {
			continue;
		}
		let name = entry.name().map_err(|e| format!("archive: {e}"))?.to_string();
		let Some(rel) = name.strip_prefix(ARCHIVE_PREFIX) else {
			continue;
		};
		if !safe_relative(rel) {
			return Err(format!("{name}: not a path inside the app folder"));
		}
		let mut data = Vec::with_capacity(entry.size() as usize);
		entry.read_to_end(&mut data).map_err(|e| format!("{rel}: {e}"))?;
		let tmp = staging.join(rel);
		if let Some(dir) = tmp.parent() {
			std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
		}
		std::fs::write(&tmp, &data).map_err(|e| format!("{}: {e}", tmp.display()))?;
		ready.push((tmp, app_dir.join(rel)));
	}
	if !ready.iter().any(|(_, dest)| dest == &app_dir.join("eboot.bin")) {
		return Err("the archive holds no app (eboot.bin is missing)".into());
	}
	progress(Step::Installing);
	place(&ready, &staging)?;
	Ok(ready.len())
}

#[cfg(test)]
mod tests {
	use super::*;

	// A throwaway key pair made for these tests with the Tauri signer (not the release key) and a signature of
	// FIXTURE made with it.
	const TEST_KEY: &str = include_str!("../tests/update/test.key.pub");
	const TEST_SIG: &str = include_str!("../tests/update/fixture.json.sig");
	const FIXTURE: &str = include_str!("../tests/update/fixture.json");

	#[test]
	fn a_good_signature_verifies_and_a_changed_file_does_not() {
		verify(TEST_KEY, FIXTURE.as_bytes(), TEST_SIG).expect("verifies");
		let mut changed = FIXTURE.as_bytes().to_vec();
		changed[10] ^= 1;
		assert!(verify(TEST_KEY, &changed, TEST_SIG).is_err());
		// The release key did not sign it.
		assert!(verify(PUBLIC_KEY, FIXTURE.as_bytes(), TEST_SIG).is_err());
	}

	#[test]
	fn the_manifest_is_read_and_unsafe_paths_refused() {
		let m = parse_manifest(FIXTURE).expect("manifest");
		assert_eq!(m.version, "0.2.0");
		assert_eq!(m.archive_name, "pulsar-ps5-v0.2.0.zip");
		assert_eq!(m.files[0].install, "eboot.bin");
		assert_eq!(m.notes, vec!["HDR from Windows hosts on any GPU".to_string(), "the quit button".to_string()]);
		let bad = FIXTURE.replace("\"eboot.bin\"", "\"../../system/x\"");
		assert!(parse_manifest(&bad).is_none());
		assert!(!safe_relative("/abs"));
		assert!(!safe_relative("a/../b"));
		assert!(safe_relative("payloads/host.elf"));
	}

	/// A zip as the release builds it (`zip -r out.zip PPSA78572`).
	fn app_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
		use std::io::Write;
		let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
		let opt = zip::write::SimpleFileOptions::default();
		for (name, data) in files {
			w.start_file(*name, opt).unwrap();
			w.write_all(data).unwrap();
		}
		w.finish().unwrap().into_inner()
	}

	#[test]
	fn an_archive_in_hand_installs_the_app_folder() {
		let root = std::env::temp_dir().join(format!("pulsar-release-test-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&root);
		let (app, state) = (root.join("app"), root.join("state"));
		let zip = app_zip(&[("PPSA78572/eboot.bin", b"boot"), ("PPSA78572/payloads/host.elf", b"elf"), ("README", b"x")]);
		let n = install_archive(&zip, &app, &state, &mut |_| {}).expect("installs");
		assert_eq!(n, 2);
		assert_eq!(std::fs::read(app.join("eboot.bin")).unwrap(), b"boot");
		assert_eq!(std::fs::read(app.join("payloads/host.elf")).unwrap(), b"elf");
		assert!(!state.join("install-staging").exists());
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			let mode = std::fs::metadata(app.join("eboot.bin")).unwrap().permissions().mode() & 0o777;
			assert_eq!(mode, 0o755, "the console launches only an executable eboot.bin");
		}

		let no_app = app_zip(&[("PPSA78572/payloads/host.elf", b"elf")]);
		assert!(install_archive(&no_app, &root.join("app2"), &state, &mut |_| {}).is_err());
		let escape = app_zip(&[("PPSA78572/eboot.bin", b"boot"), ("PPSA78572/../evil", b"x")]);
		assert!(install_archive(&escape, &root.join("app3"), &state, &mut |_| {}).is_err());
		assert!(!root.join("evil").exists());
		let _ = std::fs::remove_dir_all(&root);
	}

	#[test]
	fn versions_compare() {
		assert!(newer("0.2.0", "0.1.0"));
		assert!(newer("1.0.0", "0.9.9"));
		assert!(!newer("0.1.0", "0.1.0"));
		assert!(newer("0.2.0", "0.2.0-dev.3"));
		assert!(!newer("0.2.0-dev.3", "0.2.0"));
		assert!(newer("v0.10.0", "0.9.0"));
	}
}
