#!/usr/bin/env bash
# Downloads the speech and voice models Transmogrify uses (about 1.6 GB)
# into the app's data folder. Run it again at any time; models that are
# already there are skipped.
set -euo pipefail

dest="${TRANSMOGRIFY_MODELS:-${XDG_DATA_HOME:-$HOME/.local/share}/transmogrify/models}"
base="https://github.com/k2-fsa/sherpa-onnx/releases/download"

# Archives unpack to a folder of the same name; other files are kept as is.
# Full addresses are for files that are not in the sherpa-onnx releases.
# Keep in step with PACKAGES in crates/transmogrify-core/src/models.rs (without Qwen3-TTS).
wanted=(
  speech-enhancement-models/dpdfnet2_48khz_hr.onnx
  https://github.com/arbazsiddiqui/voxlock/releases/download/sherpa-onnx-models/voxlock_enroll.onnx
  https://github.com/arbazsiddiqui/voxlock/releases/download/sherpa-onnx-models/voxlock_chunk_int8.onnx
  asr-models/silero_vad.onnx
  asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8.tar.bz2
  asr-models/sherpa-onnx-nemo-ctc-en-conformer-small.tar.bz2
  tts-models/sherpa-onnx-zipvoice-distill-zh-en-emilia.tar.bz2
  vocoder-models/vocos_24khz.onnx
  tts-models/lexicon-en-us.txt
  tts-models/sherpa-onnx-pocket-tts-int8-2026-01-26.tar.bz2
  tts-models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2
)

mkdir -p "$dest"
for model in "${wanted[@]}"; do
  file="${model##*/}"
  name="${file%.tar.bz2}"
  if [ -e "$dest/$name" ]; then
    echo "have    $name"
    continue
  fi
  echo "fetch   $name"
  case "$model" in
    https://*) url="$model" ;;
    *) url="$base/$model" ;;
  esac
  # Download beside the destination and move into place, so an interrupted
  # download never leaves a half-finished model.
  tmp="$(mktemp -d "$dest/.partial.XXXXXX")"
  if [ "$file" = "$name" ]; then
    curl --fail --location --progress-bar --output "$tmp/$name" "$url"
  else
    curl --fail --location --progress-bar "$url" | tar -xj -C "$tmp"
  fi
  mv "$tmp/$name" "$dest/$name"
  rmdir "$tmp"
done
echo "models are in $dest"

# Used by earlier versions.
for old in sherpa-onnx-streaming-zipformer-en-2023-06-26 \
  sherpa-onnx-zipvoice-distill-int8-zh-en-emilia; do
  if [ -d "$dest/$old" ]; then
    echo "no longer needed, can be deleted: $dest/$old"
  fi
done
