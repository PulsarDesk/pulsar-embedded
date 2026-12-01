//! Waking this console from rest mode: its Remote Play registration, made automatically.
//!
//! A PS5 in rest mode powers up when a device on its network sends it a DDP `WAKEUP` carrying the
//! `user-credential` of a Remote Play registration (`pulsar_core::wake`). Other tools have a person pair by hand
//! (a PIN from Settings › System › Remote Play › Link Device, and the PSN account id). The payload runs on the
//! console, so it does it itself, once: it turns Remote Play on, reads the signed-in user's account id from the
//! registry, has the console make a PIN, registers with the console's own Remote Play service (TCP 9295 on this
//! console) and keeps the answer in `/data/pulsar-ps5/wake.json`. Every trusted client then gets the MAC address
//! and the credential at the start of its session (`DataMsg::WakeInfo`) and can wake the console later.
//!
//! The registration (spec: `docs/spec/wake.md`): one HTTP POST of 480 bytes of padding and an AES-128-CFB record.
//! The AES key is a slice of a fixed table ([`keys`]) at an offset the console reads out of the padding, with the
//! PIN mixed into its last four bytes; the IV is an HMAC-SHA256 of a random nonce, which travels hidden in the
//! padding. The console's reply is encrypted with the same key and IV and carries `PS5-RegistKey`.
//!
//! Everything but the console calls is portable and tested on the build host (a fake console included).

mod keys;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use aes::cipher::{BlockEncrypt, KeyInit};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The file the registration is kept in, next to the host's other files.
pub const FILE: &str = "wake.json";
/// The console's Remote Play registration port (TCP for the request, UDP for the `SRC3` search).
pub const REGIST_PORT: u16 = 9295;
/// Where a PS5 takes registrations.
const REGIST_PATH: &str = "/sie/ps5/rp/sess/rgst";
/// The Remote Play protocol version of a PS5 (another one is refused with reason 80108b11).
const RP_VERSION: &str = "1.0";
/// The client type the official Windows client sends (protocol data; the console checks it). Documented in
/// playactor and chiaki-ng's `regist.c`.
const CLIENT_TYPE: &str = "dabfa2ec873de5839bee8d3f4c0239c4282c07c25c6077a2931afcf0adc0d34f";
/// The HMAC key the PS5 registration's IV is made with (protocol data, as documented in playactor's and chiaki-ng's
/// registration crypto).
const HMAC_KEY: [u8; 16] = [0x46, 0x46, 0x87, 0xb3, 0x49, 0xca, 0x8c, 0xe8, 0x59, 0xc5, 0x27, 0x0f, 0x5d, 0x7a, 0x69, 0xd6];
const PADDING: usize = 480;
const NONCE: usize = 16;
/// The most of a reply that is read (it is a short HTTP answer).
const REPLY_MAX: usize = 64 * 1024;

/// The wake details trusted clients get: the MAC address and the credential (see [`current`]).
static CURRENT: Mutex<Option<(String, u64)>> = Mutex::new(None);

/// This console's wake details, `None` until it is registered. Cheap: the host engine asks at each session start.
pub fn current() -> Option<(String, u64)> {
	CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_current(record: &Record) {
	*CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some((record.mac.clone(), record.credential));
}

// ---------------------------------------------------------------------------------------------------------------
// The record in wake.json
// ---------------------------------------------------------------------------------------------------------------

/// What a registration leaves: `wake.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
	/// `PS5-RegistKey` as the console sent it (hex).
	pub regist_key: String,
	/// The `user-credential` of a `WAKEUP` ([`credential`] of the regist key).
	pub credential: u64,
	/// The console's MAC address, `aa:bb:cc:dd:ee:ff`.
	pub mac: String,
	/// Unix seconds.
	pub registered_at: u64,
}

impl Record {
	pub fn to_json(&self) -> String {
		serde_json::json!({
			"regist_key": self.regist_key,
			"credential": self.credential,
			"mac": self.mac,
			"registered_at": self.registered_at,
		})
		.to_string()
	}

	/// A record that holds together: a regist key whose credential is the one stored, and a MAC address.
	pub fn from_json(text: &str) -> Option<Record> {
		let v: serde_json::Value = serde_json::from_str(text).ok()?;
		let regist_key = v.get("regist_key")?.as_str()?.trim().to_string();
		let stored = v.get("credential")?.as_u64()?;
		let mac = format_mac(v.get("mac")?.as_str()?)?;
		let registered_at = v.get("registered_at").and_then(|t| t.as_u64()).unwrap_or(0);
		let credential = credential(&regist_key)?;
		(credential == stored && credential != 0).then_some(Record { regist_key, credential, mac, registered_at })
	}
}

/// The registration kept in `dir`, when there is a valid one.
pub fn load(dir: &Path) -> Option<Record> {
	Record::from_json(&std::fs::read_to_string(dir.join(FILE)).ok()?)
}

#[cfg_attr(not(target_os = "freebsd"), allow(dead_code))]
fn save(dir: &Path, record: &Record) -> std::io::Result<()> {
	let tmp = dir.join(format!("{FILE}.tmp"));
	std::fs::write(&tmp, record.to_json())?;
	std::fs::rename(&tmp, dir.join(FILE))
}

// ---------------------------------------------------------------------------------------------------------------
// Pure protocol parts
// ---------------------------------------------------------------------------------------------------------------

fn hex_decode(text: &str) -> Option<Vec<u8>> {
	let t = text.trim().as_bytes();
	if t.len() % 2 != 0 || !t.iter().all(u8::is_ascii_hexdigit) {
		return None;
	}
	t.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok()).collect()
}

