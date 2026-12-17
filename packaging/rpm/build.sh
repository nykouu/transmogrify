#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Build the .rpm for this system (Fedora or openSUSE) from this checkout:
#   packaging/rpm/build.sh deps     install what the build needs (root)
#   packaging/rpm/build.sh [DIR]    build into DIR (default: ./out)
# openSUSE has no %dist, so its packages are named …-1.suse.x86_64.rpm next to
# Fedora's …-1.fc44.x86_64.rpm.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
SPEC=$(ls "$ROOT"/packaging/rpm/*.spec)
. /etc/os-release
case " $ID ${ID_LIKE:-} " in
    *" fedora "*) FAMILY=fedora ;;
    *" suse "*|*" opensuse "*) FAMILY=suse ;;
    *) echo "not Fedora or openSUSE: $ID" >&2; exit 1 ;;
esac

if [ "${1:-}" = deps ]; then
    if [ $FAMILY = fedora ]; then
        dnf install -y rpm-build git 'dnf-command(builddep)'
        dnf builddep -y "$SPEC"
    else
        # openSUSE's download server often times out; it recovers in minutes.
        for try in 1 2 3 4 5 6; do
            zypper --non-interactive refresh && break
            echo "try $try failed; waiting"
            sleep 90
        done
        zypper --non-interactive install --force-resolution rpm-build git
        # One capability a line ("pkgconfig(gtk4) >= 4.22.1"), as zypper takes them.
        rpmspec -q --buildrequires "$SPEC" | tr '\n' '\0' | xargs -0 zypper --non-interactive install --force-resolution
    fi
    # Tools some systems ship too old (packaging/ci/*.sh, if this project has any)
    [ ! -x "$ROOT/packaging/ci/blueprint.sh" ] || "$ROOT/packaging/ci/blueprint.sh"
    exit 0
fi

OUT=$(realpath -m "${1:-$ROOT/out}")
TOP=$(mktemp -d)
git config --global --add safe.directory "$ROOT"
"$ROOT"/packaging/rpm/make-sources.sh "$TOP/SOURCES"
set -- --define "_topdir $TOP"
[ $FAMILY = suse ] && set -- "$@" --define "dist .suse"
rpmbuild -bb "$@" "$SPEC"
mkdir -p "$OUT"
# The packages; not the debug-symbol ones.
find "$TOP/RPMS" -name '*.rpm' ! -name '*-debuginfo-*' ! -name '*-debugsource-*' -exec cp {} "$OUT"/ \;
ls "$OUT"
