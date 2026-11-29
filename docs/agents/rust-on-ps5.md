# Rust on the PS5 — what works, what had to be fixed

Measured 2026-11-28 on a PS5 with firmware **13.60** (kernel `r229358/releases/13.60`), payloads sent to the
ELF loader on port 9021 (`elfldr.elf`), SDK `ps5-payload-dev/sdk` **v0.45**, Rust nightly 1.102 (2026-11-25).

## Result

Rust **std + tokio + pulsar-core** run as a plain ELF payload. pulsar-core compiles for the PS5 target
**unchanged** (`cargo check` clean, only dead-code warnings), links (~1 MB stripped) and registers with the
official relay from the console.

| Probe | Result on 13.60 |
| --- | --- |
| threads, `Mutex`, `thread_local!` (emulated TLS) | OK, `available_parallelism` = 16 |
| `SystemTime`, `Instant` (~0.9 µs step), `thread::sleep` | OK after the `clock_nanosleep` shim |
| std UDP loopback, 1200 B | 75 k pkt/s, ~720 Mbit/s, one core |
| kqueue / mio / tokio multi-thread, tokio UDP | OK after the `fcntl` shim + FreeBSD 11 libc ABI |
| x25519 + ChaCha20-Poly1305 (1200 B) | ~4.9 Gbit/s, one core |
| Reed-Solomon RS(40+8), 1200 B shards | ~2 Gbit/s data, 4-loss reconstruct OK |
| `getaddrinfo` (tokio `lookup_host`) | OK, 178 ms first lookup |
| pulsar-core `Node::bind` + `register()` on `relay.pulsardesk.com` | ID in 57 ms, heartbeats hold it |

## The four ABI fixes (all in `ps5sys/`)

1. **Custom target** `x86_64-pulsar-ps5.json`: Rust's `x86_64-unknown-freebsd` with `"tls-model": "emulated"`
   (the payload loader does no PT_TLS; the SDK builds C with `-femulated-tls` and `libc.a` has
   `__emutls_get_address`), `cpu = znver2`, `panic = abort`. Built with `-Zbuild-std=std,panic_abort`.
2. **FreeBSD 11 libc ABI.** The PS5 libc is FreeBSD 11 (`__FreeBSD_version 1104001`, 32-bit `ino_t`). The `libc`
   crate defaults to FreeBSD 12 → 64-byte `struct kevent` against the kernel's 32-byte one: the first event of a
   batch reads right, every later one is shifted (mio's READ+WRITE registration silently loses WRITE, tokio
   sockets never wake). Fix: `RUSTFLAGS=--cfg libc_unstable_freebsd_version="11"` (the old
   `RUST_LIBC_UNSTABLE_FREEBSD_VERSION` env var is gone). Side effects handled by `build-elf.sh`:
   - libc then links the pre-ino64 entry points by symbol version (`stat@FBSD_1.0`, `fstat@…`, `kevent@…`);
     the PS5 libraries export them unversioned → `llvm-objcopy --redefine-sym` on the staticlib.
   - std assumes 64-bit `d_ino` → one-line idempotent patch of rust-src (`sys/fs/unix.rs`).
3. **`clock_nanosleep`**: the SDK `libc.a` wrapper is raw syscall 244 (added in FreeBSD 13); on the PS5 that
   slot is `nosys` → SIGSYS kills the payload on the first `thread::sleep`. `--wrap=clock_nanosleep` →
   `nanosleep` (+ `clock_gettime` for `TIMER_ABSTIME`). `tools/raw-syscalls.sh` lists every raw syscall an ELF
   links; everything else in `syscalls.o` is ≤ 549 (FreeBSD 11 numbering).
4. **`fcntl(F_DUPFD_CLOEXEC)` → EOPNOTSUPP** on the PS5 (plain `dup` works). std's `OwnedFd::try_clone` uses it;
   mio clones its kqueue for the waker → tokio's IO driver fails with "os error 45". `--wrap=fcntl` emulates it
   with `F_DUPFD` + `F_SETFD FD_CLOEXEC`.

Small gaps filled in `ps5_shims.c`: `pthread_setname_np` → `pthread_set_name_np`, `getrandom` → `arc4random_buf`,
`dl_iterate_phdr` → none (only std's backtrace symbolizer uses it). `libunwind.a` from the SDK provides `_Unwind_*`.

## Hardware encoder (Avcap2), through ProsperoSunshine's `capture.c`

`avcap-probe/` links ProsperoSunshine's capture layer (GPL-3.0-only, C) and drives it from Rust.

| | 13.60 result |
| --- | --- |
| H.264 1080p60 | **60.00 fps**, 0 frame-counter gaps, open 141 ms, decodes clean (ffmpeg: 420/420, Main L5.0) |
| capture (descriptor TSC stamp) → read | p50 17.95 ms, p99 18.6 ms, max 24 ms (≈ one frame of encode; no low-latency mode known) |
| `RequestKeyFrame` | IDR 45 ms (~3 frames) after the call |
| `SetVideoBitrate` (down to half) | works live; raising above the **opening** rate kills the channel (ProsperoSunshine) |
| HEVC 1080p / 2160p, `standard` record | refused: `OpenVideo 0x81950001` (the record validator: 13.00 field offsets) |
| HEVC 1080p60 / **2160p60**, `minimal` record (experimental switch HEVC+LARGE on) | **works**: 60.2 fps, capture→read p50 17.9 / 18.1 ms, IDR 36–38 ms after request, decodes clean after the first IDR (Main 8-bit; HDR untested) |
| Avcap2 audio, Opus 48 kHz stereo 128k, 10 ms | 100 pkt/s, 129 kbit/s — no libopus needed on the console |

`ps_capture_set_experimental([1,0,1,0,0], marker)` before opening makes `open_or_fall_back` try `minimal`
(only `cfg+0x24` = HEVC, H.264's rate fields, no encoder memory) before `full`. The opening IDR is consumed by
the first-frame check, so a stream must request an IDR right after opening.

Known limits (ProsperoSunshine `STATUS.md`): ≤ 60 fps (encoder presets 29.97/59.94 only), some titles refuse
1440p/4K, a stuck capture path (`OpenVideo` = −1) needs a console restart.

## Build

```bash
# WSL/Linux, SDK unpacked at ~/ps5-payload-sdk (v0.45, SHA-256 from ps5upload's scripts/ps5-sdk.env)
rustup toolchain install nightly --profile minimal --component rust-src
bash ps5sys/build-elf.sh probe probe/out/pulsar-probe.elf
bash avcap-probe/build.sh            # PROSPERO_SRC = ProsperoSunshine checkout
bash ps5sys/build-elf.sh core-probe core-probe/out/pulsar-core-probe.elf
```

This laptop's WSL has clang 21 but no `lld-21`: `LLVM_CONFIG=~/ps5tc/llvm-config` points the SDK at a bindir
of symlinks with swiftly's `ld.lld`. Send with ps5upload (`payloads_send`) or `prospero-deploy`; probes log to
`/data/pulsar-ps5/*.log`.
