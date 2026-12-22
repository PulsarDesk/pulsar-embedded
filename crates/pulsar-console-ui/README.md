# pulsar-console-ui

The UI brain of the Pulsar PS5 app: a portable Rust crate that keeps the UI state, takes
DualSense input and software-renders every screen into a 1920x1080 RGBA buffer. The
on-screen "terminal" only shows the pixels and reads the pad.

- No OS calls, no threads, no clock of its own, no file or network access. Time comes in
  through `input` and `render`; the app's state comes in through `set_state`; what the user
  asked for goes out through `take_actions`.
- Deterministic: the same inputs give the same pixels. No float function that needs libm
  (`sqrt` only; sine and rounding are done by hand), no `unsafe`, no randomised hashing.
- One dependency: `fontdue` 0.9 (pure Rust; pulls `ttf-parser`, `hashbrown`). `png` is a
  dev-dependency for the snapshot tool only.
- GPL-3.0-or-later.

## API

```rust
pub const WIDTH: u32 = 1920;
pub const HEIGHT: u32 = 1080;

pub struct Ui { /* state */ }
impl Ui {
    pub fn new(settings: Settings) -> Ui;
    /// Controller state as the console reports it. Call once per input sample, also while streaming.
    pub fn input(&mut self, pad: &PadState, now_ms: u64);
    /// What the rest of the app is doing. Call on every change (every frame is fine: an equal state is ignored).
    pub fn set_state(&mut self, state: &AppState);
    /// Things the user asked for since the last call.
    pub fn take_actions(&mut self) -> Vec<Action>;
    /// Advances animations and draws. `fb` is WIDTH*HEIGHT RGBA8 (R first), row-linear, stride WIDTH*4.
    /// Returns the rectangles that changed since the previous call (empty = nothing to upload).
    pub fn render(&mut self, fb: &mut [u8], now_ms: u64) -> Vec<Rect>;
    /// True while something moves or waits to be drawn; false = idle until input or state changes.
    pub fn animating(&self) -> bool;
    /// Ui (opaque) | StreamWithOverlay (straight alpha over the stream) | StreamOnly (nothing drawn).
    pub fn mode(&self) -> ViewMode;
    /// True while the controller belongs to the remote host (streaming, menu closed).
    pub fn pad_goes_to_stream(&self) -> bool;
    /// The pad state to forward to the remote host for the latest `input` sample; None while the UI owns the pad.
    pub fn stream_pad(&self) -> Option<PadState>;
    /// Redraw everything on the next `render` (the caller lost or replaced its framebuffer).
    pub fn invalidate(&mut self);
    /// What is in front of the user (diagnostics, tests).
    pub fn screen(&self) -> Screen;
    /// The focused element of the latest `render`.
    pub fn focus_rect(&self) -> Option<Rect>;
}

pub struct Rect { pub x: u32, pub y: u32, pub w: u32, pub h: u32 }
pub enum ViewMode { Ui, StreamWithOverlay, StreamOnly }
pub enum Screen { Home, EnterId, Settings, Dialog, Picker, Keyboard, Incoming, Connecting,
                  Password, Pin, Failed, Ended, Stream, StreamMenu }

pub struct PadState { pub buttons: u32, pub lx: i8, pub ly: i8, pub rx: i8, pub ry: i8,
                      pub l2: u8, pub r2: u8, pub connected: bool }
pub mod buttons { CROSS, CIRCLE, SQUARE, TRIANGLE, L1, R1, L2, R2, L3, R3, OPTIONS, TOUCHPAD,
                  UP, DOWN, LEFT, RIGHT, INTERCEPTED }

pub enum Action {
    Connect { id: String, password: Option<String>, save: bool },   // 9 digits, no spaces
    CancelConnect, Disconnect,
    SubmitPassword(String), SubmitPin(String),
    HostStart, HostStop,
    AllowIncoming(u32), AllowIncomingViewOnly(u32), DenyIncoming(u32),   // the request's id
    SetSetting(SettingChange),
    ForgetHost { id: String }, RenameHost { id: String, name: String },
    Exit,
}
pub enum SettingChange { Codec(CodecPref), Resolution(Resolution), Fps(FpsPref), BitrateMbps(u32),
    Audio(bool), ShowStats(bool), HostAutostart(bool), HostUnattended(bool),
    HostPassword(Option<String>), Relay(String) }

pub struct AppState {
    pub host: HostState, pub client: ClientState,
    pub saved: Vec<SavedHost>, pub discovered: Vec<LanHost>,
    pub settings: Settings, pub app_version: String, pub console_name: String,
    pub now_unix: u64,   // wall clock for "last used"; 0 = unknown
}
pub enum HostState { Stopped, Starting,
    Running { id: Option<String>, name: String, relay_ok: bool, session: Option<HostSession>,
              otp: Option<String>, incoming: Option<String> },
    Failed(String) }
pub struct HostSession { pub peer: String, pub codec: String, pub width: u32, pub height: u32,
                         pub fps: u32, pub kbps: u32, pub rtt_ms: u32 }
pub enum ClientState { Idle, Connecting { id }, NeedPassword { id, wrong: bool },
    NeedPin { id, wrong: bool }, WaitingApproval { id }, Streaming(StreamStats),
    Ended { reason: String }, Failed { reason: String } }
pub struct StreamStats { pub codec: String, pub width: u32, pub height: u32, pub fps: f32, pub kbps: u32,
    pub rtt_ms: u32, pub loss_pct: f32, pub decode_ms: f32, pub latency_ms: Option<f32>,
    pub relayed: bool, pub hdr: bool }
pub struct SavedHost { pub id: String, pub name: String, pub last_used_unix: u64, pub online: Option<bool> }
pub struct LanHost { pub id: String, pub name: String }
pub struct Settings { pub codec: CodecPref /* Auto | H265 | H264 */,
    pub resolution: Resolution /* Auto | P720 | P1080 | P1440 | P2160 */,
    pub fps: FpsPref /* Auto | F30 | F60 | F120 */, pub bitrate_mbps: u32 /* 0 = auto, else 2..=150 */,
    pub audio: bool, pub show_stats: bool, pub host_autostart: bool, pub host_unattended: bool,
    pub host_password: Option<String>, pub relay: String }

// Tunables.
pub const OPTIONS_HOLD_MS: u64 = 1000;   pub const OPTIONS_HINT_MS: u64 = 250;
pub const OPTIONS_TAP_MS: u64 = 100;     pub const LONG_PRESS_MS: u64 = 600;
pub const REPEAT_INITIAL_MS: u64 = 350;  pub const REPEAT_INTERVAL_MS: u64 = 90;
pub const FOCUS_ANIM_MS: u64 = 120;      pub const STICK_THRESHOLD: i8 = 64;
pub const TRIGGER_THRESHOLD: u8 = 96;    pub const ID_DIGITS: usize = 9;   pub const PIN_DIGITS: usize = 6;
```

