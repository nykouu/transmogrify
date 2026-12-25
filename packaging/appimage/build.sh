#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Build Transmogrify-VERSION-ARCH.AppImage with quick-sharun (pkgforge-dev's
# Anylinux-AppImages). It bundles every library Transmogrify uses, glibc and
# its dynamic loader included, so the AppImage doesn't depend on the host's C
# library and runs on old and new distributions alike.
#
#   packaging/appimage/build.sh [OUTDIR]
#
# Run it as root in an Arch Linux container with the build dependencies
# installed (see the appimage job in .github/workflows/packages.yml): it
# installs Transmogrify into /usr first, because quick-sharun collects files
# from the system.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OUT=${1:-$ROOT/target/appimage}
ARCH=$(uname -m)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n1)
WORK="$ROOT/target/appimage-work"
ID=io.github.nykouu.Transmogrify
# A pinned revision; quick-sharun pins the tools it downloads by checksum.
QS_REV=1a5594c7f47ec5cb46ce70f6e11b5c5781f17f5f

(cd "$ROOT" && cargo build --release --locked -p transmogrify)
"$ROOT/install.sh" --prefix /usr

rm -rf "$WORK"
mkdir -p "$WORK" "$OUT"
cd "$WORK"
TOOLS="https://raw.githubusercontent.com/pkgforge-dev/Anylinux-AppImages/$QS_REV/useful-tools"
wget -q -O quick-sharun "$TOOLS/quick-sharun.sh"
wget -q -O get-debloated-pkgs "$TOOLS/get-debloated-pkgs.sh"
chmod +x quick-sharun get-debloated-pkgs
# Slimmed-down Mesa (no 165 MB LLVM), ICU and GTK from the same project.
./get-debloated-pkgs --add-common --prefer-nano

export ICON=/usr/share/icons/hicolor/256x256/apps/$ID.png
export DESKTOP=/usr/share/applications/$ID.desktop
export OUTPATH="$OUT"
export OUTNAME="Transmogrify-$VERSION-$ARCH.AppImage"
export DEPLOY_PIPEWIRE=1
# lilv is loaded while running, so it has to be named.
set -- /usr/bin/transmogrify /usr/lib/liblilv-0.so*
if [ -f /usr/lib/transmogrify/libqwen.so ]; then
    set -- "$@" /usr/lib/transmogrify/libqwen.so
    export DEPLOY_VULKAN=1
fi
./quick-sharun "$@"
# Plugins run in a second copy of the program. Started through the bundled
# loader, /proc/self/exe is not the program, so say where it is.
echo 'TRANSMOGRIFY_PLUGIN_HOST=${SHARUN_DIR}/bin/transmogrify' >> AppDir/.env
# The translations, and where they are.
for mo in /usr/share/locale/*/LC_MESSAGES/transmogrify.mo; do
    lang=$(basename "$(dirname "$(dirname "$mo")")")
    install -D -m 0644 "$mo" "AppDir/share/locale/$lang/LC_MESSAGES/transmogrify.mo"
done
echo 'TRANSMOGRIFY_LOCALEDIR=${SHARUN_DIR}/share/locale' >> AppDir/.env
qwen=$(cd AppDir && find . -name libqwen.so | head -n 1)
[ -z "$qwen" ] || echo "TRANSMOGRIFY_QWEN=\${SHARUN_DIR}/${qwen#./}" >> AppDir/.env
./quick-sharun --make-appimage
# Starts it under a virtual display and fails the build if it crashes.
./quick-sharun --test "$OUT/$OUTNAME"
echo "Built $OUT/$OUTNAME"
