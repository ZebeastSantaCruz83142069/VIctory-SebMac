#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Does a frame wait while macOS keeps the holder of our lock off its core? A thread below normal takes a lock alone for
# 0.15 ms at a time while more threads than this Mac has cores work above it, as the title's do in a heavy frame. As it
# is, the frame's threads wait tens of milliseconds for it; with VICTORY_BUILDING_HOLDER_FIRST they must not. What counts
# is the part of a wait in which the holder has the lock. The other part, the holder in line behind another of the
# frame's threads, is printed: the switch does not change it, and it was up to 8 ms. Needs this checkout's Wine; takes
# about half a minute once built. Run it alone.
# Usage: sh tools/macos/tests/lock-holder.sh
set -eu
cd "$(dirname "$0")/../../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/lock-holder.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' INT TERM
sh tools/macos/metal-bridge.sh "$work/metal" tools/macos/gnullvm-cc.sh > "$work/log" 2>&1 || { tail -20 "$work/log" >&2; exit 1; }
export VICTORY_GPU=metal WINEMSYNC=1 WINEDLLPATH="$work/metal" VICTORY_METAL_NO_CACHE=1
VICTORY_METAL_DLL="Z:$(printf '%s' "$work" | tr / '\\')\\metal\\x86_64-windows\\victory_metal.dll"
export VICTORY_METAL_DLL
waits() { # waits first|as_is: prints the longest wait of the frame's threads for a holder, in ms
    SEBMAC_HOLDER="$1" sh tools/macos/test-wine.sh --offline --locked -p victory-gpu --lib -- \
        a_frame_waits_for_a_holder_kept_off_its_core --ignored --nocapture > "$work/log" 2>&1 || { tail -20 "$work/log" >&2; exit 1; }
    grep '^lock-holder:' "$work/log" >&2
    sed -n 's/^lock-holder: .*longest wait for a holder \([0-9]*\)\..*/\1/p' "$work/log"
}
before=$(waits as_is)
after=$(waits first)
[ -n "$before" ] && [ "$before" -ge 10 ] || { echo "lock-holder: FAILED: the load kept no holder off its core, so nothing was tested" >&2; exit 1; }
[ -n "$after" ] && [ "$after" -lt 10 ] || { echo "lock-holder: FAILED: the frame's threads still waited for a holder" >&2; exit 1; }
echo "lock-holder: passed"
