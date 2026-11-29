#!/usr/bin/env bash
# Pulsar PS5 title: one-time host set-up (run in WSL / Linux, no root needed).
#
# Builds into the cache (default ~/.cache/pulsar-ps5-app):
#   pl-native/         scratch copy of ProsperoLight/tooling/native (LF line ends)
#   zlib/              static zlib 1.3.2, from the pinned tarball
#   bin/ps5-native-tool   PIE -> PS5 ELF converter and FSELF writer
#   bin/libc-builder      emitter of the companion runtime module
#   runtime/libc.prx      the companion module; accepted only with the pinned digest
#
# The ProsperoLight checkout is read, never written.
#
# Environment:
#   PROSPEROLIGHT_SRC   ProsperoLight checkout   (default $HOME/ProsperoLight)
#   PULSAR_PS5_APP_CACHE  cache directory        (default ~/.cache/pulsar-ps5-app)
#   HOST_CXX            host C++20 compiler      (default: first working of clang++-18,
#                                                 /usr/lib/llvm-21/bin/clang++, clang++, g++)
#   PL_ALLOW_UNPINNED=1 accept tool sources that differ from tools/prosperolight-native.sha256

set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
pl_src=${PROSPEROLIGHT_SRC:-$HOME/ProsperoLight}
cache=${PULSAR_PS5_APP_CACHE:-$HOME/.cache/pulsar-ps5-app}

zlib_version=1.3.2
zlib_sha256=bb329a0a2cd0274d05519d61c667c062e06990d72e125ee2dfa8de64f0119d16
zlib_urls=(
    "https://zlib.net/fossils/zlib-$zlib_version.tar.gz"
    "https://github.com/madler/zlib/releases/download/v$zlib_version/zlib-$zlib_version.tar.gz"
)

# Digests of the companion module (ProsperoLight tools/rebuild-libc.sh, docs/RUNTIME_SHIM.md).
libc_raw_sha256=db857be710957014a8528ff8b08c0406f70ecd99e291f799f43c6ff82fa84d6c
libc_prx_sha256=48427d4447d9b8cfa344d0f191ea8cc29ee9a25a60628180e50d161b0ca9b575
libc_prx_size=1284674

say() { printf '==> %s\n' "$*"; }
die() { printf 'setup: %s\n' "$*" >&2; exit 2; }

for tool in sha256sum tar make cmp sed; do
    command -v "$tool" >/dev/null || die "missing required command: $tool"
done
[[ -d $pl_src/tooling/native/runtime ]] || die "ProsperoLight checkout not found at $pl_src (set PROSPEROLIGHT_SRC)"

# ---- host C++ compiler ---------------------------------------------------------------------
pick_cxx() {
    local probe="$cache/tmp/probe.cpp" candidate
    mkdir -p "$cache/tmp"
    printf '%s\n' '#include <span>' '#include <charconv>' '#include <filesystem>' '#include <vector>' \
        'int main(){std::vector<int> v{1};std::span<int> s{v};return s.size()==1&&!std::filesystem::current_path().empty()?0:1;}' \
        > "$probe"
    for candidate in ${HOST_CXX:+"$HOST_CXX"} clang++-18 /usr/lib/llvm-21/bin/clang++ clang++ g++; do
        command -v "$candidate" >/dev/null 2>&1 || continue
        if "$candidate" -std=c++20 -O2 "$probe" -o "$cache/tmp/probe" 2>/dev/null && "$cache/tmp/probe"; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}
mkdir -p "$cache"
cxx=$(pick_cxx) || die "no working C++20 host compiler (tried HOST_CXX, clang++-18, llvm-21 clang++, clang++, g++)"
say "host C++ compiler: $cxx ($("$cxx" --version | head -n 1))"

