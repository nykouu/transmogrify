#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Builds the library that runs Qwen3-TTS on the graphics card (qwentts.cpp,
# through Vulkan) and puts it where Transmogrify looks for it:
# ~/.local/share/transmogrify/lib/libqwen.so. Needs no root.
#
#   scripts/build-qwen.sh            # build and install
#   scripts/build-qwen.sh --remove   # delete the library
#   scripts/build-qwen.sh --package DIR
#                                    # into DIR, to run on other computers too
#
# The models are downloaded in the app (Preferences, Audio). If
# scripts/spike-qwen.py fetched them already, they are taken from there.
#
# On Arch or CachyOS this needs:
#   sudo pacman -S --needed git cmake vulkan-headers vulkan-icd-loader \
#     spirv-headers shaderc
set -euo pipefail

# The interface in crates/transmogrify-core/src/qwen.rs belongs to this version.
commit=f7e9ad57e01b2fb6a3f55785d683e09a19cc0153
repository=https://github.com/ServeurpersoCom/qwentts.cpp.git
work="${XDG_CACHE_HOME:-$HOME/.cache}/transmogrify-qwen"
data="${XDG_DATA_HOME:-$HOME/.local/share}/transmogrify"
library="$data/lib/libqwen.so"

if [ "${1:-}" = "--remove" ]; then
  rm -f "$library"
  echo "removed $library"
  exit 0
fi

package=
if [ "${1:-}" = "--package" ]; then
  package=$(realpath -m "${2:?usage: $0 --package DIR}")
fi

for tool in git cmake c++ glslc; do
  command -v "$tool" >/dev/null || { echo "not installed: $tool (see the top of $0)" >&2; exit 1; }
done

source="$work/qwentts.cpp"
mkdir -p "$work"
[ -d "$source/.git" ] || git clone "$repository" "$source"
git -C "$source" cat-file -e "$commit" 2>/dev/null || git -C "$source" fetch origin
git -C "$source" checkout --quiet "$commit"
git -C "$source" submodule update --init --depth 1

# One file with everything in it, of which only qt_* can be seen.
flags=(-DCMAKE_SHARED_LINKER_FLAGS=-Wl,--exclude-libs,ALL)
if [ -n "$package" ]; then
  # For any processor of the last ten years (the app checks), and needing
  # nothing but the C library and Vulkan.
  flags=(
    -DGGML_NATIVE=OFF
    -DGGML_OPENMP=OFF
    "-DCMAKE_SHARED_LINKER_FLAGS=-Wl,--exclude-libs,ALL -static-libstdc++ -static-libgcc"
  )
fi
cmake -S "$source" -B "$work/build-library" \
  -DCMAKE_BUILD_TYPE=Release \
  -DQWEN_SHARED=ON \
  -DGGML_VULKAN=ON \
  -DBUILD_SHARED_LIBS=OFF \
  -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
  "${flags[@]}"
cmake --build "$work/build-library" --target qwen -j "$(nproc)"

built="$work/build-library/libqwen.so"
[ -f "$built" ] || { echo "the build made no libqwen.so" >&2; exit 1; }
if ldd "$built" | grep "not found"; then
  echo "the library needs something that is not installed" >&2
  exit 1
fi
if [ -n "$package" ]; then
  install -Dm755 "$built" "$package/libqwen.so"
  strip --strip-unneeded "$package/libqwen.so"
  cat "$source/LICENSE" "$source/ggml/LICENSE" > "$package/LICENSE.qwentts"
  ldd "$package/libqwen.so"
  ls -l "$package"
  exit 0
fi
# Beside it first: a running app may be using the old one.
install -Dm755 "$built" "$library.new"
mv "$library.new" "$library"
echo "installed $library"

models="${TRANSMOGRIFY_MODELS:-$data/models}"
for model in qwen-talker-1.7b-base-Q8_0.gguf qwen-tokenizer-12hz-Q8_0.gguf; do
  if [ ! -e "$models/$model" ] && [ -f "$work/models/$model" ]; then
    mkdir -p "$models"
    # The same file under a second name where possible, so it takes no space.
    ln "$work/models/$model" "$models/$model" 2>/dev/null ||
      { cp "$work/models/$model" "$models/$model.new" && mv "$models/$model.new" "$models/$model"; }
    echo "took $model from the speed test"
  fi
done
echo "Restart Transmogrify to use it."
