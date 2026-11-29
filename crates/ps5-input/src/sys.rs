//! Every call into the console lives here, and nowhere else.
//!
//! On the PS5 (`target_os = "freebsd"`) these are libc, the payload SDK's `kernel_dynlib_*` helpers (they come with
//! its `crt1.o`), `sceKernelLoadStartModule` (libkernel) and the user service (`-lSceUserService`, which the final
//! link of the payload has to carry). On every other OS each function answers [`Error::NotPs5`], so the rest of the
//! crate compiles and its pure parts are tested on the build host.

use std::ffi::c_void;

use crate::error::{Error, Result};

/// A file descriptor of `/dev/hid`.
pub(crate) type Fd = i32;

/// Sony's "already initialised" from `sceUserServiceInitialize`.
#[cfg_attr(not(target_os = "freebsd"), allow(dead_code))]
const USER_SERVICE_ALREADY_UP: u32 = 0x8096_0003;

/// How many entries the login list call gets room for (the console fills at most 4; the rest stays -1).
pub(crate) const LOGIN_SLOTS: usize = 16;

#[cfg(target_os = "freebsd")]
mod imp {
	use std::ffi::{c_char, c_int, CStr, CString};
	use std::ptr;
	use std::sync::Mutex;

	use super::*;

	#[link(name = "SceUserService")]
	extern "C" {
		fn sceUserServiceInitialize(params: *const c_void) -> c_int;
		fn sceUserServiceGetForegroundUser(user: *mut i32) -> c_int;
		fn sceUserServiceGetLoginUserIdList(list: *mut i32) -> c_int;
		fn sceUserServiceGetUserName(user: i32, name: *mut c_char, size: usize) -> c_int;
	}

	extern "C" {
		fn sceKernelLoadStartModule(
			path: *const c_char,
			args: usize,
			argp: *const c_void,
			flags: u32,
			option: *const c_void,
			result: *mut c_int,
		) -> c_int;
		// The payload SDK's crt1.o: they read the kernel's dynlib tables, so they also find what
		// sceKernelDlsym refuses (0x80020003).
		fn kernel_dynlib_handle(pid: i32, basename: *const c_char, handle: *mut u32) -> c_int;
		fn kernel_dynlib_dlsym(pid: i32, handle: u32, symbol: *const c_char) -> isize;
		fn kernel_dynlib_resolve(pid: i32, handle: u32, nid: *const c_char) -> isize;
	}

	fn errno() -> i32 {
		std::io::Error::last_os_error()
			.raw_os_error()
			.unwrap_or(libc::EIO)
	}

	pub(crate) fn open_hid() -> Result<Fd> {
		// Read-only is enough: the device is driven with ioctls.
		let fd = unsafe { libc::open(c"/dev/hid".as_ptr(), libc::O_RDONLY) };
		if fd < 0 {
			return Err(Error::Os {
				call: "open(/dev/hid)",
				errno: errno(),
			});
		}
		Ok(fd)
	}

	pub(crate) unsafe fn ioctl(
		fd: Fd,
		request: u32,
		arg: *mut c_void,
		call: &'static str,
	) -> Result<()> {
		// SAFETY: the caller guarantees `arg` is the request struct this number encodes.
		let rc = unsafe { libc::ioctl(fd, request as libc::c_ulong, arg) };
		if rc != 0 {
			return Err(Error::Os {
				call,
				errno: errno(),
			});
		}
		Ok(())
	}

	pub(crate) fn close(fd: Fd) {
		unsafe { libc::close(fd) };
	}

	fn clock(id: libc::clockid_t) -> libc::timespec {
		let mut ts = libc::timespec {
			tv_sec: 0,
			tv_nsec: 0,
		};
		unsafe { libc::clock_gettime(id, &mut ts) };
		ts
	}

	pub(crate) fn monotonic_micros() -> u64 {
		let ts = clock(libc::CLOCK_MONOTONIC);
		ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000
	}

	pub(crate) fn boot_epoch_secs() -> Result<i64> {
		Ok(clock(libc::CLOCK_REALTIME).tv_sec as i64 - clock(libc::CLOCK_MONOTONIC).tv_sec as i64)
	}

	/// Initialised once and never terminated: another thread may be inside a call.
	static USER_SERVICE: Mutex<bool> = Mutex::new(false);

	pub(crate) fn user_service_init() -> Result<()> {
		let mut up = USER_SERVICE.lock().unwrap_or_else(|e| e.into_inner());
		if !*up {
			let rc = unsafe { sceUserServiceInitialize(ptr::null()) } as u32;
			if rc != 0 && rc != USER_SERVICE_ALREADY_UP {
				return Err(Error::Sce {
					call: "sceUserServiceInitialize",
					code: rc,
				});
			}
			*up = true;
		}
		Ok(())
	}

