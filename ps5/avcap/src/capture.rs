//! A capture session on the console (docs/spec/avcap2.md).

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::record::{self, out_mode, Codec, Size, VideoConfig, RECORD_CAPACITY};
use crate::timing::{self, Timing};

extern "C" {
	fn kernel_get_fw_version() -> u32;
	fn kernel_dynlib_handle(pid: i32, name: *const c_char, handle: *mut u32) -> c_int;
	fn kernel_dynlib_dlsym(pid: i32, handle: u32, sym: *const c_char) -> isize;
	fn kernel_dynlib_resolve(pid: i32, handle: u32, nid: *const c_char) -> isize;
	fn sceKernelGetTscFrequency() -> u64;
	fn getpid() -> c_int;
}

const AGAIN: c_int = 0x8195_0002u32 as c_int;
const NOT_ACTIVE: c_int = 0x8195_0008u32 as c_int;

/// Why a capture call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
	/// This firmware's record is not implemented.
	Firmware(u32),
	/// A system library or one of its calls is missing.
	Missing(String),
	/// Another capture holds the resource (Remote Play, a second host).
	Busy,
	/// The console refused the resource, took it away, or did not answer.
	NotGranted(String),
	/// A PS VR session is active.
	Vr,
	/// The output cannot hold a capture of this size now (4K and 1440p need a 60 Hz output of that class).
	Size,
	/// A call returned an error: (step, code).
	Call(&'static str, i32),
	/// The console took the capture away (a title started or ended, the output changed).
	Revoked,
}

impl std::fmt::Display for CaptureError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			CaptureError::Firmware(v) => write!(f, "capture is not implemented for firmware {v:#x}"),
			CaptureError::Missing(what) => write!(f, "missing on this console: {what}"),
			CaptureError::Busy => write!(f, "the capture is in use by something else"),
			CaptureError::NotGranted(why) => write!(f, "the console did not grant the capture: {why}"),
			CaptureError::Vr => write!(f, "a PS VR session is active"),
			CaptureError::Size => write!(f, "the console's output cannot hold a capture of this size now"),
			CaptureError::Call(step, code) => write!(f, "{step} failed with {:#x}", *code as u32),
			CaptureError::Revoked => write!(f, "the console took the capture away"),
		}
	}
}

impl std::error::Error for CaptureError {}

static LOGGER: OnceLock<fn(&str)> = OnceLock::new();

/// Where the crate's log lines go (once per process).
pub fn set_logger(f: fn(&str)) {
	let _ = LOGGER.set(f);
}

macro_rules! log {
	($($arg:tt)*) => {
		if let Some(f) = LOGGER.get() {
			f(&format!($($arg)*));
		}
	};
}

type Handle = isize;
type HandleFn = unsafe extern "C" fn(Handle) -> c_int;
type ReadFn = unsafe extern "C" fn(Handle, *mut c_void, usize, *mut c_void, u32) -> c_int;
type EventFn = unsafe extern "C" fn(c_int, c_int, *const u8) -> c_int;

/// Every call the crate makes, resolved once per process (symbol lookups are not thread-safe).
struct Api {
	init: unsafe extern "C" fn() -> c_int,
	terminate: unsafe extern "C" fn() -> c_int,
	out_mode: unsafe extern "C" fn(*mut c_int) -> c_int,
	open_video: unsafe extern "C" fn(*mut Handle, *const c_void, u8) -> c_int,
	start: HandleFn,
	stop: HandleFn,
	close: HandleFn,
	headers: unsafe extern "C" fn(Handle, *mut c_void) -> c_int,
	read: ReadFn,
	read2: Option<ReadFn>,
	request_keyframe: Option<HandleFn>,
	set_invalid_frame: Option<unsafe extern "C" fn(Handle, u32) -> c_int>,
	set_bitrate: Option<unsafe extern "C" fn(Handle, *const c_void) -> c_int>,
	open_audio: Option<unsafe extern "C" fn(*mut Handle, *const c_void, u8) -> c_int>,
	read_audio: Option<ReadFn>,
	/// The controller haptics channel: `OpenHaptic(h**, cfg 0x18, u8)` and `ReadHaptic(h, buffer, header 0x18,
	/// flags)` — no capacity argument, unlike ReadAudio (docs/spec/avcap2.md, "Haptics").
	open_haptic: Option<unsafe extern "C" fn(*mut Handle, *const c_void, u8) -> c_int>,
	read_haptic: Option<unsafe extern "C" fn(Handle, *mut c_void, *mut c_void, u32) -> c_int>,
	/// The controller speaker channel: `OpenPadSpk(h**, cfg 0x18, u8)` and `ReadPadSpk(h, dst, cap, header 0x20,
	/// flags)` — from a disassembly only (ProsperoSunshine `avcap2-exports.md`), never measured.
	open_padspk: Option<unsafe extern "C" fn(*mut Handle, *const c_void, u8) -> c_int>,
	read_padspk: Option<ReadFn>,
	reserve_memory: Option<unsafe extern "C" fn(*const c_void, *mut c_void, *mut c_void) -> c_int>,
	free_memory: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
	ra_register: unsafe extern "C" fn(c_int, EventFn, *mut c_void) -> c_int,
	ra_unregister: unsafe extern "C" fn(c_int) -> c_int,
	ra_request: unsafe extern "C" fn(c_int, *const c_char, *mut c_void, c_int) -> c_int,
	ra_list: unsafe extern "C" fn(*mut i32) -> c_int,
	tsc_hz: u64,
	firmware: u32,
}

static API: OnceLock<Api> = OnceLock::new();

unsafe fn module_handle(name: &str) -> u32 {
	let c = CString::new(name).unwrap();
	let mut h = 0u32;
	if kernel_dynlib_handle(-1, c.as_ptr(), &mut h) == 0 {
		h
	} else {
		0
	}
}

unsafe fn sym(handle: u32, name: &str) -> isize {
	let c = CString::new(name).unwrap();
	kernel_dynlib_dlsym(-1, handle, c.as_ptr())
}

unsafe fn nid(handle: u32, nid: &str) -> isize {
	let c = CString::new(nid).unwrap();
	kernel_dynlib_resolve(-1, handle, c.as_ptr())
}

