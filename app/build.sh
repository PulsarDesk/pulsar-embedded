#!/usr/bin/env bash
# Pulsar PS5 title: build the application folder out/<TITLE_ID>/ (run in WSL / Linux).
#
#   bash build.sh [extra.a | extra.o ...]
#
# Stages (docs/spec/ps5-app-native.md sections 1.3 and 11.3):
#   1. compile  crt/start.c and src/*.c for x86_64-sie-ps5           (tools/target-build.sh)
#   2. stubs    stubs/*.c -> build/stubs/<lib>.so, soname <lib>.prx   (tools/target-build.sh)
#   3. link     intermediate PIE build/app.pie                        (tools/target-build.sh)
#   4. check    every import resolves to a stub of the right module   (tools/inspect.py imports)
#   5. convert  PIE -> PS5 ELF build/eboot.elf                        (ps5-native-tool link)
#   6. wrap     PS5 ELF -> FSELF out/<TITLE_ID>/eboot.bin             (ps5-native-tool self --sign)
#   7. assemble sce_module/libc.prx, sce_sys/, payloads/, LICENSES.md
#   8. report   size, self --inspect, structure and imported modules of the final eboot.bin
#
# Extra objects and static libraries on the command line are linked after the application
# objects (for example the Rust engine built as a static library).
#
# Environment:
#   USE_DOCKER_LLVM18=1   run stages 1-3 with Clang/lld 18 in a debian:trixie container
#                         (the LLVM version the reference pipeline was validated with)
#   LLVM_CONFIG           llvm-config of the native LLVM (default ~/ps5tc/llvm-config if present,
#                         else llvm-config); its --bindir must hold clang and ld.lld
#   OUT_DIR               where the application folder goes (default ./out)
#   VARIANT               terminal (default: the app) or hello (the bring-up title)
#   PS5_PAYLOAD_SDK       payload SDK root (default ~/ps5-payload-sdk)
#   PULSAR_PS5_APP_CACHE  cache written by tools/setup.sh (default ~/.cache/pulsar-ps5-app)

set -euo pipefail

app=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
cache=${PULSAR_PS5_APP_CACHE:-$HOME/.cache/pulsar-ps5-app}
sdk=${PS5_PAYLOAD_SDK:-$HOME/ps5-payload-sdk}
native="$cache/pl-native"
tool="$cache/bin/ps5-native-tool"
build="$app/build"

# SDK declaration written into the executable. 4.x is the pair the companion module was
# validated with (spec 1.3); it is unrelated to sdkVersion in param.json.
module_sdk=0x04000000
companion_sdk=0x08050001
fself_magic=0x1D3D154F
libc_prx_sha256=48427d4447d9b8cfa344d0f191ea8cc29ee9a25a60628180e50d161b0ca9b575

say() { printf '==> %s\n' "$*"; }
die() { printf 'build: %s\n' "$*" >&2; exit 2; }

[[ -x $tool && -f $native/ps5-pie.ld && -f $cache/runtime/libc.prx ]] ||
    die "host tools missing in $cache; run: bash tools/setup.sh"
[[ -d $sdk/target/lib && -d $sdk/target/include ]] || die "PS5 payload SDK not found at $sdk (set PS5_PAYLOAD_SDK)"
command -v python3 >/dev/null || die "python3 is required"
printf '%s  %s\n' "$libc_prx_sha256" "$cache/runtime/libc.prx" | sha256sum --check --strict --quiet ||
    die "libc.prx in the cache does not have the pinned digest; run tools/setup.sh again"

