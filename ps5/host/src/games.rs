//! The console's installed games, for a client's game list (`ListGames`) and its `Launch`.
//!
//! The list comes from the folders the system keeps per installed title: `/user/appmeta/<TITLEID>/` (its
//! `param.json` for a PS5 title, `param.sfo` for a PS4 one, and `icon0.png`), kept when the title's app folder
//! exists in `/user/app` or on an extended storage drive. System apps (`NPXS…`) and Pulsar itself are left out.
//! A card's picture is the icon made small (a JPEG of [`THUMB`] px) because the whole list travels as one
//! datagram; icons stop once [`IMAGE_BUDGET`] is used. The large art (`pic0.png`, the background the home
//! screen shows behind a selected game) goes one game per message ([`Library::art`]), made small enough for one
//! datagram ([`ART_W`] x [`ART_H`], at most [`ART_MAX`] bytes of JPEG).
//!
//! Starting a game closes the application in front first (the system refuses a second one, 0x80940010), waits
//! for it to go and for the system to settle, then asks the system service to launch the title.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Card pictures: this many pixels square.
pub const THUMB: u32 = 80;
/// Bytes of pictures (base64 included) one list may carry.
pub const IMAGE_BUDGET: usize = 52 * 1024;
/// Large art: this many pixels (16:9, the source is cropped to it around the centre).
pub const ART_W: usize = 640;
pub const ART_H: usize = 360;
/// Large art: at most this many bytes of JPEG (base64 and the message around it must stay in one datagram).
pub const ART_MAX: usize = 36 * 1024;
/// This app's own title id (never offered as a game).
pub const OWN_TITLE: &str = "PPSA78572";

const APPMETA: &str = "/user/appmeta";
const APP_ROOTS: [&str; 3] = ["/user/app", "/mnt/ext0/user/app", "/mnt/ext1/user/app"];

/// One installed game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
	pub id: String,
	pub title: String,
	pub icon: Option<PathBuf>,
}

/// A title id: four capital letters and five digits (`PPSA01234`, `CUSA01234`).
pub fn is_title_id(s: &str) -> bool {
	let b = s.as_bytes();
	b.len() == 9 && b[..4].iter().all(|c| c.is_ascii_uppercase()) && b[4..].iter().all(|c| c.is_ascii_digit())
}

/// The installed games under `appmeta` whose app folder is in one of `app_roots`, by title.
pub fn scan(appmeta: &Path, app_roots: &[&Path]) -> Vec<Game> {
	let Ok(dir) = std::fs::read_dir(appmeta) else { return Vec::new() };
	let mut out: Vec<Game> = dir
		.filter_map(|e| e.ok())
		.filter_map(|e| {
			let id = e.file_name().to_string_lossy().into_owned();
			if !is_title_id(&id) || id.starts_with("NPXS") || id == OWN_TITLE {
				return None;
			}
			if !app_roots.iter().any(|r| r.join(&id).is_dir()) {
				return None;
			}
			let meta = e.path();
			let title = title_from_json(&meta.join("param.json"))
				.or_else(|| title_from_sfo(&meta.join("param.sfo")))
				.or_else(|| app_roots.iter().find_map(|r| title_from_json(&r.join(&id).join("sce_sys/param.json"))))
				.or_else(|| app_roots.iter().find_map(|r| title_from_pkg(&r.join(&id).join("app.pkg"))))
				.or_else(|| title_from_pronunciation(&meta.join("pronunciation.xml")))
				.unwrap_or_else(|| id.clone());
			let icon = Some(meta.join("icon0.png")).filter(|p| p.is_file());
			Some(Game { id, title, icon })
		})
		.collect();
	out.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
	out
}

