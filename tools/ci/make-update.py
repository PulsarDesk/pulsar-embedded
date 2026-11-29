#!/usr/bin/env python3
"""CI: the in-app updater's manifest.

    make-update.py <assets-dir> <version> <tag-url-base> <notes-file> > update.json

<assets-dir>/app/ holds every file of the application folder as its own release asset, named
app__<path with / replaced by __> (tools/ci/build-release.sh). The manifest lists each with the path it is
installed at (relative to the application folder), its size and SHA-256, and its download URL; "archive" is
the zip of the whole folder (pulsar-ps5-v<version>.zip, entries under PPSA78572/). The payload
downloads update.json and update.json.sig (Tauri / minisign signature of update.json, made with the release
signing key), checks the signature, then each file's size and SHA-256, before it installs anything.
"""
import hashlib
import json
import os
import sys


def main() -> None:
    assets, version, base, notes_file = sys.argv[1:5]
    with open(notes_file, encoding="utf-8") as f:
        notes = f.read().strip()
    files = []
    app = os.path.join(assets, "app")
    for name in sorted(os.listdir(app)):
        if not name.startswith("app__"):
            continue
        path = os.path.join(app, name)
        with open(path, "rb") as f:
            data = f.read()
        files.append(
            {
                "name": name,
                "install": name[len("app__"):].replace("__", "/"),
                "size": len(data),
                "sha256": hashlib.sha256(data).hexdigest(),
                "url": f"{base.rstrip('/')}/{name}",
            }
        )
    if not any(f["install"] == "eboot.bin" for f in files) or not any(f["install"] == "payloads/host.elf" for f in files):
        sys.exit("make-update: eboot.bin or payloads/host.elf missing")
    # The whole application folder in one download: every file under the folder prefix PPSA78572/ (files[].install
    # is relative to it; their SHA-256 are checked again after extraction).
    zip_name = f"pulsar-ps5-v{version}.zip"
    with open(os.path.join(assets, zip_name), "rb") as f:
        data = f.read()
    archive = {
        "name": zip_name,
        "size": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
        "url": f"{base.rstrip('/')}/{zip_name}",
    }
    json.dump(
        {"version": version, "notes": notes, "archive": archive, "files": files},
        sys.stdout,
        ensure_ascii=False,
        indent=2,
    )
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
