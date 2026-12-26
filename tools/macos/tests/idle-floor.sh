#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Can the title's idle threads run while macOS fills the efficiency cores with background work, as Spotlight does after
# a restart? Loops in macOS's background band stand in for it. Without VICTORY_STARTUP_FLOOR the thread must wait until
# they end (the black starts of 25 December 2026), with =world it must run at once. For a Mac with efficiency cores and
# this checkout's Wine; takes about half a minute once built. Run it alone.
# Usage: sh tools/macos/tests/idle-floor.sh
set -eu
cd "$(dirname "$0")/../../.."
cores=$(sysctl -n hw.perflevel1.logicalcpu 2>/dev/null || echo 0)
[ "$cores" -gt 0 ] || { echo "idle-floor: this Mac has no efficiency cores: nothing to test" >&2; exit 2; }
work=$(mktemp -d "${TMPDIR:-/tmp}/idle-floor.XXXXXX")
loops=
stop() { [ -z "$loops" ] || kill $loops 2>/dev/null || true; loops=; }
trap 'stop; rm -rf "$work"' EXIT
trap 'exit 1' INT TERM
turns() { # turns FLOOR SECONDS_OF_LOAD: prints the longest wait in ms
    n=0
    while [ "$n" -lt $((cores * 2)) ] && [ "$2" -gt 0 ]; do
        taskpolicy -b python3 -c 'import sys, time
end = time.time() + float(sys.argv[1])
while time.time() < end:
    for _ in range(20000): pass' "$2" &
        loops="$loops $!"
        n=$((n + 1))
    done
    SEBMAC_FLOOR="$1" sh tools/macos/test-wine.sh --offline --locked -p victory-hle --lib -- \
        the_other_idle_thread_gets_its_turn --ignored --nocapture > "$work/log" 2>&1 || { tail -20 "$work/log" >&2; exit 1; }
    stop
    wait 2>/dev/null || true
    grep '^idle-floor:' "$work/log" | sed 's/.*longest wait \([0-9]*\).*/\1/'
}
quiet=$(turns world 0)   # builds the test as well, before any load
before=$(turns order 9)
after=$(turns world 9)
echo "idle-floor: the longest wait of an idle thread: $quiet ms without load; with $((cores * 2)) background loops $before ms without the floor, $after ms with it"
[ -n "$before" ] && [ "$before" -ge 1000 ] || { echo "idle-floor: FAILED: the load did not hold the thread back, so nothing was tested" >&2; exit 1; }
[ -n "$after" ] && [ "$after" -lt 250 ] || { echo "idle-floor: FAILED: the floor did not let the thread run" >&2; exit 1; }
echo "idle-floor: passed"