/// A PS5 title's name: `localizedParameters.<defaultLanguage>.titleName`, else any language's.
pub fn title_from_json(path: &Path) -> Option<String> {
	let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
	let loc = v.get("localizedParameters")?;
	let pick = |lang: &str| loc.get(lang).and_then(|l| l.get("titleName")).and_then(|t| t.as_str()).map(str::to_string);
	loc.get("defaultLanguage")
		.and_then(|d| d.as_str())
		.and_then(pick)
		.or_else(|| pick("en-US"))
		.or_else(|| loc.as_object()?.values().find_map(|l| l.get("titleName")?.as_str().map(str::to_string)))
		.filter(|t| !t.trim().is_empty())
}

/// A PS4 title's name: the `TITLE` entry of its `param.sfo`.
pub fn title_from_sfo(path: &Path) -> Option<String> {
	sfo_value(&std::fs::read(path).ok()?, "TITLE")
}

/// A PS4 title installed from a package: the `TITLE` of the `param.sfo` the package carries in the clear
/// (entry 0x1000 of its table; header and table are big-endian).
pub fn title_from_pkg(path: &Path) -> Option<String> {
	use std::io::{Read, Seek, SeekFrom};
	let mut f = std::fs::File::open(path).ok()?;
	let mut head = [0u8; 0x20];
	f.read_exact(&mut head).ok()?;
	if head[..4] != [0x7f, b'C', b'N', b'T'] {
		return None;
	}
	let be = |b: &[u8], o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
	let count = be(&head, 0x10).min(4096) as usize;
	let table = be(&head, 0x18) as u64;
	let mut entries = vec![0u8; count * 32];
	f.seek(SeekFrom::Start(table)).ok()?;
	f.read_exact(&mut entries).ok()?;
	for e in entries.chunks(32) {
		if be(e, 0) == 0x1000 {
			let (offset, size) = (be(e, 16) as u64, be(e, 20) as usize);
			if size == 0 || size > 1 << 20 {
				return None;
			}
			let mut sfo = vec![0u8; size];
			f.seek(SeekFrom::Start(offset)).ok()?;
			f.read_exact(&mut sfo).ok()?;
			return sfo_value(&sfo, "TITLE");
		}
	}
	None
}

/// The spoken name the system keeps for voice commands (the first `<text>`), a last resort.
pub fn title_from_pronunciation(path: &Path) -> Option<String> {
	let xml = std::fs::read_to_string(path).ok()?;
	let start = xml.find("<text")?;
	let open = xml[start..].find('>')? + start + 1;
	let end = xml[open..].find("</text>")? + open;
	let t = xml[open..end].trim();
	(!t.is_empty()).then(|| t.replace("&amp;", "&"))
}

/// One text entry of an SFO file (little-endian: magic "\0PSF", version, key table, data table, entries).
pub fn sfo_value(b: &[u8], key: &str) -> Option<String> {
	let u16_at = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
	let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
	if b.get(..4)? != b"\0PSF" {
		return None;
	}
	let keys = u32_at(8)? as usize;
	let data = u32_at(12)? as usize;
	let count = u32_at(16)? as usize;
	for i in 0..count.min(256) {
		let e = 20 + i * 16;
		let key_off = keys + u16_at(e)? as usize;
		let len = u32_at(e + 4)? as usize;
		let data_off = data + u32_at(e + 12)? as usize;
		let end = b[key_off..].iter().position(|c| *c == 0)? + key_off;
		if &b[key_off..end] == key.as_bytes() {
			let raw = b.get(data_off..data_off + len)?;
			let text = raw.split(|c| *c == 0).next()?;
			return String::from_utf8(text.to_vec()).ok().filter(|t| !t.trim().is_empty());
		}
	}
	None
}