/// The `user-credential` of a `PS5-RegistKey`. The console sends the key as hex of ASCII text (`"3161…"` for
/// `"1a…"`), NUL-padded; that text, read as a hex number, is the credential (as Chiaki and every other client do).
pub fn credential(regist_key_hex: &str) -> Option<u64> {
	let bytes = hex_decode(regist_key_hex)?;
	let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
	let text = std::str::from_utf8(&bytes[..end]).ok()?;
	pulsar_client_engine::pulsar_core::wake::credential_from_regist_key(text)
}

/// A MAC address as `aa:bb:cc:dd:ee:ff`, from the console's `PS5-Mac` (`5C843CA8AE72`) or a separated form.
pub fn format_mac(text: &str) -> Option<String> {
	let hex: String = text.chars().filter(|c| !matches!(c, ':' | '-' | ' ')).collect();
	let bytes = hex_decode(&hex)?;
	(bytes.len() == 6 && bytes.iter().any(|&b| b != 0)).then(|| mac_text(&bytes))
}

fn mac_text(bytes: &[u8]) -> String {
	bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// Standard base64 with padding (an account id is 8 bytes).
fn base64(bytes: &[u8]) -> String {
	const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
	let mut out = String::new();
	for chunk in bytes.chunks(3) {
		let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
		for i in 0..4 {
			if i <= chunk.len() {
				out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
			} else {
				out.push('=');
			}
		}
	}
	out
}

/// The account id as the registration sends it: base64 of its 8 bytes as the registry holds them. `None` for an
/// all-zero id (a local account that was never signed in to PSN: the console refuses it).
pub fn account_id_b64(raw: [u8; 8]) -> Option<String> {
	raw.iter().any(|&b| b != 0).then(|| base64(&raw))
}

/// The AES key: 16 bytes of [`keys::PS5_INIT_KEY`] from `offset`, 32 apart, with the PIN in the last four.
pub fn seed(pin: u32, offset: usize) -> [u8; 16] {
	let mut key: [u8; 16] = std::array::from_fn(|i| keys::PS5_INIT_KEY[(i * 0x20 + offset) % keys::PS5_INIT_KEY.len()]);
	for (i, b) in pin.to_be_bytes().into_iter().enumerate() {
		key[12 + i] ^= b;
	}
	key
}

/// The IV: HMAC-SHA256 (key [`HMAC_KEY`]) of the nonce and a big-endian counter (0 for a registration), cut to 16.
pub fn iv(nonce: &[u8; NONCE], counter: u64) -> [u8; 16] {
	let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&HMAC_KEY).expect("any key length");
	mac.update(nonce);
	mac.update(&counter.to_be_bytes());
	let digest = mac.finalize().into_bytes();
	std::array::from_fn(|i| digest[i])
}

/// The 480-byte padding with the nonce hidden in it, and the key offset the console reads from it (byte 0x18d).
/// All `'A'`, so neither offset byte (0 and 0x18d) is one the hidden nonce overwrites (0xc7..0xcf, 0x191..0x199).
fn padding(nonce: &[u8; NONCE]) -> ([u8; PADDING], usize) {
	let mut pad = [b'A'; PADDING];
	let key_offset = (pad[0x18d] & 0x1f) as usize;
	let aero_offset = (pad[0] >> 3) as usize;
	// Each nonce byte XOR a table byte, plus 0xd3 (-0x2d, the PS5's constant) and its index.
	let hidden: [u8; NONCE] = std::array::from_fn(|i| {
		(nonce[i] ^ keys::PS5_AERO_KEY[i * 0x20 + aero_offset]).wrapping_add(0xd3).wrapping_add(i as u8)
	});
	// The second half goes first: the console puts them together in this order.
	pad[0xc7..0xc7 + 8].copy_from_slice(&hidden[8..]);
	pad[0x191..0x191 + 8].copy_from_slice(&hidden[..8]);
	(pad, key_offset)
}

/// AES-128 in CFB mode with a 128-bit segment (each block of output XOR the encryption of the previous ciphertext
/// block, the IV first), in place.
fn cfb128(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8], encrypt: bool) {
	let cipher = aes::Aes128::new(key.into());
	let mut register = *iv;
	for chunk in data.chunks_mut(16) {
		let mut stream = aes::Block::from(register);
		cipher.encrypt_block(&mut stream);
		let mut next = [0u8; 16];
		for (i, b) in chunk.iter_mut().enumerate() {
			let c = if encrypt { *b ^ stream[i] } else { *b };
			*b ^= stream[i];
			next[i] = c;
		}
		register = next;
	}
}

/// A built registration: the body and the key and IV its reply is read with.
pub struct Request {
	pub body: Vec<u8>,
	pub key: [u8; 16],
	pub iv: [u8; 16],
}

/// The registration body for an account id (base64) and a PIN, with this nonce.
pub fn request(account_b64: &str, pin: u32, nonce: &[u8; NONCE]) -> Request {
	let (pad, offset) = padding(nonce);
	let key = seed(pin, offset);
	let iv = iv(nonce, 0);
	let mut record = format!("Client-Type: {CLIENT_TYPE}\r\nNp-AccountId: {account_b64}\r\n").into_bytes();
	cfb128(&key, &iv, &mut record, true);
	let mut body = pad.to_vec();
	body.extend_from_slice(&record);
	Request { body, key, iv }
}

