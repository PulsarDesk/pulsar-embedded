//! The virtual keyboard and mouse (spec chapters 6 and 7).
//!
//! Two ways lead to the same devices:
//!
//! - **Raw** ([`VirtualKeyboard::open`], [`VirtualMouse::open`]): ioctls on `/dev/hid`, no Sony library, nothing
//!   that can hang. Layouts measured on firmware 13.00.
//! - **Library** ([`InputLibrary`]): `libSceKeyboard` / `libSceMouse`, measured on 13.60, but their `Init` calls have
//!   frozen a long-lived process for good. Opt-in and `unsafe`.
//!
//! What the console needs from the caller either way: wait [`SETTLE`] after opening before the first input (earlier
//! input is dropped), and keep a key or button down for at least [`MIN_HOLD`] (a 1 ms tap is not seen).

use std::ffi::c_void;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::hid::{self, Device, DeviceKind};
use crate::pad::PadUser;
use crate::{leftovers, sys};

/// The console drops what a device reports right after it was added (a key at 0 ms was lost, from 50 ms on none).
pub const SETTLE: Duration = Duration::from_millis(150);
/// A text typed on a fresh keyboard lost its first 0.6 to 0.8 s: wait this long before typing one.
pub const TEXT_SETTLE: Duration = Duration::from_secs(1);
/// A key or button released sooner than this after going down may never be seen.
pub const MIN_HOLD: Duration = Duration::from_millis(30);

/// The console's keyboard takes at most this many keys at once (modifiers not counted).
pub const MAX_KEYS: usize = 16;

/// Mouse button bits. Back and forward follow the HID order and were never measured.
pub mod mouse_button {
	pub const LEFT: u8 = 0x01;
	pub const RIGHT: u8 = 0x02;
	pub const MIDDLE: u8 = 0x04;
	pub const BACK: u8 = 0x08;
	pub const FORWARD: u8 = 0x10;
}

/// Block sizes of the raw path and data sizes of the library path.
pub const RAW_KEYBOARD_LEN: usize = 0x20;
pub const RAW_MOUSE_LEN: usize = 0x50;
pub const LIB_KEYBOARD_LEN: usize = 96;
pub const LIB_MOUSE_LEN: usize = 40;

/// One mouse report: movement since the last one, the buttons held now, wheel and tilt steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseReport {
	/// Right is positive.
	pub dx: i16,
	/// Down is positive.
	pub dy: i16,
	/// [`mouse_button`] bits.
	pub buttons: u8,
	/// Notches; up (away from the user) is positive.
	pub wheel: i8,
	/// Notches of the horizontal wheel; right is positive.
	pub tilt: i8,
}

/// Mouse input of any size, cut into reports by [`MouseInput::reports`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseInput {
	pub dx: i32,
	pub dy: i32,
	pub buttons: u8,
	pub wheel: i32,
	pub tilt: i32,
}

impl MouseInput {
	/// The reports that carry this input: usually one, more when a jump or a spin exceeds what one report holds.
	/// Always at least one, so a change of buttons alone goes out too.
	pub fn reports(self) -> impl Iterator<Item = MouseReport> {
		let mut left = Some(self);
		std::iter::from_fn(move || {
			let now = left?;
			let report = MouseReport {
				dx: now.dx.clamp(-32767, 32767) as i16,
				dy: now.dy.clamp(-32767, 32767) as i16,
				buttons: now.buttons,
				wheel: now.wheel.clamp(-127, 127) as i8,
				tilt: now.tilt.clamp(-127, 127) as i8,
			};
			let rest = MouseInput {
				dx: now.dx - report.dx as i32,
				dy: now.dy - report.dy as i32,
				buttons: now.buttons,
				wheel: now.wheel - report.wheel as i32,
				tilt: now.tilt - report.tilt as i32,
			};
			left =
				(rest.dx != 0 || rest.dy != 0 || rest.wheel != 0 || rest.tilt != 0).then_some(rest);
			Some(report)
		})
	}
}

/// The keys held on a keyboard: what [`VirtualKeyboard::set_keys`] wants after every change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyboardState {
	modifiers: u8,
	keys: [u16; MAX_KEYS],
	count: usize,
}

impl KeyboardState {
	pub const fn new() -> Self {
		Self {
			modifiers: 0,
			keys: [0; MAX_KEYS],
			count: 0,
		}
	}

