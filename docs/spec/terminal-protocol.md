# Terminal protocol — the title and the payload

The PS5 title (`app/`, a thin terminal in C) talks to the background payload (`ps5/host`, all of Pulsar in Rust)
over one TCP connection that the **title opens** to `127.0.0.1:47800` (a title may dial loopback; it may not listen).
Both ends are ours and ship together: the version in HELLO must match exactly, there is no negotiation.

Byte order little-endian. Every message: `u8 type, u8 flags, u16 reserved (0), u32 length`, then `length` payload
bytes. Unknown types are skipped. Either end closing the socket ends the session: the title then shows
"payload not running" and tries to start it again.

## Title → payload

| Type | Name | Payload |
| --- | --- | --- |
| 0x01 | HELLO | `u32 version (1), u16 fb_width, u16 fb_height, u32 refresh_id (3 = 59.94, 13 = 119.88), u32 caps, u64 bundled_build` — caps bit 0 decoder usable, bit 1 audio port open, bit 2 output can do 120 Hz, bit 3 the title holds a UI background (UI_BACKGROUND, encoding 2), bit 4 an 8-channel audio port opens (the title opened `sceAudioOutOpen(0xff, 0, 0, 256, 48000, 2)` at its start and closed it again; AUDIO_MULTI with 8 channels then plays in 7.1; the payload asks hosts for surround only with this bit). `bundled_build`: the build id found in the title's own `payloads/host.elf` (marker `PULSAR-BUILD-ID:` + 16 hex digits, written by `ps5/host/build.rs`); 0 = unknown. A 16-byte HELLO (older title) means 0 |
| 0x02 | PAD | `u8 index, u8 connected, u16 0, u32 buttons` (the console's own bit layout, spec ps5-app-native 6.3), `u8 lx, ly, rx, ry, l2, r2, u8 touch_count, u8 0`, 2 × `{u16 x, u16 y, u8 id, u8 0, u16 0}`, `f32 gyro[3], f32 accel[3], f32 orientation[4]` (72 bytes). Sent when it changed, at most once per 2 ms, and at least every 100 ms. Index 1..3: another player's controller (another signed-in user's), for that split-screen pane (no touch or motion) |
| 0x03 | FRAME_SHOWN | `u64 pts_us, u32 decode_us, u32 present_us, u32 queue_len, u32 flags` — one per picture flipped; flags bit 0: the picture was shown late (a newer one was already waiting). A 25th byte names the pane (split screen; missing = 0) |
| 0x04 | NEED_KEYFRAME | `u8 pane` (empty = 0): that pane's decoder lost its reference (error, reset, queue overflow); its pictures are dropped until a keyframe |
| 0x05 | LOG | UTF-8 text, one line |
| 0x06 | BYE | empty: the title is closing |
| 0x07 | QUIT | empty: sent by a newer payload (or a tool) as the first message of a connection: the running payload stops |
| 0x08 | KEY | `u8 usage, u8 down, u16 0` — a key of a USB keyboard on the console (HID usage page 7; modifiers as 224–231) |
| 0x09 | MOUSE | `i16 dx, i16 dy, i16 wheel (notches, up positive), u16 0, u32 buttons` (bit 0 left, 1 right, 2 middle, 3 X1, 4 X2) — sent when anything changed |

## Payload → title

| Type | Name | Payload |
| --- | --- | --- |
| 0x81 | UI_RECT | `u16 x, y, w, h, u8 encoding, u8 0, u16 0`, then pixels for the UI layer (1920×1080 RGBA8, straight alpha). Encoding 0: raw rows. Encoding 1: runs `{u16 count, u8 r, g, b, a}` covering `w·h` pixels in row order. Encoding 2 (only after UI_BACKGROUND, only for the opaque UI): runs that are either `u16 0x8000 | n` (n pixels as the background has them) or `u16 n (≤ 0x7fff), u8 r, g, b, a` |
| 0x82 | VIEW | `u8 mode` — 0 UI (opaque), 1 stream with the UI layer blended on top where its alpha > 0, 2 stream only |
| 0x83 | VIDEO_CONFIG | `u8 codec (0 none: close the decoder, 1 H.264, 2 HEVC), u8 profile, u8 level, u8 dpb_frames, u16 coded_w, coded_h, u16 visible_w, visible_h, u16 fps, u16 0` — sent before the first access unit and whenever these change. A 17th byte `1`..`3` makes it that pane's (split screen) decoder |
| 0x84 | VIDEO_AU | `u64 pts_us, u32 flags (bit 0 keyframe), u32 pane (0, or 1..3: a split screen's other streams)`, then one Annex-B access unit (parameter sets in front of every keyframe) |
| 0x85 | AUDIO | interleaved s16 stereo, 48 kHz, any number of frames; the stream's sound (the port goes back to stereo if it was 8-channel) |
| 0x96 | AUDIO_MULTI | `u8 channels (2 or 8), u8 0, u16 0`, then interleaved s16 frames, 48 kHz. 8 channels in the console port's order L, R, C, LFE, Ls, Rs, Lb, Rb (5.1 has its rear pair on Ls / Rs and Lb / Rb silent). The title opens its port again (S16 8-channel, format 2; or stereo, format 1) when the stream's channel count changes; what was queued is dropped. Other counts are ignored |
| 0x86 | RUMBLE | `u8 index (0 the first controller, 1..3 the other panes' players), u8 large, u8 small, u8 0` |
| 0x88 | EXIT | empty: close the title |
| 0x89 | DISPLAY | `u8 hz120` — ask the title to switch the output to 120 Hz (1) or back (0) |
| 0x8a | REPLACE | empty: the running payload is older than the title's own (`bundled_build` newer than its build id): the title sends its `payloads/host.elf` to the ELF loader (once per run); the new payload asks the old one to quit and the title reconnects |
| 0x8b | TRIGGER | the 120-byte `scePadSetTriggerEffect` parameter (spec ps5-app-native 6.4), built from a DualSense host's SetStateData |
| 0x95 | HDR_GAIN | `u16 percent` — Settings › HDR brightness: an HDR10 picture's light times this (100 = as sent; a 1024-entry PQ-code table on the GPU and the CPU, `convert_set_hdr_gain`) |
| 0x94 | SCREEN | `u16 lines` — the scan-out buffers: 1080, or 1440 / 2160 = 3840x2160 (the UI layer doubled on the GPU; a title without the GPU's 4K self-tests stays at 1080). The title answers with the log line `display: screen WxH` |
| 0x93 | FSR | `u8 on, u8 sharpness` — FSR 1 (EASU + RCAS on the GPU) for a stream smaller than its place on the screen; RCAS sharpness in tenths of a stop (0 sharpest) |
| 0x92 | PACING | `u8 mode` — 0 off (the newest picture at each flip); 1 frame pacing: one more decoded picture waits, each flip shows the oldest waiting one (main stream); 2 paced with a variable refresh rate (VRR): as 1, and the output is released from its fixed rate (`sceVideoOutVrrUnpegFromFixedRate`, only on the 120 Hz output; an "already" answer 0x8029001c counts as released). A refused release leaves the output fixed (`sceVideoOutVrrPegToFixedRate(handle, 0, 0)`) and paced; 0 / 1 after 2 peg it again. The title answers with the log line `display: VRR ...`; a successful call does not prove the TV runs VRR. With VRR the title shows the picture on screen again when the stream sends fewer than about 50 pictures a second (its interval divided so the flips stay at least every 20 ms; a new picture always goes first). An older title takes 2 as 1 |
| 0x91 | FIT | `u8 mode` — how a single stream of another shape fills the screen: 0 stretched, 1 fitted whole (black bars), 2 filling it (the overhang cut off). SDR path; HDR10 pictures are stretched |
| 0x90 | LAYOUT | `u8 layout` — 0 one stream, 1 split screen side by side, 2 one above the other (two panes), 3 two by two (four panes): each half the screen's width and height (16:9), black around them; the whole screen is composed from both panes' newest pictures at every flip (SDR only). 0 drops the second pane's units |
| 0x8c | UI_BACKGROUND | the UI's background: 1920×1080 RGBA8 raw rows, once per connection, before the first encoding-2 UI_RECT |

## Rules

- The title never blocks the socket reader on the decoder: access units go through a queue of 10; when it is full
  the title empties it, sends NEED_KEYFRAME and drops until the next keyframe.
- Pictures are shown newest-first: if a newer picture is decoded before the previous one was flipped, the older
  is skipped (FRAME_SHOWN is sent for shown pictures only).
- Audio: the title keeps at most 60 ms queued; more is dropped from the front. Silence on underrun. The title's own
  menu sounds are stereo: on an 8-channel port they play on L / R. 8-channel frames on a port that would not open
  with 8 channels are mixed down to stereo.
- Surround: the payload asks a host for 5.1 / 7.1 (Settings › Surround sound, HELLO caps bit 4) and decodes Opus
  mapping family 1 itself. A host may answer in stereo without saying so: such packets go out on L / R of
  AUDIO_MULTI 8; after 8 in a row the stream counts as stereo (AUDIO) until it restarts.
- The payload sends VIEW 0 with a full-screen UI_RECT right after HELLO.
- UI updates above 1 MB (a screen fading in: the dithered background does not pack) are sent at most every 33 ms, and
  none while more than 12 MB wait in the payload's queue: the title's reader must get to the stream's access units.
- A VIDEO_CONFIG with codec 0 ends a stream: the title closes the decoder and drops what is left of the sound.
- The title reads big payloads into buffers it mapped once (its heap gives small blocks only): one shared buffer of
  12 MB for everything but video, 12 slots of 4 MB for access units. A larger access unit is dropped and answered
  with NEED_KEYFRAME.
