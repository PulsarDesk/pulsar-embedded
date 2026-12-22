//! Pulsar console UI: the UI brain of the PS5 app.
//!
//! A portable crate that keeps the UI state, takes controller input and software-renders
//! every screen into an RGBA framebuffer. It performs no I/O, starts no threads and reads
//! no clock: time comes in through [`Ui::input`] and [`Ui::render`], the rest of the app
//! comes in through [`Ui::set_state`], and what the user asked for goes out through
//! [`Ui::take_actions`].
//!
//! ```no_run
//! use pulsar_console_ui::*;
//!
//! let mut ui = Ui::new(Settings::default());
//! let mut fb = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
//! let mut now_ms = 0u64;
//! loop {
//!     let pad = PadState { connected: true, ..PadState::default() }; // read the controller
//!     ui.input(&pad, now_ms);
//!     for action in ui.take_actions() {
//!         // hand the action to the app; its new state comes back through set_state
//!         let _ = action;
//!     }
//!     ui.set_state(&AppState::default());
//!     if let Some(remote) = ui.stream_pad() {
//!         let _ = remote; // forward to the remote host
//!     }
//!     match ui.mode() {
//!         ViewMode::StreamOnly => {} // show the stream alone
//!         _ => {
//!             for rect in ui.render(&mut fb, now_ms) {
//!                 let _ = rect; // upload this part of `fb`
//!             }
//!         }
//!     }
//!     now_ms += 16;
//! }
//! ```

mod copies;
mod entry;
mod gfx;
mod home;
mod i18n;
mod i18n_kk;
mod i18n_ru;
mod keyboard;
mod modal;
mod notices;
mod pad;
mod scene;
mod settings;
mod status;
mod stream;
mod text;
mod theme;
mod twofactor;
mod types;
mod ui;
mod widgets;

pub use copies::{copy_notice, received_notice};
pub use notices::wrong_codes_title;
pub use types::*;
pub use ui::{PointerClick, Ui};
mod split;
#[doc(hidden)]
pub use i18n::{misses as i18n_misses, record_misses as i18n_record_misses};

/// The opaque UI's background exactly as [`Ui::render`] paints it (WIDTH x HEIGHT RGBA8, row-linear): a
/// title that keeps a copy can be sent only what differs from it.
pub fn background_pixels() -> Vec<u8> {
	theme::build_background()
}