	/// A key went down or came up. True if the state changed (a repeat, a release of a key that is not held and
	/// a 17th key change nothing).
	pub fn set(&mut self, key: crate::keymap::Key, down: bool) -> bool {
		match key {
			crate::keymap::Key::Modifier(bit) => {
				let before = self.modifiers;
				self.modifiers = if down { before | bit } else { before & !bit };
				self.modifiers != before
			}
			crate::keymap::Key::Usage(usage) => {
				let usage = usage as u16;
				let held = self.keys[..self.count].iter().position(|&k| k == usage);
				match (down, held) {
					(true, None) if self.count < MAX_KEYS && usage != 0 => {
						self.keys[self.count] = usage;
						self.count += 1;
						true
					}
					(false, Some(at)) => {
						self.keys.copy_within(at + 1..self.count, at);
						self.count -= 1;
						self.keys[self.count] = 0;
						true
					}
					_ => false,
				}
			}
		}
	}

	/// The modifier byte ([`crate::keymap::modifier`] bits).
	pub fn modifiers(&self) -> u8 {
		self.modifiers
	}

	/// The held keys as HID usages, oldest first.
	pub fn keys(&self) -> &[u16] {
		&self.keys[..self.count]
	}

	pub fn is_empty(&self) -> bool {
		self.modifiers == 0 && self.count == 0
	}

	/// Lets go of everything. True if anything was held.
	pub fn clear(&mut self) -> bool {
		let held = !self.is_empty();
		*self = Self::new();
		held
	}
}

/// Turns fractional amounts (sub-pixel motion, parts of a wheel notch) into whole steps, carrying the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Carry(f64);

impl Carry {
	/// Adds `amount` and takes out the whole steps. Values that are not finite are ignored.
	pub fn take(&mut self, amount: f64) -> i32 {
		if !amount.is_finite() {
			return 0;
		}
		let total = self.0 + amount;
		let whole = total.trunc().clamp(-1e9, 1e9);
		self.0 = total - whole;
		whole as i32
	}

	pub fn reset(&mut self) {
		self.0 = 0.0;
	}
}

/// The keyboard block of the raw path: modifiers @9, key count @0xB, connected @0xC, one usage byte per key from
/// 0x10. Returns how many keys went in (usages 0 and above 0xFF have no place, nor do keys past the 16th).
pub fn encode_keyboard_raw(
	modifiers: u8,
	usages: &[u16],
	out: &mut [u8; RAW_KEYBOARD_LEN],
) -> usize {
	out.fill(0);
	let mut count = 0;
	for &usage in usages {
		if count == MAX_KEYS {
			break;
		}
		if usage == 0 || usage > 0xFF {
			continue;
		}
		out[0x10 + count] = usage as u8;
		count += 1;
	}
	out[0x09] = modifiers;
	out[0x0B] = count as u8;
	out[0x0C] = 1;
	count
}

/// The mouse block of the raw path: 1 @0x10, dx @0x16, dy @0x18, buttons @0x1A, wheel @0x1B, tilt @0x1C, 4 @0x24.
pub fn encode_mouse_raw(report: &MouseReport, out: &mut [u8; RAW_MOUSE_LEN]) {
	out.fill(0);
	out[0x10] = 1;
	out[0x16..0x18].copy_from_slice(&report.dx.to_le_bytes());
	out[0x18..0x1A].copy_from_slice(&report.dy.to_le_bytes());
	out[0x1A] = report.buttons;
	out[0x1B] = report.wheel as u8;
	out[0x1C] = report.tilt as u8;
	out[0x24..0x28].copy_from_slice(&4u32.to_le_bytes());
}

/// The library's keyboard data: timestamp (µs) @0, key count @0x14, LEDs @0x18, modifiers @0x1C, kind 0 @0x20,
/// u16 usages from 0x22. Returns how many keys went in.
pub fn encode_keyboard_library(
	timestamp_us: u64,
	modifiers: u8,
	usages: &[u16],
	out: &mut [u8; LIB_KEYBOARD_LEN],
) -> usize {
	out.fill(0);
	out[..8].copy_from_slice(&timestamp_us.to_le_bytes());
	let mut count = 0;
	for &usage in usages {
		if count == MAX_KEYS {
			break;
		}
		if usage == 0 {
			continue;
		}
		out[0x22 + 2 * count..0x24 + 2 * count].copy_from_slice(&usage.to_le_bytes());
		count += 1;
	}
	out[0x14..0x18].copy_from_slice(&(count as u32).to_le_bytes());
	out[0x1C..0x20].copy_from_slice(&(modifiers as u32).to_le_bytes());
	count
}