/// The whole HTTP request for a body.
pub fn http_request(body: &[u8]) -> Vec<u8> {
	let mut out = format!(
		"POST {REGIST_PATH} HTTP/1.1\r\nHOST: 10.0.2.15\r\nUser-Agent: remoteplay Windows\r\nConnection: close\r\nContent-Length: {}\r\nRP-Version: {RP_VERSION}\r\n\r\n",
		body.len()
	)
	.into_bytes();
	out.extend_from_slice(body);
	out
}

/// An HTTP reply taken apart (header names lower case).
#[derive(Debug)]
pub struct Reply {
	pub code: u16,
	pub headers: Vec<(String, String)>,
	pub body: Vec<u8>,
}

impl Reply {
	fn header(&self, name: &str) -> Option<&str> {
		self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
	}
}

/// Where the header ends and how long the body is said to be, once the header is complete.
fn header_end(raw: &[u8]) -> Option<(usize, Option<usize>)> {
	let end = raw.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
	let head = String::from_utf8_lossy(&raw[..end]);
	let length = head.lines().find_map(|l| {
		let (k, v) = l.split_once(':')?;
		k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok())?
	});
	Some((end, length))
}

pub fn split_http(raw: &[u8]) -> Result<Reply, String> {
	let Some((end, length)) = header_end(raw) else {
		return Err(format!("the console's reply is not HTTP ({} bytes)", raw.len()));
	};
	let head = String::from_utf8_lossy(&raw[..end - 4]);
	let mut lines = head.lines();
	let status = lines.next().unwrap_or_default();
	let code = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or_else(|| format!("not an HTTP status line: {status:?}"))?;
	let headers = lines.filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))).collect();
	let mut body = raw[end..].to_vec();
	if let Some(n) = length {
		body.truncate(n);
	}
	Ok(Reply { code, headers, body })
}

/// What a refusal code means (`RP-Application-Reason`).
pub fn reason_text(code: &str) -> &'static str {
	match code.trim().to_ascii_lowercase().as_str() {
		"80108b09" => "wrong or expired PIN",
		"80108b03" => "Remote Play is not ready (off, or the user is not signed in to PSN)",
		"80108b02" => "the PSN account was refused",
		"80108b10" => "Remote Play is in use",
		"80108b15" => "Remote Play failed on the console",
		"80108b11" => "wrong Remote Play version",
		_ => "refused",
	}
}

/// The decrypted reply's fields.
#[derive(Debug, PartialEq, Eq)]
pub struct Registration {
	pub regist_key: String,
	pub mac: String,
	pub nickname: String,
}

pub fn parse_registration(plain: &[u8]) -> Result<Registration, String> {
	let text = String::from_utf8_lossy(plain);
	let mut out = Registration { regist_key: String::new(), mac: String::new(), nickname: String::new() };
	for line in text.split("\r\n") {
		let Some((k, v)) = line.split_once(':') else { continue };
		let v = v.trim().to_string();
		match k.trim() {
			"PS5-RegistKey" => out.regist_key = v,
			"PS5-Mac" => out.mac = v,
			"PS5-Nickname" => out.nickname = v,
			_ => {}
		}
	}
	if out.regist_key.is_empty() {
		// A wrong key decrypts to noise: no field at all.
		return Err("no PS5-RegistKey in the reply (it did not decrypt: wrong PIN?)".into());
	}
	Ok(out)
}

/// Decrypts and reads a successful reply's body.
pub fn read_reply(req: &Request, reply: &Reply) -> Result<Registration, String> {
	if reply.code >= 300 {
		let reason = reply.header("rp-application-reason").map(|r| format!("reason {r}: {}", reason_text(r))).unwrap_or_else(|| "no reason given".into());
		return Err(format!("registration refused: HTTP {} ({reason})", reply.code));
	}
	if reply.body.is_empty() {
		return Err(format!("HTTP {} with an empty body", reply.code));
	}
	let mut plain = reply.body.clone();
	cfb128(&req.key, &req.iv, &mut plain, false);
	parse_registration(&plain)
}

// ---------------------------------------------------------------------------------------------------------------
// The exchange (std only: a fake console in the tests stands in for the real one)
// ---------------------------------------------------------------------------------------------------------------

/// The `SRC3` datagram the console answers with `RES3`. Clients send it before registering.
fn search(udp: SocketAddr) -> Result<(), String> {
	let sock = UdpSocket::bind(("0.0.0.0", 0)).map_err(|e| format!("udp socket: {e}"))?;
	sock.set_read_timeout(Some(Duration::from_secs(3))).map_err(|e| e.to_string())?;
	sock.send_to(b"SRC3", udp).map_err(|e| format!("SRC3 to {udp}: {e}"))?;
	let mut buf = [0u8; 512];
	let (n, _) = sock.recv_from(&mut buf).map_err(|e| format!("no RES3 from {udp}: {e}"))?;
	if !buf[..n].starts_with(b"RES3") {
		return Err(format!("{udp} answered the search with {n} bytes that are not RES3"));
	}
	Ok(())
}

