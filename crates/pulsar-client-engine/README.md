# pulsar-client-engine

A portable, headless Pulsar client: engine + your decoder + your UI = a client app. It talks to
released Pulsar hosts (desktop, mobile) and to `pulsar-host-engine`. The wire rules are in
`docs/spec/session-protocol.md`; the Rust API is in `src/lib.rs` (`Client`, `ConnectParams`,
`MediaSink`, `ChannelSink`), the C API in `include/pulsar_client.h` (`src/ffi.rs`).

## What you get from it

### Video (`VideoFrame`, `pulsar_client_poll_video`)

- One complete access unit per frame, H.264 or H.265, **Annex-B with a 4-byte start code before
  every NAL**, in decode order (the hosts send no B-frames).
- **The first frame of a session is a keyframe, and every keyframe carries its parameter sets in
  front** (H.264: SPS, PPS; H.265: VPS, SPS, PPS). Hosts send them in-band with each keyframe; the
  engine also remembers the last ones and inserts them when a keyframe arrives without. So: parse
  the SPS from the first frame to open the hardware decoder, and parse it again on every frame
  with `discontinuity` set that is a keyframe (the host may have restarted its encoder with
  another size).
- `discontinuity` = frames between the previous delivered one and this one were dropped. It is set
  on the first frame, after an unrepaired loss, and after a stream restart. Such a frame is
  either a keyframe, or — with RFI — the host's **recovery frame** (`recovery_point`: a P-frame
  predicted only from frames delivered before the loss; no parameter sets, the decoder keeps
  going). Nothing torn or reference-less is ever delivered.
- `rtp_ts` is the host's capture clock in 90 kHz units; `delivered_at` is when the engine handed
  the frame over.
- If the decoder fails, or the app drops a frame: `Client::request_keyframe()` /
  `pulsar_client_request_keyframe()`. The engine then drops until a keyframe and asks the host
  (paced: 0.5 s apart at least, backing off to 1 s).

### Audio (`AudioFrame`, `pulsar_client_poll_audio`)

- Ask with `ConnectParams::audio_quality` (`--audio-quality` in testclient,
  `PulsarConnectParams.audio_quality` in C):
  - `Standard` / `High`: **Opus**, payload type 97, 48 kHz stereo, 10 ms packets.
  - `Raw`: **uncompressed L16**, payload type 98, 48 kHz stereo, **5 ms packets = 240 samples
    per channel = 960 bytes, big-endian signed 16-bit, left then right** — for a client without
    an Opus decoder. The engine asks for it only from a host that advertises `audio_raw` (the
    desktop host on Windows / macOS / Linux does; `pulsar-host-engine` does when its
    `AudioSource::has_raw()`); from any other host it asks for `High`, and the packets are Opus.
    `SessionInfo::audio_quality` says what was asked; **check `payload_type` on every packet**.
- Packets arrive **in play order**: reordered ones are put back and lost ones rebuilt from the
  host's audio parity before anything is delivered (pulsar-core's `AudioRepair`; a hole waits at
  most 20 ms). The path is the same for Opus and L16.
- **`lost_before`** = the number of PACKETS lost for good right before this one.
  - Opus: run the decoder's loss concealment that many times (10 ms each).
  - **L16: insert that many packets of silence, each as long as this packet** (`data.len()`
    bytes = 5 ms). Exactly: the gap in samples per channel is `rtp_ts − (previous rtp_ts +
    previous samples)`; with the hosts' fixed 5 ms packets that is `lost_before × 240`.
  - A gap of more than 64 packets is not reported as `lost_before` but as `restart` on the next
    packet (a new stream: drop what is queued and start over).

### Statistics (`Client::stats()`, `pulsar_client_get_stats`)

Frames, keyframes, bytes, fps and bitrate over the last second, packets lost / rebuilt from FEC /
got back by NACK, keyframe and RFI requests sent, stream requests sent, RTT, the controller's
target, time to first frame.

## What you give it

- Input: `Client::send_input(InputEvent)` / `send_gamepad` / the `pulsar_client_send_*` calls.
  They only queue. Pad state: bit mask `button::*`, sticks `i16` with **+Y = up**, triggers
  `u8`. Send it on change; the engine repeats each pad's last state once a second (hosts hold
  the last state and have no staleness timer). Keys are Linux evdev codes.
- Events to poll (`MediaQueue::pop_event`, `pulsar_client_poll_event`): rumble, DualSense
  output, the host's stream label and error lines, pointer lock, the end of the session.

## Threads

All network work runs on the tokio runtime `Client::connect` was called on (the C API makes its
own, two threads). `MediaSink` methods are called from the receive task: queue, do not decode
there. `ChannelSink` + `MediaQueue` are the ready-made queue pair (blocking `pop_video(timeout)`
for a decoder thread).

## Not in the engine

Decoding, rendering, audio output and pacing (frames are delivered the moment they are
complete); a jitter buffer for video (present on arrival, or on your own clock from `rtp_ts`);
changing codec / size mid-session (reconnect); side channels beyond passing `DataMsg` through.
