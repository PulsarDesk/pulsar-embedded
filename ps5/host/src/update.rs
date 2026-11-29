//! The app's in-app updates (the shared release code is `pulsar_release`): a check and an install on a thread
//! each, their state shared with the brain.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pulsar_console_ui::UpdateState;
pub use pulsar_release::{current_version, Release, APP_DIR, PUBLIC_KEY};
use pulsar_release::{check, install, Step};

/// The updater as the brain drives it: a check and an install on a thread each, their state shared.
pub struct Updater {
	pub state: Arc<Mutex<UpdateState>>,
	release: Arc<Mutex<Option<Release>>>,
	busy: Arc<AtomicBool>,
	cancel: Arc<AtomicBool>,
	/// Set when an install finished: the brain restarts the app and the payload.
	pub installed: Arc<AtomicBool>,
}

impl Default for Updater {
	fn default() -> Self {
		Self {
			state: Arc::new(Mutex::new(UpdateState::None)),
			release: Arc::new(Mutex::new(None)),
			busy: Arc::new(AtomicBool::new(false)),
			cancel: Arc::new(AtomicBool::new(false)),
			installed: Arc::new(AtomicBool::new(false)),
		}
	}
}

impl Updater {
	pub fn state(&self) -> UpdateState {
		self.state.lock().unwrap().clone()
	}

	/// Looks for a newer release unless something runs already.
	pub fn check(&self) {
		if self.busy.swap(true, Ordering::SeqCst) {
			return;
		}
		let (state, release, busy) = (self.state.clone(), self.release.clone(), self.busy.clone());
		std::thread::spawn(move || {
			match check() {
				Ok(Some(rel)) => {
					log!("update check: {} available (this is {})", rel.manifest.version, current_version());
					*state.lock().unwrap() = UpdateState::Available {
						version: rel.manifest.version.clone(),
						notes: rel.manifest.notes.clone(),
						size_bytes: rel.manifest.archive_size,
					};
					*release.lock().unwrap() = Some(rel);
				}
				Ok(None) => log!("update check: {} is the latest", current_version()),
				Err(e) => log!("update check: {e}"),
			}
			busy.store(false, Ordering::SeqCst);
		});
	}

	/// Installs the release found by the last check.
	pub fn start(&self, state_dir: PathBuf) {
		let Some(rel) = self.release.lock().unwrap().clone() else { return };
		if self.busy.swap(true, Ordering::SeqCst) {
			return;
		}
		self.cancel.store(false, Ordering::SeqCst);
		let (state, busy, cancel, installed) = (self.state.clone(), self.busy.clone(), self.cancel.clone(), self.installed.clone());
		std::thread::spawn(move || {
			let version = rel.manifest.version.clone();
			log!("update: installing {version}");
			let v = version.clone();
			let mut progress = |s: Step| {
				*state.lock().unwrap() = match s {
					Step::Downloading { done, total } => UpdateState::Downloading { version: v.clone(), done, total },
					Step::Verifying => UpdateState::Verifying { version: v.clone() },
					Step::Installing => UpdateState::Installing { version: v.clone() },
				};
			};
			match install(&rel, Path::new(APP_DIR), &state_dir, false, &mut progress, &cancel) {
				Ok(()) => {
					log!("update: {version} installed");
					*state.lock().unwrap() = UpdateState::Restarting { version };
					installed.store(true, Ordering::SeqCst);
				}
				Err(e) if e == "stopped" => {
					log!("update: stopped");
					*state.lock().unwrap() = UpdateState::Available {
						version,
						notes: rel.manifest.notes.clone(),
						size_bytes: rel.manifest.archive_size,
					};
				}
				Err(e) => {
					log!("update: {e}");
					*state.lock().unwrap() = UpdateState::Failed { version, reason: e };
				}
			}
			busy.store(false, Ordering::SeqCst);
		});
	}

	pub fn stop(&self) {
		self.cancel.store(true, Ordering::SeqCst);
	}

	/// After a failure: back to the offer (or nothing).
	pub fn dismiss(&self) {
		let rel = self.release.lock().unwrap().clone();
		*self.state.lock().unwrap() = match rel {
			Some(r) => UpdateState::Available { version: r.manifest.version, notes: r.manifest.notes, size_bytes: r.manifest.archive_size },
			None => UpdateState::None,
		};
	}
}

