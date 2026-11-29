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