# ---- scratch copy of the ProsperoLight tools -------------------------------------------------
native="$cache/pl-native"
rm -rf -- "$native"
mkdir -p "$native"
cp -R "$pl_src/tooling/native/." "$native/"
# A Windows checkout holds some of these files with CRLF line ends; the content git tracks is LF.
find "$native" -type f \( -name '*.cpp' -o -name '*.hpp' -o -name '*.txt' -o -name '*.ld' -o -name '*.map' \) \
    -exec sed -i 's/\r$//' {} +
commit=unknown
if [[ -f $pl_src/.git/HEAD ]]; then
    head_ref=$(sed 's/\r$//' "$pl_src/.git/HEAD")
    if [[ $head_ref == "ref: "* ]]; then
        ref_file="$pl_src/.git/${head_ref#ref: }"
        if [[ -f $ref_file ]]; then
            commit=$(sed 's/\r$//' "$ref_file")
        elif [[ -f $pl_src/.git/packed-refs ]]; then
            commit=$(sed 's/\r$//' "$pl_src/.git/packed-refs" | awk -v r="${head_ref#ref: }" '$2 == r { print $1 }')
        fi
    else
        commit=$head_ref
    fi
fi
printf 'source: %s\ncommit: %s\n' "$pl_src/tooling/native" "$commit" > "$native/.source"
say "ProsperoLight tools copied to $native (checkout commit $commit)"
if (cd "$native" && sha256sum --check --strict --quiet "$here/prosperolight-native.sha256"); then
    say "tool sources match tools/prosperolight-native.sha256"
elif [[ ${PL_ALLOW_UNPINNED:-0} == 1 ]]; then
    say "WARNING: tool sources differ from the pinned list (PL_ALLOW_UNPINNED=1, continuing)"
else
    die "tool sources differ from tools/prosperolight-native.sha256 (other ProsperoLight version?); set PL_ALLOW_UNPINNED=1 to try anyway"
fi

# ---- static zlib -------------------------------------------------------------------------
zlib_dir="$cache/zlib"
zlib_tar="$cache/dl/zlib-$zlib_version.tar.gz"
zlib_root="$zlib_dir/root"
zlib_lib="$zlib_root/usr/lib/libz.a"
check_zlib_tar() { printf '%s  %s\n' "$zlib_sha256" "$1" | sha256sum --check --strict --quiet >/dev/null 2>&1; }
if [[ ! -f $zlib_lib || ! -f $zlib_root/usr/include/zlib.h || $(cat "$zlib_dir/.version" 2>/dev/null) != "$zlib_version" ]]; then
    mkdir -p "$cache/dl"
    if [[ -f $zlib_tar ]] && ! check_zlib_tar "$zlib_tar"; then rm -f -- "$zlib_tar"; fi
    if [[ ! -f $zlib_tar ]]; then
        for url in "${zlib_urls[@]}"; do
            say "downloading $url"
            if command -v curl >/dev/null; then
                curl -fsSL --max-time 120 -A pulsar-ps5-setup "$url" -o "$zlib_tar.part" || true
            else
                wget -q --timeout=60 --tries=1 "$url" -O "$zlib_tar.part" || true
            fi
            if [[ -s $zlib_tar.part ]] && check_zlib_tar "$zlib_tar.part"; then
                mv "$zlib_tar.part" "$zlib_tar"
                break
            fi
            say "download failed or digest mismatch: $url"
            rm -f -- "$zlib_tar.part"
        done
    fi
    [[ -f $zlib_tar ]] || die "could not download zlib $zlib_version with SHA-256 $zlib_sha256"
    check_zlib_tar "$zlib_tar" || die "zlib tarball digest mismatch"
    say "zlib tarball verified: $zlib_sha256"
    rm -rf -- "$zlib_dir"
    mkdir -p "$zlib_dir/src"
    tar -xzf "$zlib_tar" -C "$zlib_dir/src" --strip-components=1
    cc=$(command -v clang || command -v cc || command -v gcc) || die "no C compiler for zlib"
    ar=$(command -v llvm-ar || command -v ar) || die "no archiver for zlib"
    ranlib=$(command -v llvm-ranlib || command -v ranlib) || die "no ranlib for zlib"
    (
        cd "$zlib_dir/src"
        CC="$cc" AR="$ar" RANLIB="$ranlib" ./configure --static --prefix=/usr
        make -j "$(nproc 2>/dev/null || echo 2)" CC="$cc" AR="$ar" RANLIB="$ranlib"
        make DESTDIR="$zlib_root" install
    ) > "$zlib_dir/build.log" 2>&1 || { tail -n 30 "$zlib_dir/build.log" >&2; die "zlib build failed (log: $zlib_dir/build.log)"; }
    printf '%s\n' "$zlib_version" > "$zlib_dir/.version"
    say "built static zlib $zlib_version"
