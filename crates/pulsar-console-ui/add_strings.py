"""Adds UI strings to the Turkish, Russian and Kazakh tables, kept sorted (byte order of the decoded English).

Usage: python3 -I add_strings.py strings.json
strings.json: [{"en": "...", "tr": "...", "ru": "...", "kk": "..."}, ...]. The English is written as in the Rust
source (escapes such as \\u{2019} stay escapes). An English key already in a table is replaced there.
"""
import io
import json
import os
import re
import sys

SRC = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'src')
TABLES = [('tr', 'i18n.rs', 'static TURKISH'), ('ru', 'i18n_ru.rs', 'static RUSSIAN'), ('kk', 'i18n_kk.rs', 'static KAZAKH')]


def key(line):
    m = re.match(r'\s*\("((?:[^"\\]|\\.)*)"', line)
    return m.group(1) if m else None


def decoded(k):
    return re.sub(r'\\u\{([0-9a-fA-F]+)\}', lambda m: chr(int(m.group(1), 16)), k).replace('\\"', '"').replace('\\\\', '\\')


def esc(t):
    return t.replace('\\', '\\\\').replace('"', '\\"')


def main():
    entries = json.load(io.open(sys.argv[1], encoding='utf-8'))
    for lang, name, marker in TABLES:
        path = os.path.join(SRC, name)
        s = io.open(path, encoding='utf-8', newline='\n').read()
        start = s.index('[', s.index('=', s.index(marker))) + 1
        end = s.index('\n];', start)
        lines = [l for l in s[start:end].split('\n') if l.strip()]
        by_key = {key(l): l for l in lines}
        for e in entries:
            by_key[e['en']] = '\t("%s", "%s"),' % (e['en'], esc(e[lang]))
        lines = sorted(by_key.values(), key=lambda l: decoded(key(l)).encode('utf-8'))
        s = s[:start] + '\n' + '\n'.join(lines) + s[end:]
        io.open(path, 'w', encoding='utf-8', newline='\n').write(s)
    print('added/updated', len(entries), 'strings in', len(TABLES), 'tables')


main()
