# Pulsar PS5 title (`app/`)

Build pipeline for a PlayStation 5 homebrew **title** (an application with a home-screen
tile) and a first bring-up title: software framebuffer on VideoOut, controller view, loopback
probe. Everything platform-specific is written from `../docs/spec/ps5-app-native.md`
("the spec" below); section numbers refer to it.

Output: `out/PPSA78572/` = `eboot.bin`, `sce_module/libc.prx`, `sce_sys/param.json`,
`sce_sys/icon0.png`, `LICENSES.md` (+ `payloads/` when `app/payloads/` exists).

## Commands (WSL / Linux, no root)

```bash
bash tools/setup.sh          # once: host tools + zlib + libc.prx into ~/.cache/pulsar-ps5-app
bash tools/test.sh           # host tests, no console needed
bash build.sh                # native LLVM (here: Clang 21.1.8 + lld 21) -> out/PPSA78572/
USE_DOCKER_LLVM18=1 OUT_DIR=$PWD/out-llvm18 bash build.sh   # same sources, Clang/lld 18 container
bash tools/verify-reference.sh docker   # optional: prove the toolchain against ProsperoLight's digests
```

From scratch: `rm -rf ~/.cache/pulsar-ps5-app build out out-llvm18`, then the commands above.
Scripts must have LF line ends (`.gitattributes` enforces it; after editing from Windows:
`sed -i 's/\r$//' build.sh tools/*.sh`).

Environment: `PROSPEROLIGHT_SRC` (default `$HOME/ProsperoLight`, read
only), `PS5_PAYLOAD_SDK` (default `~/ps5-payload-sdk`), `LLVM_CONFIG` (default
`~/ps5tc/llvm-config`; its `--bindir` must hold `clang` and `ld.lld`),
`PULSAR_PS5_APP_CACHE`, `OUT_DIR`, `HOST_CXX`, `HOST_CC`.

Deploy (spec 1.6, 1.10): copy the folder `PPSA78572` to `/data/homebrew/` on the console and
let ShadowMountPlus register it. After changing `param.json` or the icon, re-register.

## Layout

| Path | What |
| --- | --- |
| `build.sh` | The build: metadata checks, target stage, import check, convert, wrap, assemble, report. |
| `tools/setup.sh` | One-time host set-up (below). |
| `tools/target-build.sh` | Compile for `x86_64-sie-ps5`, build import stubs, link the intermediate PIE. Runs natively or in the LLVM 18 container. |
| `tools/inspect.py` | Import report of the PIE and structure report of the final executable. |
| `tools/test.sh`, `tests/` | Host tests and the host simulator. |
| `tools/verify-reference.sh` | Rebuilds ProsperoLight's hello-world skeleton and compares digests. |
| `tools/llvm18.Dockerfile` | `debian:trixie` + `clang-18 lld-18 llvm-18`. |
| `tools/gen-font.py`, `tools/make-icon.sh` | Regenerate `src/font8x16.h` and `sce_sys/icon0.png` (both results are committed). |
| `tools/prosperolight-native.sha256` | Pinned digests (LF line ends) of the ProsperoLight files the build uses. |
| `crt/start.c` | Own start-up object (`_start`, `_init`, `_fini`), spec 2.1. Replaces the SDK's `crt1.o`. |
| `stubs/libSceVideodec2.c` | Import stub source for a library the SDK lacks (spec 1.5, 4.2). One C file per library; soname `<name>.prx`. |
| `sce_sys/` | `param.json`, `param.notes.md` (every field explained), `icon0.png`. |
| `src/` | The title. `sce.h` hand-written console prototypes; `tile.[ch]` tiling-mode-0 layout and blit; `gfx.[ch]` drawing + damage list; `display.[ch]` VideoOut; `pad.[ch]`; `log.[ch]`; `net.[ch]` loopback probe; `main.c`. |
| `LICENSES.md` | Shipped inside the application folder. |

## What `tools/setup.sh` does

1. Picks a working C++20 host compiler.
2. Copies `ProsperoLight/tooling/native/` to `~/.cache/pulsar-ps5-app/pl-native/` and converts
   CRLF to LF there (a Windows checkout holds the two runtime manifests with CRLF). The
   checkout is never written. The copied files must match `tools/prosperolight-native.sha256`
   (`PL_ALLOW_UNPINNED=1` overrides).
