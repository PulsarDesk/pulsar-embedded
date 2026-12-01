//! The offline installer carries the app: `PULSAR_APP_ZIP` (the release's `pulsar-ps5-v<version>.zip`) is
//! copied to `OUT_DIR/app.zip` and built in with `include_bytes!`. Without the `offline` feature an empty file
//! stands in, so the online build needs nothing.
fn main() {
	println!("cargo:rerun-if-env-changed=PULSAR_APP_ZIP");
	let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("app.zip");
	if std::env::var_os("CARGO_FEATURE_OFFLINE").is_none() {
		std::fs::write(&out, b"").expect("app.zip placeholder");
		return;
	}
	let src = std::env::var("PULSAR_APP_ZIP")
		.expect("the offline installer needs PULSAR_APP_ZIP: the path of the release's pulsar-ps5-v<version>.zip");
	println!("cargo:rerun-if-changed={src}");
	std::fs::copy(&src, &out).unwrap_or_else(|e| panic!("PULSAR_APP_ZIP {src}: {e}"));
}
