#!/usr/bin/env bash
# Build the latency probe ELF. PROSPERO_SRC = a ProsperoSunshine checkout (GPL-3.0-only).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
: "${PS5_PAYLOAD_SDK:=$HOME/ps5-payload-sdk}"
: "${PROSPERO_SRC:=$HERE/../../../ProsperoSunshine}"
OBJ="${CARGO_TARGET_DIR:-$HOME/.cache/pulsar-ps5-target}/pscap-ext"
mkdir -p "$OBJ"
CC=("$PS5_PAYLOAD_SDK/bin/prospero-clang" -std=gnu17 -O2 -I"$PROSPERO_SRC/src" -I"$PROSPERO_SRC/src/platform/ps5")
"${CC[@]}" -c "$HERE/capture_ext.c" -o "$OBJ/capture_ext.o"
for f in ra_resolve.c diag.c; do
	"${CC[@]}" -c "$PROSPERO_SRC/src/platform/ps5/$f" -o "$OBJ/${f%.c}.o"
done
bash "$HERE/../ps5sys/build-elf.sh" "$HERE" "$HERE/out/pulsar-latency-probe.elf" "$OBJ/capture_ext.o" "$OBJ/ra_resolve.o" "$OBJ/diag.o"
