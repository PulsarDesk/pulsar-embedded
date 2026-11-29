#!/usr/bin/env bash
# Optional toolchain proof: rebuild ProsperoLight's hello-world skeleton and compare digests.
#
# ProsperoLight commit a15ab71 is the software-framebuffer hello world that was started on
# consoles (firmware 6.02 and 12.70); its docs/NATIVE_TOOLING.md records the digests of the
# tested files. This script takes that commit's sources with `git archive` (the checkout is
# only read), builds that commit's host tools with this machine's host compiler, compiles and
# links the skeleton with the chosen LLVM against the local payload SDK, and prints the
# digests next to the recorded ones.
#
#   bash tools/verify-reference.sh docker    Clang/lld 18 container: all four digests match
#   bash tools/verify-reference.sh native    native LLVM: the two libc digests match, the
#                                            executable differs (other compiler version)
#
# A match with "docker" proves that the host tools built here, the container toolchain and the
# local SDK produce, byte for byte, an executable that ran on consoles. Needs tools/setup.sh
# to have run (zlib) and, for "docker", the image build.sh creates.
# Environment: PROSPEROLIGHT_SRC, PS5_PAYLOAD_SDK, PULSAR_PS5_APP_CACHE, LLVM_CONFIG as elsewhere.

set -euo pipefail

mode=${1:-docker}
[[ $mode == docker || $mode == native ]] || { echo "usage: verify-reference.sh [docker|native]" >&2; exit 2; }
pl_src=${PROSPEROLIGHT_SRC:-$HOME/ProsperoLight}
cache=${PULSAR_PS5_APP_CACHE:-$HOME/.cache/pulsar-ps5-app}
sdk=${PS5_PAYLOAD_SDK:-$HOME/ps5-payload-sdk}
commit=a15ab71d1a5ba6d37c6af28f65bb51520a588005
work="$cache/reference-skeleton"

# Recorded by ProsperoLight at that commit (docs/NATIVE_TOOLING.md, tools/rebuild-libc.sh).
want_libc_raw=8ee6e124993e1af26420cb455890fd002f5d6c7e78883c860ce45734e7d002bb
want_libc_prx=e6ff45d16adf687855cc3b33b0c8a4132b6504360b221e0a34c7e99fb3ba0036
want_eboot_elf=6198c82adf9d59f2ae14de4e1410e2482376afc9f9ee148f3d8cf406a952c0ff
want_eboot_bin=d791f65c5a62aec4d70c4e9c6b8b0baeeefbf51a41dd774287e1353f66af2966

[[ -f $cache/zlib/root/usr/lib/libz.a ]] || { echo "verify-reference: run tools/setup.sh first" >&2; exit 2; }
rm -rf -- "$work"
mkdir -p "$work/tree" "$work/out"
git -c safe.directory="$pl_src" -C "$pl_src" archive --format=tar "$commit" src tooling | tar -x -C "$work/tree"
find "$work/tree" -type f \( -name '*.cpp' -o -name '*.hpp' -o -name '*.txt' -o -name '*.ld' -o -name '*.map' \) \
    -exec sed -i 's/\r$//' {} +
native="$work/tree/tooling/native"

cxx=${HOST_CXX:-$(command -v /usr/lib/llvm-21/bin/clang++ || command -v clang++ || command -v g++)}
"$cxx" -std=c++20 -O2 "$native/libc_builder.cpp" -o "$work/out/libc-builder"
"$cxx" -std=c++20 -O2 -I "$cache/zlib/root/usr/include" \
    "$native/native_app_builder.cpp" "$native/self_container.cpp" "$native/elf_object.cpp" \
    "$native/sce_module_writer.cpp" "$cache/zlib/root/usr/lib/libz.a" -o "$work/out/tool"
"$work/out/libc-builder" "$native/runtime/api-surface.txt" "$native/runtime/imports.txt" "$work/out/libc.raw.elf" >/dev/null
"$work/out/tool" self --sign --in "$work/out/libc.raw.elf" --out "$work/out/libc.prx" >/dev/null