/// The library's mouse data: timestamp (µs) @0, connected @8, buttons @0xC, x @0x10, y @0x14, wheel @0x18,
/// tilt @0x1C (i32 each).
pub fn encode_mouse_library(
	timestamp_us: u64,
	report: &MouseReport,
	out: &mut [u8; LIB_MOUSE_LEN],
) {
	out.fill(0);
	out[..8].copy_from_slice(&timestamp_us.to_le_bytes());
	out[8] = 1;
	out[0x0C..0x10].copy_from_slice(&(report.buttons as u32).to_le_bytes());
	out[0x10..0x14].copy_from_slice(&(report.dx as i32).to_le_bytes());
	out[0x14..0x18].copy_from_slice(&(report.dy as i32).to_le_bytes());
	out[0x18..0x1C].copy_from_slice(&(report.wheel as i32).to_le_bytes());
	out[0x1C..0x20].copy_from_slice(&(report.tilt as i32).to_le_bytes());
}

/// The parameter of the library's AddDevice: the user and a subtype of 0, 32 bytes.
pub fn library_add_param(user: u32) -> [u8; 32] {
	let mut param = [0u8; 32];
	param[..4].copy_from_slice(&user.to_le_bytes());
	param
}

type InitFn = unsafe extern "C" fn() -> i32;
type AddFn = unsafe extern "C" fn(*const c_void, *mut c_void) -> i32;
type DeleteFn = unsafe extern "C" fn(i32) -> i32;
type InsertFn = unsafe extern "C" fn(i32, *const c_void) -> i32;

/// One device family's calls in a Sony library.
#[derive(Clone, Copy, Debug)]
struct LibraryCalls {
	add: AddFn,
	delete: DeleteFn,
	insert: InsertFn,
	add_name: &'static str,
	insert_name: &'static str,
}

/// `libSceKeyboard` and `libSceMouse`, loaded and initialised **inside this process**.
///
/// This is the path that is measured on firmware 13.60, and the one that can end the process for good: see
/// [`InputLibrary::init_in_process`].
#[derive(Clone, Copy, Debug)]
pub struct InputLibrary {
	keyboard: Option<LibraryCalls>,
	mouse: Option<LibraryCalls>,
}

/// # Safety
///
/// `address` must be the address of a function with the signature `F` (a function pointer type).
unsafe fn as_fn<F: Copy>(address: usize) -> F {
	debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<usize>());
	// SAFETY: a function pointer and a usize have the same size and representation on the console.
	unsafe { std::mem::transmute_copy::<usize, F>(&address) }
}

fn load_family(
	module: Result<u32>,
	init: &'static str,
	add: &'static str,
	delete: &'static str,
	insert: &'static str,
) -> Result<LibraryCalls> {
	let module = module?;
	let init_at = sys::symbol(module, init)?;
	let calls = LibraryCalls {
		// SAFETY: the addresses are the library's exports of these names, whose signatures the spec gives.
		add: unsafe { as_fn(sys::symbol(module, add)?) },
		delete: unsafe { as_fn(sys::symbol(module, delete)?) },
		insert: unsafe { as_fn(sys::symbol(module, insert)?) },
		add_name: add,
		insert_name: insert,
	};
	// SAFETY: as above; Init takes no arguments.
	let rc = unsafe { as_fn::<InitFn>(init_at)() };
	if rc != 0 {
		return Err(Error::Sce {
			call: init,
			code: rc as u32,
		});
	}
	Ok(calls)
}

