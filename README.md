<p align="center">
  <a href="https://pulsardesk.com"><img src=".github/assets/hero.png" alt="Pulsar for PS5: your PC, on your PS5" width="100%"></a>
</p>

<h3 align="center">Pulsar remote desktop and game streaming on game consoles and TVs.</h3>

<p align="center">
  Today: a jailbroken <b>PlayStation 5</b>, as a client and as a host. TV ports are planned.
</p>

<p align="center">
  <a href="https://github.com/PulsarDesk/pulsar-embedded/releases/latest"><img src="https://img.shields.io/badge/PS5-Download-5B57E0?style=for-the-badge&logo=playstation&logoColor=white" alt="Download for PS5"></a>
</p>

<p align="center">
  <a href="https://github.com/PulsarDesk/pulsar-embedded/releases"><img src="https://img.shields.io/github/v/release/PulsarDesk/pulsar-embedded?include_prereleases&style=flat-square&color=5B57E0&label=version" alt="Version"></a>
  <a href="https://github.com/PulsarDesk/pulsar-embedded/actions"><img src="https://img.shields.io/github/actions/workflow/status/PulsarDesk/pulsar-embedded/release.yml?branch=main&style=flat-square&label=CI" alt="CI"></a>
  <a href="https://github.com/PulsarDesk/pulsar-embedded/releases"><img src="https://img.shields.io/github/downloads/PulsarDesk/pulsar-embedded/total?style=flat-square&color=13B3D4" alt="Downloads"></a>
  <a href="https://github.com/PulsarDesk/pulsar-embedded/stargazers"><img src="https://img.shields.io/github/stars/PulsarDesk/pulsar-embedded?style=flat-square&color=5B57E0" alt="Stars"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPLv3%2B-5B57E0?style=flat-square" alt="License: GPLv3+"></a>
</p>

<p align="center"><img src=".github/assets/feat-client.png" alt="On the PS5: 4K at 120 fps, HDR10, split screen of up to four computers, FSR upscaling, your DualSense, keyboard and mouse" width="100%"></p>

<p align="center"><img src=".github/assets/feat-host.png" alt="Share the PS5: the console's hardware encoder, game sound, virtual controllers, allow or deny, always encrypted and quantum-safe, signed updates" width="100%"></p>

<table>
<tr>
<td width="50%"><img src="docs/screenshots/home.jpg" alt="Home screen: saved computers and this PS5's host card"></td>
<td width="50%"><img src="docs/screenshots/stream-menu.jpg" alt="The in-stream menu"></td>
</tr>
<tr>
<td width="50%"><img src="docs/screenshots/split-screen.jpg" alt="Split screen set-up: four computers, a controller each"></td>
<td width="50%"><img src="docs/screenshots/settings.jpg" alt="Stream settings"></td>
</tr>
</table>