unsafe fn load_api() -> Result<Api, CaptureError> {
	let firmware = kernel_get_fw_version();
	if record::record_shift(firmware).is_none() {
		return Err(CaptureError::Firmware(firmware));
	}
	type LoadFn = unsafe extern "C" fn(*const c_char, usize, *const c_void, u32, *const c_void, *mut c_int) -> c_int;
	let mut load: Option<LoadFn> = None;
	for kernel in ["libkernel_web.sprx", "libkernel_sys.sprx", "libkernel.sprx"] {
		let h = module_handle(kernel);
		if h != 0 {
			let p = sym(h, "sceKernelLoadStartModule");
			if p != 0 {
				load = Some(std::mem::transmute::<isize, LoadFn>(p));
				break;
			}
		}
	}
	let load = load.ok_or_else(|| CaptureError::Missing("sceKernelLoadStartModule".into()))?;
	let module = |name: &str| -> Result<u32, CaptureError> {
		let mut h = module_handle(name);
		if h == 0 {
			let path = CString::new(format!("/system/common/lib/{name}")).unwrap();
			let mut result: c_int = -1;
			let rc = load(path.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null(), &mut result);
			log!("avcap: load {name} rc={rc:#x}");
			h = module_handle(name);
		}
		if h == 0 {
			Err(CaptureError::Missing(name.into()))
		} else {
			Ok(h)
		}
	};
	module("libSceIpmi.sprx")?;
	let av = module("libSceAvcap2.sprx")?;
	let ra = module("libSceResourceArbitrator.sprx")?;
	macro_rules! need {
		($name:literal) => {{
			let p = sym(av, $name);
			if p == 0 {
				return Err(CaptureError::Missing($name.into()));
			}
			std::mem::transmute(p)
		}};
	}
	macro_rules! maybe {
		($p:expr) => {{
			let p = $p;
			if p == 0 {
				None
			} else {
				Some(std::mem::transmute(p))
			}
		}};
	}
	macro_rules! ra_need {
		($nid:literal, $what:literal) => {{
			let p = nid(ra, $nid);
			if p == 0 {
				return Err(CaptureError::Missing(concat!("ResourceArbitrator ", $what).into()));
			}
			std::mem::transmute(p)
		}};
	}
	Ok(Api {
		init: need!("sceAvcap2Initialize"),
		terminate: need!("sceAvcap2Terminate"),
		out_mode: need!("sceAvcap2GetVideoOutMode"),
		open_video: need!("sceAvcap2OpenVideo"),
		start: need!("sceAvcap2Start"),
		stop: need!("sceAvcap2Stop"),
		close: need!("sceAvcap2Close"),
		headers: need!("sceAvcap2GetNonVclNalUnitStream"),
		read: need!("sceAvcap2ReadVideo"),
		read2: maybe!(sym(av, "sceAvcap2ReadVideo2")),
		request_keyframe: maybe!(sym(av, "sceAvcap2RequestKeyFrame")),
		set_invalid_frame: maybe!(sym(av, "sceAvcap2SetInvalidFrame")),
		set_bitrate: maybe!(sym(av, "sceAvcap2SetVideoBitrate")),
		open_audio: maybe!(sym(av, "sceAvcap2OpenAudio")),
		read_audio: maybe!(sym(av, "sceAvcap2ReadAudio")),
		open_haptic: maybe!(sym(av, "sceAvcap2OpenHaptic")),
		read_haptic: maybe!(sym(av, "sceAvcap2ReadHaptic")),
		open_padspk: maybe!(sym(av, "sceAvcap2OpenPadSpk")),
		read_padspk: maybe!(sym(av, "sceAvcap2ReadPadSpk")),
		reserve_memory: maybe!(nid(av, "yN0w4tWivqs")),
		free_memory: maybe!(nid(av, "96UQhNnBlxc")),
		ra_register: ra_need!("kJvjeet+f9I", "register"),
		ra_unregister: ra_need!("LqmYZGB-UEQ", "unregister"),
		ra_request: ra_need!("CYjfezkWcaE", "request"),
		ra_list: ra_need!("fBX+DBOwNis", "list"),
		tsc_hz: sceKernelGetTscFrequency(),
		firmware,
	})
}

fn api() -> Result<&'static Api, CaptureError> {
	if let Some(a) = API.get() {
		return Ok(a);
	}
	// SAFETY: the lookups read loader tables of this process. A failure is not kept: once (2026-11-29) a payload
	// started right after another one found no libkernel export, and every capture of that run failed; the next
	// call tries again.
	let a = unsafe { load_api() }?;
	Ok(API.get_or_init(|| a))
}

/// The TSC's rate, ticks per second (0 before the first open).
pub fn tsc_hz() -> u64 {
	api().map(|a| a.tsc_hz).unwrap_or(0)
}

/// The TSC now.
pub fn tsc_now() -> u64 {
	// SAFETY: rdtsc has no preconditions on x86_64.
	unsafe { core::arch::x86_64::_rdtsc() }
}

/// The firmware this process runs on (`0x13600007` = 13.60).
pub fn firmware() -> u32 {
	// SAFETY: reads a kernel value through the payload runtime.
	unsafe { kernel_get_fw_version() }
}

/// Whether the capture's interface is implemented for this console's firmware.
pub fn supported() -> bool {
	record::record_shift(firmware()).is_some()
}

/// The console's output mode now (bits in [`out_mode`]), without holding a capture: 0 when it cannot be read
/// (no capture library, or a title is just starting).
pub fn current_output_mode() -> u32 {
	let Ok(api) = api() else { return 0 };
	let mut mode: c_int = 0;
	// SAFETY: writes one int.
	if unsafe { (api.out_mode)(&mut mode) } != 0 {
		return 0;
	}
	mode as u32
}

// The arbitrator's answers for the one resource this process holds.
static RESOURCE: AtomicI32 = AtomicI32::new(0);
static GRANTED: AtomicBool = AtomicBool::new(false);
static REVOKED: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicI32 = AtomicI32::new(-1);

unsafe extern "C" fn resource_event(id: c_int, event: c_int, data: *const u8) -> c_int {
	if id != RESOURCE.load(Ordering::SeqCst) {
		return 0;
	}
	if event == 1 && !data.is_null() {
		let v = *data;
		if v == 1 {
			GRANTED.store(true, Ordering::SeqCst);
		} else {
			REFUSED.store(v as i32, Ordering::SeqCst);
		}
	}
	if event == 2 {
		REVOKED.store(true, Ordering::SeqCst);
		GRANTED.store(false, Ordering::SeqCst);
	}
	0
}

