#!/usr/bin/env bash
# Build a Rust staticlib crate into a PS5 ELF payload (Linux/WSL host).
#
#   build-elf.sh <crate-dir> <out.elf> [extra C sources / objects / linker args …]
#
# The crate must be `crate-type = ["staticlib"]` and export `pulsar_main` (called by ps5_main.c).
# CARGO_FEATURE_ARGS (optional) goes to cargo as is, e.g. "--no-default-features --features offline".
# Needs the PS5 payload SDK ($PS5_PAYLOAD_SDK, default ~/ps5-payload-sdk) and nightly + rust-src.
#
# What makes Rust std work on the PS5 (all measured on FW 13.60, docs/agents/rust-on-ps5.md):
#  - custom target: the FreeBSD target with emulated TLS (the payload loader has no PT_TLS);
#  - libc's FreeBSD 11 ABI (cfg libc_unstable_freebsd_version="11"): 32-byte kevent, old stat;
#    its versioned names (stat@FBSD_1.0 …) are renamed to the unversioned PS5 exports;
#  - ps5_shims.c: clock_nanosleep and fcntl(F_DUPFD_CLOEXEC) emulated, futimens and
#    fdatasync on older calls, small libc gaps filled.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
CRATE="$(cd "$1" && pwd)"
OUT="$2"
shift 2
: "${PS5_PAYLOAD_SDK:=$HOME/ps5-payload-sdk}"
export PS5_PAYLOAD_SDK
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/pulsar-ps5-target}"
export RUSTFLAGS="${RUSTFLAGS:-} --cfg libc_unstable_freebsd_version=\"11\""
BIN="$("$PS5_PAYLOAD_SDK/bin/prospero-llvm-config" --bindir)"
# C code in dependencies (ring, for the updater's TLS) is built with the SDK's clang for a FreeBSD target and
# the SDK's headers; the host's default cc does not know the target.
export CC_x86_64_pulsar_ps5="${CC_x86_64_pulsar_ps5:-$BIN/clang}"
export AR_x86_64_pulsar_ps5="${AR_x86_64_pulsar_ps5:-$BIN/llvm-ar}"
export CFLAGS_x86_64_pulsar_ps5="${CFLAGS_x86_64_pulsar_ps5:---target=x86_64-pc-freebsd12-elf -isystem $PS5_PAYLOAD_SDK/target/include -fPIC}"

# std assumes FreeBSD 12+ (64-bit d_ino); widen the FreeBSD 11 field. Idempotent.
# The pinned nightly (ps5sys/rust-nightly): the JSON target spec follows rustc's unstable format, which a newer
# nightly may reject (nightly 2026-12 wanted metadata.standard_library_support). Override with PULSAR_RUST_NIGHTLY.
NIGHTLY="${PULSAR_RUST_NIGHTLY:-$(tr -d '[:space:]' < "$HERE/rust-nightly")}"
STD_FS="$(rustc +"$NIGHTLY" --print sysroot)/lib/rustlib/src/rust/library/std/src/sys/fs/unix.rs"
sed -i 's|d_ino: (\*entry_ptr).d_fileno,|d_ino: (*entry_ptr).d_fileno as u64,|' "$STD_FS"

NAME_RAW="$(python3 -c 'import sys,tomllib; print(tomllib.load(open(sys.argv[1],"rb"))["package"]["name"])' "$CRATE/Cargo.toml")"
NAME="${NAME_RAW//-/_}"
# The build id the title compares with the payload already running (ps5/host/build.rs).
export PULSAR_BUILD_ID="${PULSAR_BUILD_ID:-$(date +%s)}"
(cd "$CRATE" && cargo +"$NIGHTLY" build --release -p "$NAME_RAW" ${CARGO_FEATURE_ARGS:-} 	-Zbuild-std=std,panic_abort -Zjson-target-spec 	--target "$HERE/x86_64-pulsar-ps5.json")

LIB_SRC="$CARGO_TARGET_DIR/x86_64-pulsar-ps5/release/lib$NAME.a"
LIB="$CARGO_TARGET_DIR/lib$NAME.ps5.a"
REDEF=()
for sym in $("$BIN/llvm-nm" -u "$LIB_SRC" 2>/dev/null | awk '{print $NF}' | grep '@FBSD_' | sort -u); do
	REDEF+=(--redefine-sym "$sym=${sym%@*}")
done
cp "$LIB_SRC" "$LIB"
if [ ${#REDEF[@]} -gt 0 ]; then "$BIN/llvm-objcopy" "${REDEF[@]}" "$LIB"; fi

mkdir -p "$(dirname "$OUT")"
"$PS5_PAYLOAD_SDK/bin/prospero-clang" -O2 -Wall -o "$OUT" \
	"$HERE/ps5_main.c" "$HERE/ps5_shims.c" "$@" "$LIB" \
	-lpthread -lunwind -Wl,--wrap=clock_nanosleep -Wl,--wrap=fcntl \
	-Wl,--wrap=futimens -Wl,--wrap=fdatasync
cp "$OUT" "$OUT.debug"
"$PS5_PAYLOAD_SDK/bin/prospero-strip" "$OUT"
ls -la "$OUT"
