# Latency and frame rate on the PS5 — host and client

Research of 2026-11-28. Sources: measurements on a PS5 (CFI-1116A, firmware **13.60**, home screen, output mode `0x13c`
= 4K, 60 Hz, HDR-capable) with `latency-probe/` and `avcap-probe/`; ProsperoSunshine (host, measured on 13.00);
ProsperoLight (client); ps5upload. Each line says where it comes from: **here** = measured on this console,
**PSS** = ProsperoSunshine docs, **PL** = ProsperoLight docs, **ps5u** = ps5upload.

## Short answers

| Question | Answer |
| --- | --- |
| Lowest capture+encode latency as host | ~17.5 ms after the frame's vsync on the home screen (here), ~23.6 ms with a game in front (PSS). Fixed by the console: codec, resolution, frame rate and bitrate do not change it. |
| Highest frame rate as host | **59.94 fps**, up to 4K HEVC. The encoder has no 90/120 fps preset (PSS, code + measurement); nothing in the capture record unlocks it. |
| Highest frame rate as client | **4K at 119.88 Hz** (PL: 119.84 fps presented, HEVC decode 3.5–6.9 ms per frame). |
| Loss recovery without a keyframe | HEVC only, with the `full` record: works on 13.60 (here). H.264 keeps one reference: keyframe only. |
| "FPS unlock" | Per-game code patches (30 → 60 fps) through ps5upload's cheat engine. No system switch. A game's 120 fps mode does not raise the stream's rate. |

## Host: where the capture latency comes from

The descriptor's capture stamp (TSC, `+0x48` ReadVideo / `+0x58` ReadVideo2) sits on the output's vsync (PSS: a grid of
16.683585 ms, stable to 0.04 ms over 16 minutes). The word after it (`+0x50` / `+0x60`, low half, µs) is the service's own
measure of how old the frame was when it became readable.

Frame age when readable, home screen, 60 Hz output (here, spin read, 180 frames each):

| Mode | p50 | p99 |
| --- | --- | --- |
| H.264 1080p60 | 17.55 ms | 18.13 |
| HEVC 1080p60 (`full`) | 17.56 ms | 18.08 |
| HEVC 1440p60 (`full`) | 17.82 ms | 18.36 |
| HEVC 2160p60 (`full`) | 17.80 ms | 18.47 |
| H.264 720p60 / 1080p30 (0.5 ms poll) | 17.83 / 17.85 ms | 18.5 / 18.7 |

That is one 60 Hz refresh (16.68 ms) plus under 1 ms: the frame is encoded while it is scanned out. A 4K frame costs
0.25 ms more than a 1080p one, so the encoder is not the bottleneck and a smaller mode buys no latency.

With a game in front (PSS, 13.00, Mario 64 demo; **not measured here**):

- 60 fps capture: **23.5–23.7 ms**, or **40.1–40.3 ms** when `sceAvcap2Start` returned less than ~4 ms before a vsync.
  The step is fixed for the life of the open. About a third of unaligned opens land in the high step.
- 30 fps capture (timing 0): 40.3 or 56.9 ms. **Never capture at 30 fps**, also for a 30 fps game.
- `capture/start_phase.h` waits before Start until it returns ~10 ms before a vsync: 0 of 22 opens in the high step.
  It needs the vsync grid from 2 s of earlier frames (`PS_PHASE_MIN_SPAN` 120), so the first stream after a host
  start is unaligned. Seen working here on 13.60 (`waited=8.32 ms grid=aligned`); it needs
  `ps_capture_set_ticks_per_ms(sceKernelGetTscFrequency() / 1000)`.
- 120 Hz output (mode bit `0x40`): the steps were 8.34 ms apart, the rule is unknown and nothing is aligned there.

## Host: start timing (the session's latency step)

Measured here on 13.60 with Black Myth: Wukong in front, which switches the output to **120 Hz** (mode `0x44`),
with `ps5/captest` (64 short sessions, Start delayed by a different amount each; `ps5sys/tools/phase_scan.py`).

- Frames of every session become readable on one fixed 59.94 Hz tick (same phase in all 64 sessions, ±0.2 ms).
  A session keeps its step for life.
- At 120 Hz only every second refresh is captured (stamps 16.68 ms apart, on the 8.34 ms vsync grid, off by
  ≤ 0.011 ms). Four steps, 8.34 ms apart: **14.5, 22.9, 31.2, 39.6 ms** at 1080p (12.8 ms best at 720p).
  - Which half of the refreshes a session captures is settled around OpenVideo (not by Start). The half whose
    frames are readable less than two refreshes later is the good one; the other costs 8.34 ms.
  - Start must return within ~4 ms after a vsync of the good half, or the session carries 16.68 ms more.
  - An untimed open: best step in about 1 of 8, mean ≈ 27 ms.
