//! The Pulsar app from one payload, in two builds:
//!
//! - `pulsar-app-installer-online.elf` (feature `online`): downloads the latest release of
//!   `PulsarDesk/pulsar-embedded` and checks it (the release's signature, every file's SHA-256: `pulsar_release`).
//! - `pulsar-app-installer-offline.elf` (feature `offline`): the release's app archive is built in, so it needs no
//!   network; it installs the version it was built with.
//!
//! Sent to the ELF loader (port 9021), either one puts the app folder in `/data/homebrew/PPSA78572` and asks
//! ShadowMountPlus to scan (its local API, `POST /api/v1/scan` on port 10101, 1.7beta8 and later), so the app shows
//! up in the home screen's Media row. Nothing outside `/data` is written: registering the folder is the title
//! loader's job. Then it ends; the app starts the host payload itself when it opens. `host.elf` stays the host
//! alone.

use std::ffi::{c_char, CString};
use std::io::{Read, Write};
use std::path::Path;

use pulsar_release::{Step, APP_DIR};

#[cfg(all(feature = "online", feature = "offline"))]
compile_error!("build the installer with one of `online` or `offline`, not both");
#[cfg(not(any(feature = "online", feature = "offline")))]
compile_error!("build the installer with `online` or `offline`");

/// This build's name, as the release ships it.
#[cfg(feature = "online")]
const NAME: &str = "pulsar-app-installer-online.elf";
#[cfg(feature = "offline")]
const NAME: &str = "pulsar-app-installer-offline.elf";

/// The release's app archive (`pulsar-ps5-v<version>.zip`), built into the offline installer.
#[cfg(feature = "offline")]
static APP_ZIP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/app.zip"));

/// Logs and the install's staging folder.
const STATE_DIR: &str = "/data/pulsar-ps5";
/// ShadowMountPlus's API on this console: `POST /api/v1/scan`.
const SMP_ADDR: &str = "127.0.0.1:10101";
const SMP_SCAN_PATH: &str = "/api/v1/scan";

#[cfg(target_os = "freebsd")]
extern "C" {
	fn pulsar_notify(msg: *const c_char);
}

fn notify(text: &str) {
	log(text);
	#[cfg(target_os = "freebsd")]
	{
		let c = CString::new(text).unwrap_or_default();
		// SAFETY: NUL-terminated; the C side copies it.
		unsafe { pulsar_notify(c.as_ptr()) };
	}
	#[cfg(not(target_os = "freebsd"))]
	let _ = CString::new(text);
}

fn log(line: &str) {
	let _ = std::fs::create_dir_all(STATE_DIR);
	if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{STATE_DIR}/installer.log")) {
		let _ = writeln!(f, "{line}");
	}
}

/// What ShadowMountPlus answered to "scan now": `Ok` when it took it. Plain HTTP on the loopback, by hand: the
/// offline installer carries no HTTP client.
fn ask_title_loader_to_scan() -> Result<(), String> {
	use std::net::{TcpStream, ToSocketAddrs};
	use std::time::Duration;
	let addr = SMP_ADDR.to_socket_addrs().ok().and_then(|mut a| a.next()).ok_or("no address")?;
	let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| format!("no answer ({e})"))?;
	let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
	let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
	let req = format!(
		"POST {SMP_SCAN_PATH} HTTP/1.1\r\nHost: {SMP_ADDR}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
	);
	s.write_all(req.as_bytes()).map_err(|e| format!("no answer ({e})"))?;
	let mut raw = Vec::new();
	s.take(64 * 1024).read_to_end(&mut raw).map_err(|e| format!("no answer ({e})"))?;
	scan_answer(&String::from_utf8_lossy(&raw))
}

/// ShadowMountPlus's HTTP answer, read: a 2xx with `status` 0 (or none) is a yes.
fn scan_answer(raw: &str) -> Result<(), String> {
	let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
	let status: u16 = head
		.strip_prefix("HTTP/")
		.and_then(|h| h.split_whitespace().nth(1))
		.and_then(|c| c.parse().ok())
		.ok_or("not an HTTP answer")?;
	// A chunked body has chunk sizes around the JSON: take from the first `{` to the last `}`.
	let json = match (body.find('{'), body.rfind('}')) {
		(Some(a), Some(b)) if b > a => &body[a..=b],
		_ => "",
	};
	let body: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
	match (status, body.get("status").and_then(|s| s.as_i64())) {
		(200..=299, Some(0)) | (200..=299, None) => Ok(()),
		(http, s) => Err(format!("HTTP {http}, status {s:?}: {}", body.get("error").and_then(|e| e.as_str()).unwrap_or(""))),
	}
}

