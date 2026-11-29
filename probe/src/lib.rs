//! Pulsar PS5 feasibility probe.
//!
//! Exercises the parts of Rust std and pulsar-core's dependency stack that a PS5 host needs,
//! then writes a report to `/data/pulsar-ps5/probe.log`. `ps5sys/ps5_main.c` calls `pulsar_main`
//! and shows the summary line as a console notification.

use std::ffi::c_char;
use std::fmt::Write as _;
use std::io::Write as _;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

type Res = Result<String, String>;

struct Report {
	text: String,
	ok: u32,
	fail: u32,
}

impl Report {
	fn step(&mut self, name: &str, f: impl FnOnce() -> Res) {
		// Mark the step on disk first: a crash inside it leaves "RUN <name>" as the last line.
		write_log(&format!("{}RUN  {name}\n", self.text));
		let t = Instant::now();
		let r = f();
		let ms = t.elapsed().as_secs_f64() * 1000.0;
		match r {
			Ok(detail) => {
				self.ok += 1;
				let _ = writeln!(self.text, "OK   {name} ({ms:.1} ms): {detail}");
			}
			Err(e) => {
				self.fail += 1;
				let _ = writeln!(self.text, "FAIL {name} ({ms:.1} ms): {e}");
			}
		}
		// Flush after every step so a crash still leaves the steps before it on disk.
		write_log(&self.text);
	}
}

fn write_log(text: &str) {
	let _ = std::fs::create_dir_all("/data/pulsar-ps5");
	if let Ok(mut f) = std::fs::File::create("/data/pulsar-ps5/probe.log") {
		let _ = f.write_all(text.as_bytes());
	}
}

fn rand32() -> Result<[u8; 32], String> {
	let mut b = [0u8; 32];
	getrandom::fill(&mut b).map_err(|e| format!("getrandom: {e}"))?;
	Ok(b)
}

thread_local! {
	static TLS_COUNTER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn probe_threads() -> Res {
	let shared = Arc::new(Mutex::new(0u64));
	let total = Arc::new(AtomicU64::new(0));
	let mut hs = Vec::new();
	for i in 0..8u64 {
		let (shared, total) = (shared.clone(), total.clone());
		hs.push(
			std::thread::Builder::new()
				.name(format!("probe-{i}"))
				.spawn(move || {
					for _ in 0..10_000 {
						TLS_COUNTER.with(|c| c.set(c.get() + 1));
						*shared.lock().unwrap() += 1;
					}
					total.fetch_add(TLS_COUNTER.with(|c| c.get()), Ordering::Relaxed);
				})
				.map_err(|e| format!("spawn: {e}"))?,
		);
	}
	for h in hs {
		h.join().map_err(|_| "join panicked".to_string())?;
	}
	let m = *shared.lock().unwrap();
	let t = total.load(Ordering::Relaxed);
	if m != 80_000 || t != 80_000 {
		return Err(format!("mutex={m} tls={t}, want 80000"));
	}
	Ok(format!("8 threads, mutex+TLS=80000, cpus={:?}", std::thread::available_parallelism().map(|n| n.get())))
}

fn probe_time() -> Res {
	let wall = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?;
	let t = Instant::now();
	std::thread::sleep(Duration::from_millis(5));
	let slept = t.elapsed();
	// Timer resolution: smallest non-zero Instant step.
	let mut min = Duration::MAX;
	for _ in 0..1000 {
		let a = Instant::now();
		let mut b = Instant::now();
		while b == a {
			b = Instant::now();
		}
		min = min.min(b - a);
	}
	Ok(format!("unix={}s sleep(5ms)={:.2}ms instant_res={}ns", wall.as_secs(), slept.as_secs_f64() * 1000.0, min.as_nanos()))
}

fn probe_udp() -> Res {
	let a = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("bind a: {e}"))?;
	let b = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("bind b: {e}"))?;
	b.set_read_timeout(Some(Duration::from_secs(2))).map_err(|e| e.to_string())?;
	let dst = b.local_addr().map_err(|e| e.to_string())?;
	let pkt = [0xA5u8; 1200];
	let n = 20_000;
	let t = Instant::now();
	let mut got = 0;
	let mut buf = [0u8; 1500];
	for _ in 0..n {
		a.send_to(&pkt, dst).map_err(|e| format!("send: {e}"))?;
		if b.recv_from(&mut buf).is_ok() {
			got += 1;
		}
	}
	let s = t.elapsed().as_secs_f64();
	Ok(format!(
		"loopback {got}/{n} x1200B, {:.0} pkt/s ({:.0} Mbit/s), a={:?}",
		got as f64 / s,
		got as f64 * 1200.0 * 8.0 / s / 1e6,
		a.local_addr().ok()
	))
}