/// Sends the request and reads the reply: until the console hangs up, or once the body it announced is in.
/// `half_close`: end our sending side after the request (some consoles answer only then).
fn exchange(tcp: SocketAddr, req: &[u8], half_close: bool, wait: Duration) -> Result<Vec<u8>, String> {
	let mut s = TcpStream::connect_timeout(&tcp, Duration::from_secs(5)).map_err(|e| format!("connect {tcp}: {e}"))?;
	s.set_read_timeout(Some(wait)).map_err(|e| e.to_string())?;
	s.set_write_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
	s.write_all(req).map_err(|e| format!("send: {e}"))?;
	if half_close {
		let _ = s.shutdown(std::net::Shutdown::Write);
	}
	let mut raw = Vec::new();
	let mut buf = [0u8; 4096];
	loop {
		match s.read(&mut buf) {
			Ok(0) => break,
			Ok(n) => {
				raw.extend_from_slice(&buf[..n]);
				if raw.len() > REPLY_MAX {
					return Err("the reply is too large".into());
				}
				if let Some((end, Some(len))) = header_end(&raw) {
					if raw.len() >= end + len {
						break;
					}
				}
			}
			Err(e) if raw.is_empty() => return Err(format!("read: {e}")),
			Err(_) => break,
		}
	}
	Ok(raw)
}

/// One registration with the console's Remote Play service at `tcp` (search at `udp`).
pub fn register_at(tcp: SocketAddr, udp: SocketAddr, account_b64: &str, pin: u32, nonce: &[u8; NONCE]) -> Result<Registration, String> {
	if let Err(e) = search(udp) {
		// Logged, not fatal: the console may still take the request.
		log!("wake: search: {e}");
	}
	let req = request(account_b64, pin, nonce);
	let wire = http_request(&req.body);
	let raw = match exchange(tcp, &wire, false, Duration::from_secs(10)) {
		Ok(raw) if !raw.is_empty() => raw,
		Err(e) if e.starts_with("connect") => return Err(e),
		other => {
			log!("wake: no answer with our side open ({}); again with a half-close", other.err().unwrap_or_else(|| "empty".into()));
			exchange(tcp, &wire, true, Duration::from_secs(20))?
		}
	};
	let reply = split_http(&raw)?;
	log!("wake: the console answered HTTP {} ({} bytes of body)", reply.code, reply.body.len());
	read_reply(&req, &reply)
}

/// The waits before each registration attempt of one payload run (the first lets the console finish starting).
pub const ATTEMPT_DELAYS: [Duration; 4] = [Duration::from_secs(10), Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(900)];

// ---------------------------------------------------------------------------------------------------------------
// Start
// ---------------------------------------------------------------------------------------------------------------

/// At payload start: the kept registration, or (on the console) a thread that makes one. Never blocks.
pub fn start(dir: &Path) {
	if let Some(record) = load(dir) {
		log!("wake: registered (credential kept in {FILE}), MAC {}", record.mac);
		set_current(&record);
		return;
	}
	log!("wake: no valid {FILE}: registering with the console's Remote Play");
	#[cfg(target_os = "freebsd")]
	{
		let dir = dir.to_path_buf();
		let spawned = std::thread::Builder::new().name("wake".into()).spawn(move || console::run(&dir));
		if let Err(e) = spawned {
			log!("wake: thread: {e}");
		}
	}
}

#[cfg(target_os = "freebsd")]
mod console {
	//! The console's half: the registry, the user service, `libSceRemoteplay`, the network interfaces.
	use std::ffi::{c_char, c_int, c_void, CString};
	use std::path::Path;
	use std::sync::OnceLock;

	use super::*;

	extern "C" {
		fn kernel_dynlib_handle(pid: i32, name: *const c_char, handle: *mut u32) -> c_int;
		fn kernel_dynlib_dlsym(pid: i32, handle: u32, sym: *const c_char) -> isize;
		fn sceKernelLoadStartModule(path: *const c_char, args: usize, argp: *const c_void, flags: u32, option: *const c_void, result: *mut c_int) -> c_int;
	}

	/// The system-wide "Enable Remote Play" switch (`SCE_REGMGR_ENT_KEY_REMOTEPLAY_rp_enable`, as named in
	/// ps5-payload-dev's regmgr tables). While it is 0 a PIN cannot be used.
	const RP_ENABLE: u32 = 1_098_973_184;
	/// `sceRemoteplayInitialize`'s "already initialised": ready.
	const RP_ALREADY_UP: u32 = 0x80FC_0003;

	/// Sony's registry entry number of a per-user key: `(slot - 1) * 65536 + base`, slots 1 to 16.
	fn user_key(base: u32, slot: u32) -> u32 {
		(slot - 1) * 65_536 + base
	}
	/// The user id held in a user slot.
	const USER_ID_BASE: u32 = 125_829_376;
	/// The slot's PSN account id: 8 bytes (binary).
	const ACCOUNT_ID_BASE: u32 = 125_830_400;

	fn module(file: &str, dirs: &[&str]) -> Option<u32> {
		let name = CString::new(file).ok()?;
		let mut h = 0u32;
		unsafe {
			if kernel_dynlib_handle(-1, name.as_ptr(), &mut h) == 0 {
				return Some(h);
			}
			for dir in dirs {
				let path = CString::new(format!("{dir}/{file}")).ok()?;
				let mut result: c_int = 0;
				let rc = sceKernelLoadStartModule(path.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null(), &mut result);
				log!("wake: load {dir}/{file}: {rc:#x}");
				if kernel_dynlib_handle(-1, name.as_ptr(), &mut h) == 0 {
					return Some(h);
				}
				if rc > 0 {
					return Some(rc as u32);
				}
			}
		}
		None
	}

	fn sym(h: u32, name: &str) -> Result<usize, String> {
		let c = CString::new(name).map_err(|_| name.to_string())?;
		let p = unsafe { kernel_dynlib_dlsym(-1, h, c.as_ptr()) };
		if p <= 0x10000 || p as u64 >= 0x0000_8000_0000_0000 {
			return Err(format!("{name} not found"));
		}
		Ok(p as usize)
	}