else
    say "static zlib $zlib_version already built"
fi
[[ -f $zlib_lib ]] || die "libz.a missing after build"

# ---- the two host tools ----------------------------------------------------------------------
bin="$cache/bin"
mkdir -p "$bin"
# Upstream compiles with -Werror on Clang 18; a newer compiler may add warnings, so try strict first.
compile_tool() {
    local output=$1
    shift
    if ! "$cxx" -std=c++20 -O2 -Wall -Wextra -Werror "$@" -o "$output" 2> "$cache/tmp/cxx.log"; then
        say "note: $(basename "$output") does not build with -Werror on this compiler; retrying without"
        "$cxx" -std=c++20 -O2 -Wall -Wextra "$@" -o "$output" 2> "$cache/tmp/cxx.log" ||
            { cat "$cache/tmp/cxx.log" >&2; die "cannot build $(basename "$output")"; }
    fi
}
compile_tool "$bin/libc-builder" "$native/libc_builder.cpp"
compile_tool "$bin/ps5-native-tool" -I "$zlib_root/usr/include" \
    "$native/native_app_builder.cpp" "$native/self_container.cpp" \
    "$native/elf_object.cpp" "$native/sce_module_writer.cpp" "$zlib_lib"
say "built $bin/ps5-native-tool and $bin/libc-builder"

# ---- companion module libc.prx ---------------------------------------------------------------
work="$cache/tmp/libc"
rm -rf -- "$work"
mkdir -p "$work" "$cache/runtime"
for copy in a b; do
    "$bin/libc-builder" "$native/runtime/api-surface.txt" "$native/runtime/imports.txt" \
        "$work/libc-$copy.raw.elf" > /dev/null
done
cmp --silent "$work/libc-a.raw.elf" "$work/libc-b.raw.elf" || die "libc emitter is not deterministic"
raw_hash=$(sha256sum "$work/libc-a.raw.elf" | cut -d ' ' -f 1)
[[ $raw_hash == "$libc_raw_sha256" ]] || die "raw libc digest mismatch: got $raw_hash, want $libc_raw_sha256"
# No --magic here: the companion module carries the tool's default container magic (0xEEF51454),
# exactly as ProsperoLight's rebuild-libc.sh produces it.
"$bin/ps5-native-tool" self --sign --in "$work/libc-a.raw.elf" --out "$work/libc.prx" > /dev/null
prx_hash=$(sha256sum "$work/libc.prx" | cut -d ' ' -f 1)
prx_size=$(stat -c %s "$work/libc.prx")
[[ $prx_hash == "$libc_prx_sha256" ]] || die "libc.prx digest mismatch: got $prx_hash, want $libc_prx_sha256"
[[ $prx_size == "$libc_prx_size" ]] || die "libc.prx size mismatch: got $prx_size, want $libc_prx_size"
cp "$work/libc.prx" "$cache/runtime/libc.prx"
say "libc.prx verified: sha256 $prx_hash, $prx_size bytes (raw ELF $raw_hash)"
"$bin/ps5-native-tool" self --inspect --file "$cache/runtime/libc.prx"

rm -rf -- "$cache/tmp"
say "set-up complete: $cache"