/// The icon as a small JPEG `data:` URL ([`THUMB`] px square, box-filtered).
pub fn thumbnail(png_path: &Path) -> Option<String> {
	let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(png_path).ok()?));
	let mut reader = decoder.read_info().ok()?;
	let mut buf = vec![0; reader.output_buffer_size()?];
	let info = reader.next_frame(&mut buf).ok()?;
	let (w, h) = (info.width as usize, info.height as usize);
	let channels = match info.color_type {
		png::ColorType::Rgb => 3,
		png::ColorType::Rgba => 4,
		png::ColorType::Grayscale => 1,
		png::ColorType::GrayscaleAlpha => 2,
		png::ColorType::Indexed => return None,
	};
	if info.bit_depth != png::BitDepth::Eight || w == 0 || h == 0 {
		return None;
	}
	let t = THUMB as usize;
	let mut rgb = vec![0u8; t * t * 3];
	for ty in 0..t {
		let (y0, y1) = (ty * h / t, ((ty + 1) * h / t).max(ty * h / t + 1));
		for tx in 0..t {
			let (x0, x1) = (tx * w / t, ((tx + 1) * w / t).max(tx * w / t + 1));
			let mut sum = [0u32; 3];
			for y in y0..y1.min(h) {
				for x in x0..x1.min(w) {
					let p = &buf[(y * w + x) * channels..];
					let (r, g, b) = if channels >= 3 { (p[0], p[1], p[2]) } else { (p[0], p[0], p[0]) };
					sum[0] += r as u32;
					sum[1] += g as u32;
					sum[2] += b as u32;
				}
			}
			let n = ((y1.min(h) - y0) * (x1.min(w) - x0)).max(1) as u32;
			for c in 0..3 {
				rgb[(ty * t + tx) * 3 + c] = (sum[c] / n) as u8;
			}
		}
	}
	let mut jpeg = Vec::new();
	jpeg_encoder::Encoder::new(&mut jpeg, 72).encode(&rgb, THUMB as u16, THUMB as u16, jpeg_encoder::ColorType::Rgb).ok()?;
	Some(format!("data:image/jpeg;base64,{}", base64(&jpeg)))
}

/// A game's large art (`pic0.png`, 3840x2160 for a PS5 title, 1920x1080 for a PS4 one) as a JPEG `data:` URL of
/// [`ART_W`] x [`ART_H`] px, box-filtered row by row (the full picture is never held, except for an interlaced
/// PNG), at the best quality that stays under [`ART_MAX`].
pub fn art(png_path: &Path) -> Option<String> {
	let mut decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(png_path).ok()?));
	decoder.set_transformations(png::Transformations::normalize_to_color8());
	let mut reader = decoder.read_info().ok()?;
	let (w, h, interlaced) = {
		let i = reader.info();
		(i.width as usize, i.height as usize, i.interlaced)
	};
	let channels = reader.output_color_type().0.samples();
	if w < 16 || h < 9 {
		return None;
	}
	// The centred 16:9 part of the picture.
	let (cw, ch) = if w * 9 > h * 16 { (h * 16 / 9, h) } else { (w, w * 9 / 16) };
	let (cx, cy) = ((w - cw) / 2, (h - ch) / 2);
	let mut rgb = vec![0u8; ART_W * ART_H * 3];
	let mut sum = vec![0u32; ART_W * 3];
	let mut count = vec![0u32; ART_W];
	let mut row_out = usize::MAX;
	let flush = |ty: usize, sum: &mut [u32], count: &mut [u32], rgb: &mut [u8]| {
		for tx in 0..ART_W {
			let n = count[tx].max(1);
			for c in 0..3 {
				rgb[(ty * ART_W + tx) * 3 + c] = (sum[tx * 3 + c] / n) as u8;
			}
		}
		sum.fill(0);
		count.fill(0);
	};
	let mut feed = |y: usize, row: &[u8]| {
		if y < cy || y >= cy + ch {
			return;
		}
		let ty = (y - cy) * ART_H / ch;
		if ty != row_out {
			if row_out != usize::MAX {
				flush(row_out, &mut sum, &mut count, &mut rgb);
			}
			row_out = ty;
		}
		for x in cx..cx + cw {
			let Some(p) = row.get(x * channels..x * channels + channels) else { break };
			let tx = (x - cx) * ART_W / cw;
			let (r, g, b) = if channels >= 3 { (p[0], p[1], p[2]) } else { (p[0], p[0], p[0]) };
			sum[tx * 3] += r as u32;
			sum[tx * 3 + 1] += g as u32;
			sum[tx * 3 + 2] += b as u32;
			count[tx] += 1;
		}
	};
	if interlaced {
		let mut buf = vec![0; reader.output_buffer_size()?];
		let info = reader.next_frame(&mut buf).ok()?;
		for (y, row) in buf.chunks(info.line_size).take(h).enumerate() {
			feed(y, row);
		}
	} else {
		let mut y = 0;
		while let Ok(Some(row)) = reader.next_row() {
			feed(y, row.data());
			y += 1;
		}
	}
	if row_out == usize::MAX {
		return None;
	}
	flush(row_out, &mut sum, &mut count, &mut rgb);
	for quality in [80u8, 72, 64, 56, 48, 40] {
		let mut jpeg = Vec::new();
		jpeg_encoder::Encoder::new(&mut jpeg, quality)
			.encode(&rgb, ART_W as u16, ART_H as u16, jpeg_encoder::ColorType::Rgb)
			.ok()?;
		if jpeg.len() <= ART_MAX {
			return Some(format!("data:image/jpeg;base64,{}", base64(&jpeg)));
		}
	}
	None
}

