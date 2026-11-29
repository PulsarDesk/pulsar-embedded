//! Seating a device in a chosen console profile through the system bus, `libSceMbus` (spec 5.3).
//!
//! The user id in a device's descriptor is only a hint: the console's login manager decides who owns a new
//! controller about 10 ms after it appears, and asks "Who's using this controller?" when in doubt. A bind made
//! inside that window settles it without a question.

use std::ffi::c_void;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::sys;

/// `sceMbusBindDeviceWithUserId`'s answer while the bus does not know the device yet.
pub const NO_DEVICE: u32 = 0x809B_0005;
/// How often a bind is tried while the bus answers [`NO_DEVICE`], [`BIND_RETRY`] apart.
pub const BIND_TRIES: u32 = 30;
pub const BIND_RETRY: Duration = Duration::from_millis(1);
/// `sceMbusGetDeviceInfo_` takes exactly this many bytes and has the owner's user id at [`INFO_OWNER`].
pub const INFO_LEN: usize = 0x100;
pub const INFO_OWNER: usize = 0xC8;
/// A device the console moved to another profile is put back at most this often (a host's own watch loop).
pub const MAX_REBINDS: u32 = 5;

const NID_INIT: &str = "wRPXMGtkOq0";
const NID_BIND: &str = "Cpo6sQmnZgU";
const NID_INFO: &str = "RsKVKhSWt28";

/// The bus id of a keyboard: its handle with device type 3 above it. (A pad's bus id is its bare handle.)
pub const fn keyboard_bus_id(handle: u32) -> u64 {
	handle as u64 | 3 << 48
}

/// The bus id of a mouse: its handle with device type 4 above it.
pub const fn mouse_bus_id(handle: u32) -> u64 {
	handle as u64 | 4 << 48
}

/// The owner in a device info block: `None` while nobody owns the device.
pub fn owner_from_info(info: &[u8; INFO_LEN]) -> Option<u32> {
	let owner = u32::from_le_bytes([
		info[INFO_OWNER],
		info[INFO_OWNER + 1],
		info[INFO_OWNER + 2],
		info[INFO_OWNER + 3],
	]);
	(owner != 0 && owner != 0xFFFF_FFFF).then_some(owner)
}

type InitFn = unsafe extern "C" fn(u64, u64) -> i32;
type BindFn = unsafe extern "C" fn(u64, i32) -> i32;
type InfoFn = unsafe extern "C" fn(u64, *mut c_void, u32) -> i32;

/// `libSceMbus`, loaded and initialised in this process.
#[derive(Clone, Copy, Debug)]
pub struct Mbus {
	bind: BindFn,
	info: InfoFn,
}

impl Mbus {
	/// Loads `libSceMbus` from `/system/common/lib`, resolves its calls by NID and runs `sceMbusInit(0, 0)`.
	///
	/// An error is worth another try later (at most once a second): the reference saw it fail for a while right
	/// after its host restarted.
	///
	/// # Safety
	///
	/// `sceMbusInit` connects to a system service with no time limit. Reached through `sceMouseInit`, it is the
	/// call that froze ps5upload's long-lived helper on firmware 13.60 for good: the process stopped answering
	/// and could not be killed. ProsperoSunshine calls it in its long-lived host on 10.20 without that happening,
	/// and nobody knows what makes the difference. Try it in a throwaway payload first; in a host, call it once,
	/// from a thread of its own, so a hang costs seats and not the stream.
	pub unsafe fn init() -> Result<Self> {
		let module = sys::module("libSceMbus.sprx")?;
		let init_at = sys::symbol_by_nid(module, NID_INIT, "sceMbusInit")?;
		let bind_at = sys::symbol_by_nid(module, NID_BIND, "sceMbusBindDeviceWithUserId")?;
		let info_at = sys::symbol_by_nid(module, NID_INFO, "sceMbusGetDeviceInfo_")?;
		// SAFETY: the addresses are the library's exports with these NIDs, whose signatures the spec gives.
		let (init, bind, info) = unsafe {
			(
				std::mem::transmute::<usize, InitFn>(init_at),
				std::mem::transmute::<usize, BindFn>(bind_at),
				std::mem::transmute::<usize, InfoFn>(info_at),
			)
		};
		// SAFETY: sceMbusInit takes two zeros.
		let rc = unsafe { init(0, 0) };
		if rc != 0 {
			return Err(Error::Sce {
				call: "sceMbusInit",
				code: rc as u32,
			});
		}
		Ok(Self { bind, info })
	}