- At 60 Hz (ProsperoSunshine, 13.00): 23.6 or 40.3 ms with a game; late when Start returns < ~4 ms before a vsync.
- **120 Hz output with a 120 fps game is the lowest-latency host mode: 14.5 ms against 23.6 ms at 60 Hz** — at
  the price of 1440p/4K capture (refused at 120 Hz on a non-Pro) and with the stream still at 59.94 fps.

`ps5/avcap` (`timing.rs`, `Capture::open`) does this: it learns the vsync grid and the good half from every frame
read, times OpenVideo's return and Start's return, reads the first frames (kept for the caller), and when the age
is not on the best step opens again (other half first), remembering what worked. Result in the same scene: every
open on the best step, in 1 or 2 attempts (≈ 100 ms each at 1080p). Where OpenVideo returns is only loosely
controllable (its duration varies by several ms), hence the check-and-retry rather than timing alone.

## Host: reading a frame

`sceAvcap2ReadVideo*` read a shared-memory ring, no IPC. `flags & 1` = non-blocking; with `flags = 0` the call sleeps
on the ring's event flag. Read overhead (age at read − the service's word), H.264 1080p60, 181 frames each (here):

| Strategy | Overhead p50 | p99 | Wakeups per frame |
| --- | --- | --- | --- |
| non-blocking + 1 ms sleep (ProsperoSunshine) | 0.71–0.74 ms | 1.12 | 15 |
| **blocking read (`flags = 0`)** | **0.075 ms** | 0.13 | 1 |
| sleep to 0.7 ms before due, then spin | 0.037 ms | 0.46 | 1 (+ ~0.7 ms spin) |
| spin | 0.036 ms | 0.07 | a whole core |

A blocking read never returns when the channel dies (a title takes the resource): the host needs a dedicated reader
thread plus a watchdog, or the predictive variant. `capture.c` hard-codes flag 1; `latency-probe/capture_ext.c` shows the
blocking call.

## Host: frame rate

- `cfg+0x1c` timing: 0 = 29.97, 1 = 59.94, 2 = "the output's rate", 3 refused (PSS).
- libSceVenc has presets for 2997 and 5994 only; 11988 ends in `0x80c70004` (PSS, code read on 13.00, measured with a
  120 Hz title in front).
- Timing 2 at a 60 Hz output: 30.00 fps, stamps 33.37 ms apart (**here on 13.60**, same as PSS on 13.00). So 13.60
  follows the same model; whether its preset table gained a 120 fps entry is untested (needs a 120 Hz output).
- At a 120 Hz output the capture still delivers 59.94 fps (every second frame), and a non-Pro console then refuses
  1440p and 4K capture (PSS). Sony's Remote Play: 1080p60 at most (ps5u, measured on a Pro: 2160p ends the stream).
- No B-frames, no AV1, no intra refresh, one slice per frame on 13.x (PSS).

## Host: encoder throughput (two channels at once)

Not a 120 fps stream: the total the encoder sustains, through the second capture slot (profile 175, ≤ 1080p), the way
ProsperoSunshine serves a second device. Home screen, 4 s, spin reads (here, 13.60):

| Channels | Result |
| --- | --- |
| 1080p60 HEVC (`full`) + 1080p60 H.264 | both 60.00 fps, 0 frame-counter gaps: **120 encoded 1080p frames per second**. Frame age p50 21.0 ms (HEVC) and 27.1 ms (H.264), against 17.6 ms for one channel alone |
| 2160p60 HEVC + 1080p60 (H.264 or HEVC) | second channel **refused** by the ResourceArbitrator (`RUNNING outcome=refused`, active 100,182,190) |

So the hardware carries the pixel rate of 1080p120 (249 Mpx/s) without dropping a frame, but the channels share one
encoder (3.4 and 9.6 ms later than alone), and with the 4K profile active the system grants nothing more: 4K60
(498 Mpx/s) is what Sony budgets as the whole encoder. 1440p120 (442 Mpx/s) fits that budget on paper, 4K120 does
not. Limits of the test: static picture (0.5–0.7 Mbit/s, little entropy-coding load), and two 60 fps streams have a
16.7 ms deadline each where one 120 fps stream has 8.3 ms.

## Host: loss recovery (HEVC reference-frame invalidation)

`sceAvcap2SetInvalidFrame(h, counter)` with the descriptor's frame counter (`+0x20` / `+0x30`).

