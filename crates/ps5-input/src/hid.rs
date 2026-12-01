//! `/dev/hid`: the requests every virtual device shares (spec chapter 2).
//!
//! A device is `open` → add (the console hands back a handle) → inserts → delete → `close`. Each request struct has
//! exactly the size its ioctl number carries; that is checked at compile time below.

use std::mem::size_of;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::{leftovers, sys};

/// Add a device: `{ u32 op; u64 descriptor*; u64 handle_out* }`.
pub const IOCTL_ADD: u32 = 0xC018_482A;
/// Insert a pad state: `{ u32 handle; u64 state*; u8 0 }`.
pub const IOCTL_INSERT_PAD: u32 = 0x8018_482C;
/// Remove a device: `{ u8 op = 5; u32 handle @8 }`.
pub const IOCTL_DELETE: u32 = 0x8010_4850;
/// What the system wants from a pad: `{ u32 handle; u64 pointers[12] }`.
pub const IOCTL_OUTPUT: u32 = 0x8068_4830;
/// Insert a keyboard state: `{ u32 handle; u64 block* }`.
pub const IOCTL_INSERT_KEYBOARD: u32 = 0x8010_4874;
/// Insert a mouse report: `{ u32 handle; u64 block* }`.
pub const IOCTL_INSERT_MOUSE: u32 = 0x8010_4875;
/// Read a device's info block: `{ u8 0; u32 handle @4; u64 info* @0x10 }`. Never run by the reference projects.
pub const IOCTL_INFO: u32 = 0xC018_4852;

/// Size of the descriptor block of the add request, and of a pad's state block.
pub const BLOCK_LEN: usize = 0xA8;
/// The descriptor's "no user": the console asks who uses the device.
pub const NO_USER: u32 = 0xFFFF_FFFF;

const DESC_CLASS: usize = 0x00;
const DESC_USER: usize = 0x1C;
const DESC_SUBTYPE: usize = 0x20;
const DELETE_OP: u8 = 5;

/// How long the system bus stays busy after a device was removed: a device that is going to be bound to a profile is
/// added only this long after the last removal (spec 5.3).
pub const BUS_SETTLE: Duration = Duration::from_millis(250);

/// The size of the request struct an ioctl number carries (BSD encoding, bits 16..28).
pub const fn ioctl_size(request: u32) -> usize {
	((request >> 16) & 0x1FFF) as usize
}

/// The three devices the console can be given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
	/// A DualSense ("standard controller": class 3, subtype 1).
	Pad,
	Keyboard,
	Mouse,
}

impl DeviceKind {
	/// The `op` of the add request.
	pub const fn op(self) -> u32 {
		match self {
			Self::Pad => 3,
			Self::Keyboard => 1,
			Self::Mouse => 0,
		}
	}

	/// Byte 0 of the descriptor.
	pub const fn class(self) -> u8 {
		match self {
			Self::Pad => 3,
			Self::Keyboard | Self::Mouse => 2,
		}
	}

	/// Byte 0x20 of the descriptor.
	pub const fn subtype(self) -> u8 {
		match self {
			Self::Pad => 1,
			Self::Keyboard => 0x0A,
			Self::Mouse => 0x0B,
		}
	}

	/// The word the journal of open devices uses.
	pub const fn name(self) -> &'static str {
		match self {
			Self::Pad => "pad",
			Self::Keyboard => "keyboard",
			Self::Mouse => "mouse",
		}
	}

	pub fn from_name(name: &str) -> Option<Self> {
		[Self::Pad, Self::Keyboard, Self::Mouse]
			.into_iter()
			.find(|k| k.name() == name)
	}
}

/// The 0xA8-byte block that describes a new device to the console.
pub fn descriptor(kind: DeviceKind, user: u32) -> [u8; BLOCK_LEN] {
	let mut block = [0u8; BLOCK_LEN];
	block[DESC_CLASS] = kind.class();
	block[DESC_USER..DESC_USER + 4].copy_from_slice(&user.to_le_bytes());
	block[DESC_SUBTYPE] = kind.subtype();
	block
}

