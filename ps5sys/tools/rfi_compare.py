#!/usr/bin/env python3
"""Check the latency probe's RFI dumps: do the pictures behind each loss decode the same from
rfi-lossy.h265 (lost frames removed) as from rfi-full.h265?

Usage: rfi_compare.py <full.h265> <lossy.h265>
Losses as the probe makes them: frame 100 (1, encoder told), 200-202 (3, told), 300-302 (3, NOT told).
Decodes with +output_corrupt, as a streaming client does (ffmpeg otherwise holds back pictures whose
reference set names a missing one). Needs ffmpeg on the PATH.
"""
import subprocess
import sys

LOSSES = [(100, 1, "told"), (200, 3, "told"), (300, 3, "control")]


def md5s(path):
    run = subprocess.run(
        ["ffmpeg", "-v", "error", "-nostdin", "-flags", "+output_corrupt", "-f", "hevc", "-i", path, "-f", "framemd5", "-"],
        capture_output=True, text=True)
    frames = [line.split(",")[-1].strip() for line in run.stdout.splitlines() if line and not line.startswith("#")]
    return frames, len(run.stderr.splitlines())


def main():
    full, full_err = md5s(sys.argv[1])
    lossy, lossy_err = md5s(sys.argv[2])
    print(f"full: {len(full)} pictures, {full_err} decoder complaints; lossy: {len(lossy)} pictures, {lossy_err} complaints")
    lost = set()
    for at, count, _ in LOSSES:
        lost.update(range(at, at + count))
    kept = [i for i in range(len(full)) if i not in lost]
    if len(kept) != len(lossy):
        print(f"picture count mismatch: expected {len(kept)} from the lossy stream")
    same = [full[i] == lossy[j] for j, i in enumerate(kept[:len(lossy)])]
    for n, (at, count, kind) in enumerate(LOSSES):
        end = LOSSES[n + 1][0] if n + 1 < len(LOSSES) else len(full)
        seg = [(i, s) for i, s in zip(kept, same) if at + count <= i < end]
        bad = [i for i, s in seg if not s]
        first_good = next((i for i, s in seg if s), None)
        print(f"loss at {at} x{count} ({kind}): {len(seg) - len(bad)}/{len(seg)} pictures behind it identical; "
              f"first identical: {first_good}; first different: {bad[0] if bad else None}")
    before = [s for i, s in zip(kept, same) if i < LOSSES[0][0]]
    print(f"before the first loss: {sum(before)}/{len(before)} identical")


if __name__ == "__main__":
    main()
