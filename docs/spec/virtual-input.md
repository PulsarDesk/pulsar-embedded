# Virtual input on the PS5 — interface specification

What `crates/ps5-input` is written from: the console's virtual DualSense, virtual keyboard and virtual mouse, the
users they belong to, and what games send back. Written 2026-11-28. Nothing here was run on our console (13.60) yet:
the last chapter lists what to verify, in order.

## 0. Sources and how facts are marked

| Tag | Project | Files |
| --- | --- | --- |
| **PS** | ProsperoSunshine (GPL-3.0-only) | `src/platform/ps5/{pad,kbm,profile_seat,console_users,user_service,haptic_guard}.{c,h}`, `src/sunshine/input_*_ps5.cpp`, `src/input/*.hpp`, `docs/re/{pad-input,pad-output,keyboard-mouse,haptics,adaptive-triggers}.md`, `docs/status-archive.md`, `STATUS.md`, `docs/firmware-porting.md` |
| **U** | ps5upload (GPL-3.0-or-later; `vpad.c`, `vinput_mbus.c` GPL-3.0-only) | `payload/src/{vpad,vinput_dev,vinput_mbus,vinput_companion}.c`, `payload/include/{vpad,vinput*}.h`, `payload/vinput/README.md`, `payload/tools/mbus-probe/README.md`, `FAQ.md`, `CHANGELOG.md` |
| **SDK** | ps5-payload-sdk v0.45 on this machine | `target/lib`, `target/include/ps5/kernel.h`, `bin/prospero-clang`, `bin/prospero-nid` |

Evidence level, as the source states it:

- **M(fw)**: measured on a console with that firmware.
- **S(fw)**: read from a disassembly of that firmware's modules, not executed.
- **A**: assumed or inferred by the source (or by us, then "A, ours").
- **D**: a design decision of ours, not a fact about the console.

Only layouts, numbers, call order and measured behaviour are taken from the sources. No code or comments are copied.

## 1. The short version

- All three devices are made with **ioctls on `/dev/hid`**. The system libraries (`libScePad`, `libSceKeyboard`,
  `libSceMouse`) wrap exactly these ioctls; their `Init` calls are the dangerous part (chapter 7), and the raw ioctls
  need none of them. PS builds every request by hand. U does so for the pad and uses the libraries (in a separate
  process) for keyboard and mouse.
- A device is: `open("/dev/hid")` → **add** (returns a handle) → **insert** whole states → **delete** → `close`.
- The pad needs no keep-alive: a state stays until the next one.
- Which user owns a pad is decided by the console's login manager about 10 ms after the add. To pick the profile
  yourself, call `sceMbusBindDeviceWithUserId` inside that window (chapter 5).
- Games answer through one more ioctl, polled every 10 ms: motors, light bar, trigger effects (chapter 6).
- Firmware: pad layouts are measured on **13.00** (and used on 10.20). Raw keyboard/mouse layouts are measured on
  **13.00**. The library keyboard/mouse path is measured on **13.60**. Nothing about the raw path is confirmed on 13.60.

## 2. `/dev/hid` and the shared requests

- Node: `/dev/hid`, opened `O_RDONLY`; the ioctls need no write access. PS `pad.c`, M(13.00).
- Both projects open one descriptor per device and keep it until the device is deleted. Whether one descriptor can
  carry several devices is not stated: **unknown**. D: one descriptor per device.
- ioctl numbers follow the BSD encoding: bits 31/30 = direction, bits 16–28 = size of the request struct,
  bits 8–15 = group `'H'` (0x48), bits 0–7 = number. Every request struct below has exactly the encoded size
  (U `vpad.c` asserts this).
- All integers little-endian. Pointers are 64-bit user addresses stored as u64.

### 2.1 Add a device — `0xC018482A` (read/write, 0x18 bytes)

PS `pad.c`, `kbm.c`; U `vpad.c`. M(13.00); S(13.60): U's disassembly of the 13.60 libraries shows `AddDevice` passing
its arguments to this same ioctl.

| Offset | Type | Field |
| --- | --- | --- |
| 0x00 | u32 | `op`: **3** pad, **1** keyboard, **0** mouse |
| 0x04 | u32 | zero |
| 0x08 | u64 | pointer to the descriptor block (0xA8 bytes) |
| 0x10 | u64 | pointer to an `i32` the kernel writes the handle to |

Descriptor block, 0xA8 bytes, zero except:

| Offset | Type | Field |
| --- | --- | --- |
| 0x00 | u8 | device class |
| 0x1C | u32 | user id (chapter 5), `0xFFFFFFFF` = no user |
| 0x20 | u8 | subtype |

| Device | op | class | subtype | Source |
| --- | --- | --- | --- | --- |
| DualSense ("standard controller", public type 1) | 3 | 3 | 1 | PS `pad.c`, M(13.00) |
| Keyboard | 1 | 2 | 0x0A | PS `keyboard-mouse.md`, M(13.00) |
| Mouse | 0 | 2 | 0x0B | PS `keyboard-mouse.md`, M(13.00) |

- Success: the ioctl returns 0 **and** the handle is ≥ 0. Set the handle to −1 before the call. PS, U.
- The kernel writes 4 bytes only: U passed a zeroed 256-byte buffer and only bytes 0–3 changed, M(13.60).
- The handle is not a small index. Seen: pad `1770253` (0x1B030D) on 13.00, pad `0x34030d` on 10.20, keyboard
  `0x660100` and mouse `0x670000` on 10.20, mouse `0x3B0000` then `0x3D0001` on 13.60. On 13.60 the low bits were the
  device's slot for its user (0 normally, 1 when a leftover held slot 0). PS, U.
- Other pad types, PS `pad-input.md`, S(13.00) + M(13.00): the library accepts public types 1–12 except 4 (else
  `0x803b0001`) and maps them to (class, subtype): 1→(3,1), 2→(2,4), 3→(2,5), 5→(2,7), 6→(2,8), 7→(2,9), 8→(2,12),
  9→(2,13), 10→(3,14), 11→(3,15), 12→(3,16). Measured bus events: (3,1) = "DUALSENSE" (bus type 1, subType 22);
  (3,14) showed up as a "PS VR2 Sense" controller; (3,15) and (3,16) = bus subType 23 and 24. We use (3,1) only.
- Side effect, M(13.00): every new pad makes the console send HDMI-CEC One-Touch-Play (the TV switches to the console)
  unless the creating process is Remote Play itself. A payload cannot avoid it; the console setting can.
- Side effect, M(13.00), cause unknown: when the stream's pad was added for a user, that user's real DualSense got
  `DEVICE_REMOVED` (it disconnected) and worked again after the stream.
- Side effect, M(13.00), 2 of 7 session starts: the Avcap2 capture resource was withdrawn a few seconds after the pad
  appeared; the capture has to reopen (about 2 s).

### 2.2 Delete a device — `0x80104850` (write, 0x10 bytes)

Same request for pad, keyboard and mouse. PS `pad.c`, `kbm.c`, M(13.00).

