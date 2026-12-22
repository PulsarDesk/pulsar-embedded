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

## 2026-12-22: folder copies (untested on the console)

pulsar-core's `transfer` moves files and folders in both directions, below the stream: lost pieces are sent again, a
folder keeps its structure, and a copy goes on after a dropped connection, rest mode or a restart. Read
`docs/agents/file-transfer.md` in pulsar-core first; this is what the console adds.

- **Host engine** (`HostExtras::copies`): a session's transfers start with it. They ask for the client's control all the
  time, so blocking it or removing its pairing stops them at once; `Host::forget_paired` also deletes the state and the
  half files of the removed devices. A client may fetch what the file manager shows (`FsRoots::source` leaves out the
  hidden paths inside a folder too). What it sends goes into the folder it names, see the next section, else to
  `received`. Without `copies` a host takes no files.
- **Client engine** (`ConnectParams::copies`): the same for a host that sends to the console, on each screen of a split.
- **The app** (`ps5/host/src/copies.rs`): one list for both sides, on the screens and as notifications. The state is in
  `/data/pulsar-ps5/transfers/{host,client}`, received files in `/data/pulsar-ps5/received`. Copies nobody went on with for 14 days are dropped at the start.
- Received files get mode 0755 (`FILE_MODE`, by the core's `Config::file_mode`): Windows sends no such bit, and the
  console starts nothing without it.
- **Screens** (`crates/pulsar-console-ui/src/copies.rs`): the stream menu's Files row and the Files row in the hosting
  card's Options open the list, with Pause, Continue, Cancel and Remove. Progress comes four times a second and draws
  nothing over a bare stream; a copy that ended or stopped shows a note there. The question about a folder that exists
  comes by itself on the home screen, once, with the focus on "Make a new copy"; over a stream it is a note, and the list
  opens on it. It can be answered without a connection. The console has no screen yet that starts a copy, so today it only
  shows that the other device is being asked.
- **The relay's limits**: `RelayLimit` (a copy at the relay's data limit; "Continue" works in the next session only),
  `RelayAuthThrottled` and `RelayFull` (`RelayTrouble`: on the host card and when a connection fails; the host asks such a
  relay again once a minute).
- **Older Pulsar on the other side**: single files as before, both ways, and its user reads in the chat why one did not
  arrive. They cannot go on or be paused, and folders do not go to it.
- **PS5 calls**: `ps5_shims.c` replaces `futimens` and `fdatasync` (newest FreeBSD 11 calls) by `futimes` and `fsync`.

## 2026-12-22: copies into any folder (untested on the console)

A client with control copies files and folders into any folder the file manager shows (`/data/homebrew`, `/user/...`,
`/mnt/usb0`, `/mnt/ext0/...`), paired or not, without a limit on size. The desktop client sends the folder that is open on
the remote side (`Offer::dest`, as `FsList` names it, `data/homebrew`); at the top, where no folder is open, it sends "",
which means `received`. Released versions cannot name a folder: their files go to `received`. Code:
`crates/pulsar-host-engine/src/copies.rs` (`Desk`), on pulsar-core's `accept`, `before_write` and `overwrite`.

- **Not possible, with the reason on both sides**: `NoFolder` (not there), `ReadOnly` (cannot be written to, tried with an
  empty file), `NoDrive` (the drive is not connected). The copy waits with that reason, and "Continue" tries again: on
  either device when it had begun, else only on the one that sends it, as the console has nothing of it then (its list
  offers no "Continue" and says so). Nothing goes to `received` instead.
- **Private folders** (`FsRoots`) are neither read nor written, whatever they are called: "..", links, another letter
  case, a second mount or a hard link (compared by inode number and birth time, because nullfs shows another device
  number; by the last change where a file system has no birth time). Browsing, downloads, targets and updates use the same
  check. A hidden folder looks like one that is not there.
- **A folder that is there already**: whoever started the copy is asked "Update the folder / Make a new copy / Cancel".
  Updating replaces files that differ, also newer ones, and deletes nothing. `Config::overwrite` = `Open::allows`: inside a
  root or `received`, not hidden, no link on the way, also for paths that do not exist yet. Single files always get a
  number. On the client side `overwrite` is not set: what a host sends by itself never changes a folder on this console.
