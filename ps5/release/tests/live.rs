//! Against the real GitHub releases (network): `cargo test -p pulsar-release --test live -- --ignored`.

use std::sync::atomic::AtomicBool;

#[test]
#[ignore]
fn the_latest_release_installs_into_an_empty_folder() {
	let rel = pulsar_release::latest().expect("the latest release verifies");
	let dir = std::env::temp_dir().join(format!("pulsar-release-live-{}", std::process::id()));
	let app = dir.join("PPSA78572");
	let mut steps = Vec::new();
	pulsar_release::install(&rel, &app, &dir, true, &mut |s| steps.push(s), &AtomicBool::new(false)).expect("installs");
	assert!(app.join("eboot.bin").is_file());
	assert!(app.join("payloads/host.elf").is_file());
	assert!(steps.contains(&pulsar_release::Step::Verifying));
	println!("installed {} ({} files)", rel.manifest.version, rel.manifest.files.len());
	let _ = std::fs::remove_dir_all(&dir);
}