#[repr(C)]
struct AddRequest {
	op: u32,
	_pad: u32,
	descriptor: u64,
	handle_out: u64,
}

#[repr(C)]
struct InsertPadRequest {
	handle: u32,
	_pad: u32,
	state: u64,
	zero: u8,
	_pad2: [u8; 7],
}

#[repr(C)]
struct DeleteRequest {
	op: u8,
	_pad: [u8; 7],
	handle: u32,
	_pad2: u32,
}

#[repr(C)]
struct OutputRequest {
	handle: u32,
	_pad: u32,
	fields: [u64; OUTPUT_FIELDS],
}

#[repr(C)]
struct BlockRequest {
	handle: u32,
	_pad: u32,
	block: u64,
}

#[repr(C)]
struct InfoRequest {
	zero: u8,
	_pad: [u8; 3],
	handle: u32,
	_pad2: u64,
	info: u64,
}

const _: () = assert!(size_of::<AddRequest>() == ioctl_size(IOCTL_ADD));
const _: () = assert!(size_of::<InsertPadRequest>() == ioctl_size(IOCTL_INSERT_PAD));
const _: () = assert!(size_of::<DeleteRequest>() == ioctl_size(IOCTL_DELETE));
const _: () = assert!(size_of::<OutputRequest>() == ioctl_size(IOCTL_OUTPUT));
const _: () = assert!(size_of::<BlockRequest>() == ioctl_size(IOCTL_INSERT_KEYBOARD));
const _: () = assert!(size_of::<BlockRequest>() == ioctl_size(IOCTL_INSERT_MOUSE));
const _: () = assert!(size_of::<InfoRequest>() == ioctl_size(IOCTL_INFO));

/// How many fields the output request returns, and the room each one gets here. The largest known field is 24 bytes;
/// the kernel writes every field through its own pointer.
pub const OUTPUT_FIELDS: usize = 12;
pub const OUTPUT_FIELD_ROOM: usize = 32;
/// The 12 output fields as the kernel wrote them, each at the start of its own 32-byte slot.
pub type OutputFields = [[u8; OUTPUT_FIELD_ROOM]; OUTPUT_FIELDS];

/// Copies the memory of `words` (buffers the kernel filled; u64 so they are aligned for anything) into `out`,
/// as many whole words as fit.
pub(crate) fn words_to_bytes(words: &[u64], out: &mut [u8]) {
	for (i, word) in words.iter().enumerate().take(out.len() / 8) {
		out[i * 8..i * 8 + 8].copy_from_slice(&word.to_ne_bytes());
	}
}

/// When this process last removed a device (for [`BUS_SETTLE`]).
static LAST_REMOVAL: Mutex<Option<Instant>> = Mutex::new(None);

/// Waits until [`BUS_SETTLE`] has passed since this process last removed a device.
pub(crate) fn settle_after_removal() {
	let last = *LAST_REMOVAL.lock().unwrap_or_else(|e| e.into_inner());
	if let Some(at) = last {
		let since = at.elapsed();
		if since < BUS_SETTLE {
			std::thread::sleep(BUS_SETTLE - since);
		}
	}
}

fn delete_on(fd: sys::Fd, handle: u32) -> Result<()> {
	let mut request = DeleteRequest {
		op: DELETE_OP,
		_pad: [0; 7],
		handle,
		_pad2: 0,
	};
	// SAFETY: the request is the 0x10-byte struct IOCTL_DELETE names and holds no pointer.
	let result = unsafe {
		sys::ioctl(
			fd,
			IOCTL_DELETE,
			(&mut request as *mut DeleteRequest).cast(),
			"ioctl(delete)",
		)
	};
	*LAST_REMOVAL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
	result
}