- **On the target's file system**: free space, and the half files (`.pulsar-*` in the target folder), so finishing is a
  rename.
- **A drive that goes**: `Target::note` keeps the target's mount point and the file system's size, as JSON. They are compared
  when a copy goes on and before each file, folder, write and rename; the answer is never cached, so nothing lands in the
  empty mount point. If nothing could be found out about the file system at the start, some drive has to be there. (Only what the private folders are is looked up at most four times a second.) An empty note is
  `received`.
- **Given up while the drive is out**: the core deletes the half file when the drive is back and the host starts, a device
  connects or a copy begins (`transfer::sweep`); half small files (up to 4 MiB, `.pulsar-*.tmp`) too.
- **Cancelled and sent again**: a new transfer with a new id, so a new row. A copy that could not begin here leaves the
  list when its device sends something of that name again: the host hears nothing more of the first one.
- **An update compares**: files of equal size whose times prove nothing (always on FAT and exFAT) are read on both sides, and
  no bytes move meanwhile. That is no hang; nothing here may stop a copy for standing still.
- **After a restart** a download of a client goes on through `Config::restore`, which looks its path up again with all
  checks (the source's key is that path).
- Tests: `crates/testhost/tests/engines.rs`. They need the PS5 recordings in `crates/pulsar-rtp/tests/data` and PASS
  WITHOUT RUNNING when those are missing. `a_real_drive_is_pulled_out` and
  `a_copy_cancelled_without_its_drive_leaves_nothing_on_it` (engines), and `mounted_again` in `pulsar-host-engine`, mount
  for real (`unshare -rm`, `--ignored`).

## 2026-12-22: host access limits (untested on the console)

- Wrong passwords and 2FA codes are limited per source and in all (`pulsar-host-engine` `throttle.rs`; rules in
  `docs/spec/session-protocol.md` section 4.2). `known_clients.json` keeps the keys of clients with a budget of
  their own; it grants no access. A 2FA code lets one session in (`twofa.rs`); a device let in moments ago is not
  asked for another, with unattended access too. At 10 wrong codes within a day the user gets a notification and a
  notice in the app that stays until it is closed (`HostEvent::WrongCodes`, `AppState::wrong_codes`), once a day.
- A client without control gets no files, clipboard or launches, and pairs only when the person at the console says
  yes. Controls taken from a device stay taken when it connects again unasked, until they are given back. A paired
  device keeps that in `paired_devices.json` (`blocked`): across restarts and however it comes in, until the controls
  are given back (hosting card, or Settings › Hosting › Paired devices) or the pairing is removed. One that unpairs
  itself goes to `left_blocked`, not trusted, so it cannot shed the block. "Start new connections without control"
  stores nothing.
- Forgetting a paired device on the console ends its live sessions and its reconnect grace (`Host::forget_paired`); one
  still being let in is refused. A client that unpairs itself keeps its session.
- The list of paired devices lives in `HostConfig::pairing_dir`, also while the console runs its own relay (then
  `config_path` is `None`). Removals, blocks and settings are saved on a full disk too (`store.rs`).
- A changed password, one-time password, unattended or 2FA setting ends every 90 s reconnect grace, and one that a live
  session would leave. Paired devices are not affected; sessions go on.
- A pairing is bound to the client's post-quantum identity (`pq` in `paired_devices.json`) at the first connection the
  pairing lets in; older files load and need no new prompt. The host reads it after the client's first message:
  before that the upgrade is not finished and `Session::peer_pq_key` is `None`. A client that lost that identity needs
  the password again and pairs anew. Graces are per static key and post-quantum identity too.
- "Disconnect" on the hosting card ends that device's reconnect grace too (`Host::kick`), also when another session of
  it stays open. A paired device still comes back without a password. Removing one pairing leaves the graces of the
  other devices; "Forget all" ends those of every device that is not connected.
- Allow / Deny: requests queue, oldest first (`ps5/host/src/approvals.rs`), and an answer carries the id of the
  request on screen. At most 2 requests per source and 4 in all within 30 s; the prompt takes no press in its
  first 0.7 s. The title is not involved: the prompt is drawn and answered inside `host.elf`.
- Files and folders: see "2026-12-22: folder copies" below.
- File manager: `/data/pulsar-ps5` is hidden; received files are the top folder `received`.

## 2026-12-04: watch-only sessions (desktop issue #19; untested on the console)

- Host: Settings › Hosting › "Start new connections without control" (`Config::start_view_only` in `config.json`,
  live through `Host::set_start_view_only`): a new session starts with its controls blocked (`PeerInfo::blocked`;
  input dropped, no player number, so no virtual pad opens). The hosting card's Options › "Give the controls back"
  gives them (`Host::set_blocked`); blocking releases that player's devices. Each device watching a shared stream
  has a row of its own there too (`HostSession::watching`, `Action::HostBlockSession`); given the controls it plays
  on devices of its own. Wake details (`WakeInfo`) wait until a session has the controls.
- Client: Settings › Controller › "Only watch when I connect" (`ConnectParams::watch_only`) and the stream menu's
  Settings page "Only watch" for the menu's screen (`Client::set_watch_only`; turning it on sends key / button ups
  and pads at rest through pulsar-core's `HeldInput`; turning it off sends each pad's latest state, DualSense
  reports included, at once).
