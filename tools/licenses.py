"""Writes the app's open-source licence list: crates/pulsar-console-ui/src/licenses.txt (shown in Settings › About).

Usage (from pulsar-ps5/): python3 -I tools/licenses.py

One line per component: name<TAB>version<TAB>licence. The Rust crates are what the payload links (`cargo tree` of
pulsar-ps5-host, normal dependencies, for the payload's FreeBSD-based target); Pulsar's own crates (pulsar-*) are
left out. The rest (C libraries, fonts, shader code, the SDK) is listed by hand below: keep it in step when one is
added, updated or removed. GPL-3.0-or-later.
"""
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
OUT = os.path.join(ROOT, 'crates', 'pulsar-console-ui', 'src', 'licenses.txt')

# Not from Cargo: linked into the payload or the title, or shipped with them.
OTHERS = [
    ('libopus', '1.5.2', 'BSD-3-Clause'),
    ('AMD FidelityFX Super Resolution 1 (FSR 1)', '1.0', 'MIT'),
    ('Hanken Grotesk (font)', '', 'OFL-1.1'),
    ('Space Grotesk (font)', '', 'OFL-1.1'),
    ('Golos Text (font)', '', 'OFL-1.1'),
    ('u_vga16 bitmap font (Lat15-VGA16, console-setup)', '', 'MIT'),
    ('PS5 payload SDK', '', 'GPL-3.0'),
]


def crates():
    out = subprocess.run(
        ['cargo', 'tree', '-p', 'pulsar-ps5-host', '-e', 'normal', '--target', 'x86_64-unknown-freebsd', '--prefix', 'none',
         '--format', '{p}\t{l}'],
        cwd=os.path.join(ROOT, 'ps5'), capture_output=True, text=True, check=True).stdout
    seen = {}
    for line in out.splitlines():
        if '\t' not in line:
            continue
        pkg, lic = line.split('\t', 1)
        lic = lic.replace('(*)', '').strip()
        parts = pkg.split()
        if len(parts) < 2 or not parts[1].startswith('v'):
            continue
        name, version = parts[0], parts[1][1:]
        if name.startswith('pulsar') or '(' in pkg and ('\\' in pkg or '/' in pkg) and 'pulsar' in pkg.lower():
            continue
        seen[(name, version)] = lic.replace(' / ', ' OR ').replace('/', ' OR ') or 'see the crate'
    return [(n, v, l) for (n, v), l in seen.items()]


def main():
    rows = sorted(crates() + OTHERS, key=lambda r: (r[0].lower(), r[1]))
    with open(OUT, 'w', encoding='utf-8', newline='\n') as f:
        for r in rows:
            f.write('\t'.join(r) + '\n')
    print(f'{len(rows)} components in {OUT}')


if __name__ == '__main__':
    sys.exit(main())
