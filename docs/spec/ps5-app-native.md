# PS5 native title: platform specification for the Pulsar client app

Status: research digest, written 2026-11-28. Nothing in this file was run on a console by its author. It replaces reading the two reference projects and the SDK tree; every platform fact carries a source location and a confidence tag.

## 0. How to read this file

**Sources and citation prefixes**

| Prefix | Root | What it is |
| --- | --- | --- |
| `PL:` | a ProsperoLight checkout (github.com/LedyBacer/ProsperoLight) | Moonlight streaming client title (GPL-3.0-or-later). Launcher on OpenGL, video on VideoDec2 + AGC. |
| `PS:` | a ProsperoSunshine checkout | Sunshine host payload plus a small settings title under `app/` (GPL-3.0-only) that starts and stops the payload. |
| `SDK:` | `~/ps5-payload-sdk` (github.com/ps5-payload-dev/sdk) | The unpacked ps5-payload-dev SDK both projects build against. |
| `KIT:` | `PL:third_party/ps5-homebrew-ui/` | Shorthand for the UI kit copy vendored inside ProsperoLight. |
| `PL@a15ab71:` | ProsperoLight at git commit `a15ab71` | The original boilerplate skeleton, before its software renderer was deleted. Read with `git -C ProsperoLight show a15ab71:<path>`. |

A citation is `PREFIX:path:line`. Line numbers refer to the checkouts as they were on 2026-11-28.

**Confidence tags**

- `[MEASURED fw X.YZ]`: the source itself says the behaviour was observed on a console, and names the firmware. `fw ?` means the source says it ran on hardware but does not name the firmware at that place.
- `[ASSUMED]`: taken from code or prose with no explicit console statement, or inferred by the author of this file. `[ASSUMED: shipping code]` marks a code path that is in the released application, so it very probably works, but no document says so for that exact call.

**Rules for implementation**

- This file states interface facts (names, argument order, struct layouts, constants, call order, error codes, measured behaviour). No source code from the two projects is reproduced. Both projects are GPL; Pulsar is GPLv3, so linking their tools or libraries is legally possible, but the engine code here is to be written fresh.
- Firmware versions that appear in the sources: 6.02, 9.60 (user report), 10.20 (PS5 Pro), 12.20, 12.70, 13.00, 13.40, 13.60. No single fact was measured on all of them. Treat the firmware of our own console as untested until section 12 is worked through.
- Two terms used throughout. A **title** is a registered application with a home-screen tile, started by the system from `eboot.bin` inside its own sandbox. A **payload** is an ELF sent over TCP to an ELF loader (port 9021) that runs it outside any title sandbox.

**Conclusions that drive the plan** (details in the sections named)

1. A CPU-written RGBA8 framebuffer can be flipped with `sceVideoOut*` alone; it was seen on a console once (fw 6.02). The buffer is tiled, not row-linear. This is the path for bring-up and for the whole UI (3a).
2. The proven fast video path (VideoDec2 to AGC, zero-copy, 4K120) depends on precompiled shader binaries that Pulsar cannot reuse. Until a shader source exists, video goes through the CPU path or, untested, through OpenGL (3, 3c).
3. VideoDec2 has no header and no stub in the SDK; section 4 gives the hand-declared ABI. One whole Annex-B access unit per call, IDR with in-band parameter sets after every create or reset, decoder module loaded while the process is still in its title sandbox.
4. A title is a folder under `/data/homebrew/<TITLE_ID>/` with a converted and FSELF-wrapped `eboot.bin`, a companion `sce_module/libc.prx`, `param.json` and an icon. ShadowMountPlus registers it. The payload SDK alone cannot produce the executable (1, 11).
5. The UI kit needs OpenGL 4.6 from a third-party compiled SDK and cannot share the display with a VideoOut-owning video path; a small own UI on the software framebuffer is cheaper for three screens (9.12).
6. Starting the host payload is: send the raw ELF bytes to 127.0.0.1:9021, then poll the payload's own control port (10).

**Section map**

1 Packaging and launch · 2 Process start and exit · 3 Display (3a VideoOut, 3b OpenGL/EGL, 3c AGC) · 4 Video decode · 5 Audio out · 6 Controller, keyboard, mouse, text entry · 7 Networking · 8 Threads and CPU · 9 UI kit · 10 Starting a payload from a title · 11 Build recipe proposal · 12 Open questions

## 1. Packaging and launch

### 1.1 What a homebrew title is on disk

A title is a plain directory named after its title id. Nothing is packed into a PKG; both projects ship the folder (zipped for download) and state that they do not create a signed retail package (`PL:docs/DEPLOYMENT.md:3-6`, `PL:docs/RELEASE_ZIP.md:3-25`).

Minimum content, as built by ProsperoLight (`PL:docs/GETTING_STARTED.md:198-207`):

| Path in the folder | Required | Content |
| --- | --- | --- |
| `eboot.bin` | yes | The executable: a PS5-format dynamic ELF wrapped in a development FSELF container (1.3). It is **not** the plain ELF that `prospero-clang` produces for payloads. |
| `sce_module/libc.prx` | yes for this pipeline | Loader-visible companion module (1.4). |
| `sce_sys/param.json` | yes | Identity and capability metadata (1.2). |
| `sce_sys/icon0.png` | yes | 512x512 PNG; the build rejects any other size (`PL:tools/validate-assets.sh:34-35`). |
| `sce_sys/pic0.dds`, `sce_sys/pic1.dds` | optional | Selected-tile background and launch/loading background. Each 3840x2160, one surface, no mipmaps, DX10 header, `DXGI_FORMAT_BC7_UNORM` (format 98). A PNG renamed to `.dds` does not work (`PL:tools/validate-assets.sh:52-55`, `PL:docs/PLATFORM_NOTES.md:42-45`, `PL:docs/TROUBLESHOOTING.md:196-197`) `[MEASURED fw ?]`. |
| `sce_sys/snd0.at9` | optional | Looped tile music: 48 kHz ATRAC9 in a RIFF container with one `smpl` loop, at most 2,097,152 bytes; the Shell rejects larger files (`PL:docs/PLATFORM_NOTES.md:51-57`, `PL:docs/TROUBLESHOOTING.md:199-206`) `[MEASURED fw ?]`. |
| anything else (`assets/`, payload ELFs, licences) | free | Appears read-only under `/app0/...` at run time (`PL:docs/CONFIGURATION.md:83`). |

Neither project installs a `pic0.png`: a PNG of that name is only a build input or preview for the DDS files. ProsperoLight keeps 3840x2160 `pic0.png` / `pic1.png` beside the DDS files and copies only `icon0.png`, `pic0.dds`, `pic1.dds`, `snd0.at9` (`PL:tools/build.sh:375-377`); ProsperoSunshine's 1920x1080 `pic0.png` is converted at build time (see 1.10).

Listing a directory under `/app0` returns nothing on the console, so any folder the app wants to enumerate needs an index file written at build time (`PL:tools/build.sh:379-384`) `[MEASURED fw ?]`.

### 1.2 `param.json`: every field the two projects set

Values: ProsperoLight `PL:sce_sys/param.json:1-38`; ProsperoSunshine app `PS:app/sce_sys/param.json:1-41`.

| Field | ProsperoLight | ProsperoSunshine app | Meaning / rule |
| --- | --- | --- | --- |
| `titleId` | `PPSA99002` | `PPSA47989` | `PPSA` plus five digits; the build enforces this pattern (`PL:tools/build.sh:46-47`). Must be unique among titles registered on the console (`PL:docs/GETTING_STARTED.md:117-118`). Folder name equals this id. |
| `conceptId` | `"99002"` | `"47989"` | Five digits, by convention the numeric part of the title id (`PL:tools/build.sh:48-49`, `PL:tools/init-project.sh:54`). |
| `contentId` | `UP9000-PPSA99002_00-PROSPEROLIGHT000` | `UP9000-PPSA47989_00-PROSPEROSUNSHINE` | Pattern `[A-Z]{2}\d{4}-<titleId>_00-<16 chars A-Z0-9>`; must contain the title id (`PL:tools/build.sh:50-52`). Prefix `UP9000` is the initializer's default (`PL:tools/init-project.sh:48-51`). |
| `contentVersion` | `01.000.110` | `01.000.033` | `NN.NNN.NNN`; the app's release number. Both apps read it back from the installed `param.json` to show in the UI (`PL:docs/ARCHITECTURE.md:106-107`). A plain folder redeploy does not need a bump (`PL:docs/DEPLOYMENT.md:102-103`). |
| `masterVersion` | `01.00` | `01.00` | `NN.NN`; leave at `01.00` (`PL:docs/CONFIGURATION.md:49-52`). |
| `applicationCategoryType` | `0` | `65536` | `0` = Games row, `65536` = Media row. Classification grants no capability (`PL:docs/PLATFORM_NOTES.md:63-65`). |
| `contentBadgeType` | `1` | `1` | ProsperoLight's rule: games `1`, media `2` (`PL:tools/build.sh:61-64`). ProsperoSunshine ships media with badge `1` (see 1.10), so both combinations launch `[MEASURED fw 13.00/10.20 for the 65536+1 combination]`. |
| `gameIntent.permittedIntents[].intentType` | `launchActivity` | `launchActivity` | Required by the ProsperoLight build for a game (`PL:tools/build.sh:65-68`). Launch arguments from a forwarder tile arrive as `argv` (2.1). |
| `applicationDrmType` | `free` | `free` | No meaning documented. `[ASSUMED]` |
| `attribute` | `1644167168` = `0x62000000` | `0` | "Hardware-proven main application attribute"; required for the HDR-capable VideoOut profile in both categories; zero is described as a functional regression for a video app (`PL:docs/PORTING.md:19-22`) `[MEASURED fw ?]`. Individual bits are not documented. |
| `attribute2` | `0` | `0` | No meaning documented. |
| `attribute3` | `262208` = `0x40040` | `0` | Bit `0x40` declares 120 Hz (HFR) capability; bit `0x40000` declares VRR; mask `0xC0000` covers the VRR bits; `0x80000` is a newer "VRR 120 Hz" bit that firmware 6.02 rejects, turning VRR off for the app (`PL:docs/CONFIGURATION.md:178-183`, `PL:include/ps5_videoout_formats.h:14-15`) `[MEASURED fw 6.02 for the rejection]`. `0x80040` was used for the native 4K/120 probe (`PL:docs/VALIDATION.md:525-530`). Without bit `0x40` VideoOut request 15 (section 3a) is not expected to give 120 Hz. |
| `downloadDataSize` | `256` | `256` | A positive value makes `/download0` exist (`PL:docs/PLATFORM_NOTES.md:30-31`, `PL:docs/TROUBLESHOOTING.md:251-254`). Unit not stated. |
| `kernel.flexibleMemorySize` | absent | `1073741824` | Memory budget key used by the media-category app; see 1.10 for the launch failure it avoids. |
| `ageLevel.default` | `0` | `0` | |
| `localizedParameters` | `defaultLanguage: en-US`, `en-US.titleName` | same | The default language's `titleName` must be non-empty (`PL:tools/build.sh:72-76`). The Shell draws this text over the tile art (`PL:docs/GETTING_STARTED.md:151-153`). |
| `pubtools` | `creationDate`, `loudnessSnd0: "-28.00"`, `toolVersion: "2.00"` | same shape | Copied publisher-tool metadata; no behaviour documented. |
| `requiredSystemSoftwareVersion`, `sdkVersion` | `0x0000000000000000` | same | Left zero. The SDK version that matters to the loader lives in the executable (1.3), not here (`PL:docs/CONFIGURATION.md:54-56`). |
| `versionFileUri` | `""` | `""` | |

The console reads the capability fields when the title is **registered**, not at each launch. After changing `attribute3` (or icon/background) the tile must be deleted from the home screen and registered again (`PL:docs/CONFIGURATION.md:181-183`, `PL:docs/USER_GUIDE.md:26`) `[MEASURED fw ?]`.

### 1.3 `eboot.bin`: how the executable is produced (ProsperoLight / kit pipeline)

Four stages (`PL:tooling/README.md:6-13`):

1. **Compile.** Host Clang 18 used as a cross compiler: `-target x86_64-sie-ps5 -fvisibility-nodllstorageclass=default -isysroot <sdk> -isystem <sdk>/target/include/c++/v1 -isystem <sdk>/target/include -fno-stack-protector -fno-plt -femulated-tls` (`PL:tooling/prospero-clang18:22-29`). Per file: `-std=c++20` or `-std=c11`, `-O2 -Wall -Wextra -ffunction-sections -fdata-sections`, and for C++ `-fno-exceptions -fno-rtti` (`PL:tools/build.sh:227-234`). The C++ standard library is the libc++ that ships inside the payload SDK (`PL:docs/GETTING_STARTED.md:72-73`).
2. **Link to an intermediate PIE** with the SDK's `prospero-lld` (which adds `-m elf_x86_64 -pie -z max-page-size=0x4000 -mllvm -emulated-tls --hash-style=gnu`, `SDK:bin/prospero-lld:25-26`, `:60-62`). Inputs and options (`PL:tools/build.sh:301-339`): the project's own linker script `-T ps5-pie.ld` (text, read-only, RELRO and data in separate page-aligned PT_LOADs, plus `__eh_frame_*` bounds; `PL:tooling/native/ps5-pie.ld:13-87`); `--eh-frame-hdr`; `--version-script app-symbols.map` that makes every symbol local (`PL:tooling/native/app-symbols.map:10-13`); `--exclude-libs=ALL`; `-e _start`; the project's own start-up object and `new`/`delete` bridge instead of the SDK's `crt1.o` (2.1); application objects; static archives; then `--as-needed` followed by the extra import stubs and **every** `<sdk>/target/lib/*.so`. The SDK `.so` files are link-time import stubs only.
3. **Convert** the PIE with the project's host tool: `ps5-native-tool link --in llvm-pie.elf --out eboot.elf --stub-dir <sdk>/target/lib --stub <extra stub>... --module-sdk 0x04000000 --companion-sdk 0x08050001` (`PL:tools/build.sh:340-348`, constants `:84-86`). The converter rewrites the generic ELF into the console's format (`PL:docs/NATIVE_TOOLING.md:13-21`): OS ABI 9 (FreeBSD), ABI version 2, `e_type` `0xFE10`; execute-only / read-only / RELRO / writable segments on a 0x4000 page; a process-parameter segment (`PT` type `0x61000001`) holding a 0x60-byte record (size, magic `ORBI`, the value 5, companion SDK at +0x10, module SDK at +0x14, the value 1 at +0x58; `PL:tooling/native/sce_module_writer.cpp:289-302`); comment and version records (`0x6fffff00`, `0x6fffff01`); and the import tables. Each import is found by looking the symbol up in the stub `.so` files, which tells the tool which system module and library it belongs to; the symbol name is replaced by its NID (first 8 bytes of SHA-1 over name plus a fixed 16-byte suffix, byte-reversed, base64 with `+` and `-`, 11 characters) followed by encoded library and module ids (`PL:tooling/native/sce_module_writer.cpp:195-215`, `:754`). Firmware 6.02 refuses the executable if the comment record or the trailing note has a non-zero memory size (`PL:docs/NATIVE_TOOLING.md:120-123`) `[MEASURED fw 6.02]`.
4. **Wrap as FSELF**: `ps5-native-tool self --sign --in eboot.elf --out eboot.bin --magic 0x1D3D154F` (`PL:tools/build.sh:353-354`). Container constants: magic `0x1D3D154F` (the tool also knows `0xEEF51454`), authority id `0x3100000000000002`, program type `0x101` (`PL:tooling/native/self_container.hpp:23-25`, `PL:tooling/native/self_container.cpp:42`). No key is involved; it is the unsigned "fake SELF" form that a jailbroken console accepts.

SDK pair `0x04000000 / 0x08050001`: an application SDK of 4.x is needed for native multi-zone adaptive trigger effects, and it must match the companion module (`PL:docs/PLATFORM_NOTES.md:11-15`, `PL:tools/build.sh:81-83`) `[MEASURED fw 12.20, ShadowMount+ 1.7beta3: start-up passed]`. The earlier C++ hello-world artefact of the same pipeline launched on 6.02 and 12.70 (`PL:docs/NATIVE_TOOLING.md:103-118`) `[MEASURED fw 6.02, 12.70]`.

The payload SDK itself contains a smaller precedent: sample `install_app` builds a static, syscall-only `eboot.elf` with a 4-segment linker script and wraps it with a Python FSELF writer (`--ptype fake --paid 0x3800000000000022`, an auth-info blob, version `0x07590001`), then registers it with `sceAppInstUtilAppInstallTitleDir(titleId, "/user/app/", 0)` from a payload (`SDK:samples/install_app/Makefile:29-62`, `SDK:samples/install_app/eboot.x:20-51`, `SDK:samples/install_app/payload.c:28-36`). That sample imports no system library, so it shows the container, not a usable application. `[ASSUMED: not referenced by either project]`

### 1.4 `sce_module/libc.prx`

The tested layout needs a module of exactly this name next to the executable. ProsperoLight generates it from two text manifests with its own emitter; it is a compatibility shim, not a C library: 2,566 exported symbols that are mostly stubs or zeroed storage, 102 system imports, a start routine that registers thread-exit hooks and installs an application heap table forwarding `malloc`, `free` and `posix_memalign` to `libSceLibcInternal` (`PL:docs/RUNTIME_SHIM.md:40-77`). Application calls to files, sockets, pads, audio and video bind directly to system modules through the SDK stubs (`PL:docs/RUNTIME_SHIM.md:44-48`). Generated file: 1,284,674 bytes, SHA-256 `48427d4447d9b8cfa344d0f191ea8cc29ee9a25a60628180e50d161b0ca9b575`, `e_type` `0xFE18`, authority `0x3100000000000002`, program type 1 (`PL:docs/RUNTIME_SHIM.md:56-58`, `:84-90`). Hardware: hello-world on 6.02 and 12.70, the SDK 4.x declaration on 12.20 (`PL:docs/RUNTIME_SHIM.md:4-6`, `:143-155`) `[MEASURED fw 6.02, 12.20, 12.70]`.

Consequence for application code: some libc functions resolve but do nothing useful. ProsperoLight supplies its own `pthread_once`, `strtof`, `fseek`, `ftell`, `strcasestr` (`PL:src/main.cpp:64-123`) and `mkstemp`, `isatty`, `popen` (`PL:src/runtime/runtime_shims.c:63-138`); the ProsperoSunshine app notes there is no `localtime_r` (`PS:app/src/psapp/host.cpp:60-61`). Avoid `std::shared_ptr`, iostreams, locale, `std::filesystem`, exceptions and RTTI unless validated (`PL:docs/NATIVE_TOOLING.md:77-80`).

### 1.5 Import stubs for libraries the SDK lacks