	/// Gives the device with this bus id to `user`, who must be signed in. The add can return before the bus knows
	/// the device, so [`NO_DEVICE`] is retried every millisecond, [`BIND_TRIES`] times. Returns how many tries it
	/// took.
	pub fn bind(&self, bus_id: u64, user: u32) -> Result<u32> {
		let mut code = NO_DEVICE;
		for attempt in 1..=BIND_TRIES {
			if attempt > 1 {
				std::thread::sleep(BIND_RETRY);
			}
			// SAFETY: `bind` is sceMbusBindDeviceWithUserId; it takes plain values.
			code = unsafe { (self.bind)(bus_id, user as i32) } as u32;
			if code == 0 {
				return Ok(attempt);
			}
			if code != NO_DEVICE {
				break;
			}
		}
		Err(Error::Sce {
			call: "sceMbusBindDeviceWithUserId",
			code,
		})
	}

	/// The profile the bus gives the device to, `None` for nobody.
	pub fn owner(&self, bus_id: u64) -> Result<Option<u32>> {
		// u64 storage: the call gets an aligned block of exactly 0x100 bytes.
		let mut room = [0u64; INFO_LEN / 8];
		// SAFETY: `info` is sceMbusGetDeviceInfo_; it fills at most the 0x100 bytes it is told about.
		let rc = unsafe { (self.info)(bus_id, room.as_mut_ptr().cast(), INFO_LEN as u32) };
		if rc != 0 {
			return Err(Error::Sce {
				call: "sceMbusGetDeviceInfo_",
				code: rc as u32,
			});
		}
		let mut info = [0u8; INFO_LEN];
		crate::hid::words_to_bytes(&room, &mut info);
		Ok(owner_from_info(&info))
	}

	/// Puts a seated device back if the console gave it to someone else meanwhile (somebody answered a question
	/// that slipped through). True if it had to. Call it every 100 ms to 1 s per seated device, and stop after
	/// [`MAX_REBINDS`] times: the bus may report owners in a way nobody has seen yet.
	pub fn keep_owner(&self, bus_id: u64, user: u32) -> Result<bool> {
		match self.owner(bus_id)? {
			Some(owner) if owner != user => {
				self.bind(bus_id, user)?;
				Ok(true)
			}
			_ => Ok(false),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn bus_ids() {
		// The forms the reference saw in the console's login-manager log.
		assert_eq!(keyboard_bus_id(0x66_0100), 0x3_0000_0066_0100);
		assert_eq!(mouse_bus_id(0x67_0000), 0x4_0000_0067_0000);
	}

	#[test]
	fn owner_offset() {
		let mut info = [0u8; INFO_LEN];
		assert_eq!(owner_from_info(&info), None);
		info[0xC8..0xCC].copy_from_slice(&0x1A2B_3C4Du32.to_le_bytes());
		assert_eq!(owner_from_info(&info), Some(0x1A2B_3C4D));
		info[0xC8..0xCC].fill(0xFF);
		assert_eq!(owner_from_info(&info), None);
		assert_eq!(INFO_LEN, 0x100);
	}

	#[test]
	fn no_console_here() {
		if cfg!(not(target_os = "freebsd")) {
			// SAFETY: on this OS the call only reports that there is no console.
			assert_eq!(unsafe { Mbus::init() }.unwrap_err(), Error::NotPs5);
		}
	}
}
