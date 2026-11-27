"""Writes data/manifest.json: the checksum of each data file here, and a serial
that grows whenever one of them has changed.

    python data/manifest.py

The app is built with these files, and fetches them from the repository when
the manifest published there has a serial above its own (src/rotation/data.rs).
Run this after changing a file, then commit the files together with the
manifest: a file that is not the one its manifest lists is refused.
"""

import json
import zlib
from pathlib import Path

FILES = ("rotation_profile.json", "hit_table.json.gz")

folder = Path(__file__).resolve().parent
path = folder / "manifest.json"
manifest = json.loads(path.read_text(encoding="utf-8")) if path.exists() else {"serial": 0, "files": {}}

files = {name: zlib.crc32((folder / name).read_bytes()) for name in FILES}
if files == manifest["files"]:
    print(f"nothing changed: serial {manifest['serial']}")
else:
    manifest = {"serial": manifest["serial"] + 1, "files": files}
    path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(f"serial {manifest['serial']}")
