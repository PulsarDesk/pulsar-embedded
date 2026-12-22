//! Pulsar host for the PS5 (`host.elf`): a plain ELF payload that streams the console's screen and game audio
//! through the hardware encoder and turns remote input into the console's own controllers.
//!
//! The Pulsar side (sessions, RTP, FEC, repair) is `pulsar-host-engine`; this crate is the console's half:
//! [`media`] on `ps5-avcap`, [`input`] on `ps5-input`, and the payload's life around them.
//!
//! Files under `/data/pulsar-ps5/`: `config.json` + `identity.key` + `host-engine.json` (the engine's),
//! `access.json` (optional, read at start: `{"unattended": true}` or `{"password": "…"}`), `host.log`,
//! `wake.json` (the Remote Play registration that lets trusted clients wake the console: [`wake`]).
//! A second copy of the payload asks the running one to quit and takes over (loopback port 47800).

/// One line into the payload's log.
macro_rules! log {
	($($arg:tt)*) => {
		$crate::logging::line(&format!($($arg)*))
	};
}

pub mod app;
pub mod approvals;
pub mod avatar;
pub mod demo;
pub mod ds5;
pub mod games;
pub mod haptics;
pub mod hevc_fix;
pub mod hevc_refs;
pub mod logging;
pub mod opus;
pub mod protocol;
pub mod received;
pub mod remote_ui;
pub mod sps;
pub mod terminal;
pub mod update;
pub mod wake;

#[cfg(target_os = "freebsd")]
mod input;
#[cfg(target_os = "freebsd")]
mod media;
#[cfg(target_os = "freebsd")]
mod payload;