3. Downloads **zlib 1.3.2**, verifies the SHA-256, builds a static library. This is the only
   download of the set-up.
4. Builds `ps5-native-tool` (converter + FSELF writer) and `libc-builder` (runtime emitter),
   first with `-Werror` as upstream, without it if a newer compiler warns.
5. Emits `libc.prx` twice (must be identical), checks the raw digest, wraps it with
   `ps5-native-tool self --sign` (no `--magic`: the companion module uses the tool's default
   container magic) and accepts it only with the pinned digest and size.

## What `build.sh` does

1. **Checks** `param.json` (id patterns, positive `downloadDataSize`, media memory key) and the
   512x512 icon.
2. **Compile** (`target-build.sh`): `clang -target x86_64-sie-ps5
   -fvisibility-nodllstorageclass=default -isysroot $SDK -isystem $SDK/target/include
   -fno-stack-protector -fno-plt -femulated-tls -std=c11 -O2 -Wall -Wextra -ffunction-sections
   -fdata-sections` for `crt/start.c` and every `src/*.c` (spec 1.3 step 1).
3. **Stubs**: each `stubs/<lib>.c` becomes `build/stubs/<lib>.so` with soname `<lib>.prx`.
4. **Link** the intermediate PIE with `ld.lld -m elf_x86_64 -pie --eh-frame-hdr
   -z max-page-size=0x4000 -mllvm -emulated-tls -T ps5-pie.ld --version-script app-symbols.map
   --exclude-libs=ALL -e _start ... --as-needed <stubs> --hash-style=gnu` (spec 1.3 step 2).
   Undefined symbols are link errors; the link map is checked for `crt1.o`.
5. **Import check** (`inspect.py imports`): every imported symbol must be exported by the stub
   of a needed module (same rule as the converter); prints module -> symbols and the dynamic
   relocation types; fails on a type the console loader is not known to take.
6. **Convert**: `ps5-native-tool link --module-sdk 0x04000000 --companion-sdk 0x08050001`
   (spec 1.3 step 3).
7. **Wrap**: `ps5-native-tool self --sign --magic 0x1D3D154F` -> `eboot.bin` (step 4).
8. **Assemble** the folder; `libc.prx` is re-checked against the pinned digest.
9. **Report**: size and SHA-256 of `eboot.bin`, `self --inspect`, then `inspect.py eboot` on
   the ELF extracted back from the container: header, 14 program headers, process
   parameters, imported modules and libraries, NID check.

Extra objects / static libraries given on the command line are linked after the application
objects (in one `--start-group`). C++ or Rust objects will need more than this C build has:
an archive named `libpthread.a` for the SDK's libc++, and x86-64 compiler-rt builtins, which
this machine lacks (spec 11.3).

Imported modules of the bring-up title: `libSceLibcInternal`, `libSceNet`, `libScePad`,
`libSceSystemService`, `libSceUserService`, `libSceVideoOut`, `libkernel` (74 symbols; the
build prints them all).

## External artefacts

