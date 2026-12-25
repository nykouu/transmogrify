#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Put a built Transmogrify in place, for packages:
#
#   ./install.sh --destdir DIR --prefix /usr
#
# Builds nothing (cargo build --release -p transmogrify does). To install it
# just for yourself, use scripts/install-local.sh.
set -eu

ID=io.github.nykouu.Transmogrify
HERE=$(cd "$(dirname "$0")" && pwd)
PREFIX=/usr/local
DESTDIR=""

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) PREFIX=$2; shift ;;
        --destdir) DESTDIR=$2; shift ;;
        -h|--help) sed -n '3,8p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "install.sh: unknown option: $1 (try --help)" >&2; exit 1 ;;
    esac
    shift
done

PROGRAM="${CARGO_TARGET_DIR:-$HERE/target}/release/transmogrify"
[ -x "$PROGRAM" ] || { echo "install.sh: build first: cargo build --release -p transmogrify" >&2; exit 1; }
SHARE="$DESTDIR$PREFIX/share"

install -D -m 0755 "$PROGRAM" "$DESTDIR$PREFIX/bin/transmogrify"
# Translations, also into the desktop entry and metainfo (needs gettext).
DATA="$HERE/data"
if command -v msgfmt >/dev/null; then
    TRANSLATED="${CARGO_TARGET_DIR:-$HERE/target}/translations"
    "$HERE/po/build.sh" "$TRANSLATED"
    for mo in "$TRANSLATED"/locale/*/LC_MESSAGES/transmogrify.mo; do
        lang=$(basename "$(dirname "$(dirname "$mo")")")
        install -D -m 0644 "$mo" "$SHARE/locale/$lang/LC_MESSAGES/transmogrify.mo"
    done
    DATA=$TRANSLATED
else
    echo "install.sh: msgfmt (gettext) not found: installing without translations" >&2
fi
install -D -m 0644 "$DATA/$ID.desktop" "$SHARE/applications/$ID.desktop"
install -D -m 0644 "$DATA/$ID.metainfo.xml" "$SHARE/metainfo/$ID.metainfo.xml"
install -D -m 0644 "$HERE/data/$ID.mime.xml" "$SHARE/mime/packages/$ID.xml"
install -D -m 0644 "$HERE/data/icons/$ID.svg" "$SHARE/icons/hicolor/scalable/apps/$ID.svg"
for size in 64 128 256 512; do
    install -D -m 0644 "$HERE/data/icons/hicolor/${size}x${size}/apps/$ID.png" "$SHARE/icons/hicolor/${size}x${size}/apps/$ID.png"
done
# Voices on the graphics card, if scripts/build-qwen.sh --package made it.
if [ -f "$HERE/prebuilt/libqwen.so" ]; then
    install -D -m 0755 "$HERE/prebuilt/libqwen.so" "$DESTDIR$PREFIX/lib/transmogrify/libqwen.so"
    install -D -m 0644 "$HERE/prebuilt/LICENSE.qwentts" "$DESTDIR$PREFIX/lib/transmogrify/LICENSE.qwentts"
fi
