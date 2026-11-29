#!/usr/bin/env bash
# Pulsar PS5 title: host-side tests (run in WSL / Linux; no console, no PS5 toolchain needed).
#
#   test_tile   the tiling-mode-0 pixel equation and the dirty-rectangle blit
#   test_gfx    the 8x16 bitmap font renderer, fills, damage list
#   test_log    the log ring and the log file writer
#   test_pad    controller logic with scripted samples
#   test_convert  the app's colour conversion into the tiled buffer, pixel by pixel (scalar code on a non-x86
#               host; the SSSE3 code needs an x86-64 build: docker run --platform linux/amd64 ... cc -mssse3)
#   sim         the whole title with every console call replaced by a model: after each flip
#               the tiled scanout buffer must equal the application's back buffer; call-order
#               rules of the display path; start-up, 120 Hz toggle, exit. Writes sample
#               frames to build/tests/sim/frame-*.png (PPM if ffmpeg is missing).
#
# Environment: HOST_CC (default: first of /usr/lib/llvm-21/bin/clang, clang, cc, gcc).
# Tests are built with AddressSanitizer + UBSan when the compiler has them.

set -euo pipefail

app=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
out="$app/build/tests"
rm -rf -- "$out"
mkdir -p "$out/sim" "$out/data"

cc=${HOST_CC:-}
if [[ -z $cc ]]; then
    for candidate in /usr/lib/llvm-21/bin/clang clang cc gcc; do
        if command -v "$candidate" >/dev/null 2>&1; then cc=$candidate; break; fi
    done
fi
[[ -n $cc ]] || { echo "test: no host C compiler" >&2; exit 2; }

flags=(-std=c11 -D_DEFAULT_SOURCE -O1 -g -Wall -Wextra -Werror)
printf 'int main(void){return 0;}\n' > "$out/probe.c"
if "$cc" -fsanitize=address,undefined -fno-sanitize-recover=undefined "$out/probe.c" -o "$out/probe" 2>/dev/null && "$out/probe"; then
    flags+=(-fsanitize=address,undefined -fno-sanitize-recover=undefined)
    sanitizers="with ASan + UBSan"
else
    sanitizers="without sanitizers"
fi
echo "host compiler: $cc ($("$cc" --version | head -n 1)), $sanitizers"

src="$app/src"
tests="$app/tests"
# The log paths of the title are replaced: one that cannot be written, one fresh directory.
log_paths=("-DLOG_PATH_SANDBOX=\"/proc/pulsar-no-such-dir/pulsar-app.log\"" "-DLOG_DIR_DATA=\"$out/data\"")

"$cc" "${flags[@]}" "$tests/test_tile.c" "$src/tile.c" -o "$out/test_tile"
"$cc" "${flags[@]}" "$tests/test_gfx.c" "$src/gfx.c" -o "$out/test_gfx"
"$cc" "${flags[@]}" "${log_paths[@]}" "$tests/test_log.c" "$src/log.c" -o "$out/test_log"
"$cc" "${flags[@]}" "${log_paths[@]}" "$tests/test_pad.c" "$src/pad.c" "$src/log.c" -o "$out/test_pad"
"$cc" "${flags[@]}" -O2 "$tests/test_convert.c" "$src/terminal/convert.c" -o "$out/test_convert"
"$cc" "${flags[@]}" "${log_paths[@]}" "-DSIM_OUTPUT_DIR=\"$out/sim\"" '-DPULSAR_BUILD_ID="host simulator"' \
    "$tests/sim.c" "$src"/*.c -Wl,--wrap=clock_gettime -Wl,--wrap=display_present -o "$out/sim_title"

failed=0
for test in test_tile test_gfx test_log test_pad test_convert; do
    "$out/$test" || failed=1
done
rm -rf -- "$out/data"
mkdir -p "$out/data"
if "$out/sim_title" > "$out/sim/klog.txt" 2>&1; then
    tail -n 1 "$out/sim/klog.txt"
else
    failed=1
    echo "sim: FAILED (log: $out/sim/klog.txt)"
    grep -E 'FAILED|stale|ERROR|runtime error' "$out/sim/klog.txt" | head -n 20 || true
fi
if command -v ffmpeg >/dev/null 2>&1; then
    for picture in "$out"/sim/frame-*.ppm; do
        [[ -f $picture ]] || continue
        ffmpeg -v error -y -i "$picture" "${picture%.ppm}.png" && rm -f -- "$picture"
    done
fi
cp "$out/data/app.log" "$out/sim/app.log" 2>/dev/null || true

if (( failed )); then
    echo "TESTS FAILED"
    exit 1
fi
echo "all host tests passed (sample frames and logs: $out/sim)"