/// What earlier frames showed about the output's timing, for the next open (timing.rs).
static TIMING: Mutex<Timing> = Mutex::new(Timing::NEW);

/// What OpenVideo took last time, per codec (H.264, HEVC), ticks; 0: unknown.
static OPEN_COST: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// Where OpenVideo returned (ms after a vsync of the good half) in the last open that reached the best step
/// at a 120 Hz output; f64 bits, 0: none yet.
static GOOD_OPEN_PHASE: AtomicU64 = AtomicU64::new(0);

// Research (ps5-captest): an extra wait right before Start, and whether opens are timed and checked at all.
static RESEARCH_DELAY_US: AtomicU32 = AtomicU32::new(0);
static ALIGN: AtomicBool = AtomicBool::new(true);

/// Research: wait `delay_us` more before the next opens' Start, and turn timing + the step check on or off.
pub fn set_start_research(delay_us: u32, align: bool) {
	RESEARCH_DELAY_US.store(delay_us, Ordering::SeqCst);
	ALIGN.store(align, Ordering::SeqCst);
}

/// Sleeps for the most of `ticks` and spins the last millisecond (a sleep may end late).
fn wait_ticks(ticks: u64, ticks_ms: f64) {
	if ticks == 0 {
		return;
	}
	let until = tsc_now() + ticks;
	let ms = ticks as f64 / ticks_ms;
	if ms > 1.2 {
		std::thread::sleep(Duration::from_micros(((ms - 1.0) * 1000.0) as u64));
	}
	while tsc_now() < until {
		std::hint::spin_loop();
	}
}

/// One encoded picture's facts.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
	/// The encoder's frame counter (1-based): what [`Capture::invalidate_from`] takes.
	pub counter: u32,
	/// TSC at the vsync the picture belongs to.
	pub capture_tsc: u64,
	/// How old the picture was when the console made it readable, µs.
	pub ready_age_us: u32,
	pub keyframe: bool,
}

impl Frame {
	/// How long ago the picture was captured.
	pub fn age(&self) -> Duration {
		let hz = tsc_hz();
		let now = tsc_now();
		if hz == 0 || self.capture_tsc == 0 || now < self.capture_tsc {
			return Duration::ZERO;
		}
		Duration::from_nanos(((now - self.capture_tsc) as u128 * 1_000_000_000 / hz as u128) as u64)
	}

	/// The capture moment on the process's monotonic clock.
	pub fn capture_instant(&self) -> Instant {
		let now = Instant::now();
		now.checked_sub(self.age()).unwrap_or(now)
	}
}

/// How an open went, for logs and the UI.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpenReport {
	/// Opens it took (more than one: the first ones sat on a slower latency step).
	pub attempts: u32,
	/// Age of the frames when they become readable, ms (0: no frame was checked).
	pub ready_age_ms: f64,
	/// Whether that is the best step for the output's mode, as far as known.
	pub best_step: bool,
	/// Whole open, ms.
	pub took_ms: f64,
}

/// A running capture: video, and game audio once [`Capture::start_audio`] was called. Reads and controls may
/// run on different threads at the same time. Dropping it releases the console's capture.
pub struct Capture {
	api: &'static Api,
	config: VideoConfig,
	handle: Handle,
	output_mode: u32,
	resource: i32,
	memory: Option<[u8; 0x40]>,
	headers: Vec<u8>,
	audio: AtomicIsize,
	/// The controller haptics channel (0 = not open).
	haptic: AtomicIsize,
	/// The controller speaker channel (0 = not open).
	padspk: AtomicIsize,
	/// The audio channel was opened for PCM (else Opus).
	audio_pcm: std::sync::atomic::AtomicBool,
	// When the last frame became readable (TSC), for the read's timing.
	last_arrival: AtomicU64,
	// Frames the open read to check the latency step; handed out first.
	pending: Mutex<VecDeque<(Vec<u8>, Frame)>>,
	ticks_ms: f64,
	// TSC when Start returned.
	start_tsc: u64,
	report: OpenReport,
	// Cleanup stages reached.
	registered: bool,
	requested: bool,
	initialized: bool,
	opened: bool,
	started: bool,
}

// SAFETY: the handle is an opaque token of the capture service; the service's client library serves reads and
// control calls from different threads (video, audio and control threads in every known user of it).
unsafe impl Send for Capture {}
unsafe impl Sync for Capture {}

static OPEN: Mutex<()> = Mutex::new(());
static IN_USE: AtomicBool = AtomicBool::new(false);

/// Opens that sit on a slow latency step are repeated this often.
const RETRIES: u32 = 4;

impl Capture {
	/// Opens and starts a video session. One per process.
	///
	/// Times the open against the output's refresh, checks which latency step the session got from its first
	/// frames, and opens again (up to four times) until it is the best one: see `timing.rs`.
	pub fn open(config: &VideoConfig) -> Result<Capture, CaptureError> {
		let api = api()?;
		let _guard = OPEN.lock().unwrap();
		if IN_USE.swap(true, Ordering::SeqCst) {
			return Err(CaptureError::Busy);
		}
		let mut c = Capture {
			api,
			config: *config,
			handle: 0,
			output_mode: 0,
			resource: record::resource_id(config.size),
			memory: None,
			headers: Vec::new(),
			audio: AtomicIsize::new(0),
			haptic: AtomicIsize::new(0),
			padspk: AtomicIsize::new(0),
			audio_pcm: std::sync::atomic::AtomicBool::new(false),
			last_arrival: AtomicU64::new(0),
			pending: Mutex::new(VecDeque::new()),
			ticks_ms: api.tsc_hz as f64 / 1000.0,
			start_tsc: 0,
			report: OpenReport::default(),
			registered: false,
			requested: false,
			initialized: false,
			opened: false,
			started: false,
		};
		let began = Instant::now();
		// On error `c` drops and undoes the stages it reached.
		// SAFETY: calls into the capture service's client library with the argument shapes of docs/spec/avcap2.md.
		unsafe {
			c.acquire()?;
			let check = ALIGN.load(Ordering::SeqCst);
			let remembered = f64::from_bits(GOOD_OPEN_PHASE.load(Ordering::Relaxed));
			let mut target = if remembered > 0.0 { remembered } else { timing::OPEN_120_MS };
			// (where OpenVideo returned, age) of the opens that were not good enough.
			let mut tried: Vec<(f64, f64)> = Vec::new();
			let mut attempt = 1;
			loop {
				let returned = c.open_session(check, target)?;
				let age = if check { c.check_step()? } else { None };
				let best = age.map(|a| timing::acceptable(c.output_mode, a)).unwrap_or(true);
				c.report = OpenReport { attempts: attempt, ready_age_ms: age.unwrap_or(0.0), best_step: best, took_ms: 0.0 };
				let phase = TIMING.lock().unwrap().phase_ms(returned, c.ticks_ms);
				if let Some(a) = age {
					log!("avcap: open {attempt}: frames ready after {a:.2} ms ({}), OpenVideo returned at {:.2} ms", if best { "best step" } else { "a slower step" }, phase.unwrap_or(-1.0));
				}
				let hz120 = c.output_mode & out_mode::HZ120 != 0;
				if best {
					if let (true, Some(p)) = (hz120, phase) {
						GOOD_OPEN_PHASE.store(p.max(0.001).to_bits(), Ordering::Relaxed);
					}
					break;
				}
				let (Some(a), Some(p)) = (age, phase) else { break };
				tried.push((p, a));
				if attempt > RETRIES {
					break;
				}
				if hz120 {
					// The half of the frame period OpenVideo returns in picks which refreshes are captured. Once
					// both halves were tried, the lower age is what this output gives: stay with it.
					let lowest = tried.iter().cloned().fold((0.0, f64::MAX), |m, t| if t.1 < m.1 { t } else { m });
					let both = tried.iter().any(|t| ((t.0 - p).rem_euclid(timing::REFRESH_60_MS) - timing::REFRESH_60_MS / 2.0).abs() < 3.0);
					if both && a - lowest.1 < 2.0 {
						break;
					}
					target = if both { lowest.0 } else { timing::other_half(p) };
				}
				attempt += 1;
				c.close_session();
			}
		}
		c.report.took_ms = began.elapsed().as_secs_f64() * 1000.0;
		Ok(c)
	}

