# Avcap2 capture — interface notes

Facts the capture crate (`ps5/avcap`) is written from. Sources: ProsperoSunshine (`src/platform/ps5/capture.c`,
`docs/re/*.md`, measured on 13.00) and our own probes on 13.60 (`docs/agents/latency-fps.md`).

## Libraries and symbols

- Load with `sceKernelLoadStartModule("/system/common/lib/<name>", 0, NULL, 0, NULL, &result)` unless
  `kernel_dynlib_handle(-1, name, &h)` already finds it: `libSceIpmi.sprx`, `libSceAvcap2.sprx`,
  `libSceResourceArbitrator.sprx`.
- Avcap2 exports resolve by name (`kernel_dynlib_dlsym`): `sceAvcap2Initialize()`, `Terminate()`,
  `GetVideoOutMode(int *)`, `OpenVideo(handle *, const record *, u8 flag = 0)`, `Start(h)`, `Stop(h)`, `Close(h)`,
  `GetNonVclNalUnitStream(h, block[0x1a8])`, `ReadVideo(h, dst, cap, desc[0x70], flags)`,
  `ReadVideo2(h, dst, cap, desc[0x88], flags)`, `RequestKeyFrame(h)`, `SetInvalidFrame(h, u32 counter)`,
  `SetVideoBitrate(h, req[0x10])`, `OpenAudio(handle *, const cfg[0x38], u8 flag = 0)`,
  `ReadAudio(h, dst, cap, hdr[0x10], flags)`.
- By NID (`kernel_dynlib_resolve`): encoder memory reserve `yN0w4tWivqs(req[0x90], out_a, out_b)`, free
  `96UQhNnBlxc(mem, mem + 0x20)`.
- ResourceArbitrator, by NID: register `kJvjeet+f9I(int id, cb, void *)`, unregister `LqmYZGB-UEQ(int id)`, request
  `CYjfezkWcaE(int id, const char *state, void *, int pid)` with states `"RUNNING"` / `"STOP"`, list
  `fBX+DBOwNis(int32[32])`. Callback `int cb(int id, int event, const u8 *data)`: event 1 = answer (`data[0] == 1`
  granted, else refused with that value), event 2 = revoked.
- Every size-prefixed block starts with its own size as u64. Read flags: bit 0 = non-blocking (`0x81950002` = nothing
  yet); 0 blocks on the ring's event flag.

## Open / close order

list (wait until our id is not listed, ≤ 0.8 s) → register → request RUNNING → wait for the grant (≤ 6 s) →
Initialize → GetVideoOutMode (0 while a title starts: retry ≤ 1 s; bits 0/1 = VR: refuse) → [HEVC: reserve encoder
memory] → OpenVideo (`0x81950008` = resource not active yet / mode changed: retry) → Start → read.
Close: (audio Stop, Close) → Stop → Close → free encoder memory → Terminate → request STOP → unregister.
Resource id: 180 up to 1080p, 182 above (slot 1 would be 175).

## Video record (firmware 11.00 – 13.99)

`shift` = 8 on 13.40–13.99, else 0. Size `0x2e0 + shift`, zeroed. Fields from 0x198 on move by `shift`.

| Offset | Value |
| --- | --- |
| block sizes (u64) | 0: `0x2e0+shift`, 8: 0x28, 0x30: 0x58, 0x38: 0x18, 0x50: 0x10, 0x88: 0x30, 0xb8: `0xe0+shift`, 0xc0: 0x20, 0xe0: 0x20, 0x100: 0x20, 0x120: 0x18, and shifted: 0x1e8: 0xf8, 0x1f0: 0x28, 0x218: 0x88, 0x2a8: 0x10 |
| 0x14 | purpose: 2 (Remote Play); 6 for HEVC above 1080p |
| 0x18 | size class: 1 640x360, 2 960x540, 3 1280x720, 4 1920x1080, 5 2560x1440, 6 3840x2160 |
| 0x1c | timing: 0 = 29.97 fps, 1 = 59.94 fps |
| 0x20 / 0x24 / 0x28 | 10 bit (0/1) / codec (0 H.264, 1 HEVC) / resource id |
| 0x94 | frames between periodic IDRs (10 s) |
| 0xc8 / 0xcc / 0xd0 | average bit/s / peak bit/s / peak bits per frame (`peak·1001 / (fps·1000)`) |
| 0x2a0+s / 0x2a4+s / 0x2b0+s / 0x2b4+s (u8) | output mode as read / 2 (composited screen) / 1 / 1 |

HEVC adds (the `full` set: multi-reference, RFI): 0x44 = 1, 0x48 = 1, 0x58 (u8) = 1, 0x5c = 9, 0x60 (u64) = 0x18,
0x68 (u8) = 1, 0x98 = 1, 0xd4 = 35, 0xd8 = 0x33, 0x108 (u8) = 1, 0x10c = frame budget by size class
(0x20000, 0x20000, 0x40000, 0x60000, 0xc0000, 0x100000), 0x128 (u8) = 1, 0x12c = 0x19, 0x188 (u64) = 0x10,
0x190 (u8) = 1, 0x194 = 1, 0x220+s … +0x80 = 0xff, 0x2b8+s (u64) = 0x10, 0x2c0+s = 1, 0x2c4+s = 0x6e.
Encoder memory: request = 0x90 bytes (size, then record[8..0x30] at 8 and record[0x30..0x88] at 0x30); record
0x198+s (u64) = 0x50, 0x1a0+s = 1; reserve fills record 0x1a8+s and 0x1c8+s; keep the 0x40 bytes at 0x1a8+s for free.

## Frames

Descriptor (ReadVideo; ReadVideo2 has the same 0x10 further in): +0x1c picture type (1 IDR, 3 P), +0x20 frame counter
(1-based, the value SetInvalidFrame takes), +0x48 capture stamp (TSC, on the output's vsync), +0x50 low half: age in µs
when the frame became readable. Parameter sets: block of 0x1a8 with three entries {u64 length ≤ 0x80, bytes} at 0x10,
0x98, 0x120 (H.264: SPS, PPS; HEVC: SPS, PPS, VPS — emit VPS first). Bitrate request: {size, u32 average, u32 peak}.

## Audio

Config 0x38: 8 (u64) = 0x18, 0x14 = purpose 2 (game mix), 0x18 = encoder (2 Opus, 0 PCM), 0x1c = 0xb4,
0x20 (u64) = 0x18 for Opus (0x10 PCM), 0x28 = bit/s, 0x30 = frame index (1 = 10 ms, 0 = 20 ms). Needs a started video
session. Then Start(audio handle); ReadAudio returns one packet.

## Rules measured on 13.60

Peak fixed at open (raising it kills the channel); average free below it. `RequestKeyFrame` → IDR 2–3 frames later.
HEVC RFI for ≤ 7 lost frames. Start less than ~4 ms before a vsync costs one frame of latency for the whole session.