# Compile + link exactly as that commit's tools/build.sh does (C++20, its own crt and
# new/delete bridge, every SDK stub in byte order after --as-needed).
cat > "$work/target.sh" <<'EOS'
set -euo pipefail
clang=$LLVM_BIN/clang
flags=(-target x86_64-sie-ps5 -fvisibility-nodllstorageclass=default -isysroot "$SDK"
    -isystem "$SDK/target/include/c++/v1" -isystem "$SDK/target/include"
    -fno-stack-protector -fno-plt -femulated-tls
    -std=c++20 -O2 -Wall -Wextra -ffunction-sections -fdata-sections -fno-exceptions -fno-rtti)
mkdir -p "$OUT/obj"
objects=()
while IFS= read -r source; do
    object="$OUT/obj/$(basename "$source").o"
    "$clang" "${flags[@]}" -c "$source" -o "$object"
    objects+=("$object")
done < <(printf '%s\n' "$TREE/tooling/native/app_crt.cpp" "$TREE/tooling/native/app_cpp_runtime.cpp"; LC_ALL=C ls -1 "$TREE"/src/*.cpp | LC_ALL=C sort)
stubs=()
while IFS= read -r stub; do stubs+=("$SDK/target/lib/$stub"); done < <(cd "$SDK/target/lib" && LC_ALL=C ls -1 -- *.so | LC_ALL=C sort)
"$LLVM_BIN/ld.lld" -m elf_x86_64 -pie --eh-frame-hdr -z max-page-size=0x4000 -mllvm -emulated-tls \
    -T "$TREE/tooling/native/ps5-pie.ld" --version-script "$TREE/tooling/native/app-symbols.map" \
    -e _start -o "$OUT/llvm-pie.elf" "${objects[@]}" --as-needed "${stubs[@]}" --hash-style=gnu
"$clang" --version | head -n 1 >&2
EOS

if [[ $mode == docker ]]; then
    if docker info >/dev/null 2>&1; then docker=docker; else docker=docker.exe; fi
    "$docker" image inspect pulsar-ps5-llvm18:1 >/dev/null 2>&1 ||
        "$docker" build -q -t pulsar-ps5-llvm18:1 - < "$(dirname -- "${BASH_SOURCE[0]}")/llvm18.Dockerfile" >/dev/null
    mapfile -t sdk_stubs < <(cd "$sdk" && LC_ALL=C ls -1 target/lib/*.so)
    tar -c -C "$work" tree target.sh -C "$sdk" target/include "${sdk_stubs[@]}" |
        "$docker" run --rm -i -e LLVM_BIN=/usr/lib/llvm-18/bin -e SDK=/w -e TREE=/w/tree -e OUT=/w/out \
            pulsar-ps5-llvm18:1 bash -c 'mkdir /w && tar -x -C /w && cd /w && bash target.sh && tar -c -C /w/out llvm-pie.elf' |
        tar -x -C "$work/out"
else
    llvm_config=${LLVM_CONFIG:-$HOME/ps5tc/llvm-config}
    LLVM_BIN=$("$llvm_config" --bindir) SDK="$sdk" TREE="$work/tree" OUT="$work/out" bash "$work/target.sh"
fi
"$work/out/tool" link --in "$work/out/llvm-pie.elf" --out "$work/out/eboot.elf" --stub-dir "$sdk/target/lib" \
    --module-sdk 0x02000009 --companion-sdk 0x08050001 --file-name eboot.elf >/dev/null
"$work/out/tool" self --sign --in "$work/out/eboot.elf" --out "$work/out/eboot.bin" --magic 0x1D3D154F >/dev/null

mismatches=0
compare() {
    local got
    got=$(sha256sum "$2" | cut -d ' ' -f 1)
    if [[ $got == "$3" ]]; then
        printf '%-10s MATCH   %s\n' "$1" "$got"
    else
        printf '%-10s differs %s (recorded %s)\n' "$1" "$got" "$3"
        mismatches=$((mismatches + 1))
    fi
}
compare "libc raw" "$work/out/libc.raw.elf" "$want_libc_raw"
compare "libc.prx" "$work/out/libc.prx" "$want_libc_prx"
compare "eboot.elf" "$work/out/eboot.elf" "$want_eboot_elf"
compare "eboot.bin" "$work/out/eboot.bin" "$want_eboot_bin"
rm -rf -- "$work"
if [[ $mode == docker && $mismatches != 0 ]]; then
    echo "verify-reference: the container toolchain does NOT reproduce the reference artefact" >&2
    exit 1
fi
echo "verify-reference ($mode): $mismatches of 4 digests differ"