The local SDK has link stubs for these Sony libraries (symbol counts from the `.so` dynamic tables): `libSceVideoOut` 169, `libSceAgc` 202, `libSceAgcDriver` 116, `libSceGLSlimVSH` 203 (the system's own EGL/GLES "Piglet" entry points; neither project uses it), `libSceAudioOut` 136, `libScePad` 130, `libSceUserService` 484, `libSceSystemService` 517, `libSceImeDialog` 14, `libSceKeyboard` 22, `libSceNet` 220, `libSceNetCtl` 95, `libSceSysmodule` 16, `libSceGnmDriver` 163, `libSceAppInstUtil` 108, `libSceNotification` 2, `libkernel` 1137, `libSceLibcInternal` 3015 (`SDK:target/lib/`). There is **no** stub for `libSceVideodec2`, `libSceMouse` or `libScePngDec`, and there are **no Sony headers** at all: `SDK:target/include/` holds FreeBSD/libc/libc++ headers, `EGL/`, `GLES2/`, `KHR/` and `ps5/{kernel,klog,mdbg,nid,payload,iommu}.h`. Every Sony prototype and struct must be declared by the application.

ProsperoLight adds the missing stubs itself (`PL:vendor/ps5/README.md:3-9`, `PL:tools/build.sh:279-299`): for each library one C file that defines every needed function with the right name and a dummy body; it is compiled `-fPIC` and linked with `prospero-lld --shared -soname <lib>.prx -o build/stubs/<lib>.so`. The resulting `.so` is passed to the linker like an SDK stub and to the converter with `--stub`; the bodies never reach the console. Libraries generated this way: `libScePngDec`, `libSceVideodec2`, `libSceMouse`, `libSceVideoOut`, `libSceAgcDriver` (`PL:tools/build.sh:294-299`). The soname (`libSceVideodec2.prx`) is what tells the converter which module to import from `[ASSUMED: inferred from the build line]`. The SDK also ships a helper `prospero-nid` (`SDK:bin/prospero-nid`).

### 1.6 Where the title is installed and what registers it

- Install location: `/data/homebrew/<TITLE_ID>/`, so that `/data/homebrew/<TITLE_ID>/eboot.bin` exists. Upload the whole folder, not the zip (`PL:docs/DEPLOYMENT.md:114-116`, `PL:docs/USER_GUIDE.md:19`).
- Registration is done by the console-side title loader, **ShadowMountPlus**, which scans that directory, registers the tile and mounts the folder as the title's `/app0` (a nullfs mount of the folder; `PL:docs/DEPLOYMENT.md:39-40`). Neither application registers itself, and the build tools do not either (`PL:docs/DEPLOYMENT.md:3-6`). Versions named in the sources: ShadowMount+ 1.7beta3 with fw 12.20 (`PL:docs/RUNTIME_SHIM.md:4-5`); 1.7beta7 to 1.7beta11 with fw 13.00 / 10.20 (section 1.10).
- Seen from outside the sandbox, a running title's mounts are `/mnt/sandbox/<TITLE_ID>_000/app0` and `/mnt/sandbox/<TITLE_ID>_000/download0` (`PL:src/app_storage.cpp:32-34`) `[ASSUMED: shipping code]`.
- A folder and a filesystem image (`.ffpkg`, `.exfat`, `.ffpfsc`) with the same title id must not both sit in the loader's scan paths; the older one may win (`PL:docs/DEPLOYMENT.md:51-53`, `PL:docs/RELEASE_ZIP.md:17-23`).

### 1.7 How an update replaces the title

- Manual: fully close the app, overwrite the files in place, keep the directory itself (that preserves the loader's mount source), then restart ShadowMountPlus or the console and wait for rediscovery (`PL:docs/DEPLOYMENT.md:39-43`, `:118-121`). ProsperoLight's FTP deploy uploads each file under a temporary name, renames it over the target, and publishes `eboot.bin` and then `sce_sys/param.json` last; default FTP port 2121 (`PL:docs/DEPLOYMENT.md:26-32`). Files removed from the build are not removed remotely.
- Deleting the folder over FTP does not unregister the tile (`PL:docs/DEPLOYMENT.md:92-96`).
- In-app update (ProsperoLight): the app downloads and verifies the new zip, sends a helper ELF from `/app0/self-updater.elf` to the ELF loader on 127.0.0.1:9021 and keeps talking to it on the same TCP connection (the loader hands the connection to the payload as its standard input and output). Line protocol with magic `PSU1`; the archive goes over in length-prefixed pieces of at most 1 MiB; after `apply` the app exits and the helper, which survives the app, swaps the files by rename and posts a notification (`PL:third_party/update-check/self_update_protocol.h:6-32`, `PL:third_party/update-check/self_update_ps5.c:248-273`, `PL:third_party/self-update-helper/main.cpp:5-8`) `[ASSUMED: shipping code]`.

### 1.8 What the sandbox sees, and ProsperoLight's "elevation"

| Path | Access | Source |
| --- | --- | --- |
| `/app0` | The title folder, read-only. Never write there. | `PL:docs/PLATFORM_NOTES.md:29`, `PL:docs/TROUBLESHOOTING.md:254` |
| `/download0` | Read-write, per title, exists only with `downloadDataSize > 0`. Survival across title deletion is not guaranteed. Write a temporary file and rename it. | `PL:docs/PLATFORM_NOTES.md:30-38`, `PL:docs/RECIPES.md:9-29` |
| `/temp0`, others | Loader dependent. | `PL:docs/PLATFORM_NOTES.md:34-35` |
| `/data` | **Differs between the projects.** ProsperoLight treats it as normally unreachable and asks for it (below). The ProsperoSunshine app reaches `/data/prosperosunshine` directly on fw 13.00 and 10.20 but not on 9.60, and is never root there (section 10.7). | `PL:include/app_storage.hpp:12-23`; section 10 |

ProsperoLight's start-up storage code (`PL:src/app_storage.cpp:228-333`), called first in `main` while the process has one thread:

1. Read the files an older version kept under `/download0` into memory, because `/download0` may stop resolving once the process leaves the sandbox (`PL:src/app_storage.cpp:40-42`, `:231-232`).
2. Ask for filesystem access (`PL:src/elevation/elevation.cpp:310-347`). First test whether `/data` already works by creating a probe file `/data/.lapy_probe_<pid>` (`:122`); if so, done ("existing"). Otherwise give a resident "Lapy" service a bounded chance by publishing a request file `/download0/elevate_proc` (`:18`, `:94`). If no service answers, open `/app0/lapy.elf`, connect a TCP socket to 127.0.0.1:9021 (`sceNetSocket(name, 2, 1, 6)`, socket options `0x1105`, `0x1106`, `0x1109` at level `0xffff` set to 5,000,000 µs), stream the ELF in 4096-byte chunks, then exchange 24-byte messages on the same socket: magic `0x31564c45`, version 1, size 24, kind (1 request, 2 prepare, 3 prepared, 4 response), capability 1 (filesystem), pid, status (`PL:src/elevation/elevation.cpp:237-307`, `PL:src/elevation/protocol.hpp:16-36`). The helper is a pinned build of PS5-Lapy-JB-Daemon, stated to target firmware 13.40 to 13.60 (`PL:tooling/elevation/README.md:3-8`).
3. On success use `/data/prosperolight/{config,pairing,logs,cache,forwarder}` and read the app's own files from `/data/homebrew/<TITLE_ID>` (or the `/mnt/sandbox/...` path) because `/app0` does not exist outside the sandbox; on any failure keep `/app0` and `/download0` (`PL:src/app_storage.cpp:242-265`). Status codes: 0 granted, 5 unavailable, 9 transport, 11 timeout (`PL:src/elevation/elevation.hpp:17-31`, `PL:docs/TROUBLESHOOTING.md:244-250`).
4. Side effects handled: after elevation the effective group differs from the real one, which makes the OpenGL runtime disable its shader cache, so the code calls `setegid(getgid())` (`PL:src/app_storage.cpp:237-239`). Standard output and error are re-opened onto a log file and flushed by a small thread, because one write under `/data` takes tens of milliseconds (`PL:src/app_storage.cpp:129-165`).

Why it matters for video: on firmware 13.60 VideoDec2 failed at its first compute query with `0x811d0111` once the process had left the title sandbox. ProsperoLight therefore loads the decoder, keyboard and mouse system modules and warms the decoder up **before** asking for filesystem access (`PL:docs/TROUBLESHOOTING.md:311-319`, `PL:src/native_modules.cpp:28-32`, `PL:src/main.cpp:271-278`) `[MEASURED fw 13.60]`. Design consequence for Pulsar: keep the title inside its sandbox, store settings in `/download0`, and let the separate host payload (which runs as root outside the sandbox) own everything under `/data`.

### 1.9 Toolchain requirements of that pipeline

- LLVM **18** exactly, for compiler and linker: `clang-18`, `lld-18`, `llvm-18-dev` (for `llvm-config-18`), enforced by a version gate that every build script sources (`PL:tools/native-toolchain.sh:8-20`, `PL:docs/GETTING_STARTED.md:13-27`, `PL:tools/doctor.sh:59-61`). Reason given: the SDK wrappers otherwise pick the newest LLVM on the host, independently of the app. Also needed: make, python3, git, wget, curl, unzip, tar, sha256sum.
- **PS5 payload SDK v0.42**: `https://github.com/ps5-payload-dev/sdk/releases/download/v0.42/ps5-payload-sdk.zip`, SHA-256 `8cfbc7cd5811e719eb4f0c47eea668d3dc7b40bc8ab11c4a5031d40c23ec02da` (`PL:tools/setup-native-dependencies.sh:19-20`). Provides the stubs, libc++ and the `prospero-*` wrappers.
- **zlib 1.3.2** for the host FSELF tool: `https://zlib.net/fossils/zlib-1.3.2.tar.gz`, SHA-256 `bb329a0a2cd0274d05519d61c667c062e06990d72e125ee2dfa8de64f0119d16` (`PL:tools/setup-native-dependencies.sh:15-23`).
- **ps5-opengl SDK 1.0.2** (only when the OpenGL launcher / UI kit is used): `https://github.com/LedyBacer/ps5-opengl/releases/download/v1.0.2/ps5-opengl-sdk-1.0.2.tar.gz`, archive SHA-256 `30d8e51dd062739b629346102be5932728ba714bc50b1bdcdf08306c8843d9a4`, SHA-256 of its `manifest.sha256` `0d432edc9d648d6e0cccb4d5eb3db8484f10ba4b075b5ccf23edda3251b66360` (`PL:tools/fetch-opengl-sdk.sh:12-15`). It is a GPL-3.0-or-later OpenGL implementation for the console: Mesa 26.2.0 plus OpenGNM, shipped compiled (`PL:THIRD_PARTY_NOTICES.md:138-147`). The build needs from it `include/EGL/egl.h`, `include/GL/glcorearb.h`, `include/ps5_opengl_display.h`, `lib/libPS5OpenGL.a`, `lib/libSceAgc.so`, `lib/libSceAgcDriver.so` (`PL:tools/prepare-opengl.sh:25-28`), and links `libPS5OpenGL.a` in one group with the SDK's `libunwind.a`, `libc++abi.a`, `libc++.a` and the host compiler's **`libclang_rt.builtins-x86_64.a`** (`PL:tools/prepare-opengl.sh:34-51`). Its runtime also demands: a `--wrap` of the malloc family into a 128 MiB arena, all symbols local, and a handful of libc shims (`PL:docs/NATIVE_TOOLING.md:66-75`, `PL:src/runtime/app_heap.c:6-10`). It makes the executable grow from about 5 MB to 32 MB and adds about five seconds of start-up (`PL:CHANGELOG.md:212-216`).
- **PacBrew ports v0.40.2** (ProsperoLight only, for libcurl, libpng, libturbojpeg, libwebp): `https://github.com/ps5-payload-dev/pacbrew-repo/releases/download/v0.40.2/ps5-payload-dev.tar.gz`, SHA-256 `a85f65de418a8e6a898c6c3e3c870d50fff7618a200e4dd59ea9692af6ecec4d`, about 346 MB (`PL:tools/setup-pacbrew-dependencies.sh:13-18`, `PL:docs/PACBREW.md:15-17`, `PL:Makefile:98`).

### 1.10 How the ProsperoSunshine app is packaged and built

**Identity and layout.** Title id and folder name `PPSA47989`; the installed folder is `/data/homebrew/PPSA47989/` (`PS:app/README.md:3`, `:26-28`, `PS:CLAUDE.md:174`). Contents of the folder as assembled by the build: `eboot.bin` (produced and signed by the UI kit's own pipeline), `sce_sys/` (`param.json`, `icon0.png`, generated `pic0.dds` and `pic1.dds`), `assets/` (kit fonts `*.huifont` and `audio/sfx`, loaded from `/app0/assets`), `payloads/prospero_sunshine.elf`, `licenses/` (`PS:app/build.sh:100-117`, `PS:app/src/main.cpp:37`, `:73-78`, `:92`). The kit pipeline also places its clean-room `libc.prx` (`PS:app/README.md:223-224`; the file is kept in the stage between runs, `PS:app/build.sh:63`).

**`sce_sys/param.json`, every field (`PS:app/sce_sys/param.json:2-40`).**

| Field | Value | Note |
| --- | --- | --- |
| `ageLevel.default` | 0 | |
| `applicationCategoryType` | 65536 | Media row of the home screen (`PS:app/README.md:229-230`) |
| `applicationDrmType` | `"free"` | |
| `attribute`, `attribute2`, `attribute3` | 0, 0, 0 | no capability bits set; this app runs at 1920x1080 only (`PS:app/src/main.cpp:64`) |
| `conceptId` | `"47989"` | |
| `contentBadgeType` | 1 | kept at 1 although the kit's checker expects 2 for media |
| `contentId` | `UP9000-PPSA47989_00-PROSPEROSUNSHINE` | |
| `contentVersion` | `"01.000.033"` | read at run time from `/app0/sce_sys/param.json` and shown in the UI (`PS:app/src/main.cpp:98-101`) |
| `downloadDataSize` | 256 | |
| `gameIntent.permittedIntents[0].intentType` | `"launchActivity"` | kept for a media title |
| `kernel.flexibleMemorySize` | 1073741824 (1 GiB) | the only memory key |
| `localizedParameters` | `defaultLanguage` `en-US`, `en-US.titleName` `ProsperoSunshine` | |
| `masterVersion` | `"01.00"` | |
| `pubtools` | `creationDate` `2026-10-29 00:00:00`, `loudnessSnd0` `-28.00`, `toolVersion` `2.00` | |
| `requiredSystemSoftwareVersion`, `sdkVersion` | `0x0000000000000000` both | |
| `titleId` | `PPSA47989` | |
| `versionFileUri` | `""` | |

Rule learned on a console [MEASURED fw ?]: a Media-category title must not carry the kit's game memory block (`amm` / `cpuPageTableSize` / `gpuPageTableSize`); with it the launch fails with `0x80020016` / CE-100022-5 because the system refuses the budget before the process exists. It uses `kernel.flexibleMemorySize` instead, following an existing homebrew media app (`PS:app/README.md:229-235`, `PS:CLAUDE.md:178-180`).

**Images.** `icon0.png` is 512x512 8-bit RGB PNG; `pic0.png` is 1920x1080 8-bit RGB PNG (measured from the files; `PS:app/README.md:236`). `pic0.png` is only a source: `app/tools/make-backgrounds.sh` scales it to 3840x2160 with FFmpeg (Lanczos, RGBA), encodes BC7 with `richgel999/bc7enc_rdo` at commit `b9438627eef73a1157e84201b6fa6eb2ffd6d9f0` (built from source with CMake, `-DSUPPORT_BC7E=OFF`), verifies a DX10 DDS header (DXGI format 98, exact size `148 + (3840/4)*(2160/4)*16` bytes), patches the header to one mip level and straight alpha, and writes the same file as both `pic0.dds` and `pic1.dds`; results are cached by the SHA-256 of the picture (`PS:app/tools/make-backgrounds.sh:3-7`, `:18`, `:26-39`, `:44-55`, `:59-63`). In the Media row the home screen shows the system wallpaper, not `pic0.dds` (`PS:app/README.md:33`).

**Build image (`PS:app/Dockerfile:4-8`).** `debian:trixie` with apt packages only: `clang-18 lld-18 llvm-18 libclang-rt-18-dev ninja-build make git wget curl unzip python3 rsync xz-utils cmake g++ ffmpeg bash ca-certificates`. Nothing architecture-specific is downloaded by the Dockerfile itself, and Debian trixie ships all of these for arm64, so the image itself should build on linux/arm64 [ASSUMED]. What is not known from this repo is whether the kit's `make app` (fetched at build time, not vendored here) downloads x86-64-only host binaries (for example a prebuilt payload SDK release or signing tool); the kit repository itself was not read. One arm64 failure point is known from ProsperoLight's copy of the same pipeline: the OpenGL link step needs x86-64 compiler-rt builtins (section 11.4).

**`app/build.ps1` (Windows entry; `PS:app/build.ps1:9-47`).** Builds the image `prosperosunshine-app:2` if absent; ensures `/cache/ps5-opengl-sdk/manifest.sha256` exists in the Docker volume `prosperosunshine-app-cache`, copying the SDK either from a folder given with `-OpenGlSdk` or from another project's volume (`ps5sd-work:/.deps/ps5-opengl-sdk`); then runs `bash app/build.sh` with the repo bind-mounted at `/repo`, the cache at `/cache`, `APP_FLAVOR=normal|debug` and `HOST_ELF` pointing at a read-only mount of the payload ELF.

**`app/build.sh`, step by step.**
1. Refuse to run without `$PS5_OPENGL_SDK/manifest.sha256` (default `/cache/ps5-opengl-sdk`) (`PS:app/build.sh:43-46`).
2. Clone `https://github.com/Phononenom/ps5-homebrew-ui` and check out commit `bf44d80384d5b8f8f4f213cf98d748887211328d` (`PS:app/build.sh:29-30`, `:49-55`).
3. Stage a copy of the kit with `rsync`, excluding its own app (`src/app`, `src/concepts`, `src/demo`, `src/main.cpp`), its music and second sound set, and its `sce_sys`; `.deps`, `build` and the generated `runtime/libc.prx` survive between runs (`PS:app/build.sh:61-67`).
4. Copy `app/src/` to `<stage>/src/app/` and move its `main.cpp` to `<stage>/src/main.cpp`; the kit compiles everything under `src/` (`PS:app/build.sh:9-12`, `:68-69`). Debug flavour: prepend `#define PROSPERO_DEBUG 1` to `flavor.hpp` (`PS:app/build.sh:70-73`).
5. Copy `param.json` and `icon0.png` into the stage, then rewrite the staged `param.json` to `applicationCategoryType` 0 / `contentBadgeType` 1 so the kit's validator (which knows only "game: 0/1 with `gameIntent`" and "media: 65536/2 without") accepts it (`PS:app/build.sh:81-89`). Generate the DDS backgrounds (`PS:app/build.sh:90-93`).
6. `make -C <stage> app PS5_OPENGL_PREFIX=<sdk> USE_CCACHE=0 PS5_CLANG=clang-18` (`PS:app/build.sh:96`). According to the README this one target fetches the PS5 payload SDK v0.42, generates the clean-room `libc.prx`, compiles, links against ps5-opengl, signs and assembles `<stage>/dist/<titleId>/` (`PS:app/README.md:216-225`). Compiler flags, the link line and import stubs are the kit's and are not visible in this repo; ProsperoLight's Makefile is the closest readable reference.
7. Post-process the title folder: overwrite `sce_sys/param.json` with the real (media) one, add `payloads/prospero_sunshine.elf`, add licence files and `SOURCES.txt`, copy to `build/app/PPSA47989/`, zip with `python3 -m zipfile -c PPSA47989.zip PPSA47989`, and run the kit's `tools/zip-open-modes.py` on the zip (`PS:app/build.sh:100-123`).

**ps5-opengl SDK.** "EGL and OpenGL 4.6 for the screen". Its release download no longer exists; the sister project PS5SD builds it from source with `scripts/build-opengl-sdk.sh` (30 to 60 minutes) and this build only copies the result. No URL, tag or checksum is stated here; the only integrity check is the SDK's own `manifest.sha256`, verified before every build (`PS:app/README.md:240-244`).

**Install, registration, update.** Copy the folder `PPSA47989` to `/data/homebrew/` (for example FTP on port 2121) and let ShadowMountPlus scan; the title appears under Media (`PS:app/README.md:26-28`). ShadowMountPlus copies `sce_sys` to `/user/appmeta/PPSA47989/` at registration and never refreshes it for a known title, so after changing `param.json`, icon or backgrounds either copy them there too or re-register: `POST http://<console>:10101/api/v1/games/uninstall {"title_id":"PPSA47989"}` (keeps the source folder) then `POST /api/v1/scan {}` (`PS:app/README.md:30-33`, `PS:CLAUDE.md:174-177`). An update is a plain overwrite of the folder with the app closed (see 10.7); ShadowMountPlus refuses to unregister while the title is still being released (`runtime_busy`) or while a game runs (`game_active`), so the new version shows only after a later re-register (`PS:STATUS.md:301-302`, `:909`) [MEASURED fw 13.00/10.20, ShadowMountPlus 1.7beta7 to 1.7beta11 are the versions named: `PS:docs/status-archive.md:166`, `:351`]. The debug build is the same title id and replaces the normal one (`PS:app/README.md:211-214`). Distribution also goes through the ProsperoStore catalogue (`PS:README.md:49`).

## 2. Process start and exit

### 2.1 Entry point and `main` conventions

**Title.** The system loader enters the symbol named by the ELF entry (`_start`) with two arguments: a pointer to the process parameters and a loader teardown function (`PL:tooling/native/app_crt.cpp:66-67`). In the ProsperoLight pipeline the start-up object is the project's own, not the SDK's `crt1.o`. Its sequence (`PL:tooling/native/app_crt.cpp:69-80`):

1. `argc` is the 32-bit integer at offset 0 of the parameter block; `argv` starts at offset 8.
2. Call `_init_env(process_parameters)` (imported runtime initialisation).
3. Register the loader teardown and the `.fini_array` walker with `atexit`.
4. Run `.preinit_array` then `.init_array` (C++ static constructors).
5. Call `main(argc, argv, NULL)`.

`argv` carries launch arguments. A forwarder tile (another title that launches ours) passes options that way; they reach only a **new** process, because launching an already running title just brings it to the front (`PL:docs/FORWARDER.md:13-22`, `:87-88`, `PL:src/main.cpp:292`) `[ASSUMED: shipping code]`.

**A title must never return from `main` and must never call `exit()`**: both crash a native title. The runtime hook that would run after `main` is replaced by an endless sleep loop (`PL:src/runtime/runtime_shims.c:40-48`, `PL:docs/TROUBLESHOOTING.md:212-214`, `PL:docs/PLATFORM_NOTES.md:24-25`) `[MEASURED fw ?]`.

**Payload.** Built with the SDK's `prospero-clang`, which links the SDK `crt1.o`, `-lc`, `-lkernel_web`, `-lSceLibcInternal -lSceNet` by default (`SDK:bin/prospero-clang:25-28`). `main` returns normally and the process ends. The ELF loader reads the program from the TCP connection up to the end of its section table and gives the rest of the same connection to the payload as standard input and output (`PL:third_party/update-check/self_update_ps5.c:248-249`, `PL:third_party/self-update-helper/main.cpp:5-8`) `[ASSUMED: shipping code]`. A payload runs outside any title sandbox, as root (section 10.5). `scePadInit` hangs in a payload (`PS:app/src/psapp/pad_log.hpp:2-4`) `[MEASURED fw ?]`, so pad reading belongs in the title.

### 2.2 Initialisation calls, in the order ProsperoLight uses them

| Step | Call | Notes | Source |
| --- | --- | --- | --- |
| 1 | `int sceSysmoduleLoadModule(uint32_t id)` for each optional system module | Ids used: **207** (decimal) = video decoder (VideoDec2), **0x0106** = keyboard, **0x00a9** = mouse. Done once per process, before anything changes the process's filesystem view; the references are kept for the process lifetime. Failure example: `0x80020063` for id 207. | `PL:include/native_modules.hpp:11-13`, `PL:src/native_modules.cpp:24-33`, `PL:docs/TROUBLESHOOTING.md:311-316` `[MEASURED fw 13.60 for the ordering requirement]` |
| 2 | Decoder warm-up (loads the decoder's inner core and codec modules while still in the sandbox) | VideoDec2 loads its core and per-codec PRXs lazily after the first module load; see section 4. | `PL:src/main.cpp:274-276`, `PL:src/native_modules.cpp:28-30` |
| 3 | Storage / log set-up | Single-threaded; section 1.8. | `PL:src/main.cpp:278` |
| 4 | `int32_t sceUserServiceInitialize(void *params)` with `NULL`, then `int32_t sceUserServiceGetInitialUser(int32_t *user_id)` | Needed before pads, audio and VideoOut can be opened for a user. A second initialise returns `0x80960003` (already initialised), which the UI kit tolerates. `sceUserServiceTerminate()` is called when a stream's input system shuts down. | `PL:src/moonlight_stream.cpp:180-182`, `:3982-3983`, `:4736`; `PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:79-85` `[ASSUMED: shipping code]` |
| 5 | `scePadInit()`, `sceAudioOutInit()` | Sections 6 and 5. | |
| 6 | Display open (EGL, or VideoOut directly) | Section 3. | |
| 7 | `int sceSystemServiceHideSplashScreen(void)` | The launch picture (`pic1.dds`) stays on screen until this call. Call it after the first real frame is presented. If the app cannot draw at all it must still call it, otherwise the splash hides the home screen's close option. | `PL:src/runtime/runtime_shims.c:23-38`, `PL:src/launcher/launcher_ps5.cpp:739-743`, `PL:src/moonlight_stream.cpp:5251`, `PL:src/main.cpp:405-407` `[MEASURED fw ?]` |

No other system-service initialisation appears in either project: there is no call to a `sceSystemServiceInitialize`-style function, and no network, pad or video module needs `sceSysmoduleLoadModule` apart from the three ids above (`libSceVideoOut`, `libScePad`, `libSceAudioOut`, `libSceUserService`, `libSceSystemService`, `libSceNet` are bound as ordinary imports) `[ASSUMED: by absence in both code bases]`.

Other start-up facts:

- System UI language: `sceSystemServiceParamGetInt(1, &value)` (`PL:include/i18n.hpp:15`, `:332`).
- Logging: `sceKernelDebugOutText(0, text)` writes a line to the kernel log, readable with a klog server on port 3232 (`PL:src/main.cpp:148`, `PS:app/README.md:267`). `stdout`/`stderr` go nowhere useful unless re-opened onto a file.
- Heap: `malloc` in a title resolves through the companion module to `libSceLibcInternal` (1.4). The OpenGL runtime additionally needs its 128 MiB arena (3b). Large GPU-visible buffers come from direct memory (3a).
- Firmware number at run time: `sysctlbyname("kern.sdk_version")`, for example `0x13000040`; may be refused for a title (`PS:app/src/psapp/io.cpp:383-388`).

### 2.3 Leaving the application

- Clean exit to the home screen: `sceSystemServiceLoadExec("exit", NULL)` and then park the calling thread in a sleep loop until the system removes the process (`PL:src/main.cpp:400-401`, `:494-495`; `PL:third_party/ps5-homebrew-ui/platform/ps5/system.cpp:65-72`; `PS:app/src/main.cpp:166-176`) `[MEASURED fw ?: used for the forwarder "exit after stream" path and the self-update]`. Prototype as declared: `int sceSystemServiceLoadExec(const char *path, const char **arguments)`.
- Before calling it: stop worker threads that hold sockets, release held keys/buttons on the remote side, close the pad and audio port, flush logs. The kernel log line from the kit shows the call can be refused (it logs the return code and parks) (`PL:third_party/ps5-homebrew-ui/platform/ps5/system.cpp:69-71`).
- The user closing the app from the home screen ("Close application") kills the process; neither project installs a handler for it. ShadowMountPlus then releases the title; launching again within about a second can fail with `0x80940033` (section 10.7) `[MEASURED fw 10.20]`.
- A crash handler is optional: ProsperoLight installs signal handlers that write a report with stack offsets (`PL:src/main.cpp:289-290`, `PL:docs/TROUBLESHOOTING.md:236-240`).

### 2.4 PS button, background, suspend and resume

What the sources show is thin; treat everything here as needing a console test.

- Neither project calls `sceSystemServiceGetStatus`, `sceSystemServiceReceiveEvent` or any suspend/resume notification API, although the SDK has stubs for them (`SDK:target/lib/libSceSystemService.so`: `sceSystemServiceGetStatus`, `sceSystemServiceReceiveEvent`, `sceSystemServiceDisableSuspendNotification`, `sceSystemServicePowerTick`, `sceSystemServiceGetDisplaySafeAreaInfo`, `sceSystemServiceGetHdrToneMapLuminance`) `[ASSUMED: by absence]`.
- The Create and PS buttons never reach the application; the console keeps them (`PL:docs/TROUBLESHOOTING.md:301-302`).
- The only signal the applications use is in the pad data: bit `0x80000000` of the button word means "the system has intercepted input" (the control centre or another system overlay is in front). ProsperoLight treats such samples as a neutral controller and counts them; the UI kit raises a `focus_lost` flag for the frame (`PL:src/moonlight_stream.cpp:156`, `:4623-4629`; `PL:third_party/ps5-homebrew-ui/core/input.cpp:93-117`) `[ASSUMED: shipping code]`. The keyboard state structure has an equivalent `intercepted` byte at offset 8 (`PL:src/moonlight_stream.cpp:409`, `:421-422`).
- The process keeps running while the launcher or a stream is active, and is expected to be closed from the home screen before its folder is replaced (`PL:docs/DEPLOYMENT.md:144-145`). What happens to VideoOut, the decoder and sockets when the console enters rest mode with the title open is not described anywhere.
- Display ownership inside one process: only one of {EGL runtime, own VideoOut handle} may hold the display. ProsperoLight closes one completely before opening the other and waits 100 ms in between, longer retries after 120 Hz / HDR / VRR output (`PL:docs/ARCHITECTURE.md:89-99`, `PL:src/main.cpp:408-429`, `:468-477`) `[MEASURED fw 12.70]`.

## 3. Display

Three ways to put pixels on the TV appear in the sources. They differ in what has been proven and in what they drag into the build.

| Path | How pixels reach scanout | Evidence | Cost / blocker | Fits |
| --- | --- | --- | --- | --- |
| **3a. VideoOut with a CPU-written buffer** | Application writes RGBA8 into direct memory registered with `sceVideoOutRegisterBuffers2`, then `sceVideoOutSubmitFlip`. No GPU API. | One static picture on fw 6.02; same artefact started and closed on 12.70. A continuous flip loop was never run. | Buffer layout is tiled, not row-linear. Video would need NV12 to RGB on the CPU (estimated 5 to 8 ms per 1080p frame, unmeasured). | Bring-up, the whole UI, and 1080p60 video as a first target. **This is the simplest correct path.** |
| **3b. OpenGL 4.6 through the ps5-opengl SDK** | Mesa running on AGC, statically linked; `eglSwapBuffers`. | Both projects' launchers; fw 12.70 named, 9.60 to 13.00 by implication. | Third-party compiled SDK, 128 MiB heap wrap, x86-64 compiler-rt builtins, +27 MB, about 5 s start. Neither project ever shows decoded video through GL or runs GL and the decoder at the same time. | The UI kit. A candidate for GPU colour conversion (GLSL written by us), but unproven. |
| **3c. Native AGC** | Decoder output bound zero-copy as shader inputs, one quad, flip issued from the GPU command stream. | 4K at 119.88 Hz, 600 of 600 frames, fw 6.02 and 12.70; HDR10. | Depends on six precompiled shader binaries of commercial origin with no licence and no compiler. Not reusable for Pulsar as it stands. | **The fast path**, once a legitimate shader source exists. |

A fourth path exists in ProsperoLight only for its PyroWave codec: Vulkan through a RADV port ("PS5_Mesa", Mesa 26.2.0 with a PS5 window-system layer), which owns the display after the AGC presenter releases VideoOut (`PL:docs/ARCHITECTURE.md:136-139`, `PL:THIRD_PARTY_NOTICES.md:173-179`). It was not examined for this file.

Rules that hold for every path: one owner of the display per process at a time (2.4); call `sceSystemServiceHideSplashScreen` when the first frame is ready (2.2); `attribute` / `attribute3` in `param.json` gate HDR and 120 Hz (1.2).

### 3a. sceVideoOut* — the simplest correct path

Citation note: `PL@a15ab71:<path>` is a file as it existed in ProsperoLight commit `a15ab71` (the "ps5-native-app-boilerplate" skeleton; the next commit `81f07b3` deleted `src/demo_renderer.*`). Read it with `git -C ProsperoLight show a15ab71:<path>`.

**Where declarations come from.** No Sony header is available. The payload SDK has no VideoOut or AGC header at all (`SDK:target/include` holds only `EGL/`, `GLES2/`, `KHR/`, `ps5/{kernel,klog,mdbg,nid,payload,iommu}.h` and FreeBSD headers), and none of its 23 samples draws anything. It does ship link stubs: `SDK:target/lib/libSceVideoOut.so` exports 169 `sceVideoOut*` names, including every call in the table below **except** `sceVideoOutVrrPegToFixedRate` and `sceVideoOutVrrUnpegFromFixedRate` (0 matches for "Vrr"); `SDK:target/lib/libkernel.so` exports the direct-memory and equeue calls. ProsperoLight therefore declares every prototype by hand (PL:src/native_agc_present.cpp:167-239) and generates its own link stub for the VideoOut imports (PL:vendor/ps5/sdk/stubs/videoout_link_stub.c:14-184, PL:tools/build.sh:295-298). ProsperoSunshine's app never calls `sceVideoOut*` (grep of `app/` is empty; it draws through the UI kit's GL path) [ASSUMED: nothing to cite beyond the empty grep].

**Return convention.** `sceVideoOutOpen` returns a handle >= 0 or a negative `0x8029xxxx` error; the other calls return 0 on success. Error values seen in the sources: `0x80290001` invalid value (PL:docs/frame-pacing-measurements.md:119-122), `0x80290009` from `UnregisterBuffers` tolerated during teardown (PL:src/native_agc_present.cpp:1758), `0x8029001c` "refresh policy already in that state" (PL:src/native_agc_present.cpp:1060-1071; exact meaning not established, PL:docs/frame-pacing-measurements.md:115-117).

| Call | Prototype as declared | Values used and behaviour | Source and status |
| --- | --- | --- | --- |
| Open | `int sceVideoOutOpen(int32 user_id, int32 bus_type, int32 index, const void *param)` | `(0xff, 0, 0, NULL)`: system user 255, main bus 0, index 0. One handle per owner; launcher (EGL) and stream never hold the display together. | PL:src/native_agc_present.cpp:182,1339; PL@a15ab71:src/demo_renderer.cpp:392; PL:docs/ARCHITECTURE.md:89-94 [MEASURED fw 6.02, 12.70] |
| Close | `int sceVideoOutClose(int32 handle)` | Last VideoOut call of teardown. | PL:src/native_agc_present.cpp:183,1728 [MEASURED fw 6.02, 12.70] |
| SetFlipRate | `int sceVideoOutSetFlipRate(int32 handle, int32 rate)` | Always `0` (flip on every vblank), before buffer registration. Other rates never used. | PL:src/native_agc_present.cpp:184,1354; PL@a15ab71:src/demo_renderer.cpp:425 [MEASURED] |
| SetBufferAttribute2 | `void sceVideoOutSetBufferAttribute2(attr *a, uint64 pixel_format, uint32 tiling_mode, uint32 width, uint32 height, uint64 option, uint32 dcc_control, uint64 dcc_clear_color)` | Fills an opaque 80-byte attribute. `tiling_mode=0`, `option=0`, `dcc_control=0`, `dcc_clear_color=0` everywhere. There is **no pitch and no aspect argument**; row layout follows from width and tiling mode. | PL:src/native_agc_present.cpp:125-128,193-196,1389-1391; PL@a15ab71:src/demo_renderer.cpp:66-76,426-427 [MEASURED] |
| RegisterBuffers2 | `int sceVideoOutRegisterBuffers2(int32 handle, int32 set_index, int32 buffer_index_start, buf *buffers, int32 buffer_count, attr *a, int32 category, void *option)` | `(h, 0, 0, buffers, 2, &attr, 0, NULL)`. Each buffer entry is 32 bytes: `{void *data; void *metadata; void *reserved0; void *reserved1}`, only `data` set. | PL:src/native_agc_present.cpp:117-123,197-199,1384-1393; PL@a15ab71:src/demo_renderer.cpp:58-64,420-431 [MEASURED] |
| UnregisterBuffers | `int sceVideoOutUnregisterBuffers(int32 handle, int32 set_index)` | Set 0, after pending flips drained. | PL:src/native_agc_present.cpp:200,1716 [MEASURED] |
| SubmitFlip | `int sceVideoOutSubmitFlip(int32 handle, int32 buffer_index, uint32 flip_mode, int64 flip_arg)` | Flip mode `1` = wait for vsync, `2` = at next hsync (immediate, tears). `flip_arg` is an opaque 64-bit tag returned by flip status. Skeleton: `(h, 0, 1, 1)`. ProsperoLight uses this call only to repeat the last buffer; normal frames flip from the GPU command stream (3c). | PL:src/native_agc_present.cpp:70-71,201-202,1025-1026; PL@a15ab71:src/demo_renderer.cpp:434 [MEASURED] |
| GetFlipStatus | `int sceVideoOutGetFlipStatus(int32 handle, void *status)` | Caller passes 16 zeroed 64-bit words. Word 0 = number of completed flips, word 3 = `flip_arg` of the last completed flip. Other words unused by the sources (PS4-like layout assumed). | PL:src/native_agc_present.cpp:205,886,898-899,1003-1007 [MEASURED for words 0 and 3] |
| IsFlipPending | `int sceVideoOutIsFlipPending(int32 handle)` | > 0 while flips are queued; negative = error. | PL:src/native_agc_present.cpp:203,1016-1018,1708-1709 [MEASURED] |
| WaitVblank | `int sceVideoOutWaitVblank(int32 handle)` | Blocks to next vblank. Used only in teardown and by the skeleton after its first flip; **not** for frame pacing ("a vblank can wake before VideoOut publishes flip status, costing a refresh"). | PL:src/native_agc_present.cpp:204,879-880,1711,1722-1723; PL@a15ab71:src/demo_renderer.cpp:437 [MEASURED] |
| AddFlipEvent / DeleteFlipEvent | `int sceVideoOutAddFlipEvent(void *queue, int32 handle, void *udata)`; `int sceVideoOutDeleteFlipEvent(void *queue, int32 handle)` | Queue from `int sceKernelCreateEqueue(void **queue, const char *name)`; wait with `int sceKernelWaitEqueue(void *queue, void *events, int count, int *out, unsigned *timeout_us)` (32 bytes per event, timeout 2000 us, timeout result `0x8002003c`); `int sceKernelDeleteEqueue(void *queue)`. An event only wakes the waiter; flip status decides completion. If registration fails the code polls every 500 us. | PL:src/native_agc_present.cpp:73-74,206-211,845-873,910-927; PL:docs/PERFORMANCE_ROUND_4.md:28,129 [MEASURED fw ?] |
| AddVblankEvent | exported by the SDK stub | Not used by either project. | SDK:target/lib/libSceVideoOut.so [ASSUMED] |
| GetResolutionStatus | `int sceVideoOutGetResolutionStatus(int32 handle, status *s)` | 48-byte struct: `uint32 full_width, full_height, pane_width, pane_height; uint64 refresh_rate; float screen_size_inches; uint32 reserved[4]`. Refresh ids: 3 = 59.94 Hz, 13 = 119.88 Hz, 35 = 89.91 Hz. | PL:src/native_agc_present.cpp:62-64,130-142,191,1049-1058 [MEASURED] |
| GetOutputStatus | `int sceVideoOutGetOutputStatus(int32 handle, status *s)` | 48-byte struct: `uint32 resolution_class, output_class; uint64 refresh_rate (offset 8); uint64 flags; uint32 mode; uint32 reserved[5]`. HDR output is active when `output_class == 2` or `flags & 1` (interpretation taken from Kodi's public PS5 port). | PL:src/native_agc_present.cpp:144-157,192,1136-1145 [ASSUMED: shipping code] |
| IsOutputSupported | `int sceVideoOutIsOutputSupported(int32 handle, uint32 request, const void *p3, const void *p4, const void *p5)` | `(h, 15, NULL, NULL, NULL)`; > 0 means supported. | PL:src/native_agc_present.cpp:187-188,1103-1106 [MEASURED] |
| ConfigureOutput | `int sceVideoOutConfigureOutput(int32 handle, uint32 request, const void *p3, const void *p4, const void *p5)` | Request `1` = default (59.94 Hz), request `15` = 120 Hz; all three pointers NULL, no struct is passed. The stub also lists `sceVideoOutConfigureOutputMode_(handle, option, mode, color, mode_size, color_size)`; nothing calls it. | PL:src/native_agc_present.cpp:65-66,185-186,1107,1131-1134; PL:vendor/ps5/sdk/stubs/videoout_link_stub.c:58-68 [MEASURED fw 6.02, 12.70 for 15] |
| VRR | `int sceVideoOutVrrUnpegFromFixedRate(int32 handle)`; `int sceVideoOutVrrPegToFixedRate(int32 handle, uint64 reserved1, uint64 reserved2)` | Reserved arguments must be 0 (non-zero gives `0x80290001`, checked against the fw 13.60 library). One released/pegged flag per process. Only a released output can be pegged, so the code always calls Unpeg first and treats `0x8029001c` as "already released". Fw 6.02 releases the output by itself at open. A process with elevated filesystem access counts as a system process and is refused the peg: its output stays variable. | PL:src/native_agc_present.cpp:189-190,1060-1093; PL:docs/frame-pacing-measurements.md:119-127 [MEASURED fw 6.02 / 13.60 library check; TV behaviour unproven] |

**Direct memory.** Prototypes (PL:src/native_agc_present.cpp:169-176): `int64 sceKernelGetDirectMemorySize(void)`; `int32 sceKernelAllocateDirectMemory(int64 search_start, int64 search_end, size_t length, size_t alignment, int memory_type, int64 *out_start)`; `int32 sceKernelMapDirectMemory(void **address, size_t length, int protection, int flags, int64 start, size_t alignment)`; `int32 sceKernelMunmap(void *address, size_t length)`; `int32 sceKernelReleaseDirectMemory(int64 start, size_t length)`.

| Use | search range | length | alignment | memory type | protection | flags | Source |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Skeleton framebuffers, 2 x 1920x1080 | 0 .. `GetDirectMemorySize()` | 2 x `0x1000000` | `0x200000` | `3`, named WC_GARLIC | `0x33` | 0 | PL@a15ab71:src/demo_renderer.cpp:49-56,396-409 [MEASURED fw 6.02] |
| ProsperoLight framebuffers, 1080p | same | 2 x `0x0a00000` | `0x200000` | `12` (unnamed) | `0x33` | 0 | PL:include/native_agc_output.hpp:24-31; PL:src/native_agc_present.cpp:50,58-59,1358-1366 [MEASURED] |
| ProsperoLight framebuffers, 3840x2160 | same | 2 x `0x2000000` | `0x200000` | `12` | `0x33` | 0 | same; PL:docs/VALIDATION.md:301-305 [MEASURED fw 6.02, 12.70] |
| CPU-written NV12 source surfaces | same | page-rounded | `0x4000` | `12` | `0x32` | 0 | PL:src/main.cpp:182-186; PL:src/moonlight_stream.cpp:1440-1442,1619 [MEASURED] |

Protection bit meaning is not named in the sources; by the PS4 convention `0x01` CPU read, `0x02` CPU write, `0x10` GPU read, `0x20` GPU write, so `0x33` = CPU+GPU read/write and `0x32` has no CPU read [ASSUMED]. After every CPU write into such memory both projects run `clflush` over each 64-byte line and then `mfence` before the GPU or scanout reads it (PL:src/native_agc_present.cpp:308-316; PL@a15ab71:src/demo_renderer.cpp:327-335) [MEASURED].

**Pixel formats (64-bit values).** `0x8000000000000000` = 8-bit BGRA sRGB (ProsperoLight SDR scanout); `0x8000000022000000` = 8-bit RGBA sRGB (skeleton; a 32-bit little-endian word is `0xAABBGGRR`, see the colour constants); `0x8100070422000000` = 10-bit packed R10 G10 B10 A2 with red in the low bits, tagged BT.2020/PQ (HDR10). PL:include/ps5_videoout_formats.h:3,7-8; PL@a15ab71:src/demo_renderer.cpp:56; PL@a15ab71:src/demo_renderer.hpp:17-25 [MEASURED]. No other format, and no tiling mode other than 0, appears in either project.

**Tiling rule for mode 0 (the only proven mode).** The buffer is not row-linear. It is a grid of 128x128-pixel blocks of 65,536 bytes each; block index = `(y >> 7) * ceil(width / 128) + (x >> 7)`. Inside a block the 16-bit byte offset of a pixel is built from the low seven bits of x and y: bit 2 = x0, bit 3 = x1, bits 4-6 = y0-y2, bit 7 = x2, bit 8 = x3 xor y3, bit 9 = x4 xor y4, bit 10 = x6 xor y5, bit 11 = x5 xor y6, bit 12 = y3, bit 13 = x4, bit 14 = y6, bit 15 = x6 (PL@a15ab71:src/demo_renderer.cpp:235-251) [MEASURED fw 6.02]. Consequences: the smallest contiguous run is 4 pixels (16 bytes); an 8x8 micro-tile is 256 contiguous bytes stored as two 4-pixel-wide columns; required bytes = `ceil(w/128) * ceil(h/128) * 65536`, i.e. 8.44 MiB for 1920x1080 and 31.875 MiB for 3840x2160, which fits the 10 MiB and 32 MiB allocations above [ASSUMED: arithmetic derived from the equation]. The stub also exports the older `sceVideoOutSetBufferAttribute` / `sceVideoOutRegisterBuffers`; a row-linear tiling mode (value 1 on PS4) is untested on PS5 [ASSUMED].

**Resolution and refresh selection.** The registered buffer size is independent of the TV mode: 1920x1080 buffers are accepted while the output runs at 4K, and the console scales (PL:docs/VALIDATION.md:308-316) [MEASURED]. 3840x2160 buffers register directly; `sceVideoOutAddBuffer4k2kPrivilege` is not needed (PL:docs/VALIDATION.md:294-305) [MEASURED]. 120 Hz: `IsOutputSupported(15)` then `ConfigureOutput(15)` after open and before registration; the output switches to 119.88 Hz at the buffer resolution (2160p/120 presented 600 of 600 frames at 119.87-119.88 fps) (PL:docs/VALIDATION.md:525-544; PL:docs/PERFORMANCE_ROUND_3.md:159-161) [MEASURED fw 6.02, 12.70]. Request 15 only works when `attribute3` in `param.json` has bit `0x40` (HFR); VRR is declared separately with `0x40000`. Fw 6.02 rejects the newer `0x80000` bit and then disables VRR for the title. The console reads `attribute3` when the title is registered, so a changed value needs the title removed and registered again (PL:include/ps5_videoout_formats.h:10-15; PL:docs/CONFIGURATION.md:178-183; PL:docs/VALIDATION.md:511-514; PL:sce_sys/param.json:9 = 262208 = `0x40040`) [MEASURED fw 6.02]. 90 fps runs on the 119.88 Hz mode with the output unpegged (PL:docs/VALIDATION.md:491-497) [MEASURED].

**HDR.** There is no separate HDR call or metadata call in either project. HDR10 output is requested only by registering buffers with the HDR pixel format; the buffers must then hold PQ-encoded BT.2020 pixels (PL:src/native_agc_present.cpp:1389-1391; PL:docs/VALIDATION.md:272-278) [MEASURED fw ?]. `sceVideoOutSysSetHdrMetadata` and `sceVideoOutSetToneMap_` exist as export names only [ASSUMED].

**Mode-switch settle.** Teardown restores request 1 and waits two vblanks before close (PL:src/native_agc_present.cpp:1719-1724). After a stream that used > 60 Hz, HDR or VRR the app sleeps `HFR_SETTLE_MS` (default 100 ms) before reopening the display; the TV itself can stay black for about five seconds (PL:src/main.cpp:55-56,469-477; PL:Makefile:53; PL:CHANGELOG.md:215-217) [MEASURED fw ?]. A black frame is presented in the stream's mode before the first picture so the TV settles early (PL:src/native_agc_present.cpp:1620-1622).

#### Verdict: can a CPU-written RGBA framebuffer be flipped with no GPU API?

**Yes, and it has run on a console.** The ProsperoLight skeleton (commit `a15ab71`, `src/demo_renderer.cpp`, 444 lines) draws rectangles, circles and bitmap-font text into two direct-memory buffers with plain CPU stores and shows them with `sceVideoOutSubmitFlip`; it links no AGC, GL or shader. The picture appeared on firmware 6.02, and the same artifact launched and exited cleanly on 12.70 (PL:docs/RUNTIME_SHIM.md:144-152; PL@a15ab71:README.md:25) [MEASURED fw 6.02; fw 12.70 launch only]. Exact recipe: format `0x8000000022000000` (RGBA8 sRGB, word `0xAABBGGRR`), tiling mode 0, 1920x1080, memory type 3 (WC_GARLIC), protection `0x33`, 2 MiB alignment, 16 MiB per buffer, `clflush` + `mfence` after drawing, `SetFlipRate(0)`, `RegisterBuffers2(set 0, 2 buffers)`, `SubmitFlip(buffer 0, mode 1, arg 1)`.

Limits of that evidence: (1) the skeleton flips **once** and then sleeps forever; a continuous CPU flip loop at 60 Hz was never run by either project. (2) There is **no stride**: pixels go through the tile equation above, so a software renderer either writes 4-pixel runs with a per-row lookup table or renders into an ordinary linear RGBA buffer and copies it out block by block. (3) Current ProsperoLight, ProsperoSunshine's app and every SDK sample do not use this path (ProsperoLight moved to GL for UI and AGC for video; PL:docs/RECIPES.md:74-88 names PacBrew SDL2 as the portable CPU-rendered route, untested here) [ASSUMED]. (4) Never read back from the buffer: type 3 is write-combining memory [ASSUMED].

NV12 to RGB on the CPU at 1080p60 [ASSUMED arithmetic]: 2,073,600 pixels per frame; 3.11 MB read, 8.29 MB written, about 500 MB/s of stores at 60 fps. With AVX2 on one Zen 2 core, colour conversion is roughly 1-2 ms, tiled 16-byte stores (518,400 runs) roughly 1-2 ms, and a `clflush` pass over 129,600 cache lines roughly 2-4 ms, so about 5-8 ms per frame: feasible at 60 fps on one core, not at 120 fps, and 4K (four times the work) needs several threads. One measured anchor: recomposing and flushing a full 1080p NV12 surface (3.1 MB) on the CPU every frame capped ProsperoLight's 120 Hz loading animation at 109 fps, about 9 ms per frame including render and flip wait (PL:docs/VALIDATION.md:498-501) [MEASURED fw ?]. Two preconditions belong to the decode section: the decoder's output memory must be mapped CPU-readable (ProsperoLight maps it `0x32`), and reading it must not race the decoder.

#### Minimal bring-up, in order

1. Call `sceSystemServiceHideSplashScreen()` once the app is ready to show its own picture (PL@a15ab71:src/demo_renderer.cpp:391; PL:src/main.cpp:407).
2. `handle = sceVideoOutOpen(0xff, 0, 0, NULL)`; stop on a negative value.
3. Optional: create an equeue and `sceVideoOutAddFlipEvent`. Optional: `IsOutputSupported(15)` + `ConfigureOutput(15)` for 120 Hz (needs `attribute3 & 0x40`), then Unpeg/Peg to settle fixed or variable refresh.
4. `sceVideoOutSetFlipRate(handle, 0)`.
5. Allocate one direct-memory pool for two buffers (2 MiB alignment, type 3 or 12), map it with protection `0x33`, clear it, `clflush` + `mfence`.
6. `sceVideoOutSetBufferAttribute2(&attr, format, 0, width, height, 0, 0, 0)` and `sceVideoOutRegisterBuffers2(handle, 0, 0, buffers, 2, &attr, 0, NULL)`.
7. Flip loop: draw into the buffer that is not on screen, flush the written lines, `sceVideoOutSubmitFlip(handle, index, 1, tag)` with a rising tag, then wait until `GetFlipStatus` word 3 reaches the tag (flip event or 500 us polling; budget 100-500 ms) before touching that buffer's partner again.
8. Teardown: wait while `IsFlipPending > 0` (bounded, one `WaitVblank` per try), `UnregisterBuffers(handle, 0)`, `ConfigureOutput(handle, 1)` + two `WaitVblank` if the mode was changed, delete the flip event and equeue, `sceVideoOutClose`, then `sceKernelMunmap` and `sceKernelReleaseDirectMemory` (PL:src/native_agc_present.cpp:1690-1739) [MEASURED: "clean teardown, no GPU fault", PL:docs/VALIDATION.md:496-499].
9. Do not return from `main` or call `exit` in the skeleton's launch context; it idles in a sleep loop and lets the shell close it (PL@a15ab71:src/demo_renderer.cpp:440-442; PL:docs/PLATFORM_NOTES.md:24-25) [MEASURED fw 6.02].

### 3b. OpenGL / EGL path (what the launchers use)

**Where GL comes from.** The console has no GL for homebrew titles; both projects link the third-party **ps5-opengl SDK**: Mesa 26.2.0 (primarily MIT), OpenGNM and OpenGNM PSBC (MIT), SPIRV-Headers and Vulkan-Headers, GPL-3.0-or-later as a whole, linked **statically** into `eboot.bin` (`PL:THIRD_PARTY_NOTICES.md:138-147`). Nothing GL-related is shipped under `sce_module/`; at run time the static library talks to the system's AGC modules through two import stubs.

| Item | Value | Source |
|---|---|---|
| Version | 1.0.2 | `PL:tools/fetch-opengl-sdk.sh:12`; `PL:CHANGELOG.md:17` |
| Download URL (ProsperoLight) | `https://github.com/LedyBacer/ps5-opengl/releases/download/v1.0.2/ps5-opengl-sdk-1.0.2.tar.gz` | `PL:tools/fetch-opengl-sdk.sh:15` |
| Archive SHA-256 | `30d8e51dd062739b629346102be5932728ba714bc50b1bdcdf08306c8843d9a4` | `PL:tools/fetch-opengl-sdk.sh:13` |
| SHA-256 of `sdk/manifest.sha256` | `0d432edc9d648d6e0cccb4d5eb3db8484f10ba4b075b5ccf23edda3251b66360` | `PL:tools/fetch-opengl-sdk.sh:14` |
| Credited project page | `https://github.com/blackbearreloaded/ps5-opengl` | `PL:THIRD_PARTY_NOTICES.md:13,139` |
| Unpacked to | `.deps/ps5-opengl/ps5-opengl-sdk-1.0.2/sdk`, symlinked as `.deps/ps5-opengl/current` | `PL:tools/fetch-opengl-sdk.sh:17-20`; `PL:tools/prepare-opengl.sh:30-32` |

Availability check made for this spec on 2026-11-28 (HEAD requests only, nothing downloaded): the LedyBacer release URL answered 302 (asset present); `github.com/blackbearreloaded/ps5-opengl` answered 404. ProsperoSunshine's README states that the SDK's "release download is gone" and that PS5SD (`https://github.com/Darkatek7/PS5SD`) builds it from source with `scripts/build-opengl-sdk.sh` in about 30 to 60 minutes; its app build does not fetch the SDK at all but expects it at `/cache/ps5-opengl-sdk` with a `manifest.sha256`, copied from PS5SD's Docker volume `ps5sd-work` or passed with `-OpenGlSdk <folder>` (`PS:app/README.md:240-244`; `PS:app/build.sh:15-16,33,43-46`). [ASSUMED]

**What the SDK provides** (the files the build insists on, `PL:tools/prepare-opengl.sh:25-28`): `include/EGL/egl.h`, `include/GL/glcorearb.h`, `include/ps5_opengl_display.h` (defines `PS5_OPENGL_NATIVE_WIDTH/HEIGHT/FPS`; optional `ps5_opengl_display_modes.h` with `eglSetDisplayModePS5` and the macro `PS5_OPENGL_DYNAMIC_DISPLAY`), `lib/libPS5OpenGL.a`, and link stubs `lib/libSceAgc.so` and `lib/libSceAgcDriver.so`. Every file is verified against `manifest.sha256` before each build (`PL:tools/fetch-opengl-sdk.sh:41-49`). `PS5_OPENGL_PREFIX` substitutes a locally built SDK (`PL:tools/prepare-opengl.sh:15-20`; `PL:Makefile:94-95`).

**Link recipe.** `tools/prepare-opengl.sh` writes a linker-script "archive" `.deps/ps5-opengl/libps5opengl-group.a` containing `SEARCH_DIR`s, `EXTERN(ps5_agc_gate2_run)` (the runtime entry is reachable only through the driver's dispatch table, so it must be forced in) and one `GROUP` of `libPS5OpenGL.a`, the payload SDK's `libunwind.a`, `libc++abi.a`, `libc++.a`, and the **host Clang's `libclang_rt.builtins-x86_64.a`** taken from `$(clang-18 --print-resource-dir)/lib/linux/` (`PL:tools/prepare-opengl.sh:34-51`). The Makefile adds the SDK's include directory, that group file as a static archive, and uses the SDK's `libSceAgc.so` plus a generated `build/stubs/libSceAgcDriver.so` as import stubs, replacing the app's own AGC stub (`PL:Makefile:90-93`). The final link wraps the malloc family (`--wrap=malloc` etc.) so that all allocations go to `src/runtime/app_heap.c`, a 128 MiB `sceLibcMspace` arena over direct memory that is never unmapped and overflows to the libc heap; it also wraps `sceSystemServiceHideSplashScreen` and `fcntl` (`PL:tools/build.sh:323-333`; `PL:src/runtime/app_heap.c:6-9,28-38`; `PL:docs/NATIVE_TOOLING.md:66-72`). `app_heap.c` and `runtime_shims.c` are adapted from the SDK's native-app recipe (`PL:THIRD_PARTY_NOTICES.md:146-147`). Cost: `eboot.bin` grew from 5 MB to 32 MB (with libcurl) (`PL:CHANGELOG.md:212-213`). [ASSUMED: shipping code]

**Initialisation sequence** (`hui::ps5::Display::open`, `KIT:platform/ps5/display_egl.cpp:84-186`, where `KIT:` = `PL:third_party/ps5-homebrew-ui/`; the order follows the Yamagi Quake II PS5 port, `:5-6`):

1. `eglGetDisplay(EGL_DEFAULT_DISPLAY)`.
2. Only when the SDK has runtime modes: `eglSetDisplayModePS5(display, width, height)` **before** `eglInitialize`; on failure retry with the SDK's native profile. Supported sizes: 1920×1080, 2560×1440, 3840×2160 (`KIT:platform/ps5/display_egl.hpp:24-26`).
3. `eglInitialize`, then `eglBindAPI(EGL_OPENGL_API)` (desktop GL, not GLES).
4. `eglChooseConfig` with `EGL_SURFACE_TYPE = EGL_WINDOW_BIT`, `EGL_RENDERABLE_TYPE = EGL_OPENGL_BIT`, R/G/B/A = 8/8/8/8, depth 24, stencil 8; exactly one config is requested (`:25-43,121`).
5. `eglCreateWindowSurface(display, config, (EGLNativeWindowType)0, NULL)`: the backend owns the window, native handle 0 and no attributes (`:127-129`).
6. `eglCreateContext` with major 4, minor 6, `EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT_KHR` (`:45-53,136`).
7. `eglMakeCurrent`; query `EGL_WIDTH` / `EGL_HEIGHT` for the real surface size.
8. `eglSwapInterval(display, 1)`: vsync paces the frame loop; ps5-opengl accepts only 0 or 1 (`:156-157`).
9. Verify `GL_MAJOR_VERSION.GL_MINOR_VERSION >= 4.6`, else close and fail (`:172-177`).

Per frame the app renders into framebuffer 0 and calls `eglSwapBuffers` (`KIT:platform/ps5/display_egl.cpp:188-198`). Close: `eglMakeCurrent(none)`, `eglDestroyContext`, `eglDestroySurface`, `eglTerminate` (`:200-218`). All GL objects die with the context and must be recreated after a reopen (`KIT:platform/ps5/display_egl.hpp:12-15`).

**How the two apps use it.** ProsperoLight opens 3840×2160 if `supports_display_modes()` and that succeeds, otherwise 1920×1080 (`PL:src/launcher/launcher_ps5.cpp:508-515`). ProsperoSunshine opens 1920×1080 only (`PS:app/src/main.cpp:63-68`) and builds through the kit's own `make app` with `PS5_OPENGL_PREFIX=<sdk> PS5_CLANG=clang-18` inside a `debian:trixie` image with `clang-18 lld-18 llvm-18 libclang-rt-18-dev ninja-build make git wget curl unzip python3 rsync xz-utils cmake g++ ffmpeg` (`PS:app/build.sh:96`; `PS:app/Dockerfile:4-8`).

**Coexistence with the stream.** The launcher and the stream never own the display together. Before a stream ProsperoLight stops its worker, closes the audio port and pad, deletes its GL objects and closes the EGL display; only then does the stream open VideoOut, and afterwards the launcher is rebuilt from nothing (`PL:docs/ARCHITECTURE.md:89-94`; `PL:src/launcher/launcher_ps5.cpp:860-876`). **AGC is initialised once per process by the OpenGL runtime** when the launcher draws its first frame; the launcher then tells the stream presenter so (`native_agc_note_initialized()`), and the presenter skips its own `sceAgcInit(8)` (`PL:docs/ARCHITECTURE.md:97-99`; `PL:src/launcher/launcher_ps5.cpp:871-872`; `PL:src/native_agc_present.cpp:1267-1271,1685-1687`). After a stream above 60 Hz or in HDR the app sleeps `HFR_SETTLE_MS` (default 100 ms) before reopening EGL (`PL:Makefile:53`; `PL:src/main.cpp:472-477`). If RADV (PyroWave) is also linked, colliding private Mesa symbols must be renamed in the GL archive (`PL:docs/NATIVE_TOOLING.md:125-135`); not relevant unless Vulkan is added.

**Known limits and observations.**

- Full-screen only; the mode is fixed while EGL runs, so a resolution change means close and reopen (`KIT:platform/ps5/display_egl.hpp:12-15`). No 120 Hz, VRR or HDR control is exposed through this path in either project. [ASSUMED]
- A run-time GLSL compiler is present (the kit compiles all shaders from source at start, `#version 460 core`, `KIT:gfx/gl_program.cpp:17`). Renderer plus four 7 MB font atlases are ready in about five seconds from launch, covered by the system splash until the first swap (`PL:CHANGELOG.md:204-205,215`). [MEASURED fw ?]
- Keep textures single-level: mip chains leave the runtime's batched fast path (`KIT:gfx/gl_batch.cpp:344`). MSAA renderbuffers may be unavailable; the kit falls back to no MSAA (`KIT:gfx/canvas.cpp:58-78`). `glReadPixels` from an FBO is used once (connecting picture) and is checked for an all-black result (`PL:src/launcher/launcher_ps5.cpp:250-256`).
- Threading: the screen thread is pinned after the display opens so the graphics runtime's own threads keep the full CPU mask (`PL:src/launcher/launcher_ps5.cpp:517-521`).
- Evidence of console runs: launcher and its four tabs tested "on a PS5 with a 4K television" (`PL:CHANGELOG.md:227-230`) [MEASURED fw ?]; "the launcher starts" and 4K60/4K120 streams return to it on firmware 12.70 (`PL:docs/VALIDATION.md:572-575`) [MEASURED fw 12.70]. ProsperoSunshine's app was observed running on firmware 9.60 (its sandbox lacked `/data` there, `PS:app/README.md:144`) and its host on 13.00 and 10.20 (`PS:app/README.md:19`) [MEASURED fw 9.60 for app start; GL specifics not itemised].

### 3c. AGC presentation path (ProsperoLight video)

**What it is.** AGC is the PS5's native low-level GPU command interface (system modules `libSceAgc` and `libSceAgcDriver`). ProsperoLight uses it for exactly one job: draw one full-screen quad that samples the decoder's 4:2:0 output, convert it to RGB (or pass PQ through for HDR), optionally blend one small CPU-drawn overlay, and flip. All of it is in one file, `src/native_agc_present.cpp` (1,771 lines). There is no AGC header: every prototype, struct and register number is hand-declared in that file (PL:src/native_agc_present.cpp:90-115,213-238).

**Libraries and symbols.** Fifteen `sceAgc*` imports: `sceAgcInit`, `sceAgcCreateShader`, `sceAgcLinkShaders`, `sceAgcGetRegisterDefaults`, `sceAgcDcbSetCxRegistersIndirect`, `sceAgcDcbSetShRegistersIndirect`, `sceAgcDcbSetUcRegistersIndirect`, `sceAgcCbSetShRegisterRangeDirect`, `sceAgcDcbDrawIndexAuto`, `sceAgcDcbSetFlip`, `sceAgcCbReleaseMem`, `sceAgcSuspendPoint` from `libSceAgc`; `sceAgcDriverSubmitDcb`, `sceAgcDriverGetWaitRenderingPacketSizeInDwords`, `sceAgcDriverWaitUntilSafeForRendering` from `libSceAgcDriver` (PL:src/native_agc_present.cpp:213-238). ProsperoLight links `libSceAgc.so` from the ps5-opengl SDK and a generated `libSceAgcDriver` stub (PL:Makefile:92-93; PL:vendor/ps5/sdk/stubs/agc_driver_link_stub.c:11-13; PL:tools/build.sh:298-299). The payload SDK already has both stubs with all fifteen names (`SDK:target/lib/libSceAgc.so`, 202 `sceAgc*` exports; `SDK:target/lib/libSceAgcDriver.so`, 116 exports) but no header [ASSUMED: names checked in the stub binaries, not linked].

**Init.** `int32 sceAgcInit(uint32 version)` with version `8`, once per process (PL:src/native_agc_present.cpp:1267-1272; PL:docs/PYROWAVE.md:111). The ps5-opengl runtime performs the same initialisation when the launcher draws its first GL frame, so the launcher tells the presenter to skip it (`native_agc_note_initialized`, PL:src/launcher/launcher_ps5.cpp:871-872; PL:src/native_agc_present.hpp:100-103; PL:docs/ARCHITECTURE.md:97-99) [MEASURED fw 6.02, 12.70]. No AGC shutdown call exists in the code; only memory and VideoOut are released.

**How shaders are supplied: six precompiled binary blobs, no source.** They live in `assets/private/` and are embedded with `.incbin` (PL:src/native_agc_present.cpp:269-289):

| Blob | Bytes | Role |
| --- | --- | --- |
| `geometry.header.bin` / `geometry.text.bin` | 376 / 736 | vertex ("geometry") shader header and code |
| `pixel.header.bin` | 384 | pixel shader header, shared by both pixel variants |
| `pixel.text.linear-buffer.bin` | 2,304 | SDR pixel code: reads NV12 as two raw byte buffers |
| `pixel.text.p010-passthrough.bin` | 2,304 | HDR pixel code: samples two 16-bit textures, PQ passthrough |
| `netflix-video-resources.bin` | 2,816 | resource tables, vertex data, colour-conversion constants |

`assets/private/SHA256SUMS` pins them. **Provenance:** the only statements are the file name `netflix-video-resources.bin` and a code comment calling the quad "the recovered Netflix quad" (PL:src/native_agc_present.cpp:481-483); other comments speak of values "recovered and hardware-validated by the native texture probe" (PL:include/native_agc_output.hpp:19-21). `THIRD_PARTY_NOTICES.md` and the docs carry no licence or origin statement for these files (grep for the names finds only the source file). They are therefore compiled shader binaries taken from a commercial application. No shader compiler, shader source or shader-format description exists in either project or in the SDK. **These blobs must not be copied into Pulsar** (GPLv3, clean-room).

**Shader object handling.** `int32 sceAgcCreateShader(void **shader, void *header, void *code)` relocates the header in place, so one header copy serves one shader only; the HDR build needs a second copy of the pixel header for the SDR overlay shader (PL:docs/VALIDATION.md:272-276) [MEASURED fw ?]. `int32 sceAgcLinkShaders(void *cx_out, void *uc_out, void *reserved, void *vs, void *ps, uint32 primitive_type)` is called with primitive type `6` and writes 34 context registers and 3 "uc" registers (PL:src/native_agc_present.cpp:1314-1326,625-634). The code then reads undocumented fields of the returned shader object at fixed byte offsets (+8 resource layout, +24 / +32 register arrays, +91 / +92 counts) (PL:src/native_agc_present.cpp:318-332,614-623) [ASSUMED: shipping code; offsets are tied to AGC version 8].

**GPU-visible work memory.** One `0xd0000`-byte direct-memory block (type 12, protection `0x33`, alignment `0x4000`) holds everything: shader headers at `0x0000` / `0x1000`, pixel code `0x2000`, vertex code `0x3700`, link output `0x5000` / `0x6000`, per-frame register arrays `0x6800` / `0x7000`, constant buffers `0x7800`-`0x7a00`, a `0x4000`-byte command buffer at `0x8000`, the resource blob at `0xc000`, HDR overlay shader copies at `0xd000`-`0xf000`, the overlay surface at `0x10000`, GPU timestamps at `0xcf000` (PL:src/native_agc_present.cpp:50-58,75-84,492-499,1283-1311). Static parts are cache-flushed once; the per-frame range `0x6800`-`0xc000` is `clflush`ed before every submit (PL:src/native_agc_present.cpp:1337,714-717).

**Per-frame command stream** (PL:src/native_agc_present.cpp:464-729), in order: (1) `sceAgcDriverWaitUntilSafeForRendering` packet for the target buffer index; (2) one indirect context-register write: 16 render-target registers taken from `sceAgcGetRegisterDefaults()` and patched with the target address (`>> 8`, high bits separately), size and format (`0x28` SDR, `0x24` HDR), plus 15 viewport / scissor / blend registers, plus the link and shader registers; (3) uc and shader register writes; (4) vertex constant buffer and vertex table bound with an 8-word descriptor; (5) source planes bound with a 30-word descriptor at shader register `0x0c`; (6) `sceAgcDcbDrawIndexAuto(cmd, 4, 2)`, four vertices; (7) optional second draw for the overlay with constant-alpha blending; (8) a `sceAgcCbReleaseMem` packet that flushes the colour cache so scanout sees the tiles ("must not be substituted by the vsync flip"); (9) `sceAgcDcbSetFlip(cmd, video_handle, buffer_index, flip_mode, flip_arg)`; (10) `sceAgcDriverSubmitDcb({words, word_count, flag})` then `sceAgcSuspendPoint()`. All register numbers and descriptor words are bare hexadecimal constants [ASSUMED: shipping code; MEASURED as a whole by the stream tests below].

**How a decoded picture becomes a texture: zero-copy.** The presenter receives the decoder's own output pointer, its byte size, pitch, surface height and the visible size (PL:src/moonlight_stream.cpp:3209-3215; PL:docs/ARCHITECTURE.md:16-19; PL:docs/VALIDATION.md:278). Layout assumed: Y plane `pitch x surface_height` samples, UV plane directly after it with `pitch x ceil(surface_height / 2)` samples; one byte per sample for NV12, one 16-bit word for the 10-bit format; pitch must be even and at least the visible width (PL:src/native_agc_present.cpp:508-522). SDR: both planes are bound as raw linear **buffers** (address + byte length), and the pixel shader computes the sample address from visible width, visible height, pitch and pitch / 2 passed in its constant buffer, so the decoder surface needs no GPU tiling (PL:src/native_agc_present.cpp:386-414,584-589). HDR: the planes are bound as two **textures** with explicit `width - 1` / `height - 1` fields and different type words for the one-channel Y and two-channel UV plane (PL:src/native_agc_present.cpp:416-449). CPU-written surfaces (black frame, connecting picture, overlay) use the same path after a `clflush` (PL:src/native_agc_present.cpp:1623-1683). The decoder slot may not be reused until the flip that read it has completed (`native_agc_wait_source_idle`, PL:src/native_agc_present.cpp:967-972).

**Scaling and colour.** The quad is fitted to the viewport registers; with the TV-safe option the viewport shrinks by 64 x 36 pixels per side at 1080p scale (PL:src/native_agc_present.cpp:48-49,511-516,560-565). Filtering uses sampler word `0x09500000` (bilinear); `0x08000000` is nearest and must not be used for 1440p into a 4K target (PL:include/native_agc_output.hpp:19-22; PL:docs/VALIDATION.md:319-321) [MEASURED fw ?]. YUV range offset and scale live in the resource blob at `+0x500` / `+0x600` / `+0x700`; the blob ships with 10-bit values and is patched to 8-bit limited-range values for SDR (PL:src/native_agc_present.cpp:350-384). HDR: BT.2020 matrix constants, PQ samples passed through unchanged, HDR scanout format from 3a; an early build showed wrong Y/UV extents until the texture descriptors were fixed (PL:docs/VALIDATION.md:478) [MEASURED fw ?].

**Overlay (HUD and stream keyboard).** Not a UI toolkit: the CPU rasterises an 8x8 bitmap font (`src/native_hud_font.inc`, 48 lines of glyph bytes) into a small NV12 surface inside the work memory (HUD 832x220, keyboard 1120x400, neutral chroma), and the second draw blends it with constant alpha 0.5 / 0.82, integer-scaled by `output_width / 1920` (PL:include/stream_overlay.hpp:14-32,126-137; PL:src/native_agc_present.cpp:661-696,1436-1440,1470-1482). The HUD is refreshed every sixth frame and only after the previous flip that read it completed (PL:src/native_agc_present.cpp:1505-1519).

**Buffer pool and flip.** Two scanout buffers, index = frame number & 1: 1920x1080 at `0x0a00000` bytes each for streams up to 1080p, 3840x2160 at `0x2000000` bytes each above that (1440p is GPU-scaled into the 4K target, 2160p is 1:1) (PL:include/native_agc_output.hpp:24-31; PL:docs/ARCHITECTURE.md:29-39) [MEASURED fw 6.02, 12.70]. The flip is issued by the GPU command `sceAgcDcbSetFlip`, not by `sceVideoOutSubmitFlip`; its `flip_arg` is `0x4444 + (frame_number << 8)`, and the frame counts as shown when `sceVideoOutGetFlipStatus` word 3 reaches that value (PL:src/native_agc_present.cpp:707,1425,898-899). `sceVideoOutSubmitFlip` is used only to repeat the last buffer during idle periods under VRR (PL:src/native_agc_present.cpp:1011-1040).

**Pacing.** At most one submission is outstanding; the next frame first retires the previous one (PL:src/native_agc_present.cpp:1445-1449). Completion wait: flip event (2 ms) alternating with a 500 us sleep, budget 100 ms above 60 fps and 500 ms otherwise; no vblank waits (PL:src/native_agc_present.cpp:875-947). Flip mode 1 (vsync) by default; mode 2 (immediate) is optional and falls back to vsync for the rest of the process if a flip is rejected or never reported (PL:src/native_agc_present.cpp:974-986,1530-1545). Flip rate 0. VRR and 120 Hz handling is the VideoOut part in 3a. The decode worker and the presentation worker are separate threads; decoding never waits for a flip (PL:docs/PERFORMANCE_ROUND_4.md:25-29).

**Teardown order** (PL:src/native_agc_present.cpp:1690-1771): retire the outstanding frame (abort teardown if that fails, memory still owned by the GPU) -> wait while flips are pending (up to 120 vblanks) -> `sceVideoOutUnregisterBuffers(set 0)` -> `sceVideoOutConfigureOutput(request 1)` + two vblanks -> delete flip event and equeue -> `sceVideoOutClose` -> unmap and release the framebuffer pool -> unmap and release the work memory. The launcher's GL display is opened again only afterwards (PL:docs/ARCHITECTURE.md:89-97).

**Measured results.** 600 of 600 frames at 119.87-119.88 fps into 3840x2160 at 119.88 Hz with clean teardown, on firmware 6.02 and 12.70 (PL:docs/VALIDATION.md:525-544; PL:docs/PERFORMANCE_ROUND_3.md:159-161). 89.99 fps and 119.85 fps in 18-second presenter-only runs (PL:docs/VALIDATION.md:491-497) [MEASURED fw ?]. 1080p, 1440p and 2160p HEVC streams displayed with HUD (PL:docs/VALIDATION.md:308-329) [MEASURED fw ?]. HDR10 picture accepted by the operator (PL:docs/VALIDATION.md:272-278) [MEASURED fw ?]. Live 4K120 HEVC: mean decoder call 6.9 ms of an 8.34 ms frame, i.e. the decoder, not AGC, is the bottleneck (PL:docs/PERFORMANCE_ROUND_3.md:123-139; firmware stated in PL:docs/PERFORMANCE_ROUND_2.md:172) [MEASURED fw 6.02]. Per-stage AGC timings (`prepare`, `cache_flush`, `submit`, optional GPU timestamps at a 99.79 MHz GPU clock) are instrumented but no measured values are published (PL:src/native_agc_present.hpp:14-21; PL:src/native_agc_present.cpp:75-77; PL:docs/PERFORMANCE_ROUND_3.md:83-85); the numbers in `Makefile:320` are synthetic test fixtures.

**File map.**

| File | Lines | Role |
| --- | --- | --- |
| `src/native_agc_present.cpp` | 1,771 | declarations, blob embedding, per-frame command stream, flip wait, VideoOut mode, init, teardown |
| `src/native_agc_present.hpp` | 115 | C-style API: present NV12 / Main10 / blank / still, finish, shutdown, vsync / VRR / HUD switches |
| `include/native_agc_output.hpp`, `include/ps5_videoout_formats.h` | 31, 23 | output geometry and pool size; sampler word; scanout formats; `attribute3` bits |
| `include/stream_overlay.hpp`, `src/native_hud_font.inc` | 284, 48 | CPU rasteriser for HUD and keyboard into an NV12 surface; font bytes |
| `src/connecting_plate.cpp`, `include/connecting_plate.hpp` | 316, 90 | CPU conversion of a launcher RGBA screenshot into a 3840x2176 4:2:0 "plate" (SDR or PQ) |
| `include/frame_pacing.hpp`, `frame_cadence.hpp`, `ps5_pacing_feedback.hpp`, `ps5_vrr_timeline.hpp`, `scanout_trace.hpp`, `presentation_preferences.hpp` | 822, 61, 252, 104, 84, 76 | console-free pacing policy and traces, tested on a PC |
| `assets/private/*.bin` + `SHA256SUMS` | 6 blobs | precompiled shaders and resources (do not reuse) |
| `vendor/ps5/sdk/stubs/agc_driver_link_stub.c`, `videoout_link_stub.c` | 19, 184 | link-only import descriptions |
| `src/moonlight_stream.cpp` | lines 3209-3215, 3237-3240, 5225-5227, 5948-5949 | call sites: present, finish, policy, shutdown |

**Effort judgement for a clean-room minimum (one textured quad from NV12).** The call sequence is small (about 300 lines once it works) and the facts above are enough to write it, *except* for the shaders. Without the blobs there is nothing to feed `sceAgcCreateShader`: the binary shader format, the resource-table format and a compiler are all missing, and the register numbers, descriptor words (`0x31016fac`, `0x00700000`, `0x90000204`, `0x9000022c`, `0x0004dfac`) and shader-object offsets are only meaningful together with those exact blobs. Writing a native AGC presenter from scratch therefore means first reverse-engineering or building a shader toolchain: weeks of work with a console in the loop, high risk, and each failure mode is a black screen or a GPU fault. Biggest unknowns: (1) a legitimate shader source and compiler; (2) whether the offsets and register defaults hold on firmware other than 6.02 / 12.x; (3) the meaning of the cache-flush and wait packets, which are copied verbatim from a working probe; (4) whether `sceAgcInit` may be called by a title that never loads the GL runtime (ProsperoLight's presenter does call it itself in the presenter-only self-test builds, which run before any launcher or GL frame, PL:src/main.cpp:151-240,373, and those builds ran on hardware, PL:docs/VALIDATION.md:491-497, so this is likely fine). Recommendation for Pulsar: do not start here. Use the software framebuffer of 3a for bring-up and UI, and evaluate the OpenGL path of 3b (a GLSL shader compiled by the ps5-opengl runtime) for GPU colour conversion; treat native AGC as a later optimisation only if GL cannot import or sample the decoder surface without a copy.

## 4. Video decode (sceVideodec2*)

Only ProsperoLight uses the hardware decoder. ProsperoSunshine contains no VideoDec2 code or notes (repository-wide search, no hits), and the payload SDK ships neither a header nor a link stub for it: `SDK:target/lib/` holds 51 stubs, of which only `libSceVideoOut.so`, `libSceAgc.so`, `libSceAgcDriver.so` and `libSceSysmodule.so` are relevant here; `SDK:target/include/` has no videodec header. Every prototype and struct below is therefore ProsperoLight's own declaration (field names are the project's labels, not Sony's). They are tagged MEASURED where the shipping code path ran on a console: the 17-run hardware matrix (`PL:docs/VIDEODEC2_VALIDATION.md:9-30`, real PS5, firmware not stated), the 4K60/4K120 HEVC check on firmware 12.70 (`PL:docs/VALIDATION.md:572-575`) and the 4K120 sessions on firmware 6.02 (`PL:CHANGELOG.md:371-380`).

### 4.1 Module loading and symbol binding
- Load the decoder with `int sceSysmoduleLoadModule(uint32_t id)`, id **207** (decimal, 0xCF). The same early step also loads keyboard 0x0106 and mouse 0x00A9 (`PL:include/native_modules.hpp:11-13`, `PL:src/native_modules.cpp:9,24-34`). Result 0 means loaded; `0x80020063` was seen as a load failure (`PL:docs/TROUBLESHOOTING.md:312-313`). [MEASURED fw ?]
- Required order in `main`: (1) load module 207, (2) run a decoder warm-up, (3) only then touch anything that changes the process's filesystem view (`PL:src/main.cpp:271-278`). The warm-up calls `sceVideodec2QueryComputeMemoryInfo` once and `sceVideodec2QueryDecoderMemoryInfo` for H.264 2160p, HEVC 2160p and HEVC Main10 2160p (`PL:src/moonlight_stream.cpp:528-555`). Reason: VideoDec2 loads its core (`VdecCore`) and per-codec libraries lazily on first use, after the sysmodule load (`PL:src/native_modules.cpp:28-30`). [ASSUMED: shipping code; the lazy-load statement is a source comment]
- The module is loaded once per process and never unloaded; a stream only checks the stored result and aborts with a local error if it is non-zero (`PL:src/moonlight_stream.cpp:5260-5270`, `:5967`). [ASSUMED: shipping code]
- Symbols are bound at link time, not with `dlsym`. The build compiles a C file with ten dummy functions into a shared object whose soname is `libSceVideodec2.prx`, links the title against it, and passes it as `--stub` to the project's module writer, which emits ordinary system imports (`PL:vendor/ps5/sdk/stubs/videodec2_link_stub.c:6-7,12-81`, `PL:tools/build.sh:279-292,295,301-302,340-343`, `PL:docs/ARCHITECTURE.md:101-104`). The stub bodies are never shipped. [MEASURED fw ?: the resulting title runs]
- Exported symbols used: `sceVideodec2QueryComputeMemoryInfo`, `sceVideodec2AllocateComputeQueue`, `sceVideodec2ReleaseComputeQueue`, `sceVideodec2QueryDecoderMemoryInfo`, `sceVideodec2CreateDecoder`, `sceVideodec2DeleteDecoder`, `sceVideodec2Reset`, `sceVideodec2Decode`, `sceVideodec2Flush`. `sceVideodec2MapDirectMemory` is declared (with a 0x20-byte struct: size, allocation_size, address, direct_start) and stubbed but never called (`PL:src/moonlight_stream.cpp:250-256,521`). No picture-info getter (`GetAvcPictureInfo`/`GetHevcPictureInfo`-style) is declared or used anywhere; the project takes stream facts from its own SPS parser instead. [ASSUMED for the unused call]

### 4.2 Calls
All calls return `int32_t`, 0 on success, a negative `0x811dxxxx` value on failure (`PL:src/moonlight_stream.cpp:511-525`). Handles (`queue`, `decoder`) are opaque `void *`. [MEASURED fw ?]

| Call | Arguments in order | Notes |
|---|---|---|
| `sceVideodec2QueryComputeMemoryInfo` | `ComputeMemory *out` | Set `size` first; returns the CPU+GPU-shared byte count the queue needs (`:5272-5273`). |
| `sceVideodec2AllocateComputeQueue` | `const ComputeConfig *`, `const ComputeMemory *`, `void **queue` | One queue per stream; pipe 0, queue 0 (`:5282-5291`). |
| `sceVideodec2ReleaseComputeQueue` | `void *queue` | After the decoder is deleted (`:5964-5966`). |
| `sceVideodec2QueryDecoderMemoryInfo` | `const DecoderConfig *`, `DecoderMemory *out` | Fills the three sizes, `max_frame_size`, `frame_alignment`. Also used as a cheap "would this configuration be accepted" probe (`:1720-1722`, `:2396-2399`). |
| `sceVideodec2CreateDecoder` | `const DecoderConfig *`, `const DecoderMemory *` (sizes plus the three pointers filled by the caller), `void **decoder` | (`:1792`) |
| `sceVideodec2Reset` | `void *decoder` | Called once right after creation and before the next IDR after any error (`:2162-2163`, `:2599-2613`). |
| `sceVideodec2Decode` | `void *decoder`, `Input *`, `Frame *`, `Output *` | One access unit in, at most one picture out (`:2761-2771`). |
| `sceVideodec2Flush` | `void *decoder`, `Frame *`, `Output *` | Returns one pending picture per call (`:2827-2852`, `:2937-2942`). |
| `sceVideodec2DeleteDecoder` | `void *decoder` | Only after the GPU has stopped reading every output surface (`:2010-2039`, `:5947-5953`). |

### 4.3 Struct layouts (x86-64 natural alignment; offsets derived from `PL:src/moonlight_stream.cpp:213-281`)
Every struct starts with a `uint64_t size` that the caller sets to `sizeof` of its own struct. Zero the struct first. [MEASURED fw ? as a working ABI; the real structs may be longer and the library may accept a shorter `size`]

**DecoderConfig, 0x48 bytes**

| Off | Type | Field | Value used |
|---|---|---|---|
| 0x00 | u64 | size | 0x48 |
| 0x08 | u32 | resource_type | 1 (`:5301`) |
| 0x0C | u32 | codec_type | H.264 = 1, HEVC = 0x000EE049 (`:304-322`) |
| 0x10 | u32 | profile | H.264: `profile_idc` (100; 66/77 also accepted by the planner). HEVC: 1 = Main, 2 = Main10 (`:2084-2085`) |
| 0x14 | u32 | max_level | H.264 `level_idc` (51, 52, 60); HEVC `general_level_idc` (123 = 4.1, 150 = 5.0, 153 = 5.1, 156 = 5.2) (`:342-359`) |
| 0x18 | i32 | max_width | Coded width from the SPS: 1920 / 2560 / 3840 (`:2080`) |
| 0x1C | i32 | max_height | Coded height from the SPS: 1088 / 1440 / 2176 (`:2081`) |
| 0x20 | i32 | max_dpb_frames | See 4.8. Observed accepted values: 2, 3, 4, 6, 7 |
| 0x24 | u32 | pipeline_depth | 1 (default "Classic") up to 3 (`PL:include/moonlight_tuning.hpp:15-16,26`) |
| 0x28 | u64 | compute_queue | The queue handle cast to integer (`:5309`) |
| 0x30 | u64 | cpu_affinity | Logical-CPU bit mask for the decoder's own worker threads; default 0x3F (`PL:include/moonlight_pipeline.hpp:15-22`) |
| 0x38 | i32 | cpu_priority | 700; the project allows 700..767 (`PL:include/moonlight_tuning.hpp:18-19,27`) |
| 0x3C | u32 | optimize_progressive | 1 (`:5311`) |
| 0x40 | u32 | check_memory_type | 0 |
| 0x44 | u32 | reserved | 0 |

- **DecoderMemory, 0x48 bytes**: 0x00 u64 size; 0x08 u64 cpu_size; 0x10 ptr cpu; 0x18 u64 gpu_size; 0x20 ptr gpu; 0x28 u64 cpu_gpu_size; 0x30 ptr cpu_gpu; 0x38 u64 max_frame_size; 0x40 u32 frame_alignment; 0x44 u32 reserved.
- **ComputeConfig, 0x10 bytes**: 0x00 u64 size; 0x08 u16 pipe_id (0); 0x0A u16 queue_id (0); 0x0C u8 check_memory_type (0); 0x0D u8 reserved; 0x0E u16 reserved.
- **ComputeMemory, 0x18 bytes**: 0x00 u64 size; 0x08 u64 cpu_gpu_size; 0x10 ptr cpu_gpu.
- **Input, 0x30 bytes**: 0x00 u64 size; 0x08 ptr au; 0x10 u64 au_size; 0x18 u64 pts (the project passes microseconds); 0x20 u64 dts (set to `UINT64_MAX` = "none"); 0x28 u64 attached (left 0) (`:2761-2765`).
- **Frame (caller-supplied output buffer), 0x20 bytes**: 0x00 u64 size; 0x08 ptr buffer; 0x10 u64 buffer_size; 0x18 u32 accepted (written by the decoder: non-zero means the decoder kept this buffer); 0x1C u32 reserved (`:1908-1910`, `:1938-1943`).
- **Output, 0x38 bytes**: 0x00 u64 size; 0x08 u8 valid; 0x09 u8 error; 0x0A u8 picture_count; 0x0B u8 pad; 0x0C u32 codec (echoes `codec_type`); 0x10 u32 width; 0x14 u32 pitch (samples per row); 0x18 u32 height; 0x1C u32 reserved; 0x20 ptr buffer; 0x28 u64 buffer_size; 0x30 u32 frame_format (never read by the project); 0x34 u32 pitch_bytes.

### 4.4 Memory: who allocates what
The caller allocates everything; the decoder allocates nothing itself. Round every size up to 16 KiB (`PL:src/moonlight_stream.cpp:1382-1385`). Direct memory comes from `sceKernelAllocateDirectMemory(0, sceKernelGetDirectMemorySize(), size, 0x4000, 12, &start)` followed by `sceKernelMapDirectMemory(&addr, size, prot, 0, start, 0x4000)`; memory type is **12** (`:1437-1444`, `:5237`). Release with `sceKernelMunmap` then `sceKernelReleaseDirectMemory` (`:1446-1452`). [MEASURED fw ?]

| Block | Size source | Kind and protection | Citation |
|---|---|---|---|
| Compute queue memory | `ComputeMemory.cpu_gpu_size` | Direct, prot 0x33 (CPU read+write, GPU read+write) | `:5274,5282-5286` |
| Decoder CPU workspace | `DecoderMemory.cpu_size` | Flexible memory: `sceKernelMapNamedFlexibleMemory(&ptr, size, 0x03, 0, name)` | `:1745-1749` |
| Decoder GPU workspace (this holds the DPB) | `gpu_size` | Direct, prot 0x32 (CPU write, GPU read+write) | `:1775-1780` |
| Decoder shared workspace | `cpu_gpu_size` (may be 0, then skipped) | Direct, prot 0x33 | `:1776-1785` |
| Input slots | 5 slots of 0x800000 bytes (8 MiB each) | Direct, prot 0x32 | `:71-74`, `:2153,2157-2158` |
| Output frame slots | 7 slots of `align16k(max_frame_size)` | Direct, prot 0x32 | `:2152,2154,2160-2161` |

Write the rounded `gpu_size` and `cpu_gpu_size` back into the struct before `CreateDecoder` (`:1777-1779`). The project rejects any query result above 1 GiB per workspace or 64 MiB per frame as a sanity bound (`:1737-1741`).

Measured sizes at depth 1 (`PL:docs/VIDEODEC2_VALIDATION.json:300,684,817,1073,1329,1713`, `lifecycle.counters`) [MEASURED fw ?]:

| Stream | max_dpb_frames | CPU | GPU | Shared | One frame slot |
|---|---|---|---|---|---|
| H.264 1080p | 2 | 16.8 MB | 21.5 MB | 12.2 MB | 3.36 MB |
| HEVC 1080p | 3 | 21.4 MB | 25.9 MB | 27.0 MB | 3.36 MB |
| HEVC 1080p | 7 | 23.3 MB | 52.6 MB | 27.0 MB | 3.36 MB |
| H.264 2160p | 2 | 35.8 MB | 80.5 MB | 43.7 MB | 12.45 MB |
| HEVC 2160p | 3 | 35.5 MB | 96.8 MB | 80.1 MB | 12.55 MB |
| HEVC Main10 2160p | 3 | 35.5 MB | 192.9 MB | 92.6 MB | 25.08 MB |

Mainly the GPU workspace grows with `max_dpb_frames` (about 6.7 MB per extra 1080p picture; the CPU workspace grew by 1.9 MB from 3 to 7). Decoder creation including the wait for the first SPS took about 0.32 s; deleting and re-creating a 1080p decoder took 35 to 39 ms (`PL:docs/VIDEODEC2_VALIDATION.json:684`, `PL:docs/VIDEODEC2_REVIEW_VALIDATION.md:168`). [MEASURED fw ?]

CPU access to decoded pixels: the project never reads them. The output pointer goes unchanged to AGC as a texture address ("zero copy", `PL:docs/ARCHITECTURE.md:16-19`, `PL:docs/VALIDATION.md:278`). Two facts suggest the CPU can read them anyway: the project reads back its own input slots, which use the same 0x32 mapping, to count slices (`:2746-2750`), and it fills NV12 surfaces in 0x32 memory with `memset` for its blank and connecting screens (`:1619-1620`, `PL:src/native_agc_present.cpp:1642-1655`). Whether decoder-written frame memory reads back correctly through the CPU mapping (cache coherence) is [ASSUMED]; map the frame pool with 0x33 if a CPU copy is planned.

### 4.5 Input expectations
- Annex-B byte stream with start codes; the project's parsers accept 3- and 4-byte start codes (`PL:include/video_stream_requirements.hpp:662-678`). The bytes moonlight-common-c delivers for one frame are concatenated unmodified into one input slot. [MEASURED fw ?]
- Exactly one whole access unit per `Decode` call, all slices included. Eight slices per frame are requested from the host and were observed in every session (`PL:include/moonlight_tuning.hpp:11-12`, `PL:src/moonlight_stream.cpp:3578-3579`, `PL:docs/PERFORMANCE_ROUND_4.md:44-45`). Single-slice streams also decode, more slowly (4.11). [MEASURED fw 6.02 and fw ?]
- Parameter sets travel in-band inside the IDR access unit (SPS+PPS for H.264; VPS+SPS+PPS for HEVC, passed through as received). The project's rule: a new, re-created or reset decoder must receive an access unit that contains the SPS, the matching PPS and a real IDR slice (H.264 NAL type 5, HEVC types 19/20; CRA/BLA are not accepted as a restart point). It never replays cached parameter NALs (`PL:src/moonlight_stream.cpp:2206-2208`, `PL:docs/VIDEODEC2_REVIEW_VALIDATION.md:21-26,54-55`). Whether the decoder would accept parameter sets sent once in a separate call is not tested. [ASSUMED: policy, not a measured decoder limit]
- Parameter sets that announce a different configuration than the running decoder are withheld from the input copy until an IDR activates them (`:2451-2475`, `:2729-2733`). [ASSUMED: shipping code]
- Maximum access-unit size is the caller's input-slot size (8 MiB here); larger units are refused before the call (`:2557-2558`, `:2645-2647`). The input buffer must stay untouched until the decoder has finished with that unit; with depth N the project rotates through N+2 slots (`:136-140`, `:2714-2717`). [ASSUMED: shipping code]
- `pts` is passed in but the Output struct as declared has no timestamp. The project keeps its own FIFO of submitted units and pairs each valid output with the oldest entry, which is only correct without reordering (`:1944-1950`, `:2812-2825`). `attached` is unused. AUD and SEI NALs are not treated specially by the project; nothing in the sources says they are rejected. [ASSUMED]

### 4.6 Output picture
- The decoder writes the picture into the caller's `Frame.buffer` and reports the same address in `Output.buffer`. With depth above 1 it may instead keep the offered buffer (`accepted` set) and return a buffer offered with an earlier unit (`PL:src/moonlight_stream.cpp:1908-1943`). [MEASURED fw ?]
- Layout: semi-planar 4:2:0. Luma plane at offset 0, `pitch x height` samples; interleaved CbCr plane directly after it at byte offset `pitch x height x bytes_per_sample`, `pitch x ceil(height/2)` samples (`PL:src/native_agc_present.cpp:508-510,518-520`). 8-bit streams: one byte per sample (NV12). Main10: two bytes per sample, and `pitch_bytes == pitch x 2` (`:1934-1936`). The project's own Main10 blank frame uses 10-bit code values in the low bits (black 64, neutral chroma 512), which implies the decoder output is low-bit-aligned 10-in-16 rather than the high-bit-aligned P010 convention (`PL:src/native_agc_present.cpp:1629-1648`). [MEASURED fw ? for NV12 and Main10 display; the bit alignment is inferred, ASSUMED]
- Reported geometry per mode (`width`, `height`, `pitch`), enforced as an equality check on every picture (`:303-323`, `:1928-1933`) [MEASURED fw ?]:

| Stream | width x height | pitch (samples) | Visible |
|---|---|---|---|
| H.264 / HEVC Main 1080p | 1920 x 1088 | **2048** | 1920 x 1080 |
| HEVC Main10 1080p | 1920 x 1088 | 1920 | 1920 x 1080 |
| All 1440p | 2560 x 1440 | 2560 | 2560 x 1440 |
| All 2160p | 3840 x 2160 or 3840 x 2176 (both accepted) | 3840 | 3840 x 2160 |

- No crop rectangle, bit depth, colour description or field flags are read from the Output struct. Crop comes from the SPS and must equal the negotiated visible size, otherwise the stream is refused (`:2385-2390`). Interlaced streams are refused by the planner (`PL:include/video_stream_requirements.hpp:727`). [ASSUMED: shipping code]
- Status flags: `valid` = a picture was returned; `error` = decode error for this call (treated like a failed call); `picture_count` must be 1 (`:1919-1933`, `:2797-2801`). [MEASURED fw ?]
- Buffer reuse rule: a frame slot may be offered again only after the presenter has seen a completed flip for it, and the most recent output is never re-offered before a newer output exists (`PL:include/moonlight_pipeline.hpp:111-113,128-139`, `PL:docs/VALIDATION.md:493-495`). [MEASURED fw ?]

### 4.7 Decode and Flush behaviour by pipeline depth
- Depth 1 (default): `Decode` blocks for the whole decode. If it returns `valid == 0`, call `Flush` at once with the same Frame struct; the picture arrives there in microseconds (`PL:src/moonlight_stream.cpp:2827-2852`; mean decode-call and picture-ready times differ by under 10 µs in `PL:docs/VIDEODEC2_VALIDATION.json:6,300`). [MEASURED fw ?]
- Depth 3: `Decode` returns in about 0.1 ms without a picture and the following `Flush` blocks until it is ready. Up to `depth` pictures may be in flight (`PL:docs/PERFORMANCE_ROUND_4.md:84-86`). [MEASURED fw ?]
- Once a multi-picture drain has started, a `Decode` issued between two `Flush` calls is refused within 10 µs; finish the drain first (`PL:docs/PERFORMANCE_ROUND_4.md:87-93`, `PL:src/moonlight_stream.cpp:2937-2942`). [MEASURED fw ?] Depth above 1 showed no throughput gain and is hidden in the released app (`PL:docs/PERFORMANCE_ROUND_4.md:94-99`, `PL:CHANGELOG.md:63`). Use depth 1.

### 4.8 DPB sizing, levels and validated modes
- `max_dpb_frames` is a hard capacity. A stream that needs more pictures than configured creates fine but fails every decode: Punktfunk's five-reference stream showed no picture with four and works with six (`PL:CHANGELOG.md:9`, `PL:src/moonlight_stream.cpp:133-134`), and a contributor's VAAPI log shows creation success followed by repeated `811d0302` and zero pictures (`PL:docs/design/VIDEODEC2_LIFECYCLE.md:97-101`). [MEASURED fw ? / contributor-reported]
- Current rule: capacity = stream requirement + 1, where the "+1" for the current picture is an explicit unproven assumption (`PL:docs/design/VIDEODEC2_LIFECYCLE.md:19-26`). Requirement = max(references, buffering, reorder) (`PL:include/video_stream_requirements.hpp:736-739`). H.264: references = `max_num_ref_frames`; buffering = `max_dec_frame_buffering` from the VUI when present, else the level bound `min(16, MaxDpbMbs / (width_mbs x height_mbs))` (`:290,308-311,350-351`). HEVC: buffering = largest `sps_max_dec_pic_buffering_minus1 + 1`; level bound 6/8/12/16 from MaxLumaPs (`:596-603,606-647`). Ceiling 17. Level limits passed to the planner: H.264 up to 6.0, HEVC up to 5.2 (`PL:src/moonlight_stream.cpp:2369-2374`).
- Observed with NVENC hosts: H.264 needs 1, capacity 2; HEVC needs 2, capacity 3; capacity 7 after the recovery path; older releases used fixed 4 or 6 (`PL:docs/VIDEODEC2_VALIDATION.json:300,684,817`, `PL:docs/PERFORMANCE_ROUND_4.md:110`). Capacities 9, 10 and 17 are planned by the parser tests but never accepted on hardware (`PL:docs/VIDEODEC2_REVIEW_VALIDATION.md:129-133`). [MEASURED fw ? for 2, 3, 6, 7]
- Validated on a console, each completing a 30 to 40 s run at full frame rate (`PL:docs/VIDEODEC2_VALIDATION.md:15-30`): H.264 1080p60, 1440p60, 2160p60; HEVC 1080p60, 1440p60, 2160p60, 2160p120; HEVC Main10 2160p60 and 2160p120. HEVC 4K60 and 4K120 also on firmware 12.70 (`PL:docs/VALIDATION.md:572-575`), HEVC 4K120 on 6.02 (`PL:CHANGELOG.md:371-373`). Not validated: Intel QSV/VAAPI encoders (QSV H.264 4K exceeded the 60 FPS decode budget, `PL:docs/design/INTEL_STREAM_LIFECYCLE_FIX.md:109-114`), software x264 at 4K, live resolution changes.
- No reordering support in the plumbing: outputs are paired FIFO with inputs, which assumes a stream without B-frames (true for the GameStream hosts tested). Reference-frame invalidation is compiled out by default (`PL:src/moonlight_stream.cpp:125-128,3580-3583`); the decoder's behaviour with RFI streams is unmeasured. [ASSUMED]

### 4.9 Error codes and recovery
| Value | Where seen | Meaning as used by the project |
|---|---|---|
| `0x80020063` | `sceSysmoduleLoadModule(207)` | Module load failure (`PL:docs/TROUBLESHOOTING.md:312-313`) [MEASURED fw ?] |
| `0x811d0111` | first `QueryComputeMemoryInfo` | Seen on firmware 13.60 once the process had left the title sandbox (`PL:docs/TROUBLESHOOTING.md:317-319`) [MEASURED fw 13.60] |
| `0x811d0302` | `Decode` / `Flush` | DPB capacity exceeded; a source comment calls the symptom "OVERSIZE_DECODE" (`PL:src/moonlight_stream.cpp:133-134,2511`) [contributor log; the name mapping is ASSUMED] |
| `Output.error != 0` with return 0 | `Decode` / `Flush` | Corrupt or undecodable unit (`:2797-2801`) |

Recovery policy (`PL:src/moonlight_stream.cpp:2500-2525,2589-2615`, `PL:include/video_decoder_lifecycle.hpp:52-53`):

1. Any failed call or error flag: drop the unit, ask the sender for an IDR, mark the decoder "needs reset". [MEASURED fw ? via the synthetic-fault runs]
2. Discard every unit until an IDR arrives. Before submitting that IDR call `sceVideodec2Reset`, then treat every frame buffer the decoder held as free again.
3. After `0x811d0302`: delete the decoder, re-create it with the level-standard DPB bound + 1, then wait for an IDR with fresh parameter sets (`:2477-2498`). Never retry the same capacity.
4. Budgets: at most 2 re-creations per stream, at most 8 consecutive corrupt-unit recoveries (reset by one good picture), 10 s to obtain usable parameter sets or an IDR; beyond that the stream fails (`PL:docs/design/VIDEODEC2_LIFECYCLE.md:28-34`).
5. Changed SPS with the same coded size, profile, level and DPB: `Reset` at the IDR, no reallocation. Changed size, profile, level or DPB: delete and re-create. Changed visible size: refused (`PL:docs/VIDEODEC2_REVIEW_VALIDATION.md:28-35`, `PL:docs/design/VIDEODEC2_LIFECYCLE.md:83-85`). Codec change is not possible within a stream. [ASSUMED: shipping code, mock-tested only]
6. Replacement order is mandatory: stop and join the presenter, wait until the GPU has finished its last read (`native_agc_finish_frame`), `DeleteDecoder`, then free memory. If the wait or the delete fails, keep the memory mapped and require an app restart (`:2010-2058`, `:5947-5975`). [MEASURED fw ?: recovery run, 39.4 ms]

### 4.10 HEVC Main10 and HDR
Main10 is selected with `profile = 2`; the SPS must say 10-bit 4:2:0 or the stream is refused (`PL:include/video_stream_requirements.hpp:727-733`). H.264 is 8-bit only; 4:4:4 is refused on the VideoDec2 path (`PL:include/video_stream_requirements.hpp:727`). HDR10 at 1080p was confirmed visually by an operator, 2160p60/120 Main10 passed the matrix (`PL:docs/VALIDATION.md:272-278`, `PL:docs/VIDEODEC2_VALIDATION.md:27-28`). [MEASURED fw ?] The decoder does not hand colour metadata to the app. The session is negotiated as Rec.2020 limited range; a unit not marked Rec.2020 ends the stream (`PL:src/moonlight_stream.cpp:2616-2644,5372-5374`). Static HDR metadata from the host (mastering luminance, MaxCLL/MaxFALL) is only logged on the native path; presentation selects an HDR VideoOut pixel format and a pass-through shader (`:4818-4839`, `PL:src/native_agc_present.cpp:288,1390`). [ASSUMED: shipping code]

### 4.11 Threads and measured timings
- One dedicated decode thread owns every decoder call (create, reset, decode, flush, delete). It blocks on the network frame queue, copies the unit, calls `Decode` (+ `Flush`), and publishes the picture to a "newest wins" mailbox read by a separate presentation thread (`PL:src/moonlight_stream.cpp:3065-3106,1863-1889`, `PL:docs/PERFORMANCE_ROUND_4.md:25-27`). [MEASURED fw ?]
- `cpu_affinity` 0x3F = logical CPUs 0-5 = three physical cores for the decoder's internal workers. A title owns logical CPUs 0-12 (mask 0x1FFF). Widening the mask to 0x3FF (five cores) did not speed decoding. Keep app threads off the decoder's CPUs: receive thread on the lowest free CPU, decode thread on the highest (it mostly sleeps inside `Decode`), presenter on the next (`PL:include/moonlight_pipeline.hpp:15-22,53-76`, `PL:docs/PERFORMANCE_ROUND_4.md:57-67`). [MEASURED fw ?]
- Decode-call time, depth 1, NVENC, low-motion content at about 1 Mbps (floor cost), mean / p99 / max in ms (`PL:docs/VIDEODEC2_VALIDATION.json:300,817,945,1073,1329,1457,1585,1713`) [MEASURED fw ?]:

| Stream | mean | p99 | max |
|---|---|---|---|
| HEVC 1080p60 | 1.70 | 1.76 | 3.0 |
| H.264 1080p60 | 1.82 | 1.94 | 6.4 |
| H.264 1440p60 (7.9 Mbps) | 3.19 | 4.64 | 8.8 |
| H.264 2160p60 | 4.36 | 4.56 | 13.7 |
| HEVC 2160p60 / 2160p120 | 3.86 / 3.55 | 4.17 / 3.70 | 6.0 / 5.2 |
| HEVC Main10 2160p60 / 2160p120 | 3.74 / 3.75 | 3.86 / 3.90 | 6.6 / 5.7 |

- Cost model for 4K HEVC: about 4.0 ms + 44 µs per KB of access unit with 8 slices, 4.5 ms + 64 µs/KB with 4 slices, 6.0 ms + 256 µs/KB with 1 slice (`PL:docs/PERFORMANCE_ROUND_4.md:55-64`). Resulting ceilings at 4K HEVC: about 80 Mbps smooth at 120 FPS (freezes above 100), about 115 Mbps at 60/90 FPS; H.264 4K is decode-limited above 60 FPS (`PL:docs/PERFORMANCE_GUIDE.md:24-36`, `PL:CHANGELOG.md:261-265`). The decoder, not the network, is the bitrate limit. [MEASURED fw ?, one console, one NVENC host]
- 4K120 HEVC at 80 Mbps on firmware 6.02: mean decode call 6.9 ms, p99 below 9.5 ms against an 8.34 ms frame period (`PL:CHANGELOG.md:371-380`). [MEASURED fw 6.02]

### 4.12 Access rights
The decoder works from an ordinary homebrew title inside its sandbox; no extra privilege step is described. The one reported restriction: after the process's root/jail was changed by an elevation helper (to reach `/data`), VideoDec2 failed at its first compute query with `0x811d0111` on firmware 13.60, because the lazy load of its core and codec libraries no longer resolved (`PL:docs/TROUBLESHOOTING.md:312-319`, `PL:src/native_modules.cpp:28-30`; history: commit `2891cdd` "Preserve the title jail for lazy VideoDec2 library loads"). Mitigations used: load module 207 and run the warm-up queries before any elevation, keep the module for the process lifetime, and use an elevation method that grants filesystem rights without leaving the title jail. [MEASURED fw 13.60 for the failure; the mitigation is ASSUMED sufficient]

### 4.13 Minimal correct decoder loop for Pulsar (whole Annex-B access units + PTS in, NV12 out)
1. At process start, before any sandbox or credential change: `sceSysmoduleLoadModule(207)`; then call `QueryComputeMemoryInfo` and one `QueryDecoderMemoryInfo` per codec you will use, to force the lazy libraries in.
2. Per stream: query compute memory, allocate it (direct, type 12, prot 0x33, 16 KiB aligned), `AllocateComputeQueue` with pipe 0 / queue 0.
3. Wait for the first access unit that contains SPS (+VPS for HEVC), PPS and an IDR slice. Parse the SPS for coded width/height, profile, level and DPB need. Refuse interlaced, 4:2:2/4:4:4 and (for H.264) more than 8 bits.
4. Fill DecoderConfig: `resource_type` 1, codec 1 or 0x000EE049, profile, level, coded size, `max_dpb_frames` = need + 1 (a fixed 6 is a reasonable start if you do not parse), `pipeline_depth` 1, the queue handle, affinity 0x3F, priority 700, `optimize_progressive` 1. `QueryDecoderMemoryInfo`, allocate the three workspaces as in 4.4, write pointers and rounded sizes back, `CreateDecoder`, allocate input slots and at least 4 frame slots of `align16k(max_frame_size)`, then `Reset`.
5. Per access unit, on one dedicated thread: copy it into the next input slot; pick a free frame slot that is neither on screen nor the latest output; fill Input (`pts`, `dts = UINT64_MAX`), Frame and Output (sizes set, rest zero); `Decode`. If the return is 0, `error` is 0 and `valid` is 0, call `Flush` with the same Frame.
6. On a valid output check `picture_count == 1` and that `width`/`height`/`pitch` are what you expect; pair it with the oldest submitted PTS. Luma is at `buffer`, CbCr at `buffer + pitch x height` (x2 bytes for Main10). Only `visible_width x visible_height` from the SPS crop is picture; note that 1080p 8-bit has pitch 2048.
7. Hand the buffer to the presenter and do not offer it to the decoder again until the display has finished reading it.
8. On any error: drop units, request an IDR, `Reset` before submitting it. On `0x811d0302`: delete, re-create with a larger DPB, wait for an IDR with parameter sets. Give up after 2 re-creations or 8 consecutive failures.
9. Teardown: stop the decode thread, wait until the GPU has finished with every frame, `DeleteDecoder`, free frame/input/workspace memory, `ReleaseComputeQueue`, free compute memory. Keep the sysmodule loaded.

## 5. Audio out (sceAudioOut*)

The payload SDK ships a link stub (`SDK:target/lib/libSceAudioOut.so`) but no header, so both projects declare the functions themselves. The stub's dynamic symbol table contains, among others, `sceAudioOutInit`, `sceAudioOutOpen`, `sceAudioOutOpenEx`, `sceAudioOutOutput`, `sceAudioOutOutputs`, `sceAudioOutSetVolume`, `sceAudioOutGetPortState`, `sceAudioOutGetLastOutputTime`, `sceAudioOutClose` and the whole `sceAudioOut2*` family. No sysmodule load is needed for AudioOut in a title: neither project loads one (`PL:src/native_modules.cpp:20` lists only decoder, keyboard, mouse). [ASSUMED: shipping code]

### 5.1 Calls used by the projects

| Call | Prototype (as declared by the projects) | Facts |
|---|---|---|
| Init | `int32_t sceAudioOutInit(void)` | Returns 0, or `0x8026000e` when already initialised; both values are accepted (`PL:src/moonlight_stream.cpp:91,3773-3775`, `PL:third_party/ps5-homebrew-ui/platform/ps5/audio_out.cpp:24,38-43`). [MEASURED fw ?: shipped launcher + stream both call it in one process] |
| Open | `int32_t sceAudioOutOpen(int32_t user_id, int32_t type, int32_t index, uint32_t length, uint32_t frequency, uint32_t format)` | Returns a positive handle (example `0x200a0019`) or a negative error. `length` is the grain in frames (`PL:src/moonlight_stream.cpp:196-197,3777-3783`; handle example `PL:docs/DUALSENSE_WAVEFORM.md:22-23`). [MEASURED fw ?] |
| Output | `int32_t sceAudioOutOutput(int32_t handle, const void *buffer)` | Takes exactly one grain of interleaved samples. Negative = error. A payload on fw 13.00 saw the return value `0x100` (= 256, the grain length) (`PS:docs/status-archive.md:566-571`). [MEASURED fw 13.00] Passing `NULL` drains the queued grain; both projects do this once before close (`PL:src/moonlight_stream.cpp:3818`, `PL:third_party/ps5-homebrew-ui/platform/ps5/audio_out.cpp:88`). [ASSUMED: shipping code] |
| Port state | `int32_t sceAudioOutGetPortState(int32_t handle, void *state)` | 32-byte result: `u16 output; u8 channels; u8 reserved; i16 volume; u16 reroutes; u64 flags; u64 unused[2]` (`PL:src/ps5_waveform.cpp:24-32`). Returned 0 with `channels = 2` on a console (`PL:docs/DUALSENSE_WAVEFORM.md:22-23`; `PS:docs/status-archive.md:575`). [MEASURED fw ? / 13.00] |
| Close | `int32_t sceAudioOutClose(int32_t handle)` | Called after the drain (`PL:src/moonlight_stream.cpp:3819`). [ASSUMED: shipping code] |

Not used by either project (stub exports only; prototypes below come from the public OpenOrbis PS4 ABI and are unverified on PS5): `sceAudioOutOutputs(struct { int32_t handle; const void *ptr; } *params, uint32_t count)` for several ports in one blocking call, and `sceAudioOutSetVolume(int32_t handle, int32_t channel_flags, int32_t *volumes)` with 0 dB = 32768 and one flag bit per channel. Both projects scale samples in software instead. [ASSUMED]

### 5.2 Parameter values

| Parameter | Value | Source and status |
|---|---|---|
| `user_id` for the main port | `0xff` (system user) | `PL:src/moonlight_stream.cpp:92,3778`, `PL:third_party/ps5-homebrew-ui/platform/ps5/audio_out.cpp:25,44` [MEASURED fw ?: shipped] |
| `type` | `0` = MAIN; `10` = DualSense haptics/vibration port (needs the real user id, index 0) | `PL:src/moonlight_stream.cpp:93`; `PL:src/ps5_waveform.cpp:106`, `PL:docs/DUALSENSE.md:44-47` [MEASURED fw ?]. BGM 1, VOICE 2, PERSONAL 3, PADSPK 4, AUX 127 are PS4 ABI values, not present in the sources [ASSUMED]. From a payload, BGM/VOICE/AUX were refused with `0x80260011` (`PS:docs/status-archive.md:573-574`) [MEASURED fw 13.00, payload context]. |
| `index` | `0` | all call sites |
| `length` (grain) | `256` frames in every call site | `PL:src/moonlight_stream.cpp:85`, `PL:third_party/ps5-homebrew-ui/platform/ps5/audio_out.hpp:22`, `PL:src/ps5_waveform.cpp:106` [MEASURED fw ?]. Other grains (PS4 allowed 256..2048 in steps of 256) are untested [ASSUMED]. |
| `frequency` | `48000` | same lines. No other rate is used. |
| `format` | `1` = S16 stereo, `2` = S16 8-channel | `PL:src/moonlight_stream.cpp:94-95` [MEASURED fw ?]. PS4 ABI: 0 S16 mono, 3 float mono, 4 float stereo, 5 float 8ch, 6 S16 8ch "STD", 7 float 8ch "STD" (STD swaps the surround and rear pairs) [ASSUMED; a payload probe opened float 8ch in both orders on fw 13.00, `PS:docs/status-archive.md:570`]. |

### 5.3 Blocking behaviour and pacing

- On the MAIN port `sceAudioOutOutput` blocks until the grain is accepted, so the calling thread is paced by the device; the kit's audio thread and the documented recipe rely on this (`PL:third_party/ps5-homebrew-ui/platform/ps5/audio_out.hpp:18`, `PL:docs/RECIPES.md:65-69`). A stream measurement showed about 3 ms per call for 256-frame grains fed from 240-frame Opus packets (`PL:docs/PERFORMANCE_ROUND_3.md:330`). [MEASURED fw 6.02]
- On port type 10 the call returned almost immediately (p99 ≤ 1 ms bucket, exact maximum 18–28 µs), so that worker paces itself with an absolute sample clock (`PL:docs/DUALSENSE_WAVEFORM_LATENCY.md:163-167,193-197`, `PL:src/ps5_waveform.cpp:193-198`). [MEASURED fw ?] Do not assume every port type blocks.
- A stalled output call cannot be interrupted; ProsperoLight never joins a thread that may be blocked in AudioOut during teardown of the haptics port (`PL:docs/DUALSENSE.md:84-89`). [ASSUMED: design rule]
- Two owners must not fight over the main port: the launcher joins its audio thread and closes its port before the stream opens its own (`PL:docs/ARCHITECTURE.md:112-116`). An earlier SDL-based build crashed in the device-close path when both existed (`PL:docs/VALIDATION.md:424-430`). [MEASURED fw ?]

### 5.4 5.1 surround

ProsperoLight negotiates Moonlight's six-channel Opus order `FL FR FC LFE BL BR` and writes it into channels 0–5 of an eight-channel S16 port (format 2); channels 6–7 (the side pair) are zero-filled (`PL:src/moonlight_stream.cpp:3691-3702`, `PL:docs/ARCHITECTURE.md:116-121`). Before negotiating, it probes by opening and closing an 8-channel port; if that fails the session requests stereo (`PL:src/moonlight_stream.cpp:3718-3735,5232-5235`). The architecture note calls the layout validated, and the acceptance checklist asks for a per-speaker check, but no recorded run with firmware is in the repository (`PL:docs/VALIDATION.md:28-32`). [ASSUMED: shipping code, claimed validated] ProsperoSunshine could not measure the channel order (console output was stereo, port state reported 2 channels) and treats the order as unproven (`PS:docs/status-archive.md:566-578`). 7.1 is used by neither project.

Pulsar's title uses the same probe (HELLO caps bit 4, terminal protocol) and takes the PS4 ABI order of format 2 as L, R, C, LFE, Ls, Rs, Lb, Rb: 5.1's rear pair on 4–5 (as ProsperoLight), 7.1's side pair on 4–5 and its rear pair on 6–7 (`ps5/host/src/opus.rs`, `vorbis_to_port`). Whether 4–5 or 6–7 is the side pair on a PS5 is not measured (question 25); swapping them is one table. [ASSUMED]

### 5.5 Opus decode, thread model, queue policy (ProsperoLight stream)

- Decoder: `opus_multistream_decoder_create(48000, channels, streams, coupled, mapping)`; only 48 kHz with 2 or 6 channels is accepted (`PL:src/moonlight_stream.cpp:3754-3771`). Packet loss concealment is a decode call with a null packet and `frame_size = samplesPerFrame`; the decode buffer holds up to 5760 frames (120 ms) (`PL:src/moonlight_stream.cpp:90,3872-3877`). [ASSUMED: shipping code]
- Thread model: there is no separate output thread. The library's audio thread calls the decode-and-play callback; it decodes, pushes PCM into a ring of 6 grains (1536 frames, 32 ms) and calls `sceAudioOutOutput` for every complete 256-frame grain, blocking in place (`PL:src/moonlight_stream.cpp:89,3913-3935`). A ring overflow drops the oldest frames and counts an overrun (`PL:src/moonlight_stream.cpp:3669-3689`).
- Jitter policy: no added buffer. An optional compile-time limit (`AUDIO_MAX_BACKLOG_MS`, default 0 = off, candidate 30 ms) decodes every packet but discards the PCM and clears the ring while the upstream queue exceeds the limit, keeping decoder history (`PL:src/moonlight_stream.cpp:99-101,3903-3912`, `PL:include/moonlight_performance.hpp:160-165`).
- Guidance from the project's recipe: decode outside the submit loop, bound the queue, write silence on underrun instead of repeating samples (`PL:docs/RECIPES.md:65-72`).

### 5.6 Measured numbers

| Quantity | Value | Conditions |
|---|---|---|
| Opus stereo decode per packet | 0.042 ms mean | fw 6.02, Ethernet, HEVC 4K120, 80 Mbps (`PL:docs/PERFORMANCE_ROUND_3.md:154`, `PL:docs/PERFORMANCE_ROUND_2.md:172-175`) [MEASURED fw 6.02] |
| Upstream audio backlog peak / local ring peak | 15 ms / 480 frames (10 ms) | same runs; no decode or output errors, no overruns (`PL:docs/PERFORMANCE_ROUND_2.md:193-196`) [MEASURED fw 6.02] |
| Haptics port: receive-to-output-call | p50/p95/p99 16/22/23 ms (default profile) | software timestamps only, not actuator latency (`PL:docs/DUALSENSE_WAVEFORM_LATENCY.md:163-167`) [MEASURED fw ?] |

End-to-end audio latency (packet arrival to speaker) was not measured by either project.

### 5.7 Launcher UI sounds (mixer)

The same code runs in ProsperoSunshine's app (`PS:app/src/main.cpp:88-93,130-131`).

- **Model.** Widgets never name files. They push a `CueEvent { cue, pitch, pan, gain, set }` into the frame's `ui::Feedback`; after `update()` the frame loop hands each event to a `SoundBank`, which posts a voice to the `Mixer` (`KIT:ui/feedback.hpp:16-41`; `KIT:audio/cues.hpp:91-102`; `PL:src/launcher/launcher_ps5.cpp:699-704`). ProsperoLight skips this when its "menu sounds" preference is off (`:699`).
- **Assets.** `assets/audio/sfx/<set>/<cue>_NN.wav`; `<cue>` is one of 41 fixed names (`focus, select, back, tab, open, modal_open, modal_close, toggle, slider, error, notify, launch, saved, welcome, resume, ...`), `_NN` numbers variations and is optional; `<set>` is `paper` or `glass` (`KIT:audio/cues.hpp:19-21,22-69,75-80`; `KIT:audio/cues.cpp:76,83-100`). ProsperoLight ships 20 files in `glass` only (`PL:assets/audio/sfx/glass/`). Accepted WAV: RIFF PCM, **48,000 Hz only**, 16- or 24-bit, mono (duplicated) or stereo; anything else is rejected with a reason (`KIT:audio/wav.hpp:25-27`; `KIT:audio/wav.cpp:99-109`). Files are read whole (16 MiB cap each) and converted to interleaved float stereo at load (`KIT:audio/cues.cpp:164-190`). A cue with no recording in the chosen set falls back to the other set, then to a synthesised tone (`KIT:audio/cues.hpp:73-74,88-89`).
- **Playback variety.** Variations rotate round-robin and each play gets ±3 % random pitch (`KIT:audio/cues.cpp:229-236`). Pan follows the widget's screen position (`KIT:ui/components/component.hpp:81,105-108`).
- **Mixer** (`KIT:audio/mixer.hpp:60-111`): 48 kHz stereo, float internally, S16 out. The UI thread posts commands into a 256-entry lock-free single-producer queue; posting never blocks or allocates, and a full queue drops the command. The audio thread renders up to 32 voices (oldest is stolen), three buses (`ui`, `sfx`, `music`) with smoothed gains (about 5 ms), equal-power pan, playback-rate pitch with interpolation, two optional music stream decks, and a soft limiter (linear below 0.7, ceiling 0.891 = −1 dBFS) (`KIT:audio/mixer.hpp:19-25,65-68,107-111`; `KIT:audio/mixer.cpp:17-23`).
- **Output thread** (`KIT:platform/ps5/audio_out.cpp`): `sceAudioOutInit()` (return `0x8026000e` = already initialised is accepted, `:24,38-39`); `sceAudioOutOpen(user = 0xff (system user), type = 0 (main port), index = 0, grain = 256 frames, 48000, format = 1 (S16 stereo))` (`:25-27,44-45`; `KIT:platform/ps5/audio_out.hpp:16-22`). A dedicated pthread loops `mixer.render(grain, 256)` then `sceAudioOutOutput(handle, grain)`; the blocking output call is the thread's only pacing (256 frames = 5.33 ms). On an output error it counts the error and sleeps 5 ms (`:74-87`). The thread is **not named**: `pthread_setname_np` hangs on this platform (`:54`). [ASSUMED: shipping code; launcher sounds are listed among console-tested features only generally, `PL:CHANGELOG.md:170,227-230`]
- **Lifetime and shutdown order.** The sound bank is loaded once per process and kept across streams (`PL:src/launcher/launcher_ps5.cpp:465-478`); mixer and port are created each time the launcher opens (`:552-555`). Stop: set the stop flag, join the thread, which first calls `sceAudioOutOutput(handle, NULL)` to drain the queued grain, then `sceAudioOutClose(handle)` (`KIT:platform/ps5/audio_out.cpp:88,91-102`). ProsperoLight does this after stopping its network worker and before closing the pad and the EGL display, so the stream can open its own audio port (`PL:src/launcher/launcher_ps5.cpp:866-868`; `PL:docs/ARCHITECTURE.md:109-114`). The welcome cue plays only at app start; returning from a stream plays the shorter `resume` cue (`PL:docs/ARCHITECTURE.md:112-114`).
- **Reuse without the kit's GL parts.** `audio/mixer`, `audio/cues`, `audio/wav` and `platform/ps5/audio_out` depend on nothing graphical, so a software-framebuffer UI can take the same design (or the same GPL-3.0-or-later files) unchanged.

## 6. Controller in a title (scePad*)

The SDK has link stubs for `libScePad.so`, `libSceUserService.so` and `libSceKeyboard.so` but no headers and no `libSceMouse.so` (`SDK:target/lib/`). All structures below are the projects' own ABI declarations, derived from public duaLib/OpenOrbis descriptions (`PL:src/ps5_dualsense.cpp:38-40`). A title can use scePad; a payload cannot: from a payload `scePadOpen` returned `0x809b0081` and `scePadInit` is not callable (`PL:docs/DUALSENSE_WAVEFORM.md:26-28`, `PS:docs/re/pad-input.md:175`). [MEASURED fw ?]

### 6.1 Init and open

1. `int32_t sceUserServiceInitialize(void *params)` with `NULL`. Returns 0, or `0x80960003` when already initialised (`PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:37,81-84`). Call `sceUserServiceTerminate()` only if this call returned 0.
2. `int32_t sceUserServiceGetInitialUser(int32_t *user_id)`: the user who launched the title (`PL:src/moonlight_stream.cpp:3982-3986`).
3. `int32_t scePadInit(void)`. A non-zero result is logged, not fatal (`PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:90-92`).
4. `int32_t scePadOpen(int32_t user_id, int32_t type, int32_t index, const void *params)` with type 0 (standard), index 0, params `NULL`. Returns a handle ≥ 0. The pad service can lag behind title start: both projects retry up to 20 times with 50 ms sleeps (`PL:src/moonlight_stream.cpp:158-159,3960-3971`, `PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:93-106`). [MEASURED fw 12.70 and others: shipped launcher]
5. `int32_t scePadGetHandle(int32_t user_id, int32_t type, int32_t index)` returns the handle of an already open pad; the ProsperoSunshine app uses it for a second reader (`PS:app/src/psapp/pad_log.cpp:9,25`). [MEASURED fw ?]
6. `scePadClose(handle)` on shutdown. `scePadOpenExt` and `scePadOpenExt2` exist in the stub but neither project uses them. [ASSUMED]

No sysmodule load is needed for pad or user service (`PL:src/native_modules.cpp:20`).

### 6.2 Reading

- Batch: `int32_t scePadRead(int32_t handle, void *samples, int32_t capacity)` returns the number of new samples (0 = nothing new, negative = error). Capacity 64 is used everywhere. ProsperoLight picks the newest by timestamp; the UI kit processes all samples so short taps survive long frames (`PL:src/moonlight_stream.cpp:157,4594-4611,4270-4280`, `PL:third_party/ps5-homebrew-ui/platform/ps5/pad.hpp:15-17`). A pad delivers hundreds of samples per second (`PL:src/ps5_dualsense.cpp:770-772`).
- Latest state: `int32_t scePadReadState(int32_t handle, void *sample)`; used once after open to learn the connection state, and by the ProsperoSunshine logger ten times per second (`PL:src/ps5_dualsense.cpp:504-506`, `PS:app/src/psapp/pad_log.cpp:36-48`). Do not mix it with batch reads in one frame; both use the same read path (`PL:docs/RECIPES.md:41-43`).
- Poll rate: ProsperoLight polls pad, extra pads, keyboard and mouse in one loop on the stream's main thread and sleeps with `sceKernelUsleep` for the rest of the interval. Default interval 2000 µs, allowed 1000–4000 (`PL:include/moonlight_tuning.hpp:21-40`, `PL:src/moonlight_stream.cpp:5555-5589`). With the earlier 4 ms setting the measured mean interval was 4.13 ms (`PL:docs/PERFORMANCE_ROUND_2.md:192`). [MEASURED fw 6.02] Unchanged state is re-sent to the host only every 100 ms (`PL:src/ps5_dualsense.cpp:773-777`).

### 6.3 Sample layout (120 bytes, `0x78`)

Verified by static assertions in both projects (`PL:include/ps5_dualsense.hpp:18-37`, `PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:15-35`). [MEASURED fw ?: shipped; touch and motion fields also read back on a console in `PS:docs/status-archive.md:206-211`]

| Offset | Type | Field | Notes |
|---|---|---|---|
| 0x00 | u32 | buttons | bit mask, see below |
| 0x04 | u8 ×4 | left_x, left_y, right_x, right_y | 0..255, centre 128; y grows downward (ProsperoLight inverts y for the host, `PL:src/ps5_dualsense.cpp:765-769`) |
| 0x08 | u8 ×2 | L2, R2 analog | 0..255 |
| 0x0C | float ×4 | orientation quaternion | rest value (0,0,0,1) (`PS:docs/re/pad-input.md:181`) |
| 0x1C | float ×3 | acceleration | unit g; at rest (0,1,0) (`PS:docs/status-archive.md:210`) |
| 0x28 | float ×3 | angular velocity | rad/s (`PS:docs/status-archive.md:209`) |
| 0x34 | u8 | touch count | 0..2; then 3 + 4 reserved bytes |
| 0x3C | 2 × {u16 x, u16 y, u8 id, u8 pad[3]} | touches | resolution from controller information, 1920×1080 on DualSense (centre reads 960,540) |
| 0x4C | i32 | connected | 0 = disconnected |
| 0x50 | u64 | timestamp, µs | |
| 0x58 | u8 ×16 | extension data | unused |
| 0x68 | u8 | connected count | changes on every reconnect: treat a change as a new device and reset held state (`PL:src/moonlight_stream.cpp:4630-4637`) |

Button bits (`PL:src/moonlight_stream.cpp:142-156`, `PL:third_party/ps5-homebrew-ui/core/input.hpp:17-33`): L3 `0x2`, R3 `0x4`, Options `0x8`, Up `0x10`, Right `0x20`, Down `0x40`, Left `0x80`, L2 `0x100`, R2 `0x200`, L1 `0x400`, R1 `0x800`, Triangle `0x1000`, Circle `0x2000`, Cross `0x4000`, Square `0x8000`, touchpad click `0x100000`, intercepted `0x80000000`. Bit `0x1` is mapped to "Back" in one table (`PL:src/ps5_dualsense.cpp:443-447`) but the Create and PS buttons are kept by the system and never reach a title (`PL:docs/DUALSENSE.md:31-33`). [MEASURED fw ?] No battery field is known (`PL:src/ps5_dualsense.cpp:262-263`).

The intercepted bit is set while a system overlay (PS menu, Create menu) owns input. Treat such samples, and disconnected ones, as all-released (`PL:third_party/ps5-homebrew-ui/core/input.cpp:93-102`). With the Create menu open, a title saw bit 31 set and no touches, while angular velocity still arrived (`PS:docs/status-archive.md:212`). [MEASURED fw ?]

`int32_t scePadGetControllerInformation(int32_t handle, void *info)`: 28 bytes used (`float touch density; u16 touch width; u16 touch height; u8 dead zone left; u8 dead zone right; u8 connection type; u8 connected count; u8 connected; u8 pad[3]; i32 device class; u8 rest[8]`); ProsperoLight passes a 256-byte buffer in case the real structure is longer (`PL:src/ps5_dualsense.cpp:52-61,230-238`). [ASSUMED: shipping code]

### 6.4 Output: vibration, light bar, triggers, motion

| Function | Argument | Facts |
|---|---|---|
| `scePadSetVibrationMode(handle, mode)` | 1 = DualSense haptics, 2 = classic two-motor rumble | Select 2 before using `scePadSetVibration`; the kit does this right after open (`PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:38-39,99`, `PL:src/ps5_dualsense.cpp:217-218,314-316`). [MEASURED fw ?: rumble confirmed by user review, `PL:docs/DUALSENSE.md:187-189`] |
| `scePadSetVibration(handle, {u8 large, u8 small})` | 0..255 each | Stays on until overwritten; send zeros to stop and before close (`PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:41-45,139-158`). |
| `scePadSetLightBar(handle, {u8 r, u8 g, u8 b, u8 reserved})`, `scePadResetLightBar(handle)` | RGB | (`PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:47-53,112-123`, `PL:src/ps5_dualsense.cpp:173,329`) [MEASURED fw ?: RGB confirmed by user review] |
| `scePadSetTriggerEffect(handle, param)` | 120-byte structure: `u8 mask` (bit 0 = L2, bit 1 = R2), 7 reserved bytes, then two commands (L2 first), each `u32 mode; u8 reserved[4]; u8 data[48]` | Modes used: 0 off; 1 feedback (`data` = position 0–9, strength 0–8); 2 weapon (start 2–7, end ≤ 8, strength); 3 vibration (position, amplitude, frequency); 4 multi-position feedback (10 zone strengths 0–8); 6 multi-position vibration (frequency, then 10 zone amplitudes) (`PL:src/ps5_dualsense.cpp:41-51,511-579,886-895`). Multi-zone modes need the executable to declare application SDK ≥ 4.x (`PL:docs/PLATFORM_NOTES.md:11-15`, `PL:tools/build.sh:81-84`). [MEASURED fw ?: adaptive triggers confirmed by user review] |
| `scePadSetMotionSensorState(handle, bool)`, `scePadSetAngularVelocityDeadbandState(handle, false)` | | Motion fields are only meaningful after enabling; ProsperoLight caps forwarding at 250 Hz and converts g to m/s² (×9.80665) and rad/s to °/s (`PL:src/ps5_dualsense.cpp:275-283,422-432,903`). [MEASURED fw ?] |

Reset everything on stream end, on overlay interception and before close: zero vibration, trigger mask 3 with mode 0, reset light bar, motion off (`PL:src/ps5_dualsense.cpp:158-179`).

Haptic waveform path (optional): PCM for the DualSense actuators goes through AudioOut, not scePad: `sceAudioOutOpen(user, 10, 0, 256, 48000, 1)` (S16 stereo, left/right actuator), opened per controller with that controller's user id, after selecting vibration mode 1; readiness requires `sceAudioOutGetPortState` to report 2 channels. One worker thread per controller owns the blocking calls (`PL:src/ps5_waveform.cpp:103-127`, `PL:docs/DUALSENSE.md:44-51,79-82`). Physical vibration with distinct sides was confirmed; receive-to-output p50/p95/p99 was 16/22/23 ms with the default 720-frame start target (`PL:docs/DUALSENSE_WAVEFORM.md:68-76`, `PL:docs/DUALSENSE_WAVEFORM_LATENCY.md:163-167`). [MEASURED fw ?] Controller speaker and microphone are not implemented (`PL:docs/DUALSENSE.md:102-104`).

### 6.5 Several pads and users

One pad per logged-in user. `int32_t sceUserServiceGetLoginUserIdList(int32_t ids[4])` fills four slots, `-1` for empty. ProsperoLight re-reads the list once per second, opens `scePadOpen(user, 0, 0, NULL)` for each new user, and closes the handle when a user disappears; no login/logout event API is used (`PL:src/ps5_dualsense.cpp:454-510,725-729`). A second physical pad must be assigned to a different PS5 user or guest; unassigned pads are not visible to the application (`PL:docs/DUALSENSE.md:13-18`). Two controllers were confirmed by user review; three and four were not (`PL:docs/DUALSENSE.md:187-190`). [MEASURED fw ?]

Known side effect: while the ProsperoSunshine host keeps a virtual DualSense connected for the same user, a title reading that user's pad receives the virtual pad's input instead (`PS:app/README.md:63-68`). [MEASURED fw ?]

### 6.6 Keyboard and mouse

Both need a sysmodule load first: `sceSysmoduleLoadModule(0x0106)` for the keyboard and `sceSysmoduleLoadModule(0x00a9)` for the mouse. Calling the libraries without the load crashed deterministically (`PL:include/native_modules.hpp:11-13`, `PL:docs/VALIDATION.md:368-375`). ProsperoLight loads them once at process start and never unloads. USB keyboard and mouse input was verified by the user in a live stream (`PL:docs/VALIDATION.md:376-383`). [MEASURED fw ?]

| | Keyboard (`libSceKeyboard`, SDK stub present) | Mouse (`libSceMouse`, no SDK stub; ProsperoLight generates one from `PL:vendor/ps5/sdk/stubs/mouse_link_stub.c`, `PL:tools/build.sh:296`) |
|---|---|---|
| Init | `int32_t sceKeyboardInit(void)` | `int32_t sceMouseInit(void)` |
| Open | `sceKeyboardOpen(user, 0, index, &param)`, `param` = 8 zero bytes; try index 0..11 and keep every handle that opens | `sceMouseOpen(user, 0, index, &param)`, `param` = `u8 behavior_flag; u8 reserved[7]` zeroed; try index 0..7 |
| Read | `sceKeyboardRead(handle, records, 16)` returns a count of transition records, oldest first; process all | `sceMouseRead(handle, records, 64)` returns a count; process all |
| Record | 96 bytes: `u64 timestamp` @0, `u8 intercepted` @0x08, `u8 connected` @0x10, `i32 length` @0x14, `u32 leds` @0x18, `u32 modifiers` @0x1C (HID modifier bits: LCtrl 1, LShift 2, LAlt 4, LMeta 8, RCtrl 0x10 … RMeta 0x80), `u16 keys[16]` @0x20 (USB HID usage ids; 224–231 are modifiers), 32 reserved bytes | 40 bytes: `u64 timestamp` @0, `u8 connected` @0x08, `u32 buttons` @0x0C (bits 0–4 = left, right, middle, X1, X2; bit 31 = intercepted), `i32 x, y, wheel, tilt` @0x10 (relative deltas), 8 reserved bytes |
| Close | `sceKeyboardClose(handle)` | `sceMouseClose(handle)` |

Sources: `PL:src/moonlight_stream.cpp:187-194,406-451,4118-4268`, `PL:include/moonlight_physical_input.hpp:14-21`. Treat intercepted or disconnected records as "everything released" (`PL:src/moonlight_stream.cpp:4022-4024,4073-4080`).

Measured on 13.60 (2026-11-28, the virtual keyboard and mouse a remote Pulsar client makes, title in front):
`sceKeyboardOpen` / `sceMouseOpen` succeed at indices 0 and 1 even with no device; an index with no device reads
records with `connected` = 0 all the time, which must not release what another index holds. The keyboard
record's byte at 0x08 is 1 in every record of a working keyboard (not "intercepted"): only `connected` @0x10
decides. A device that appears later lands at an index already open (0 here); the title still retries the
other indices every second. Mouse layout as above.

### 6.7 On-screen keyboard

Neither project calls `sceImeDialog*`; a repository-wide search finds no reference. The SDK does provide a stub (`SDK:target/lib/libSceImeDialog.so` exports `sceImeDialogInit`, `sceImeDialogGetStatus`, `sceImeDialogGetResult`, `sceImeDialogTerm`, `sceImeDialogAbort`, …) but no header, parameter layout or module id. Text and PIN entry in both projects use keyboards drawn by the application (the kit's keyboard and PIN widgets, and ProsperoLight's in-stream keyboard). Using the system dialog is therefore unexplored. [ASSUMED]

### 6.8 Text and PIN entry in the ProsperoSunshine app

**No system IME.** The app never calls `sceImeDialog*` (no `sceIme` symbol exists anywhere under `PS:app/src/`). All text, PIN, device-name and web-login entry uses the UI kit's own on-screen keyboard widget, `hui::ui::Keyboard` (`PS:app/src/psapp/screen.hpp:23`, `:235`), drawn by the app's own GL renderer inside a "sheet" over the page [MEASURED fw ?: PIN entry for a real pairing request was verified live with the controller, `PS:docs/status-archive.md:13`].

**How the widget is driven (`PS:app/src/psapp/screen_sheets.cpp:46-73`, `:467-500`; `PS:app/src/psapp/screen.cpp:33-45`, `:300`).** The app owns the text buffer; the widget only reports edits.
- Opening: choose layouts (`KeyboardLayout::letters()` + `symbols()` for text, `numeric()` for the PIN), set `style.max_length` (63 for the host name, 4 for the PIN, 24 for a device name, 32 for the web user, 128 for the password), set the bounds rectangle in 1920x1080 coordinates (text 1000x380 at (460,520); PIN 450x380 at (735,520)), call `set_length(buffer.size())`, `set_focus(0, 0)`, `enter()`.
- Every frame: `keyboard.update(dt)`; then `event = keyboard.handle(input, feedback)`; remove `keyboard.erased()` characters from the end of the buffer, append `keyboard.typed()`, and report the new length back with `set_length`. `Event::cancelled` (Circle) closes the sheet; `Event::activated` or a press of Options submits. The PIN is accepted only with exactly four digits, otherwise an inline error and an error cue. `keyboard.draw(canvas)` renders it (`PS:app/src/psapp/screen_sheets_draw.cpp:194`).
- Bindings: the kit's standard set is Square = backspace (repeats while held), Triangle = space, L2 = shift, and a layout-switch plus a Done action (`PL:third_party/ps5-homebrew-ui/ui/components/keyboard.hpp:66-80`); this app remaps layout switch to R1 and Done to R2, and also accepts Options as Done (`PS:app/src/psapp/screen.cpp:42-45`, `PS:app/README.md:115-116`). While a password is typed it is shown as dots; R3 toggles visibility (`PS:app/src/psapp/screen_sheets.cpp:468-472`).

**Pad reading in the main loop (`PS:app/src/main.cpp:84-87`, `:112`, `:123-126`, `:132-134`).** One kit `ps5::Pad` object, opened once. Per frame: `count = pad.read(samples[64])`, then `InputTracker::update(span, now_us)` produces an `InputFrame` (pressed / held bit masks plus navigation repeat); `pad.rumble(strength, seconds)` and `pad.tick(dt)` serve widget feedback. Underneath, in the kit (the copy vendored in ProsperoLight; the Sunshine app pins kit commit `bf44d803`, which may differ slightly):
- Open order: `sceUserServiceInitialize(NULL)` (return `0x80960003` = already initialised is tolerated), `sceUserServiceGetInitialUser(&user)`, `scePadInit()`, then `scePadOpen(user, 0, 0, NULL)` retried up to 20 times at 50 ms because "the pad service can lag behind title start", then `scePadSetVibrationMode(handle, 2)` (2 = classic two-motor rumble) (`PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:37-39`, `:79-109`).
- Read: batch call `scePadRead(handle, buffer, n ≤ 64)` returning the number of samples since the last call; each sample is 120 bytes: `buttons` u32 at 0x00, `lx, ly, rx, ry` u8 at 0x04..0x07, `l2` at 0x08, `r2` at 0x09, `connected` i32 at 0x4C, `timestamp` u64 (µs) at 0x50, `connected_count` u8 at 0x68 (`PL:third_party/ps5-homebrew-ui/platform/ps5/pad.cpp:15-35`, `:165-192`). Button bits seen: Cross `0x4000`, Square `0x8000`, touchpad click `0x100000`, "intercepted" `0x80000000` (`PL:third_party/ps5-homebrew-ui/core/input.hpp:30-33`).
- Repeat: D-pad / left-stick navigation fires on press, then repeats after 350 ms every 110 ms (`PL:third_party/ps5-homebrew-ui/core/input.hpp:90-92`, `:121-122`); other buttons are edge-triggered (`is_pressed`).
- App-level guards: buttons held during the first 0.5 s after start are ignored until released (the press that launched the app, or a virtual pad reporting a held button), and input as a whole is taken only after 0.5 s (`PS:app/src/psapp/screen.cpp:229-235`, `:250`). Only the initial user's first pad is read; a second controller on the same user does not reach the app (`PS:docs/status-archive.md:171`) [MEASURED fw ?].

**`pad_log.*` (research aid; `PS:app/src/psapp/pad_log.hpp:2-4`, `PS:app/src/psapp/pad_log.cpp:6-11`, `:16-28`, `:36-49`).** If the empty file `/data/prosperosunshine/pad_log` exists at start, the app obtains the already-open handle with `scePadGetHandle(user, 0, 0)` and, ten times a second, calls the latest-state reader `scePadReadState(handle, buf)` (buffer of 0x100 bytes; 0x78 bytes of known layout) and appends `<ms> <rc> <hex of 0x78 bytes>` to `pad_log.txt`. The header comment records why this lives in the title: "`scePadInit` hangs in a payload".

**Off-console tests (`PS:app/tests/run.sh:13-27`).** Host compiler (`clang++-18`, else `clang++`, else `g++`), `-std=c++20 -O1 -Wall -Wextra -Werror -fsanitize=address,undefined`, building only the pure modules `conf.cpp`, `autoload.cpp`, `diag.cpp`, `web.cpp`, `settings_layout.cpp`, `io_tail.cpp` with two test files, once per flavour (normal and `-DPROSPERO_DEBUG=1`). Test groups: conf edits, boot-start state, autoload list edits, capture log lines, experimental switches, stream list parsing, report scrubbing, diagnostics, web-login validation, log tail (`PS:app/tests/psapp_test.cpp:25`, `:190`, `:244`, `:275`, `:341`, `:557`, `:616`, `:696`, `:919`, `:1006`). `SETTINGS_SVG=<file>` writes the settings layout as an SVG. The keyboard, pad, sockets and `io.cpp` are **not** covered off-console (`io.cpp` needs the console headers, `PS:app/src/psapp/io.hpp:18-19`); UI behaviour is checked on the console, driven by the quit file for unattended runs (`PS:app/src/main.cpp:7-8`).

## 7. Networking in a title

### 7.1 Two working styles

| | ProsperoSunshine app | ProsperoLight |
|---|---|---|
| API | Plain BSD calls from the payload SDK's libc/libkernel: `socket`, `connect`, `fcntl(O_NONBLOCK)`, `poll`, `getsockopt(SO_ERROR)`, `setsockopt(SO_NOSIGPIPE)`, `getsockname`, `close` (`PS:app/src/psapp/io.cpp:54-97,459-476`) | `libSceNet` only. Its own runtime defines `socket`, `bind`, `listen`, `accept`, `connect`, `send(to)`, `recv(from)`, `get/setsockopt`, `getsockname`, `getpeername`, `shutdown` as thin wrappers over `sceNet*`, and a forced header remaps `close`, `fcntl`, `ioctl`, `poll`, `select` for third-party C code (`PL:platform/ps5/ps5_sockets.c:115-234`, `PL:platform/ps5/ps5_compat.h:30-40`) |
| Used for | Loopback TCP to the ELF loader and the host's control socket; UDP connect to learn the local address | All LAN traffic: HTTP(S), RTSP, RTP over UDP, mDNS, Wake-on-LAN |
| Status | [MEASURED fw 13.00 and 10.20, the app's tested firmwares, `PS:app/README.md:19`] | [MEASURED fw 6.02, 12.20, 12.70: full streams] |

So BSD sockets work in a title for outgoing connections, including to `127.0.0.1`. ProsperoLight's wrapper exists because its handles come from `sceNetSocket` and, in its runtime, must be configured and closed through `libSceNet` (`PL:platform/ps5/ps5_compat.h:30`). Whether a `sceNetSocket` id and a libkernel descriptor are interchangeable was not tested by either project. [ASSUMED]

### 7.2 Init

Neither project calls `sceNetInit`, `sceNetCtlInit` or loads a network sysmodule in the title; sockets work immediately (`PL:src/native_modules.cpp:20`; no `sceNetInit` reference anywhere in either tree). [MEASURED fw as above] `sceNetPoolCreate(name, 0x4000, 0)` is needed only for the resolver (`PL:platform/ps5/ps5_sockets.c:587`). Errors from `sceNet*` are negative; the errno value is read through `int *sceNetErrnoLoc(void)` (`PL:platform/ps5/ps5_sockets.c:86-95`).

### 7.3 sceNet specifics (ProsperoLight, all [ASSUMED: shipping code] unless marked)

- `int sceNetSocket(const char *name, int domain, int type, int protocol)`: `type` must be the bare type. `SOCK_NONBLOCK`/`SOCK_CLOEXEC` or-ed in gives "protocol not supported" (`PL:platform/ps5/ps5_sockets.c:115-135`). [MEASURED fw ?: this broke every HTTPS request until fixed] Close with `sceNetSocketClose`.
- Non-blocking mode: `sceNetSetsockopt(s, SOL_SOCKET, 0x1200 /* SO_NBIO */, &int_flag, 4)`; `F_GETFL`/`F_SETFL`/`FIONBIO` are emulated through it (`PL:platform/ps5/ps5_sockets.c:49,241-289`).
- Readiness: `sceNetEpollCreate(name, 0)`, `sceNetEpollControl(ep, 1 /* ADD */, s, &event)`, `sceNetEpollWait(ep, events, max, timeout_µs)` (timeout in microseconds, −1 = infinite), `sceNetEpollDestroy`. Event record is 24 bytes: `u32 events; u32 pad; u64 ident; union data (8 bytes)`. Flags: IN 1, OUT 2, ERR 8, HUP 0x10 (`PL:platform/ps5/ps5_sockets.c:28-50,56-61,315-392`). `poll`/`select` are emulated by building a temporary epoll per call; the hot UDP receive path avoids this by using `SO_RCVTIMEO` blocking receives (`PL:docs/PERFORMANCE_ROUND_3.md:277-282`). kqueue is used by neither project.
- `sockaddr_in` carries a BSD length byte (`sin_len`) first (`PL:src/moonlight_discovery.cpp:31-39`, `PL:platform/ps5/ps5_sockets.c:610-612`).
- Options seen: `SO_RCVBUF` (requested and effective size are logged; no values recorded in the docs), `SO_RCVTIMEO`, `SO_BROADCAST`, `SO_ERROR`, `SO_NOSIGPIPE` (`PL:platform/ps5/ps5_sockets.c:194-212`, `PL:src/moonlight_wol.cpp:262-267`, `PS:app/src/psapp/io.cpp:59-63`). DSCP/TOS, `SO_REUSEADDR/PORT` and batch calls (`recvmmsg`/`sendmmsg`) are not used; `sceNetRecvmsg`/`sceNetSendmsg` exist in the stub. [ASSUMED]
- IPv4 only: the resolver shim rejects other families and `in6addr_any` is a dummy (`PL:platform/ps5/ps5_sockets.c:572-573,646`).

### 7.4 Name resolution, local address, link type

- DNS: `sceNetResolverCreate(name, pool, 0)` then `sceNetResolverStartNtoa(resolver, host, &ipv4, 5000000 /* µs */, 2 /* retries */, 0)`; literals are parsed locally (`PL:platform/ps5/ps5_sockets.c:559-603`). libc `getaddrinfo` was not tried.
- Local IPv4: connect a UDP socket to any routable address and read `getsockname` (`PS:app/src/psapp/io.cpp:459-476`). [MEASURED fw 13.00/10.20] Interface list: `getifaddrs` is used to collect broadcast addresses (`PL:src/moonlight_wol.cpp:218-254`). [ASSUMED: shipping code]
- Wi-Fi versus Ethernet: not queried by either project. `libSceNetCtl.so` exports `sceNetCtlInit`, `sceNetCtlGetInfo`, `sceNetCtlGetState`, `sceNetCtlGetEtherLinkMode`, `sceNetCtlGetWifiType` (`SDK:target/lib/libSceNetCtl.so`). [ASSUMED]

### 7.5 Discovery and wake

- mDNS: one PTR query for the service with the unicast-response bit set, sent to `224.0.0.251:5353` from an unbound, non-blocking UDP socket; answers are collected with epoll for 5 × 150 ms (`PL:src/moonlight_discovery.cpp:24-26,266-329`). No multicast group is joined and port 5353 is not bound, so multicast reception in a title is untested. [MEASURED fw ?: discovery works in the shipped launcher]
- Wake-on-LAN: `SO_BROADCAST`, then the 102-byte packet to `255.255.255.255`, the host address and each interface broadcast address (`PL:src/moonlight_wol.cpp:256-284`, `PL:docs/USER_GUIDE.md:56`). [ASSUMED: shipping code]

### 7.6 Restrictions and other facts

- Listening is restricted: in the ProsperoSunshine title `bind` for a TCP listener failed with errno 13, so its host payload serves the diagnostics page instead (`PS:app/README.md:139-140`). [MEASURED fw ?] In contrast, ProsperoLight's UDP receive sockets bound successfully through `sceNetBind` (`PL:docs/VALIDATION.md:111-113`). [MEASURED fw ?] Which factor decides (TCP vs UDP, fixed vs ephemeral port, BSD vs sceNet) is not established.
- Loopback from a title works: `127.0.0.1:9021` (ELF loader) and the host control port are reached with ordinary TCP (`PS:app/src/psapp/io.cpp:54-97`, `PL:src/elevation/elevation.cpp:282`). [MEASURED]
- Entropy for TLS: `sysctlbyname("kern.rng_pseudo", buf, &len, NULL, 0)` in 64-byte blocks feeds mbedTLS (`PL:platform/ps5/ps5_entropy.c:15-39,42-53`). [MEASURED fw ?: HTTPS pairing works]
- Thread naming from the socket library's new threads hangs; see section 8.
- Throughput: wired 4K120 HEVC at 24 Mbps payload ran without loss; about 160 Mbps payload overloaded the decoder, not the network (`PL:docs/PERFORMANCE_ROUND_4.md:44-51`). [MEASURED fw ?] Wi-Fi limits and socket-buffer drops were not measured (`PL:docs/PERFORMANCE_ROUND_3.md:273-279`).

## 8. Threads / CPU

### 8.1 Which CPUs a title owns

A title's threads may run on logical CPUs 0–12 (mask `0x1fff`). SMT siblings are adjacent pairs: (0,1), (2,3) … (10,11). CPU 12's sibling and the remaining CPUs belong to the system. A mask such as `0x3f` is therefore three physical cores, not six (`PL:platform/ps5/ps5_thread_placement.h:17-21`, `PL:include/moonlight_pipeline.hpp:15-19`, `PL:docs/PERFORMANCE_ROUND_4.md:31`). [MEASURED fw ?: masks `0x3f` and `0x3ff` were accepted by the decoder on a console; the firmware of the mask observation is not stated]

### 8.2 Affinity call

Only the FreeBSD call is used: `cpuset_getaffinity(CPU_LEVEL_WHICH, CPU_WHICH_TID, -1, 8, &set)` and `cpuset_setaffinity(...)` with the same arguments, from `<sys/cpuset.h>`; id −1 means the calling thread (`PL:platform/ps5/ps5_thread_placement.c:24-25,41-74`).

- The set size must be exactly 8 bytes (one `uint64_t` mask). Passing `sizeof(cpuset_t)` fails with `ERANGE` (`PL:platform/ps5/ps5_thread_placement.c:28-32`). [MEASURED fw ?]
- A successful return is not proof: read the mask back and compare (`PL:platform/ps5/ps5_thread_placement.c:70-73`).
- New threads inherit the creator's mask, so narrow the creating thread first or set the mask from inside the new thread (`PL:src/moonlight_stream.cpp:5479-5491`).
- `scePthreadSetaffinity`, `pthread_setaffinity_np` and `sceKernelSetThreadAffinity` are not used by either project. [ASSUMED]

### 8.3 Scheduling and priorities

- Threads run first-in first-out at one priority and are not time-sliced. A busy worker on the UI thread's CPU froze the launcher for about a second during a TLS handshake (`PL:src/launcher/launcher_ps5.cpp:452-458`). [MEASURED fw ?] Consequence: separate latency-critical threads by affinity; do not expect preemption.
- Neither project changes thread priority or policy (no `scePthreadSetprio`, `pthread_setschedparam` or `rtprio` in application code). [ASSUMED] The only priority value is the one handed to the video decoder for its own workers: 700, with 700–767 accepted by the build (`PL:include/moonlight_tuning.hpp:18-27`).

### 8.4 Thread naming, stacks, clocks, sleeping

- Do not name threads. `pthread_setname_np` / `pthread_rename_np` called for a newly started thread hangs before its entry point runs; this stalled the audio thread of the stream until naming was made a no-op (`PL:platform/ps5/ps5_compat.h:14-25`, `PL:docs/VALIDATION.md:111-121`, `PL:third_party/ps5-homebrew-ui/platform/ps5/audio_out.cpp:54`). [MEASURED fw ?] ProsperoLight reuses the name hook to place the thread instead.
- Stack sizes set explicitly: 1 MiB for the launcher's network worker, 64 KiB for small helper threads (`PL:src/launcher/launcher_model.cpp:30,745-749`, `PL:src/app_storage.cpp:186`, `PL:src/lan_http_report.cpp:242`). The default stack size is not documented. [ASSUMED: shipping code]
- Clocks: `clock_gettime(CLOCK_MONOTONIC)` everywhere (`PL:src/moonlight_stream.cpp:1387-1390`, `PL:third_party/ps5-homebrew-ui/platform/ps5/system.cpp:23-29`). `sceKernelGetProcessTime*` is not used.
- Sleeping: `sceKernelUsleep(uint32_t µs)` (also behind `usleep`) and `nanosleep` (`PL:platform/ps5/ps5_sockets.c:635-638`, `PL:src/ps5_waveform.cpp:69-73`). Sub-millisecond sleeps are in regular use (flip poll 200–500 µs, input poll 2 ms). A nominal 4 ms loop measured 4.13 ms mean; a 1 ms idle poll "can overshoot" (`PL:docs/PERFORMANCE_ROUND_2.md:192`, `PL:docs/DUALSENSE_WAVEFORM_LATENCY.md:138-139`). [MEASURED fw 6.02 for the 4.13 ms figure] No measurement of the minimum sleep granularity exists.
- CPU features: the FEC code checks SSSE3/AVX2 by CPUID plus XCR0 once and caches it, because CPUID can trap; AVX-512 is never used (`PL:platform/ps5/ps5_fec_cpu.h:17-30,50-68`). [ASSUMED: shipping code]

### 8.5 Placement used by ProsperoLight

| Thread | Mask (default, decoder on 3 cores) | Rule |
|---|---|---|
| Video decoder's internal workers | `0x3f` (options `0xff`, `0x3ff`) | whole physical cores from CPU 0 upward, always leaving at least two CPUs (`PL:include/moonlight_pipeline.hpp:24-46`) |
| Network video receive | CPU 6 | lowest CPU outside the decoder mask, alone |
| Decode submit thread (mostly blocked in the decoder) | CPU 12 | highest remaining CPU |
| Presentation thread | CPU 11 | next highest |
| Main/input, audio, all other stream threads | CPUs 7–12 | the rest (`PL:include/moonlight_pipeline.hpp:53-76`, `PL:src/moonlight_stream.cpp:5482-5491`) |
| Launcher: UI thread / workers | `0x0003` / `0x1ffc` | (`PL:src/launcher/launcher_ps5.cpp:457-458,518`) |

Each placement is read back and counted; a thread that cannot be placed keeps its inherited mask (`PL:docs/PERFORMANCE_ROUND_4.md:27,131`). Console sessions at 4K120 ran with the five-core decoder mask; widening the decoder mask from 3 to 5 cores did not shorten decode time, which is why 3 stays the default. The three-core layout itself had not been run on a console when that report was written; later unattended 4K60 and 4K120 streams passed on fw 12.70 (`PL:docs/PERFORMANCE_ROUND_4.md:57-66,140`, `PL:docs/VALIDATION.md:572-575`). [MEASURED fw ? / 12.70]

## 9. The UI kit ps5-homebrew-ui

### 9.1 Identity, license, language

- **License: GPL-3.0-or-later**, Copyright (C) 2026 BlackBearReloaded. The vendored tree carries the GPLv3 text (`KIT:LICENSE:1-2`) and every file an SPDX `GPL-3.0-or-later` line (e.g. `KIT:core/input.hpp:3`); the notice is `PL:THIRD_PARTY_NOTICES.md:149-151`. Its shader distance functions follow Inigo Quilez's formulas (MIT) (`PL:THIRD_PARTY_NOTICES.md:150-151`). "Or later" makes it compatible with a GPLv3 Pulsar title; ProsperoSunshine itself is GPL-3.0-only and ships the kit's license files in the title's `licenses/` folder plus a `SOURCES.txt` naming URL and commit (`PS:app/build.sh:115-117`). [ASSUMED]
- **Upstream.** ProsperoLight's changelog links `https://github.com/blackbearreloaded/ps5-homebrew-ui` (`PL:CHANGELOG.md:152-153`). ProsperoSunshine fetches `https://github.com/Phononenom/ps5-homebrew-ui` at commit `bf44d80384d5b8f8f4f213cf98d748887211328d` (`PS:app/build.sh:29-30`). A HEAD request on 2026-11-28 answered 200 for the Phononenom URL. No checksum is stated; the commit hash is the pin. [ASSUMED]
- **Two shapes of the same kit.** ProsperoLight vendors only the library folders (`audio/ core/ gfx/ platform/ ui/` + `LICENSE`, about 60,900 lines, of which about 8,300 are outside `ui/components/`) and builds them with its own Makefile. The upstream repository is a complete project: sources under `src/`, its own `tools/build.sh`, `make app`, demo app, designs, music, a second sound set, and docs (`docs/COMPONENTS.md`, `docs/THEMES.md`, referenced at `KIT:ui/components.hpp:5-6`, `KIT:ui/theme.hpp:51-52`). ProsperoSunshine uses that pipeline: it stages a copy of the kit, removes the kit's own `src/app`, `src/concepts`, `src/demo`, `src/main.cpp`, music and the `paper` sound set, drops its own sources in as `src/app/` + `src/main.cpp`, and runs the kit's `make app` (`PS:app/build.sh:9-12,58-69,96`; `PS:app/README.md:216-224`). The vendored copy contains no README and no docs.
- **Language:** C++20, compiled without exceptions and without RTTI (`PL:docs/NATIVE_TOOLING.md:65`; `PL:docs/GETTING_STARTED.md:72-74`). Namespace `hui` (`hui::gfx`, `hui::ui`, `hui::audio`, `hui::ps5`, `hui::sys`, `hui::save`). It uses `std::function`, `std::span`, `std::vector`, `std::string` freely, so it needs the SDK's libc++.

### 9.2 Directory map and dependencies

| Folder | Content | Console dependency |
|---|---|---|
| `core/` | `input` (pad samples to logical actions), `tween` (easing, springs), `save_file` (checked container "HUIL", atomic writes, `read_file`, `list_files`), `settings`, `frame_stats`, `version` (`read_content_version` of `param.json`), `bytes` | none (portable) |
| `gfx/` | `draw_list` (records shapes/text/images), `gl_batch` (instanced GL backend), `gl_program` (GLSL compile), `renderer` (layer composition + frosted glass), `canvas` (offscreen MSAA target), `backdrop` (procedural full-screen shaders), `font` + `font_format` (`.huifont`), `triangulate` | **OpenGL 4.6 Core** headers (`GL/glcorearb.h`) |
| `ui/` | `theme` (design tokens, 30 built-in themes), `widgets` (stateless `Painter`), `components/` (74 stateful components), `fonts`, `glyphs` (controller button glyphs drawn from shapes), `motion`, `feedback`, `flow_layout`, `text_lane` (slow scrolling of over-long text), `pixel_font`, `confetti` | none beyond `gfx` |
| `audio/` | `mixer` (48 kHz stereo software mixer), `cues` (cue names, sound bank), `wav` (RIFF PCM decoder), `stream_ring` (music decks) | none (portable) |
| `platform/ps5/` | `display_egl` (EGL + GL context), `pad` (`scePad*`), `audio_out` (`sceAudioOut*` thread), `system` (clock, log, splash, park/quit) | ps5-opengl SDK (EGL), libScePad, libSceUserService, libSceAudioOut, libSceSystemService, libkernel |

- **Graphics requirement.** The kit draws only through OpenGL: an EGL window surface with an OpenGL 4.6 Core context (`KIT:platform/ps5/display_egl.hpp:1,12`; `KIT:platform/ps5/display_egl.cpp:45-53,172-177`). Shaders are GLSL source strings compiled at run time with a `#version 460 core` prefix (`KIT:gfx/gl_program.cpp:17`; `KIT:gfx/gl_program.hpp:12-14`). Calls in use include `glCreateShader/glShaderSource/glCompileShader/glLinkProgram`, `glDrawArraysInstancedBaseInstance` (one call per run, `KIT:gfx/gl_batch.hpp:18-20`), `glVertexAttribDivisor`, `glBufferData/glBufferSubData` (orphaned stream buffer), framebuffers with `glRenderbufferStorageMultisample` + `glBlitFramebuffer` (`KIT:gfx/canvas.cpp:58-78`), `glCopyImageSubData`, `glScissor`, `glBlendFuncSeparate`. Textures are `GL_R8` (font atlas, `KIT:gfx/gl_batch.cpp:342`) and `GL_RGBA8` (`KIT:gfx/gl_batch.cpp:365`), single level only because mip chains leave ps5-opengl's batched fast path (`KIT:gfx/gl_batch.cpp:344`). There is no software or AGC backend. [ASSUMED: shipping code]
- **No image decoder in the kit.** `GlBatch::create_texture(width, height, rgba)` takes decoded RGBA8 (`KIT:gfx/gl_batch.hpp:37-38`). ProsperoLight decodes box art itself with static libpng 1.6.43, libjpeg-turbo 3.0.2 and libwebp 1.4.0 on its model worker and caps pixel allocation at 64 MiB (`PL:docs/ARCHITECTURE.md:55-57`; `PL:THIRD_PARTY_NOTICES.md:130-134`). Icons and controller-button glyphs are built from draw-list shapes, not bitmaps (`KIT:ui/glyphs.hpp:15-16`; `PS:app/README.md:258`).
- **stb is host-only:** `stb_truetype.h` (font baker) and `stb_image_write.h` (PC harness screenshots); neither is linked into the title (`PL:THIRD_PARTY_NOTICES.md:156-159`).

### 9.3 Fonts: the `.huifont` format and the baker

A `.huifont` is a pre-baked single-channel signed-distance-field atlas with metrics. Little-endian layout (`KIT:gfx/font_format.hpp:12-21`):

| Part | Fields | Size |
|---|---|---|
| Header | `u32 magic = 0x46505a50` ("PZPF"), `u32 version = 1`, `u16 atlas_width`, `u16 atlas_height`, `f32 pixel_size`, `f32 sdf_range`, `f32 ascent`, `f32 descent`, `f32 line_gap`, `u32 glyph_count`, `u32 kern_count` | 40 bytes (`KIT:gfx/font_format.hpp:23-40`) |
| Glyph × glyph_count, sorted by codepoint | `u32 codepoint`, `u16 x,y,w,h` (atlas rectangle), `f32 offset_x, offset_y` (quad top-left relative to pen on baseline), `f32 advance` | 24 bytes each (`:42-53`) |
| Kern × kern_count, sorted by (first, second) | `u32 first`, `u32 second`, `f32 amount` | 12 bytes each (`:55-61`) |
| Atlas | `u8[atlas_width * atlas_height]`, row-major; 128 = glyph edge, falling by `128 / sdf_range` per pixel outward | — |

Metrics are in atlas pixels at `pixel_size`; scale by `size / pixel_size`. The loader rejects a file whose length is not exactly header + tables + atlas (`KIT:gfx/font.cpp:78-81`).

- **Baker:** `PL:tools/font-baker/bake_font.cpp`, a single host C++ file using `stb_truetype`; usage `bake_font <font.ttf> <out.huifont> [pixel_size=56] [sdf_range=8] [atlas=1024]` plus, in ProsperoLight's version, a codepoint list, a glyph table and fallback fonts (`PL:tools/font-baker/bake_font.cpp:5-7`; `PL:tools/bake-fonts.sh:14-19`). `tools/bake-fonts.sh` compiles it with the host `clang++` and bakes four faces: Inter Regular 56/8, Inter SemiBold 56/8, Montserrat Medium 56/8, DejaVu Sans Mono 52/8, each into a 4096-wide atlas with ten Noto fallback subsets (`PL:tools/bake-fonts.sh:15,21-24`). Source TTFs live in `PL:third_party/fonts/`; the baked outputs are committed in `PL:assets/fonts/` (6.5 to 7.7 MB each) with the OFL/Bitstream license texts beside them.
- **Font roles are fixed:** `ui::Fonts { regular, semibold, display, mono, pixel, hand }` (`KIT:ui/fonts.hpp:31-39`). ProsperoLight loads four files and aliases `pixel = mono`, `hand = regular` (`PL:src/launcher/launcher_ps5.cpp:533-541`); ProsperoSunshine loads six, adding `press-start-2p.huifont` and `patrick-hand.huifont` from the upstream kit's assets (`PS:app/src/main.cpp:73-78`). Up to six atlases get dedicated texture units so text never breaks a batch (`KIT:gfx/draw_list.hpp:69-77`).
- **Text limits.** UTF-8 decode, per-codepoint glyph lookup by binary search, pair kerning, missing glyph replaced by `?` (`KIT:gfx/font.cpp:109-123,156-161`). There is **no shaping engine and no bidi**. ProsperoLight works around this on the build host: `tools/i18n/prepare_fonts.py` shapes fixed translated strings (Hindi, Tamil, Thai, Hebrew, Central Kurdish, with RTL visual order) into private-use glyphs; arbitrary runtime text such as host names is not shaped (`PL:tools/i18n/README.md:30-36`). CJK works only for codepoints baked into the atlas. For Pulsar's English + Turkish, Latin Extended-A in the default bake is sufficient (`PL:tools/font-baker/bake_font.cpp:47-48`).

### 9.4 Drawing model

- All layout is in a **virtual 1920×1080 canvas**; `fit_viewport` letterboxes it into the real surface (1080p, 1440p or 4K) (`KIT:gfx/draw_list.hpp:16-19,251-259`).
- `gfx::DrawList` records one frame as 96-byte instanced quads grouped into runs that share a texture and clip rectangle (`KIT:gfx/draw_list.hpp:93-121`). Primitives: rounded/gradient/bordered/chamfer/rotated rectangles, shadow, glow, circle, ring, arc, line, triangle, star, image, image with gradient tint, frosted `glass`, filled polygon, and `text` (`KIT:gfx/draw_list.hpp:138-184`). State stacks: clip, transform (scale + translate, applied on the CPU), opacity (`:187-194`). Shapes are evaluated as distance functions in one fragment shader (`KIT:gfx/draw_list.hpp:79-91`).
- `gfx::Renderer` composes layers back to front: `begin()`, `backdrop(spec)` (procedural full-screen shader: gradient, aurora, grid, stars, waves, bokeh, phosphor, paper, dots, vista, plus scanline/vignette post overlays, `KIT:gfx/backdrop_spec.hpp:15-32`), `draw(list)`, `glass()` (replays the earlier layers into a small offscreen canvas and blurs them for frosted panels), then `present(framebuffer, width, height)` (`KIT:gfx/renderer.hpp:19-28,57-64`).
- **Time model:** the app measures `dt` itself and passes it to `update`; both apps clamp it to 0.05 s (`PL:src/launcher/launcher_ps5.cpp:639-642`; `PS:app/src/main.cpp:119-122`). Motion is spring-based (`core/tween.hpp`, `ui/motion.hpp`); a theme supplies spring speed `omega` and `damping` (`KIT:ui/theme.hpp:110-111`), and `ComponentStyle::reduced_motion` snaps (`KIT:ui/components/component.hpp:88-103`). Frame pacing comes from the vsynced buffer swap.

### 9.5 Widgets, components, themes

Three levels:

1. **`ui::Painter`** (`KIT:ui/widgets.hpp:35-44,100-115`): stateless, immediate-style drawing of themed primitives: `panel`, `button`, `toggle`, `checkbox`, `radio`, `slider`, `progress`, `tabs`, `field`, `chip`, `row`, `heading/label/body` text (with `bounded_*` variants that scroll over-long text), `surface`, `well`, `focus_ring`. It takes a `Look { focus, press, disabled }` that the caller animates; it handles no input.
2. **Components** (74 headers, `KIT:ui/components.hpp:10-84`): small classes that own values, focus, springs, sounds and drawing. Every one follows five rules (`KIT:ui/components/component.hpp:10-17`): a public `style` struct seeded from a `Theme`; `set_bounds(rect)`; `handle(input, feedback)` returning an `Event` (`none, moved, changed, activated, cancelled, refused`, `:53-61`); `update(dt)`; `draw(canvas) const`, where `ui::Canvas { DrawList&, Fonts&, glass texture, time }` (`:44-50`). Inventory by purpose:
   - Structure and navigation: `layout`, `surface`, `card`, `split_view`, `scroll_area`, `grid`, `list`, `table`, `tree`, `detail_list`, `accordion`, `tabs`, `sidenav`, `breadcrumb`, `jump_bar`, `page_dots`, `carousel`, `wizard`, `timeline`, `node_map`, `calendar`.
   - Actions and value entry: `button`, `button_group`, `hold_button`, `quick_action`, `choice`, `choice_group`, `select`, `tag_select`, `stepper`, `counter`, `range_slider`, `wheel_picker`, `color_picker`, `rating`, `form`, `text_field`, `search_field`, `keyboard`, `pin_entry`, `key_binder`.
   - Overlays and status: `dialog`, `sheet`, `overlay`, `menu`, `pause_menu`, `radial`, `tooltip`, `coach_mark`, `toast`, `banner`, `notification`, `notification_bell`, `notification_center`, `unlock_popup`, `loading_screen`, `skeleton`, `progress`, `status`, `badge`, `stat`, `chart`, `hud`, `input_prompt`, `action_glyph`.
   - Content: `text_view`, `image_viewer`, `media_controls`, `profile_picker`, `inventory_grid`.
   - Plumbing: `component`, `focus_group`, `focus_frame`, `transition`, `data_common`.
3. **Themes** are plain data (`KIT:ui/theme.hpp:51-114`): palette, one of eleven surface constructions (`flat, soft, hard, neumorphic, bevel, gloss, glass, outline, glow, pixel, sketch`, `:19-32`), corner type, radii, border, focus ring, font roles, motion, sound set. Thirty are built in (`KIT:ui/theme.cpp:903-905`). ProsperoLight defines its own (`moonlight_theme()`, `PL:src/launcher/launcher_view.hpp:29-30`); ProsperoSunshine overrides theme colours per component (`PS:app/src/psapp/screen.cpp:36-45`).

There is **no retained widget tree, no screen manager and no automatic layout pass**: the app positions rectangles itself (helpers in `components/layout`, `ui/flow_layout.hpp`), keeps its own "which screen / which sheet is open" state, and routes input to the component that has focus. `focus_group` helps move focus among siblings.

### 9.6 Input model

- The platform layer produces `PadSample { u32 buttons; u8 left_x, left_y, right_x, right_y; u8 l2, r2; bool connected; u64 timestamp_us }` (`KIT:core/input.hpp:36-47`); button bits follow the `scePad` layout (`:15-34`), with bit `0x80000000` meaning the system intercepted the input.
- `InputTracker::update(samples, now_us)` folds **all** samples read since the previous frame into one `InputFrame`, so a tap shorter than a frame still registers (`KIT:core/input.hpp:126-132`). `InputFrame` carries `pressed/released/held` bitmasks of logical `Action`s (`up, down, left, right, confirm, back, north, west, page_prev (L1), page_next (R1), jump_prev (L2), jump_next (R2), menu (Options), touch, l3, r3`, `:50-69`), a navigation direction with auto-repeat (`nav`, `nav_repeat`, `nav_from_stick`), both sticks after a radial dead zone as −1..1, triggers as 0..1, `connected`, and `focus_lost` (`:85-116`). Defaults: repeat delay 350 ms, interval 110 ms, dead zone 0.16, optional Cross/Circle swap (`:118-124`).
- `focus_lost` is set when the pad disconnects or the intercepted bit is seen (`KIT:core/input.cpp:93-117`); screens should treat it as "nothing pressed".
- `hui::ps5::Pad` opens the initial user's controller and reads up to 64 buffered samples per call; it also offers `set_light_bar(r,g,b)`, `rumble(strength, seconds)` and `tick(dt)` (`KIT:platform/ps5/pad.hpp:15-17,36-42`). Only one pad, only buttons/sticks/triggers; no touch coordinates, motion, or keyboard/mouse (details of `scePad*` are in section 6).
- Components report side effects through `ui::Feedback { cues[], rumble_strength, rumble_seconds }`; the frame loop plays them (`KIT:ui/feedback.hpp:16-41`).

### 9.7 On-screen keyboard, PIN entry, text field

- `ui::Keyboard` (`KIT:ui/components/keyboard.hpp:132-160`) is a grid of keys under one gliding highlight. It **does not own the text**: characters leave through `on_text(std::string_view utf8)`, deletions through `on_backspace()`, completion through `on_done()` or `Event::activated` from `handle()`; `Event::cancelled` closes. Layouts are data (`KeyboardLayout { name, columns, rows of KeyboardKey }`), with built-ins `letters()`, `symbols()`, `numeric()` (3×4 pad) and `email()` (`:38-54`). Key kinds: character, space, shift, backspace, layout switch, done (`:19-27`). Shift has off/once/lock (`:56-61`). `KeyboardBindings::standard()` maps Square = backspace, Triangle = space, L2 = shift, R2 = layout switch; nothing is bound by default (`:63-84`). `style.max_length` plus `set_length()` let it refuse at a limit; held backspace repeats after 0.42 s every 0.09 s (`:119-123`). Latin/ASCII layouts only; no IME.
- `ui::PinEntry` (`KIT:ui/components/pin_entry.hpp:56-76,100-121`): N digit boxes, usable with the pad alone (up/down spin a digit, left/right change box, confirm advances and submits) or fed from a keyboard via `insert(char)` / `backspace()`; `value()` returns the digits; `accept()` / `reject(message)` animate the outcome; `style.masked` hides digits.
- `ui::TextField` (`KIT:ui/components/text_field.hpp:37-49`): label, value or placeholder, caret, helper/error line, optional password mask and `max_length` counter. It has no keyboard of its own: confirm returns `Event::activated` and the screen opens a `Keyboard` (or a system dialog) and feeds `insert()/backspace()/clear()`.
- In practice ProsperoSunshine uses one `Keyboard` instance for everything: letters + symbols with `max_length = 63` for names, `numeric()` with `max_length = 4` for the Moonlight PIN, rebinding R1 = symbols and R2 = Done (`PS:app/src/psapp/screen.cpp:43-45`; `PS:app/src/psapp/screen_sheets.cpp:57-70`; `PS:app/README.md:115-116`). ProsperoLight types address and port on a number pad inside the launcher (`PL:CHANGELOG.md:168`). Neither project calls `sceImeDialog*`. [MEASURED fw ?: ProsperoLight launcher tested on a PS5, `PL:CHANGELOG.md:227-230`]

### 9.8 Localisation

The kit has none; strings are whatever the app passes. ProsperoLight adds its own layer (`PL:include/i18n.hpp`, `PL:tools/i18n/`): flat UTF-8 JSON catalogs per language in `assets/locales/`, keyed by the English text, English as fallback (`PL:tools/i18n/README.md:3-4`); 31 languages (`:8-9`); "Automatic" reads the console language with `sceSystemServiceParamGetInt(1, &language)` at start (`:22-26`); printf signatures are validated before a translation is accepted (`:59-61`). Over-long labels are never truncated: they scroll at 24 virtual px/s with 2 s pauses (`:75-77`).

### 9.9 Embedding skeleton (prose)

Both apps use the same sequence (`PL:src/launcher/launcher_ps5.cpp:508-876`; `PS:app/src/main.cpp:58-178`):

1. Open `hui::ps5::Display` (EGL + GL 4.6; see 3b). ProsperoLight tries 3840×2160 when the SDK supports runtime modes, else 1920×1080; ProsperoSunshine opens 1920×1080.
2. `gfx::Renderer::init()`, then for each face read the `.huifont` file into memory, `gfx::Font::load(bytes)`, `renderer.batch().create_font_texture(font)`, and store font + texture handle in the `ui::Fonts` slot.
3. `ps5::Pad::open()`; create an `InputTracker`.
4. Create an `audio::Mixer`, start `ps5::AudioOut` on it, load an `audio::SoundBank` from `<assets>/audio/sfx`.
5. Construct the app's own screen object(s) with a reference to `ui::Fonts`.
6. Per frame: compute `dt`; `pad.read(samples[64])`; `tracker.update(...)` to get an `InputFrame`; clear `ui::Feedback`; call the screen's `update(input, dt, feedback)`; play every cue in `feedback.cues` through the sound bank; start rumble if asked and call `pad.tick(dt)`; clear the draw lists and let the screen draw into them; `renderer.begin()`, `backdrop(...)`, `draw(scene)`, `glass()`, `draw(overlay)`; bind framebuffer 0, clear, `renderer.present(0, width, height)`; `display.swap()`. After the first presented frame call `sys::hide_splash_screen()` (`PL:src/launcher/launcher_ps5.cpp:739-743`; `PS:app/src/main.cpp:164-165`).
7. Teardown in this order (ProsperoLight, before every stream): stop the model worker, `audio_out.stop()`, `pad.close()`, delete app textures, `renderer.release()`, `display.close()` (`PL:src/launcher/launcher_ps5.cpp:860-876`). ProsperoSunshine never tears down; it ends with `sys::quit()` (`PS:app/src/main.cpp:173-174`), and on fatal errors `sys::park()`.

ProsperoLight pins the screen thread to CPUs 0-1 (`0x0003`) and its network worker to the other eleven (`0x1ffc`) because console threads run FIFO without time slicing and a busy worker once froze the screen for a second (`PL:src/launcher/launcher_ps5.cpp:452-458`). [MEASURED fw ?]

### 9.10 Testing off-console

- **ProsperoLight** runs the real model + view + kit on a PC: `tools/render-launcher.sh` compiles `tools/launcher-host/*.cpp`, the launcher model and view, and every kit `.cpp` under `gfx/ ui/ core/ audio/` with the host `clang++`, links `-lEGL -lGL`, and runs it under Mesa llvmpipe with `EGL_PLATFORM=surfaceless LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe` (`PL:tools/render-launcher.sh:6-8,23-31,42,57-58`). The harness creates a surfaceless EGL OpenGL 4.5 Core context, switches the kit to `#version 450 core`, drives scripted pad input on a fixed 60 Hz clock against a fake Sunshine network, asserts behaviour and writes a PNG per state (`PL:tools/launcher-host/host_main.cpp:7-12,60-80,206,856`). `platform_host.cpp` (52 lines) replaces `platform/ps5`. `make launcher-layout-check` runs all 31 languages and fails on clipped or truncated text (`PL:tools/i18n/README.md:65-70`). This works on any Linux with Mesa, including aarch64 WSL.
- **ProsperoSunshine** tests only its non-UI logic on the PC (`conf`, `autoload`, `diag`, `web`, `settings_layout`, `io_tail`) with ASan/UBSan, no GL and no kit (`PS:app/tests/run.sh:13-21`); `SETTINGS_SVG` dumps the settings layout as an SVG (`:6,23-24`).

### 9.11 Generic versus app-specific

The vendored kit is generic: no Moonlight or Sunshine names in code, only comments that mention sibling projects. App-specific assumptions baked in: six fixed font roles, two fixed sound-set names (`paper`, `glass`, `KIT:audio/cues.hpp:75-80`), a fixed cue vocabulary (41 cues, `:22-69`), one pad of the initial user, 48 kHz stereo S16 audio with user id `0xff`, and "the display is ours" (full-screen EGL). Everything that makes an app (screens, navigation, model, i18n, artwork decoding) is outside the kit: ProsperoLight's view is 2,818 lines plus a 1,186-line model for four tabs; ProsperoSunshine's screen code is about 2,300 lines for two pages plus sheets.

### 9.12 Judgement: kit versus a minimal UI over a software framebuffer

**What the kit costs.** It cannot run without OpenGL 4.6 + EGL, which on the console exists only as the third-party **ps5-opengl SDK** (Mesa 26.2.0 + OpenGNM, statically linked `libPS5OpenGL.a`; see 3b). That brings: a pinned external binary SDK (or a 30 to 60 minute source build), AGC import stubs, a 128 MiB private heap arena with `--wrap` of the malloc family, x86_64 compiler-rt builtins, about 27 MB more `eboot.bin` (5 MB to 32 MB, `PL:CHANGELOG.md:212-213`), about five seconds of start-up (`PL:CHANGELOG.md:215`), and both projects' pipelines assume Clang 18. Most important for Pulsar: **the GL runtime and the video path cannot own the display together.** ProsperoLight destroys the whole launcher (EGL display included) before the stream opens VideoOut and rebuilds it afterwards (`PL:docs/ARCHITECTURE.md:89-99`), and its in-stream HUD and keyboard are not kit widgets at all: they are CPU-rendered Y/UV overlays with an 8×8 bitmap font composited by the AGC presenter (`PL:include/stream_overlay.hpp:22-30`; `PL:src/native_hud_font.inc`). So of the three Pulsar screens the kit can serve Hosts and Settings, not the Stream overlay.

**Effort estimate.**

| Route | Work | Estimate |
|---|---|---|
| Kit, via the upstream pipeline (ProsperoSunshine's way) | Obtain ps5-opengl SDK; stage kit + own `src/app`; write Hosts list (`list`/`card` + `status`), Settings (`form`/`select`/`stepper`/`toggle` + `keyboard`), dialogs/toasts; write a separate non-kit stream overlay; implement display hand-over around each stream | UI code 1,500 to 2,500 lines C++; 1 to 2 weeks for screens once the toolchain works; toolchain bring-up on ARM64 is the unknown (section 11) |
| Minimal immediate-mode UI on a CPU RGBA framebuffer flipped through `sceVideoOut` | Own rectangle fill, alpha blend, bitmap or pre-baked SDF text (the `.huifont` format is simple enough to reuse with a CPU rasteriser), focus list, a number pad and a small keyboard, pad reading | 1,000 to 1,500 lines (C++ or Rust); 3 to 5 days; no GL SDK, no heap arena, no Clang-18 pin; the same code can draw the in-stream overlay; looks plain (no blur, no springs unless written) |

Recommendation for a first Pulsar title: start with the software-framebuffer UI (one renderer for all three screens, no display hand-over, no third-party binary SDK, GPLv3 code fully owned). Adopt the kit later only if the visual polish is wanted and the ps5-opengl toolchain has been proven on this machine; the kit's portable parts (`core/input`, `core/tween`, `audio/mixer`, `audio/cues`, `audio/wav`, `.huifont` format and baker) are useful even without GL and are GPL-3.0-or-later.

## 10. Starting a payload from a title

Source: the ProsperoSunshine settings title (`PS:app/`). All blocking work (sockets, files) runs on one worker thread; the frame loop only reads a mutex-protected snapshot and queues jobs (`PS:app/src/psapp/host.hpp:1-10`, `PS:app/src/psapp/io.hpp:2`). The worker wakes every 2 s or when a job is queued (`PS:app/src/psapp/host.cpp:286`). Everything is plain BSD sockets and POSIX file calls; no `sceNet*`, no Sony IPC.

### 10.1 What must already run on the console

| Component | Role | Evidence |
| --- | --- | --- |
| An ELF loader listening on TCP 9021 | Receives and executes the host ELF. It is not part of either project; it executes any ELF sent to it, without authentication, from the LAN too. The Payload Manager's own autoload list loads it as a slot (`repo/elfldr@<hash>`), so on a typical console it is itself a payload started at boot. | `PS:README.md:38`, `PS:docs/security.md:42`, `PS:app/README.md:154` [MEASURED fw 13.00, 10.20: "tested versions", `PS:app/README.md:19`] |
| ShadowMountPlus | Registers the title folder from `/data/homebrew/`. | `PS:README.md:39`, `PS:app/README.md:20` |
| Payload Manager (`PLDM00001`, tested v0.6.3), its own autoload enabled | Only for "Start at boot". | `PS:app/README.md:21-22` |

### 10.2 Where the payload ELF is stored

- Inside the title: `payloads/prospero_sunshine.elf`, seen by the running app as `/app0/payloads/prospero_sunshine.elf` (`PS:app/src/psapp/host.hpp:34`, `PS:app/build.sh:103-105`).
- Working copy: `/data/prosperosunshine/prospero_sunshine.elf` (`PS:app/src/psapp/host.hpp:32`). At every app start the worker creates `/data/prosperosunshine` (mkdir each path component, then judge only by a final `stat`), compares the bundled file with the working copy (size first, then byte by byte) and, when they differ or the copy is missing, copies it through `<name>.tmp` (created with mode 0777, `fsync`) followed by `rename` (`PS:app/src/psapp/host.cpp:354-374`, `PS:app/src/psapp/io.cpp:204-245`, `:262-285`, `:299-318`). A new host build therefore ships with a new app version (`PS:app/README.md:35-38`) [MEASURED fw ?: klog line `installed the bundled host` is cited as observed behaviour, `PS:CLAUDE.md:183-185`].
- At launch the worker sends the working copy when the title can see `/data` and the file exists; otherwise it sends the bundled `/app0` copy directly (`PS:app/src/psapp/host.cpp:663-666`). So the loader does not need a filesystem path at all: the title reads the bytes and pushes them.

### 10.3 Sending the ELF to the loader (exact sequence)

`io::send_file(9021, path)` (`PS:app/src/psapp/io.cpp:482-534`) and its helper `connect_loopback` (`PS:app/src/psapp/io.cpp:54-97`):

1. `open(path, O_RDONLY)`.
2. `socket(AF_INET, SOCK_STREAM, 0)`; set `SO_NOSIGPIPE` (so a loader that closes early cannot kill the title with SIGPIPE).
3. Switch the socket to `O_NONBLOCK`, `connect` to `127.0.0.1:9021`, wait with `poll(POLLOUT)` for at most 3000 ms, then read `SO_ERROR`; restore blocking mode. `ECONNREFUSED` is reported as "no ELF loader on port 9021".
4. Loop: `read` up to 256 KiB from the file, then `send(fd, p, left, 0)` until that chunk is fully written (`EINTR` retried, any other short/negative result is an error).
5. `close` the file and the socket. Zero bytes sent is reported as "the file is empty".

Protocol facts: the stream is the **raw ELF file, nothing else** — no header, no length prefix, no terminator; the title never reads from the socket; the TCP close marks end of file (`PS:app/src/psapp/io.hpp:57`). [MEASURED fw 13.00/10.20 in the sense that "Start host"/"Restart host" were verified live on the project's consoles, `PS:docs/status-archive.md:13`; the firmware is not named on that line, the project's consoles are 13.00 and 10.20 Pro, `PS:STATUS.md:17`.]

Success is **not** taken from the loader. After the send, the worker polls the payload's own control port (`127.0.0.1:47995`) every 250 ms (connect attempt with a 250 ms timeout plus a 250 ms sleep) for up to 30 s; the launch counts as successful when a TCP connect succeeds, otherwise the error is "the host did not come up within 30 s" (`PS:app/src/psapp/host.cpp:650-675`). Before launching, `do_start` refuses when the control port already accepts ("The host is running already"), because a second copy cannot bind its ports and exits while the first keeps running (`PS:app/src/psapp/host.cpp:860-871`, `PS:README.md:58-59`; a second host logs "host ready" without holding a port, `PS:CLAUDE.md:154`).

### 10.4 Detecting, stopping and restarting the payload

There is no pid or process-name scan in the app; liveness is purely "does `127.0.0.1:47995` accept a TCP connection" (`PS:app/src/psapp/io.cpp:450-457`). Interpretation in the 2 s poll (`PS:app/src/psapp/host.cpp:489-507`): `ECONNREFUSED` means not running; connected but no usable answer within the timeout still means running (the socket serves one client at a time and may be busy with a pairing).

Control socket wire format (`PS:app/src/psapp/io.cpp:390-448`, `PS:src/control/control_server.hpp:2-57`, `PS:app/README.md:180-201`): TCP, loopback only by default (the empty file `<data>/control_lan` binds it to all interfaces for development; `PS:src/control/control_server.cpp:609-615`), no authentication, one client at a time, ASCII lines ending in `\n` (a trailing `\r` is stripped), one request line and one answer line, list answers are several `OK ...` lines closed by `END`. The app connects with a 1500 ms timeout, writes the request, then reads with `poll` in 250 ms slices until its per-request deadline; each poll round uses short separate connections.

| Request | Answer | App timeout | Use |
| --- | --- | --- | --- |
| `STATUS` | `OK running=<0\|1> app=<name> pending=<n> lan=<0\|1> address=<ip> client=<name>` | 3 s (sent together with `PAIRINGS` on one connection, read until `END`; `PS:app/src/psapp/host.cpp:491`) | running/streaming state |
| `PAIRINGS` | `OK <id> <name> <address>` per request, `END` | same | pending pairings |
| `PIN <id> <pin> [name]` | `OK paired` / `ERR ...` | 60 s (`PS:app/src/psapp/host.cpp:716`) | approve pairing |
| `CANCELPIN <id>` | `OK cancelled` / `ERR no such request` | short | deny pairing |
| `DEVICES`, `STREAMS` | `OK ...` lines, `END` | short | lists |
| `RENAME <uuid> <name>` / `UNPAIR <uuid>` / `ENDSTREAM <uuid>` | `OK renamed` / `OK removed` / `OK ended` or `ERR ...` | 5 s / 20 s / 20 s (`PS:app/src/psapp/host.cpp:769`, `:779`, `:789`) | device management |
| `WEBLOGIN [SET <user> <password>\|ON\|OFF\|FORGET]` | `OK user=<name> enabled=<0\|1>`, `OK set`, `OK on`, `OK off`, `OK forgotten`, `ERR <reason>` | short | web page login (`PS:app/src/psapp/web.hpp:34-51`) |
| `AUTOLOAD [ON\|OFF]` | `OK list=<0\|1> manager=<0\|1> slot=<0\|1>` / `ERR ...` | 3 s query, 20 s change | autoload through the host (root) |
| `REPORT` | `OK port=47996`; the host then serves `diagnostics.txt` on that port for 8 s | 1 s (`PS:app/src/psapp/host.cpp:619-625`) | report over LAN |
| `FILE STAT\|GET\|PUT ...`, `INSTALL [CHECK]` | see 10.7 | 3 s / 15 s / 30 s | file bridge when the title has no `/data` |
| `QUIT` | `OK bye`, then the host exits | 3 s | stop |

Stop (`PS:app/src/psapp/host.cpp:678-697`): send `QUIT\n`; a refused connect counts as "already stopped"; then poll until the control port no longer accepts, at most 20 s ("the host did not stop within 20 s"); then sleep a further 2 s (5 s when UPnP was enabled) because the control socket closes before the payload has released its pads and router mappings. Restart = stop, then the launch of 10.3, then re-read the files (`PS:app/src/psapp/host.cpp:880-892`). While a stream runs, the UI demands a second Cross within four seconds for Stop/Restart (`PS:app/README.md:59-61`). [MEASURED fw ?: "Restart host (Host fährt sauber herunter und startet neu)", `PS:docs/status-archive.md:13`.]

### 10.5 "Start at boot" through the Payload Manager

Facts about the manager (itsPLK/ps5-payload-manager v0.6.3; `PS:app/src/psapp/autoload.hpp:2-9`, `PS:app/README.md:149-157`): payloads live in `/data/pldmgr/payloads/<slot>/` (ELF plus `meta.json`); `/data/pldmgr/autoload.txt` is processed top to bottom at boot after `AUTOLOAD_DELAY` seconds, but only if `AUTOLOAD_ENABLED=1` in `/data/pldmgr/pldmgr_config.txt`; a line `!<ms>` is a delay, any other line names a slot (`local/<name>` or `repo/<id>@<hash>`), whose ELF the manager sends to `127.0.0.1:9021`. Absolute paths are accepted only under `/data/pldmgr` and USB drives. The manager rejects the whole file if any line exceeds 511 bytes or contains `,` or `\r`.

Enable (`PS:app/src/psapp/host.cpp:699-709`, `:950-963`; `PS:app/src/psapp/autoload.cpp:48-58`, `:87-95`):
1. Create `/data/pldmgr/payloads/local/prospero-sunshine/`, copy the working-copy ELF there as `prospero_sunshine.elf`.
2. Write `meta.json` beside it: `{"schema": 2, "kind": "local", "filename": "<elf name>", "installed_at": "<ISO-8601 UTC>", "origin": "web_upload", "origin_detail": "<app name>"}`.
3. Append the line `local/prospero-sunshine` to `autoload.txt` (only if absent; a missing trailing newline is added first) so it runs after everything already listed (kstuff, the ELF loader, ...).

Disable removes exactly that line and keeps the slot. Every file is written as `<name>.tmp` then renamed (`PS:app/src/psapp/io.cpp:175-202`). The slot copy is re-synced at app start when the list contains the slot and the bytes differ (`PS:app/src/psapp/host.cpp:376-383`). Preconditions checked: `/data/pldmgr` exists, the working-copy ELF exists (`PS:app/src/psapp/host.cpp:966-976`). [MEASURED fw ?: autoload on and off verified live with other entries left untouched, `PS:docs/status-archive.md:13`.]

Permission trap [MEASURED fw ?, reproduced by placing a uid 0 / mode 0600 file over FTP; `PS:docs/status-archive.md:125`, `PS:CHANGELOG.md:952-953`]: files the manager saves itself belong to root with mode 0600; a title runs under another uid and gets `errno 13` on `autoload.txt` (and can never read `pldmgr_config.txt`). The app then falls back to asking the running payload, which runs as root, with `AUTOLOAD ON|OFF` (`PS:app/src/psapp/host.cpp:977-990`); after the host's edit the file had mode 0666. With no host running the state is shown as "unknown". On another console of the project the file was already 0666 and the title could read it (`PS:STATUS.md:517`).

### 10.6 Other files and services the title uses

| Path / endpoint | Content | Notes |
| --- | --- | --- |
| `/data/prosperosunshine/sunshine.conf` | `key = value` lines, `#` comments | Edited line-preservingly: only known keys change, a default value removes the key, duplicates collapse onto the first line's position; written via `.tmp` + rename (`PS:app/src/psapp/conf.hpp:2-5`, `PS:app/README.md:103-105`). A file that exists but cannot be read is never overwritten (`PS:app/src/psapp/host.cpp:902-908`). The payload reads it only at start. |
| `/data/prosperosunshine/sunshine_state.json` | paired devices | scanned for `"name"` keys, not parsed as JSON (`PS:app/src/psapp/host.cpp:62-80`) |
| `/data/prosperosunshine/host_diag.log` (+ `.1`), `sunshine.log` | payload breadcrumbs and log | The log is read as a tail: seek to `size - 512 KiB - 1`, drop the first partial line (`PS:app/src/psapp/io_tail.cpp:10-43`, `PS:app/src/psapp/host.cpp:1024-1026`). |
| `/data/prosperosunshine/diagnostics.txt` | scrubbed report | Built from version, firmware (`sysctlbyname("kern.sdk_version")`, e.g. `0x13000040`; 0 when the title may not ask; `PS:app/src/psapp/io.cpp:383-388`), port probes of 9021/47995/47989, and one line per path with owner, mode and real open-for-read/open-for-write results (`PS:app/src/psapp/host.cpp:1045-1062`, `PS:app/src/psapp/io.cpp:336-381`). |
| `http://<console-ip>:47996` | the same report | Served by the payload for 8 s after each `REPORT`, because the title cannot listen (10.7). |
| `https://<console-ip>:<base port + 1>` (47990) | payload's web page | Off until a login is set over `WEBLOGIN SET`; user 1-32 chars of `[A-Za-z0-9._-]`, password 8-128 printable ASCII; never logged (`PS:app/src/psapp/web.hpp:16-39`). |
| `/data/prosperosunshine/app.quit`, `/app0/app.quit` | quit request | Checked with `stat` every 60 frames; the app unlinks the first, closes the pad and exits with `sceSystemServiceLoadExec("exit", NULL)` (`PS:app/src/main.cpp:166-176`, `PL:third_party/ps5-homebrew-ui/platform/ps5/system.cpp:65-72`). Used by unattended tests and by the payload to close the app. |
| kernel log, prefix `[PSAPP]` | app log | `sceKernelDebugOutText(0, line)`; read with klogsrv on port 3232 (`PS:app/README.md:267`, `PL:third_party/ps5-homebrew-ui/platform/ps5/system.cpp:45`). |

### 10.7 Sandbox and permission caveats for a title

- **Loopback TCP client connections work** from a title (9021, 47995, 47989 are all dialled) [MEASURED fw 13.00/10.20, see 10.3].
- **A title cannot listen on the network: `bind` fails with errno 13** (`PS:app/README.md:139-140`, `PS:CLAUDE.md:148`) [MEASURED fw ?]. Anything that must be reachable from outside has to be served by the payload.
- **`/data` is visible to this title on 13.00 and 10.20** (ShadowMountPlus-registered folder title) but the process is not root: the report prints its uid, root-only 0600 files give errno 13, `access()` answers `EPERM` even where writing is allowed (so the app probes by actually opening or creating a file), and `mkdir` on a parent such as `/data` may return an error other than `EEXIST` (`PS:app/src/psapp/io.cpp:309`, `:365-366`, `PS:app/src/psapp/host.cpp:1059`) [ASSUMED: shipping code, comments describe observed behaviour].
- **On firmware 9.60 the title's sandbox has no `/data`** [MEASURED fw 9.60 by a contributor only; not reproducible on the project's consoles: `PS:CHANGELOG.md:439-441`, `PS:README.md:33-34`, `PS:STATUS.md:936-937`]. Detection: neither `/data/homebrew` nor `/data/prosperosunshine` can be `stat`ed (`PS:app/src/psapp/io.cpp:137-141`). The app then (a) sends the bundled `/app0` ELF directly, (b) routes every `/data/...` access through the running payload: `FILE STAT <path>` → `OK file <size> <mode>` / `OK dir 0 <mode>` / `ERR missing` / `ERR denied`; `FILE GET <path> <max>` → `OK <lowercase hex>`; `FILE PUT <path> <hex>` → `OK`; `INSTALL` → `OK same` / `OK installed`, `INSTALL CHECK` → `OK same` / `OK differs` (`PS:src/control/file_bridge.hpp:2-10`, `PS:app/src/psapp/file_wire.hpp:10-41`, `PS:app/src/psapp/io.cpp:107-133`). The bridge serves a fixed list of files, only to a loopback peer. Settings, autoload and the report then need a running host.
- The title's libc has no `localtime_r` (`PS:app/src/psapp/host.cpp:60-61`); `kern.sdk_version` may be refused (returns 0).
- `scePadInit` hangs in a payload, so anything that reads the pad through `scePad*` must be a title (`PS:app/src/psapp/pad_log.hpp:2-4`) [MEASURED fw ?].
- While the payload has a session open, its virtual DualSense is attached to the same user and the title reads that pad instead of a second physical one; the app reads one pad only (`PS:app/README.md:63-67`, `PS:docs/status-archive.md:171`) [MEASURED fw ?].
- Close the title before uploading into its folder or starting another title: once, a title started while the app was still alive led to every later launch failing with `0x80940033` (ShadowMountPlus log: `launch mount unavailable ... Device busy`) until a console restart (`PS:CLAUDE.md:186-188`, `PS:docs/status-archive.md:166`) [MEASURED fw ?, seen once, cause inferred]. A launch within about a second of a title closing can be refused with the same code while ShadowMountPlus releases it (fw 10.20, ShadowMountPlus 1.7beta11; `PS:CHANGELOG.md:861-862`).
- Firmware coverage stated by the sources: 13.00 and 10.20 (PS5 Pro) tested; 9.60, 10.40, 11.40, 13.40, 13.60 only user reports (`PS:STATUS.md:17-18`, `PS:app/src/psapp/diag.cpp:213-217`).

## 11. Build recipe proposal

Everything in this section is a proposal `[ASSUMED]` unless a source is cited. Nothing here was built.

### 11.1 Starting point on this machine

Checked on 2026-11-28 (read-only):

- WSL Ubuntu, `aarch64`. LLVM 21 under `/usr/lib/llvm-21/bin` (clang, llvm-ar, llvm-nm, llvm-objcopy, no `ld.lld`). `~/ps5tc/llvm-config` answers `--bindir` with `~/ps5tc/llvmbin`, a directory of symlinks into LLVM 21 plus a working `ld.lld`; with `LLVM_CONFIG` pointing at it the SDK wrappers resolve compiler and linker (`SDK:bin/prospero-llvm-config`, `SDK:bin/prospero-lld:43-44`).
- The compiler-rt directory of that LLVM holds **only aarch64** files (`/usr/lib/llvm-21/lib/clang/21/lib/linux/libclang_rt.builtins-aarch64.a`). There is no `libclang_rt.builtins-x86_64.a`.
- Payload SDK unpacked at `~/ps5-payload-sdk` (version not recorded in the tree; ProsperoLight pins v0.42). It has every stub the plan needs except `libSceVideodec2` and `libSceMouse` (1.5).
- Docker Desktop is reachable from WSL (`docker` 29.9.3).
- Both reference checkouts are local, including ProsperoLight's host tools in `tooling/native/` (about 3,800 lines of C++20, GPL-3.0-or-later).

### 11.2 What a title build needs beyond a payload build

| Need | Payload build today | Title build |
| --- | --- | --- |
| Compile for `x86_64-sie-ps5` | `prospero-clang` | same flags (1.3 step 1) |
| Start-up code | SDK `crt1.o` | own `_start(params, teardown)` (2.1); the SDK object must not be linked |
| Link | SDK default script | own linker script with separate text / read-only / RELRO / data segments, all symbols local, `-e _start`, `--as-needed` + stub `.so` files (1.3 step 2) |
| Imports | resolved by the ELF loader at run time | must be written into the file as NID imports with module and library ids (1.3 step 3). **No tool in the payload SDK does this.** |
| Container | none | FSELF wrap (1.3 step 4). The SDK has `samples/install_app/make_fself.py`; ProsperoLight has its own writer |
| Companion module | none | `sce_module/libc.prx` (1.4) |
| Metadata | none | `sce_sys/param.json`, `icon0.png` 512x512 (1.1, 1.2) |
| Missing stubs | not needed (run-time `dlsym`) | generate `libSceVideodec2.so` (and `libSceMouse.so` if a mouse is wanted) from a C file of dummy functions (1.5) |

The converter and the companion module are the two pieces that cannot be improvised.

### 11.3 Recommended route: own build script, ProsperoLight's two host tools, no OpenGL

Target: a first title that uses the software framebuffer (3a), VideoDec2, AudioOut, scePad and sockets. No ps5-opengl, no PacBrew, no UI kit.

1. **Host tools, once.** In a scratch copy of `ProsperoLight/tooling/native/` (keep the reference checkout untouched): build static zlib 1.3.2 from the pinned tarball (no root needed; the script does `./configure --static --prefix=/usr` and `make DESTDIR=...`, `PL:tools/setup-native-dependencies.sh:106-111`), then compile `native_app_builder.cpp + self_container.cpp + elf_object.cpp + sce_module_writer.cpp` with the host `clang++ -std=c++20 -O2` against it to get `ps5-native-tool`, and `libc_builder.cpp` alone to get the runtime emitter (`PL:tools/rebuild-libc.sh:32-38`). These are ordinary host programs; aarch64 is fine. The upstream scripts add `-Werror`; drop it if Clang 21 warns.
2. **`libc.prx`, once.** Run the emitter on the two manifests and wrap the result with `ps5-native-tool self --sign` (`PL:tools/rebuild-libc.sh:40-54`). Accept the file only if its SHA-256 is `48427d4447d9b8cfa344d0f191ea8cc29ee9a25a60628180e50d161b0ca9b575` and its size 1,284,674 bytes: a matching digest means the bytes are identical to the artefact that ran on consoles, whatever host built it.
3. **Extra stubs.** Write `videodec2_stub.c` with the nine `sceVideodec2*` functions of section 4 as empty bodies; compile `-fPIC` with the PS5 target flags; link with `prospero-lld --shared -soname libSceVideodec2.prx`.
4. **Start-up object.** Write the small `_start` of 2.1 (argc at +0, argv at +8, `_init_env`, constructors, `main`, never return).
5. **Compile** C, C++ and the Rust engine (as a static library) for the PS5 target with emulated TLS, no stack protector, no PLT (1.3 step 1).
6. **Link** with `prospero-lld -T <own script> --eh-frame-hdr --version-script <all local> --exclude-libs=ALL -e _start -o app.pie start.o <objects and archives> --as-needed libSceVideodec2.so ~/ps5-payload-sdk/target/lib/*.so`. A library named `libpthread.a` must be findable because the SDK's libc++ asks for it; an archive holding one small object is enough (`PL:tools/build.sh:270-274`).
7. **Convert and wrap:** `ps5-native-tool link --in app.pie --out eboot.elf --stub-dir ~/ps5-payload-sdk/target/lib --stub libSceVideodec2.so --module-sdk 0x04000000 --companion-sdk 0x08050001`, then `ps5-native-tool self --sign --in eboot.elf --out <TITLE>/eboot.bin --magic 0x1D3D154F`; `self --inspect` prints what was written (`PL:docs/NATIVE_TOOLING.md:91-96`).
8. **Assemble** `<TITLE_ID>/{eboot.bin, sce_module/libc.prx, sce_sys/param.json, sce_sys/icon0.png, payloads/<host>.elf, licenses/}`; copy to `/data/homebrew/<TITLE_ID>/` over FTP (port 2121); let ShadowMountPlus register it (1.6).

Risks of this route, in order of likelihood:

- **LLVM 21 instead of 18.** The reference pipeline refuses anything but 18 (`PL:tools/native-toolchain.sh:8-20`). The converter reads the dynamic symbol table, relocations and segment layout that lld produced, so a newer lld may emit something it does not expect. If the converter rejects the PIE or the title does not start, repeat steps 5 to 7 inside a container with Clang/lld 18 (11.4) before suspecting anything else.
- **C library surface.** The reference pipeline does not link the SDK's `libc.a`; libc symbols bind to `libSceLibcInternal` and `libkernel` stubs, and a few functions are missing or inert in a title (1.4). The Rust engine's `std` may pull in symbols that only the payload `libc.a` provides. Expect a round of unresolved symbols and small shims.
- **Compiler-rt builtins.** If any object needs `__udivti3`, `__muloti4` or similar, the link needs `libclang_rt.builtins-x86_64.a`, which this machine lacks. It can be taken out of the amd64 package of the same LLVM version (`libclang-rt-21-dev`, unpack with `dpkg-deb -x`, no root needed). Rust brings its own builtins.
- **Licence.** `libc.prx` and the host tools are GPL-3.0-or-later; shipping the generated module inside a GPLv3 title is compatible, with attribution and source reference in `licenses/`. Using the tools does not put their code into Pulsar. If full independence is wanted later, the converter is the part to rewrite (about 900 lines for the module writer, 500 for the container, 1,000 for the runtime emitter).

### 11.4 Would the two projects' Docker images work on ARM64?

- **ProsperoLight has no Dockerfile.** Its CI runs on GitHub's x86-64 `ubuntu-24.04` runners and installs `clang-18 lld-18 llvm-18-dev ...` with apt (`PL:.github/workflows/tooling.yml:35`, `:69`).
- **ProsperoSunshine `app/Dockerfile`** is `debian:trixie` plus apt packages (`clang-18 lld-18 llvm-18 libclang-rt-18-dev ninja-build make git wget curl unzip python3 rsync xz-utils cmake g++ ffmpeg`, `PS:app/Dockerfile:4-8`). The base image and all these packages exist for `linux/arm64`, and Clang cross-compiles to x86-64 on any host, so the image builds and the compile, host-tool and FSELF stages run natively. The build still **fails on arm64 at the OpenGL link preparation**: it requires `$(clang-18 --print-resource-dir)/lib/linux/libclang_rt.builtins-x86_64.a` (`PL:tools/prepare-opengl.sh:34-38`), and the arm64 `libclang-rt-18-dev` ships only the aarch64 builtins (same situation as observed locally with LLVM 21).
- Two ways around it: (a) run the unchanged image as `--platform linux/amd64` under Docker Desktop's emulation: correct by construction but slow for a build that compiles 60,000 lines of kit code; (b) stay native and add the amd64 compiler-rt to the image (`dpkg --add-architecture amd64` and install `libclang-rt-18-dev:amd64`, or unpack that one `.deb` into the resource directory). Option (b) is the better fit if the kit is ever adopted.
- That image also expects the ps5-opengl SDK to be supplied in a Docker volume; ProsperoSunshine's build does not download it (1.10).

Use of Docker for Pulsar: a `debian:trixie` arm64 container with `clang-18 lld-18 llvm-18` is the cheapest way to get the exact LLVM 18 the reference pipeline was validated with, without root in WSL. It is only needed if the LLVM 21 link of 11.3 misbehaves, or for the kit route.

### 11.5 If the UI kit is wanted later (OpenGL route)

Add to 11.3: the ps5-opengl SDK 1.0.2 tarball, its link group (with x86-64 builtins), `--wrap` of `malloc calloc realloc free posix_memalign malloc_usable_size` into the SDK's heap arena, the runtime shims, the SDK's `libSceAgc.so` plus a generated `libSceAgcDriver.so` as import stubs, and the kit sources. The shortest way is ProsperoSunshine's: stage the upstream kit repository at its pinned commit, replace its `src/app`, run its `make app` in the Clang 18 container (1.10). Budget the display hand-over between GL and the video path (3b).

### 11.6 External artefacts

Availability was checked with HTTP HEAD requests on 2026-11-28; nothing was downloaded.

| Artefact | Version / pin | URL | Checksum (SHA-256) | Needed for | Reachable |
| --- | --- | --- | --- | --- | --- |
| PS5 payload SDK | v0.42 | `https://github.com/ps5-payload-dev/sdk/releases/download/v0.42/ps5-payload-sdk.zip` | `8cfbc7cd5811e719eb4f0c47eea668d3dc7b40bc8ab11c4a5031d40c23ec02da` (`PL:tools/setup-native-dependencies.sh:19-20`) | everything; already unpacked locally (version unverified) | yes |
| zlib | 1.3.2 | `https://zlib.net/fossils/zlib-1.3.2.tar.gz`, mirror `https://github.com/madler/zlib/releases/download/v1.3.2/zlib-1.3.2.tar.gz` | `bb329a0a2cd0274d05519d61c667c062e06990d72e125ee2dfa8de64f0119d16` | host FSELF tool | not checked |
| ProsperoLight host tools + runtime manifests | local checkout, `tooling/native/` | upstream `https://github.com/LedyBacer/ProsperoLight` | generated `libc.prx`: `48427d4447d9b8cfa344d0f191ea8cc29ee9a25a60628180e50d161b0ca9b575` | converter, FSELF, `libc.prx` | local |
| ps5-native-app-boilerplate | commit `a15ab71d1a5ba6d37c6af28f65bb51520a588005` | `https://github.com/blackbearreloaded/ps5-native-app-boilerplate` (`PL:docs/PORTING.md:3-5`) | none | origin of the pipeline; the software-framebuffer skeleton is still readable as `git show a15ab71:src/demo_renderer.cpp` in the local ProsperoLight checkout | **404** |
| ps5-opengl SDK | 1.0.2 | `https://github.com/LedyBacer/ps5-opengl/releases/download/v1.0.2/ps5-opengl-sdk-1.0.2.tar.gz` | archive `30d8e51dd062739b629346102be5932728ba714bc50b1bdcdf08306c8843d9a4`; `manifest.sha256` `0d432edc9d648d6e0cccb4d5eb3db8484f10ba4b075b5ccf23edda3251b66360` (`PL:tools/fetch-opengl-sdk.sh:12-15`) | OpenGL route only | yes (the original `blackbearreloaded/ps5-opengl` release answers 404) |
| ps5-homebrew-ui | commit `bf44d80384d5b8f8f4f213cf98d748887211328d` | `https://github.com/Phononenom/ps5-homebrew-ui` (`PS:app/build.sh:29-30`) | none (commit pin) | UI kit route only | yes |
| PacBrew ports | v0.40.2 | `https://github.com/ps5-payload-dev/pacbrew-repo/releases/download/v0.40.2/ps5-payload-dev.tar.gz` | `a85f65de418a8e6a898c6c3e3c870d50fff7618a200e4dd59ea9692af6ecec4d` (`PL:tools/setup-pacbrew-dependencies.sh:13-18`) | libcurl, libpng, libjpeg-turbo, libwebp, SDL2; not needed for the first title | yes |
| bc7enc_rdo | commit `b9438627eef73a1157e84201b6fa6eb2ffd6d9f0` | `richgel999/bc7enc_rdo` on GitHub | none | only for `pic0.dds` / `pic1.dds` backgrounds (1.10) | not checked |
| x86-64 compiler-rt builtins | same major version as the compiler in use | Debian/Ubuntu package `libclang-rt-<N>-dev`, amd64 build | distribution-signed | OpenGL route; possibly 11.3 | not checked |
| Lapy elevation helper | commit `57fcc19b7f57e46c823d6f2a6c6233ebf3288079` | `https://github.com/LedyBacer/PS5-Lapy-JB-Daemon.git` (`PL:tools/setup-native-dependencies.sh:24`, `:121`) | none | not needed: Pulsar's title stays in its sandbox (1.8) | not checked |
| GoogleTest | 1.17.0 | `https://github.com/google/googletest/archive/refs/tags/v1.17.0.tar.gz` | `65fab701d9829d38cb77c14acdc431d2108bfdbf8979e40eb8ae567edf10b27c` | ProsperoLight's host tests only | not checked |

Console-side prerequisites (not build artefacts): a jailbreak with an ELF loader on TCP 9021, ShadowMountPlus (1.7beta3 to 1.7beta11 are the versions named), an FTP server on 2121, a klog reader on 3232; optionally the Payload Manager for start-at-boot (section 10).

## 12. Open questions / things only a console test can settle

Ordered by how much each one can change the plan. "Probe" names the smallest experiment.

### 12.1 Build and launch

1. Does a title linked with **LLVM 21** (lld 21 output fed to the ProsperoLight converter) start on our firmware? Probe: hello-world title that writes one klog line and parks. If not, same sources through Clang/lld 18 in a container.
2. Does the SDK 4.x pair `0x04000000 / 0x08050001` with FSELF magic `0x1D3D154F` and the generated `libc.prx` start on **our** firmware and ShadowMountPlus version? Stated only for 6.02 / 12.20 / 12.70; ProsperoSunshine's kit-built title runs on 13.00 / 10.20, presumably with the same pair.
3. Which libc and pthread symbols does the Rust engine's `std` need that a title cannot resolve or that are inert in the shim (thread-local destructors, `pthread_once`, `getaddrinfo`, `localtime_r`, time zones)? Probe: link, list unresolved symbols, then run a thread + socket + timer smoke test on the console.
4. Is the payload SDK copy at `~/ps5-payload-sdk` v0.42 or newer, and do its `libSceVideoOut.so` / `libSceAgc*.so` stubs make ProsperoLight's own VideoOut and AGC-driver stubs unnecessary? (Local stub has 169 VideoOut names but no `sceVideoOutVrr*`.)
5. `param.json`: which bits of `attribute = 0x62000000` are actually required for plain SDR VideoOut, and is `attribute = 0` (ProsperoSunshine's value) enough for a 1080p60 SDR title that opens VideoOut itself? Which memory keys does a Games-category title need, if any? ProsperoLight ships none, the upstream kit adds `cpuPageTableSize` / `gpuPageTableSize`, and the Media-category app must use `kernel.flexibleMemorySize` instead (1.10).
6. Does ShadowMountPlus re-read a replaced `eboot.bin` on the next launch without re-registration (expected yes, since `/app0` is a live mount), and how long after closing must we wait before relaunch (`0x80940033`)?

### 12.2 Process life cycle

7. What does the title observe when the PS button is pressed, when another title is started, and when the console enters and leaves rest mode: only pad bit 31, or also VideoOut / AudioOut / socket errors? Is `sceSystemServiceGetStatus` / `ReceiveEvent` usable and needed?
8. Is `sceSystemServiceLoadExec("exit", NULL)` always accepted, and does it close sockets and the decoder cleanly, or must the app release everything first?
9. Can the title reach `/data` on our firmware without elevation (yes on 13.00 / 10.20 per ProsperoSunshine, no on 9.60, treated as no by ProsperoLight)? Under which uid/gid?

### 12.3 Display

10. Does a **continuous** CPU flip loop hold 60 Hz with two buffers (3a was only ever flipped once)? Probe: animated bar, count completed flips over 10 s from `GetFlipStatus`.
11. Is `clflush` per written line needed on type-3 (write-combining) memory, or do non-temporal stores plus `sfence` suffice? What do memory types 3 and 12 mean, and which is right for a CPU-written scanout buffer?
12. Is there a row-linear scanout layout (tiling mode 1, or the older `sceVideoOutSetBufferAttribute` / `sceVideoOutRegisterBuffers`)? It would remove the block-tile writer.
13. Real cost of CPU NV12 to tiled RGBA at 1080p60 (estimate 5 to 8 ms). Can decoder frame memory be mapped CPU-readable (`0x33`) and read without stale data?
14. Is a YCbCr scanout format reachable (`sceVideoOutAddBufferYccPrivilege` exists as an export), which would skip colour conversion?
15. Can GL (ps5-opengl) and VideoDec2 run in one process at the same time, and can decoded planes be given to GL without a copy? Neither project tried; this decides whether GLSL is a viable middle path between 3a and 3c.
16. Is there a legitimate way to produce AGC shader binaries? The ps5-opengl SDK must contain one internally, since it turns GLSL into something AGC runs; its notices list a component named "OpenGNM PSBC", whose role is a guess. Without such a tool 3c stays closed.
17. 120 Hz, VRR and HDR on firmware 13.x and on our TV; behaviour of `sceVideoOutVrr*` (not in the local stub); mode-switch settle time.
18. `sceAgcInit(8)` in a title that never starts GL, on our firmware (worked in ProsperoLight's presenter-only test builds, firmware unstated).

### 12.4 Video decode

19. Do the hand-declared struct sizes (0x48, 0x48, 0x30, 0x20, 0x38) hold on our firmware? Are there PTS / crop / picture-type fields beyond offset 0x38 in the output record?
20. Input tolerance with **Pulsar's** host encoders (NVENC, AMF, QSV, VAAPI, VideoToolbox): parameter sets only once at stream start, AUD and SEI NAL units (including our SEI recovery tag), intra-refresh instead of IDR, reference-frame invalidation, long-term references, single-slice frames. ProsperoLight only proved NVENC streams with in-band parameter sets, eight slices and IDR recovery.
21. DPB capacities above 7, and the meaning of `resource_type = 1`, `check_memory_type`, `frame_format`, and codec value `0x000EE049`.
22. Main10 sample alignment (low 10 bits versus high bits) before any HDR work.
23. Decode time with our bitrates and slice layout; single-slice 4K cost was 256 µs per KB in ProsperoLight's model, which would cap bitrate far below the 8-slice case.
24. Does VideoDec2 work at all from a payload, or only inside a title sandbox (failure `0x811d0111` on 13.60 after leaving the sandbox)?

### 12.5 Audio, input, network, threads

25. AudioOut: real blocking period of `sceAudioOutOutput` on our firmware, grains other than 256, float formats, 8-channel speaker order, end-to-end latency; what happens when two ports of type MAIN are opened in one process.
26. scePad: which pad `scePadOpen(user, 0, 0)` returns when the host payload's virtual DualSense is attached to the same user (the title would read the virtual pad); behaviour with 3 or 4 controllers; `scePadOpenExt`.
27. `sceImeDialog*`: module id, parameter layout and whether it works over a VideoOut-only title. Unexplored in both projects.
28. Sockets: do Rust `std` BSD sockets work for LAN UDP in a title (ProsperoLight used `sceNet*` for everything on the LAN, ProsperoSunshine's title used BSD calls only for loopback and a UDP connect)? Does UDP `bind` to a fixed port work (TCP listen failed with errno 13)? Multicast receive for our LAN discovery? `getaddrinfo`, `getifaddrs`, `sceNetCtlGetInfo` for link type?
29. Threads: confirm the `0x1fff` CPU mask and the 8-byte `cpuset_setaffinity` rule on our firmware; minimum sleep granularity; whether any priority API works; default stack size; confirm that naming a thread hangs, and check what the Rust runtime does for named threads on our target (on FreeBSD targets `std` names threads through `pthread_set_name_np`).

### 12.6 Payload control

30. Does the ELF loader on 9021 accept a second payload while the first runs, and does it reply or close early? Is the connection really handed to the payload as stdin/stdout on our loader build (ProsperoLight relies on it, ProsperoSunshine closes the socket after sending)?
31. Start-at-boot through the Payload Manager: ownership and mode of `/data/pldmgr/autoload.txt` on our console, and whether the title can edit it or must ask the root payload.
