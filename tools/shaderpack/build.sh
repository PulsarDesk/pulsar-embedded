#!/usr/bin/env bash
# Pulsar PS5: the title's GPU shaders (app/shaders/*.comp) into app/src/terminal/shaders/*.h. Run in WSL.
#
#   GLSLANG    glslang (GLSL to SPIR-V), default: glslang on PATH
#   PSBC_DIR   an opengnm-psbc tree with the ps5-opengl PS5 patch, built for the host (libpsbc.a), default
#              ~/psbc-work/third_party/opengnm-psbc (see docs/agents/gpu.md)
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
root=$(cd -- "$here/../.." && pwd)
psbc=${PSBC_DIR:-$HOME/psbc-work/third_party/opengnm-psbc}
glslang=${GLSLANG:-glslang}
out=$root/app/build/shaders
mkdir -p "$out" "$root/app/src/terminal/shaders"

g++ -O1 -o "$out/shaderpack" -x c "$here/shaderpack.c" -x c "$here/ps5_agc_package.c" \
    -I"$here" -I"$psbc/libpsbc" "$psbc/libpsbc.a" -pthread -lm

for comp in "$root"/app/shaders/*.comp; do
    name=$(basename "$comp" .comp)
    buffers=$(grep -c 'buffer [A-Z]' "$comp")
    "$glslang" -V --target-env vulkan1.1 -S comp "$comp" -o "$out/$name.spv"
    "$out/shaderpack" "$name" "$out/$name.spv" "$buffers" "$root/app/src/terminal/shaders/$name.h"
done
