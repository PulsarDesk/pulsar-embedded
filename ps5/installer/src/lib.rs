//! `pulsar-app.elf`: the Pulsar app from one payload.
//!
//! Sent to the ELF loader (port 9021), it downloads the latest release of `PulsarDesk/pulsar-embedded`, checks it
//! (the release's signature, every file's SHA-256: `pulsar_release`), puts the app folder in
//! `/data/homebrew/PPSA78572` and asks ShadowMountPlus to scan (its local API, `POST /api/v1/scan` on port 10101,
//! 1.7beta8 and later), so the app shows up in the home screen's Media row. Nothing outside `/data` is written:
//! registering the folder is the title loader's job. Then it ends; the app starts the host payload itself when it
//! opens. `host.elf` stays the host alone.

use std::ffi::{c_char, CString};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use pulsar_release::{install, latest, Step, APP_DIR};

/// Logs and the download's staging folder.
const STATE_DIR: &str = "/data/pulsar-ps5";
/// ShadowMountPlus's API on this console.
const SMP_SCAN: &str = "http://127.0.0.1:10101/api/v1/scan";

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

/// What ShadowMountPlus answered to "scan now": `Ok` when it took it.
fn ask_title_loader_to_scan() -> Result<(), String> {
	let agent: ureq::Agent = ureq::Agent::config_builder()
		.timeout_global(Some(std::time::Duration::from_secs(20)))
		.http_status_as_error(false)
		.build()
		.into();
	let mut res = agent
		.post(SMP_SCAN)
		.header("Content-Type", "application/json")
		.send("{}")
		.map_err(|e| format!("no answer ({e})"))?;
	let status = res.status().as_u16();
	let text = res.body_mut().read_to_string().unwrap_or_default();
	let body: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
	match (status, body.get("status").and_then(|s| s.as_i64())) {
		(200..=299, Some(0)) | (200..=299, None) => Ok(()),
		(http, s) => Err(format!("HTTP {http}, status {s:?}: {}", body.get("error").and_then(|e| e.as_str()).unwrap_or(""))),
	}
}

/// The install, as one line for the closing notification.
pub fn run() -> Result<String, String> {
	log(&format!("pulsar-app.elf {} started", pulsar_release::current_version()));
	let app = Path::new(APP_DIR);
	if app.join("eboot.bin").is_file() {
		// Already there (maybe not registered yet): a scan does no harm. Updates come from the app itself.
		log("the app is already installed: asking the title loader to scan");
		let scan = ask_title_loader_to_scan();
		log(&format!("ShadowMountPlus scan: {scan:?}"));
		return Ok("Pulsar is already installed: open it from the Media row (updates come from the app).".into());
	}
	notify("Pulsar: downloading the app…");
	let rel = latest()?;
	let version = rel.manifest.version.clone();
	log(&format!("installing {version} into {APP_DIR}"));
	let mut last = 0u64;
	let mut progress = |s: Step| match s {
		Step::Downloading { done, total } => {
			// A line every 25 %.
			let quarter = if total > 0 { done * 4 / total } else { 0 };
			if quarter > last {
				last = quarter;
				log(&format!("downloaded {done} of {total} bytes"));
			}
		}
		Step::Verifying => log("checking the signature and every file"),
		Step::Installing => log("writing the app folder"),
	};
	install(&rel, app, Path::new(STATE_DIR), true, &mut progress, &AtomicBool::new(false))?;
	Ok(match ask_title_loader_to_scan() {
		Ok(()) => format!("Pulsar {version} is installed: open it from the Media row."),
		Err(e) => {
			log(&format!("ShadowMountPlus scan: {e}"));
			format!("Pulsar {version} is in {APP_DIR}: let your title loader register it (ShadowMountPlus: scan), then open it.")
		}
	})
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