All state and settings types derive `Clone`, `Debug`, `PartialEq` and `Default`.

### What differs from the first sketch of the API

- `buttons::*` have the values the console's pad library reports (L3 `0x2` ... Square
  `0x8000`, touchpad `0x100000`), so the mask passes through unchanged. A sample with
  `connected == false` or with `buttons::INTERCEPTED` (`0x8000_0000`, a system overlay owns
  the input) releases everything.
- Sticks are centred `i8`: subtract 128 from the console's value; negative `ly` is up.
- `FpsPref` variants are `F30` / `F60` / `F120`.
- `ClientState::NeedPin` + `Action::SubmitPin`: the host's two-factor code (6 digits).
- `HostState::Running` got `otp` (one-time password shown next to the ID) and `incoming`
  (a device waiting for Allow / Deny: `IncomingRequest`), with `Action::AllowIncoming` / `DenyIncoming`.
  An answer carries the id of the request that was on screen; the prompt takes none in its first 0.7 s.
- `AppState::now_unix`: the UI has no clock, so the "2 h ago" labels need it.
- `Ui::stream_pad`, `Ui::invalidate`, `Ui::screen`, `Ui::focus_rect`.

### Contract

- **Framebuffer.** Pass the same buffer on every `render`: only the returned rectangles are
  rewritten, the rest stays as drawn before. Call `invalidate` after replacing the buffer.
  The first `render` (and every change of `mode`) returns the whole screen.
- **Alpha.** `ViewMode::Ui`: alpha is 255 everywhere. `ViewMode::StreamWithOverlay`: straight
  (non-premultiplied) alpha, 0 outside the panels. `ViewMode::StreamOnly`: `render` returns
  nothing and does not touch the buffer.
- **Actions and state.** The UI shows the expected next state as soon as it sends an action
  (the connecting screen after `Connect`, a spinner after `SubmitPassword` / `SubmitPin`) and
  keeps it until `client` changes. So the app must leave `NeedPassword` / `NeedPin` while it
  checks the answer (go to `Connecting`, then to `NeedPassword { wrong: true }` or on).
