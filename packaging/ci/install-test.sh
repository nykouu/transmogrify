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
# (lsp-plugins or ZamPlugins: a few plugins to find)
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
        zypper --non-interactive --no-gpg-checks install --force-resolution --allow-unsigned-rpm "$DIR"/*.rpm
        zypper --non-interactive install zam-plugins-lv2 || zypper --non-interactive install lsp-plugins-lv2 ;;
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
grep -E '^LV2.*(Zam|LSP|Compressor)' plugins | head -n 3 || { echo "no LV2 plugin was found" >&2; head plugins; exit 1; }
echo "== installed and runs"
