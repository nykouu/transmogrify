#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Compiles the translations, and the desktop entry and metainfo with theirs
# merged in, into DIR (default: target/translations):
#
#   DIR/locale/<language>/LC_MESSAGES/transmogrify.mo
#   DIR/io.github.nykouu.Transmogrify.desktop
#   DIR/io.github.nykouu.Transmogrify.metainfo.xml
#
# Needs msgfmt (gettext). install.sh runs it.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
ID=io.github.nykouu.Transmogrify
OUT=${1:-${CARGO_TARGET_DIR:-$ROOT/target}/translations}

mkdir -p "$OUT"
for lang in $(grep -v '^#' "$ROOT/po/LINGUAS"); do
    mkdir -p "$OUT/locale/$lang/LC_MESSAGES"
    msgfmt --check -o "$OUT/locale/$lang/LC_MESSAGES/transmogrify.mo" "$ROOT/po/$lang.po"
done
msgfmt --desktop --template "$ROOT/data/$ID.desktop" -d "$ROOT/po" -o "$OUT/$ID.desktop"
# (gettext 0.21 warns that its rules for metainfo may be out of date; they work)
msgfmt --xml --template "$ROOT/data/$ID.metainfo.xml" -d "$ROOT/po" -o "$OUT/$ID.metainfo.xml" 2>/dev/null