impl InputLibrary {
	/// Loads `libSceMouse`, `libSceKeyboard`, `libSceMbus` and `libScePad` from `/system/common/lib`, resolves the
	/// virtual-device calls and runs `sceMouseInit` and `sceKeyboardInit`.
	///
	/// A family whose library or Init fails is simply absent ([`has_keyboard`](Self::has_keyboard),
	/// [`has_mouse`](Self::has_mouse)); the error is returned only when both are.
	///
	/// # Safety
	///
	/// Not memory safety in the narrow sense, but nothing the caller can recover from:
	///
	/// - `sceMouseInit` / `sceKeyboardInit` call `sceMbusInit`, whose connect has no time limit. In ps5upload's
	///   long-lived helper (firmware 13.60) the call never returned, the **whole process stopped answering and could
	///   not be killed**, not even with SIGKILL; only a console restart clears that. On 13.00 `sceKeyboardInit`
	///   crashed a payload outright. ps5upload therefore runs these calls in a separate small process; this crate
	///   does not build one.
	/// - It worked there in a fresh process that had called `sceUserServiceInitialize` and loaded all four modules
	///   before any Init, which is the order used here. Why it hung elsewhere is not known.
	///
	/// So: try it in a throwaway payload first. Call it at most once, early, from a thread of its own (so a hang
	/// shows as a missing heartbeat, not a dead host), before other threads use Sony libraries and without swapped
	/// credentials. Prefer [`VirtualKeyboard::open`] / [`VirtualMouse::open`], which need none of this.
	pub unsafe fn init_in_process() -> Result<Self> {
		sys::user_service_init()?;
		let mouse_module = sys::module("libSceMouse.sprx");
		let keyboard_module = sys::module("libSceKeyboard.sprx");
		// Init binds sceMbusInit lazily; a missing libSceMbus is the leading suspect for the hang.
		sys::module("libSceMbus.sprx")?;
		let _ = sys::module("libScePad.sprx");
		let mouse = load_family(
			mouse_module,
			"sceMouseInit",
			"sceMouseVirtualDeviceAddDevice",
			"sceMouseVirtualDeviceDeleteDevice",
			"sceMouseVirtualDeviceInsertData",
		);
		let keyboard = load_family(
			keyboard_module,
			"sceKeyboardInit",
			"sceKeyboardVirtualDeviceAddDevice",
			"sceKeyboardVirtualDeviceDeleteDevice",
			"sceKeyboardVirtualDeviceInsertData",
		);
		match (keyboard, mouse) {
			(Err(e), Err(_)) => Err(e),
			(keyboard, mouse) => Ok(Self {
				keyboard: keyboard.ok(),
				mouse: mouse.ok(),
			}),
		}
	}

	pub fn has_keyboard(&self) -> bool {
		self.keyboard.is_some()
	}

	pub fn has_mouse(&self) -> bool {
		self.mouse.is_some()
	}
}

/// A device made through a Sony library.
#[derive(Debug)]
struct LibraryDevice {
	calls: LibraryCalls,
	handle: i32,
	open: bool,
}

impl LibraryDevice {
	fn add(calls: LibraryCalls, kind: DeviceKind, user: u32) -> Result<Self> {
		let param = library_add_param(user);
		// The kernel writes a 4-byte handle; the measured call was given 256 bytes, so it gets them here too.
		let mut out = [0u32; 64];
		out[0] = u32::MAX;
		// SAFETY: `add` is the library's AddDevice; both buffers outlive the call.
		let rc = unsafe { (calls.add)(param.as_ptr().cast(), out.as_mut_ptr().cast()) };
		let handle = out[0] as i32;
		if rc != 0 {
			return Err(Error::Sce {
				call: calls.add_name,
				code: rc as u32,
			});
		}
		if handle < 0 {
			return Err(Error::Sce {
				call: calls.add_name,
				code: u32::MAX,
			});
		}
		leftovers::record(kind, handle as u32);
		Ok(Self {
			calls,
			handle,
			open: true,
		})
	}

	fn insert(&self, data: &[u8]) -> Result<()> {
		if !self.open {
			return Err(Error::Invalid("the device was removed"));
		}
		// SAFETY: `insert` is the library's InsertData; `data` has the size it reads (fixed by the callers).
		let rc = unsafe { (self.calls.insert)(self.handle, data.as_ptr().cast()) };
		if rc != 0 {
			return Err(Error::Sce {
				call: self.calls.insert_name,
				code: rc as u32,
			});
		}
		Ok(())
	}

	fn delete(&mut self) -> Result<()> {
		if !self.open {
			return Ok(());
		}
		self.open = false;
		// SAFETY: `delete` is the library's DeleteDevice.
		let rc = unsafe { (self.calls.delete)(self.handle) };
		leftovers::forget(self.handle as u32);
		if rc != 0 {
			return Err(Error::Sce {
				call: "VirtualDeviceDeleteDevice",
				code: rc as u32,
			});
		}
		Ok(())
	}
}

impl Drop for LibraryDevice {
	fn drop(&mut self) {
		let _ = self.delete();
	}
}

#[derive(Debug)]
enum Backend {
	Raw(Device),
	Library(LibraryDevice),
}

impl Backend {
	fn handle(&self) -> u32 {
		match self {
			Self::Raw(device) => device.handle(),
			Self::Library(device) => device.handle as u32,
		}
	}

	fn delete(&mut self) -> Result<()> {
		match self {
			Self::Raw(device) => device.delete(),
			Self::Library(device) => device.delete(),
		}
	}
}

fn wait_until(ready: Instant) {
	let now = Instant::now();
	if now < ready {
		std::thread::sleep(ready - now);
	}
}

/// A keyboard the console believes is plugged in ("Keyboard connected"). Dropping it releases every key and
/// removes it.
#[derive(Debug)]
pub struct VirtualKeyboard {
	backend: Backend,
	opened: Instant,
}

