#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
tools="$PWD/packaging/.tools"
mkdir -p "$tools"
export TMPDIR="$tools" ZIG_GLOBAL_CACHE_DIR="$tools/zig-cache"
if [ ! -x "$tools/env/bin/cargo-zigbuild" ]; then
    python3 -m venv "$tools/env"
    "$tools/env/bin/pip" install --no-cache-dir ziglang==0.14.1 cargo-zigbuild==0.20.1
fi
export PATH="$tools/env/bin:$PATH"
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
npm --prefix ui ci --no-audit --no-fund
npm --prefix ui run build
cargo zigbuild --release --locked --target-dir target \
    --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl
python3 packaging/spk.py
python3 -m unittest discover -s packaging
