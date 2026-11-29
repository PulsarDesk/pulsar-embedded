# Portable engines — state and API

Workspace root `pulsar-ps5/Cargo.toml`; members `crates/pulsar-rtp`, `pulsar-host-engine`,
`pulsar-client-engine`, `testclient`, `testhost` (+ the crates others added). `ps5/`, `app/` and the
probes are excluded. Build / test: `CARGO_TARGET_DIR=…/pulsar-ps5/target-engines cargo test --workspace`.
The spec is `docs/spec/session-protocol.md` (19 sections; 15 = the backend traits, 16–17 = the
checklists, 18 = open points, 19 = needed from core).

Last update: 2026-11-28 04:45. Everything below is built and tested on this laptop (Windows 11
ARM64, stable 1.99). Nothing is committed or pushed; no other repo was touched.

## What is verified

| Check | Result |
| --- | --- |
| `cargo test --workspace` | green: pulsar-rtp 73 unit + 7 on the real PS5 streams, host engine 22, client engine 10, testclient 5, end-to-end 13 |
| End-to-end, in one process (`crates/testhost/tests/engines.rs`): local `pulsar_relay::Relay` + host engine (file source: the PS5 H.264 / H.265 samples) + client engine, real UDP on loopback; 3 runs in a row green | H.264 and H.265 arrive **byte-identical**, in order, first frame = keyframe with parameter sets; Opus packets whole and in order; 3 % random loss repaired by FEC + NACK; a 400 ms unrecoverable burst → keyframe request → the source's next IDR → the stream resumes on a keyframe; a lost frame healed by **RFI** (hole report → `invalidate_from` → tagged frame → client resumes there, 0 keyframe requests); input (pad, keys, mouse, scroll) reaches the sink, pad state is repeated, rumble comes back, kick → client sees `Bye` → `release_all`; passwords (none → "required", wrong, connect password by PAKE, one-time password typed without dash in capitals, single use); second device refused with an error line, same device reconnecting takes over, `BusyPolicy::Takeover`; bitrate step applied live (no reopen, clamped to the opening peak); direct-address connect with a pinned host key (a wrong pin is refused); a capture that fails to open is reported and the next request works; raw L16 audio in play order with `lost_before` |
| Two processes over **relay.pulsardesk.com** (this laptop, `testhost` ↔ `testclient`) | direct path: 481 frames / 8 s, 60.5 fps, 0 lost. `--relay-only` (media through the relay, RTT 110–120 ms): 474 frames / 7.9 s, 0 lost, raw audio 1578 packets, password by PAKE. `--relay-only` + 2 % injected loss (host `--loss 2`), three runs: 342 frames / 5.7 s with FEC 9 + NACK 3 repaired, 0 lost; 354 frames / 5.9 s, 0 lost; one run with 6 unrepaired packets → 4 keyframe requests, 73 frames dropped, stream alive |
| C header | compiles with clang (`-Wall -Wextra -std=c11`) for arm64-windows and x86_64-freebsd; struct sizes / offsets pinned by `_Static_assert`s there and by a Rust test |
| Coordinator's console run | `ps5/host` on these traits streams HEVC 1080p60 + Opus to the released desktop client (reported by the coordinator, not by me) |

## What is NOT verified

- **Any released Pulsar app against these engines, by me.** I found no way to drive the desktop or
  mobile app headlessly from here without touching the running installation, so client engine ↔
  real desktop / mobile host is untested. (Host engine ↔ real desktop client: the coordinator's
  console run.)
- The PS5 target build (`cfg(target_os = "freebsd")`): not cross-checked by me. The three engine
  crates use only std, tokio, serde, tracing and pulsar-core; no C library, no OS API.
- Opus decoding of the test host's silence packet (`F4 FF FE`): no decoder here.
- L16 audio from a real desktop host; 2FA (TOTP) end to end (the gate's loop is written from the
  desktop's, the code check is pulsar-core's); the approver callback (`HostExtras::approver`) end
  to end; LAN discovery (off in the tests); a relay that asks for a password.
- The adaptive controller on a real thin / lossy link (it is pulsar-core's controller, wired as the
  mobile client wires it; the tests run it on loopback or with a fixed rate).
- Real RFI: the file source only *accepts* `invalidate_from`; whether hardware decoders take a PS5
  recovery frame is open (spec 18.6).