/// What mio needs from kqueue: the queue, EVFILT_READ on a socket, and EVFILT_USER (its waker).
fn probe_kqueue() -> Res {
	fn ev(ident: usize, filter: i16, flags: u16, fflags: u32) -> libc::kevent {
		// SAFETY: kevent is plain data; all-zero is a valid value.
		let mut e: libc::kevent = unsafe { std::mem::zeroed() };
		e.ident = ident;
		e.filter = filter;
		e.flags = flags;
		e.fflags = fflags;
		e
	}
	let errno = || std::io::Error::last_os_error();
	// SAFETY: plain syscalls on descriptors this function owns.
	unsafe {
		let kq = libc::kqueue();
		if kq < 0 {
			return Err(format!("kqueue(): {}", errno()));
		}
		let mut out = Vec::new();
		let cloexec = libc::fcntl(kq, libc::F_SETFD, libc::FD_CLOEXEC);
		out.push(format!("cloexec={}", if cloexec < 0 { errno().to_string() } else { "ok".into() }));
		let sock = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
		use std::os::fd::AsRawFd;
		let ch = [ev(sock.as_raw_fd() as usize, libc::EVFILT_READ, libc::EV_ADD | libc::EV_CLEAR, 0)];
		let r = libc::kevent(kq, ch.as_ptr(), 1, std::ptr::null_mut(), 0, std::ptr::null());
		out.push(format!("read={}", if r < 0 { errno().to_string() } else { "ok".into() }));
		// mio's waker: EV_ADD|EV_CLEAR|EV_RECEIPT on EVFILT_USER.
		let mut res = [ev(0, 0, 0, 0)];
		let ch = [ev(0x7fff, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT, 0)];
		let r = libc::kevent(kq, ch.as_ptr(), 1, res.as_mut_ptr(), 1, std::ptr::null());
		let user_err = if r < 0 { errno().to_string() } else if res[0].flags & libc::EV_ERROR != 0 && res[0].data != 0 { format!("EV_ERROR data={}", res[0].data) } else { "ok".into() };
		out.push(format!("user_add={user_err}"));
		// Same without EV_RECEIPT.
		let ch = [ev(0x7ffe, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR, 0)];
		let r = libc::kevent(kq, ch.as_ptr(), 1, std::ptr::null_mut(), 0, std::ptr::null());
		out.push(format!("user_add_norcpt={}", if r < 0 { errno().to_string() } else { "ok".into() }));
		let ch = [ev(0x7ffe, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER)];
		let r = libc::kevent(kq, ch.as_ptr(), 1, std::ptr::null_mut(), 0, std::ptr::null());
		out.push(format!("user_trigger={}", if r < 0 { errno().to_string() } else { "ok".into() }));
		let mut evs = [ev(0, 0, 0, 0); 4];
		let ts = libc::timespec { tv_sec: 0, tv_nsec: 50_000_000 };
		let n = libc::kevent(kq, std::ptr::null(), 0, evs.as_mut_ptr(), 4, &ts);
		out.push(format!("wait={}", if n < 0 { errno().to_string() } else { format!("{n} ev, filter0={}", evs[0].filter) }));
		out.push(format!("sizeof_kevent={}", std::mem::size_of::<libc::kevent>()));
		// Read readiness: a datagram to the registered socket must raise EVFILT_READ.
		let tx = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
		tx.send_to(b"ping", sock.local_addr().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
		let mut evs = [ev(0, 0, 0, 0); 4];
		let n = libc::kevent(kq, std::ptr::null(), 0, evs.as_mut_ptr(), 4, &ts);
		out.push(format!(
			"read_wait={}",
			if n < 0 { errno().to_string() } else { format!("{n} ev [{}]", evs[..n.max(0) as usize].iter().map(|e| format!("id={} f={} fl={:#x} d={}", e.ident, e.filter, e.flags, e.data)).collect::<Vec<_>>().join(",")) }
		));
		// mio registers READ+WRITE in one call with EV_RECEIPT.
		let fd = sock.as_raw_fd() as usize;
		let mut two = [
			ev(fd, libc::EVFILT_READ, libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT, 0),
			ev(fd, libc::EVFILT_WRITE, libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT, 0),
		];
		let r = libc::kevent(kq, two.as_ptr(), 2, two.as_mut_ptr(), 2, std::ptr::null());
		out.push(format!("rw_receipt={}", if r < 0 { errno().to_string() } else { format!("r={r} [{:#x}/{} {:#x}/{}]", two[0].flags, two[0].data, two[1].flags, two[1].data) }));
		tx.send_to(b"ping2", sock.local_addr().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
		let mut evs = [ev(0, 0, 0, 0); 4];
		let n = libc::kevent(kq, std::ptr::null(), 0, evs.as_mut_ptr(), 4, &ts);
		out.push(format!(
			"rw_wait={}",
			if n < 0 { errno().to_string() } else { format!("{n} ev [{}]", evs[..n.max(0) as usize].iter().map(|e| format!("id={} f={} d={}", e.ident, e.filter, e.data)).collect::<Vec<_>>().join(",")) }
		));
		// mio's exact waker call: ident 0, udata = token.
		let mut w = [ev(0, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT, 0)];
		w[0].udata = 1 as *mut _;
		let r = libc::kevent(kq, w.as_ptr(), 1, w.as_mut_ptr(), 1, std::ptr::null());
		out.push(format!("user_id0={}", if r < 0 { errno().to_string() } else { format!("flags={:#x} data={}", w[0].flags, w[0].data) }));
		// mio's Waker::new clones the selector fd first.
		let d = libc::fcntl(kq, libc::F_DUPFD_CLOEXEC, 0);
		out.push(format!("dupfd_cloexec={}", if d < 0 { errno().to_string() } else { "ok".into() }));
		let d2 = libc::dup(kq);
		out.push(format!("dup={}", if d2 < 0 { errno().to_string() } else { "ok".into() }));
		if d >= 0 {
			let mut w = [ev(0, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT, 0)];
			let r = libc::kevent(d, w.as_ptr(), 1, w.as_mut_ptr(), 1, std::ptr::null());
			out.push(format!("user_on_dup={}", if r < 0 { errno().to_string() } else { format!("flags={:#x} data={}", w[0].flags, w[0].data) }));
			libc::close(d);
		}
		if d2 >= 0 {
			libc::close(d2);
		}
		libc::close(kq);
		Ok(out.join(" "))
	}
}

fn probe_tokio() -> Res {
	let rt = tokio::runtime::Builder::new_multi_thread()
		.worker_threads(4)
		.enable_all()
		.build()
		.map_err(|e| format!("runtime: {e}"))?;
	rt.block_on(async {
		let a = tokio::net::UdpSocket::bind("127.0.0.1:0").await.map_err(|e| format!("bind: {e}"))?;
		let b = tokio::net::UdpSocket::bind("127.0.0.1:0").await.map_err(|e| format!("bind: {e}"))?;
		let dst = b.local_addr().map_err(|e| e.to_string())?;
		let recv = tokio::spawn(async move {
			let mut buf = [0u8; 1500];
			let mut n = 0u32;
			while n < 5000 {
				match tokio::time::timeout(Duration::from_secs(2), b.recv_from(&mut buf)).await {
					Ok(Ok(_)) => n += 1,
					_ => break,
				}
			}
			n
		});
		let t = Instant::now();
		for _ in 0..5000 {
			a.send_to(&[1u8; 1200], dst).await.map_err(|e| format!("send: {e}"))?;
			tokio::task::yield_now().await;
		}
		let got = recv.await.map_err(|e| format!("join: {e}"))?;
		let s = t.elapsed().as_secs_f64();
		let t2 = Instant::now();
		tokio::time::sleep(Duration::from_millis(10)).await;
		let sl = t2.elapsed().as_secs_f64() * 1000.0;
		let tasks: Vec<_> = (0..64).map(|i| tokio::spawn(async move { i * 2 })).collect();
		let mut sum = 0;
		for t in tasks {
			sum += t.await.map_err(|e| e.to_string())?;
		}
		Ok::<_, String>(format!("kqueue udp {got}/5000 in {:.1}ms, sleep(10ms)={sl:.2}ms, 64 tasks sum={sum}", s * 1000.0))
	})
}

fn probe_crypto() -> Res {
	let a = StaticSecret::from(rand32()?);
	let b = StaticSecret::from(rand32()?);
	let ab = a.diffie_hellman(&PublicKey::from(&b));
	let ba = b.diffie_hellman(&PublicKey::from(&a));
	if ab.as_bytes() != ba.as_bytes() {
		return Err("x25519 mismatch".into());
	}
	let key: [u8; 32] = Sha256::digest(ab.as_bytes()).into();
	let cipher = ChaCha20Poly1305::new(&Key::from(key));
	let pt = vec![0x42u8; 1200];
	let n = 20_000u64;
	let t = Instant::now();
	let mut last = Vec::new();
	for i in 0..n {
		let mut nb = [0u8; 12];
		nb[4..].copy_from_slice(&i.to_le_bytes());
		last = cipher.encrypt(&Nonce::from(nb), pt.as_slice()).map_err(|e| format!("encrypt: {e:?}"))?;
	}
	let s = t.elapsed().as_secs_f64();
	let mut nb = [0u8; 12];
	nb[4..].copy_from_slice(&(n - 1).to_le_bytes());
	let back = cipher.decrypt(&Nonce::from(nb), last.as_slice()).map_err(|e| format!("decrypt: {e:?}"))?;
	if back != pt {
		return Err("roundtrip mismatch".into());
	}
	Ok(format!("x25519 ok, chacha20poly1305 1 core {:.0} Mbit/s", n as f64 * 1200.0 * 8.0 / s / 1e6))
}

fn probe_fec() -> Res {
	use reed_solomon_erasure::galois_8::ReedSolomon;
	let (d, p) = (40usize, 8usize);
	let rs = ReedSolomon::new(d, p).map_err(|e| format!("{e:?}"))?;
	let mut shards: Vec<Vec<u8>> = (0..d + p).map(|i| vec![i as u8; 1200]).collect();
	let rounds = 500;
	let t = Instant::now();
	for _ in 0..rounds {
		rs.encode(&mut shards).map_err(|e| format!("{e:?}"))?;
	}
	let s = t.elapsed().as_secs_f64();
	let mut opt: Vec<Option<Vec<u8>>> = shards.iter().cloned().map(Some).collect();
	for i in [0, 5, 11, 39] {
		opt[i] = None;
	}
	rs.reconstruct(&mut opt).map_err(|e| format!("{e:?}"))?;
	if opt[5].as_deref() != Some(&shards[5][..]) {
		return Err("reconstruct mismatch".into());
	}
	Ok(format!("RS(40+8) x1200B {:.0} Mbit/s data, 4-loss reconstruct ok", rounds as f64 * d as f64 * 1200.0 * 8.0 / s / 1e6))
}

/// Runs every probe; writes the full report to `/data/pulsar-ps5/probe.log` and a one-line
/// summary (NUL-terminated) into `out`.
#[no_mangle]
pub extern "C" fn pulsar_main(out: *mut c_char, cap: usize) -> i32 {
	let mut r = Report { text: String::from("pulsar-ps5 probe\n"), ok: 0, fail: 0 };
	r.step("threads+tls", probe_threads);
	r.step("time.system", || {
		SystemTime::now().duration_since(UNIX_EPOCH).map(|d| format!("{}s", d.as_secs())).map_err(|e| e.to_string())
	});
	r.step("time.instant", || {
		let a = Instant::now();
		let b = Instant::now();
		Ok(format!("{}ns", (b - a).as_nanos()))
	});
	r.step("time.sleep", || {
		let t = Instant::now();
		std::thread::sleep(Duration::from_millis(5));
		Ok(format!("{:.2}ms", t.elapsed().as_secs_f64() * 1000.0))
	});
	r.step("time", probe_time);
	r.step("udp", probe_udp);
	r.step("kqueue", probe_kqueue);
	r.step("mio.poll", || mio::Poll::new().map(|_| "ok".into()).map_err(|e| e.to_string()));
	r.step("mio.waker", || {
		let p = mio::Poll::new().map_err(|e| format!("poll: {e}"))?;
		mio::Waker::new(p.registry(), mio::Token(1)).map(|_| "ok".into()).map_err(|e| format!("waker: {e}"))
	});
	r.step("tokio.ct.bare", || tokio::runtime::Builder::new_current_thread().build().map(|_| "ok".into()).map_err(|e| e.to_string()));
	r.step("tokio.ct.io", || tokio::runtime::Builder::new_current_thread().enable_io().build().map(|_| "ok".into()).map_err(|e| e.to_string()));
	r.step("tokio.ct.time", || tokio::runtime::Builder::new_current_thread().enable_time().build().map(|_| "ok".into()).map_err(|e| e.to_string()));
	r.step("tokio.mt.bare", || tokio::runtime::Builder::new_multi_thread().worker_threads(2).build().map(|_| "ok".into()).map_err(|e| e.to_string()));
	r.step("tokio", probe_tokio);
	r.step("crypto", probe_crypto);
	r.step("fec", probe_fec);
	let summary = format!("Pulsar probe: {} ok, {} fail", r.ok, r.fail);
	let _ = writeln!(r.text, "{summary}");
	write_log(&r.text);
	if !out.is_null() && cap > 0 {
		let b = summary.as_bytes();
		let n = b.len().min(cap - 1);
		// SAFETY: the caller hands a writable buffer of `cap` bytes.
		unsafe {
			std::ptr::copy_nonoverlapping(b.as_ptr(), out as *mut u8, n);
			*out.add(n) = 0;
		}
	}
	r.fail as i32
}