/// Removes a device this process does not hold, by its handle: one a killed predecessor left behind.
pub(crate) fn delete_foreign(handle: u32) -> Result<()> {
	let fd = sys::open_hid()?;
	let result = delete_on(fd, handle);
	sys::close(fd);
	result
}

/// One device on `/dev/hid`: its own descriptor and the handle the add returned. Dropping it removes the device.
#[derive(Debug)]
pub(crate) struct Device {
	fd: sys::Fd,
	handle: u32,
	open: bool,
}

impl Device {
	/// Adds a device for `user` (a user id, or [`NO_USER`]).
	pub(crate) fn add(kind: DeviceKind, user: u32) -> Result<Self> {
		let fd = sys::open_hid()?;
		let mut desc = descriptor(kind, user);
		let mut handle: i32 = -1;
		let mut request = AddRequest {
			op: kind.op(),
			_pad: 0,
			descriptor: desc.as_mut_ptr() as u64,
			handle_out: (&mut handle as *mut i32) as u64,
		};
		// SAFETY: the request is the 0x18-byte struct IOCTL_ADD names; both pointers stay valid for the call. The
		// kernel reads 0xA8 bytes of the descriptor and writes 4 bytes to the handle.
		let added = unsafe {
			sys::ioctl(
				fd,
				IOCTL_ADD,
				(&mut request as *mut AddRequest).cast(),
				"ioctl(add)",
			)
		};
		if let Err(e) = added {
			sys::close(fd);
			return Err(e);
		}
		if handle < 0 {
			sys::close(fd);
			return Err(Error::Os {
				call: "ioctl(add): no handle",
				errno: 5,
			});
		}
		let handle = handle as u32;
		leftovers::record(kind, handle);
		Ok(Self {
			fd,
			handle,
			open: true,
		})
	}

	pub(crate) fn handle(&self) -> u32 {
		self.handle
	}

	/// A removed device's descriptor is closed, and its number may already be another file's.
	fn live(&self) -> Result<()> {
		if self.open {
			Ok(())
		} else {
			Err(Error::Invalid("the device was removed"))
		}
	}

	/// One pad state (the whole 0xA8-byte block).
	pub(crate) fn insert_pad(&self, state: &[u8; BLOCK_LEN]) -> Result<()> {
		self.live()?;
		let mut request = InsertPadRequest {
			handle: self.handle,
			_pad: 0,
			state: state.as_ptr() as u64,
			zero: 0,
			_pad2: [0; 7],
		};
		// SAFETY: the request is the struct IOCTL_INSERT_PAD names; the kernel only reads the 0xA8-byte block.
		unsafe {
			sys::ioctl(
				self.fd,
				IOCTL_INSERT_PAD,
				(&mut request as *mut InsertPadRequest).cast(),
				"ioctl(insert pad)",
			)
		}
	}

	/// One keyboard or mouse block (`request` is [`IOCTL_INSERT_KEYBOARD`] or [`IOCTL_INSERT_MOUSE`]).
	pub(crate) fn insert_block(
		&self,
		request: u32,
		block: &[u8],
		call: &'static str,
	) -> Result<()> {
		self.live()?;
		let mut req = BlockRequest {
			handle: self.handle,
			_pad: 0,
			block: block.as_ptr() as u64,
		};
		// SAFETY: both insert numbers name this 0x10-byte struct; the kernel only reads the block, whose length the
		// callers in kbm.rs fix to the size the console expects.
		unsafe {
			sys::ioctl(
				self.fd,
				request,
				(&mut req as *mut BlockRequest).cast(),
				call,
			)
		}
	}

