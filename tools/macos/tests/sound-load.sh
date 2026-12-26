#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Does the sound hold out while every core is busy? More threads than this Mac has cores work at the priorities of the
# title's frame threads, in two tests of the code the game runs:
# - the buffered output plays silence on the real output, fed by a mixer like the title's; a mixer below those threads
#   must run dry, or nothing was tested;
# - the XMA decoder's own thread fills 32 voices that such a mixer reads. Without VICTORY_XMA_FIRST=1 voices must fall
#   silent, or nothing was tested; with it they must not.
# Needs this checkout's Wine and an output device; nothing is heard or recorded. About 45 s once built. Run it alone.
# Usage: sh tools/macos/tests/sound-load.sh
set -eu
cd "$(dirname "$0")/../../.."
log=$(mktemp "${TMPDIR:-/tmp}/sound-load.XXXXXX")
trap 'rm -f "$log"' EXIT
trap 'exit 1' INT TERM
export VICTORY_AUDIO_REPORT=1 VICTORY_XMA_FAST=1 VICTORY_THREAD_PRIORITY=record_high WINEMSYNC=1
run() { # run TEST: its lines; fails as the test does
    ok=0
    sh tools/macos/test-wine.sh --offline --locked -p victory-hle --lib -- "$1" --ignored --nocapture > "$log" 2>&1 || ok=1
    grep '^sound-load:' "$log" || true
    [ "$ok" = 0 ] && grep -q 'test result: ok. 1 passed' "$log"
}
failed() {
    grep -v '^sound-load:' "$log" | tail -20 >&2
    echo "sound-load: FAILED: $1" >&2
    exit 1
}
run the_sound_holds_out_while_every_core_is_busy || failed "the output"
echo "the decoder as it was:"
if VICTORY_XMA_FIRST=0 run voices_are_filled_while_every_core_is_busy; then failed "no voice fell silent, so nothing was tested"; fi
grep -q 'voices fell silent' "$log" || failed "the decoder's test did not run"
echo "level with the mixer:"
VICTORY_XMA_FIRST=1 run voices_are_filled_while_every_core_is_busy || failed "voices still fell silent"
echo "sound-load: passed"
