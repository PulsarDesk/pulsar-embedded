#!/usr/bin/env bash
# CI: build the PS5 release with a version from semantic-release, and package it.
#
#   tools/ci/build-release.sh <version> <out-dir>
#
# <version> is x.y.z (semantic-release's next version). Writes into <out-dir>:
#   pulsar-ps5-v<version>.zip   the application folder PPSA78572/ (eboot.bin, sce_sys/, sce_module/, payloads/host.elf …)
#   host.elf                    the payload alone (send it to an ELF loader to host without the app)
#   pulsar-app-installer-online.elf   installs the app from one payload (downloads the latest signed release)
#   pulsar-app-installer-offline.elf  installs the app from one payload (carries this release's app; no network)
#   app/<asset name>            every file of the application folder as its own asset, for the in-app updater
#                               (make-update.py lists them in update.json; the names are the paths with / -> __)
#
# The version goes in twice: PULSAR_VERSION for the payload's build (ps5/host reads it at build time) and the
# title's param.json contentVersion (NN.NNN.NNN), which the build stamps into the title. Nothing is committed.
set -euo pipefail

version=${1:?version}
out=${2:?out-dir}
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
[[ $version =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] || { echo "not x.y.z: $version" >&2; exit 2; }
major=${BASH_REMATCH[1]} minor=${BASH_REMATCH[2]} patch=${BASH_REMATCH[3]}
mkdir -p "$out"
out=$(cd "$out" && pwd)

# The title's version (build-time edit of the checkout; never committed).
content=$(printf '%02d.%03d.%03d' "$major" "$minor" "$patch")
python3 - "$repo/app/sce_sys/param.in.json" "$content" <<'PY'
import json, sys
path, content = sys.argv[1], sys.argv[2]
with open(path, encoding="utf-8") as f:
    param = json.load(f)
param["contentVersion"] = content
with open(path, "w", encoding="utf-8") as f:
    json.dump(param, f, ensure_ascii=False, indent=2)
    f.write("\n")
print("param.json contentVersion", content)
PY

# The payload.
export PULSAR_VERSION="$version"
PULSAR_BUILD_ID="$(date +%s)"
export PULSAR_BUILD_ID
opus="$HOME/.cache/pulsar-ps5-opus/libopus-ps5.a"
(cd "$repo" && bash ps5sys/build-elf.sh ps5/host ps5/host/out/host.elf -lSceUserService "$opus")
(cd "$repo" && bash ps5sys/build-elf.sh ps5/installer ps5/installer/out/pulsar-app-installer-online.elf)
mkdir -p "$repo/app/payloads"
cp "$repo/ps5/host/out/host.elf" "$repo/app/payloads/host.elf"

# The title (its folder ships the payload above in payloads/).
(cd "$repo/app" && bash build.sh)
title=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["titleId"])' "$repo/app/sce_sys/param.in.json")
folder="$repo/app/out/$title"
[[ -f $folder/eboot.bin && -f $folder/payloads/host.elf ]] || { echo "application folder incomplete: $folder" >&2; exit 2; }

# Assets.
cp "$repo/ps5/host/out/host.elf" "$out/host.elf"
cp "$repo/ps5/installer/out/pulsar-app-installer-online.elf" "$out/pulsar-app-installer-online.elf"
(cd "$repo/app/out" && zip -qr "$out/pulsar-ps5-v$version.zip" "$title")
# The offline installer carries the archive above (its build reads PULSAR_APP_ZIP).
(cd "$repo" && PULSAR_APP_ZIP="$out/pulsar-ps5-v$version.zip" CARGO_FEATURE_ARGS="--no-default-features --features offline" 	bash ps5sys/build-elf.sh ps5/installer ps5/installer/out/pulsar-app-installer-offline.elf)
cp "$repo/ps5/installer/out/pulsar-app-installer-offline.elf" "$out/pulsar-app-installer-offline.elf"
mkdir -p "$out/app"
(cd "$folder" && find . -type f | sed 's|^\./||' | LC_ALL=C sort) | while IFS= read -r rel; do
	[[ $rel != *__* ]] || { echo "a file name holds __ (the asset naming needs it free): $rel" >&2; exit 2; }
	cp "$folder/$rel" "$out/app/app__${rel//\//__}"
done
ls -la "$out" "$out/app"
