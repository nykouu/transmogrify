#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Install the package built for this system from DIR and check that it runs:
#   packaging/ci/install-test.sh DIR
# Run as root in a fresh container of the target system (the Packages
# workflow does this for each distribution). The program must find all of its
# libraries, answer --version, and load plugins in a process of its own.
set -eu
DIR=${1:?usage: $0 DIR}
. /etc/os-release
echo "== $PRETTY_NAME"
# (a few plugins to find come after it)
case " $ID ${ID_LIKE:-} " in
    *" arch "*)
        pacman -Syu --noconfirm
        pacman -U --noconfirm "$DIR"/*.pkg.tar.zst
        pacman -S --noconfirm zam-plugins ;;
    *" debian "*|*" ubuntu "*)
        export DEBIAN_FRONTEND=noninteractive
        apt-get update
        apt-get install -y "$(realpath "$DIR"/*.deb)"
        apt-get install -y zam-plugins ;;
    *" fedora "*)
        dnf install -y "$DIR"/*.rpm
        dnf install -y lv2-zam-plugins || dnf install -y lsp-plugins-lv2 ;;
    *" suse "*|*" opensuse "*)
        # openSUSE's download server often times out; it recovers in minutes.
        for try in 1 2 3 4 5 6; do
            zypper --non-interactive refresh && break
            echo "try $try failed; waiting"
            sleep 90
        done
        zypper --non-interactive --no-gpg-checks install --force-resolution --allow-unsigned-rpm "$DIR"/*.rpm
        # (names change here, so take the first that exists)
        for p in zam-plugins lsp-plugins lv2-lsp-plugins mda-lv2 lv2-mda-plugins lv2-swh-plugins lv2-calf calf x42-plugins eq10q; do
            zypper --non-interactive install "$p" && break
        done || true ;;
    *) echo "no installer for $ID" >&2; exit 1 ;;
esac
path=$(command -v transmogrify)
if ldd "$path" | grep "not found"; then
    echo "libraries missing" >&2
    exit 1
fi
transmogrify --version
transmogrify --list-plugins > plugins
wc -l plugins
if [ -n "$(find /usr/lib /usr/lib64 -path '*/lv2/*' -name '*.so' 2>/dev/null | head -n 1)" ]; then
    grep -m 3 '^LV2' plugins || { echo "no LV2 plugin was found" >&2; exit 1; }
else
    echo "note: this system has no plugin package to try"
fi
if [ -f /usr/lib/transmogrify/libqwen.so ]; then
    transmogrify --check-qwen
else
    echo "note: built without Qwen3-TTS"
fi
echo "== installed and runs"