/// A JPEG as a `data:` URL.
pub fn jpeg_data_url(jpeg: &[u8]) -> String {
	format!("data:image/jpeg;base64,{}", base64(jpeg))
}

fn base64(b: &[u8]) -> String {
	const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
	let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
	for c in b.chunks(3) {
		let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
		for i in 0..4 {
			if i <= c.len() {
				out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
			} else {
				out.push('=');
			}
		}
	}
	out
}

/// The installed games as the client's cards: pictures while the budget lasts (made once, then kept), and each
/// game's large art (made once, then kept; a list starts making them in the background, so the client's
/// requests that follow it mostly find them ready).
pub struct Library {
	thumbs: Mutex<HashMap<String, Option<String>>>,
	arts: std::sync::Arc<Mutex<HashMap<String, String>>>,
	warming: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// The large art of the title `id` from `appmeta` (empty when it has none).
fn art_for(appmeta: &Path, id: &str) -> String {
	let path = appmeta.join(id).join("pic0.png");
	let t = std::time::Instant::now();
	let a = art(&path).unwrap_or_default();
	log!("games: made art for {id}: {} bytes in {} ms (pic0.png {})", a.len(), t.elapsed().as_millis(), if path.is_file() { "found" } else { "missing" });
	a
}

impl Default for Library {
	fn default() -> Self {
		Self::new()
	}
}

impl Library {
	pub fn new() -> Library {
		Library { thumbs: Mutex::new(HashMap::new()), arts: Default::default(), warming: Default::default() }
	}

	/// The large art of one listed game (empty for an unknown id or a game without one).
	pub fn art(&self, id: &str) -> String {
		// The id comes from the client: only a title id may become a path.
		if !is_title_id(id) {
			return String::new();
		}
		if let Some(a) = self.arts.lock().unwrap().get(id) {
			return a.clone();
		}
		let a = art_for(Path::new(APPMETA), id);
		self.arts.lock().unwrap().insert(id.to_string(), a.clone());
		a
	}

	/// Make the large art of `ids` not made yet, on one background thread (one run at a time).
	fn warm(&self, ids: Vec<String>) {
		use std::sync::atomic::Ordering;
		if self.warming.swap(true, Ordering::SeqCst) {
			return;
		}
		let (arts, warming) = (self.arts.clone(), self.warming.clone());
		std::thread::spawn(move || {
			for id in ids {
				if arts.lock().unwrap().contains_key(&id) {
					continue;
				}
				let a = art_for(Path::new(APPMETA), &id);
				arts.lock().unwrap().insert(id, a);
			}
			warming.store(false, Ordering::SeqCst);
		});
	}