| Offset | Type | Field |
| --- | --- | --- |
| 0x00 | u8 | `op` = **5** |
| 0x08 | u32 | handle |

The console shows "Keyboard disconnected" / "Mouse disconnected". M(13.00).

## 3. Virtual DualSense

### 3.1 Insert a state — `0x8018482C` (write, 0x18 bytes)

PS `pad.c`, U `vpad.c`. M(13.00).

| Offset | Type | Field |
| --- | --- | --- |
| 0x00 | u32 | handle |
| 0x08 | u64 | pointer to the state block (0xA8 bytes) |
| 0x10 | u8 | zero |

Every insert **replaces the whole state** and stays in effect until the next one. There is no counter, no sequence
number and no required cadence: Remote Play itself inserts once per network event, with no timer (PS `pad-input.md`,
S(13.00)). PS sends on change only and that worked in every test; its probe sent neutral states at 60 Hz, which also
works. D: one ioctl per `set_state`, no timer in the crate.

### 3.2 State block (0xA8 bytes)

PS `pad-input.md`: layout from the insert side and the title's read side of `libScePad`, which agree, S(13.00);
buttons, sticks, triggers, touch, gyro, accel and the rest values read back in a title, M(13.00).

| Offset | Type | Field | Notes |
| --- | --- | --- | --- |
| 0x00–0x0B | | header | the library writes zeros. The title's read side takes 0x00 as a u64 timestamp; whether the kernel stamps it is **unknown** |
| 0x0C | u32 | buttons | bit table below |
| 0x10 | u8 ×4 | left x, left y, right x, right y | 0..255, **128 = centre**, 0 = left / up |
| 0x14 | u8 | L2 analog | 0..255 |
| 0x15 | u8 | R2 analog | 0..255 |
| 0x17 | u8 | number of the valid touch set, 1..4 | always **1** (U calls it "present"). Titles ignore touch unless it is 1..4 |
| 0x18 | u32 | touch set 1: unknown | 0 |
| 0x1C | u8 | touch set 1: finger count | 0..2 |
| 0x20 | u8 | finger 0 id | 7 bits |
| 0x24 | u16 | finger 0 x | 0..1919 |
| 0x26 | u16 | finger 0 y | 0..1079 |
| 0x28 | u8 | finger 1 id | |
| 0x2C | u16 | finger 1 x | |
| 0x2E | u16 | finger 1 y | |
| 0x30–0x77 | | touch sets 2–4 (0x18 bytes each) | never written |
| 0x78 | f32 ×4 | orientation quaternion x, y, z, w | rest = (0, 0, 0, 1) |
| 0x88 | f32 ×3 | **angular velocity** x, y, z | rad/s, rest = 0 |
| 0x94 | f32 ×3 | **acceleration** x, y, z | g, rest = (0, **1**, 0) |
| 0xA0–0xA7 | | | 0 |

Buttons (`ScePadButton` bits; PS `pad.h`, U `vpad.h`):

| Bit | Button | Bit | Button |
| --- | --- | --- | --- |
| 0x00000001 | Create | 0x00000100 | L2 (digital) |
| 0x00000002 | L3 | 0x00000200 | R2 (digital) |
| 0x00000004 | R3 | 0x00000400 | L1 |
| 0x00000008 | Options | 0x00000800 | R1 |
| 0x00000010 | D-pad up | 0x00001000 | Triangle |
| 0x00000020 | D-pad right | 0x00002000 | Circle |
| 0x00000040 | D-pad down | 0x00004000 | Cross |
| 0x00000080 | D-pad left | 0x00008000 | Square |
| 0x00010000 | PS | 0x00100000 | Touchpad click |
| | | 0x00200000 | Mute (mic) |

- The digital L2/R2 bits are separate from the analog bytes. PS sets them when the analog value is ≥ 8. D: we do the
  same in `encode_state` (a state with a pulled trigger and no digital bit is something no real pad sends).
- Mute = 0x00200000: each press toggles the user's mic mute and shows the console's mic icon (muted, then unmuted
  on the next press). Found by pressing 0x20000, 0x40000, 0x80000, 0x200000, 0x400000 and 0x800000 in turn with
  screenshots between; only 0x200000 did anything. M(13.60).
- No battery field (M 13.60, 2026-12-01): the console shows every virtual pad full and charging. Writing 0x05 ("half,
  not charging" in a DualSense report) and 0xFF into every byte of the state block whose meaning is unknown (0x00–0x0B,
  0x16, 0x18–0x1F, 0x21–0x2B, 0x30–0x77, 0xA0–0xA7), one by one and in groups, never changed the control center's
  battery icon. The info block (3.3) has no battery either, and `0xC0184852` does not see a real Bluetooth / USB
  DualSense at all (only pads added through `/dev/hid`), so a real pad's block could not be compared.
- Bit 31 is read-only: `scePadReadState` reports it while the Create menu is open, and reports no fingers then;
  angular velocity still gets through. M(13.00).
- Touch: a finger is **down while it is listed**. There is no pressed flag and no pressure. Lifting = the count drops;
  the library copies only `count` entries into a zeroed block. S(13.00). Readback M(13.00): 0.5/0.5 → 960/540,
  0.25/0.75 → 480/809, second finger 0.75/0.25 → 1439/270, each with its own id.