# ---- metadata checks -------------------------------------------------------------------------
read -r title_id app_version < <(python3 - "$app/sce_sys/param.in.json" "$app/sce_sys/icon0.png" <<'PY'
import json, re, struct, sys

with open(sys.argv[1], encoding="utf-8") as source:
    param = json.load(source)
title = param.get("titleId", "")
if not re.fullmatch(r"PPSA\d{5}", title):
    sys.exit("param.json: titleId must be PPSA plus five digits")
if param.get("conceptId") != title[4:]:
    sys.exit("param.json: conceptId must be the digits of titleId")
content = param.get("contentId", "")
if not re.fullmatch(r"[A-Z]{2}\d{4}-" + title + r"_00-[A-Z0-9]{16}", content):
    sys.exit("param.json: contentId must be XXnnnn-<titleId>_00-<16 characters A-Z0-9>")
if not re.fullmatch(r"\d{2}\.\d{3}\.\d{3}", param.get("contentVersion", "")):
    sys.exit("param.json: contentVersion must be NN.NNN.NNN")
if not re.fullmatch(r"\d{2}\.\d{2}", param.get("masterVersion", "")):
    sys.exit("param.json: masterVersion must be NN.NN")
if not isinstance(param.get("downloadDataSize"), int) or param["downloadDataSize"] <= 0:
    sys.exit("param.json: downloadDataSize must be positive, or /download0 does not exist")
localized = param.get("localizedParameters", {})
if not localized.get(localized.get("defaultLanguage", ""), {}).get("titleName", "").strip():
    sys.exit("param.json: the default language needs a titleName")
if param.get("applicationCategoryType") == 65536 and "kernel" not in param:
    sys.exit("param.json: a media title needs kernel.flexibleMemorySize")
with open(sys.argv[2], "rb") as source:
    icon = source.read(24)
if icon[:8] != b"\x89PNG\r\n\x1a\n" or struct.unpack(">II", icon[16:24]) != (512, 512):
    sys.exit("sce_sys/icon0.png must be a 512x512 PNG")
print(title, param["contentVersion"])
PY
) || die "metadata check failed"
[[ -n ${title_id:-} ]] || die "metadata check failed"
out="${OUT_DIR:-$app/out}/$title_id"

