#!/usr/bin/env bash
# Installs Transmogrify for the current user (into ~/.local): the program,
# its launcher entry, its icon and the .voicepreset file type.
#
#   scripts/install-local.sh            # build and install
#   scripts/install-local.sh --remove   # uninstall
set -euo pipefail

cd "$(dirname "$0")/.."
id="io.github.nykouu.Transmogrify"
prefix="${XDG_DATA_HOME:-$HOME/.local/share}"
bin="$HOME/.local/bin"

files=(
  "$bin/transmogrify"
  "$prefix/applications/$id.desktop"
  "$prefix/icons/hicolor/scalable/apps/$id.svg"
  "$prefix/mime/packages/$id.xml"
)

refresh() {
  command -v update-desktop-database >/dev/null && update-desktop-database "$prefix/applications" || true
  command -v update-mime-database >/dev/null && update-mime-database "$prefix/mime" || true
  command -v gtk4-update-icon-cache >/dev/null && gtk4-update-icon-cache -q -t "$prefix/icons/hicolor" || true
}

if [ "${1:-}" = "--remove" ]; then
  rm -f "${files[@]}"
  refresh
  echo "removed Transmogrify from ~/.local (models, presets and settings are kept)"
  exit 0
fi

cargo build --release -p transmogrify
install -Dm755 target/release/transmogrify "${files[0]}"
install -Dm644 "data/$id.desktop" "${files[1]}"
install -Dm644 "data/icons/$id.svg" "${files[2]}"
install -Dm644 "data/$id.mime.xml" "${files[3]}"
refresh
echo "installed. Start Transmogrify from the app launcher, or run: $bin/transmogrify"
