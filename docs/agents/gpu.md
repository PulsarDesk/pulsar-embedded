# GPU compute on the console (AGC)

Our own compute shaders run on the PS5 GPU from the title, through AGC. No Sony SDK, no shader blobs of other
programs: the shaders are ours (GLSL in `app/shaders/`), compiled with open-source tools.

## Toolchain

| Step | Tool | Licence | Where |
| --- | --- | --- | --- |
| GLSL to SPIR-V | glslang (Khronos), `glslang -V --target-env vulkan1.1 -S comp` | BSD-3 / Apache-2 | any build; Windows ARM64 release used here |
| SPIR-V to PS5 (GFX10.3) code | opengnm-psbc (Mesa NIR/ACO) with ps5-opengl's PS5 patch | MIT | built for the host from the ps5-opengl SDK 1.0.2 `sources/` |
| Code to AGC shader package | `tools/shaderpack/ps5_agc_package.c` (from ps5-opengl `src/platform/`) | GPL-3.0-or-later | vendored, header kept |
| Packages to a C header | `tools/shaderpack/shaderpack.c` | ours | writes `app/src/terminal/shaders/<name>.h` |

ps5-opengl SDK 1.0.2: `https://github.com/LedyBacer/ps5-opengl/releases/download/v1.0.2/ps5-opengl-sdk-1.0.2.tar.gz`,
SHA-256 `30d8e51dd062739b629346102be5932728ba714bc50b1bdcdf08306c8843d9a4`. PSBC host build: extract
`sources/{opengnm-psbc,opengnm,SPIRV-Headers,Vulkan-Headers}.tar` into `third_party/`, apply
`toolchain/opengnm-psbc-ps5.patch`, run the python generation steps of `toolchain/build-opengnm-psbc.sh` (needs
`mako`), then `make CONFIG=../../toolchain/opengnm-psbc-host.mak generated` and `make -B ...`. On an aarch64 host add
`-DBLAKE3_USE_NEON=0` to the mak's flags (the NEON blake3 file is not compiled).

The compiler bakes the upper 32 bits of the descriptor table's address into the code (ACO 32-bit pointers):
`shaderpack` writes 16 variants (address32_hi 0..15) and the title picks the one of its work memory.

## Title side (`app/src/terminal/gpu.c`)

