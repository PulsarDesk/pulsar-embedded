//! Pulsar on the PS5: the console's own input devices, made by a payload.
//!
//! A PS5 host turns what a remote player sends into devices the console and its games believe are plugged in:
//!
//! - [`VirtualPad`]: a DualSense (buttons, sticks, triggers, touchpad, motion), and what the game sends back to
//!   it ([`PadOutput`]: rumble, light bar, adaptive trigger effects).
//! - [`VirtualKeyboard`] and [`VirtualMouse`].
//! - [`user`]: who is in front, who is signed in; [`seat`]: giving a device to a chosen profile.
//! - [`cleanup_leftovers`]: removing what a killed predecessor left on the console.
//! - `from_pulsar` (cargo feature `pulsar`): Pulsar's input events → all of the above.
//!
//! Everything is written from `docs/spec/virtual-input.md`, which says for every number here where it comes from
//! and on which firmware it was measured. **Nothing was run on firmware 13.60 when this was written**; the spec's
//! last chapter lists what to verify first.
//!
//! # How it talks to the console
//!
//! All devices are ioctls on `/dev/hid`: add (the console returns a handle), insert whole states, delete. No Sony
//! library is involved, so nothing has to be initialised. Every call into the console is in the private `sys`
//! module, which exists twice: the real one for the PS5 (`target_os = "freebsd"`) and a stub that answers
//! [`Error::NotPs5`] everywhere else. The state builders ([`encode_state`], the keyboard and mouse blocks, the key
//! tables, the mapper) are plain functions and are unit-tested on the build host.
//!
//! Linking: the final link of the payload needs `-lSceUserService` (an SDK stub library) for [`user`]. Loading that
//! library at run time instead froze the reference project's host.
//!
//! # The calls that can hang
//!
//! Sony's `Init` calls for these devices (`scePadInit`, `sceKeyboardInit`, `sceMouseInit`, and `sceMbusInit`
//! underneath them) have hung or crashed payloads; in one long-lived process the hang could not be ended even with
//! SIGKILL. The default paths here never call them. Two opt-in constructors do, and are `unsafe` for that reason
//! alone:
//!
//! - [`kbm::InputLibrary::init_in_process`]: keyboard and mouse through Sony's libraries, the only path measured on
//!   13.60. The project that measured it runs it in a separate small process; this crate builds none.
//! - [`seat::Mbus::init`]: needed to bind a device to a profile.
//!
//! Try either in a throwaway payload before a host relies on it.
//!
//! # What the caller owes the console
//!
//! - Insert a neutral state before removing a device (the `Drop` impls do).
//! - Wait [`kbm::SETTLE`] after opening a keyboard or mouse; hold keys and buttons for [`kbm::MIN_HOLD`].
//! - Poll [`VirtualPad::read_output`] about every 10 ms.
//! - Decide who may press PS and Create ([`buttons::MENU`]): they leave the game.
//! - Call [`cleanup_leftovers`] once at start, before opening anything.

#![deny(unsafe_op_in_unsafe_fn)]

mod error;
mod sys;

pub mod ds5;
pub mod hid;
pub mod kbm;
pub mod keymap;
pub mod leftovers;
pub mod output;
pub mod pad;
pub mod seat;
pub mod user;

#[cfg(feature = "pulsar")]
pub mod from_pulsar;

pub use error::{Error, Result};
pub use kbm::{
	InputLibrary, KeyboardState, MouseInput, MouseReport, VirtualKeyboard, VirtualMouse,
};
pub use leftovers::{cleanup_leftovers, cleanup_leftovers_at, Cleanup};
pub use output::{PadOutput, TriggerEffect};
pub use pad::{buttons, encode_state, PadState, PadUser, Touch, VirtualPad, STATE_LEN};
pub use seat::Mbus;
