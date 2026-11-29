#!/usr/bin/env bash
# Regenerate sce_sys/icon0.png (512x512, 8-bit RGB) from the Pulsar desktop app icon.
#
# The desktop icon is a rounded square on a transparent background. The console tile is a
# full square, so the icon is laid over a 512x512 square of the same indigo gradient
# (top-left 105,81,238 to bottom-right 75,56,202, sampled from the icon): no dark corners.
#
# Usage: bash tools/make-icon.sh [source.png]
# Default source: ../../pulsar-desktop/src-tauri/icons/icon.png (512x512 RGBA brand mark).
# The result is committed; the build only checks its size.

set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
app=$(dirname -- "$here")
source_png=${1:-$app/../../pulsar-desktop/src-tauri/icons/icon.png}
output="$app/sce_sys/icon0.png"

command -v ffmpeg >/dev/null || { echo "make-icon: ffmpeg is required" >&2; exit 2; }
[[ -f $source_png ]] || { echo "make-icon: source icon not found: $source_png" >&2; exit 2; }

ffmpeg -v error -y \
    -f lavfi -i "gradients=s=512x512:c0=0x6951EE:c1=0x4B38CA:x0=0:y0=0:x1=511:y1=511:d=1:r=1" \
    -i "$source_png" \
    -filter_complex "[1:v]scale=512:512:flags=lanczos[mark];[0:v][mark]overlay=format=auto,format=rgb24" \
    -frames:v 1 -update 1 "$output"
echo "wrote $output"