| Artefact | Version / pin | Source | SHA-256 | Licence | Used for |
| --- | --- | --- | --- | --- | --- |
| zlib | 1.3.2 | `https://zlib.net/fossils/zlib-1.3.2.tar.gz`, mirror `https://github.com/madler/zlib/releases/download/v1.3.2/zlib-1.3.2.tar.gz` | `bb329a0a2cd0274d05519d61c667c062e06990d72e125ee2dfa8de64f0119d16` | zlib | Host FSELF tool. Downloaded by `setup.sh`. |
| ProsperoLight `tooling/native/` | commit `df9ba57c6ec296d9905e7580a1f4b2812e054f57` | local checkout; upstream `https://github.com/LedyBacer/ProsperoLight` | per file: `tools/prosperolight-native.sha256` | GPL-3.0-or-later | Converter, FSELF writer, runtime emitter + manifests, `ps5-pie.ld`, `app-symbols.map`. Not downloaded. |
| `libc.prx` (generated) | from the above | | `48427d4447d9b8cfa344d0f191ea8cc29ee9a25a60628180e50d161b0ca9b575` (1,284,674 bytes); raw ELF `db857be710957014a8528ff8b08c0406f70ecd99e291f799f43c6ff82fa84d6c` | GPL-3.0-or-later | Shipped as `sce_module/libc.prx`. |
| PS5 payload SDK | local `~/ps5-payload-sdk` (v0.45 per `../docs/agents/rust-on-ps5.md`; ProsperoLight pins v0.42) | `https://github.com/ps5-payload-dev/sdk/releases` | not checked here | GPL-3.0-or-later; FreeBSD headers BSD | Headers and import stubs. Not downloaded. |
| Clang / lld, native | Ubuntu Clang 21.1.8, swiftly LLD 21.0.0 (through `~/ps5tc/llvm-config`) | already installed | | Apache-2.0 WITH LLVM-exception | Default compile + link. |
| Container image | `debian:trixie` + `clang-18 lld-18 llvm-18` (Clang 18.1.8 on 2026-11-28) | Docker Hub, Debian apt; only with `USE_DOCKER_LLVM18=1` | not pinned | Debian; LLVM as above | Alternative compile + link. |
| Font source | `/usr/share/consolefonts/Lat15-VGA16.psf.gz` (Ubuntu `console-setup-linux`) | already installed; only `gen-font.py` reads it | | MIT-style, (c) Dmitry Bolkhovityanov | `src/font8x16.h` (committed). |
| Icon source | `../../pulsar-desktop/src-tauri/icons/icon.png` | local | | Pulsar | `sce_sys/icon0.png` (committed). |

Nothing else is fetched. No console or device is contacted by any script.

## Toolchain: LLVM 21 or 18

The reference pipeline insists on LLVM 18. Both were built and compared:

- **Native LLVM 21** (default): the converter accepts the PIE; segment layout, dynamic tags,
  relocation types (`R_X86_64_RELATIVE`, `R_X86_64_GLOB_DAT` only) and the import set are the
  same as with LLVM 18. Only code bytes differ, plus one non-loaded section
  (`.llvm_jump_table_sizes`) the converter ignores.
- **LLVM 18 container**: `tools/verify-reference.sh docker` rebuilds ProsperoLight's
  hello-world skeleton (commit `a15ab71`, the executable that ran on firmware 6.02 and 12.70)
  with this machine's host tools, the container and the local SDK. All four recorded digests
  match: raw runtime `8ee6e124...`, `libc.prx` `e6ff45d1...`, `eboot.elf` `6198c82a...`,
  `eboot.bin` `d791f65c...`. So the host tools built on aarch64 are byte-correct, and the
  container is the reference toolchain bit for bit. With native LLVM 21 the two runtime
  digests match and the executable differs, as expected.

Docker Desktop's WSL integration is off in this distribution, so `build.sh` falls back to
`docker.exe` and moves inputs and results as tar streams (no bind mounts).

## Verified on hardware

Console run by the maintainer's main session, 2026-11-28, PS5 firmware 13.60, folder at
`/data/homebrew/PPSA78572`, facts from `/data/pulsar-ps5/app.log` and a screen capture. The
log's first lines (`build 01.000.001 clang ...`) say which compiler build ran.

| Area | Result |
| --- | --- |
| Registration / launch | Registered as a Media title with this `param.json` (attribute `0x62000000`, attribute3 `0x40040`, `kernel.flexibleMemorySize`). A launch 3 s after registering failed with `launch_not_in_database`; a minute later it worked. |
| Display | Direct memory type 3 accepted; `sceVideoOutRegisterBuffers2` = 0; picture correct (tile equation holds on 13.60); flips 59.94/s; copy 0.05 ms for the usual small damage; flip wait 16.57 ms; 0 timeouts. Resolution status: full 3840x2160, refresh id 3. |
| 120 Hz | Triangle: `IsOutputSupported(15)` = 1, `ConfigureOutput` = 0, refresh id 13 (119.88 Hz) after about 2 s. `sceVideoOutUnregisterBuffers(handle, 0)` returned `0x80290009` in the close path; the spec lists this code as tolerated during teardown (3a), harmless so far. |
| Controller | `scePadOpen` succeeded on the first try. A virtual DualSense attached from the payload side is what `scePadRead` delivers (Triangle / Square presses arrived), as spec 6.5 predicts. |
| Network | Plain BSD sockets work in the title: TCP connect to `127.0.0.1:9021` and `:47800` both "connected (0 ms)", UDP socket + bind ok. The sceNet fallback was not needed. |
| Log | `/download0/pulsar-app.log` and `/data/pulsar-ps5/app.log` both writable. |

