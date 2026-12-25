#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Build the .deb (Debian, Ubuntu) from this checkout with cargo-deb (its
# settings are [package.metadata.deb] in crates/transmogrify/Cargo.toml):
#   packaging/deb/build.sh deps     install what the build needs (root)
#   packaging/deb/build.sh [DIR]    build into DIR (default: ./out)
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
if [ "${1:-}" = deps ]; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y --no-install-recommends ca-certificates curl git build-essential pkg-config dpkg-dev \
        clang libclang-dev libgtk-4-dev libadwaita-1-dev libpipewire-0.3-dev desktop-file-utils appstream gettext python3
    exit 0
fi
OUT=$(realpath -m "${1:-$ROOT/out}")
if ! command -v cargo >/dev/null; then
    [ -f "$HOME/.cargo/env" ] || curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
    . "$HOME/.cargo/env"
fi
command -v cargo-deb >/dev/null || cargo install --locked cargo-deb
# The translations, which the package's assets list (crates/transmogrify/Cargo.toml).
po/build.sh target/translations
if [ -f prebuilt/libqwen.so ]; then
    cargo deb --locked -p transmogrify --variant qwen
else
    cargo deb --locked -p transmogrify
fi
dpkg-deb -I target/debian/*.deb
mkdir -p "$OUT"
cp target/debian/*.deb "$OUT"/
ls "$OUT"
