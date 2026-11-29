#!/usr/bin/env python3
"""Checks the sound testclient recorded: wraps `audio.opus.bin` (u16 length + Opus packet, repeated) into an Ogg
file, decodes it with ffmpeg and measures two tones per channel in 100 ms windows.

    opus_check.py <audio.opus.bin> [left_hz right_hz]     (default 440 880)

Prints the level of each tone on each channel and how many windows miss it: a steady tone and no missing window
means the sound path has no gaps and no swapped channels.
"""
import math
import struct
import subprocess
import sys
import tempfile


def crc_table():
    table = []
    for i in range(256):
        r = i << 24
        for _ in range(8):
            r = ((r << 1) ^ 0x04C11DB7) & 0xFFFFFFFF if r & 0x80000000 else (r << 1) & 0xFFFFFFFF
        table.append(r)
    return table


TABLE = crc_table()


def page(serial, sequence, granule, packet, flags):
    segments = []
    n = len(packet)
    while n >= 255:
        segments.append(255)
        n -= 255
    segments.append(n)
    head = struct.pack("<4sBBqIII", b"OggS", 0, flags, granule, serial, sequence, 0) + bytes([len(segments)]) + bytes(segments)
    data = head + packet
    crc = 0
    for b in data:
        crc = ((crc << 8) & 0xFFFFFFFF) ^ TABLE[((crc >> 24) ^ b) & 0xFF]
    return data[:22] + struct.pack("<I", crc) + data[26:]


def goertzel(samples, hz, rate=48000):
    w = 2 * math.pi * hz / rate
    c = 2 * math.cos(w)
    s1 = s2 = 0.0
    for x in samples:
        s1, s2 = x + c * s1 - s2, s1
    power = s1 * s1 + s2 * s2 - c * s1 * s2
    return math.sqrt(max(power, 0.0)) * 2 / len(samples)


def main():
    raw = open(sys.argv[1], "rb").read()
    left_hz, right_hz = (float(sys.argv[2]), float(sys.argv[3])) if len(sys.argv) > 3 else (440.0, 880.0)
    packets, at = [], 0
    while at + 2 <= len(raw):
        n = struct.unpack_from("<H", raw, at)[0]
        packets.append(raw[at + 2 : at + 2 + n])
        at += 2 + n
    out = bytearray()
    out += page(1, 0, 0, b"OpusHead" + struct.pack("<BBHIhB", 1, 2, 312, 48000, 0, 0), 2)
    out += page(1, 1, 0, b"OpusTags" + struct.pack("<I", 6) + b"pulsar" + struct.pack("<I", 0), 0)
    granule = 0
    for i, p in enumerate(packets):
        granule += 480
        out += page(1, 2 + i, granule, p, 4 if i == len(packets) - 1 else 0)
    with tempfile.NamedTemporaryFile(suffix=".ogg", delete=False) as f:
        f.write(out)
        name = f.name
    pcm = subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-i", name, "-f", "s16le", "-ar", "48000", "-ac", "2", "-"], capture_output=True).stdout
    frames = len(pcm) // 4
    values = struct.unpack(f"<{frames * 2}h", pcm[: frames * 4])
    left, right = values[0::2], values[1::2]
    print(f"{len(packets)} packets, {frames / 48000:.1f} s decoded")
    window = 4800
    rows = []
    for start in range(window * 5, frames - window, window):  # the first half second is the stream starting
        l, r = left[start : start + window], right[start : start + window]
        rows.append((goertzel(l, left_hz), goertzel(l, right_hz), goertzel(r, left_hz), goertzel(r, right_hz)))
    if not rows:
        print("too short")
        return
    for name, column in (("left @ %g Hz" % left_hz, 0), ("left @ %g Hz" % right_hz, 1), ("right @ %g Hz" % left_hz, 2), ("right @ %g Hz" % right_hz, 3)):
        levels = [row[column] for row in rows]
        mean = sum(levels) / len(levels)
        print(f"{name:18s} mean {mean:8.1f}  min {min(levels):8.1f}  max {max(levels):8.1f}")
    wanted = [(row[0], row[3]) for row in rows]
    reference = sorted(a for a, _ in wanted)[len(wanted) // 2]
    weak = sum(1 for a, b in wanted if a < 0.7 * reference or b < 0.7 * sorted(b for _, b in wanted)[len(wanted) // 2])
    print(f"{len(rows)} windows of 100 ms, {weak} with a weak tone (gap or glitch)")


if __name__ == "__main__":
    main()