	/// The 12 output fields of a pad (spec 4.1).
	pub(crate) fn read_output(&self) -> Result<OutputFields> {
		self.live()?;
		// u64 slots, so that every field is aligned for whatever the kernel stores in it.
		let mut slots = [[0u64; OUTPUT_FIELD_ROOM / 8]; OUTPUT_FIELDS];
		let mut request = OutputRequest {
			handle: self.handle,
			_pad: 0,
			fields: [0; OUTPUT_FIELDS],
		};
		for (pointer, slot) in request.fields.iter_mut().zip(slots.iter_mut()) {
			*pointer = slot.as_mut_ptr() as u64;
		}
		// SAFETY: the request is the 0x68-byte struct IOCTL_OUTPUT names; each pointer has 32 writable bytes.
		unsafe {
			sys::ioctl(
				self.fd,
				IOCTL_OUTPUT,
				(&mut request as *mut OutputRequest).cast(),
				"ioctl(output)",
			)?
		};
		let mut fields = [[0u8; OUTPUT_FIELD_ROOM]; OUTPUT_FIELDS];
		for (out, slot) in fields.iter_mut().zip(slots.iter()) {
			words_to_bytes(slot, out);
		}
		Ok(fields)
	}

	/// The device's info block. The layout is from a disassembly only and the call was never run by the reference
	/// projects, so the kernel gets far more room than the 0xA8 bytes it should fill.
	pub(crate) fn read_info(&self) -> Result<[u8; BLOCK_LEN]> {
		self.read_info_of(self.handle)
	}

	/// The info block of any device by its handle (handles are system-wide, spec 3.5), asked through this device's
	/// descriptor: for diagnostics that compare a real controller with ours.
	pub(crate) fn read_info_of(&self, handle: u32) -> Result<[u8; BLOCK_LEN]> {
		self.live()?;
		let mut room = [0u64; 0x400 / 8];
		let mut request = InfoRequest {
			zero: 0,
			_pad: [0; 3],
			handle,
			_pad2: 0,
			info: room.as_mut_ptr() as u64,
		};
		// SAFETY: the request is the 0x18-byte struct IOCTL_INFO names; the pointer has 0x400 writable bytes.
		unsafe {
			sys::ioctl(
				self.fd,
				IOCTL_INFO,
				(&mut request as *mut InfoRequest).cast(),
				"ioctl(info)",
			)?
		};
		let mut info = [0u8; BLOCK_LEN];
		words_to_bytes(&room, &mut info);
		Ok(info)
	}

	/// Removes the device and closes its descriptor. Later calls do nothing.
	pub(crate) fn delete(&mut self) -> Result<()> {
		if !self.open {
			return Ok(());
		}
		self.open = false;
		let result = delete_on(self.fd, self.handle);
		sys::close(self.fd);
		// Forgotten even when the console refused: trying again from the next process would not fare better, and
		// the handle may by then be someone else's.
		leftovers::forget(self.handle);
		result
	}
}