	struct Registry {
		get_int: unsafe extern "C" fn(u32, *mut i32) -> i32,
		set_int: unsafe extern "C" fn(u32, i32) -> i32,
		get_bin: unsafe extern "C" fn(u32, *mut u8, usize) -> i32,
	}

	impl Registry {
		fn get_int(&self, key: u32) -> Result<i32, u32> {
			let mut v = 0i32;
			let rc = unsafe { (self.get_int)(key, &mut v) };
			if rc == 0 {
				Ok(v)
			} else {
				Err(rc as u32)
			}
		}
		fn set_int(&self, key: u32, value: i32) -> Result<(), u32> {
			match unsafe { (self.set_int)(key, value) } {
				0 => Ok(()),
				rc => Err(rc as u32),
			}
		}
		fn get_bin<const N: usize>(&self, key: u32) -> Result<[u8; N], u32> {
			let mut v = [0u8; N];
			match unsafe { (self.get_bin)(key, v.as_mut_ptr(), N) } {
				0 => Ok(v),
				rc => Err(rc as u32),
			}
		}
	}

	struct Remoteplay {
		init: unsafe extern "C" fn(*const c_void, usize) -> i32,
		gen_pin: unsafe extern "C" fn(*mut u32) -> i32,
		confirm: unsafe extern "C" fn(*mut u32, *mut u32) -> i32,
		pin_error: Option<unsafe extern "C" fn(i32) -> i32>,
	}