	pub fn cards(&self) -> Vec<(String, String, String)> {
		let roots: Vec<&Path> = APP_ROOTS.iter().map(Path::new).collect();
		let games = scan(Path::new(APPMETA), &roots);
		self.warm(games.iter().map(|g| g.id.clone()).collect());
		let mut used = 0;
		let mut thumbs = self.thumbs.lock().unwrap();
		games
			.into_iter()
			.map(|g| {
				let image = g
					.icon
					.as_ref()
					.and_then(|p| thumbs.entry(g.id.clone()).or_insert_with(|| thumbnail(p)).clone())
					.filter(|img| {
						used += img.len();
						used <= IMAGE_BUDGET
					})
					.unwrap_or_default();
				(g.id, g.title, image)
			})
			.collect()
	}
}

#[cfg(target_os = "freebsd")]
pub mod launch {
	//! Closing the application in front and starting a title, through the system service.
	use std::ffi::{c_char, c_int, c_void, CString};
	use std::time::{Duration, Instant};

	extern "C" {
		fn kernel_dynlib_handle(pid: i32, name: *const c_char, handle: *mut u32) -> c_int;
		fn kernel_dynlib_dlsym(pid: i32, handle: u32, sym: *const c_char) -> isize;
		fn sceKernelLoadStartModule(path: *const c_char, args: usize, argp: *const c_void, flags: u32, option: *const c_void, result: *mut c_int) -> c_int;
		fn kernel_get_ucred_authid(pid: i32) -> u64;
		fn kernel_set_ucred_authid(pid: i32, authid: u64) -> i32;
		fn kernel_get_ucred_caps(pid: i32, caps: *mut u8) -> i32;
		fn kernel_set_ucred_caps(pid: i32, caps: *const u8) -> i32;
		fn getpid() -> i32;
	}

	/// The system service starts titles only for a privileged caller: while a launch runs, this process carries
	/// the debugger's id and every capability (as other homebrew launchers do), and gets its own back after.
	pub(crate) struct Privileged {
		pid: i32,
		authid: u64,
		caps: [u8; 16],
	}

	impl Privileged {
		pub(crate) fn take() -> Option<Privileged> {
			unsafe {
				let pid = getpid();
				let authid = kernel_get_ucred_authid(pid);
				let mut caps = [0u8; 16];
				if authid == 0 || kernel_get_ucred_caps(pid, caps.as_mut_ptr()) != 0 {
					log!("games: own credentials unreadable");
					return None;
				}
				let a = kernel_set_ucred_authid(pid, 0x4800_0000_0000_0006);
				let c = kernel_set_ucred_caps(pid, [0xffu8; 16].as_ptr());
				log!("games: privileged for the launch (was authid {authid:#x}): {a} {c}");
				Some(Privileged { pid, authid, caps })
			}
		}
	}

	impl Drop for Privileged {
		fn drop(&mut self) {
			unsafe {
				kernel_set_ucred_authid(self.pid, self.authid);
				kernel_set_ucred_caps(self.pid, self.caps.as_ptr());
			}
		}
	}
	#[link(name = "SceUserService")]
	extern "C" {
		fn sceUserServiceInitialize(params: *const c_void) -> c_int;
		fn sceUserServiceGetForegroundUser(user: *mut i32) -> c_int;
	}

	/// `sceLncUtilLaunchApp`'s parameters (packed, 28 bytes).
	#[repr(C, packed)]
	struct LncParam {
		size: u32,
		user: i32,
		app_opt: u32,
		crash_report: u64,
		check_flag: u64,
	}

	/// `sceSystemServiceLaunchApp`'s parameters (32 bytes).
	#[repr(C)]
	struct LaunchParam {
		size: u32,
		user: u32,
		app_opt: u32,
		crash_report: u64,
		check_flag: u32,
	}

