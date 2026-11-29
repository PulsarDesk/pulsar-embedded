#!/usr/bin/env bash
# List the raw-syscall wrappers from the SDK's libc.a (syscalls.o) that an ELF links in.
# The PS5 kernel is FreeBSD 11: a wrapper for a newer syscall number crashes the payload.
# Usage: raw-syscalls.sh <unstripped.elf>
set -euo pipefail
ELF="$1"
SDK="${PS5_PAYLOAD_SDK:-$HOME/ps5-payload-sdk}"
OBJDUMP="${OBJDUMP:-/usr/lib/llvm-21/bin/llvm-objdump}"
NM="${NM:-/usr/lib/llvm-21/bin/llvm-nm}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
(cd "$tmp" && ar x "$SDK/target/lib/libc.a" syscalls.o)
"$OBJDUMP" -d "$tmp/syscalls.o" | awk '
	/^[0-9a-f]+ </ { name = $2; gsub(/[<>:]/, "", name) }
	/movq\t\$0x/ && name != "" { match($0, /\$0x[0-9a-f]+/); printf "%s %d\n", name, strtonum(substr($0, RSTART + 1, RLENGTH - 1)); name = "" }
' | sort -k2 -n > "$tmp/sys.txt"
"$NM" "$ELF" | awk '{print $NF}' | sort -u > "$tmp/syms.txt"
while read -r f num; do
	grep -qx "$f" "$tmp/syms.txt" && echo "$num $f"
done < "$tmp/sys.txt"