impl Drop for Device {
	fn drop(&mut self) {
		let _ = self.delete();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn request_sizes_match_the_ioctl_numbers() {
		assert_eq!(ioctl_size(IOCTL_ADD), 0x18);
		assert_eq!(ioctl_size(IOCTL_INSERT_PAD), 0x18);
		assert_eq!(ioctl_size(IOCTL_DELETE), 0x10);
		assert_eq!(ioctl_size(IOCTL_OUTPUT), 8 + 12 * 8);
		assert_eq!(ioctl_size(IOCTL_INSERT_KEYBOARD), 0x10);
		assert_eq!(ioctl_size(IOCTL_INSERT_MOUSE), 0x10);
		assert_eq!(ioctl_size(IOCTL_INFO), 0x18);
	}

	#[test]
	fn ioctl_numbers_are_group_h() {
		for request in [
			IOCTL_ADD,
			IOCTL_INSERT_PAD,
			IOCTL_DELETE,
			IOCTL_OUTPUT,
			IOCTL_INSERT_KEYBOARD,
			IOCTL_INSERT_MOUSE,
			IOCTL_INFO,
		] {
			assert_eq!((request >> 8) & 0xFF, b'H' as u32);
		}
		// Direction: add and info are read/write, the rest only hand data to the kernel.
		assert_eq!(IOCTL_ADD >> 30, 0b11);
		assert_eq!(IOCTL_INFO >> 30, 0b11);
		assert_eq!(IOCTL_INSERT_PAD >> 30, 0b10);
		assert_eq!(IOCTL_DELETE >> 30, 0b10);
		assert_eq!(IOCTL_OUTPUT >> 30, 0b10);
	}

	#[test]
	fn request_field_offsets() {
		use std::mem::offset_of;
		assert_eq!(offset_of!(AddRequest, op), 0);
		assert_eq!(offset_of!(AddRequest, descriptor), 8);
		assert_eq!(offset_of!(AddRequest, handle_out), 0x10);
		assert_eq!(offset_of!(InsertPadRequest, handle), 0);
		assert_eq!(offset_of!(InsertPadRequest, state), 8);
		assert_eq!(offset_of!(InsertPadRequest, zero), 0x10);
		assert_eq!(offset_of!(DeleteRequest, op), 0);
		assert_eq!(offset_of!(DeleteRequest, handle), 8);
		assert_eq!(offset_of!(OutputRequest, fields), 8);
		assert_eq!(offset_of!(BlockRequest, block), 8);
		assert_eq!(offset_of!(InfoRequest, handle), 4);
		assert_eq!(offset_of!(InfoRequest, info), 0x10);
	}

	#[test]
	fn descriptors() {
		let pad = descriptor(DeviceKind::Pad, 0x1234_5678);
		assert_eq!(pad.len(), 0xA8);
		assert_eq!(pad[0], 3);
		assert_eq!(&pad[0x1C..0x20], &[0x78, 0x56, 0x34, 0x12]);
		assert_eq!(pad[0x20], 1);
		assert_eq!(pad.iter().filter(|&&b| b != 0).count(), 6);

		let keyboard = descriptor(DeviceKind::Keyboard, NO_USER);
		assert_eq!((keyboard[0], keyboard[0x20]), (2, 0x0A));
		assert_eq!(&keyboard[0x1C..0x20], &[0xFF; 4]);
		let mouse = descriptor(DeviceKind::Mouse, 1);
		assert_eq!((mouse[0], mouse[0x20]), (2, 0x0B));

		assert_eq!(
			(
				DeviceKind::Pad.op(),
				DeviceKind::Keyboard.op(),
				DeviceKind::Mouse.op()
			),
			(3, 1, 0)
		);
	}

	#[test]
	fn kernel_buffers_are_copied_byte_for_byte() {
		let words = [
			u64::from_ne_bytes([1, 2, 3, 4, 5, 6, 7, 8]),
			u64::from_ne_bytes([9, 10, 11, 12, 13, 14, 15, 16]),
		];
		let mut out = [0u8; 16];
		words_to_bytes(&words, &mut out);
		assert_eq!(out, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
		// A shorter destination takes the whole words that fit; a longer one keeps its tail.
		let mut short = [0xEEu8; 12];
		words_to_bytes(&words, &mut short);
		assert_eq!(short, [1, 2, 3, 4, 5, 6, 7, 8, 0xEE, 0xEE, 0xEE, 0xEE]);
		let mut long = [0xEEu8; 20];
		words_to_bytes(&words, &mut long);
		assert_eq!(&long[14..], &[15, 16, 0xEE, 0xEE, 0xEE, 0xEE]);
	}

	#[test]
	fn kind_names_round_trip() {
		for kind in [DeviceKind::Pad, DeviceKind::Keyboard, DeviceKind::Mouse] {
			assert_eq!(DeviceKind::from_name(kind.name()), Some(kind));
		}
		assert_eq!(DeviceKind::from_name("wheel"), None);
	}

	#[test]
	fn no_console_here() {
		if cfg!(not(target_os = "freebsd")) {
			assert_eq!(Device::add(DeviceKind::Pad, 1).unwrap_err(), Error::NotPs5);
			assert_eq!(delete_foreign(1).unwrap_err(), Error::NotPs5);
		}
	}
}