## Findings worth knowing

1. **Clients never ask for a keyframe at stream start** — they drop everything until one comes.
   The host engine calls `request_keyframe()` right after `open` and sends nothing before the first
   keyframe.
2. **The PS5 encoder writes parameter sets only before its first IDR** (checked on the samples).
   The host engine caches them and puts them in front of every later keyframe; the client engine
   does the same on its side.
3. **The public relay delivered a stream's first two datagrams in the wrong order** (PPS before
   SPS) in a relay-only run. A reorder buffer that takes the first arrival as the stream's first
   packet drops the SPS and hands the decoder a keyframe it cannot start on — and never asks for
   another. Fixed in `pulsar_rtp::VideoReceiver` (10 ms hold at stream start; a keyframe without
   parameter sets and none cached is refused and a new one requested). The released apps' clients
   were not tested for this (spec 18.11).
4. A `MediaRfi` the host cannot heal must not become a keyframe (desktop rule); the client asks
   itself after its recovery wait.
5. On a LAN, NACK repairs even a 400 ms blackout from the host's 1024-packet ring (the client sees a
   freeze, then a burst of frames). Only frames whose retransmits are also lost cost a keyframe.
6. A client that gives up during authentication just leaves; the host's gate notices after 60 s
   idle (as in the desktop app).
7. pulsar-core's node asks the router for a NAT-PMP / UPnP mapping by default. My first relay run
   did so on this network (the brief said: no network device but the relay) before I added
   `--no-port-mapping` to both CLIs and used it; the mapping expires by itself.

## Deviations from the brief / known gaps

- **Second client**: neither app refuses or takes over (both serve every session). The engine has
  one encoder, so: same static key → takeover; another device → accepted, its stream request
  refused with `Stats("!This host is streaming to another device")` (`BusyPolicy::Refuse`, default)
  or takeover (`BusyPolicy::Takeover`).