/// The install, as one line for the closing notification.
pub fn run() -> Result<String, String> {
	log(&format!("{NAME} {} started", pulsar_release::current_version()));
	let app = Path::new(APP_DIR);
	if app.join("eboot.bin").is_file() {
		// Already there (maybe not registered yet): a scan does no harm. Updates come from the app itself.
		log("the app is already installed: asking the title loader to scan");
		let scan = ask_title_loader_to_scan();
		log(&format!("ShadowMountPlus scan: {scan:?}"));
		return Ok("Pulsar is already installed: open it from the Media row (updates come from the app).".into());
	}
	let version = install_app(app)?;
	Ok(match ask_title_loader_to_scan() {
		Ok(()) => format!("Pulsar {version} is installed: open it from the Media row."),
		Err(e) => {
			log(&format!("ShadowMountPlus scan: {e}"));
			format!("Pulsar {version} is in {APP_DIR}: let your title loader register it (ShadowMountPlus: scan), then open it.")
		}
	})
}

fn log_step(s: Step) {
	match s {
		Step::Downloading { .. } => {}
		Step::Verifying => log("checking the app"),
		Step::Installing => log("writing the app folder"),
	}
}

/// Downloads the latest signed release and installs it: its version.
#[cfg(feature = "online")]
fn install_app(app: &Path) -> Result<String, String> {
	notify("Pulsar: downloading the app…");
	let rel = pulsar_release::latest()?;
	let version = rel.manifest.version.clone();
	log(&format!("installing {version} into {APP_DIR}"));
	let mut last = 0u64;
	let mut progress = |s: Step| match s {
		Step::Downloading { done, total } => {
			// A line every 25 %.
			let quarter = (done * 4).checked_div(total).unwrap_or(0);
			if quarter > last {
				last = quarter;
				log(&format!("downloaded {done} of {total} bytes"));
			}
		}
		s => log_step(s),
	};
	let cancel = std::sync::atomic::AtomicBool::new(false);
	pulsar_release::install(&rel, app, Path::new(STATE_DIR), true, &mut progress, &cancel)?;
	Ok(version)
}

/// Installs the app built into this payload: its version.
#[cfg(feature = "offline")]
fn install_app(app: &Path) -> Result<String, String> {
	let version = pulsar_release::current_version().to_string();
	notify(&format!("Pulsar: installing the app ({version})…"));
	log(&format!("installing {version} into {APP_DIR} from the built-in archive ({} bytes)", APP_ZIP.len()));
	let n = pulsar_release::install_archive(APP_ZIP, app, Path::new(STATE_DIR), &mut log_step)?;
	log(&format!("{n} files written"));
	Ok(version)
}

/// The payload's entry (ps5sys/ps5_main.c): the closing notification goes into `summary`.
///
/// # Safety
/// `summary` points at `cap` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn pulsar_main(summary: *mut c_char, cap: usize) -> i32 {
	let (rc, text) = match run() {
		Ok(t) => (0, t),
		Err(e) => (1, format!("Pulsar could not be installed: {e}")),
	};
	log(&text);
	if !summary.is_null() && cap > 1 {
		let bytes = text.as_bytes();
		let n = bytes.len().min(cap - 1);
		// SAFETY: the caller gave `cap` bytes.
		unsafe {
			std::ptr::copy_nonoverlapping(bytes.as_ptr(), summary.cast::<u8>(), n);
			*summary.add(n) = 0;
		}
	}
	rc
}

#[cfg(test)]
mod tests {
	use super::scan_answer;

	#[test]
	fn the_title_loaders_answer_is_read() {
		assert!(scan_answer("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"status\":0}").is_ok());
		assert!(scan_answer("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nc\r\n{\"status\":0}\r\n0\r\n\r\n").is_ok());
		assert!(scan_answer("HTTP/1.1 204 No Content\r\n\r\n").is_ok());
		assert!(scan_answer("HTTP/1.1 200 OK\r\n\r\n{\"status\":3,\"error\":\"busy\"}").is_err());
		assert!(scan_answer("HTTP/1.1 500 Internal\r\n\r\n").is_err());
		assert!(scan_answer("garbage").is_err());
	}
}