	fn registry() -> Result<&'static Registry, String> {
		static R: OnceLock<Result<Registry, String>> = OnceLock::new();
		R.get_or_init(|| {
			let h = module("libSceRegMgr.sprx", &["/system/common/lib", "/system/priv/lib"]).ok_or("libSceRegMgr not loaded")?;
			unsafe {
				Ok(Registry {
					get_int: std::mem::transmute::<usize, _>(sym(h, "sceRegMgrGetInt")?),
					set_int: std::mem::transmute::<usize, _>(sym(h, "sceRegMgrSetInt")?),
					get_bin: std::mem::transmute::<usize, _>(sym(h, "sceRegMgrGetBin")?),
				})
			}
		})
		.as_ref()
		.map_err(|e| e.clone())
	}

	fn remoteplay() -> Result<&'static Remoteplay, String> {
		static R: OnceLock<Result<Remoteplay, String>> = OnceLock::new();
		R.get_or_init(|| {
			let h = module("libSceRemoteplay.sprx", &["/system/common/lib", "/system_ex/common/lib", "/system/priv/lib"]).ok_or("libSceRemoteplay not loaded")?;
			unsafe {
				Ok(Remoteplay {
					init: std::mem::transmute::<usize, _>(sym(h, "sceRemoteplayInitialize")?),
					gen_pin: std::mem::transmute::<usize, _>(sym(h, "sceRemoteplayGeneratePinCode")?),
					confirm: std::mem::transmute::<usize, _>(sym(h, "sceRemoteplayConfirmDeviceRegist")?),
					pin_error: sym(h, "sceRemoteplayNotifyPinCodeError").ok().map(|p| std::mem::transmute::<usize, _>(p)),
				})
			}
		})
		.as_ref()
		.map_err(|e| e.clone())
	}

	/// `f`, and once more with the debugger's credentials when it fails (system settings and Sony's services may
	/// want a privileged caller; the payload does not run as one).
	fn with_rights<T>(what: &str, f: impl Fn() -> Result<T, String>) -> Result<T, String> {
		match f() {
			Ok(v) => Ok(v),
			Err(e) => {
				log!("wake: {what}: {e}; again with privileges");
				let _rights = crate::games::launch::Privileged::take();
				f()
			}
		}
	}

	/// The network interfaces' MAC addresses (`getifaddrs`, `AF_LINK`): name and address.
	fn interface_macs() -> Vec<(String, String)> {
		let mut out = Vec::new();
		unsafe {
			let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
			if libc::getifaddrs(&mut list) != 0 {
				log!("wake: getifaddrs failed: {}", std::io::Error::last_os_error());
				return out;
			}
			let mut it = list;
			while !it.is_null() {
				let a = (*it).ifa_addr;
				if !a.is_null() && (*a).sa_family as i32 == libc::AF_LINK {
					let dl = a as *const libc::sockaddr_dl;
					let (nlen, alen) = ((*dl).sdl_nlen as usize, (*dl).sdl_alen as usize);
					if alen == 6 {
						let data = std::ptr::addr_of!((*dl).sdl_data) as *const u8;
						let mac = std::slice::from_raw_parts(data.add(nlen), 6);
						if mac.iter().any(|&b| b != 0) {
							let name = std::ffi::CStr::from_ptr((*it).ifa_name).to_string_lossy().into_owned();
							out.push((name, mac_text(mac)));
						}
					}
				}
				it = (*it).ifa_next;
			}
			libc::freeifaddrs(list);
		}
		out
	}

	/// Remote Play on (it is a precondition of the PIN).
	fn enable_remote_play(reg: &Registry) -> Result<(), String> {
		let now = reg.get_int(RP_ENABLE).map_err(|rc| format!("reading rp_enable: {rc:#x}"))?;
		log!("wake: Remote Play is {}", if now == 1 { "on" } else { "off: turning it on" });
		if now != 1 {
			reg.set_int(RP_ENABLE, 1).map_err(|rc| format!("setting rp_enable: {rc:#x}"))?;
			let after = reg.get_int(RP_ENABLE).map_err(|rc| format!("re-reading rp_enable: {rc:#x}"))?;
			if after != 1 {
				return Err(format!("rp_enable stays {after}"));
			}
			log!("wake: Remote Play turned on");
		}
		Ok(())
	}

	/// The registry slot (1-16) of a user id.
	fn slot_of(reg: &Registry, user: u32) -> Option<u32> {
		(1..=16).find(|&slot| reg.get_int(user_key(USER_ID_BASE, slot)).is_ok_and(|id| id as u32 == user))
	}

	/// The account id (base64) of the user in front, else of the first signed-in user with a PSN account.
	fn account(reg: &Registry) -> Result<String, String> {
		let front = ps5_input::user::foreground().map_err(|e| format!("foreground user: {e:?}"))?;
		let signed_in = ps5_input::user::signed_in().map_err(|e| format!("signed-in users: {e:?}"))?;
		log!("wake: user in front {front:x?}, signed in {signed_in:x?}");
		for (user, via) in front.into_iter().map(|u| (u, "front")).chain(signed_in.into_iter().map(|u| (u, "signed in"))) {
			let Some(slot) = slot_of(reg, user) else {
				log!("wake: user {user:#x} has no registry slot");
				continue;
			};
			match reg.get_bin::<8>(user_key(ACCOUNT_ID_BASE, slot)) {
				Ok(raw) => match account_id_b64(raw) {
					Some(b64) => {
						log!("wake: account of user {user:#x} ({via}, slot {slot})");
						return Ok(b64);
					}
					None => log!("wake: user {user:#x} (slot {slot}) has no PSN account id (a local account: sign it in to PSN, or np-fake-signin)"),
				},
				Err(rc) => log!("wake: account id of slot {slot}: {rc:#x}"),
			}
		}
		Err("no signed-in user with a PSN account id".into())
	}

	fn make_pin(rp: &Remoteplay) -> Result<u32, String> {
		let rc = unsafe { (rp.init)(std::ptr::null(), 0) } as u32;
		log!("wake: sceRemoteplayInitialize {rc:#x}");
		if rc != 0 && rc != RP_ALREADY_UP {
			return Err(format!("sceRemoteplayInitialize {rc:#x}"));
		}
		let mut pin = 0u32;
		let rc = unsafe { (rp.gen_pin)(&mut pin) } as u32;
		// Never the PIN itself.
		log!("wake: sceRemoteplayGeneratePinCode {rc:#x}");
		if rc != 0 || pin == 0 {
			return Err(format!("sceRemoteplayGeneratePinCode {rc:#x}"));
		}
		Ok(pin)
	}

	/// Whether the console took the registration (status 2 = a device was registered; 3 = failed, 4 = aborted).
	/// Asked only after the exchange: asked before, it settles the pending registration and the request is then
	/// refused (80108b03).
	fn confirm(rp: &Remoteplay) {
		let (mut status, mut err) = (0u32, 0u32);
		let rc = unsafe { (rp.confirm)(&mut status, &mut err) } as u32;
		log!("wake: sceRemoteplayConfirmDeviceRegist {rc:#x}, status {status}, error {err:#x}");
	}

	fn drop_pin(rp: &Remoteplay) {
		if let Some(f) = rp.pin_error {
			let rc = unsafe { f(1) } as u32;
			log!("wake: sceRemoteplayNotifyPinCodeError {rc:#x}");
		}
	}

	fn attempt(dir: &Path) -> Result<Record, String> {
		let macs = interface_macs();
		log!("wake: interfaces {macs:?}");
		let reg = registry()?;
		with_rights("Remote Play switch", || enable_remote_play(reg))?;
		// Not set: "Enable turning on PS5 from the network" (Settings › System › Power Saving › Features Available
		// in Rest Mode). Its registry key is not known to us; the user turns it on once.
		let account = with_rights("account id", || account(reg))?;
		let rp = remoteplay()?;
		let pin = with_rights("PIN", || make_pin(rp))?;
		let nonce: [u8; 16] = rand::random();
		let mut result = register_at(
			SocketAddr::from(([127, 0, 0, 1], REGIST_PORT)),
			SocketAddr::from(([127, 0, 0, 1], REGIST_PORT)),
			&account,
			pin,
			&nonce,
		);
		if let (Err(e), Some(ip)) = (&result, crate::payload::local_ip()) {
			// The service may listen on the LAN address only.
			log!("wake: on loopback: {e}; on {ip}");
			result = register_at(SocketAddr::new(ip, REGIST_PORT), SocketAddr::new(ip, REGIST_PORT), &account, pin, &nonce);
		}
		confirm(rp);
		let reg_answer = match result {
			Ok(r) => r,
			Err(e) => {
				drop_pin(rp);
				return Err(e);
			}
		};
		let credential = credential(&reg_answer.regist_key).ok_or("the regist key does not give a credential")?;
		let mac = format_mac(&reg_answer.mac)
			.or_else(|| {
				log!("wake: the reply has no usable PS5-Mac: the interface's");
				macs.iter().find(|(n, _)| !n.starts_with("lo")).map(|(_, m)| m.clone())
			})
			.ok_or("no MAC address")?;
		let registered_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
		let record = Record { regist_key: reg_answer.regist_key, credential, mac, registered_at };
		save(dir, &record).map_err(|e| format!("writing {FILE}: {e}"))?;
		log!("wake: registered with {:?} (MAC {}), kept in {FILE}", reg_answer.nickname, record.mac);
		Ok(record)
	}

	pub(super) fn run(dir: &Path) {
		for (n, delay) in ATTEMPT_DELAYS.iter().enumerate() {
			std::thread::sleep(*delay);
			match attempt(dir) {
				Ok(record) => {
					set_current(&record);
					return;
				}
				Err(e) => log!("wake: attempt {} of {} failed: {e}", n + 1, ATTEMPT_DELAYS.len()),
			}
		}
		log!("wake: not registered; trying again at the next start");
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn hex(s: &str) -> Vec<u8> {
		hex_decode(s).unwrap()
	}

	/// NIST SP 800-38A, F.3.13 / F.3.14 (CFB128-AES128).
	#[test]
	fn cfb128_matches_nist() {
		let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
		let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
		let plain = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710");
		let cipher = hex("3b3fd92eb72dad20333449f8e83cfb4ac8a64537a0b3a93fcde3cdad9f1ce58b26751f67a3cbb140b1808cf187a4f4dfc04b05357c5d1c0eeac4c66f9ff7f2e6");
		let mut data = plain.clone();
		cfb128(&key, &iv, &mut data, true);
		assert_eq!(data, cipher);
		cfb128(&key, &iv, &mut data, false);
		assert_eq!(data, plain);
		// A part block (the record is never a whole number of blocks).
		let mut part = plain[..21].to_vec();
		cfb128(&key, &iv, &mut part, true);
		assert_eq!(part, cipher[..21]);
	}

	/// Vectors of playactor's test suite (the reference registration implementation).
	#[test]
	fn seed_and_iv_match_the_reference() {
		assert_eq!(seed(78_703_893, 0x1e), [0xe2, 0x9d, 0x64, 0x4c, 0x14, 0x1b, 0x9d, 0x61, 0x74, 0x31, 0xa5, 0x6d, 0x34, 0xcf, 0xc1, 0x7f]);
		let nonce = [0x3e, 0x7e, 0x7a, 0x82, 0x59, 0x73, 0xad, 0xab, 0x2f, 0x69, 0x43, 0x46, 0xbd, 0x44, 0xda, 0xb5];
		assert_eq!(iv(&nonce, 0), [0x90, 0x44, 0x40, 0x82, 0x73, 0xf8, 0x04, 0x4d, 0xca, 0x76, 0x7b, 0x5a, 0x16, 0x39, 0x4d, 0x64]);
		// The PIN touches the last four bytes only.
		assert_eq!(seed(0, 1)[..12], seed(12_345_678, 1)[..12]);
		assert_ne!(seed(0, 1)[12..], seed(12_345_678, 1)[12..]);
	}

	#[test]
	fn the_padding_hides_the_nonce_and_keeps_the_offsets() {
		let nonce = [7u8; 16];
		let (pad, offset) = padding(&nonce);
		assert_eq!((pad[0], pad[0x18d]), (b'A', b'A'));
		assert_eq!(offset, (b'A' & 0x1f) as usize);
		assert_ne!(&pad[0xc7..0xcf], b"AAAAAAAA");
		assert_ne!(&pad[0x191..0x199], b"AAAAAAAA");
		// The console's inverse gives the nonce back.
		let aero = (pad[0] >> 3) as usize;
		let hidden: Vec<u8> = pad[0x191..0x199].iter().chain(&pad[0xc7..0xcf]).copied().collect();
		let back: Vec<u8> = (0..16).map(|i| hidden[i].wrapping_sub(i as u8).wrapping_sub(0xd3) ^ keys::PS5_AERO_KEY[i * 0x20 + aero]).collect();
		assert_eq!(back, nonce);
	}

	#[test]
	fn the_request_is_padding_then_the_encrypted_record() {
		let nonce = [9u8; 16];
		let req = request("iHdmVUQzIhE=", 99_887_766, &nonce);
		assert_eq!(req.body.len(), PADDING + "Client-Type: \r\nNp-AccountId: iHdmVUQzIhE=\r\n".len() + CLIENT_TYPE.len());
		let mut record = req.body[PADDING..].to_vec();
		assert!(!String::from_utf8_lossy(&record).contains("Np-AccountId"));
		cfb128(&req.key, &req.iv, &mut record, false);
		assert_eq!(String::from_utf8(record).unwrap(), format!("Client-Type: {CLIENT_TYPE}\r\nNp-AccountId: iHdmVUQzIhE=\r\n"));
		let wire = String::from_utf8_lossy(&http_request(&req.body)).into_owned();
		assert!(wire.starts_with("POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\n"));
		assert!(wire.contains(&format!("Content-Length: {}\r\n", req.body.len())));
		assert!(wire.contains("RP-Version: 1.0\r\n\r\n"));
	}

	#[test]
	fn account_ids_and_macs() {
		assert_eq!(account_id_b64([0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]).as_deref(), Some("iHdmVUQzIhE="));
		assert_eq!(account_id_b64([0; 8]), None);
		assert_eq!(base64(b"f"), "Zg==");
		assert_eq!(base64(b"fo"), "Zm8=");
		assert_eq!(base64(b"foobar"), "Zm9vYmFy");
		assert_eq!(format_mac("5C843CA8AE72").as_deref(), Some("5c:84:3c:a8:ae:72"));
		assert_eq!(format_mac("5c:84:3c:a8:ae:72").as_deref(), Some("5c:84:3c:a8:ae:72"));
		assert_eq!(format_mac("000000000000"), None);
		assert_eq!(format_mac("5C843CA8AE"), None);
	}

	#[test]
	fn the_credential_of_a_regist_key() {
		// "1a2b3c4d" as ASCII, in hex, NUL-padded to 16 bytes: what the console sends.
		let mut bytes = b"1a2b3c4d".to_vec();
		assert_eq!(credential(&bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()), Some(0x1a2b_3c4d));
		bytes.resize(16, 0);
		assert_eq!(credential(&bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()), Some(0x1a2b_3c4d));
		assert_eq!(credential("3161326233633464"), Some(0x1a2b_3c4d));
		assert_eq!(credential(""), None);
		assert_eq!(credential("zz"), None);
		assert_eq!(credential("ffffffff"), None);
	}

	#[test]
	fn replies() {
		let r = split_http(b"HTTP/1.1 200 OK\r\nRP-Version: 1.0\r\nContent-Length: 3\r\n\r\nabcdef").unwrap();
		assert_eq!((r.code, r.body.as_slice()), (200, &b"abc"[..]));
		assert!(split_http(b"junk").is_err());
		let refused = split_http(b"HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108b09\r\n\r\n").unwrap();
		let req = request("iHdmVUQzIhE=", 1, &[0; 16]);
		let e = read_reply(&req, &refused).unwrap_err();
		assert!(e.contains("403") && e.contains("80108b09") && e.contains("PIN"), "{e}");
		let p = parse_registration(b"PS5-RegistKey: 3161326233633464\r\nRP-Key: 00\r\nPS5-Mac: 5C843CA8AE72\r\nPS5-Nickname: PS5-123\r\n").unwrap();
		assert_eq!(p, Registration { regist_key: "3161326233633464".into(), mac: "5C843CA8AE72".into(), nickname: "PS5-123".into() });
		assert!(parse_registration(&[0xff; 40]).is_err());
	}

	#[test]
	fn records() {
		let r = Record { regist_key: "3161326233633464".into(), credential: 0x1a2b_3c4d, mac: "5c:84:3c:a8:ae:72".into(), registered_at: 7 };
		assert_eq!(Record::from_json(&r.to_json()), Some(r.clone()));
		// A credential that is not the key's, or a missing MAC: not valid.
		let mut bad = r.clone();
		bad.credential = 1;
		assert_eq!(Record::from_json(&bad.to_json()), None);
		assert_eq!(Record::from_json(r#"{"regist_key":"3161326233633464","credential":439041101}"#), None);
		assert_eq!(Record::from_json("{}"), None);
		let dir = std::env::temp_dir().join(format!("pulsar-wake-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		assert_eq!(load(&dir), None);
		save(&dir, &r).unwrap();
		assert_eq!(load(&dir), Some(r));
		std::fs::remove_dir_all(&dir).unwrap();
	}

	/// A whole registration against a fake console on loopback: search, request, encrypted reply.
	#[test]
	fn a_registration_against_a_fake_console() {
		let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
		let (tcp_addr, udp_addr) = (tcp.local_addr().unwrap(), udp.local_addr().unwrap());
		let (pin, nonce) = (12_345_678u32, [5u8; 16]);
		let console = std::thread::spawn(move || {
			let mut buf = [0u8; 16];
			let (n, from) = udp.recv_from(&mut buf).unwrap();
			assert_eq!(&buf[..n], b"SRC3");
			udp.send_to(b"RES3", from).unwrap();
			let (mut s, _) = tcp.accept().unwrap();
			let mut raw = Vec::new();
			let mut chunk = [0u8; 4096];
			loop {
				let n = s.read(&mut chunk).unwrap();
				raw.extend_from_slice(&chunk[..n]);
				if let Some((end, Some(len))) = header_end(&raw) {
					if raw.len() >= end + len {
						break;
					}
				}
			}
			let (end, _) = header_end(&raw).unwrap();
			let body = &raw[end..];
			// The console's side: the key offset from the padding, the nonce from its hiding places.
			let offset = (body[0x18d] & 0x1f) as usize;
			let aero = (body[0] >> 3) as usize;
			let hidden: Vec<u8> = body[0x191..0x199].iter().chain(&body[0xc7..0xcf]).copied().collect();
			let nonce: [u8; 16] = std::array::from_fn(|i| hidden[i].wrapping_sub(i as u8).wrapping_sub(0xd3) ^ keys::PS5_AERO_KEY[i * 0x20 + aero]);
			let (key, iv) = (seed(pin, offset), iv(&nonce, 0));
			let mut record = body[PADDING..].to_vec();
			cfb128(&key, &iv, &mut record, false);
			assert!(String::from_utf8_lossy(&record).contains("Np-AccountId: iHdmVUQzIhE=\r\n"));
			let mut answer = b"PS5-RegistKey: 3161326233633464\r\nPS5-Mac: 5C843CA8AE72\r\nPS5-Nickname: PS5-123\r\n".to_vec();
			cfb128(&key, &iv, &mut answer, true);
			s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", answer.len()).as_bytes()).unwrap();
			s.write_all(&answer).unwrap();
			// Stays open: the reply is complete by its length.
			std::thread::sleep(Duration::from_millis(300));
		});
		let r = register_at(tcp_addr, udp_addr, "iHdmVUQzIhE=", pin, &nonce).unwrap();
		console.join().unwrap();
		assert_eq!(credential(&r.regist_key), Some(0x1a2b_3c4d));
		assert_eq!(format_mac(&r.mac).as_deref(), Some("5c:84:3c:a8:ae:72"));
	}
}