Part of [Pulsar](https://pulsardesk.com), the free, open-source TeamViewer / Parsec alternative: no account, no
subscription, no tracking. It talks to [Pulsar Desktop](https://github.com/PulsarDesk/pulsar-desktop) (Windows,
macOS, Linux), [Pulsar Mobile](https://github.com/PulsarDesk/pulsar-mobile) and other consoles running this.

> [!IMPORTANT]
> Homebrew for a **jailbroken** PS5. Not affiliated with, endorsed or supported by Sony Interactive Entertainment.
> It never changes the console's system software.

## 🎮 What you get

Two parts that share one program:

- **The Pulsar app** (title `PPSA78572`, in the home screen's Media row): connect to your PC or another device and
  play its stream on the TV, and see and control this console's own host (ID, one-time password, who is
  connected, access settings). It starts the payload itself.
- **`host.elf`**, a payload for any ELF loader: shares this PS5's screen, game sound and controller input with
  Pulsar on a PC, phone or another console. Works without the app.

**As a client (playing a PC on the TV):**

- HEVC / H.264 from the console's hardware decoder, 1080p at 60 or 120 Hz, 1440p and 4K streams with AMD FSR 1
  upscaling on the console's GPU, 10-bit HDR10 from hosts that send it.
- Split screen: two or four streams at once (side by side, stacked, 2x2), each with its own settings.
- Your DualSense goes to the host as a real DualSense where the host supports it (touchpad, motion, adaptive
  triggers, haptics); USB keyboard and mouse work too.
- Uncompressed or Opus audio, live stream settings, chat, clipboard text, the host's games list, saved devices,
  favourites, pairing.
- English, Türkçe, Русский, Қазақша.

**As a host (playing the PS5 from elsewhere):**

- The console's hardware encoder (HEVC / H.264, up to 60 fps), HDR10 (HEVC Main 10) to clients that show HDR,
  game sound, virtual DualSense / keyboard / mouse.
- A DualSense on the client gets the console's HD haptics (the voice-coil feel of PS5 games), adaptive triggers,
  rumble, light bar, the headset jack and the mute button; any other controller gets the haptics as rumble.
- One-time password, fixed password, Allow / Deny, pairing, unattended access, two-factor codes.
- Several devices share one stream (one encode). Each of them plays with controllers, keyboard and mouse of its
  own: the first is player 1, the others are asked "Who's using this controller?" by the console (up to 4
  controllers in all, the console's limit).

## 📥 Install

**Supported firmware:** 11.00 – 13.99 (the capture record layouts are known there). **Tested:** 13.60 only. Other
versions in that range should work but have not been tried; a short
[issue](https://github.com/PulsarDesk/pulsar-embedded/issues) with your result helps.

You need a jailbroken PS5 with an **ELF loader** listening on port 9021 and a homebrew title loader that registers
folders under `/data/homebrew/` (for example **ShadowMountPlus**).

**Easiest:** send one installer from the [latest release](https://github.com/PulsarDesk/pulsar-embedded/releases/latest)
to the ELF loader (port 9021). Both put the app in `/data/homebrew/PPSA78572` and ask ShadowMountPlus (1.7beta8 or
later, with its API on) to register it. A notification says when Pulsar is ready in the Media row. Neither writes
anything outside `/data`.

| Installer | What it does | Needs |
| --- | --- | --- |
| **`pulsar-app-installer-online.elf`** | Downloads the latest signed release, checks its signature and every file, installs it | Internet on the console |
| **`pulsar-app-installer-offline.elf`** | Carries the app of its own release inside it and installs that | Nothing: works without a network |

Either way, later versions come through the app's own updates (see **Updates** below). If the app is already
installed, both only ask the title loader to register it again.

**By hand:**

1. Download `pulsar-ps5-v<version>.zip` from the [latest release](https://github.com/PulsarDesk/pulsar-embedded/releases/latest).
2. Copy the folder `PPSA78572` to `/data/homebrew/PPSA78572` on the console (FTP, a USB drive, or a file manager
   payload) and let your title loader register it.
3. Open **Pulsar** from the home screen (Media row). It starts `host.elf` itself through the ELF loader.

**Host only:** send `host.elf` from the release to the ELF loader (port 9021) with any payload sender. A
notification shows the console's 9-digit ID and a one-time password; type both into Pulsar on the other device.
The host registers with the console's own Remote Play once (`/data/pulsar-ps5/wake.json`) so that trusted
clients can wake the console from rest mode; turn on Settings › System › Power Saving › Features Available in Rest
Mode › Enable Turning On PS5 from Network ([spec](docs/spec/wake.md)).

**Updates:** the app checks this repository's GitHub releases and offers new versions (About › Version). Every
release file is signed; the console verifies the signature before it installs anything and refuses unsigned or
altered files. A running stream or connected device is cut off while it installs.

Settings, keys and logs live in `/data/pulsar-ps5/` on the console (`config.json`, `app.json`, `host.log`,
`app.log`).

## ⚠️ Known limitations

- **PS5 as a host: at most 60 fps.** That is the console's encoder; lifting it would mean changing the system
  software, which this project does not do.
- With the TV at 120 Hz the console refuses captures above 1080p, so the PS5 host streams 1080p then.
- The controller speaker is not streamed from the PS5 host (the console does not open that capture channel), and
  every virtual controller shows as charging (the console has no battery field for it).
- The keyboard's **Windows key** opens the PS5 control center (its Home button leads to the home screen); no key
  opens the home screen directly.
- The PS5's own screens and browser ignore the mouse (the system only takes the controller there).
- While the Pulsar app is in front, the system suspends a running game behind it: to play a game remotely, have
  the game in front.
- Split screen has been checked by logs and screenshots, not yet by eye on a TV.

## 🛠️ Building from source

Linux or WSL, no root. You need the [PS5 payload SDK](https://github.com/ps5-payload-dev/sdk) (`~/ps5-payload-sdk`
or `PS5_PAYLOAD_SDK`), Rust nightly with `rust-src`, Clang + lld (LLVM 18 or newer; `LLVM_CONFIG` points at its
`llvm-config`) and, for the app's one-time tool set-up, a
[ProsperoLight](https://github.com/LedyBacer/ProsperoLight) checkout (`PROSPEROLIGHT_SRC`; only its native
packaging tools are used, checked against pinned digests).

```bash
bash ps5sys/build-opus.sh                                    # once: libopus for the payload
bash ps5sys/build-elf.sh ps5/host ps5/host/out/host.elf \
     -lSceUserService ~/.cache/pulsar-ps5-opus/libopus-ps5.a  # the payload -> host.elf
mkdir -p app/payloads && cp ps5/host/out/host.elf app/payloads/
bash app/tools/setup.sh                                      # once: the title's packaging tools
(cd app && bash build.sh)                                    # the app -> app/out/PPSA78572/
bash ps5sys/build-elf.sh ps5/installer ps5/installer/out/pulsar-app-installer-online.elf
(cd app/out && zip -qr ../../app.zip PPSA78572)              # the offline installer carries this archive
PULSAR_APP_ZIP="$PWD/app.zip" CARGO_FEATURE_ARGS="--no-default-features --features offline"   bash ps5sys/build-elf.sh ps5/installer ps5/installer/out/pulsar-app-installer-offline.elf
```

PC-side tests (any OS): `cargo test --workspace` here (engines, RTP, UI) and `cargo test -p pulsar-ps5-host` in
`ps5/`. `ps5/sim` runs the app's logic on a PC against a scripted stand-in for the title.

More: [app/README.md](app/README.md) (the title's build), [docs/agents/rust-on-ps5.md](docs/agents/rust-on-ps5.md)
(Rust on the PS5), [docs/spec/](docs/spec/) (what each part was written from).

### Layout

| Path | What |
| --- | --- |
| `ps5/host` | The payload: host backends, the app's logic, the link to the title |
| `ps5/avcap` | The console's capture and hardware encoder |
| `ps5/installer`, `ps5/release` | The two app installers; finding, checking and installing a release (also the in-app updates) |
| `crates/pulsar-host-engine`, `crates/pulsar-client-engine` | Portable Pulsar host and client on `pulsar-core` |
| `crates/pulsar-console-ui` | The app's interface (software renderer) |
| `crates/ps5-input` | Virtual DualSense / keyboard / mouse on the console |
| `crates/pulsar-rtp` | RTP packetizing, reordering, repair helpers |
| `app/` | The title: a thin C terminal (screen, decoder, audio, controller) and its build |
| `ps5sys/` | Rust-on-PS5 target, libc shims, build scripts |
| `docs/spec/` | Interface specs the code was written from |

## 🧼 Clean-room note

All code here is written for this project from the specs in `docs/spec/`. Other PS5 homebrew projects
(ProsperoLight, ProsperoSunshine, ps5upload) were read for facts about the console's interfaces only; no code was
copied. The app's packaging step runs ProsperoLight's GPL-licensed native tools, pinned by digest.

## 🌌 The Pulsar family

| | Project | |
|---|---|---|
| 🖥️ | [**Pulsar Desktop**](https://github.com/PulsarDesk/pulsar-desktop) | Pulsar for Windows, macOS and Linux |
| 📱 | [**Pulsar Mobile**](https://github.com/PulsarDesk/pulsar-mobile) | Pulsar for Android phones, tablets and TVs |
| 🛰️ | [**Pulsar Relay**](https://github.com/PulsarDesk/relay) | Your own Pulsar server |
| 🧩 | [**pulsar-core**](https://github.com/PulsarDesk/pulsar-core) | The shared engine behind the apps |
| 🌐 | [**pulsardesk.com**](https://pulsardesk.com) | The website |

## 📜 License

[GPL-3.0-or-later](LICENSE). Third-party parts shipped in the app folder are listed in
[app/LICENSES.md](app/LICENSES.md) and in the app (Settings › About › Open source licenses).

---

<p align="center">
  <a href="https://github.com/PulsarDesk/pulsar-desktop">🖥️ Pulsar Desktop</a> ·
  <a href="https://github.com/PulsarDesk/pulsar-mobile">📱 Pulsar Mobile</a> ·
  <a href="https://github.com/PulsarDesk/relay">🛰️ Pulsar Relay</a> ·
  <a href="https://pulsardesk.com">🌐 pulsardesk.com</a>
</p>

<p align="center">
  <sub>Free software under the <a href="LICENSE">GNU GPLv3 or later</a>. Like Pulsar? A ⭐ helps other people find it.</sub>
</p>