impl VirtualKeyboard {
	/// Adds a keyboard for `user` with ioctls on `/dev/hid`: no Sony library is loaded or initialised.
	pub fn open(user: PadUser) -> Result<Self> {
		let device = Device::add(DeviceKind::Keyboard, user.resolve()?)?;
		Ok(Self {
			backend: Backend::Raw(device),
			opened: Instant::now(),
		})
	}

	/// Adds a keyboard for `user` through `libSceKeyboard` (see [`InputLibrary`] for why that is a last resort).
	pub fn open_with_library(library: &InputLibrary, user: PadUser) -> Result<Self> {
		let calls = library.keyboard.ok_or(Error::Unresolved {
			symbol: "sceKeyboardVirtualDeviceAddDevice",
		})?;
		let device = LibraryDevice::add(calls, DeviceKind::Keyboard, user.resolve()?)?;
		Ok(Self {
			backend: Backend::Library(device),
			opened: Instant::now(),
		})
	}

	/// The handle the console gave the device.
	pub fn handle(&self) -> u32 {
		self.backend.handle()
	}

	/// The device's id on the system bus ([`crate::seat::Mbus`]).
	pub fn bus_id(&self) -> u64 {
		crate::seat::keyboard_bus_id(self.handle())
	}

	/// Whether [`SETTLE`] has passed since the keyboard was added. Keys sent earlier may be lost.
	pub fn settled(&self) -> bool {
		self.opened.elapsed() >= SETTLE
	}

	/// Sleeps until the keyboard takes input.
	pub fn wait_settled(&self) {
		wait_until(self.opened + SETTLE);
	}

	/// The keyboard's whole state: the held keys as HID usages (keyboard page; at most [`MAX_KEYS`], the rest is
	/// dropped) and the modifier byte ([`crate::keymap::modifier`]). It stays in effect until the next call.
	pub fn set_keys(&mut self, usages: &[u16], modifiers: u8) -> Result<()> {
		match &self.backend {
			Backend::Raw(device) => {
				let mut block = [0u8; RAW_KEYBOARD_LEN];
				encode_keyboard_raw(modifiers, usages, &mut block);
				device.insert_block(hid::IOCTL_INSERT_KEYBOARD, &block, "ioctl(insert keyboard)")
			}
			Backend::Library(device) => {
				let mut data = [0u8; LIB_KEYBOARD_LEN];
				encode_keyboard_library(sys::monotonic_micros(), modifiers, usages, &mut data);
				device.insert(&data)
			}
		}
	}

	/// Lets go of every key.
	pub fn release_all(&mut self) -> Result<()> {
		self.set_keys(&[], 0)
	}

	/// Releases every key and removes the keyboard, reporting what the console said.
	pub fn close(mut self) -> Result<()> {
		let released = self.release_all();
		let removed = self.backend.delete();
		released.and(removed)
	}
}

impl Drop for VirtualKeyboard {
	fn drop(&mut self) {
		let _ = self.release_all();
	}
}

/// A mouse the console believes is plugged in ("Mouse connected"). Relative only: the console has no absolute
/// pointer. Dropping it releases every button and removes it.
#[derive(Debug)]
pub struct VirtualMouse {
	backend: Backend,
	opened: Instant,
	buttons: u8,
}

impl VirtualMouse {
	/// Adds a mouse for `user` with ioctls on `/dev/hid`: no Sony library is loaded or initialised.
	pub fn open(user: PadUser) -> Result<Self> {
		let device = Device::add(DeviceKind::Mouse, user.resolve()?)?;
		Ok(Self {
			backend: Backend::Raw(device),
			opened: Instant::now(),
			buttons: 0,
		})
	}

	/// Adds a mouse for `user` through `libSceMouse` (see [`InputLibrary`] for why that is a last resort).
	pub fn open_with_library(library: &InputLibrary, user: PadUser) -> Result<Self> {
		let calls = library.mouse.ok_or(Error::Unresolved {
			symbol: "sceMouseVirtualDeviceAddDevice",
		})?;
		let device = LibraryDevice::add(calls, DeviceKind::Mouse, user.resolve()?)?;
		Ok(Self {
			backend: Backend::Library(device),
			opened: Instant::now(),
			buttons: 0,
		})
	}

	/// The handle the console gave the device.
	pub fn handle(&self) -> u32 {
		self.backend.handle()
	}

	/// The device's id on the system bus ([`crate::seat::Mbus`]).
	pub fn bus_id(&self) -> u64 {
		crate::seat::mouse_bus_id(self.handle())
	}