- **Settings.** The UI applies a change to its own copy at once and sends
  `SetSetting`; the next `set_state` replaces the copy with `AppState::settings`.
- **Cancel.** After `CancelConnect` the UI is back on the previous screen at once and hides
  the rest of that attempt (`Connecting`, a late `Failed`, ...) until the app is idle.
- **Stream input.** While `pad_goes_to_stream()` forward `stream_pad()`. Options is never
  forwarded as held: a press shorter than `OPTIONS_HOLD_MS` is replayed as an
  `OPTIONS_TAP_MS` press after release, a longer one opens the menu. Buttons still down when
  the stream starts or the menu closes are hidden until released.
- **Idle.** `animating()` false = nothing will change until the next `input` event or
  `set_state`. Calling `render` anyway is cheap (about 0.02 ms) and returns no rectangles.

## Screens and controls

Cross confirms, Circle goes back, the D-pad or the left stick moves the focus (repeat after
350 ms, then every 90 ms). Everything is reachable with the D-pad, Cross and Circle alone;
the other buttons are shortcuts.

| Screen | What it does | Shortcuts |
| --- | --- | --- |
| Home | Connect row: "Enter ID", saved hosts (most recent first), hosts on the network. Below: "Host this PS5" (off / starting / ready with the ID and one-time password / streaming / error) and Settings. Circle asks before closing the app. | Options or a long Cross press on a saved host: Connect / Rename / Forget |
| Enter ID | 3x4 keypad, nine digit slots grouped 3-3-3, "Save this host" switch (left of the keypad). The name of a known host shows once the ID is complete. | Square deletes, Triangle connects |
| Two-factor code | The same keypad with six slots. | Square, Triangle |
| Keyboard | Digits row always there; letters, capitals (one-shot shift) and symbols pages; Space, Delete, Show / Hide (masked fields), Done. Used for the connect password, the hosting password and renaming a host. | L2 shift, R2 symbols, Square delete, Triangle done |
| Connecting / waiting / failed / ended | One calm state: spinner, host name and ID, Circle cancels. Failure and "session ended" show the reason with Try again (Reconnect) / Back. | |
| Settings | Tabs Stream / Hosting / Network / About; rows with left / right value steps, Cross opens a picker for lists; help text for the focused row at the right. The relay is read-only. | L1 / R1 switch tabs (or D-pad up to the tab bar) |
| Dialogs | Stop hosting while a client is connected, forget host, close the app, allow an incoming device. The safe choice has the focus. | |
| Stream | Nothing is drawn. Options held for 1 s opens the menu on the right third: stats, Stats and Audio switches, Disconnect, Close menu. With "Stats while streaming" on, a strip at the top left stays up. | Options or Circle closes the menu |

Layout rules: 1920x1080, side margin 112 px, nothing readable outside the 5 % title-safe
area (rows of cards bleed off the edge on purpose), body text 28-32 px, titles 44-84 px,
one focus ring that glides in 120 ms.

## Rendering

Each frame the screen is described as an ordered display list (rounded rectangles, strokes,
soft glows, circles, arcs, lines, text). The list is diffed against the previous frame's;
the bounds of every command that is new, gone or changed are the damage, merged into at most
8 rectangles. Only the damage is redrawn, by replaying the commands that touch it through a
clip. Coverage is computed from absolute pixel centres, so a clipped redraw gives exactly the
pixels of a full one: dirty tracking is correct by construction, and
`tests/dirty.rs` proves it frame by frame against a full redraw.

The opaque background (gradient + two brand glows, dithered against banding) is built once
(8 MB) and copied. Glyphs are rasterised once per size and cached.

Colours are the dark theme of the design system (`design/project/assets/tokens.css` and the
dark overrides in `pulsar-desktop/src/app.css`), converted from OKLCH to sRGB in
`src/theme.rs`. The mark is the brand geometry (concentric rings, viewBox 52, radii
24 / 16 / 8.5 / 3.5). Controller glyphs and icons are drawn from primitives.

## Fonts

Embedded with `include_bytes!` from `assets/`, the same files the desktop installer ships
(`pulsar-desktop/crates/pulsar-setup/fonts/`):

