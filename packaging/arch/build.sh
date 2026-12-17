#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Build the Arch package from this checkout with packaging/arch/PKGBUILD:
#   packaging/arch/build.sh deps     install what the build needs (root)
#   packaging/arch/build.sh [DIR]    build into DIR (default: ./out)
# The PKGBUILD downloads the release tag's source; here it gets this
# checkout instead (makepkg uses a source file that's already there).
# makepkg refuses to run as root, so as root it builds as the user "builder".
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PKGBUILD=$ROOT/packaging/arch/PKGBUILD
if [ "${1:-}" = deps ]; then
    # shellcheck disable=SC2046
    pacman -Syu --noconfirm --needed base-devel git $(bash -c ". '$PKGBUILD'; printf '%s\n' \"\${depends[@]}\" \"\${makedepends[@]}\" \"\${checkdepends[@]}\"" | sed 's/[<>=].*//')
    id builder >/dev/null 2>&1 || useradd -m builder
    exit 0
fi
OUT=$(realpath -m "${1:-$ROOT/out}")
NAME=$(bash -c ". '$PKGBUILD'; echo \$pkgname")
V=$(bash -c ". '$PKGBUILD'; echo \$pkgver")
WORK=$(mktemp -d)
git config --global --add safe.directory "$ROOT"
cp "$PKGBUILD" "$WORK"/
# Voices on the graphics card, if scripts/build-qwen.sh --package made it.
set --
for file in libqwen.so LICENSE.qwentts; do
    [ ! -f "$ROOT/prebuilt/$file" ] || set -- "$@" --add-file="$ROOT/prebuilt/$file"
done
git -C "$ROOT" archive --format=tar.gz -o "$WORK/$NAME-$V.tar.gz" \
    --prefix="$NAME-$V/prebuilt/" "$@" --prefix="$NAME-$V/" HEAD
if [ "$(id -u)" = 0 ]; then
    chown -R builder "$WORK"
    su builder -c "cd '$WORK' && makepkg --noconfirm"
else
    (cd "$WORK" && makepkg --noconfirm)
fi
mkdir -p "$OUT"
find "$WORK" -maxdepth 1 -name '*.pkg.tar.zst' ! -name '*-debug-*' -exec cp {} "$OUT"/ \;
ls "$OUT"
