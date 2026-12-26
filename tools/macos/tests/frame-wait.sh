#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Do the title's waits for its frames hold a frame up while every core is busy? A thread as high as its frame thread polls
# for a frame, works and waits for the flip, while more threads than this Mac has cores work beside it. As it is, a frame
# that is late already gives its core away in both waits, and one that is on time wakes when Wine's server gets round to
# it; with VICTORY_FRAME_WAIT_DIRECT=1 neither may happen. Needs this checkout's Wine; about 25 s once built. Run it alone.
# Usage: sh tools/macos/tests/frame-wait.sh
set -eu
cd "$(dirname "$0")/../../.."
log=$(mktemp "${TMPDIR:-/tmp}/frame-wait.XXXXXX")
trap 'rm -f "$log"' EXIT
trap 'exit 1' INT TERM
waits() { # waits 0|1: what one frame in twenty stands in its waits, in ms: late frames, then those on time
    VICTORY_FRAME_WAIT_DIRECT="$1" WINEMSYNC=1 sh tools/macos/test-wine.sh --offline --locked -p victory-gpu --lib -- \
        frame_waits_while_every_core_is_busy --ignored --nocapture > "$log" 2>&1 || { tail -20 "$log" >&2; exit 1; }
    grep '^frame-wait:' "$log" >&2
    sed -n 's/^frame-wait: every core busy, .* one in 20 \([0-9]*\)\..*/\1/p' "$log" | tr '\n' ' '
}
echo "as it is:" >&2
before=$(waits 0)
echo "with VICTORY_FRAME_WAIT_DIRECT=1:" >&2
after=$(waits 1)
set -- $before $after
[ $# = 4 ] || { echo "frame-wait: FAILED: a line is missing" >&2; exit 1; }
[ "$1" -ge 5 ] && [ "$2" -ge 5 ] || { echo "frame-wait: FAILED: the load held no frame up, so nothing was tested" >&2; exit 1; }
[ "$3" -lt 2 ] && [ "$4" -lt 5 ] || { echo "frame-wait: FAILED: the waits still held frames up" >&2; exit 1; }
echo "frame-wait: passed"
