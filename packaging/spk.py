"""Assemble both DSM 7 packages without root, GNU tar, or a Docker toolchain."""

import gzip
import hashlib
import io
import json
import re
import struct
import tarfile
import tomllib
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
DIST = ROOT / "dist"
TARGETS = {"r1000": ("x86_64", 62), "rtd1296": ("aarch64", 183)}
BUILD = 24
DESCRIPTION = "Bidirectional folder synchronization between two Synology NAS."


def validate_elf(binary, machine):
    if binary[:6] != b"\x7fELF\x02\x01" or struct.unpack_from("<H", binary, 18)[0] != machine:
        raise ValueError("Expected a matching 64-bit little-endian Linux binary")
    offset = struct.unpack_from("<Q", binary, 32)[0]
    stride, count = struct.unpack_from("<HH", binary, 54)
    for i in range(count):
        if struct.unpack_from("<I", binary, offset + stride * i)[0] == 3:
            raise ValueError("Unexpected dynamic interpreter in musl binary")


def archive(files, executables=()):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for name, content in sorted(files.items()):
            info = tarfile.TarInfo(name)
            info.size = len(content)
            info.mode = 0o755 if name in executables else 0o644
            tar.addfile(info, io.BytesIO(content))
    return buffer.getvalue()


def icon(size):
    """Two opposing arrows on a rounded tile, generated at each DSM resolution."""
    def chunk(key, data):
        return struct.pack(">I", len(data)) + key + data + struct.pack(">I", zlib.crc32(key + data))

    rows = bytearray()
    for j in range(size):
        rows.append(0)
        for i in range(size):
            x, y = (i + 0.5) / size, (j + 0.5) / size
            if y > 0.5:
                x, y = 1 - x, 1 - y
            if max(0, abs(x - 0.5) - 0.3)**2 + max(0, 0.2 - y)**2 > 0.04:
                rows.extend((0, 0, 0, 0))
            elif (0.19 < x < 0.66 and abs(y - 0.34) < 0.055) or 0.63 < x < 0.83 - abs(y - 0.34):
                rows.extend((255, 255, 255, 255) if j < size / 2 else (108, 246, 217, 255))
            else:
                rows.extend((14, 86, 164, 255))
    header = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def package(arch, version, binary, icons):
    validate_elf(binary, TARGETS[arch][1])
    payload = {name: (HERE / name).read_bytes() for name in (
        "port_conf/TwinSync.sc", "twinsync.conf")}
    # DSM caches its window bundle separately from the embedded web app.
    bundle = f"TwinSync-{version}.js"
    config = json.loads((HERE / "ui/config").read_text())
    config[bundle] = config.pop("TwinSync.js")
    payload["ui/config"] = json.dumps(config).encode()
    payload[f"ui/{bundle}"] = (HERE / "ui/TwinSync.js").read_bytes()
    payload["bin/check-admin"] = (HERE / "check-admin").read_bytes()
    payload["bin/twinsync"] = binary
    payload.update({f"ui/images/icon_{n}.png": data for n, data in icons.items()})
    tgz = gzip.compress(archive(payload, {"bin/twinsync", "bin/check-admin"}), mtime=0)
    fields = {
        "package": "TwinSync", "displayname": "TwinSync", "maintainer": "TwinSync",
        "version": version, "arch": arch, "os_min_ver": "7.4-90080",
        "description": DESCRIPTION, "thirdparty": "yes", "startable": "yes",
        "dsmuidir": "ui", "dsmappname": "SYNO.SDS.App.TwinSync.Instance",
        "instuninst_restart_services": "nginx.service",
        "checksum": hashlib.md5(tgz, usedforsecurity=False).hexdigest(),
    }
    files = {
        "INFO": "".join(f'{k}="{v}"\n' for k, v in fields.items()).encode(),
        "package.tgz": tgz,
        "PACKAGE_ICON.PNG": icons[72],
        "PACKAGE_ICON_256.PNG": icons[256],
        "conf/privilege": (HERE / "conf/privilege").read_bytes(),
        "conf/resource": (HERE / "conf/resource").read_bytes(),
        "scripts/start-stop-status": (HERE / "scripts/start-stop-status").read_bytes(),
    }
    for action in ("preinst", "preupgrade", "preuninst", "postuninst"):
        files[f"scripts/{action}"] = b"#!/bin/sh\nexit 0\n"
    for action in ("postinst", "postupgrade"):
        files[f"scripts/{action}"] = (HERE / "scripts/prepare").read_bytes()
    return archive(files, {name for name in files if name.startswith("scripts/")})


def main():
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError("DSM requires a numeric version")
    version = f"{version}-{BUILD}"
    DIST.mkdir(exist_ok=True)
    icons = {n: icon(n) for n in (16, 24, 32, 48, 64, 72, 256)}
    catalog = {}
    for arch, (cpu, _) in TARGETS.items():
        binary = ROOT / "target" / f"{cpu}-unknown-linux-musl" / "release/twinsync"
        name = f"TwinSync-{arch}-{version}.spk"
        executable = binary.read_bytes()
        ui = ROOT / "ui/dist"
        if not (ui / "index.html").is_file() or any(
                path.read_bytes() not in executable for path in ui.rglob("*") if path.is_file()):
            raise ValueError("Missing or stale embedded UI; rebuild the Rust service")
        data = package(arch, version, executable, icons)
        (DIST / name).write_bytes(data)
        catalog[arch] = {
            "package": "TwinSync", "version": version, "dname": "TwinSync",
            "desc": DESCRIPTION, "maintainer": "TwinSync", "link": name,
            "md5": hashlib.md5(data, usedforsecurity=False).hexdigest(), "size": len(data),
            "qinst": True, "qupgrade": True, "qstart": True, "startable": "yes",
        }
    for n in (72, 256):
        (DIST / f"icon_{n}.png").write_bytes(icons[n])
    (DIST / "catalog.json").write_text(json.dumps(catalog, indent=2) + "\n")
    (DIST / "feed.py").write_bytes((HERE / "feed.py").read_bytes())
    names = [entry["link"] for entry in catalog.values()]
    names.extend(["catalog.json", "icon_72.png", "icon_256.png", "feed.py"])
    (DIST / "SHA256SUMS").write_text("".join(
        f"{hashlib.sha256((DIST / name).read_bytes()).hexdigest()}  {name}\n" for name in names))


if __name__ == "__main__":
    main()
