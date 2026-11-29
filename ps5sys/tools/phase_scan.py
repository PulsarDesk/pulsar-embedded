#!/usr/bin/env python3
"""Analyse ps5-captest's phase scan (captest.log, mode "phase").

Each session line carries Start's return (TSC), one frame stamp (TSC) and the age at which frames became ready.
Stamps sit on the output's vsync grid. This fits that grid over all sessions and prints, per session: where
Start returned inside the vsync period and inside the frame period, which vsync parity the session captures,
and the age, sorted by Start's phase, so the rule that picks the latency step shows.

Usage: phase_scan.py <captest.log> [tsc_hz]
"""
import re
import sys

TSC_HZ = float(sys.argv[2]) if len(sys.argv) > 2 else 1596300196.0
rows = []
mode = 0
for line in open(sys.argv[1], encoding="utf-8"):
    m = re.match(r"\s*(\d+)\s+([\d.]+)\s+([\d.]+)\s+([\d.]+)\s+(0x[0-9a-f]+) start=(\d+) stamp=(\d+)", line)
    if m:
        rows.append((int(m[1]), float(m[4]), int(m[6]), int(m[7])))
        mode = int(m[5], 16)
if not rows:
    sys.exit("no session lines")
hz120 = bool(mode & 0x40)
vsync_ms = 16.683585 / (2 if hz120 else 1)
ticks_ms = TSC_HZ / 1000.0
p = vsync_ms * ticks_ms
s0 = rows[0][3]
# Fit the vsync period: stamps are whole vsyncs apart.
for _ in range(3):
    pts = [(round((s - s0) / p), s - s0) for _, _, _, s in rows]
    num = sum(n * d for n, d in pts)
    den = sum(n * n for n, _ in pts)
    if den:
        p = num / den
resid = [abs((s - s0) - round((s - s0) / p) * p) / ticks_ms for _, _, _, s in rows]
print(f"output mode {mode:#x} ({'120' if hz120 else '60'} Hz), fitted vsync {p / ticks_ms:.6f} ms, stamps off the grid: max {max(resid):.3f} ms")
frame = 2 * p if hz120 else p
out = []
for i, ready, start, stamp in rows:
    n = round((stamp - s0) / p)
    ph_vsync = ((start - s0) % p) / ticks_ms
    ph_frame = ((start - s0) % frame) / ticks_ms
    out.append((ph_frame, ph_vsync, n % 2, ready, i))
out.sort()
print("start phase in frame (ms) | in vsync (ms) | captured parity | ready age (ms) | session")
for ph_frame, ph_vsync, parity, ready, i in out:
    print(f"{ph_frame:8.2f} {ph_vsync:8.2f}   {parity}   {ready:6.2f}   {i}")
steps = sorted(set(round(r[3], 0) for r in out))
print("steps:", steps)