- **Codec fallback**: the desktop host may fall back to another codec inside `decode_codecs`; the
  engine honours the requested codec or refuses (a client's decoder is armed for what it asked).
- **Not in the host engine** (the apps have them): paired devices, same-device pre-authorisation,
  view-only approval, reverse connect, pairing requests, clipboard / chat / files / calls / file
  browser, games list (empty), window capture, DualSense passthrough plumbing (a sink can advertise
  `ds5` and gets `InputEvent::Ds5Input`; `Ds5Caps` / `Ds5Feature` / `TAG_DS5` media are dropped),
  HDR metadata, cursor side channel.
- **Not in the client engine**: changing codec / size mid-session (reconnect), the per-peer rate
  memory (pass `ConnectParams::start_kbps`), decoder-overload handling (the app can pin the
  bitrate), password / 2FA prompts mid-connect (pass them up front; a missing one is an error),
  side channels beyond passing `DataMsg` through, DualSense media.
- **`pulsar_host.h`**: not written (the brief made it optional; the host is Rust).
- **Sine audio**: not done (needs an Opus encoder); `testhost` sends silence.
- **testhost**: RFI is fake (accepted, nothing re-encoded), the bitrate cannot change (calls are
  recorded), the picture size is what the file is.
- Formatting: tabs, as pulsar-core; `cargo fmt` was not run (pulsar-core's own sources are not
  rustfmt-clean either, and the adapted files would stop diffing against their origin).
- The retransmit ring, pacer and FEC encoders are per session and live across encoder restarts.
- The spec cites line numbers of the three checkouts as of 2026-11-28; they go stale with the
  repos.

## CLIs

```
target-engines/release/testhost.exe --file crates/pulsar-rtp/tests/data/ps5-1080p60.h265 --unattended \
    [--password X] [--relay host:port] [--dir state-dir] [--port N] [--no-port-mapping] [--no-audio] \
    [--fake-rfi] [--keyframe-delay 2] [--max-kbps N] [--loss percent] [--takeover] [--seconds N] [--verbose]
```

Prints `ID: 123 456 789`, the one-time password, and every `HostEvent`. Loops the file at `--fps`
(default 60), jumps to the file's next IDR `--keyframe-delay` frames after a keyframe request, sends
silent Opus (or L16 to a client that asks for raw audio), logs input with `--verbose`.

```
target-engines/release/testclient.exe --id "123 456 789" [--password X] [--seconds 10] [--out dir] \
    [--direct ip[:port]] [--relay host:port] [--relay-only] [--no-port-mapping] [--totp C] [--wait-approval S] \
    [--codec h264|h265] [--size WxH] [--fps N] [--bitrate kbps] [--max-bitrate kbps] [--no-adaptive] [--no-probe] \
    [--no-audio] [--audio-quality standard|high|raw] [--no-fec] [--no-rfi] [--input script] [--identity file] \
    [--name N] [--quiet] [--verbose]
```

Writes `video.h264|h265` (Annex-B), `audio.opus.bin` (u16 LE length + packet) or `audio.s16be.pcm`
(raw), `stats.json`; prints a progress line every 2 s and one verdict line; exit code 0 only if
frames arrived. `stats.json` keys: `frames`, `fps`, `bytes`, `kbps`, `keyframes`,
`keyframes_without_parameter_sets`, `recovery_frames`, `discontinuities`,
`frame_interarrival_ms {p50, p99, max}`, `longest_burst_frames`, `bursts`, `video_packets`,
`lost_packets`, `fec_recovered_packets`, `nack_recovered_packets`, `nacks_sent`,
`keyframe_requests`, `rfi_requests`, `frames_dropped`, `gaps`, `stream_restarts`,
`stream_requests`, `audio_packets`, `audio_lost`, `audio_opus_packets`, `audio_raw_packets`,
`audio_raw_silence_packets`, `rtt_ms`, `rtt_last_ms`, `jitter_ms`, `time_to_first_frame_ms` (from
the connect call; includes ~1 s of bandwidth probe unless `--no-probe`),
`request_to_first_frame_ms`, `target_kbps`, `encoder_kbps`, `probe_kbps`, `transport`,
`transport_at_connect`, `rfi`, `audio_quality`, `host_features`, `host_codecs`, `host_label`,
`host_error`, `ended`, `input_steps`, `rumble_events`.

Input script (`--input`; `--help` documents it): `<ms from the first frame> <kind> <args>`:
`button cross|circle|square|triangle|l1|r1|l3|r3|create|options|ps|up|down|left|right <hold ms>`
(also `dpad_up` …, Xbox names), `stick left|right <x> <y> <hold>` (+y up), `trigger left|right <v>
<hold>`, `key <evdev code> <hold>`, `mouse move <dx> <dy>`, `mouse abs <x> <y>`, `mouse button <n>
<hold>`, `scroll <dx> <dy>`. The pad is slot 0, sent as `GamepadSlot { kind: Ds5 }`; the engine
repeats its state once a second. Example:

```
1000 button ps 100
3000 button down 80
3500 button cross 80
6000 stick left 0.0 1.0 1500
8000 button options 100
```

## The coordinator's three requests (04:05)

1. **Raw audio.** `ConnectParams::audio_quality: AudioQuality` (default `Standard`); `Raw` goes
   into the `StreamReq` only when the host advertises `audio_raw`, else the engine asks for `High`
   and the packets are Opus (`SessionInfo::audio_quality` = what was asked; check
   `AudioFrame::payload_type`). L16 arrives as `payload_type == 98`, 960 bytes (240 samples per
   channel, big-endian s16, left then right), `rtp_ts` +240 per packet, through the same
   reorder / parity / conceal path as Opus. `lost_before` = packets lost for good before this one:
   insert that many packets of silence, each `data.len()` bytes. In the README, the header, and
   `--audio-quality` of testclient. Host side: `AudioSource::has_raw()` / `open_raw()` (defaults:
   no) — a PS5 host with only hardware Opus serves Opus to everyone, so a PS5 client without an
   Opus decoder gets no audio from a PS5 host until that source has a raw stream.
2. **Parameter sets.** Guaranteed: Annex-B, 4-byte start codes, first frame = keyframe, every
   keyframe with its parameter sets in front; a `discontinuity` frame is a keyframe unless
   `recovery_point`. In the README. testclient counts `keyframes_without_parameter_sets` (0 in all
   runs since the fix of finding 3).
3. **testclient**: arrival jitter, bursts, `stream_requests`, time to first frame, the DualSense
   button script, the 2 s progress line — see above.

## Public API

### `pulsar-rtp` (no dependencies)

```rust
pub enum Codec { H264, H265, Av1 }                      // Codec::from_wire(&str) -> Option<Codec>, .wire() -> &'static str
pub const VIDEO_PAYLOAD_TYPE: u8 = 96;  pub const OPUS_PAYLOAD_TYPE: u8 = 97;  pub const L16_PAYLOAD_TYPE: u8 = 98;
pub const VIDEO_CLOCK: u32 = 90_000;    pub const AUDIO_CLOCK: u32 = 48_000;   pub const OPUS_FRAME_SAMPLES: u32 = 480;
pub const L16_FRAME_SAMPLES: u32 = 240; pub const RTP_MAX_PACKET: usize = 1136; pub const RTP_HEADER_LEN: usize = 12;
pub const RFI_RECOVERY_UUID: [u8; 16] = *b"PULSAR-RFI-RECOV";
pub fn micros_to_90k(micros: u64) -> u32;

// packetizer (host)
pub struct VideoPacketizer;
impl VideoPacketizer {
	pub fn new(codec: Codec) -> Self;                                   // random SSRC + first sequence number
	pub fn with_ids(codec: Codec, ssrc: u32, first_seq: u16) -> Self;
	pub fn codec(&self) -> Codec;  pub fn ssrc(&self) -> u32;  pub fn next_seq(&self) -> u16;
	pub fn packetize_with(&mut self, au: &[u8], ts_90k: u32, tag: u64, emit: impl FnMut(&[u8])) -> usize;
	pub fn packetize(&mut self, au: &[u8], ts_90k: u32, tag: u64, out: &mut Vec<Vec<u8>>) -> usize;
	pub fn frames_in_seq_range(&self, first: u16, last: u16) -> Vec<SentFrame>;   // RFI: lost range → frames
	pub fn last_frame(&self) -> Option<SentFrame>;
}
pub struct SentFrame { pub rtp_ts: u32, pub first_seq: u16, pub last_seq: u16, pub tag: u64 }
pub struct OpusPacketizer;                                              // audio RTP (Opus 97, or L16 98)
impl OpusPacketizer {
	pub fn new() -> Self;  pub fn l16() -> Self;  pub fn with_ids(ssrc: u32, first_seq: u16, first_ts: u32) -> Self;
	pub fn payload_type(&self) -> u8;  pub fn ssrc(&self) -> u32;
	pub fn packetize_into(&mut self, packet: &[u8], samples: u32, out: &mut Vec<u8>);
	pub fn packetize(&mut self, opus_10ms: &[u8]) -> Vec<u8>;
	pub fn skip(&mut self, samples: u32);
}

// depacketizer (client)
pub struct VideoReceiver;                                               // reorder → depacketize → gate, in one
impl VideoReceiver {
	pub fn new(codec: Codec, rfi: bool) -> Self;
	pub fn reset(&mut self, codec: Codec, rfi: bool);
	pub fn push(&mut self, rtp_pkt: &[u8], now: Instant);               // arrivals, retransmits, FEC-rebuilt packets
	pub fn poll(&mut self, now: Instant) -> Option<AccessUnit>;         // until None; also on a ≤ 50 ms timer
	pub fn next_wake(&self, now: Instant) -> Option<Duration>;
	pub fn set_max_delay_ms(&mut self, ms: f32);  pub fn set_rtt(&mut self, rtt: Option<Duration>);
	pub fn set_start_hold(&mut self, hold: Duration);                   // default START_HOLD = 10 ms
	pub fn take_rfi_request(&mut self) -> Option<(u16, u16)>;           // → DataMsg::MediaRfi { first, last }
	pub fn wants_keyframe(&self) -> bool;  pub fn keyframe_requested(&mut self);   // → DataMsg::MediaNack([0]), paced by the caller
	pub fn decoder_lost_sync(&mut self);  pub fn waiting(&self) -> bool;
	pub fn codec(&self) -> Codec;  pub fn rfi(&self) -> bool;
	pub fn recycle(&mut self, data: Vec<u8>);  pub fn take_events(&mut self) -> ReceiverEvent;
}
pub struct AccessUnit { pub data: Vec<u8>, pub rtp_ts: u32, pub keyframe: bool, pub recovery_point: bool, pub discontinuity: bool }
pub struct ReceiverEvent { pub gaps: u32, pub resyncs: u32, pub dropped: u32, pub delivered: u32 }
pub struct Depacketizer;        // new(codec), push(&[u8]) -> Option<Vec<u8>>, au_ts(), au_keyframe(), au_recovery_tag(), drop_partial(), recycle_au()
pub struct ReorderBuffer;       // new(), push_at(seq, pkt, now), pop_ready(now), take_gap_declared(), take_resynced(), set_max_delay_ms(),
                                // set_rfi(), poll_rfi(now), rfi_report_due(now), take_rfi_request(), set_start_hold(), reset(), recycle()
pub struct RfiGate;             // new(), await_keyframe(), on_hole(), on_resync(), admit(), poll(), wants_keyframe(), waiting()
pub fn parse_audio(rtp_pkt: &[u8]) -> Option<AudioPacket<'_>>;
pub struct AudioPacket<'a> { pub seq: u16, pub timestamp: u32, pub payload_type: u8, pub ssrc: u32, pub marker: bool, pub payload: &'a [u8] }

// annexb
pub fn annexb::nals(data: &[u8]) -> Nals<'_>;  pub fn annexb::split_nals(data: &[u8]) -> Vec<&[u8]>;
pub fn annexb::find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)>;
pub fn annexb::nal_type(codec: Codec, nal: &[u8]) -> Option<u8>;        // + is_vcl, is_irap, is_param_set
pub fn annexb::au_is_keyframe(codec: Codec, au: &[u8]) -> bool;         // the clients' rule (IDR / IRAP or SPS / VPS)
pub fn annexb::au_has_irap(codec: Codec, au: &[u8]) -> bool;            // strict: a random-access slice
pub fn annexb::recovery_sei(codec: Codec) -> Vec<u8>;                   // + is_recovery_sei, au_has_recovery_tag
pub fn annexb::normalize(au: &[u8]) -> Vec<u8>;                         // 4-byte start codes
pub struct annexb::ParamSets;   // new(codec), apply(&mut Vec<u8>) -> bool, check(&mut Vec<u8>) -> ParamCheck, complete(), annexb()
pub enum annexb::ParamCheck { Unchanged, Inserted, Missing }
pub struct annexb::AccessUnitSplitter;  // AccessUnitSplitter::split(codec, es: &[u8]) -> Vec<&[u8]>
pub mod rtp;                    // Header { marker, payload_type, seq, timestamp, ssrc } (parse / write), seq(), timestamp(), payload(), random_u32()
```

### `pulsar-host-engine`

```rust
pub async fn run(config: HostConfig, backends: Backends, events: EventSink) -> Result<(), HostError>;   // never returns while running
pub struct Host;
impl Host {
	pub async fn start(config: HostConfig, backends: Backends, events: EventSink, extras: HostExtras) -> Result<Host, HostError>;
	pub fn id(&self) -> Option<u32>;
	pub async fn wait_registered(&self, timeout: Duration) -> Option<u32>;
	pub fn local_addr(&self) -> Option<SocketAddr>;  pub fn public_key(&self) -> [u8; 32];
	pub fn one_time_password(&self) -> String;  pub fn new_one_time_password(&self);
	pub fn set_access(&self, unattended: bool, connect_password: &str, totp_secret: &str);
	pub fn counters(&self) -> Arc<StreamCounters>;  pub fn sessions(&self) -> usize;
	pub fn kick(&self, session: u64);  pub fn kick_all(&self);
	pub async fn stop(self);
}
pub async fn resolve_relay(relay: &str) -> Option<SocketAddr>;
pub enum HostError { BadRelay(String), Bind(std::io::Error), NoCodec }
pub struct HostExtras { pub approver: Option<Approver>, pub drop_filter: Option<DropFilter> }   // Default
pub type EventSink = Arc<dyn Fn(HostEvent) + Send + Sync>;
pub type Approver = Arc<dyn Fn(ApprovalRequest) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;
pub type DropFilter = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;        // test hook: true = drop this media datagram
pub struct ApprovalRequest { pub peer: String, pub tried_password: bool }

pub struct HostConfig {
	pub core: pulsar_core::Config,           // relay, relay_keys, network_mode, device_name, node_port, port_mapping,
	                                         // unattended_access, connect_password, totp_secret, transmit_audio
	pub config_path: Option<PathBuf>,        // where `core` is saved when the relay issues an access key
	pub identity_path: PathBuf,              // 32 raw secret bytes; keeps the relay ID
	pub options: HostOptions,
	pub relay_password: Option<String>, pub relay_totp: Option<String>,
}
impl HostConfig {
	pub fn load(dir: impl AsRef<Path>) -> Self;      // dir/config.json, dir/identity.key, dir/host-engine.json
	pub fn in_memory(core: Config, identity_path: impl Into<PathBuf>) -> Self;
	pub fn save(&self) -> std::io::Result<()>;
}
pub struct HostOptions {                     // serde, Default
	pub lan_discovery: bool,                 // true
	pub one_time_password: bool,             // true (while not unattended)
	pub busy: BusyPolicy,                    // Refuse
	pub default_kbps: u32,                   // 15000 (request with bitrate 0)
	pub max_kbps: u32,                       // 50000 = VideoParams::max_kbps = the encoder's opening peak
	pub default_width: u32, pub default_height: u32,   // 1920 x 1080 (request with size 0)
	pub feedback_poll_ms: u64,               // 5
	pub pacing: bool,                        // true
	pub fec_from_start: Option<bool>,        // None = as the desktop (relayed / non-LAN peer → 15 %)
}
pub enum BusyPolicy { Refuse, Takeover }
pub enum HostEvent {
	Listening { port: u16 }, Registered { id: u32 }, RegisterFailed { error: String, fatal: bool }, OneTimePassword(String),
	SessionStarted { peer: PeerInfo, via: AuthVia }, SessionRejected { peer: String, reason: &'static str },
	PeerName { session: u64, name: String }, StreamStarted { session: u64, stream: StreamInfo },
	StreamStopped { session: u64, reason: String }, SessionEnded { session: u64, reason: &'static str }, Error(String),
}
pub struct PeerInfo { pub session: u64, pub peer: String, pub name: String, pub transport: &'static str }
pub enum AuthVia { Unattended, Password, OneTime, Operator }
pub struct StreamInfo { pub codec: Codec, pub width: u32, pub height: u32, pub fps: u32, pub kbps: u32, pub rfi: bool, pub audio: bool }
pub struct StreamCounters { frames, keyframes, keyframe_requests, keyframe_requests_coalesced,
                            rfi_invalidated, rfi_covered, rfi_ignored, rfi_tagged: AtomicU64 }

// backends (src/backend.rs; spec section 15 has the same with what the engine does with each)
pub struct Backends { pub video: Arc<dyn VideoSource>, pub audio: Option<Arc<dyn AudioSource>>, pub input: Box<dyn InputSink>, pub input_features: Vec<String> }
impl Backends { pub fn video_only(video: Arc<dyn VideoSource>) -> Self; }
pub trait VideoSource: Send + Sync { fn caps(&self) -> SourceCaps; fn open(&self, p: &VideoParams) -> Result<VideoStream, String>; }
pub struct SourceCaps { pub codecs: Vec<CodecCaps>, pub encoder_label: String, pub display_name: String }
pub struct CodecCaps { pub codec: Codec, pub max_width: u32, pub max_height: u32, pub fps: Vec<u32>, pub rfi: bool, pub rfi_max_frames: u32, pub hdr: bool }
pub struct VideoParams { pub codec: Codec, pub width: u32, pub height: u32, pub fps: u32, pub kbps: u32, pub max_kbps: u32, pub rfi: bool, pub hdr: bool }
pub struct VideoStream { pub actual: VideoParams, pub reader: Box<dyn FrameReader>, pub control: Arc<dyn EncoderControl>, pub recovery_tag: RecoveryTag }
pub enum RecoveryTag { Engine { after_frames: u32 }, Backend }
pub trait FrameReader: Send { fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<FrameInfo>, String>; }
pub struct FrameInfo { pub frame_no: u64, pub capture_micros: u64, pub keyframe: bool, pub recovery: bool }     // Default
pub trait EncoderControl: Send + Sync { fn set_bitrate_kbps(&self, kbps: u32) -> bool; fn request_keyframe(&self); fn invalidate_from(&self, first_lost_frame_no: u64) -> bool; }
pub trait AudioSource: Send + Sync {
	fn open(&self) -> Result<Box<dyn AudioReader>, String>;
	fn has_raw(&self) -> bool { false }                                          // default
	fn open_raw(&self) -> Result<Box<dyn AudioReader>, String> { Err(..) }       // default
}
pub trait AudioReader: Send { fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<AudioInfo>, String>; }
pub struct AudioInfo { pub samples: u32 }                                        // Default = 480
pub trait InputSink: Send { fn handle(&mut self, ev: &InputEvent); fn feedback(&mut self) -> Option<Feedback>; fn release_all(&mut self); }
pub enum Feedback { Rumble { slot: u8, large: u8, small: u8 }, Ds5Output { slot: u8, report: Vec<u8> },
                    PadUnavailable { slot: u8, reason: String }, InputUnavailable { reason: String }, Data(DataMsg) }
pub struct NoInput;                                                              // an InputSink that drops everything
pub use pulsar_core; pub use pulsar_rtp; pub use pulsar_core::service::InputEvent; pub use pulsar_rtp::Codec;
```

### `pulsar-client-engine`

```rust
pub struct Client;
impl Client {
	pub async fn connect(config: &ClientConfig, params: ConnectParams, sink: Box<dyn MediaSink>) -> Result<Client, ClientError>;
	pub fn info(&self) -> &SessionInfo;
	pub fn is_running(&self) -> bool;
	pub fn stats(&self) -> Stats;
	pub fn send_input(&self, event: InputEvent);                         // queues; never blocks
	pub fn send_gamepad(&self, slot: u8, kind: GamepadKind, state: GamepadState);
	pub fn send_gamepad_disconnect(&self, slot: u8);
	pub fn send_data(&self, msg: DataMsg);
	pub fn request_keyframe(&self);                                      // the decoder lost sync
	pub fn set_bitrate_kbps(&self, kbps: u32);                           // 0 = automatic again
	pub fn sender(&self) -> SessionSender;
	pub async fn disconnect(self);
}
pub struct ClientConfig { pub relay: String, pub identity_path: Option<PathBuf>, pub name: String, pub network_mode: NetworkMode,
                          pub node_port: u16, pub port_mapping: bool, pub relay_key: Option<String>,
                          pub relay_password: Option<String>, pub relay_totp: Option<String> }           // Default
pub enum Target { Id(u32), Addr(SocketAddr) }                            // Target::parse("123 456 789" | "ip[:port]")
pub struct ConnectParams {                                               // ConnectParams::new(target)
	pub target: Target, pub password: String, pub totp: String, pub approval_wait: Duration,
	pub expected_host_key: Option<[u8; 32]>,
	pub codec: Option<Codec>, pub decode: Vec<Codec>,                    // None = host's best in `decode` ([H265, H264])
	pub width: u32, pub height: u32, pub fps: u32,                       // 0 = host default
	pub bitrate_kbps: u32, pub max_kbps: u32, pub start_kbps: u32,       // 0 = automatic / by picture / cautious start
	pub audio: bool, pub audio_quality: AudioQuality,                    // true, Standard
	pub game_mode: bool, pub rfi: bool, pub fec: bool, pub adaptive: bool, pub ladder: bool, pub probe: bool, pub hdr10: bool,
	pub connect_timeout: Duration, pub freezes_until_keyframe: bool,
}
pub trait MediaSink: Send + 'static { fn video(&mut self, frame: VideoFrame); fn audio(&mut self, frame: AudioFrame); fn event(&mut self, event: ClientEvent) {} }
pub struct VideoFrame { pub data: Vec<u8>, pub codec: Codec, pub rtp_ts: u32, pub keyframe: bool, pub recovery_point: bool,
                        pub discontinuity: bool, pub delivered_at: Instant }
pub struct AudioFrame { pub data: Vec<u8>, pub payload_type: u8, pub rtp_ts: u32, pub seq: u16, pub lost_before: u16, pub restart: bool }
pub enum ClientEvent { StreamLabel(String), HostError(String), Rumble { slot: u8, large: u8, small: u8 }, Ds5Output { slot: u8, report: Vec<u8> },
                       PointerLock(bool), Transport(&'static str), Data(DataMsg), Ended(EndReason) }
pub enum EndReason { Local, HostBye, HostSilent, Closed, Error(String) }
pub struct SessionInfo { pub my_id: Option<u32>, pub codec: Codec, pub transport: &'static str, pub host_caps: StreamCaps,
                         pub host_key: Option<[u8; 32]>, pub rfi: bool, pub audio_quality: AudioQuality, pub probe_kbps: Option<u32> }
pub struct Stats { running, ended, transport, codec, frames, keyframes, video_bytes, video_packets, audio_packets, audio_lost,
                   fps, kbps, lost_packets, loss, fec_recovered, nack_recovered, nacks_sent, keyframe_requests, rfi_requests,
                   gaps, frames_dropped, restarts, rtt_ms, rtt_avg_ms, jitter_ms, target_kbps, encoder_kbps, stream_requests,
                   time_to_first_frame_ms, request_to_first_frame_ms, uptime_ms }      // Clone, Serialize
pub enum ClientError { BadRelay(String), BadTarget, Bind(io::Error), Connect(ConnError), Timeout(&'static str), Denied,
                       PasswordRequired, WrongPassword, TotpRequired, WrongTotp, HostOutdated, NoCaps, NoEncryptedMedia, NoCodec }
pub struct ChannelSink;                                                  // ChannelSink::new(video_frames, audio_packets) -> (ChannelSink, MediaQueue)
pub struct MediaQueue;                                                   // Clone
impl MediaQueue {
	pub fn pop_video(&self, wait: Duration) -> Option<VideoFrame>;  pub fn unpop_video(&self, frame: VideoFrame);
	pub fn pop_audio(&self, wait: Duration) -> Option<AudioFrame>;  pub fn unpop_audio(&self, frame: AudioFrame);
	pub fn pop_event(&self) -> Option<ClientEvent>;
	pub fn take_overflow(&self) -> bool;  pub fn len(&self) -> (usize, usize);  pub fn ended(&self) -> bool;
}
pub async fn resolve_relay(relay: &str) -> Option<SocketAddr>;
pub use pulsar_core; pub use pulsar_core::audio::AudioQuality; pub use pulsar_core::input::{button, GamepadKind, GamepadState}; pub use pulsar_rtp::Codec;
pub mod ffi;                                                             // the C API below
```

C API (`crates/pulsar-client-engine/include/pulsar_client.h`, static library
`pulsar_client_engine`): `pulsar_client_create`, `_destroy`, `pulsar_connect_params_default`,
`pulsar_client_connect`, `_disconnect`, `_is_running`, `_codec`, `_poll_video`, `_poll_audio`,
`_take_overflow`, `_send_gamepad_state`, `_send_gamepad_disconnect`, `_send_key`,
`_send_mouse_move`, `_send_mouse_position`, `_send_mouse_button`, `_send_scroll`,
`_request_keyframe`, `_set_bitrate`, `_get_stats`, `_poll_event`, `_last_error`. One handle = its
own tokio runtime (2 threads); no panic crosses the boundary (`PULSAR_ERR_INTERNAL`).

### `testhost` (library half, for tests and other test hosts)

```rust
pub struct FileVideoSource;      // new(codec, stream: &[u8], fps, width, height) -> Result<Self, String>; .fake_rfi(bool); .keyframe_delay(u32);
                                 // .fail_next_open(&str); .log() -> Arc<SourceLog>; .frames() -> Arc<Vec<Vec<u8>>>; impl VideoSource
pub struct SourceLog { opens, open_now, keyframe_requests: AtomicU32, bitrates: Mutex<Vec<u32>>, invalidations: Mutex<Vec<u64>>,
                       emitted: Mutex<Vec<usize>>, opened: Mutex<Vec<VideoParams>> }
pub struct SilentAudio;          // new() / numbered(); impl AudioSource (Opus silence; has_raw: L16 silence)
pub const OPUS_SILENCE_10MS_STEREO: [u8; 3] = [0xF4, 0xFF, 0xFE];
pub struct LogInput { pub events: Arc<Mutex<Vec<InputEvent>>>, pub releases: Arc<AtomicU32>, pub feedback: Arc<Mutex<Vec<Feedback>>>, pub print: bool }
```

## Log

- 04:45 — final state: this file rewritten; spec section 15 / 17 / 18 updated to the final traits.
- 04:30 — relay-only runs found the reordered first packet (finding 3); receiver fixed.
- 04:05 — the coordinator's three requests.
- 03:20 — pulsar-rtp, host engine, client engine, testhost library built; first 12 end-to-end tests.
- 02:25 — spec v1.
