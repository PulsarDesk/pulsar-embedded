#!/usr/bin/env bash
# CI (Ubuntu runner): everything the PS5 build needs, in the places the build scripts look by default.
#
#   tools/ci/setup-ps5-toolchain.sh
#
# Installs / fetches:
#   - LLVM 21 (clang, lld, llvm-ar …) from apt.llvm.org: the payload SDK's wrappers and app/build.sh use it
#     (the maintainer builds with LLVM 21 too)
#   - the PS5 payload SDK (ps5-payload-dev/sdk release $PS5_SDK_TAG, asset ps5-payload-sdk.zip) -> ~/ps5-payload-sdk
#   - nightly Rust with rust-src (ps5sys/build-elf.sh builds std for the PS5 target)
#   - the ProsperoLight checkout app/tools/setup.sh reads its PIE -> FSELF tools from (pinned commit), then runs
#     app/tools/setup.sh (cache ~/.cache/pulsar-ps5-app)
#   - libopus for the PS5 (ps5sys/build-opus.sh -> ~/.cache/pulsar-ps5-opus/libopus-ps5.a)
#
# Environment: PS5_SDK_TAG (default v0.50), PROSPEROLIGHT_COMMIT (default the commit the maintainer built with).
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
: "${PS5_SDK_TAG:=v0.50}"
: "${PROSPEROLIGHT_COMMIT:=df9ba57c6ec296d9905e7580a1f4b2812e054f57}"
: "${LLVM_MAJOR:=21}"

say() { printf '==> %s\n' "$*"; }

say "LLVM $LLVM_MAJOR"
if ! command -v "clang-$LLVM_MAJOR" >/dev/null 2>&1; then
	curl -sSfL -o /tmp/llvm.sh https://apt.llvm.org/llvm.sh
	sudo bash /tmp/llvm.sh "$LLVM_MAJOR"
fi
sudo apt-get install -y "lld-$LLVM_MAJOR" "llvm-$LLVM_MAJOR" "clang-$LLVM_MAJOR" unzip zip python3 >/dev/null
# The SDK's prospero-llvm-config looks for llvm-config-NN on PATH; app/build.sh takes LLVM_CONFIG.
echo "LLVM_CONFIG=/usr/bin/llvm-config-$LLVM_MAJOR" >> "${GITHUB_ENV:-/dev/null}"

say "PS5 payload SDK $PS5_SDK_TAG"
if [[ ! -x $HOME/ps5-payload-sdk/bin/prospero-clang ]]; then
	curl -sSfL -o /tmp/ps5-payload-sdk.zip \
		"https://github.com/ps5-payload-dev/sdk/releases/download/$PS5_SDK_TAG/ps5-payload-sdk.zip"
	rm -rf "$HOME/ps5-payload-sdk"
	unzip -q /tmp/ps5-payload-sdk.zip -d "$HOME"
fi
"$HOME/ps5-payload-sdk/bin/prospero-llvm-config" --version

say "nightly Rust + rust-src"
rustup toolchain install "$(tr -d '[:space:]' < "$(dirname "${BASH_SOURCE[0]}")/../../ps5sys/rust-nightly")" --profile minimal --component rust-src

say "ProsperoLight $PROSPEROLIGHT_COMMIT (PIE -> FSELF tools for the title)"
pl="$HOME/ProsperoLight"
if [[ ! -d $pl/.git ]]; then
	git clone -q https://github.com/LedyBacer/ProsperoLight "$pl"
fi
git -C "$pl" fetch -q origin "$PROSPEROLIGHT_COMMIT" || true
git -C "$pl" checkout -q "$PROSPEROLIGHT_COMMIT"
PROSPEROLIGHT_SRC="$pl" HOST_CXX="clang++-$LLVM_MAJOR" bash "$repo/app/tools/setup.sh"

say "libopus for the PS5"
bash "$repo/ps5sys/build-opus.sh"