	/// The console's grant for the capture and the service itself.
	unsafe fn acquire(&mut self) -> Result<(), CaptureError> {
		let api = self.api;
		if self.config.codec == Codec::Hevc && (api.read2.is_none() || api.reserve_memory.is_none() || api.free_memory.is_none()) {
			return Err(CaptureError::Missing("HEVC calls (ReadVideo2, encoder memory)".into()));
		}
		// Right after a close the arbitrator can list the resource a moment longer.
		let mut active = [0i32; 32];
		for attempt in 0.. {
			let rc = (api.ra_list)(active.as_mut_ptr());
			if rc != 0 {
				return Err(CaptureError::Call("resource list", rc));
			}
			if !active.contains(&self.resource) {
				break;
			}
			if attempt == 40 {
				return Err(CaptureError::Busy);
			}
			std::thread::sleep(Duration::from_millis(20));
		}
		RESOURCE.store(self.resource, Ordering::SeqCst);
		GRANTED.store(false, Ordering::SeqCst);
		REVOKED.store(false, Ordering::SeqCst);
		REFUSED.store(-1, Ordering::SeqCst);
		let rc = (api.ra_register)(self.resource, resource_event, std::ptr::null_mut());
		if rc != 0 {
			return Err(CaptureError::Call("resource register", rc));
		}
		self.registered = true;
		self.requested = true;
		let rc = (api.ra_request)(self.resource, c"RUNNING".as_ptr(), std::ptr::null_mut(), getpid());
		if rc < 0 {
			return Err(CaptureError::Call("resource request", rc));
		}
		let asked = Instant::now();
		// The large resource is sometimes not answered at all while the output cannot hold the size (a 120 Hz
		// screen): the caller falls back to 1080p sooner then.
		let wait = if self.config.size >= Size::P1440 { Duration::from_secs(3) } else { Duration::from_secs(6) };
		while !GRANTED.load(Ordering::SeqCst) && !REVOKED.load(Ordering::SeqCst) && REFUSED.load(Ordering::SeqCst) < 0 {
			if asked.elapsed() > wait {
				break;
			}
			std::thread::sleep(Duration::from_millis(5));
		}
		if !GRANTED.load(Ordering::SeqCst) || REVOKED.load(Ordering::SeqCst) {
			let _ = (api.ra_list)(active.as_mut_ptr());
			let listed: Vec<String> = active.iter().filter(|&&v| v > 0).map(|v| v.to_string()).collect();
			let why = if REVOKED.load(Ordering::SeqCst) {
				"revoked".to_string()
			} else if REFUSED.load(Ordering::SeqCst) >= 0 {
				format!("refused ({})", REFUSED.load(Ordering::SeqCst))
			} else {
				format!("no answer in {} s", wait.as_secs())
			};
			// The arbitrator refuses (or leaves unanswered) the large resource while the output cannot hold the size
			// (a 120 Hz screen): the caller opens at 1080p.
			if self.config.size >= Size::P1440 && !REVOKED.load(Ordering::SeqCst) {
				return Err(CaptureError::Size);
			}
			return Err(CaptureError::NotGranted(format!("resource {} {why}; active: {}", self.resource, listed.join(","))));
		}
		let rc = (api.init)();
		if rc != 0 {
			return Err(CaptureError::Call("Initialize", rc));
		}
		self.initialized = true;
		Ok(())
	}