## Verified off-console

- `setup.sh` and both builds run clean after deleting the cache; no compiler warnings with
  Clang 21 or 18.
- `libc.prx` digest and size as pinned.
- Every import resolves to the SDK stub of its module; no undefined symbols; no `crt1.o`.
- Final executable: type `0xfe10`, OS ABI 9, ABI version 2; LOAD segments execute-only /
  read-only / RELRO / data / flags-zero, all 0x4000-congruent; `ORBI` process parameters with
  SDK pair `0x04000000 / 0x08050001`; comment record and trailing note without memory size
  (the firmware 6.02 rule); every symbol NID-encoded; container integrity valid.
- `tools/test.sh` (ASan + UBSan): `test_tile` (equation bit by bit, block = 65,536 bytes,
  bijective, 4-pixel runs, 4x4 cell = one cache line, 8x8 micro-tile, blit against a
  pixel-by-pixel reference with canaries), `test_gfx` (font renderer at several scales,
  clipping, damage list), `test_log`, `test_pad`, and `sim`: the unchanged title sources on the
  host with every console call replaced by a model. After each of 317 flips the tiled buffer
  read back through the equation equals the back buffer; the model also checks call order
  (120 Hz request before registration, unregister and default output before close, never a
  flip to the front buffer), the single splash hide after the first flip and the exit through
  `sceSystemServiceLoadExec("exit")`. Deliberately broken copies of the sources make these
  tests fail (damage sent to one buffer only, swapped equation bits, 3 of 4 rows copied,
  mirrored font, exit on one button, 120 Hz request skipped, taps inside a batch ignored).

## Still unverified

Not measured yet on the console (the title shows or logs each of them):

- Full-frame copy cost: hold **L1**, read `copy` (ms) and whether `loop` holds 59.94 / 119.88.
  The first two flips after each open are full frames and are in the log
  (`display: buffer N written (129600 lines in ... us)`).
- Pacing over a long run: the `stats:` log line every 10 s (worst frame, timeouts).
- Exit with Options + Circle (1 s): log must end with `calling sceSystemServiceLoadExec("exit")`.
- PS button / system overlay: pad row should read `system overlay`; what flips do meanwhile.
- A real controller without the virtual one attached; sticks centre near 128, triggers 0..255,
  `pad N samples/s` in the hundreds.
- VRR: `attribute3` declares it, but the title makes no `sceVideoOutVrr*` call (not in the SDK
  stub). A tearing or uneven moving bar would point here.
- `malloc` gave the 8 MiB back buffer or the `mmap` fallback did (log line `back buffer:`).
- `kern.sdk_version` and uid/gid lines in the log (spec 12.2 question 9).
- The LLVM 18 build (`out-llvm18/`) on the console, if the two are to be compared.

## The bring-up title

Controls: **Cross** network probe (also runs once after frame 30); **Triangle** toggle
VideoOut request 15 (120 Hz) / 1; **Square** write the log now; **L1** held: copy the whole
frame every flip; **Options + Circle** held 1 s: exit.

- Never returns from `main`, never calls `exit`, starts no thread, names none.
- Display (spec 3a): two RGBA8 (`0x8000000022000000`) tiling-mode-0 buffers of 16 MiB in one
  direct-memory allocation (type 3, type 12 as fallback; protection `0x33`; 2 MiB alignment).
  Drawing goes into a row-linear back buffer; only damaged rectangles are copied, grown to
  4x4-pixel cells (one cell = one 64-byte line), `clflush` per line, `mfence` per rectangle.
  Each buffer keeps its own pending damage, so alternating buffers stay complete.
