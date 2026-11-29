#!/usr/bin/env bash
# Build libopus (decoder for the app's audio from hosts without uncompressed audio) for the PS5 payload.
#
#   build-opus.sh            -> ~/.cache/pulsar-ps5-opus/libopus-ps5.a
#
# Source: opus 1.5.2 from downloads.xiph.org (BSD 3-clause), checked against the digest below. Plain C, float
# build, no assembly, no configure run: the three source lists of the release are compiled as they are.
set -euo pipefail
: "${PS5_PAYLOAD_SDK:=$HOME/ps5-payload-sdk}"
CACHE="${PULSAR_PS5_OPUS_CACHE:-$HOME/.cache/pulsar-ps5-opus}"
VERSION=1.5.2
SHA256=65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1
TARBALL="$CACHE/opus-$VERSION.tar.gz"
OUT="$CACHE/libopus-ps5.a"

mkdir -p "$CACHE"
if [[ ! -f $TARBALL ]]; then
	curl -sSfL -o "$TARBALL" "https://downloads.xiph.org/releases/opus/opus-$VERSION.tar.gz"
fi
printf '%s  %s\n' "$SHA256" "$TARBALL" | sha256sum --check --strict --quiet
rm -rf "$CACHE/src" "$CACHE/obj"
mkdir -p "$CACHE/src" "$CACHE/obj"
tar -xzf "$TARBALL" -C "$CACHE/src" --strip-components=1
cd "$CACHE/src"

# The file lists of the release: "NAME = a.c \" continued lines.
list() { awk -v want="$2" '
	$1 == want && $2 == "=" { on = 1; sub(/^[^=]*=/, "") }
	on { line = $0; cont = (line ~ /\\$/); gsub(/\\$/, "", line); n = split(line, f, " "); for (i = 1; i <= n; i++) if (f[i] ~ /\.c$/) print f[i]; if (!cont) on = 0 }
' "$1"; }
sources=()
while IFS= read -r f; do sources+=("$f"); done < <(
	list celt_sources.mk CELT_SOURCES
	list silk_sources.mk SILK_SOURCES
	list silk_sources.mk SILK_SOURCES_FLOAT
	list opus_sources.mk OPUS_SOURCES
	list opus_sources.mk OPUS_SOURCES_FLOAT
)
[[ ${#sources[@]} -gt 100 ]] || { echo "build-opus: only ${#sources[@]} sources found" >&2; exit 2; }

CC="$PS5_PAYLOAD_SDK/bin/prospero-clang"
BIN="$("$PS5_PAYLOAD_SDK/bin/prospero-llvm-config" --bindir)"
objects=()
for f in "${sources[@]}"; do
	o="$CACHE/obj/$(echo "$f" | tr '/' '_' | sed 's/\.c$/.o/')"
	"$CC" -O2 -fPIC -w -DOPUS_BUILD -DUSE_ALLOCA -DHAVE_LRINT -DHAVE_LRINTF -DPACKAGE_VERSION="\"$VERSION\"" \
		-Iinclude -Icelt -Isilk -Isilk/float -I. -c "$f" -o "$o"
	objects+=("$o")
done
rm -f "$OUT"
"$BIN/llvm-ar" rcs "$OUT" "${objects[@]}"
ls -la "$OUT"
echo "${#sources[@]} sources"
