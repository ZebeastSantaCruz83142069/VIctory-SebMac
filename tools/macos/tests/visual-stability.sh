#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# One device at a time. All textures are synthesized by the tests.
set -eu
cd "$(dirname "$0")"
case "$#:${1-}" in
    0:|1:--syntax-only) ;;
    *) echo "usage: $0 [--syntax-only]" >&2; exit 2 ;;
esac
for test in fg-camera-support fg-fringe-turn fg-edge-colors fg-wall-edge fg-passing-post fg-road-behind fg-lamp-halo \
            lamp-coverage lamp-corners upscale-foliage upscale-foliage-motion upscale-leaves
do
    sh -n "./$test.sh"
    if [ "$#" -eq 0 ]; then
        printf 'Running %s\n' "$test"
        sh "./$test.sh"
    fi
done