	fn module(name: &str) -> u32 {
		let c = CString::new(name).unwrap();
		let mut h = 0u32;
		unsafe {
			if kernel_dynlib_handle(-1, c.as_ptr(), &mut h) == 0 {
				return h;
			}
			let path = CString::new(format!("/system/common/lib/{name}")).unwrap();
			let mut result: c_int = 0;
			let rc = sceKernelLoadStartModule(path.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null(), &mut result);
			log!("games: load {name}: {rc:#x}");
			if kernel_dynlib_handle(-1, c.as_ptr(), &mut h) == 0 {
				return h;
			}
		}
		0
	}

	/// A symbol of the system service (0 = not there; a small value is a failed lookup too).
	fn sym(name: &str) -> usize {
		let h = module("libSceSystemService.sprx");
		if h == 0 {
			return 0;
		}
		let c = CString::new(name).unwrap();
		let p = unsafe { kernel_dynlib_dlsym(-1, h, c.as_ptr()) };
		if p <= 0x10000 || p as u64 >= 0x0000_8000_0000_0000 {
			log!("games: {name} not found");
			0
		} else {
			p as usize
		}
	}

	/// The application in front (its app id), or none.
	fn running_app() -> Option<u32> {
		for name in ["sceSystemServiceGetAppIdOfRunningBigApp", "sceSystemServiceGetAppIdOfBigApp"] {
			let p = sym(name);
			if p != 0 {
				let f: unsafe extern "C" fn() -> c_int = unsafe { std::mem::transmute(p) };
				let id = unsafe { f() };
				return (id > 0).then_some(id as u32);
			}
		}
		None
	}

	/// The title id of the application in front (`PPSA01234`), or none: its app id matched against each
	/// process's app info (`sceKernelGetAppInfo`: app id at 0, title id at 16).
	pub fn front_title() -> Option<String> {
		#[repr(C)]
		struct AppInfo {
			app_id: u32,
			unknown1: u64,
			title_id: [u8; 14],
			unknown2: [u8; 0x3c],
		}
		extern "C" {
			fn sceKernelGetAppInfo(pid: i32, info: *mut AppInfo) -> c_int;
		}
		let app = running_app()?;
		for pid in 1..4096 {
			let mut info: AppInfo = unsafe { std::mem::zeroed() };
			if unsafe { sceKernelGetAppInfo(pid, &mut info) } != 0 || info.app_id != app {
				continue;
			}
			let end = info.title_id.iter().position(|c| *c == 0).unwrap_or(info.title_id.len());
			let id = String::from_utf8_lossy(&info.title_id[..end]).into_owned();
			return super::is_title_id(&id).then_some(id);
		}
		None
	}

	fn kill(app: u32) -> bool {
		for name in ["sceLncUtilKillApp", "sceSystemServiceKillApp"] {
			let p = sym(name);
			if p == 0 {
				continue;
			}
			let f: unsafe extern "C" fn(u32) -> c_int = unsafe { std::mem::transmute(p) };
			let rc = unsafe { f(app) };
			log!("games: {name}({app:#x}) = {rc:#x}");
			if rc == 0 {
				return true;
			}
		}
		false
	}

	fn foreground_user() -> Option<u32> {
		unsafe {
			sceUserServiceInitialize(std::ptr::null());
			let mut user = -1i32;
			(sceUserServiceGetForegroundUser(&mut user) == 0 && user > 0).then_some(user as u32)
		}
	}