	/// OpenVideo and Start, each at its moment (timing.rs), and the parameter sets. Returns the TSC at which
	/// OpenVideo returned.
	unsafe fn open_session(&mut self, timed: bool, open_target_ms: f64) -> Result<u64, CaptureError> {
		let api = self.api;
		let shift = record::record_shift(api.firmware).ok_or(CaptureError::Firmware(api.firmware))?;
		let mut mode = self.read_out_mode(50)?;
		if mode & out_mode::VR != 0 {
			return Err(CaptureError::Vr);
		}
		if !record::output_holds(mode, self.config.size) {
			return Err(CaptureError::Size);
		}
		let mut rec = [0u8; RECORD_CAPACITY];
		record::build(&mut rec, &self.config, shift, mode);
		if self.config.codec == Codec::Hevc {
			let req = record::memory_request(&mut rec, shift);
			let (_, _, out_a, out_b) = record::memory_offsets(shift);
			let reserve = api.reserve_memory.unwrap();
			let rc = reserve(req.as_ptr().cast(), rec.as_mut_ptr().add(out_a).cast(), rec.as_mut_ptr().add(out_b).cast());
			if rc != 0 {
				return Err(CaptureError::Call("encoder memory", rc));
			}
			let mut mem = [0u8; 0x40];
			mem.copy_from_slice(&rec[out_a..out_a + 0x40]);
			self.memory = Some(mem);
		}
		// "Not active" also answers an output whose mode changed since it was read (a title coming up).
		let mode_at = 0x2a0 + shift;
		let cost = &OPEN_COST[(self.config.codec == Codec::Hevc) as usize];
		let mut returned = 0;
		for attempt in 0.. {
			if timed {
				let wait = TIMING.lock().unwrap().wait_before_open(mode, tsc_now(), cost.load(Ordering::Relaxed), open_target_ms, self.ticks_ms);
				wait_ticks(wait, self.ticks_ms);
			}
			let before = tsc_now();
			let rc = (api.open_video)(&mut self.handle, rec.as_ptr().cast(), 0);
			if rc == 0 {
				returned = tsc_now();
				cost.store(returned - before, Ordering::Relaxed);
				break;
			}
			if rc != NOT_ACTIVE || attempt == 12 || REVOKED.load(Ordering::SeqCst) {
				return Err(if rc == NOT_ACTIVE && self.config.size >= Size::P1440 { CaptureError::Size } else { CaptureError::Call("OpenVideo", rc) });
			}
			std::thread::sleep(Duration::from_millis(40));
			let again = self.read_out_mode(5).unwrap_or(mode);
			if again != 0 && again != mode {
				mode = again;
				if !record::output_holds(mode, self.config.size) {
					return Err(CaptureError::Size);
				}
				rec[mode_at..mode_at + 4].copy_from_slice(&mode.to_le_bytes());
			}
		}
		self.opened = true;
		self.output_mode = mode;
		if timed {
			let wait = TIMING.lock().unwrap().wait_before_start(mode, tsc_now(), self.ticks_ms);
			wait_ticks(wait, self.ticks_ms);
		}
		wait_ticks((RESEARCH_DELAY_US.load(Ordering::SeqCst) as f64 / 1000.0 * self.ticks_ms) as u64, self.ticks_ms);
		if REVOKED.load(Ordering::SeqCst) {
			return Err(CaptureError::Revoked);
		}
		let rc = (api.start)(self.handle);
		if rc != 0 {
			return Err(CaptureError::Call("Start", rc));
		}
		self.start_tsc = tsc_now();
		self.started = true;
		if let Some(phase) = TIMING.lock().unwrap().phase_ms(self.start_tsc, self.ticks_ms) {
			log!("avcap: Start returned {phase:.2} ms into the refresh grid, mode {mode:#x}");
		}
		self.headers = self.read_headers()?;
		Ok(returned)
	}

	/// Reads the session's first frames (kept for the first reads) and returns the lowest age at which one
	/// became readable, ms: a single frame can come late, the step is where the earliest sit.
	unsafe fn check_step(&mut self) -> Result<Option<f64>, CaptureError> {
		if timing::vsync_ms(self.output_mode).is_none() {
			return Ok(None);
		}
		let deadline = tsc_now() + (400.0 * self.ticks_ms) as u64;
		let mut age: Option<f64> = None;
		let mut got = 0;
		while got < 4 {
			let mut buf = Vec::new();
			match self.read_raw(&mut buf, deadline)? {
				Some(frame) => {
					got += 1;
					let a = frame.ready_age_us as f64 / 1000.0;
					age = Some(age.map_or(a, |m| m.min(a)));
					self.pending.lock().unwrap().push_back((buf, frame));
				}
				None => break,
			}
		}
		Ok(age)
	}

	/// Undoes `open_session`, keeping the console's grant.
	unsafe fn close_session(&mut self) {
		let api = self.api;
		self.pending.lock().unwrap().clear();
		self.last_arrival.store(0, Ordering::Relaxed);
		if self.started {
			(api.stop)(self.handle);
			self.started = false;
		}
		if self.opened {
			(api.close)(self.handle);
			self.opened = false;
		}
		if let (Some(mut mem), Some(free)) = (self.memory.take(), api.free_memory) {
			free(mem.as_mut_ptr().cast(), mem.as_mut_ptr().add(0x20).cast());
		}
	}

	unsafe fn read_out_mode(&self, tries: u32) -> Result<u32, CaptureError> {
		let mut mode: c_int = 0;
		for _ in 0..tries.max(1) {
			let rc = (self.api.out_mode)(&mut mode);
			if rc != 0 {
				return Err(CaptureError::Call("GetVideoOutMode", rc));
			}
			if mode != 0 {
				break;
			}
			std::thread::sleep(Duration::from_millis(20));
		}
		Ok(mode as u32)
	}

	unsafe fn read_headers(&self) -> Result<Vec<u8>, CaptureError> {
		let mut block = [0u8; 0x1a8];
		block[..8].copy_from_slice(&(0x1a8u64).to_le_bytes());
		let rc = (self.api.headers)(self.handle, block.as_mut_ptr().cast());
		if rc != 0 {
			return Err(CaptureError::Call("parameter sets", rc));
		}
		// The console lists HEVC's as SPS, PPS, VPS; a decoder wants the VPS first.
		let order: [usize; 3] = if self.config.codec == Codec::Hevc { [0x120, 0x10, 0x98] } else { [0x10, 0x98, 0x120] };
		let mut out = Vec::with_capacity(0x1a0);
		for off in order {
			let n = u64::from_le_bytes(block[off..off + 8].try_into().unwrap()) as usize;
			if n > 0x80 {
				return Err(CaptureError::Call("parameter sets", -1));
			}
			if n > 0 {
				out.extend_from_slice(&[0, 0, 0, 1]);
				out.extend_from_slice(&block[off + 8..off + 8 + n]);
			}
		}
		Ok(out)
	}

	/// TSC at the moment Start returned (research: where the session sits against the vsync).
	pub fn start_tsc(&self) -> u64 {
		self.start_tsc
	}

	/// How the open went.
	pub fn report(&self) -> OpenReport {
		self.report
	}

	/// What the session was opened with.
	pub fn config(&self) -> &VideoConfig {
		&self.config
	}

	/// The console's output mode at the open (bits in [`out_mode`]).
	pub fn output_mode(&self) -> u32 {
		self.output_mode
	}

	/// The stream's parameter sets, Annex-B (HEVC: VPS, SPS, PPS).
	pub fn headers(&self) -> &[u8] {
		&self.headers
	}

	/// Whether the console took the capture away. Every read fails from then on: drop and reopen.
	pub fn revoked(&self) -> bool {
		REVOKED.load(Ordering::SeqCst)
	}