- Flip loop: `sceVideoOutSubmitFlip(mode 1, rising tag)`, then wait until flip status word 3
  reaches the tag (flip event queue with 2 ms waits, alternating with 500 us sleeps; budget
  500 ms).
- 120 Hz toggle = close VideoOut completely and reopen with the request made before the
  buffers are registered (the only order the spec has measured). Buffers stay mapped.
- Log: klog line + memory (first 12 KiB kept, then a 20 KiB ring) rewritten as a whole file
  via temporary file + rename. During start-up, a mode switch and exit every event is written
  at once; in the frame loop at most once a second, statistics after 30 s.

## Fragile points of the build

- **Pinned ProsperoLight sources.** A different checkout fails `setup.sh` on purpose. With
  `PL_ALLOW_UNPINNED=1` the only remaining gate is the `libc.prx` digest; the converter is
  then unverified until `verify-reference.sh` passes again (its recorded digests belong to
  commit `a15ab71`, which stays reachable in the checkout's history).
- **Line ends.** The runtime manifests are CRLF in the Windows checkout; the digest only
  matches after the LF conversion `setup.sh` does. Shell scripts with CRLF do not run.
- **Native linker.** `~/ps5tc/llvmbin/ld.lld` is swiftly's LLD 21.0.0 next to Ubuntu's Clang
  21.1.8. A swiftly update changes the linker silently; `build/toolchain.txt` records what
  was used, and the title shows the Clang version in its build line.
- **Container image is not version-pinned** (`debian:trixie`, apt). If Debian moves Clang 18,
  `verify-reference.sh docker` tells whether the output is still the reference one.
- **Docker without WSL integration**: only `docker.exe` + tar streams work; Docker Desktop
  must be running.
- **Stub selection.** The link uses the SDK stubs in byte order minus `libc_stub_weak`,
  `libkernel_stub_weak`, `libkernel_sys`, `libkernel_web`, `libScePosixForWebKit`,
  `libmonosgen-2.0`. A symbol only those have (`getaddrinfo`, `opendir`, `arc4random`,
  `pthread_setname_np`, ...) is a link error by design, to be solved with a shim, not by
  importing a module a title does not have. Expect this when the Rust engine is linked.
- **Converter limits.** It takes imports only (no exported dynamic symbol), needs a `.got`,
  and needs room for the process parameters between RELRO and data (present as long as the
  PIE has a dynamic symbol table). Real TLS sections are not expected: keep `-femulated-tls`.
- **`inspect.py` allow-list** of relocation types (`64`, `GLOB_DAT`, `JUMP_SLOT`, `RELATIVE`,
  `DTPMOD64`) is conservative; a new type stops the build and needs a decision.
- **C only.** `target-build.sh` compiles `src/*.c` as C11. C++ / Rust inputs come in as
  objects or archives and bring the libc++ / builtins questions above.
- **Registration cache.** The console reads `param.json` and the icon at registration;
  a changed value shows only after re-registering. Wait after registering before the first
  launch (`launch_not_in_database` seen after 3 s).
- **`out/<TITLE_ID>` is deleted and rebuilt** by every `build.sh` run.

## Deviations from the original brief

- More source files than listed: `tile.[ch]`, `gfx.[ch]`, `net.[ch]` (kept free of console
  calls where possible, so the host tests compile them unchanged).
- Start-up object is own C (`crt/start.c`); `ps5-pie.ld` and `app-symbols.map` are used from
  the ProsperoLight scratch copy as build inputs (GPL-3.0-or-later, see `LICENSES.md`).
- `clang` and `ld.lld` are called directly with the flags of the SDK wrappers
  (`prospero-clang`, `prospero-lld`), so the native and the container path are the same script.
- Not every SDK `*.so` is linked (list above).
- The Videodec2 stub also exports `sceVideodec2MapDirectMemory` (named in spec 4.1).
- Extras in the title: L1 full-frame copy, periodic `stats:` log line, firmware / uid log
  line, step-by-step log of the first flips.
- The sceNet calls are tried only when the BSD calls do not run ("connection refused" counts
  as run), as asked; on firmware 13.60 they were never needed.
- `payloads/` is created only when `app/payloads/` exists.
- A second output folder (`out-llvm18/`) and `tools/verify-reference.sh` were added.