	/// Starts `title`: whatever is in front is closed first. Blocks for the time that takes (seconds).
	pub fn launch(title: &str) {
		if !super::is_title_id(title) {
			log!("games: {title:?} is no title id");
			return;
		}
		if let Some(app) = running_app() {
			log!("games: closing the application in front ({app:#x}) before {title}");
			if kill(app) {
				let t = Instant::now();
				while running_app().is_some() && t.elapsed() < Duration::from_secs(15) {
					std::thread::sleep(Duration::from_millis(500));
				}
				// The system needs a moment after an application went before it starts the next.
				std::thread::sleep(Duration::from_secs(8));
			}
		}
		let user = foreground_user().unwrap_or(0);
		let id = CString::new(title).unwrap();
		let _privileged = Privileged::take();
		// The launcher library wants its own start first (as other launchers call it).
		let init = sym("sceLncUtilInitialize");
		if init != 0 {
			let f: unsafe extern "C" fn() -> c_int = unsafe { std::mem::transmute(init) };
			let rc = unsafe { f() };
			log!("games: sceLncUtilInitialize = {rc:#x}");
		}
		// The ways to ask, in order; the first that the system takes wins (a launch answers the new app id, >= 0).
		let service = sym("sceSystemServiceLaunchApp");
		let lnc = sym("sceLncUtilLaunchApp");
		let argv: [*const c_char; 1] = [std::ptr::null()];
		if service != 0 && user > 0 {
			let param = LaunchParam { size: std::mem::size_of::<LaunchParam>() as u32, user, app_opt: 0, crash_report: 0, check_flag: 0 };
			let f: unsafe extern "C" fn(*const c_char, *const *const c_char, *const LaunchParam) -> c_int = unsafe { std::mem::transmute(service) };
			let rc = unsafe { f(id.as_ptr(), argv.as_ptr(), &param) };
			log!("games: sceSystemServiceLaunchApp({title}, user {user}) = {rc:#x}");
			if rc >= 0 {
				return;
			}
		}
		if lnc != 0 {
			let param = LncParam { size: std::mem::size_of::<LncParam>() as u32, user: user as i32, app_opt: 0, crash_report: 0, check_flag: 0 };
			let f: unsafe extern "C" fn(*const c_char, *const c_char, *const LncParam) -> c_int = unsafe { std::mem::transmute(lnc) };
			for with_param in [true, false] {
				let rc = unsafe { f(id.as_ptr(), std::ptr::null(), if with_param { &param } else { std::ptr::null() }) };
				log!("games: sceLncUtilLaunchApp({title}, param {with_param}) = {rc:#x}");
				if rc >= 0 {
					return;
				}
			}
		}
		if service != 0 {
			let f: unsafe extern "C" fn(*const c_char, *const *const c_char, *const c_void) -> c_int = unsafe { std::mem::transmute(service) };
			let rc = unsafe { f(id.as_ptr(), argv.as_ptr(), std::ptr::null()) };
			log!("games: sceSystemServiceLaunchApp({title}, no param) = {rc:#x}");
		}
	}
}

/// Off the console (tests, simulator): nothing is in front.
#[cfg(not(target_os = "freebsd"))]
pub mod launch {
	pub fn front_title() -> Option<String> {
		None
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn title_ids() {
		assert!(is_title_id("PPSA01234"));
		assert!(is_title_id("CUSA00001"));
		assert!(!is_title_id("NPXS4008"));
		assert!(!is_title_id("ppsa01234"));
	}

	#[test]
	fn scan_names_and_filters() {
		let base = std::env::temp_dir().join(format!("pulsar-games-{}", std::process::id()));
		let meta = base.join("appmeta");
		let app = base.join("app");
		for id in ["PPSA00001", "CUSA00002", "NPXS40087", "PPSA78572", "PPSA00003"] {
			std::fs::create_dir_all(meta.join(id)).unwrap();
		}
		for id in ["PPSA00001", "CUSA00002", "NPXS40087", "PPSA78572"] {
			std::fs::create_dir_all(app.join(id)).unwrap();
		}
		std::fs::write(
			meta.join("PPSA00001/param.json"),
			r#"{"localizedParameters":{"defaultLanguage":"en-US","en-US":{"titleName":"Astro Bot"}}}"#,
		)
		.unwrap();
		// A minimal SFO with one TITLE entry.
		let mut sfo = b"\0PSF".to_vec();
		sfo.extend(0x101u32.to_le_bytes());
		let (keys, data) = (20 + 16, 20 + 16 + 8);
		sfo.extend((keys as u32).to_le_bytes());
		sfo.extend((data as u32).to_le_bytes());
		sfo.extend(1u32.to_le_bytes());
		sfo.extend(0u16.to_le_bytes());
		sfo.extend(0x0204u16.to_le_bytes());
		sfo.extend(11u32.to_le_bytes());
		sfo.extend(16u32.to_le_bytes());
		sfo.extend(0u32.to_le_bytes());
		sfo.extend(b"TITLE\0\0\0");
		sfo.extend(b"Bloodborne\0\0\0\0\0\0");
		std::fs::write(meta.join("CUSA00002/param.sfo"), &sfo).unwrap();
		let games = scan(&meta, &[&app]);
		let names: Vec<&str> = games.iter().map(|g| g.title.as_str()).collect();
		assert_eq!(names, ["Astro Bot", "Bloodborne"], "no system app, not Pulsar, not without its app folder");
		let _ = std::fs::remove_dir_all(&base);
	}

	/// With a real icon: `PULSAR_ICON=/path/icon0.png cargo test -p pulsar-ps5-host -- --ignored thumbnail`.
	#[test]
	#[ignore]
	fn thumbnail_of_a_real_icon() {
		let path = std::env::var("PULSAR_ICON").expect("PULSAR_ICON");
		let url = thumbnail(Path::new(&path)).expect("a thumbnail");
		assert!(url.starts_with("data:image/jpeg;base64,"));
		println!("thumbnail: {} bytes", url.len());
		assert!(url.len() < 8 * 1024, "small enough for the list");
	}

	/// A 1920x1080 noisy PNG (worst case for JPEG) becomes 640x360 art within the size limit.
	#[test]
	fn art_fits_one_datagram() {
		let dir = std::env::temp_dir().join(format!("pulsar-art-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("pic0.png");
		let (w, h) = (1920u32, 1080u32);
		let mut px = Vec::with_capacity((w * h * 3) as usize);
		let mut seed = 0x1234_5678u32;
		for i in 0..w * h {
			seed ^= seed << 13;
			seed ^= seed >> 17;
			seed ^= seed << 5;
			px.extend_from_slice(&[(i % w) as u8, (i / w) as u8, (seed & 0xff) as u8]);
		}
		let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&path).unwrap()), w, h);
		enc.set_color(png::ColorType::Rgb);
		enc.set_depth(png::BitDepth::Eight);
		enc.write_header().unwrap().write_image_data(&px).unwrap();
		let url = art(&path).expect("art");
		std::fs::remove_dir_all(&dir).ok();
		assert!(url.starts_with("data:image/jpeg;base64,"));
		assert!(url.len() <= ART_MAX * 4 / 3 + 64, "{} bytes", url.len());
	}

	/// With a real picture: `PULSAR_PIC=/path/pic0.png cargo test -p pulsar-ps5-host -- --ignored art_of_a_real`.
	#[test]
	#[ignore]
	fn art_of_a_real_picture() {
		let path = std::env::var("PULSAR_PIC").expect("PULSAR_PIC");
		let t = std::time::Instant::now();
		let url = art(Path::new(&path)).expect("art");
		println!("art: {} bytes in {:?}", url.len(), t.elapsed());
		if let Ok(out) = std::env::var("PULSAR_ART_OUT") {
			let b64 = url.trim_start_matches("data:image/jpeg;base64,");
			std::fs::write(out, b64).unwrap();
		}
	}

	#[test]
	fn base64_matches() {
		assert_eq!(base64(b"Man"), "TWFu");
		assert_eq!(base64(b"Ma"), "TWE=");
		assert_eq!(base64(b"M"), "TQ==");
	}
}