	fn frame_period_ticks(&self) -> f64 {
		timing::REFRESH_60_MS * self.ticks_ms * if self.config.fps60 { 1.0 } else { 2.0 }
	}

	/// Reads the next picture into `out` (replacing its content), waiting up to `timeout`. Parameter sets are
	/// put in front of a keyframe that comes without them. `Ok(None)`: no picture in that time.
	///
	/// Sleeps until just before the picture is due (they arrive one frame period apart) and polls from there:
	/// one wake-up per frame and no call that could hang when the channel dies.
	pub fn read(&self, out: &mut Vec<u8>, timeout: Duration) -> Result<Option<Frame>, CaptureError> {
		if let Some((data, frame)) = self.pending.lock().unwrap().pop_front() {
			*out = data;
			return Ok(Some(frame));
		}
		let started = tsc_now();
		let deadline = started + (timeout.as_secs_f64() * 1000.0 * self.ticks_ms) as u64;
		let last = self.last_arrival.load(Ordering::Relaxed);
		if last != 0 {
			let due = last + (self.frame_period_ticks() - 0.7 * self.ticks_ms) as u64;
			let now = tsc_now();
			if due > now {
				let until = due.min(deadline);
				std::thread::sleep(Duration::from_nanos(((until - now) as f64 / self.ticks_ms * 1e6) as u64));
			}
		}
		self.read_raw(out, deadline)
	}

	fn read_raw(&self, out: &mut Vec<u8>, deadline: u64) -> Result<Option<Frame>, CaptureError> {
		let api = self.api;
		let hevc = self.config.codec == Codec::Hevc;
		let capacity = if self.config.size >= Size::P1440 { 8 << 20 } else { 4 << 20 };
		let prefix = self.headers.len();
		out.clear();
		out.reserve(capacity + prefix);
		let mut desc = [0u8; 0x88];
		let spin_until = tsc_now() + (2.0 * self.ticks_ms) as u64;
		loop {
			if self.revoked() {
				return Err(CaptureError::Revoked);
			}
			// SAFETY: `out` has `capacity + prefix` bytes reserved; the picture is written behind room for the
			// parameter sets. The descriptor is larger than either read needs.
			let rc = unsafe {
				let dst = out.as_mut_ptr().add(prefix).cast();
				if hevc {
					desc[..8].copy_from_slice(&0x88u64.to_le_bytes());
					(api.read2.unwrap())(self.handle, dst, capacity, desc.as_mut_ptr().cast(), 1)
				} else {
					desc[..8].copy_from_slice(&0x70u64.to_le_bytes());
					(api.read)(self.handle, dst, capacity, desc.as_mut_ptr().cast(), 1)
				}
			};
			if rc > 0 && rc as usize <= capacity {
				let now = tsc_now();
				self.last_arrival.store(now, Ordering::Relaxed);
				let d = if hevc { &desc[0x10..] } else { &desc[..] };
				let word = |at: usize| u64::from_le_bytes(d[at..at + 8].try_into().unwrap());
				let frame = Frame {
					counter: word(0x20) as u32,
					capture_tsc: word(0x48),
					ready_age_us: word(0x50) as u32,
					keyframe: (word(0x18) >> 32) == 1,
				};
				if frame.capture_tsc != 0 && frame.capture_tsc <= now {
					let ready = (frame.ready_age_us as f64 / 1000.0 * self.ticks_ms) as u64;
					TIMING.lock().unwrap().feed(frame.capture_tsc, ready, self.output_mode, self.ticks_ms);
				}
				let n = rc as usize;
				// SAFETY: the read wrote `n` bytes at `prefix`; both moves stay inside the reserved space.
				unsafe {
					let needs_sets = frame.keyframe && !starts_with_parameter_set(std::slice::from_raw_parts(out.as_ptr().add(prefix), n), hevc);
					if needs_sets {
						std::ptr::copy_nonoverlapping(self.headers.as_ptr(), out.as_mut_ptr(), prefix);
						out.set_len(prefix + n);
					} else {
						std::ptr::copy(out.as_ptr().add(prefix), out.as_mut_ptr(), n);
						out.set_len(n);
					}
				}
				return Ok(Some(frame));
			}
			if rc != 0 && rc != AGAIN {
				return Err(if self.revoked() { CaptureError::Revoked } else { CaptureError::Call("read", rc) });
			}
			let now = tsc_now();
			if now >= deadline {
				return Ok(None);
			}
			if now < spin_until {
				std::hint::spin_loop();
			} else {
				std::thread::sleep(Duration::from_micros(250));
			}
		}
	}

	/// Asks for a keyframe: it comes 2–3 frames later (and an HEVC encoder then skips frames to pay for it).
	pub fn request_keyframe(&self) -> bool {
		// SAFETY: a control call on a started session.
		self.api.request_keyframe.map(|f| unsafe { f(self.handle) } == 0).unwrap_or(false)
	}

	/// Tells the encoder a client lost the frames from `counter` on: an HEVC encoder then predicts its next
	/// frame from the newest picture before it. `false`: not possible here (H.264 keeps one reference).
	pub fn invalidate_from(&self, counter: u32) -> bool {
		if self.config.codec != Codec::Hevc {
			return false;
		}
		// SAFETY: as above.
		self.api.set_invalid_frame.map(|f| unsafe { f(self.handle, counter) } == 0).unwrap_or(false)
	}

	/// Moves the average bitrate (bit/s), clamped to the opening peak: a peak above it kills the channel.
	pub fn set_bitrate(&self, average_bps: u32) -> bool {
		let Some(f) = self.api.set_bitrate else { return false };
		let average = average_bps.clamp(250_000, self.config.peak_bps);
		let mut req = [0u8; 0x10];
		req[..8].copy_from_slice(&0x10u64.to_le_bytes());
		req[8..12].copy_from_slice(&average.to_le_bytes());
		req[12..16].copy_from_slice(&self.config.peak_bps.to_le_bytes());
		// SAFETY: as above.
		unsafe { f(self.handle, req.as_ptr().cast()) == 0 }
	}

	/// Starts the game-audio channel: Opus, 48 kHz stereo, 10 ms packets.
	pub fn start_audio(&self, bitrate_bps: u32) -> Result<(), CaptureError> {
		self.start_audio_as(false, bitrate_bps)
	}

