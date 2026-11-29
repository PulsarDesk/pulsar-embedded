//! The build id: `PULSAR_BUILD_ID` (Unix seconds, set by `ps5sys/build-elf.sh`), 0 when unset (a
//! build for the simulator or the tests). It goes into the payload twice: as a constant, and as a
//! marker the title finds in the `host.elf` it ships (`PULSAR-BUILD-ID:` and 16 hex digits), so
//! that the title can tell whether the payload already running is older than its own.

fn main() {
	println!("cargo:rerun-if-env-changed=PULSAR_BUILD_ID");
	let id: u64 = std::env::var("PULSAR_BUILD_ID").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
	let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
	std::fs::write(
		out.join("build_id.rs"),
		format!(
			"/// This payload's build id (Unix seconds of the build; 0 = a development build).\n\
			 pub const BUILD_ID: u64 = {id};\n\
			 /// The marker the title looks for in the host.elf it ships.\n\
			 #[used]\n\
			 #[no_mangle]\n\
			 pub static PULSAR_BUILD_MARK: [u8; 32] = *b\"PULSAR-BUILD-ID:{id:016x}\";\n"
		),
	)
	.expect("write build_id.rs");
}