	/// Whether [`SETTLE`] has passed since the mouse was added. Reports sent earlier may be lost.
	pub fn settled(&self) -> bool {
		self.opened.elapsed() >= SETTLE
	}

	/// Sleeps until the mouse takes input.
	pub fn wait_settled(&self) {
		wait_until(self.opened + SETTLE);
	}

	/// The buttons held now ([`mouse_button`] bits).
	pub fn buttons(&self) -> u8 {
		self.buttons
	}

	/// One report, exactly as given (its buttons become the held ones).
	pub fn send(&mut self, report: &MouseReport) -> Result<()> {
		self.buttons = report.buttons;
		match &self.backend {
			Backend::Raw(device) => {
				let mut block = [0u8; RAW_MOUSE_LEN];
				encode_mouse_raw(report, &mut block);
				device.insert_block(hid::IOCTL_INSERT_MOUSE, &block, "ioctl(insert mouse)")
			}
			Backend::Library(device) => {
				let mut data = [0u8; LIB_MOUSE_LEN];
				encode_mouse_library(sys::monotonic_micros(), report, &mut data);
				device.insert(&data)
			}
		}
	}

	/// Input of any size, in as many reports as it takes.
	pub fn input(&mut self, input: &MouseInput) -> Result<()> {
		for report in input.reports() {
			self.send(&report)?;
		}
		Ok(())
	}

	/// Moves the pointer: right and down are positive. The held buttons stay held.
	pub fn move_rel(&mut self, dx: i32, dy: i32) -> Result<()> {
		self.input(&MouseInput {
			dx,
			dy,
			buttons: self.buttons,
			wheel: 0,
			tilt: 0,
		})
	}

	/// Sets the held buttons ([`mouse_button`] bits).
	pub fn set_buttons(&mut self, buttons: u8) -> Result<()> {
		self.input(&MouseInput {
			dx: 0,
			dy: 0,
			buttons,
			wheel: 0,
			tilt: 0,
		})
	}

	/// Turns the wheel by `notches`; up (away from the user) is positive.
	pub fn wheel(&mut self, notches: i32) -> Result<()> {
		self.input(&MouseInput {
			dx: 0,
			dy: 0,
			buttons: self.buttons,
			wheel: notches,
			tilt: 0,
		})
	}

	/// Tilts the wheel (horizontal scroll) by `notches`; right is positive.
	pub fn tilt(&mut self, notches: i32) -> Result<()> {
		self.input(&MouseInput {
			dx: 0,
			dy: 0,
			buttons: self.buttons,
			wheel: 0,
			tilt: notches,
		})
	}

	/// Releases every button and removes the mouse, reporting what the console said.
	pub fn close(mut self) -> Result<()> {
		let released = self.set_buttons(0);
		let removed = self.backend.delete();
		released.and(removed)
	}
}