	pub(crate) fn foreground_user() -> Result<u32> {
		user_service_init()?;
		let mut user: i32 = -1;
		let rc = unsafe { sceUserServiceGetForegroundUser(&mut user) };
		if rc != 0 {
			return Err(Error::Sce {
				call: "sceUserServiceGetForegroundUser",
				code: rc as u32,
			});
		}
		Ok(user as u32)
	}

	pub(crate) fn login_users() -> Result<[i32; LOGIN_SLOTS]> {
		user_service_init()?;
		let mut list = [-1i32; LOGIN_SLOTS];
		let rc = unsafe { sceUserServiceGetLoginUserIdList(list.as_mut_ptr()) };
		if rc != 0 {
			return Err(Error::Sce {
				call: "sceUserServiceGetLoginUserIdList",
				code: rc as u32,
			});
		}
		Ok(list)
	}

	pub(crate) fn user_name(user: u32) -> Result<String> {
		user_service_init()?;
		let mut name = [0 as c_char; 64];
		let rc =
			unsafe { sceUserServiceGetUserName(user as i32, name.as_mut_ptr(), name.len() - 1) };
		if rc != 0 {
			return Err(Error::Sce {
				call: "sceUserServiceGetUserName",
				code: rc as u32,
			});
		}
		// The last byte was never offered to the call, so the text always ends.
		Ok(unsafe { CStr::from_ptr(name.as_ptr()) }
			.to_string_lossy()
			.into_owned())
	}

	pub(crate) fn module(file: &'static str) -> Result<u32> {
		let pid = unsafe { libc::getpid() };
		let name = CString::new(file).map_err(|_| Error::Invalid("module name"))?;
		let mut handle = 0u32;
		if unsafe { kernel_dynlib_handle(pid, name.as_ptr(), &mut handle) } == 0 {
			return Ok(handle);
		}
		let path = CString::new(format!("/system/common/lib/{file}"))
			.map_err(|_| Error::Invalid("module name"))?;
		let mut start: c_int = 0;
		let rc = unsafe {
			sceKernelLoadStartModule(path.as_ptr(), 0, ptr::null(), 0, ptr::null(), &mut start)
		};
		if rc <= 0 {
			return Err(Error::Sce {
				call: "sceKernelLoadStartModule",
				code: rc as u32,
			});
		}
		Ok(rc as u32)
	}

	/// A failed lookup is 0 or a small number, and calling that ends the process.
	fn checked(address: isize, symbol: &'static str) -> Result<usize> {
		if address <= 0x10000 || address as u64 >= 0x0000_8000_0000_0000 {
			return Err(Error::Unresolved { symbol });
		}
		Ok(address as usize)
	}

	pub(crate) fn symbol(module: u32, name: &'static str) -> Result<usize> {
		let text = CString::new(name).map_err(|_| Error::Invalid("symbol name"))?;
		let pid = unsafe { libc::getpid() };
		checked(
			unsafe { kernel_dynlib_dlsym(pid, module, text.as_ptr()) },
			name,
		)
	}

	pub(crate) fn symbol_by_nid(
		module: u32,
		nid: &'static str,
		name: &'static str,
	) -> Result<usize> {
		let text = CString::new(nid).map_err(|_| Error::Invalid("nid"))?;
		let pid = unsafe { libc::getpid() };
		checked(
			unsafe { kernel_dynlib_resolve(pid, module, text.as_ptr()) },
			name,
		)
	}
}

#[cfg(not(target_os = "freebsd"))]
#[allow(dead_code)]
mod imp {
	use super::*;

	pub(crate) fn open_hid() -> Result<Fd> {
		Err(Error::NotPs5)
	}

	pub(crate) unsafe fn ioctl(
		_fd: Fd,
		_request: u32,
		_arg: *mut c_void,
		_call: &'static str,
	) -> Result<()> {
		Err(Error::NotPs5)
	}

	pub(crate) fn close(_fd: Fd) {}

	pub(crate) fn monotonic_micros() -> u64 {
		0
	}

	pub(crate) fn boot_epoch_secs() -> Result<i64> {
		Err(Error::NotPs5)
	}

	pub(crate) fn user_service_init() -> Result<()> {
		Err(Error::NotPs5)
	}

	pub(crate) fn foreground_user() -> Result<u32> {
		Err(Error::NotPs5)
	}

	pub(crate) fn login_users() -> Result<[i32; LOGIN_SLOTS]> {
		Err(Error::NotPs5)
	}

	pub(crate) fn user_name(_user: u32) -> Result<String> {
		Err(Error::NotPs5)
	}

	pub(crate) fn module(_file: &'static str) -> Result<u32> {
		Err(Error::NotPs5)
	}

	pub(crate) fn symbol(_module: u32, _name: &'static str) -> Result<usize> {
		Err(Error::NotPs5)
	}

	pub(crate) fn symbol_by_nid(
		_module: u32,
		_nid: &'static str,
		_name: &'static str,
	) -> Result<usize> {
		Err(Error::NotPs5)
	}
}

pub(crate) use imp::*;