- Verified: engine unit tests and `testhost` end-to-end tests, the workspace tests; not run on a PS5.

## 2026-12-02: wake from rest mode (untested on the console)

`ps5/host/src/wake.rs`: automatic Remote Play registration at payload start (`wake.json`), sent to trusted clients
as `DataMsg::WakeInfo` through `HostExtras::wake_info`. Flow and what is unverified: [docs/spec/wake.md](../spec/wake.md).

## 2026-11-29: remote keys in the app's menus, Allow / Deny countdown

- The virtual keyboard the host makes for a remote client does not reach the Pulsar app (measured: the app's
  keyboard handles for every signed-in user read only "not connected" records while the client typed). The app now
  sends `MSG_ALIVE` (0x0b) every 250 ms; while it is in front (alive, no system screen over it) and not streaming,
  the host hands the client's keys to the menus (`ps5/host/src/remote_ui.rs`) instead of the virtual keyboard.
  Verified on the console: arrows and Esc from a test client answered an Allow / Deny prompt.
- The app opens keyboards and mice for every signed-in user, not only its own (`app/src/kbm.c`).
- Allow / Deny denies itself after 30 s, with the countdown on Deny ("Deny (30)"), as in the desktop app.

## 2026-12-01/02: controller features, HDR host, players, surround and VRR client

- `ds5` advertised by the PS5 host: a DualSense client drives the virtual pad as a DualSense (touchpad, motion,
  mute = 0x00200000 found on 13.60) and gets rumble / triggers / light bar back (`Ds5Output`); the mute light
  follows the host's own count of mute presses (the console reports no mic state).
- HD haptics (`ps5/host/src/haptics.rs`): the console's haptics channel (`Capture::start_haptic`) as `Ds5Media`
  slots to a DualSense client, as two-motor rumble to any other pad. Verified on 13.60: channel opens, packets,
  a test buzz plays on the client's pad (`/data/pulsar-ps5/haptic-test`). Needed: "rumble, not haptics" only while
  the classic motors run (`to_ds5_set_state`). Not yet felt in a game.
- HDR10 from the PS5 host: `ten_bit` when the client asks; verified with `testclient --hdr`: HEVC Main 10,
  yuv420p10le, bt2020nc/bt2020/smpte2084, picture intact.
- Players: sessions that watch the shared stream play on devices of their own (engine `InputSink::players`,
  `handle_from` / `feedback_for` / `release_player`; `ps5/host/src/input.rs` per player). Verified with two
  testclients: the second one's pad opened as player 1 on a console slot with no user ("the console asks").
- Client (app): 5.1 / 7.1 surround (multistream Opus, 8-channel port, HELLO caps bit 16 seen on 13.60), frame
  pacing Off / Paced / Paced + VRR, 90 fps. Built and installed; not exercised with a surround host or a VRR TV.
- Not possible so far: controller speaker (`OpenPadSpk` answers 0x81950001 to every config tried), battery state
  (no field anywhere in the state block).
- Open: wake from rest (DDP WAKEUP needs a Remote Play regist key; plan in the private notes).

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
