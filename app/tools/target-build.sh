#!/usr/bin/env bash
# Target stage of build.sh: compile for x86_64-sie-ps5, build the import stubs, link the
# intermediate PIE. Called by build.sh; runs natively or, unchanged, inside the LLVM 18 container.
#
# Environment (all required):
#   LLVM_BIN     directory with clang, ld.lld
#   SDK          PS5 payload SDK root (headers in target/include, import stubs in target/lib)
#   APP          this directory's parent (src/, crt/, stubs/)
#   NATIVE       scratch copy of ProsperoLight tooling/native (ps5-pie.ld, app-symbols.map)
#   BUILD        output directory (obj/, stubs/, app.pie, app.map, sdk-stubs.txt, toolchain.txt)
#   APP_VERSION  contentVersion of the title, shown on screen with the compiler version
#   VARIANT      "terminal" (the app: src/*.c without the bring-up main, plus src/terminal/*.c)
#                or "hello" (the bring-up title: src/*.c); default terminal
# Extra objects / static libraries to link: every file in $BUILD/extra/ (build.sh copies them).

set -euo pipefail
: "${LLVM_BIN:?}" "${SDK:?}" "${APP:?}" "${NATIVE:?}" "${BUILD:?}" "${APP_VERSION:?}"

clang="$LLVM_BIN/clang"
lld="$LLVM_BIN/ld.lld"
[[ -x $clang ]] || { echo "target-build: no clang in $LLVM_BIN" >&2; exit 2; }
[[ -x $lld ]] || { echo "target-build: no ld.lld in $LLVM_BIN" >&2; exit 2; }
clang_version=$("$clang" -dumpversion)
lld_version=$("$lld" --version | head -n 1)
printf 'clang %s\n%s\n' "$clang_version" "$lld_version" > "$BUILD/toolchain.txt"

# The compiler flags of the reference pipeline (spec 1.3 step 1). No stack protector, no PLT,
# emulated TLS; the SDK tree supplies the FreeBSD/libc headers. crt1.o of the SDK is never used.
target_flags=(
    -target x86_64-sie-ps5
    -fvisibility-nodllstorageclass=default
    -isysroot "$SDK"
    -isystem "$SDK/target/include"
    -fno-stack-protector -fno-plt -femulated-tls
)
c_flags=(-std=c11 -O2 -Wall -Wextra -ffunction-sections -fdata-sections)
# What the SDK's prospero-lld wrapper adds to every link (spec 1.3 step 2).
lld_flags=(-m elf_x86_64 --eh-frame-hdr -z max-page-size=0x4000 -mllvm -emulated-tls)

rm -rf -- "$BUILD/obj" "$BUILD/stubs"
mkdir -p "$BUILD/obj" "$BUILD/stubs"

variant=${VARIANT:-terminal}
sources=("$APP/crt/start.c")
for source in "$APP"/src/*.c; do
    # main.c and net.c are the bring-up title (screen of probe results); the app has its own main.
    if [[ $variant != hello && ( $(basename "$source") == main.c || $(basename "$source") == net.c ) ]]; then continue; fi
    sources+=("$source")
done
if [[ $variant != hello ]]; then
    sources+=("$APP/src/$variant"/*.c)
fi
printf 'variant %s\n' "$variant" >> "$BUILD/toolchain.txt"

objects=()
for source in "${sources[@]}"; do
    object="$BUILD/obj/$(basename "${source%.c}").o"
    "$clang" "${target_flags[@]}" "${c_flags[@]}" -I "$APP/src" \
        "-DPULSAR_BUILD_ID=\"$APP_VERSION clang $clang_version\"" \
        -c "$source" -o "$object"
    objects+=("$object")
done

# Import stubs for system libraries the SDK lacks: one C file per library, compiled into a
# shared object whose soname is "<library>.prx". The bodies never reach the console (spec 1.5).
own_stubs=()
for source in "$APP"/stubs/*.c; do
    [[ -f $source ]] || continue
    library=$(basename "${source%.c}")
    "$clang" "${target_flags[@]}" -std=c11 -O2 -fPIC -c "$source" -o "$BUILD/obj/stub_$library.o"
    "$lld" "${lld_flags[@]}" --shared -soname "$library.prx" --hash-style=gnu \
        -o "$BUILD/stubs/$library.so" "$BUILD/obj/stub_$library.o"
    own_stubs+=("$BUILD/stubs/$library.so")
done

# SDK import stubs, in byte order. Left out on purpose:
#   libc_stub_weak, libkernel_stub_weak  duplicates of libSceLibcInternal / libkernel_web
#   libkernel_sys, libkernel_web         libkernel of system and web processes, not of a title
#   libScePosixForWebKit                 WebKit-only module (getaddrinfo, opendir, ...)
#   libmonosgen-2.0                      Mono runtime
# A symbol that only one of these has must fail the link here, not the launch on the console.
excluded=" libc_stub_weak.so libkernel_stub_weak.so libkernel_sys.so libkernel_web.so libScePosixForWebKit.so libmonosgen-2.0.so "
sdk_stubs=()
: > "$BUILD/sdk-stubs.txt"
while IFS= read -r stub; do
    [[ $excluded == *" $stub "* ]] && continue
    sdk_stubs+=("$SDK/target/lib/$stub")
    printf '%s\n' "$stub" >> "$BUILD/sdk-stubs.txt"
done < <(cd "$SDK/target/lib" && LC_ALL=C ls -1 -- *.so | LC_ALL=C sort)

extras=()
if [[ -d $BUILD/extra ]]; then
    while IFS= read -r extra; do
        extras+=("$extra")
    done < <(find "$BUILD/extra" -maxdepth 1 -type f \( -name '*.a' -o -name '*.o' \) | LC_ALL=C sort)
fi
extra_group=()
(( ${#extras[@]} == 0 )) || extra_group=(--start-group "${extras[@]}" --end-group)

# Intermediate PIE in the layout the converter expects: ProsperoLight's linker script (text,
# read-only, RELRO and data in separate page-aligned loads), every symbol local, entry _start,
# start-up object first, then --as-needed import stubs (spec 1.3 step 2). Undefined symbols
# are link errors.
"$lld" "${lld_flags[@]}" -pie \
    -T "$NATIVE/ps5-pie.ld" \
    --version-script "$NATIVE/app-symbols.map" \
    --exclude-libs=ALL \
    -e _start -Map="$BUILD/app.map" -o "$BUILD/app.pie" \
    "${objects[@]}" "${extra_group[@]}" \
    --as-needed "${own_stubs[@]}" "${sdk_stubs[@]}" \
    --hash-style=gnu
