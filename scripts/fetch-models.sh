#!/usr/bin/env bash
# Downloads the speech and voice models Transmogrify uses (about 540 MB)
# into the app's data folder. Run it again at any time; models that are
# already there are skipped.
#
#   scripts/fetch-models.sh            # everything
#   scripts/fetch-models.sh pocket     # speech recognition + one voice
#   scripts/fetch-models.sh supertonic
set -euo pipefail

dest="${TRANSMOGRIFY_MODELS:-${XDG_DATA_HOME:-$HOME/.local/share}/transmogrify/models}"
base="https://github.com/k2-fsa/sherpa-onnx/releases/download"

stt="asr-models/sherpa-onnx-streaming-zipformer-en-2023-06-26"
pocket="tts-models/sherpa-onnx-pocket-tts-int8-2026-01-26"
supertonic="tts-models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11"

case "${1:-all}" in
  all) wanted=("$stt" "$pocket" "$supertonic") ;;
  pocket) wanted=("$stt" "$pocket") ;;
  supertonic) wanted=("$stt" "$supertonic") ;;
  *) echo "usage: $0 [all|pocket|supertonic]" >&2; exit 2 ;;
esac

mkdir -p "$dest"
for model in "${wanted[@]}"; do
  name="${model##*/}"
  if [ -d "$dest/$name" ]; then
    echo "have    $name"
    continue
  fi
  echo "fetch   $name"
  # Unpack beside the destination and move into place, so an interrupted
  # download never leaves a half-finished model folder.
  tmp="$(mktemp -d "$dest/.partial.XXXXXX")"
  curl --fail --location --progress-bar "$base/$model.tar.bz2" | tar -xj -C "$tmp"
  mv "$tmp/$name" "$dest/$name"
  rmdir "$tmp"
done
echo "models are in $dest"
