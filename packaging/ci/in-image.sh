#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Runs a command in a fresh container of a system, its image pulled from
# whichever of its registries answers:
#   packaging/ci/in-image.sh SYSTEM COMMAND
# SYSTEM is debian:TAG, ubuntu:TAG, archlinux, fedora:TAG or opensuse-tumbleweed.
# The command runs as root with sh -e, in this folder (mounted at the same
# path), so what it writes here stays for the steps after it.
set -eu
[ $# -eq 2 ] || { echo "usage: $0 SYSTEM COMMAND" >&2; exit 2; }
SYSTEM=$1 CMD=$2
case "$SYSTEM" in
    debian:*|ubuntu:*)
        name=${SYSTEM%%:*} tag=${SYSTEM#*:}
        sources="public.ecr.aws/docker/library/$name:$tag mirror.gcr.io/library/$name:$tag docker.io/library/$name:$tag" ;;
    archlinux)
        sources="ghcr.io/archlinux/archlinux:latest mirror.gcr.io/library/archlinux:latest docker.io/library/archlinux:latest public.ecr.aws/docker/library/archlinux:latest" ;;
    fedora:*)
        tag=${SYSTEM#*:}
        sources="registry.fedoraproject.org/fedora:$tag quay.io/fedora/fedora:$tag mirror.gcr.io/library/fedora:$tag docker.io/library/fedora:$tag" ;;
    opensuse-tumbleweed)
        sources="registry.opensuse.org/opensuse/tumbleweed:latest mirror.gcr.io/opensuse/tumbleweed:latest docker.io/opensuse/tumbleweed:latest" ;;
    *) echo "in-image.sh: no sources known for $SYSTEM" >&2; exit 2 ;;
esac
image=
for round in 1 2 3; do
    for s in $sources; do
        echo "::group::pull $s"
        if docker pull --quiet "$s"; then image=$s; echo "::endgroup::"; break 2; fi
        echo "::endgroup::"
        echo "::warning::$s could not be pulled (round $round)"
    done
    [ "$round" = 3 ] || sleep $((round * 30))
done
[ -n "$image" ] || { echo "::error::no registry gave $SYSTEM"; exit 1; }
echo "== $SYSTEM from $image"
# (the checkout belongs to the runner's user, not root: git needs safe.directory,
# given here as environment variables so it also covers a git installed later)
exec docker run --rm \
    -v "$PWD:$PWD" -w "$PWD" \
    -e CI -e GITHUB_ACTIONS -e GITHUB_WORKSPACE="$PWD" -e DEBIAN_FRONTEND=noninteractive \
    -e GIT_CONFIG_COUNT=1 -e GIT_CONFIG_KEY_0=safe.directory -e GIT_CONFIG_VALUE_0='*' \
    "$image" sh -ec "$CMD"
