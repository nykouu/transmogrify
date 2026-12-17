#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Make the tarballs transmogrify.spec builds from, in DIR (default: ~/rpmbuild/SOURCES):
#   transmogrify-VERSION.tar.gz         the source tree at HEAD (git archive)
#   transmogrify-VERSION-vendor.tar.xz  every crate dependency (cargo vendor), for offline builds
#   sherpa-onnx-…-static-lib.tar.bz2    the speech library the build links in
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OUT=${1:-$HOME/rpmbuild/SOURCES}
VERSION=$(sed -n 's/^Version: *//p' "$ROOT/packaging/rpm/transmogrify.spec")
mkdir -p "$OUT"
cd "$ROOT"
# Voices on the graphics card, if scripts/build-qwen.sh --package made it.
set --
for file in libqwen.so LICENSE.qwentts; do
    [ ! -f "$ROOT/prebuilt/$file" ] || set -- "$@" --add-file="$ROOT/prebuilt/$file"
done
git archive --format=tar.gz -o "$OUT/transmogrify-$VERSION.tar.gz" \
    --prefix="transmogrify-$VERSION/prebuilt/" "$@" --prefix="transmogrify-$VERSION/" HEAD
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cargo vendor --quiet --locked --versioned-dirs "$tmp/vendor" >/dev/null
tar -C "$tmp" -cJf "$OUT/transmogrify-$VERSION-vendor.tar.xz" vendor
sherpa=$(sed -n '/^name = "sherpa-onnx-sys"/{n;s/version = "\(.*\)"/\1/p}' Cargo.lock)
spec=$(sed -n 's/^%global sherpa  *\([0-9.]*\)$/\1/p' packaging/rpm/transmogrify.spec)
[ "$sherpa" = "$spec" ] || { echo "transmogrify.spec says sherpa $spec, Cargo.lock has $sherpa" >&2; exit 1; }
case "$(uname -m)" in aarch64) arch=aarch64 ;; *) arch=x64 ;; esac
curl -fsSL --retry 3 -O --output-dir "$OUT" \
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/v$sherpa/sherpa-onnx-v$sherpa-linux-$arch-static-lib.tar.bz2"
ls "$OUT"
