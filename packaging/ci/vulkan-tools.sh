#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Put current Vulkan headers and shader tools into /usr/local. Ubuntu 24.04's
# are from 2024 and do not know features that make Qwen3-TTS faster on newer
# graphics cards. Which of them are used is decided on the user's computer.
# Needs git, cmake, python3 and a C++ compiler; run as root.
set -eu
TAG=vulkan-sdk-1.4.370.0
SHADERC=v2026.5
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"
for name in Vulkan-Headers SPIRV-Headers; do
    git clone --quiet --depth 1 --branch $TAG "https://github.com/KhronosGroup/$name.git"
    cmake -S $name -B $name/build -DCMAKE_INSTALL_PREFIX=/usr/local
    cmake --install $name/build
done
git clone --quiet --depth 1 --branch $SHADERC https://github.com/google/shaderc.git
(cd shaderc && python3 utils/git-sync-deps)
cmake -S shaderc -B shaderc/build -DCMAKE_BUILD_TYPE=Release \
    -DSHADERC_SKIP_TESTS=ON -DSHADERC_SKIP_EXAMPLES=ON -DSHADERC_SKIP_COPYRIGHT_CHECK=ON
cmake --build shaderc/build --target glslc_exe -j "$(nproc)"
install -m 755 shaderc/build/glslc/glslc /usr/local/bin/glslc
glslc --version