| Use | Font | Files | Licence |
| --- | --- | --- | --- |
| Titles, numbers, wordmark | Space Grotesk 600 | `SpaceGrotesk-600-latin.ttf`, `-latin-ext.ttf` | SIL Open Font License 1.1, `assets/OFL-SpaceGrotesk.txt` (Copyright 2020 The Space Grotesk Project Authors) |
| Body text | Hanken Grotesk 400 | `HankenGrotesk-400-latin.ttf`, `-latin-ext.ttf` | SIL Open Font License 1.1, `assets/OFL-HankenGrotesk.txt` (Copyright 2021 The Hanken Grotesk Project Authors) |
| Labels, buttons | Hanken Grotesk 600 | `HankenGrotesk-600-latin.ttf`, `-latin-ext.ttf` | same |

Six small subset files (170 KB together) instead of one or two: the two brand families, a
second weight of the body face for labels, and the latin-ext subsets as a fallback so that
host names like "Oturma Odası" render. A character in neither subset shows as `?`.

## Verification

```
set CARGO_TARGET_DIR=%CD%\target-ui
cargo test -p pulsar-console-ui
cargo run -p pulsar-console-ui --example snapshots --release
cargo run -p pulsar-console-ui --example bench --release
```

- **Tests** (29 + 1 doc test): unit tests for the rasteriser (a tiled redraw equals a full
  one, straight alpha), text (font coverage including Turkish letters, ellipsis, wrap), the
  pad (edges, repeat, stick), the display-list diff and merge; `tests/interaction.rs`
  scripts whole sessions through the public API (typing an ID gives `Connect`, the password
  and two-factor flows, hold-Options menu and `Disconnect`, settings changes give
  `SetSetting`, host menu, hosting, incoming request, long press, stick repeat, idle);
  `tests/dirty.rs` runs a session across every screen and compares, on each of 712 frames, a
  caller that uploads only the returned rectangles with a UI that redraws everything.
- **Snapshots**: 53 PNGs in `snapshots/` (ignored by git, 67 MB), one per screen and state,
  reached by controller input. Overlay screens are blended over a synthetic picture. The tool
  also asserts for each one that the incremental picture equals a full redraw.
- **Timings** (release, one thread, 2026-11-28). Native = this laptop (Windows 11 ARM64,
  Snapdragon X). x86-64 = the same benchmark built for `x86_64-pc-windows-msvc` and run under
  the laptop's x86 emulation, so a pessimistic figure for a real x86-64 core.

  | Case | Native avg / max | x86-64 (emulated) avg / max | Damage |
  | --- | --- | --- | --- |
  | Full redraw, Home | 0.75 / 1.6 ms | 1.8 / 3.3 ms | 100 % |
  | Full redraw, Settings | 0.80 / 1.9 ms | 1.7 / 3.4 ms | 100 % |
  | Full redraw, keyboard | 0.44 / 1.0 ms | 1.2 / 2.1 ms | 100 % |
  | Full redraw, in-stream menu (overlay) | 1.3 / 3.2 ms | 1.8 / 2.7 ms | 100 % |
  | Focus move, Home card to card (per frame) | 0.22 / 0.76 ms | 0.40 / 1.2 ms | 6.7 % |
  | Focus move, Settings row to row | 0.29 / 0.96 ms | 0.55 / 1.8 ms | 10 % |
  | Focus move, keyboard key to key | 0.07 / 0.25 ms | 0.11 / 0.39 ms | 1.3 % |
  | Spinner frame | 0.05 / 0.15 ms | 0.06 / 0.20 ms | 0.5 % |
  | Stats strip update | 0.03 / 0.20 ms | 0.06 / 0.41 ms | 1.3 % |
  | Idle frame | 0.02 ms | 0.05 ms | none |
  | First frame (fonts, background, glyphs) | 8.4 ms | 40 ms | 100 % |

- **PS5 target**: `cargo +nightly check --release -Zbuild-std=std,panic_abort
  -Zjson-target-spec --target ps5sys/x86_64-pulsar-ps5.json` in WSL (nightly 1.102,
  `RUSTFLAGS=--cfg libc_unstable_freebsd_version="11"`) finishes without errors or warnings
  from this crate. It is a compile check; nothing ran on a console.

## Not done

- Nothing was run on a PS5 or shown on a TV: sizes and contrast were judged on the PNGs.
- No Turkish (or other) UI locale: all copy is English.
- The relay row is read-only (`SettingChange::Relay` exists and is never sent).
- Text entry has no cursor movement: typing and deleting happen at the end.
- A request to connect (`incoming`) shows only on the browsing screens, not while this
  console is itself connecting or streaming as a client.
- No touchpad, motion or right-stick use.