- Touch range: y 0..1079 from the code (S 13.00); x 0..1919 **A** (PS: the resolution comes from the kernel's info
  block; both Sony pads are 1920 wide). The id is 7 bits (Remote Play masks 0x7F); PS hands out rolling ids per new
  finger (the rolling is PS's assumption).
- Motion units, PS: acceleration in **g** (the rest value proves the scale; 9.80665 m/s² on y read back as 1.0,
  M 13.00); angular velocity in **rad/s** (10/20/30 °/s read back as 0.175/0.349/0.524, M 13.00). Remote Play's network
  format spans ±30 rad/s and ±5 g (S 13.00).
- Motion axes: the DualSense's own (x right, y up through the touchpad, z toward the player), **A**: PS inferred it
  from the rest value (0, 1, 0) and from Chiaki passing SDL's values through unchanged. Signs are not measured.
- Orientation: Remote Play forwards a quaternion its client computed; the console does not derive it. A pad that
  leaves it at rest gives titles that read only orientation no movement. PS keeps rest. While it is unmeasured whether
  the kernel treats the floats as fused or raw, keep **w ≥ 0** (PS `pad-input.md`, S 13.00).
- The rest state matters: an all-zero block is **not** neutral. Sticks at 0 mean up-left, and a title read 0,0,0
  acceleration and a null quaternion from a pad whose block stayed zero (M 13.00). D (as U does): insert a neutral
  state right after the add.
- Conditions on the title's side for motion to arrive (S 13.00, not measured): the title did not switch the motion
  sensor off; bit 0 of the capabilities in the kernel's info block (+0x84) is set; the read ioctl says the floats are
  already fused. For class 3 / subtype 1 these are unknown, but motion did arrive in the M(13.00) readback.

### 3.3 Device info (diagnostic only) — `0xC0184852`

PS `pad-input.md`, S(13.00), proposed as a test and **never run** by the source.

Request: `u8 0` @0x00, `u32 handle` @0x04, `u64 pointer` @0x10 (0x18 bytes); the kernel fills an info block of 0xA8
bytes: USB vendor/product id at +0x10/+0x12, capabilities at +0x84 (bit 0 = motion), +0x88, touch resolution at
+0xA0/+0xA2 (expected 1920, 1080; a DS4 product id 0x05C4 would make titles rescale y by 1080/942).

### 3.4 Life cycle, PS and Create

- Open: add → (bind, chapter 5) → insert neutral. Close: insert neutral → delete → `close(fd)`. PS, U.
- **PS** (M 10.20, a virtual pad, from inside a game): held up to 375 ms = a press (control center); 400–425 ms did
  nothing or went home; from 450 ms on it always went home. PS uses 650 ms for a deliberate long press.
- **Create**: a press opens the Create menu, which records and broadcasts the screen. M(13.00).
- **Touchpad click** is only the button bit 0x00100000; Remote Play sets it the same way. S(13.00).
- A remote player with PS/Create can leave the game, reach Settings or shut the console down. Both projects gate
  them: PS gives them to the host's own pad only (option to allow all); U blocks them for friends by default, except
  the first PS press that answers the console's question. This is host policy (`buttons::MENU` in the crate).
- Several pads on one user (M 13.00): the console's own screens take input from all of them, a title only from one.
  With a test tool's pad attached first, the title ignored the stream's pad completely.
- Limit: the console takes **4 controllers** (real and virtual together); the next one gets "No more controllers can
  be connected" on the TV. U `FAQ.md`. It also keeps **4 signed-in sessions**: signing a fifth profile in fails with
  `0x80960101`. PS, M(10.20). A tester ran 4 players (1 DualSense + 3 virtual) on 10.20 (PS, reported, not measured).

### 3.5 A killed owner, and leftovers

- Keyboard and mouse, U `vinput/README.md`, **M(13.60)**: a process ended by SIGKILL never deletes its devices and
  they **stay**, holding the user's slot 0. Every later device lands on slot 1 (handle low bits 1), and a reader of
  slot 0 sees nothing. Deleting the leaked handles **from a new process** works (rc 0) and new devices are on slot 0
  again. No console restart needed.
- Pad: not measured the same way. **A, ours**: it behaves alike (same node, same add and delete requests). Supporting
  it: PS saw a test tool's pad stay attached and make the console ask "Who's using this controller?" at every stream
  start until it was detached (M 13.00).
- The output ioctl (chapter 6) works with any handle from any process, M(13.00), so handles are system-wide.
- D: the crate keeps a journal of the handles it holds (`/data/pulsar-ps5/input-devices`); `cleanup_leftovers()`
  deletes what a predecessor left, with the delete ioctl of 2.2 for every kind (U deleted its leftovers through the
  library's `DeleteDevice`; that this is the same ioctl is S(13.00), PS). Handles restart after a reboot and could
  then name a real controller, so the journal carries the boot time (wall clock minus monotonic clock) and is
  discarded, not replayed, when the console was restarted since. It only works if at most one host runs at a time.

## 4. What games send back

### 4.1 Output ioctl — `0x80684830` (write, 0x68 bytes)

PS `pad-output.md`: the single ioctl behind `scePadVirtualDeviceGetRemoteSetting` (NID `LKXfw7VJYqg`), S(13.00) +
M(13.00). Remote Play calls it **every 10 ms** per pad; PS polls at the same rate. U `vpad.c` reads it on request.

| Offset | Type | Field |
| --- | --- | --- |
| 0x00 | u32 | handle |
| 0x08 | u64 ×12 | pointers; the kernel writes each field through its own pointer |

An unknown handle gives all zeros, not an error. M(13.00).

| # | Size | Field | Evidence |
| --- | --- | --- | --- |
| 1 | u32 | unknown: 1 shortly after connecting, then 0 | M(13.00) |
| 2 | 2 bytes | unknown, always 0 (give it 4 bytes of room) | M(13.00) |
| 3 | 2 bytes | **motors: large, small** (0..255; give it 4 bytes of room) | M(13.00): strength 0.25 on the small motor read `0, 63` |
| 4 | 3 bytes | **light bar R, G, B** (give it 4 bytes of room) | M(13.00): system blue `0,0,255`, a title's `127,240,216` |
| 5 | 24 bytes | **trigger effects** | M(13.00), below |
| 6 | u32 | vibration mode: 1, then 2 after a title calls `scePadSetVibrationMode(handle, 2)` | M(13.00), meaning A |
| 7–12 | u32 each | unknown: `1,0,1,1,0,…` inside titles, 0 otherwise | M(13.00) |

- Remote Play does not forward the motors while field 6 is 1 (S 13.00). PS forwards every change regardless and never
  saw motor values in mode 1.
- **Player LEDs: no field is identified.** Unknown (maybe among 7–12).
- Measured latency of the whole chain (press sent by a client → rumble start seen by that client): 6–22 ms, stop
  30–50 ms later. PS, M(13.00).

### 4.2 Trigger effect block (field 5, 24 bytes)

PS `adaptive-triggers.md`, S(13.00) for the layout, M(13.00) and M(9.60) for content.

| Byte | Meaning |
| --- | --- |
| 0 | mask of the last `scePadSetTriggerEffect` call (bit 0 = L2 block valid, bit 1 = R2 block valid); measured always 0x03 |
| 1 | **L2** effect mode |
| 2–11 | L2: 10 parameter bytes |
| 12 | **R2** effect mode |
| 13–22 | R2: 10 parameter bytes |
| 23 | unused, measured 0 |

- Modes are the DualSense's own: `0x05` off, `0x21` feedback (resistance), `0x25` weapon, `0x26` vibration,
  `0x22` bow. Mode + 10 parameters are exactly what a DualSense output report takes for one trigger, so they can be
  passed to a real pad unchanged.
- Rest value: `03 05 00×10 05 00×10 00` (both off). M(13.00).
- Second block = R2 confirmed (a tool that hardened only R2 changed only the second block); first = L2 by
  elimination (a car set both). M(13.00).
- Changes are seconds apart in Teardown; Astro's Playroom steps an effect every 100 ms. No throttling needed.
- Not every title fills it for a virtual pad: Teardown, Uncharted (9.60), Astro's Playroom do; GTA III did not in
  two sessions (scene unknown).
- Open: what the kernel does with the other trigger when a call's mask names only one.

### 4.3 Haptics (not part of this crate)

PS `haptics.md`. PS5-native games drive the DualSense's voice-coil haptics through an audio-like channel and usually
leave the classic motors at 0 (Astro's Playroom and Uncharted do; GTA III DE and UFC 3 use the motors). The channel is
`sceAvcap2OpenHaptic` / `sceAvcap2ReadHaptic` — capture, not `/dev/hid`:

- `sceAvcap2OpenHaptic(handle **, cfg[0x18], u8 0)`, cfg = size 0x18, kind 0, purpose 2, **encoder 2**, resource id,
  flag 0 (encoders 0 and 1 give `0x81950001`). M(9.60), M(13.00).
- `sceAvcap2ReadHaptic(handle, buffer, header[0x18], flags)`: the payload starts at `buffer + 8`, capacity 0x800.
  Calling it with `ReadAudio`'s argument order faulted (signal 11 at address 0x10000). M(9.60).
- 47 packets per second of 2048 bytes: float stereo; only the **first 64 frames** of a packet are samples (3 kHz, the
  rate of the DualSense's Bluetooth haptics), the rest is padding. M(9.60), same rate on 13.00.
- The channel is the console's, not one pad's: with two pads only the first player's actions are in it.
- PS wraps these calls in a fault guard (a signal handler that jumps out) because the call shape was guessed per
  firmware, and blocks the channel with a marker file after a fault.

M(13.60, 2026-12-01, Pulsar): with this shape (cfg `{0x18, kind 0, purpose 2, encoder 2, RA id of the capture
session}`, flag 0) the channel opens on the stream's capture session and gives 2048-byte packets at once, with a
virtual pad and no crash. Played as `Ds5Media::Slot` on a client's DualSense they work, but only while the pad's
state leaves "rumble, not haptics" (byte 0 bit 1) clear: with it set a DualSense ignores its haptics stream
(`PadOutput::to_ds5_set_state` sets it only while the classic motors run).

Controller speaker, M(13.60, 2026-12-01): `sceAvcap2OpenPadSpk(h**, cfg 0x18, u8)` (export table only) answered
`0x81950001` for every kind 0..3 × purpose 0..7 × encoder 0..4 with the capture session's RA id, on a running
stream, and again (64 calls) with each config word in turn set to 0..4, the user id, the virtual pad's handle or the
RA id, with the third argument 0 and 1; a real DualSense was connected throughout. No call crashed. The capture
service also answers that code when the client's ownership bitmask lacks the channel, so the speaker is probably
reserved to a privileged client (Remote Play) or another ResourceArbitrator profile; settling it needs the
`SceAvCapture` validator (`0x10AA0` family) read. Not used.

This belongs to `ps5-avcap`. Pulsar has a real haptics transport (`Ds5Media::Slot`), so the samples could go to a
client's DualSense as haptics instead of being folded into rumble as PS does.

## 5. Users and seats

### 5.1 User ids and the user service

- A user id is a u32, also the name (8 hex digits) of the profile's folder in `/user/home`. `0` and `0xFFFFFFFF`
  are not users; `0xFFFFFFFF` is the system's "no user". Ids can be negative as `i32`. PS `console_users.c`,
  `profile_seat.c`.
- Every profile on the console, signed in or not: the 8-hex-digit folders of `/user/home`. Needs no special
  credentials. M(10.20).
- `sceUserServiceInitialize(NULL)` **must** run before any other `sceUserService*` call; `0x80960003` means
  "already initialised" and counts as success. Initialise once per process and **never terminate**: another thread may
  be inside a call. PS `user_service.c`.
- `sceUserServiceGetForegroundUser(i32 *)`: the profile in front (whoever the TV shows); `0xFFFFFFFF` = nobody (the
  console waits at sign-in). PS, U.
- `sceUserServiceGetLoginUserIdList(i32 *list)`: the signed-in users, at most 4, unused entries −1. PS passes a
  larger array filled with −1. M(13.00): returned two users after a guest joined.
- `sceUserServiceGetUserName(i32 user, char *name, size_t size)`: the name as the console shows it (UTF-8). Works
  with a payload's own credentials. M(10.20).
- **Do not call** `sceUserServiceGetRegisteredUserIdList`: without SceShellCore's credentials it stops the calling
  thread. M(10.20).
- `sceUserServiceLogin(i32 user, 0, 0, 0)` / `sceUserServiceLogout(…)` sign a profile in or out without asking for
  its passcode, but only with SceShellCore's authid (`0x3800000000000010`) and all capabilities, which PS borrows for
  that one call through the SDK's `kernel_set_ucred_*`. A borrowed authid kept for good has made consoles restart in
  other payloads. M(10.20). **Not implemented in this crate.**
- **Link, do not load**: PS's host froze (process state 4, unkillable even by SIGKILL, console restart needed) when
  `libSceUserService` and `libSceSystemService` were loaded at run time with `sceKernelLoadStartModule`; with the
  libraries linked through the SDK stubs the same calls worked. Cause unknown. M(13.00).

### 5.2 Who gets a new pad

The user id in the descriptor (0x1C) is a hint, not the last word: SceShellCore's login manager looks at every new
controller about **10 ms** after the bus announces it and decides.

| Descriptor user | What the console did | Evidence |
| --- | --- | --- |
| a signed-in user, and no other virtual pad around | pad assigned to that user, no question (PS `STATUS.md`). PS's first probe and its `pad.h` say instead that a new controller makes the console ask once, so expect either | PS, M(13.00), two observations that disagree |
| a signed-in user, while another virtual pad was attached | asked "Who's using this controller?" at every stream start; the game got **no input** until it was answered | PS, M(13.00) |
| any | on 10.20 the id "is not what the system goes by": it asks for every new controller unless exactly one profile is signed in and that profile has no controller | PS, M(10.20) |
| the foreground user, who already holds a controller (U's Play Together) | asks on the pad's first **PS** press; the friend picks "Quick Play" (one-time guest) or a user. Picking the stream's own user moves that user to the pad and ends Remote Play | U `vpad.h`, `FAQ.md` |
| `0xFFFFFFFF` | a DualSense without user; the question comes up **for that device only**, offering the signed-in users and "Add User". It can only be answered from that controller. A guest took 3–7 s to get a user | PS, M(13.00); tester on 10.20 |
| `0x0B000000 \| b0 << 8 \| b1` (what Remote Play passes) | bus event with user 0, assigned to the foreground profile without question | PS, M(13.00) |

- While the question is open for a pad, its presses do not reach the title. M(13.00).
- A pad nobody owns is not a player: titles see a controller only once it has an owner.
- Keyboard and mouse added for a user (M 13.00): the bus lists them as device type 7 (keyboard) and 8 (mouse), assigns
  them to the signed-in user **without asking**, and shows "Keyboard connected" / "Mouse connected".

### 5.3 Binding a pad to a chosen profile (libSceMbus)

PS `profile_seat.{h,c}`, M(10.20, PS5 Pro, 2026-11-06). U `vinput_mbus.c`, `vinput_companion.c` implement the same in
their companion process; U's README says to probe it first, it reports no measurement of its own.

- Library: `/system/common/lib/libSceMbus.sprx`, no SDK stub, functions by NID (verified with `prospero-nid`):

| Function | NID | Signature |
| --- | --- | --- |
| `sceMbusInit` | `wRPXMGtkOq0` | `int (u64 0, u64 0)` |
| `sceMbusBindDeviceWithUserId` | `Cpo6sQmnZgU` | `int (u64 device, i32 user)` |
| `sceMbusGetDeviceInfo_` | `RsKVKhSWt28` | `int (u64 device, void *info, u32 size)`, size exactly **0x100**, owner `u32` at **+0xC8** (0 = none) |
| `sceMbusDisconnectDevice` | `WNxCIjZdcTo` | resolved by U's probe, never called by anyone |

- `sceMbusInit(0, 0)` first, or bind reads a null pointer. It can fail for a while right after a host restart
  (2 of 4 restarts): retry, at most once a second. PS.
- The bus device id of a **pad is its add handle**. A **keyboard is `handle | 3 << 48`**, a **mouse
  `handle | 4 << 48`** (`0x3000000660100`, `0x4000000670000` in the login manager's log); PS falls back to the bare
  handle if that form is refused.
- **Timing rule**: bind immediately after the add, before the login manager looks (about 10 ms). PS measured binds
  within 1 ms; then the log says `[onDeviceAdded] Assigned device userId:…` and no question appears.
- The add can return before the bus knows the device: bind then answers **`0x809b0005`** (no such device). Retry every
  1 ms, 30 times at most. PS, same in U.
- The profile must be **signed in**. PS signs it in first (5.1); U offers only profiles that are signed in.
- The bus stays busy after devices were removed: a device added 50 ms after a removal lost the race once
  (1 of 48, against 0 of about 210 otherwise). PS waits until **250 ms** after its last removal before adding a
  device it is going to bind. M(10.20).
- Keep watching: someone can still answer a question that slipped through and move the device. PS reads the owner
  every **100 ms** (U about once a second) and binds it back, at most **5** times per device.
- After the binding process restarts, pads stay bound (the console keeps that). U.
- **Hazard**: `sceMbusInit` is the call that froze U's helper process (chapter 7). PS calls it in its long-lived host
  without that problem. In this crate it sits behind an `unsafe` constructor.

## 6. Keyboard and mouse

There are two ways to feed them. They differ in block layout because the library converts its public struct to the
kernel's block.

### 6.1 Raw path: ioctls on `/dev/hid`, no library

PS `kbm.c`, `docs/re/keyboard-mouse.md`: S(13.00) for the layouts, M(13.00) for behaviour. Add and delete as in
chapter 2. PS used this path on 10.20 too (its seat code logs these devices there).

**Keyboard insert — `0x80104874`** (write, 0x10 bytes): `u32 handle` @0, `u64 pointer` @8 to a 0x20-byte block:

| Offset | Type | Field |
| --- | --- | --- |
| 0x08 | u8 | unknown (the library writes 0x20 or 0 from a public field); PS writes 0 |
| 0x09 | u8 | modifiers, HID bits: 0x01 LCtrl, 0x02 LShift, 0x04 LAlt, 0x08 LGUI, 0x10 RCtrl, 0x20 RShift, 0x40 RAlt, 0x80 RGUI |
| 0x0A | u8 | LEDs (`& 7`) |
| 0x0B | u8 | number of held keys, **at most 16** |
| 0x0C | u8 | connected = 1 |
| 0x10–0x1F | u8 ×16 | held keys as HID usages (keyboard page 0x07), one byte each |

Each block replaces the whole state, like a HID report.

**Mouse insert — `0x80104875`** (write, 0x10 bytes): same request shape, block of 0x50 bytes:

| Offset | Type | Field |
| --- | --- | --- |
| 0x10 | u8 | 1 |
| 0x14 | u16 | 0 |
| 0x16 | i16 | x movement since the last block |
| 0x18 | i16 | y movement since the last block (down is positive) |
| 0x1A | u8 | buttons: 0x01 primary, 0x02 secondary, 0x04 middle; 0x08 back and 0x10 forward are **A** (HID order) |
| 0x1B | i8 | wheel |
| 0x1C | i8 | tilt (horizontal wheel) |
| 0x24 | u32 | 4 |

The mouse is **relative only**. There is no absolute pointer device.

### 6.2 Library path: `libSceKeyboard` / `libSceMouse`

U `vinput_dev.c`, **M(13.60)** with a homebrew reader (PS5Term) watching: every move, click, wheel notch and key
arrived. U's changelog also reports devices starting and stopping cleanly on 11.60 (a user's report).

Call order that worked:

1. `sceUserServiceInitialize(NULL)`.
2. `sceKernelLoadStartModule("/system/common/lib/<name>", 0, NULL, 0, NULL, &start)` for `libSceMouse.sprx`,
   `libSceKeyboard.sprx`, **and also `libSceMbus.sprx` and `libScePad.sprx`** (loading Mouse does not pull Mbus in).
3. Resolve by **name** with `kernel_dynlib_dlsym`: `sceMouseInit`, `sceMouseVirtualDeviceAddDevice`,
   `sceMouseVirtualDeviceInsertData`, `sceMouseVirtualDeviceDeleteDevice`, and the four `sceKeyboard…` equivalents.
4. `sceMouseInit()`, `sceKeyboardInit()` (no arguments, return 0). Without them AddDevice answers `0x80df0005`
   (mouse) / `0x80da0005` (keyboard), "not initialised".
5. `int …VirtualDeviceAddDevice(const param *, void *out)`: param is 32 bytes, `i32 user` @0, `u8 subtype = 0` @4,
   rest zero; `out` gets the i32 handle in its first 4 bytes (U passes 256 zeroed bytes). The device belongs to that
   user; U always passes the foreground user and re-creates the devices when the foreground user changes.
6. `int …VirtualDeviceInsertData(int handle, const void *data)`.
7. `int …VirtualDeviceDeleteDevice(int handle)`.

Mouse data, 40 bytes:

| Offset | Type | Field |
| --- | --- | --- |
| 0x00 | u64 | timestamp, microseconds of `CLOCK_MONOTONIC` |
| 0x08 | u8 | connected = 1 |
| 0x0C | u32 | buttons: bit 0 left, bit 1 right (HID order) |
| 0x10 | i32 | x, relative |
| 0x14 | i32 | y, relative |
| 0x18 | i32 | wheel, **+1 = up** |
| 0x1C | i32 | tilt |

Keyboard data, 96 bytes:

| Offset | Type | Field |
| --- | --- | --- |
| 0x00 | u64 | timestamp, microseconds |
| 0x14 | u32 | number of keys down, ≤ 16 |
| 0x18 | u32 | LEDs |
| 0x1C | u32 | modifiers (HID modifier byte) |
| 0x20 | u16 | kind = 0 |
| 0x22 | u16 ×16 | held keys, HID usages |

### 6.3 Measured behaviour

- **Latency**: an event reached the reader 4–15 ms (typically 8 ms) after its insert. U, M(13.60).
- **First input after the add is lost**: a key at 0 ms was dropped, from 50 ms on every key arrived. PS waits
  **150 ms** after adding a device. M(13.00). In a title the very first mouse movement after connecting did not arrive.
- **Text right after the add**: a text field lost the first 0.6–0.8 s of typing; PS waits **1 s** before typing a
  text on a fresh keyboard. M(13.00).
- **Short presses are not seen**: down and up 1 ms apart were lost. PS holds keys and mouse buttons at least
  **30 ms**. M(13.00).
- **Home screen**: arrow keys move the focus like the D-pad. Print Screen opens the Create menu, Pause the control
  center; no other key or chord opened a system menu (every key tried, M 10.20).
- **Browser**: keys reach a page only while a text field is focused and the on-screen keyboard is open; then typing
  works, with Shift. The browser's pointer ignores the mouse. M(13.00).
- **Games**: Planet Zoo shows a pointer that follows the mouse (about half the reported pixels in its menu) and takes
  a left click. A title reads the mouse only if it imports `libSceMouse` (on PS's console: Planet Zoo, the Mario 64
  port, PS5SX2, Prospero Win). M(13.00). On 13.60 U proved delivery to a homebrew reader only: **"not proven yet that
  a game takes the events"**.
- Untested anywhere: the wheel and tilt in a title (raw path), right/middle/side buttons, modifiers other than Shift,
  the LED field.

## 7. The Init hang, and how each project avoids it

| Call | Where | What happened | Source |
| --- | --- | --- | --- |
| `scePadInit` | inside a payload | hangs | PS `pad.c` |
| `sceKeyboardInit` | inside a payload (13.00) | crashed the payload before any device was made | PS `keyboard-mouse.md`, M(13.00) |
| `sceMouseInit` / `sceKeyboardInit` | inside U's long-lived helper (13.60), on a request thread under its API lock | the whole process stopped answering, stayed listed and **could not be killed** | U `vinput/README.md`, M(13.60) |
| `sceMbusInit` | reached through the above | same freeze | U |
| `sceMbusInit` | PS's long-lived host (10.20) | works; sometimes fails for a while after a restart | PS, M(10.20) |
| the same Init calls | a small fresh process that loaded Mbus and Pad first (13.60) | work, cold start to devices up 0.68 s | U, M(13.60) |

What Init does (U's disassembly of the 13.60 modules, S 13.60): `sceMouseInit` returns 0 if it already ran, creates
and locks a mutex, calls **`sceMbusInit`**, opens `/dev/hid`, zeroes its tables. `sceKeyboardInit` is the same.
`sceMbusInit` swaps a state word 0→1 (a second caller spins on `usleep(10)` with no timeout while it is 1), builds an
IPC client and tries to connect up to 50 times, 100 ms apart; **nothing bounds a connect that never returns**.

U's ranked, unproven causes: (1) `libSceMbus` was not loaded in the helper, so the lazily bound `sceMbusInit` went
through the dynamic linker for a missing symbol and blocked there; (2) the Mbus IPC connect blocked in the kernel
because the helper's credentials differ (uid 0, all capabilities, authid `0x4800000000000006` instead of a payload's
`0x480000001000000e`, other threads swapping the authid meanwhile); (3) a stuck Mbus state word after a first stalled
Init; (4) `open("/dev/hid")` blocking (unlikely).

How they avoid it:

- **PS never calls Init.** Pad, keyboard and mouse are driven with raw ioctls only (chapters 2, 3, 6.1). Its only
  library call near this is `sceMbusInit`, for seats.
- **U uses a companion process** (`ps5u-vinput`): the helper sends an embedded ELF to the loader on
  `127.0.0.1:9021`, talks to it on `127.0.0.1:9184`, kills it by pid when it is silent for 1 s, and never restarts one
  that hung in Init. Pads stay in the helper (raw ioctls).

**D, for this crate:**

- `VirtualKeyboard::open` / `VirtualMouse::open` use the **raw path**: no Init, no library, nothing that can hang.
  Unverified on 13.60.
- The library path exists as the fallback that *is* measured on 13.60: `InputLibrary::init_in_process()` is
  `unsafe` and documented as able to freeze the process beyond SIGKILL. It follows U's working order (user service,
  all four modules loaded before any Init). **No companion process is built.** If it is ever used, call it once, early,
  from a thread of its own, before any other thread touches Sony libraries, with the payload's original credentials.
- `Mbus::init()` is `unsafe` for the same reason.

## 8. Resolving symbols in a payload

- Linkable stubs in the SDK (`target/lib`, listed 2026-11-28): `libSceAgc`, `libSceAgcDriver`, `libSceAppInstUtil`,
  `libSceAudioOut`, `libSceFsInternalForVsh`, `libSceGLSlimVSH`, `libSceGnmDriver`, `libSceGnmDriverForNeoMode`,
  `libSceHttp`, `libSceHttp2`, `libSceImeDialog`, `libSceIpmi`, **`libSceKeyboard`**, `libSceLibcInternal`,
  `libSceNet`, `libSceNetCtl`, `libSceNotification`, **`libScePad`**, `libScePosixForWebKit`, `libSceRandom`,
  `libSceRegMgr`, `libSceRemoteplay`, `libSceSsl`, `libSceSysCore`, `libSceSysmodule`, `libSceSystemService`,
  **`libSceUserService`**, `libSceVideoOut`, `libkernel` / `libkernel_sys` / `libkernel_web`, plus `libc.a`,
  `libpthread.a`, `libunwind.a`, `crt1.o`.
- **No stub**: `libSceMouse`, `libSceMbus`. They are loaded at run time.
- `libSceUserService.so` exports everything of chapter 5.1 (`Initialize`, `GetForegroundUser`,
  `GetLoginUserIdList`, `GetUserName`, `Login`, …): link with **`-lSceUserService`**.
- `libScePad.so` exports the `scePadVirtualDevice*` functions and `scePadInit`; `libSceKeyboard.so` exports
  `sceKeyboardInit` but **no** virtual-device function. We need neither stub: the raw ioctls replace them.
- `prospero-clang` links `crt1.o`, `-lc`, `-lSceLibcInternal`, `-lSceNet`, `-lkernel_web` by default.
  `libkernel_web` has `sceKernelLoadStartModule`, `sceKernelDlsym`, `sceKernelSendNotificationRequest`, `ioctl`.
- Run-time loading: `kernel_dynlib_handle(pid, "libX.sprx", &handle)` finds a module that is already loaded; else
  `sceKernelLoadStartModule("/system/common/lib/libX.sprx", 0, NULL, 0, NULL, &start)` returns the handle (> 0) or a
  negative error.
- Lookup: `kernel_dynlib_dlsym(pid, handle, "name")` by name, `kernel_dynlib_resolve(pid, handle, "NID")` by NID.
  Both come from the SDK's `crt1.o` and read the kernel's dynlib tables directly. `pid` is `getpid()` (U) or −1 (PS).
  **`sceKernelDlsym` and `dlsym` answer `0x80020003`** for these libraries, U M(13.60), so they are not used.
- A failed lookup returns 0 or a small number: treat anything ≤ 0x10000 or ≥ 0x0000800000000000 as unresolved;
  calling it ends the process. U.
- A NID is derived from the symbol name; `prospero-nid <name>` prints it. Checked here: `sceMbusInit` →
  `wRPXMGtkOq0`, `sceMbusBindDeviceWithUserId` → `Cpo6sQmnZgU`, `sceMbusGetDeviceInfo_` → `RsKVKhSWt28`,
  `scePadVirtualDeviceGetRemoteSetting` → `LKXfw7VJYqg`, `scePadVirtualDeviceInsertData` → `IWOyO5jKuZg`,
  `scePadVirtualDeviceAddDevice` → `N7tpsjWQ87s`.
- The SDK's kernel helpers depend on per-firmware kernel offsets inside the SDK; v0.45 runs on 13.60
  (`docs/agents/rust-on-ps5.md`).

## 9. Firmware differences the sources mention

| Item | 9.60 | 10.20 | 11.60 | 13.00 | 13.60 (ours) |
| --- | --- | --- | --- | --- | --- |
| Pad add / insert / delete, 0xA8 blocks | – | used (4-player report; seat work) | – | **measured** | not stated. U ships the same requests and its test console is 13.60, but notes no pad measurement |
| Pad touch + motion offsets, units | – | – | – | **measured** (title readback) | unknown |
| Output ioctl, 12 fields | – | – | – | **measured** | unknown |
| Trigger block content | measured (Uncharted) | – | – | **measured** | unknown |
| Raw keyboard / mouse ioctls and blocks | – | used | – | **measured** | **unknown** |
| Library keyboard / mouse | – | – | start/stop reported clean | `sceKeyboardInit` crashed a payload | **measured** (companion process) |
| `AddDevice` → ioctl `0xC018482A`, 4-byte handle | – | – | – | static | **static + measured** |
| Leftovers survive SIGKILL, deletable from a new process | – | – | – | – | **measured** (keyboard, mouse) |
| Descriptor user id decides the owner | – | no (login manager decides) | – | yes when it is the only virtual pad | unknown |
| `sceMbusBindDeviceWithUserId`, info owner +0xC8 | – | **measured** | – | – | unknown |
| `sceUserServiceGetUserName`, `/user/home` listing | – | measured | – | – | unknown |
| PS hold thresholds (375 / 450 ms) | – | measured | – | – | unknown |
| Haptic channel (Avcap2) | measured | – | – | measured | unknown |

PS states it plainly (`docs/firmware-porting.md`): the pad has **no firmware switch**; ioctl numbers, block size and
field offsets are unverified outside 13.00. (Our capture work already met a real 13.00 → 13.60 layout change in the
Avcap2 video record, so a shifted input block is plausible, not just theoretical.)

## 10. Mapping from Pulsar (`from_pulsar`, cargo feature `pulsar`)

Pulsar's control events are `pulsar_core::service::InputEvent`.

### 10.1 Gamepad (`Gamepad`, `GamepadSlot`, `GamepadDisconnect`)

`Gamepad(state)` is slot 0. Slots 0..3 are accepted (the console's four controllers); higher slots are ignored.

| Pulsar `button::` | DualSense bit | | Pulsar `button::` | DualSense bit |
| --- | --- | --- | --- | --- |
| `A` | Cross | | `BACK` | Create |
| `B` | Circle | | `START` | Options |
| `X` | Square | | `GUIDE` | **PS** |
| `Y` | Triangle | | `L3` / `R3` | L3 / R3 |
| `LB` / `RB` | L1 / R1 | | `DPAD_*` | D-pad |

- `left_trigger` / `right_trigger` → L2 / R2 analog; the digital L2/R2 bits are added by `encode_state` at ≥ 8.
- Sticks: Pulsar's are `i16` with **+y up**; `PadState` is `i16` with **+y down** (the console's sense), so y is
  negated (saturating). `encode_state` maps −32768..32767 to 0..255 with 0 → 128.
- `GamepadState` has no touchpad, touchpad click or motion: those stay at rest.
- `GamepadDisconnect { slot }` → the host drops that `VirtualPad`.
- `kind` and `target` (Xbox 360 / DS4 emulation) are ignored: the console has exactly one pad type.

### 10.2 Raw DualSense (`Ds5Input { slot, report }`)

The 63 bytes after USB report id 0x01 (offsets as in Linux `hid-playstation`; pulsar-core `input/ds5/report.rs`):

| Report byte | Meaning | → `PadState` |
| --- | --- | --- |
| 0–3 | sticks, 0..255, 0 = up/left | sticks (`(v − 128) × 256`, lossless back to the same byte) |
| 4, 5 | L2, R2 | `l2`, `r2` |
| 7 low nibble | hat: 0 N, 1 NE, … 7 NW, 8 neutral | D-pad bits |
| 7 | 0x10 Square, 0x20 Cross, 0x40 Circle, 0x80 Triangle | same |
| 8 | 0x01 L1, 0x02 R1, 0x04 L2, 0x08 R2, 0x10 Create, 0x20 Options, 0x40 L3, 0x80 R3 | same |
| 9 | 0x01 PS, 0x02 touchpad click, 0x04 mute | PS, touchpad, mute (0x00200000) |
| 15–20 | gyro x, y, z, `i16` | rad/s = raw / 16 × π / 180 |
| 21–26 | accel x, y, z, `i16` | g = raw / 8192 |
| 32–35, 36–39 | touch points: byte 0 bit 7 = **not** touching, bits 0–6 id; x = b1 \| (b2 & 0x0F) << 8; y = b2 >> 4 \| b3 << 4 | `touches[i]`, x / 1919, y / 1079 |

- Scales are the DualSense's nominal ones (±2000 °/s at 16 LSB per °/s, 8192 LSB per g), the same pulsar-core's
  synthetic calibration describes. The pad's own calibration (feature report 0x05, sent as `DataMsg::Ds5Feature`) is
  **not applied**: a small constant gyro bias remains. A, ours.
- Axes are passed through unchanged (chapter 3.2, A).
- Orientation stays at rest (no fusion).

### 10.3 Keyboard (`Key { code, down }`, `Char`)

- `code` is a Linux **evdev** key code. `keymap::evdev_to_hid` turns it into a HID usage (keyboard page) or a
  modifier bit; the table covers every code of pulsar-core's `CLIENT_KEYS`. Positions are those of a US keyboard; the
  console's own keyboard layout setting decides the character.
- The eight modifier keys become bits of the modifier byte, not usages.
- `KeyboardState` keeps the held keys (at most 16; a 17th press is ignored) and yields the whole state after every
  change, which is what the console wants.
- `Char(c)`: the client already resolved a character. The console has no "type this code point" call, so printable
  ASCII is typed as its US key (with Shift where needed) and anything else is dropped. The mapper returns
  `Action::Type`; the host must hold the key ≥ 30 ms and release it (chapter 6.3). As PS does for client text.

### 10.4 Mouse

| Pulsar | PS5 mouse |
| --- | --- |
| `PointerRelative { dx, dy }` | relative movement; fractions carry over to the next event |
| `PointerMotion { x, y }` (absolute 0..1) | **converted to relative**: difference to the previous absolute position × a nominal 1920 × 1080 surface. The first sample only sets the reference. The console has no absolute pointer, and titles scale the mouse themselves, so the pointer will not track the client's cursor exactly. A relative event clears the reference |
| `PointerButton { button, down }` | 0 → 0x01 left, 1 → 0x02 right, 2 → 0x04 middle, 3 → 0x08 back, 4 → 0x10 forward; other ids ignored |
| `Scroll { dx, dy }` (browser pixels, 100 = one notch, +dy down, +dx right) | wheel = −dy / 100 notches (**+1 = up**, measured on 13.60 through the library), tilt = +dx / 100 (sign A); fractions carry over |

### 10.5 Not mapped

`Pinch`, `Pen`, `Touch` (screen touch), `Gesture`: the console has no such devices. They return `Action::None`.

### 10.6 Back to the client

- Motors → `DataMsg::Rumble { slot, large, small }` (0..255 each, as read).
- For a client that sent `Ds5Caps`: `DataMsg::Ds5Output { slot, report }`, a DualSense SetStateData block (63 bytes,
  pulsar-core `report.rs`) built by `PadOutput::to_ds5_set_state`: byte 0 flags (0x01 rumble emulation, 0x02 rumble
  not haptics, 0x04 right trigger, 0x08 left trigger), byte 1 flag 0x04 (light bar colour), byte 2 small motor, byte 3
  large motor, bytes 10–20 R2 mode + 10 parameters, bytes 21–31 L2 mode + 10 parameters, bytes 44–46 light bar RGB.

## 11. Risks and unknowns

In the order to check on the console (13.60). Each step is a few lines of probe code on top of the crate.

1. **Pad add / neutral / delete on 13.60.** `VirtualPad::open(PadUser::Foreground)`, hold 10 s, drop. Expect: ioctl
   0, handle ≥ 0, a controller appears for the user, disappears on drop. Watch for: the TV switching input (CEC), the
   real DualSense disconnecting, "Who's using this controller?".
2. **State layout on 13.60.** Press Cross / D-pad on the home screen (focus moves), then sticks and triggers in a
   title. A shifted block shows as wrong buttons or a stuck stick.
3. **Who owns the pad.** Repeat step 1 while a real DualSense is connected for the same user, and with
   `PadUser::Ask`. Note when the question appears and whether a title takes input from both pads.
4. **Output ioctl.** Poll `read_output` every 10 ms in a title with classic rumble (GTA VI?) and one with adaptive
   triggers; log changes. Expect the rest trigger block `03 05 … 05 …`, system blue on the light bar first.
5. **Leftovers.** Kill the payload with a pad open; start again, call `cleanup_leftovers()`; expect the pad to go.
   This is assumed for pads (measured only for keyboard/mouse).
6. **Raw keyboard on 13.60.** `VirtualKeyboard::open`, wait 150 ms, tap Right on the home screen. Expect "Keyboard
   connected" and the focus moving. If the add works but keys do nothing, the insert number or block changed.
7. **Raw mouse on 13.60.** Same with `VirtualMouse`, in a title that reads a mouse. Check wheel direction, tilt and
   the side buttons, never measured.
8. **Only if 6/7 fail: the library path.** `unsafe InputLibrary::init_in_process()` in a **throwaway payload first**
   (a thread calls it while the main thread writes a heartbeat file). It can freeze that process beyond SIGKILL; a
   console restart clears it. U measured it working in a small fresh process on 13.60.
9. **Mbus bind on 13.60** (throwaway payload first, same hazard): `Mbus::init()`, then `VirtualPad::open_seated`
   for a second signed-in profile. Expect no question and that profile owning the pad (`owner()` reads it back).
10. **Touch and motion in a title** that uses them: axis signs, x range, whether orientation is needed.

Open questions nobody has answered:

- Does the kernel stamp the state block's header (titles that integrate the gyro over the timestamp depend on it)?
- Player LEDs: which output field, if any.
- Output fields 1, 2, 7–12; the keyboard block's byte 0x08; the pad block's u32 at 0x18.
- Motion axis signs; whether titles need the orientation quaternion (then the host has to run a fusion filter).
- What the kernel does with one trigger's effect when a call names only the other.
- Whether one `/dev/hid` descriptor can hold several devices; whether closing the descriptor alone removes a device
  (the SIGKILL result says no for keyboard and mouse).
- Whether virtual devices survive rest mode, and what the journal's boot-time check sees after it.
- The descriptor's user id on 13.60: honoured, or does the login manager always decide.
- Games on 13.60 actually taking keyboard and mouse events (U proved a homebrew reader only).
- Gyro bias without the pad's calibration report: visible drift in gyro-aim titles?
- The Init hang's real cause. Until it is known, every Init call is a risk in a long-lived process.

## 12. How the crate uses this

| Spec | Crate (`crates/ps5-input`) |
| --- | --- |
| 2, 3.1, 3.3 | `hid` (ioctl numbers, request structs with compile-time size checks, descriptor), private `sys` (the only place that calls the console; a stub answering "not a PS5" on other systems) |
| 3.2 | `pad::encode_state`, `PadState`, `buttons`, `pad::offset` |
| 3.4, 5.2 | `VirtualPad::open(PadUser::{Foreground, Id, Ask})`; a neutral state goes in right after the add and before the delete |
| 3.5 | `cleanup_leftovers()`, `leftovers::Journal` |
| 4.1, 4.2 | `VirtualPad::read_output` (`None` while unchanged), `PadOutput`, `TriggerEffect` |
| 5.1 | `user::{foreground, signed_in, name, profiles, default_user}`; no sign-in / sign-out |
| 5.3 | `unsafe Mbus::init`, `Mbus::{bind, owner, keep_owner}`, `VirtualPad::open_seated` (waits out the 250 ms after a removal, binds at once, removes the pad again if the bind fails) |
| 6.1 | `VirtualKeyboard::open`, `VirtualMouse::open`, `kbm::encode_keyboard_raw`, `kbm::encode_mouse_raw` |
| 6.2, 7 | `unsafe InputLibrary::init_in_process`, `open_with_library`, `kbm::encode_*_library` |
| 6.3 | `kbm::{SETTLE, TEXT_SETTLE, MIN_HOLD}`, `settled()` / `wait_settled()`; holding keys long enough is the caller's job |
| 10 | `from_pulsar::{Mapper, Action, pad_state}` (feature `pulsar`), `ds5::pad_state_from_report`, `keymap::{evdev_to_hid, char_to_key}`, `PadOutput::to_ds5_set_state` |

Build notes:

- The payload's final link needs **`-lSceUserService`** (`bash ps5sys/build-elf.sh <crate> <out.elf> -lSceUserService`).
  Everything else resolves from what `prospero-clang` links by default (`crt1.o` has `kernel_dynlib_*`).
- The crate is its own cargo workspace root (the repository's root workspace lists the portable engines only).
- Unit tests run on any host: `cargo test` (66 tests), `cargo test --features pulsar` (80).