	/// Starts the game-audio channel uncompressed: 48 kHz stereo PCM, 10 ms packets (the sample
	/// format is what the console gives; the caller tells it by the packet size).
	pub fn start_audio_pcm(&self) -> Result<(), CaptureError> {
		self.start_audio_as(true, 0)
	}

	fn start_audio_as(&self, pcm: bool, bitrate_bps: u32) -> Result<(), CaptureError> {
		let (Some(open), Some(_)) = (self.api.open_audio, self.api.read_audio) else {
			return Err(CaptureError::Missing("audio calls".into()));
		};
		if self.audio.load(Ordering::SeqCst) != 0 {
			if self.audio_pcm.load(Ordering::SeqCst) == pcm {
				return Ok(());
			}
			// The other format is open: close it first (one channel per session).
			let old = self.audio.swap(0, Ordering::SeqCst);
			if old != 0 {
				// SAFETY: a handle this capture opened; nobody reads it once swapped out.
				unsafe {
					(self.api.stop)(old);
					(self.api.close)(old);
				}
			}
		}
		let mut cfg = [0u8; 0x38];
		cfg[..8].copy_from_slice(&0x38u64.to_le_bytes());
		cfg[8..16].copy_from_slice(&0x18u64.to_le_bytes());
		cfg[0x14..0x18].copy_from_slice(&2u32.to_le_bytes()); // the full game mix
		cfg[0x18..0x1c].copy_from_slice(&(if pcm { 0u32 } else { 2 }).to_le_bytes()); // PCM / Opus
		cfg[0x1c..0x20].copy_from_slice(&0xb4u32.to_le_bytes());
		cfg[0x20..0x28].copy_from_slice(&(if pcm { 0x10u64 } else { 0x18 }).to_le_bytes());
		cfg[0x28..0x2c].copy_from_slice(&bitrate_bps.to_le_bytes());
		cfg[0x30..0x34].copy_from_slice(&1u32.to_le_bytes()); // 10 ms
		let mut h: Handle = 0;
		// SAFETY: argument shapes of docs/spec/avcap2.md.
		unsafe {
			let rc = open(&mut h, cfg.as_ptr().cast(), 0);
			if rc != 0 {
				return Err(CaptureError::Call("OpenAudio", rc));
			}
			let rc = (self.api.start)(h);
			if rc != 0 {
				(self.api.close)(h);
				return Err(CaptureError::Call("audio Start", rc));
			}
		}
		self.audio.store(h, Ordering::SeqCst);
		self.audio_pcm.store(pcm, Ordering::SeqCst);
		Ok(())
	}

	/// Reads the next audio packet into `out`, waiting up to `timeout`. `Ok(false)`: none in that time.
	pub fn read_audio(&self, out: &mut Vec<u8>, timeout: Duration) -> Result<bool, CaptureError> {
		let h = self.audio.load(Ordering::SeqCst);
		let Some(read) = self.api.read_audio else { return Ok(false) };
		if h == 0 {
			return Ok(false);
		}
		const CAP: usize = 0x4000;
		out.clear();
		out.reserve(CAP);
		let deadline = Instant::now() + timeout;
		let mut header = [0u8; 0x10];
		loop {
			if self.revoked() {
				return Err(CaptureError::Revoked);
			}
			header[..8].copy_from_slice(&0x10u64.to_le_bytes());
			// SAFETY: `out` has CAP bytes reserved.
			let rc = unsafe { read(h, out.as_mut_ptr().cast(), CAP, header.as_mut_ptr().cast(), 1) };
			if rc > 0 && rc as usize <= CAP {
				// SAFETY: the read wrote `rc` bytes.
				unsafe { out.set_len(rc as usize) };
				return Ok(true);
			}
			if rc != 0 && rc != AGAIN {
				return Err(CaptureError::Call("audio read", rc));
			}
			if Instant::now() >= deadline {
				return Ok(false);
			}
			std::thread::sleep(Duration::from_millis(1));
		}
	}
}

impl Capture {
	/// Opens and starts the controller haptics channel on this session (once; later calls do nothing). What the
	/// console's games send their DualSense's voice-coil haptics as: 47 packets a second, each 64 frames of 3 kHz
	/// stereo f32 followed by padding (M 9.60 and 13.00, docs/spec/virtual-input.md 4.3).
	pub fn start_haptic(&self) -> Result<(), CaptureError> {
		let (Some(open), Some(_)) = (self.api.open_haptic, self.api.read_haptic) else {
			return Err(CaptureError::Missing("haptic calls".into()));
		};
		if self.haptic.load(Ordering::SeqCst) != 0 {
			return Ok(());
		}
		// size, kind 0, purpose 2 (Remote Play), encoder 2 (the only one the console takes), the session's
		// ResourceArbitrator id.
		let mut cfg = [0u8; 0x18];
		cfg[..8].copy_from_slice(&0x18u64.to_le_bytes());
		cfg[0x0c..0x10].copy_from_slice(&2u32.to_le_bytes());
		cfg[0x10..0x14].copy_from_slice(&2u32.to_le_bytes());
		cfg[0x14..0x18].copy_from_slice(&(self.resource as u32).to_le_bytes());
		let mut h: Handle = 0;
		// SAFETY: the argument shapes measured on 9.60 and 13.00 (docs/spec/avcap2.md).
		unsafe {
			let rc = open(&mut h, cfg.as_ptr().cast(), 0);
			if rc != 0 {
				return Err(CaptureError::Call("OpenHaptic", rc));
			}
			let rc = (self.api.start)(h);
			if rc != 0 {
				(self.api.close)(h);
				return Err(CaptureError::Call("haptic Start", rc));
			}
		}
		self.haptic.store(h, Ordering::SeqCst);
		Ok(())
	}