- libSceAgc / libSceAgcDriver are link-time imports (the payload SDK's stubs). Loading them by path with
  `sceKernelLoadStartModule` is refused in the sandbox (0x80020002).
- `sceAgcInit(8)` once. Work memory: direct memory type 12, protection 0x33 (CPU + GPU read/write).
- Shader object: header at a 4 KiB-aligned spot, code 256-byte aligned; `sceAgcCreateShader(&program, header,
  code)` returns `program == header`, the 8 register records at `header + 0x60` (pointer at `+0x20`, count at
  `+0x5c`).
- Commands: `sceAgcDcbSetShRegistersIndirect(cb, registers, 8)`, `sceAgcCbSetShRegisterRangeDirect(cb, 0x218,
  &tmpring, 1)`, `(cb, 0x240, user_data, user_sgprs)` with the descriptor table's low 32 bits at the shader's
  table dword; `sceAgcDcbAcquireMem(cb, 0, 0, 0x4380, address, bytes, 0xa0)` per buffer;
  `sceAgcCbDispatch(cb, x, y, z, wave32 ? 0x8000 : 0)`; completion `sceAgcCbReleaseMem(cb, 40, 0x30c, 0, 0, NULL,
  0, 0, 0, 0, 0, 0)`, `sceAgcDcbAcquireMem(cb, 1, 0, 0x9000, marker, 32, 400)`, `sceAgcCbReleaseMem(cb, 40, 0, 1,
  3, marker, 2, value, 0, 1, 0, 0)`; then `sceAgcDriverSubmitDcb({words, count, 0})`, `sceAgcSuspendPoint()`,
  poll the marker (clflush + read).
- Buffer descriptor (V#): address low, address high & 0xffff, byte size, `0x31016fac`.
- CPU writes the GPU reads: `clflush` + `mfence` first; GPU output the CPU reads: `clflush` before reading.

## Measured (fw 13.60, 2026-11-29)

`nv12_to_tiled` (NV12 into the tiled 1920x1080 scan-out layout, the same arithmetic as `tiled_from_nv12`), self-test
with `/data/pulsar-ps5/gputest` present: 0 wrong pixels for 1920x1080, 2560x1440 and 1280x720 pictures; GPU 341-348 us
(submit to completion) against CPU 1651 us (same size) and 4188 us (scaled).

## In use (2026-11-29 01:35)

The single-stream SDR picture goes through the GPU: `gpu_start` (before the display opens) initialises AGC, builds
the shader object once in a 48 KiB control block and runs two self-tests against `tiled_from_nv12` with a UI layer
of every alpha (1920x1080 from 1920x1080 and from 1280x720); only with 0 wrong pixels in both is the GPU used.
Measured: 0 wrong, GPU 0.24-0.26 ms against CPU 2.5 / 4.7 ms. The UI layer then lives in GPU-readable direct
memory, and every UI rectangle written is `clflush`ed (`gpu_publish_rect`). The screen thread calls
`gpu_convert` and falls back to the CPU on any failure; a dispatch that does not finish within 200 ms turns the GPU
path off for the run. Not on the GPU yet: split screens, HDR10 (P010), 10-bit streams shown in SDR (their 8-bit
copies are flexible memory), the UI-only view. `/data/pulsar-ps5/gpuoff` keeps the CPU path. Console, live 1080p
HEVC: colour conversion 248-294 us per picture (was ~1.6 ms), 59.4/60 shown.
(The first UI-layer self-test showed 138240 wrong pixels: the CPU reference had not been `sfence`d after its
non-temporal stores; `tiled_flush()` before comparing.)

## One shader for every screen picture (2026-11-29 01:45)

`app/shaders/frame.comp` replaces `nv12_to_tiled`: mode 0 (up to four NV12 panes, each with its own placement:
one stream placed by the fit mode, or the split-screen panes stretched into their rectangles, black around them)
and mode 1 (one P010 picture to R10G10B10A2 PQ, stretched; the UI layer through the CPU's sRGB-to-linear and PQ
tables, uploaded once). 12 storage buffers: 4 luma, 4 chroma, target, params, UI layer, HDR tables. Each path
switches on only after its own start-up self-test (the HDR one allows 2 steps of 10 bits per channel for the
float blend; measured: none needed). Console: 0 wrong pixels in all five; GPU / CPU per picture: one stream
0.26 / 2.5 ms (4.7 ms scaled), split 2x2 0.26 / 4.8 ms, HDR 0.38 / 11.9 ms (0.29 / 24.2 ms scaled: the CPU could
not keep 120 Hz HDR). Live split (two hosts side by side): 0.35 ms per composed picture.
Still on the CPU: 10-bit streams shown in SDR (8-bit copies in flexible memory) and the UI-only view (a copy).

## Everything on the GPU, FSR 1 (2026-11-29 01:55)

- `frame.comp` also does: 10-bit pictures shown in SDR, read directly (`wide` panes: the top 8 bits, as vdec's
  8-bit copy, which is no longer made while the GPU path is on: `vdec_set_narrow(0)`; a CPU fallback without the
  copy shows nothing for that frame), the UI layer alone (`MODE_UI`, display.c's `tile_blit` through the
  `display_gpu_blit` hook, for rectangles of 150k pixels and more), a region, and row-linear output.
- FSR 1 (AMD FidelityFX, MIT, `app/shaders/ffx/` with its licence): `frame.comp` writes the shown part of the
  picture in RGBA8 at its own size, `easu.comp` upscales it to its place's size (texture gathers made from buffer
  reads, edge texels repeated), `rcas.comp` sharpens into the tiled screen with the UI layer and black around.
  Used for one SDR stream (8- or 10-bit) smaller than its place, when Settings › Stream › Upscaling (FSR 1) is on
  (default); Sharpening strong / medium (default) / light = 0 / 0.5 / 1 stops (title message FSR 0x93).
  EASU constants are FsrEasuCon's formulas computed in C.
- Start-up self-tests (all 0 wrong pixels on the console): one stream 1080p and 720p, split 2x2, HDR 1080p and
  720p, 10-bit in SDR 1080p and 720p, UI copy, FSR (a flat 960x540 picture stays its colour within one step).
  Times GPU / CPU: 0.38 / 2.5 ms, 0.38 / 4.6 ms, 0.38 / 4.8 ms, 0.35 / 11.9 ms, 0.38 / 24.2 ms, 0.33 / 1.9 ms,
  0.38 / 4.0 ms, 0.23 / 2.4 ms, FSR 1.2 ms.
- Live: 720p HEVC through FSR 1.38 ms per picture, 60/60 shown; 10-bit 720p in HDR 0.34 ms; 10-bit 720p in SDR
  (through FSR) 1.38 ms, 59.9/60 shown.
- Not done: 4K scan-out buffers. The title draws 1920x1080 and the system scales to the TV; this TV cannot take
  4K at 120 Hz, so 4K buffers would only help a 4K60 output (a setting to add if wanted).

## 4K screen (2026-11-29 11:30)

- Scan-out buffers are 1920x1080 or 3840x2160 (`display_set_size`; the pool is 2 x 32 MiB, 16 MiB fallback =
  1080p only). VideoOut refuses 2560x1440 (`sceVideoOutRegisterBuffers2` 0x80290005); 4K registers at 119.88 Hz.
- The UI layer stays 1920x1080. `app/shaders/ui_layer.glsl` (used by `frame.comp` and `rcas.comp`): same size =
  the pixel, twice the size = each pixel doubled, anything else bilinear (premultiplied by alpha). The UI rectangle
  is passed in screen pixels (`screen_box`), the layer size in `uw, uh` (frame.comp words 14-15, rcas words 12-13;
  RCAS's con moved to word 16).
- `frame.comp` grew to 36.6 KiB of code: program slots are 0xd000 bytes (48 KiB code).
- FSR buffers are 3840x2176x4 each (fallback 1920x1088x4).
- Self-tests at 3840x2160: a 1080p picture with the UI layer doubled on top, and the UI layer alone, against a C
  twin of `ui_at` (within 2 steps): 0 wrong; GPU 0.74-0.84 ms / 0.08 ms. The 1440p bilinear test showed 3 pixels
  2 steps off with 1 step allowed (float order), which is why the allowance is 2.
- Live: 2560x1440 HEVC on the 4K screen through FSR 1: 4.3 ms per picture, 60/60 shown.

## Next

- One reopen instead of two at start (120 Hz, then 4K: ~8 s dark now).
- A cheaper 4K path when FSR is off is already there (frame.comp, ~0.8 ms); FSR at 4K costs ~4.3 ms.