# ---- stages 1-3: compile, stubs, link ----------------------------------------------------------
rm -rf -- "$build/obj" "$build/stubs" "$build/extra" "$build"/app.* "$build"/eboot.* "$build"/*.txt
mkdir -p "$build/extra"
for extra in "$@"; do
    [[ -f $extra && ($extra == *.a || $extra == *.o) ]] || die "not a static library or object: $extra"
    cp -- "$extra" "$build/extra/"
done

if [[ ${USE_DOCKER_LLVM18:-0} == 1 ]]; then
    image=pulsar-ps5-llvm18:1
    # Docker Desktop without WSL integration is still reachable as docker.exe. It cannot mount
    # paths of this distribution, so nothing is mounted: inputs go in and results come back
    # as tar streams, which works with every kind of Docker.
    if docker info >/dev/null 2>&1; then
        docker=docker
    elif command -v docker.exe >/dev/null 2>&1 && docker.exe info >/dev/null 2>&1; then
        docker=docker.exe
    else
        die "USE_DOCKER_LLVM18=1 needs a running Docker (docker or docker.exe)"
    fi
    if ! "$docker" image inspect "$image" >/dev/null 2>&1; then
        say "building container image $image (debian:trixie + clang-18 lld-18 llvm-18)"
        "$docker" build -q -t "$image" - < "$app/tools/llvm18.Dockerfile" >/dev/null
    fi
    say "compile + link: Clang/lld 18 in container $image (via $docker)"
    mapfile -t sdk_stub_files < <(cd "$sdk" && LC_ALL=C ls -1 target/lib/*.so)
    inputs=(-C "$app" crt src stubs tools/target-build.sh build/extra)
    inputs+=(-C "$sdk" target/include "${sdk_stub_files[@]}")
    inputs+=(-C "$native" ps5-pie.ld app-symbols.map)
    tar -c "${inputs[@]}" |
        "$docker" run --rm -i \
            -e LLVM_BIN=/usr/lib/llvm-18/bin -e SDK=/work -e APP=/work -e NATIVE=/work \
            -e BUILD=/work/build -e APP_VERSION="$app_version" -e VARIANT="${VARIANT:-terminal}" "$image" bash -c '
                set -euo pipefail
                mkdir /work && tar -x -C /work && cd /work
                bash tools/target-build.sh >&2
                tar -c -C /work/build app.pie app.map sdk-stubs.txt toolchain.txt obj stubs' |
        tar -x -C "$build"
else
    llvm_config=${LLVM_CONFIG:-}
    if [[ -z $llvm_config ]]; then
        if [[ -x $HOME/ps5tc/llvm-config ]]; then llvm_config=$HOME/ps5tc/llvm-config; else llvm_config=llvm-config; fi
    fi
    command -v "$llvm_config" >/dev/null || die "llvm-config not found (set LLVM_CONFIG)"
    llvm_bin=$("$llvm_config" --bindir)
    say "compile + link: native LLVM in $llvm_bin"
    LLVM_BIN="$llvm_bin" SDK="$sdk" APP="$app" NATIVE="$native" BUILD="$build" APP_VERSION="$app_version" \
        VARIANT="${VARIANT:-terminal}" bash "$app/tools/target-build.sh"
fi
say "toolchain: $(tr '\n' ';' < "$build/toolchain.txt")"
if grep -q 'crt1\.o' "$build/app.map"; then die "the link pulled in the payload SDK's crt1.o"; fi

# ---- stage 4: imports --------------------------------------------------------------------------
stubs=()
for stub in "$build"/stubs/*.so; do [[ -f $stub ]] && stubs+=("$stub"); done
while IFS= read -r name; do stubs+=("$sdk/target/lib/$name"); done < "$build/sdk-stubs.txt"
python3 "$app/tools/inspect.py" imports "$build/app.pie" "${stubs[@]}"

# ---- stages 5-6: convert and wrap ----------------------------------------------------------------
stub_options=()
for stub in "${stubs[@]}"; do stub_options+=(--stub "$stub"); done
"$tool" link --in "$build/app.pie" --out "$build/eboot.elf" "${stub_options[@]}" \
    --module-sdk "$module_sdk" --companion-sdk "$companion_sdk" --file-name eboot.elf
rm -rf -- "$out"
mkdir -p "$out/sce_sys" "$out/sce_module"
"$tool" self --sign --in "$build/eboot.elf" --out "$out/eboot.bin" --magic "$fself_magic"

# ---- stage 7: the application folder --------------------------------------------------------------
cp "$cache/runtime/libc.prx" "$out/sce_module/libc.prx"
# The committed template is param.in.json, so the homebrew catalog reads the release's real contentVersion
# from the shipped .zip instead of the template's (tools/ci/build-release.sh stamps it).
cp "$app/sce_sys/param.in.json" "$out/sce_sys/param.json"
cp "$app/sce_sys/icon0.png" "$out/sce_sys/"
cp "$app/LICENSES.md" "$out/LICENSES.md"
# Payload ELFs the title will send to the ELF loader (the Pulsar host), if any are staged.
[[ ! -d $app/payloads ]] || cp -R "$app/payloads" "$out/payloads"

# ---- stage 8: report on the final artefact --------------------------------------------------------
say "final eboot.bin: $(stat -c %s "$out/eboot.bin") bytes, sha256 $(sha256sum "$out/eboot.bin" | cut -d ' ' -f 1)"
"$tool" self --inspect --file "$out/eboot.bin"
# The structure report reads what is really inside the container: the ELF extracted from it
# (program headers and loadable contents; the container does not store the unmapped notes).
"$tool" self --extract --file "$out/eboot.bin" --out "$build/eboot.extracted.elf" >/dev/null
python3 "$app/tools/inspect.py" eboot "$build/eboot.extracted.elf"
"$tool" self --inspect --file "$out/sce_module/libc.prx"

say "application folder: $out"
(cd "$out" && find . -type f -printf '%10s  %p\n' | LC_ALL=C sort -k 2)
