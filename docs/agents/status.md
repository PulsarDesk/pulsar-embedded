# pulsar-embedded — status

Public summary. The detailed work log (with test machines and addresses) is kept outside the repository.

## Works, verified on a PS5 (firmware 13.60)

- **Host** (`host.elf`): registers with the relay, one-time password, HEVC / H.264 from the console's hardware
  encoder (up to 60 fps), Opus audio, virtual DualSense / keyboard / mouse, keyframes + reference invalidation,
  live bitrate changes, approval / password / unattended access / pairing, relative mouse for games.
- **App** (`PPSA78572`): client and host control in one title. HEVC / H.264 at 1080p60 and 1080p120, 1440p / 4K
  streams (FSR 1 upscaling on the console GPU), HDR10 from hosts that send it, uncompressed and Opus audio, split
  screen (side by side, stacked, 2x2), four languages (EN / TR / RU / KK), controller, USB keyboard and mouse.

## Open

- In-app updates from signed GitHub releases (wired up with the first public release).
- Not run on other firmware than 13.60 (11.00-13.99 have known capture record offsets).
- Split screen visuals not yet checked on a TV.
- 1080p120 from bursty hosts: 4 scan-out buffers and a queued flip were added; a measurement against a desktop
  host is pending.

## Known limits

See the README's "Known limitations".

## 2026-11-29: remote keys in the app's menus, Allow / Deny countdown

- The virtual keyboard the host makes for a remote client does not reach the Pulsar app (measured: the app's
  keyboard handles for every signed-in user read only "not connected" records while the client typed). The app now
  sends `MSG_ALIVE` (0x0b) every 250 ms; while it is in front (alive, no system screen over it) and not streaming,
  the host hands the client's keys to the menus (`ps5/host/src/remote_ui.rs`) instead of the virtual keyboard.
  Verified on the console: arrows and Esc from a test client answered an Allow / Deny prompt.
- The app opens keyboards and mice for every signed-in user, not only its own (`app/src/kbm.c`).
- Allow / Deny denies itself after 30 s, with the countdown on Deny ("Deny (30)"), as in the desktop app.

## 2026-12-01: online and offline installers

- `pulsar-app.elf` is now `pulsar-app-installer-online.elf` (unchanged: downloads the latest signed release).
- New `pulsar-app-installer-offline.elf`: the same crate with `--no-default-features --features offline`; the
  release's `pulsar-ps5-v<version>.zip` is built in (`PULSAR_APP_ZIP`, `ps5/installer/build.rs`) and installed with
  `pulsar_release::install_archive` (no network, no TLS; `pulsar-release`'s `net` feature off). ~6.7 MB.
- The ShadowMountPlus scan is a hand-written HTTP/1.1 POST on the loopback (no ureq in the installer).
- Verified on 13.60: a first install with the offline installer into an empty `/data/homebrew/PPSA78572`, then the
  app launches and connects to its own host. v0.5.0 wrote the files 0666 and the console refused the launch
  (`launch_sony_error_0x80aa001a`); every installed file is now 0755 (also the in-app updater, same code).
- Testing trap: moving a registered app folder away breaks its nullfs mount, and ShadowMountPlus's scan does not
  remount an already-registered title; re-register it (ps5upload `games_register`) before launching.

## 2026-11-29: pulsar-app.elf (install from one payload)

- `ps5/release` (`pulsar-release`): the latest release (its own `releases/latest/download/update.json` + `.sig`,
  not the GitHub API, which answers 403 after 60 requests an hour per address), its signature, installing the app
  folder. Used by the host's in-app updater and by `ps5/installer`.
- `pulsar-app.elf` (`ps5/installer`): installs the latest signed release into `/data/homebrew/PPSA78572` and asks
  ShadowMountPlus to scan (`POST http://127.0.0.1:10101/api/v1/scan`, 1.7beta8+). Nothing outside `/data`.
  Verified: the scan call answers from a payload on 13.60; download, signature and extraction of v0.2.1 into an
  empty folder (live test). A first install on a console without the app has not been run yet.