| Record variant on 13.60 | SPS `max_dec_pic_buffering` | Result (here, 400 frames, losses at 100 ×1, 200 ×3, control 300 ×3) |
| --- | --- | --- |
| `minimal` | 2 (one reference) | call returns 0, **no effect**: 0/99 and 0/97 pictures identical |
| `full` (Remote Play's fields + encoder memory) | 10 | **works**: 99/99 and 97/97 pictures behind the told losses bit-identical from the very next frame; control 0/97 |

- `full` opens on 13.60 at 1080p60 (178 ms), 1440p60 (209 ms) and 2160p60 (424 ms); the 4K stream decodes clean,
  level 6.0. `open_or_fall_back` tries `minimal` first and keeps it, so a host must force `full`
  (`experiment.trial[0].variant = PS_EXP_FULL`, see `capture_ext.c`).
- At most 7 missing frames in a row (picture order count has 4 bits); beyond that only an IDR helps (PSS).
- The frame after the call still lists the lost pictures in its reference set as unused: FFmpeg needs
  `AV_CODEC_FLAG_OUTPUT_CORRUPT`, hardware decoders are unmeasured (PSS).
- `RequestKeyFrame`: IDR 2–3 frames later (here: 22–45 ms). The HEVC encoder then **skips frames** to pay for the IDR
  (PSS: 1 frame at 15–20 Mbit/s, 5 at 5 Mbit/s; budget `cfg+0x10c`). Periodic IDR every 10 s (`cfg+0x94`).

## Host: bitrate

`sceAvcap2SetVideoBitrate(average, peak)`, opened at 20/30 Mbit/s (here, H.264):

| Step | Result |
| --- | --- |
| 5 / 7.5 | ok |
| 20 / 30 | ok |
| 25 / 30, 30 / 30 | ok |
| 30 / 45 | call returns 0, next read fails: channel dead |

The limit is the **opening peak**, not the opening average. Open with the ABR ceiling as peak, then move the average
freely below it. Raising above it (10/15 → 20/30) kills both codecs (HEVC: `0x80c78000`).

## Host: audio, input, scheduling

- Audio from the same session: Opus 48 kHz stereo, 10 ms packets, 129 kbit/s at 128k asked, arrival gap p50 10.6 ms,
  max 16.2 ms (here). No libopus on the console.
- Virtual DualSense: one `ioctl(/dev/hid, 0x8018482C)` per state, no fixed rate (ps5u, PSS). The console reads a pad
  about once per frame: a press and release inside one frame is lost, so hold button edges ≥ 16 ms (ps5u, measured
  on the Remote Play pad). Virtual keyboard/mouse events were seen 4–15 ms after insert (ps5u, 13.60).
- A payload runs on the system cores only (logical CPUs 9, 11, 13–15 on 13.60) and its threads can be starved under
  a foreground game ("a 5 s sleep can overrun 60 s", ps5u). ProsperoSunshine saw no read pause over 2 ms in 20 of 21
  opens with a light title in front. **Unmeasured with a heavy game**: the biggest open risk for a payload host.
- No project sets thread priorities. Affinity: `cpuset_setaffinity(CPU_LEVEL_WHICH, CPU_WHICH_TID, -1, 8 or 16, &mask)`.
- Rest mode freezes a payload on 13.60 and ends it on older firmware (ps5u). The fan target resets at every game
  launch (ps5u).
- Game frame rate without capture: `ioctl(/dev/dce, 0x80308217)` flip counter, ~1 s averages (ps5u `game_fps.c`).

## Client (PS5 decodes a Pulsar stream) — ProsperoLight's results

- VideoDec2 with `pipeline_depth = 1`, `Decode` + `Flush` per access unit: one picture out per unit, decode order.
  Mean decode: 1.7 ms HEVC 1080p60, 1.8 ms H.264 1080p60, 3.6–4.4 ms at 2160p (low motion); 6.9 ms at 4K120 with
  real content (83 % of the 8.34 ms budget).
- 4K120 HEVC is decode-bound: smooth to ~80 Mbit/s, freezes above ~100. Cost per KB falls with slices per frame
  (256 / 64 / 45 µs/KB for 1 / 4 / 8): **a host should send 8 slices per frame to a PS5 client.** Depth 3 and more
  decoder cores did not help.
- Present: decoder output is the AGC texture (no copy), 2 VideoOut buffers, flip in the command buffer; VSYNC or
  HSYNC (tearing) flips; "Unpaced" keeps a 1-frame mailbox, newest wins.
- 120 Hz: `param.json` `attribute3 = 0x40040`, `sceVideoOutConfigureOutput(handle, 15, …)`; VRR through
  `sceVideoOutVrrUnpegFromFixedRate`. API success does not prove HDMI VRR.
- Input poll 2 ms; AudioOut grain 256 frames (5.33 ms); VideoDec2 workers on CPUs 0–5, receive/decode/present
  threads pinned to their own CPUs. No thread priorities.
- No input-to-photon measurement exists in that project either.

## Game frame rate ("FPS unlock")

- ps5upload applies PS-Game-Patch XML files (illusion0001/PS4-PS5-Game-Patch) to the running game's code: 30 → 60 fps
  unlocks per title and version. Some must land in the game's first seconds (ps5u: 5 ms passes for 60 s after launch).
- Nothing in the three projects changes the console's video output (120 Hz, VRR, HDR): not in ps5upload; Glint
  (13.60) is cited by ProsperoSunshine for the "120 Hz Output" registry key `0x0a240000`.
- For the stream: a 30 fps game patched to 60 doubles the unique frames; a 120 fps mode changes nothing above 59.94
  and costs 1440p/4K capture.

## Rules for the Pulsar PS5 host

1. HEVC with the `full` record, timing 1 always. H.264 only as a fallback (no RFI).
2. Open with peak = the session's bitrate ceiling; ABR moves the average only.
3. Dedicated reader thread on a blocking read, with a watchdog. Timestamp frames from the capture stamp.
4. Set the TSC rate so Start is phase-aligned. At host start read ~2 s of frames once to learn the vsync grid. After
   each open compare the service's age word with the expected step and reopen (~110–180 ms) if it is one refresh high.
5. Loss: RFI first (≤ 7 frames), IDR otherwise, never periodic IDRs shorter than the default 10 s.
6. Keep the console's output at 60 Hz when 1440p/4K matter.
7. Send input on arrival, hold button edges one frame.

## Not measured yet (needs a game in front or a 120 Hz display)

- The 60 Hz steps with a game on 13.60 (the timing code handles them; not yet run with a 60 Hz title).
- Read pauses / thread starvation in heavy gameplay (title screen of Black Myth: 1 ms sleeps at most 3.2 ms late).
- Timing 2 at a 120 Hz output on 13.60.
- HEVC Main 10 / HDR on 13.60; hardware decoders on a stream after RFI; `cfg+0x10c` (frame budget) at 13.60's offsets.
- `B+6003nL0AI` (PictureConfig type 0), named a possible low-latency switch by ProsperoSunshine: not called. The
  encoder already finishes within 1 ms of the scan-out, so there is little to gain.

## The app as a client (measured 2026-11-28, FW 13.60, 1920x1080 software framebuffer)

Per picture, from the access unit reaching the title to the flip that shows it:

| Stream | Hardware decode | NV12 -> tiled RGBA (CPU) | Wait for the flip | Shown |
| --- | --- | --- | --- | --- |
| HEVC 1080p60 (PS5 encoder, ~10 Mbit/s), 119.88 Hz output | 4.4 ms avg, keyframes up to 27 ms | 1.55 ms | 4.4 ms avg | 59.9 of 60 /s |
| H.264 1080p60 (x264 High, 12 Mbit/s), 119.88 Hz output | 3.8 ms | 1.55 ms | ~4.4 ms | 59.9 /s |
| HEVC 1080p120 (x265, 20 Mbit/s), 119.88 Hz output | 3.1 ms | 1.6 ms | 6.1 ms | 117.7 of 120 /s |
| HEVC 2160p60 (x265, 44 Mbit/s) scaled to 1080p | 8.1 ms | 3.7 ms | 3.8 ms | 59.9 /s |
| HEVC 1080p60 at a 59.94 Hz output | 2.2 ms | (convert + flip 14.4 ms together) | | 59.4 /s |

- Decode and display are separate threads; a picture that is not shown before the next one is decoded is dropped
  (newest first). At 120 fps that drops about 2 pictures a second (arrival jitter against an 8.3 ms refresh).
- The 120 Hz output halves the wait for the flip; the app asks for it whenever the TV offers it, and then asks hosts
  for 120 fps unless the frame-rate setting says otherwise.
- The conversion is SSSE3: 8 pixels a step straight into the scan-out buffer's micro tiles. Pictures of another size
  go through a column map (nearest neighbour) and the same arithmetic.
- With the in-stream menu open the UI layer is blended in during the conversion (vector code for whole tiles inside
  the layer's box): 3.3 ms instead of 1.6 ms at 1080p, 115.8 of 120 pictures a second.
- A full-screen UI update is 8.3 MB raw over loopback (the gradient background does not run-length encode): about
  6-7 ms to unpack in the title. Only screen changes do that; focus moves are small rectangles.
