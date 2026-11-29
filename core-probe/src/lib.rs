//! pulsar-core on the PS5: resolve the official relay, register, hold the ID with heartbeats.

use std::ffi::c_char;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use pulsar_core::{NetworkMode, Node};

extern "C" {
	fn pulsar_notify(msg: *const c_char);
}

fn notify(msg: &str) {
	let c = std::ffi::CString::new(msg).unwrap_or_default();
	// SAFETY: NUL-terminated; the C side copies it.
	unsafe { pulsar_notify(c.as_ptr()) };
}

fn log(text: &str) {
	let _ = std::fs::create_dir_all("/data/pulsar-ps5");
	let _ = std::fs::write("/data/pulsar-ps5/core.log", text);
}

async fn run(out: &mut String) -> Result<(), String> {
	let t = Instant::now();
	let relay = tokio::net::lookup_host(("relay.pulsardesk.com", 21116))
		.await
		.map_err(|e| format!("dns: {e}"))?
		.find(|a| a.is_ipv4())
		.ok_or("dns: no IPv4")?;
	let _ = writeln!(out, "dns relay.pulsardesk.com -> {relay} ({:.0} ms)", t.elapsed().as_secs_f64() * 1000.0);
	log(out);
	let node = Node::bind_named("0.0.0.0:0".parse().unwrap(), relay, NetworkMode::Auto, "PS5 (Pulsar probe)".into())
		.await
		.map_err(|e| format!("bind: {e}"))?;
	node.set_port_mapping(false);
	let _ = writeln!(out, "bound {:?}", node.local_addr());
	let t = Instant::now();
	let id = node.register().await.map_err(|e| format!("register: {e:?}"))?;
	let _ = writeln!(out, "REGISTERED id={id:?} in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
	log(out);
	notify(&format!("Pulsar on PS5: ID {id:?}"));
	// Hold the registration: the relay evicts a device after 30 s without heartbeats.
	for i in 1..=8 {
		tokio::time::sleep(Duration::from_secs(5)).await;
		let _ = writeln!(out, "t+{}s self_id={:?}", i * 5, node.self_id().await);
		log(out);
	}
	Ok(())
}

#[no_mangle]
pub extern "C" fn pulsar_main(summary: *mut c_char, cap: usize) -> i32 {
	let mut out = String::from("pulsar-ps5 core probe\n");
	let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build() {
		Ok(rt) => rt,
		Err(e) => {
			log(&format!("runtime: {e}"));
			return 1;
		}
	};
	let r = rt.block_on(run(&mut out));
	let msg = match &r {
		Ok(()) => "Pulsar core probe: ok".to_string(),
		Err(e) => format!("Pulsar core probe FAIL: {e}"),
	};
	let _ = writeln!(out, "{msg}");
	log(&out);
	let b = msg.as_bytes();
	if !summary.is_null() && cap > 0 {
		let n = b.len().min(cap - 1);
		// SAFETY: caller's buffer holds `cap` bytes.
		unsafe {
			std::ptr::copy_nonoverlapping(b.as_ptr(), summary as *mut u8, n);
			*summary.add(n) = 0;
		}
	}
	r.is_err() as i32
}
