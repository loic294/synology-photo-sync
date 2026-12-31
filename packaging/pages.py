"""Generate one stable GitHub Pages catalog per supported DSM architecture."""

import hashlib
import json
from pathlib import Path

from spk import DIST, ROOT, TARGETS


def main():
    docs = ROOT / "docs"
    docs.mkdir(exist_ok=True)
    catalog = json.loads((DIST / "catalog.json").read_text())
    for arch in TARGETS:
        package = catalog[arch]
        installer = DIST / package["link"]
        data = installer.read_bytes()
        if (installer.name != f"TwinSync-{arch}-{package['version']}.spk"
                or len(data) != package["size"]
                or hashlib.md5(data, usedforsecurity=False).hexdigest() != package["md5"]):
            raise ValueError(f"Installer does not match catalog: {arch}")
        base = f"https://github.com/loic294/synology-photo-sync/releases/download/v{package['version']}/"
        package.update(link=base + installer.name, sha256=hashlib.sha256(data).hexdigest(),
                       thumbnail=[base + "icon_72.png", base + "icon_256.png"],
                       thumbnail_retina=[base + "icon_256.png"] * 2)
        (docs / f"{arch}.json").write_text(json.dumps({"packages": [package]}, indent=2) + "\n")


if __name__ == "__main__":
    main()