impl Drop for VirtualMouse {
	fn drop(&mut self) {
		let _ = self.set_buttons(0);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::keymap::{modifier, Key};

	#[test]
	fn raw_keyboard_block() {
		let mut block = [0xEEu8; RAW_KEYBOARD_LEN];
		let count = encode_keyboard_raw(
			modifier::LEFT_SHIFT | modifier::RIGHT_GUI,
			&[0x04, 0x4F, 0x28],
			&mut block,
		);
		assert_eq!(count, 3);
		assert_eq!(block.len(), 0x20);
		assert!(block[..0x09].iter().all(|&b| b == 0));
		assert_eq!(block[0x09], 0x82);
		assert_eq!(block[0x0A], 0, "LEDs");
		assert_eq!(block[0x0B], 3);
		assert_eq!(block[0x0C], 1, "connected");
		assert_eq!(&block[0x0D..0x10], &[0; 3]);
		assert_eq!(&block[0x10..0x13], &[0x04, 0x4F, 0x28]);
		assert!(block[0x13..].iter().all(|&b| b == 0));
	}

	#[test]
	fn raw_keyboard_released() {
		let mut block = [0xEEu8; RAW_KEYBOARD_LEN];
		assert_eq!(encode_keyboard_raw(0, &[], &mut block), 0);
		let mut expected = [0u8; RAW_KEYBOARD_LEN];
		expected[0x0C] = 1;
		assert_eq!(block, expected);
	}

	#[test]
	fn raw_keyboard_takes_sixteen_one_byte_keys() {
		let keys: Vec<u16> = (4..40).collect();
		let mut block = [0u8; RAW_KEYBOARD_LEN];
		assert_eq!(encode_keyboard_raw(0, &keys, &mut block), 16);
		assert_eq!(block[0x0B], 16);
		assert_eq!(block[0x10], 4);
		assert_eq!(block[0x1F], 19);
		// Usages that do not fit a byte, and the "no key" usage, are skipped without leaving a gap.
		assert_eq!(encode_keyboard_raw(0, &[0, 0x1234, 0x05], &mut block), 1);
		assert_eq!((block[0x0B], block[0x10], block[0x11]), (1, 0x05, 0));
	}

	#[test]
	fn raw_mouse_block() {
		let mut block = [0xEEu8; RAW_MOUSE_LEN];
		let report = MouseReport {
			dx: 300,
			dy: -200,
			buttons: 0x05,
			wheel: -1,
			tilt: 2,
		};
		encode_mouse_raw(&report, &mut block);
		assert_eq!(block.len(), 0x50);
		let mut expected = [0u8; RAW_MOUSE_LEN];
		expected[0x10] = 1;
		expected[0x16..0x18].copy_from_slice(&300i16.to_le_bytes());
		expected[0x18..0x1A].copy_from_slice(&(-200i16).to_le_bytes());
		expected[0x1A] = 0x05;
		expected[0x1B] = 0xFF;
		expected[0x1C] = 2;
		expected[0x24] = 4;
		assert_eq!(block, expected);
	}

	#[test]
	fn library_keyboard_data() {
		let mut data = [0xEEu8; LIB_KEYBOARD_LEN];
		// "hello": the usages the reference's reader saw.
		let count = encode_keyboard_library(
			0x0102_0304_0506_0708,
			modifier::LEFT_CTRL,
			&[11, 8, 15, 18],
			&mut data,
		);
		assert_eq!(count, 4);
		assert_eq!(data.len(), 96);
		assert_eq!(&data[..8], &0x0102_0304_0506_0708u64.to_le_bytes());
		assert!(data[8..0x14].iter().all(|&b| b == 0));
		assert_eq!(u32::from_le_bytes(data[0x14..0x18].try_into().unwrap()), 4);
		assert_eq!(
			u32::from_le_bytes(data[0x18..0x1C].try_into().unwrap()),
			0,
			"LEDs"
		);
		assert_eq!(u32::from_le_bytes(data[0x1C..0x20].try_into().unwrap()), 1);
		assert_eq!(&data[0x20..0x22], &[0, 0], "kind");
		assert_eq!(&data[0x22..0x2A], &[11, 0, 8, 0, 15, 0, 18, 0]);
		assert!(data[0x2A..].iter().all(|&b| b == 0));
		// 16 keys end exactly where the data ends.
		let keys: Vec<u16> = (4..30).collect();
		assert_eq!(encode_keyboard_library(0, 0, &keys, &mut data), 16);
		assert_eq!(0x22 + 2 * MAX_KEYS, 0x42);
		assert_eq!(&data[0x40..0x42], &19u16.to_le_bytes());
	}

	#[test]
	fn library_mouse_data() {
		let mut data = [0xEEu8; LIB_MOUSE_LEN];
		let report = MouseReport {
			dx: -3,
			dy: 7,
			buttons: 0x03,
			wheel: 1,
			tilt: -1,
		};
		encode_mouse_library(1_000_000, &report, &mut data);
		assert_eq!(data.len(), 40);
		assert_eq!(&data[..8], &1_000_000u64.to_le_bytes());
		assert_eq!(data[8], 1, "connected");
		assert_eq!(&data[9..0x0C], &[0; 3]);
		assert_eq!(u32::from_le_bytes(data[0x0C..0x10].try_into().unwrap()), 3);
		assert_eq!(i32::from_le_bytes(data[0x10..0x14].try_into().unwrap()), -3);
		assert_eq!(i32::from_le_bytes(data[0x14..0x18].try_into().unwrap()), 7);
		assert_eq!(i32::from_le_bytes(data[0x18..0x1C].try_into().unwrap()), 1);
		assert_eq!(i32::from_le_bytes(data[0x1C..0x20].try_into().unwrap()), -1);
		assert!(data[0x20..].iter().all(|&b| b == 0));
	}

	#[test]
	fn library_add_parameter() {
		let param = library_add_param(0x1A2B_3C4D);
		assert_eq!(&param[..4], &[0x4D, 0x3C, 0x2B, 0x1A]);
		assert!(
			param[4..].iter().all(|&b| b == 0),
			"subtype 0, the rest zero"
		);
	}

	#[test]
	fn one_report_for_ordinary_input() {
		let input = MouseInput {
			dx: 5,
			dy: -5,
			buttons: 1,
			wheel: 1,
			tilt: 0,
		};
		let reports: Vec<_> = input.reports().collect();
		assert_eq!(
			reports,
			[MouseReport {
				dx: 5,
				dy: -5,
				buttons: 1,
				wheel: 1,
				tilt: 0
			}]
		);
		// A change of buttons alone still goes out.
		let click: Vec<_> = MouseInput {
			buttons: 2,
			..Default::default()
		}
		.reports()
		.collect();
		assert_eq!(
			click,
			[MouseReport {
				buttons: 2,
				..Default::default()
			}]
		);
	}

	#[test]
	fn a_large_jump_is_split_not_wrapped() {
		let input = MouseInput {
			dx: 70_000,
			dy: -40_000,
			buttons: 4,
			wheel: 300,
			tilt: -1,
		};
		let reports: Vec<_> = input.reports().collect();
		assert_eq!(reports.len(), 3);
		assert_eq!(reports.iter().map(|r| r.dx as i32).sum::<i32>(), 70_000);
		assert_eq!(reports.iter().map(|r| r.dy as i32).sum::<i32>(), -40_000);
		assert_eq!(reports.iter().map(|r| r.wheel as i32).sum::<i32>(), 300);
		assert_eq!(reports.iter().map(|r| r.tilt as i32).sum::<i32>(), -1);
		assert!(reports.iter().all(|r| r.buttons == 4));
		assert_eq!(
			reports[0],
			MouseReport {
				dx: 32767,
				dy: -32767,
				buttons: 4,
				wheel: 127,
				tilt: -1
			}
		);
	}

	#[test]
	fn keyboard_state_tracks_held_keys() {
		let mut keys = KeyboardState::new();
		assert!(keys.is_empty());
		assert!(keys.set(Key::Usage(0x04), true));
		assert!(
			!keys.set(Key::Usage(0x04), true),
			"a repeat changes nothing"
		);
		assert!(keys.set(Key::Usage(0x05), true));
		assert!(keys.set(Key::Modifier(modifier::LEFT_SHIFT), true));
		assert!(!keys.set(Key::Modifier(modifier::LEFT_SHIFT), true));
		assert_eq!(keys.keys(), &[0x04, 0x05]);
		assert_eq!(keys.modifiers(), 0x02);
		assert!(keys.set(Key::Usage(0x04), false));
		assert!(!keys.set(Key::Usage(0x04), false), "a key that is not held");
		assert_eq!(keys.keys(), &[0x05]);
		assert!(keys.set(Key::Modifier(modifier::LEFT_SHIFT), false));
		assert!(keys.clear());
		assert!(!keys.clear());
		assert!(keys.is_empty());
	}

	#[test]
	fn keyboard_state_holds_sixteen_keys() {
		let mut keys = KeyboardState::new();
		for usage in 4..20u8 {
			assert!(keys.set(Key::Usage(usage), true));
		}
		assert!(
			!keys.set(Key::Usage(0x30), true),
			"the 17th key has no place"
		);
		assert_eq!(keys.keys().len(), MAX_KEYS);
		assert!(keys.set(Key::Usage(4), false));
		assert!(keys.set(Key::Usage(0x30), true));
		assert_eq!(keys.keys().first(), Some(&5));
		assert_eq!(keys.keys().last(), Some(&0x30));
	}

	#[test]
	fn carry_keeps_fractions() {
		let mut carry = Carry::default();
		assert_eq!(carry.take(0.4), 0);
		assert_eq!(carry.take(0.4), 0);
		assert_eq!(carry.take(0.4), 1);
		assert_eq!(carry.take(-1.5), -1);
		assert_eq!(carry.take(2.9), 2);
		assert_eq!(carry.take(f64::NAN), 0);
		assert_eq!(carry.take(f64::INFINITY), 0);
		carry.reset();
		assert_eq!(carry.take(0.99), 0);
	}

	#[test]
	fn timing_constants() {
		assert_eq!(SETTLE, Duration::from_millis(150));
		assert_eq!(MIN_HOLD, Duration::from_millis(30));
	}

	#[test]
	fn no_console_here() {
		if cfg!(not(target_os = "freebsd")) {
			assert_eq!(
				VirtualKeyboard::open(PadUser::Ask).unwrap_err(),
				Error::NotPs5
			);
			assert_eq!(
				VirtualMouse::open(PadUser::Id(7)).unwrap_err(),
				Error::NotPs5
			);
			// SAFETY: on this OS the call only reports that there is no console.
			assert_eq!(
				unsafe { InputLibrary::init_in_process() }.unwrap_err(),
				Error::NotPs5
			);
		}
	}
}
