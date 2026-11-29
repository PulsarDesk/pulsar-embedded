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