	/// Reads the next haptics packet into `out` (the bytes after the console's 8-byte prefix, at most 0x800),
	/// waiting up to `timeout`. `Ok(false)`: none in that time, or the channel is not open.
	pub fn read_haptic(&self, out: &mut Vec<u8>, timeout: Duration) -> Result<bool, CaptureError> {
		let h = self.haptic.load(Ordering::SeqCst);
		let Some(read) = self.api.read_haptic else { return Ok(false) };
		if h == 0 {
			return Ok(false);
		}
		const ROOM: usize = 0x808;
		let mut buf = vec![0u8; ROOM];
		let deadline = Instant::now() + timeout;
		let mut header = [0u8; 0x18];
		loop {
			if self.revoked() {
				return Err(CaptureError::Revoked);
			}
			header.fill(0);
			header[..8].copy_from_slice(&0x18u64.to_le_bytes());
			// SAFETY: `buf` has 0x808 bytes: the console writes the packet 8 bytes in, at most 0x800 of it.
			let rc = unsafe { read(h, buf.as_mut_ptr().cast(), header.as_mut_ptr().cast(), 1) };
			if rc > 0 && rc as usize <= 0x800 {
				out.clear();
				out.extend_from_slice(&buf[8..8 + rc as usize]);
				return Ok(true);
			}
			if rc != 0 && rc != AGAIN {
				return Err(CaptureError::Call("haptic read", rc));
			}
			if Instant::now() >= deadline {
				return Ok(false);
			}
			std::thread::sleep(Duration::from_millis(2));
		}
	}
}

impl Capture {
	/// Opens and starts the controller speaker channel with `encoder` (the field the haptics channel takes 2 in).
	/// Diagnostic: the call shape is from a disassembly and was never run by anyone.
	pub fn start_pad_speaker(&self, encoder: u32) -> Result<(), CaptureError> {
		self.start_pad_speaker_with(0, 2, encoder)
	}

	/// [`start_pad_speaker`](Self::start_pad_speaker) with the config's kind and purpose too (diagnostics).
	pub fn start_pad_speaker_with(&self, kind: u32, purpose: u32, encoder: u32) -> Result<(), CaptureError> {
		self.start_pad_speaker_raw([kind, purpose, encoder, self.resource as u32], 0)
	}

	/// The capture session's ResourceArbitrator id.
	pub fn resource(&self) -> u32 {
		self.resource as u32
	}

	/// Opens the controller speaker channel with the four config words after its size and the third argument as
	/// given (diagnostics: looking for the shape the console takes).
	pub fn start_pad_speaker_raw(&self, words: [u32; 4], flag: u8) -> Result<(), CaptureError> {
		let (Some(open), Some(_)) = (self.api.open_padspk, self.api.read_padspk) else {
			return Err(CaptureError::Missing("pad speaker calls".into()));
		};
		if self.padspk.load(Ordering::SeqCst) != 0 {
			return Ok(());
		}
		let mut cfg = [0u8; 0x18];
		cfg[..8].copy_from_slice(&0x18u64.to_le_bytes());
		for (i, w) in words.iter().enumerate() {
			cfg[8 + 4 * i..12 + 4 * i].copy_from_slice(&w.to_le_bytes());
		}
		let mut h: Handle = 0;
		// SAFETY: the shape of the export table (`(h**, cfg*0x18, u8)`); a diagnostic run.
		unsafe {
			let rc = open(&mut h, cfg.as_ptr().cast(), flag);
			if rc != 0 {
				return Err(CaptureError::Call("OpenPadSpk", rc));
			}
			let rc = (self.api.start)(h);
			if rc != 0 {
				(self.api.close)(h);
				return Err(CaptureError::Call("pad speaker Start", rc));
			}
		}
		self.padspk.store(h, Ordering::SeqCst);
		Ok(())
	}

	/// Closes the controller speaker channel if it is open.
	pub fn stop_pad_speaker(&self) {
		let h = self.padspk.swap(0, Ordering::SeqCst);
		if h != 0 {
			// SAFETY: a handle this capture opened; nobody reads it once swapped out.
			unsafe {
				(self.api.stop)(h);
				(self.api.close)(h);
			}
		}
	}

	/// Reads the next controller speaker packet into `out` and its 0x20-byte header into `header`, waiting up to
	/// `timeout`. `Ok(false)`: none in that time.
	pub fn read_pad_speaker(&self, out: &mut Vec<u8>, header: &mut [u8; 0x20], timeout: Duration) -> Result<bool, CaptureError> {
		let h = self.padspk.load(Ordering::SeqCst);
		let Some(read) = self.api.read_padspk else { return Ok(false) };
		if h == 0 {
			return Ok(false);
		}
		const CAP: usize = 0x4000;
		out.clear();
		out.reserve(CAP);
		let deadline = Instant::now() + timeout;
		loop {
			if self.revoked() {
				return Err(CaptureError::Revoked);
			}
			header.fill(0);
			header[..8].copy_from_slice(&0x20u64.to_le_bytes());
			// SAFETY: `out` has CAP bytes reserved, the header 0x20.
			let rc = unsafe { read(h, out.as_mut_ptr().cast(), CAP, header.as_mut_ptr().cast(), 1) };
			if rc > 0 && rc as usize <= CAP {
				// SAFETY: the read wrote `rc` bytes.
				unsafe { out.set_len(rc as usize) };
				return Ok(true);
			}
			if rc != 0 && rc != AGAIN {
				return Err(CaptureError::Call("pad speaker read", rc));
			}
			if Instant::now() >= deadline {
				return Ok(false);
			}
			std::thread::sleep(Duration::from_millis(2));
		}
	}
}

/// Whether an access unit starts with a parameter set (the console's encoder sends no delimiters).
fn starts_with_parameter_set(au: &[u8], hevc: bool) -> bool {
	let at = if au.starts_with(&[0, 0, 0, 1]) {
		4
	} else if au.starts_with(&[0, 0, 1]) {
		3
	} else {
		return false;
	};
	let Some(&b) = au.get(at) else { return false };
	if hevc {
		matches!((b >> 1) & 0x3f, 32..=34)
	} else {
		matches!(b & 0x1f, 7 | 8)
	}
}

impl Drop for Capture {
	fn drop(&mut self) {
		let api = self.api;
		// SAFETY: each call undoes a stage this session reached, in the order of docs/spec/avcap2.md.
		unsafe {
			// The haptics channel first, then the sound, then the picture (the order the reference closes in).
			for ch in [&self.haptic, &self.padspk] {
				let h = ch.swap(0, Ordering::SeqCst);
				if h != 0 {
					(api.stop)(h);
					(api.close)(h);
				}
			}
			let audio = self.audio.swap(0, Ordering::SeqCst);
			if audio != 0 {
				(api.stop)(audio);
				(api.close)(audio);
			}
			self.close_session();
			if self.initialized {
				(api.terminate)();
			}
			if self.requested {
				(api.ra_request)(self.resource, c"STOP".as_ptr(), std::ptr::null_mut(), getpid());
			}
			if self.registered {
				(api.ra_unregister)(self.resource);
			}
		}
		IN_USE.store(false, Ordering::SeqCst);
	}
}
