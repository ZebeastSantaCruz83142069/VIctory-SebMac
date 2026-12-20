#!/bin/sh
# mac: one bounded test run through tools/macos/forjavi-play.sh, for comparisons that must not run away.
# Usage: tools/macos/bounded-run.sh <profile> '<Windows path of the game executable>' [series-s|series-x]
#   with the switches in the environment, as for forjavi-play.sh (FORJA_TAG names the run; set one).
# - Starts nothing beside another run: if any victory.exe or wine-cx wineserver is alive (another checkout's,
#   another session's), it ends at once (exit 5) instead of waiting as forjavi-play.sh does.
# - Before starting, waits for thermal pressure 0 (com.apple.system.thermalpressurelevel; at most ZV_COOL_MAX, 600 s),
#   then ZV_COOL_SECONDS more (0), so runs compared start from the same state. Starts nothing with less than
#   ZV_MIN_FREE_GIB (1.5) free on this checkout's volume (exit 4).
# - Ends the game it started ZV_AFTER_WORLD seconds after the world came (the first summary with gpu_ms of 20 or
#   more; unset: no such end), after ZV_RUN_SECONDS (240) at most, or earlier on heavy thermal pressure (2 or more),
#   low free space, a GPU command buffer failure (ZV_STOP_ON_GPU_ERROR=1, the default) or the game ending by
#   itself. Only this checkout's prefix is ended (its wineserver -k): nothing of another prefix is touched.
# - ZV_SHOT_AT=<s> (with VICTORY_METAL_SHOT unset): the bridge's frame capture (VICTORY_METAL_SHOT, PNGs of the next
#   frame's large render targets, presented plane and window picture) into <log>.shots/, s seconds after the
#   world came. The capture sets the layer framebufferOnly NO for the whole run: give it to every run compared.
# - Every 5 s a line goes to <log>.monitor.txt: seconds, thermal pressure, free GiB, failures so far, and every
#   30 s the GPU driver's "Alloc system memory" minus "In use system memory" (DEVELOPING.md: over 1.5 GB in slow runs).
# - Then prints tools/macos/fps-window.py's report of the log (ZV_WINDOW: its options; "--skip 10 --seconds 60").
set -e
R=$(cd "$(dirname "$0")/../.." && pwd)
cd "$R"
[ -n "$2" ] || { sed -n 2,22p "$0"; exit 2; }
profile=$1
secs=${ZV_RUN_SECONDS:-240}; minfree=${ZV_MIN_FREE_GIB:-1.5}; stop_err=${ZV_STOP_ON_GPU_ERROR:-1}
after_world=${ZV_AFTER_WORLD:-}; shot_at=${ZV_SHOT_AT:-}
wine=${WINE:-$R/target/wine-cx/bin/wine}
prefix=${WINEPREFIX:-$R/target/wineprefix-play}
free_gib() { df -k "$R" | awk 'NR==2{printf "%.2f", $4/1048576}'; }
pressure() { notifyutil -g com.apple.system.thermalpressurelevel 2>/dev/null | awk '{print $2+0}'; }
slack_gb() {
    ioreg -r -c AGXAccelerator -d 1 2>/dev/null | awk -F= '
        /"Alloc system memory"=/ { match($0, /"Alloc system memory"=[0-9]+/); a = substr($0, RSTART + 22, RLENGTH - 22) + 0 }
        /"In use system memory"=/ { match($0, /"In use system memory"=[0-9]+/); u = substr($0, RSTART + 23, RLENGTH - 23) + 0 }
        END { if (a > 0) printf "%.2f", (a - u) / 1e9; else printf "?" }'
}
alive() { pgrep -f 'victory\.exe run |wine-cx/.*bin/wineserver' 2>/dev/null | tr '\n' ' '; }
# The first summary with gpu_ms of 20 or more: the world (fps-window.py's anchor).
# The log's colour codes (tracing's, when it writes them) are left out first.
world_came() { perl -ne 's/\e\[[0-9;]*m//g; if (/metal frame summary frame=\d+ fps=[\d.]+ frame_ms=[\d.]+ gpu_ms=(\d+(?:\.\d+)?)/ && $1 >= 20) { $w = 1; last } END { exit($w ? 0 : 1) }' "$1"; }

# (a run's wineserver can take a few seconds to go after the run ends)
n=0; while [ -n "$(alive)" ] && [ "$n" -lt 60 ]; do sleep 2; n=$((n + 2)); done
old=$(alive)
[ -z "$old" ] || { echo "bounded-run: another run is alive (pid $old): not starting beside it" >&2; exit 5; }
awk -v f="$(free_gib)" -v m="$minfree" 'BEGIN { exit !(f >= m) }' ||
    { echo "bounded-run: $(free_gib) GiB free, under $minfree: not starting" >&2; exit 4; }
n=0; while [ "$(pressure)" -gt 0 ] && [ "$n" -lt "${ZV_COOL_MAX:-600}" ]; do sleep 5; n=$((n + 5)); done
[ "$(pressure)" -eq 0 ] || { echo "bounded-run: thermal pressure $(pressure) after ${n} s: not starting" >&2; exit 4; }
[ "${ZV_COOL_SECONDS:-0}" -eq 0 ] || sleep "$ZV_COOL_SECONDS"
[ -z "$(alive)" ] || { echo "bounded-run: another run started meanwhile: not starting beside it" >&2; exit 5; }

shots=
if [ -n "$shot_at" ] && [ -z "${VICTORY_METAL_SHOT:-}" ]; then
    shots="$R/runs/shots-$(date +%Y%m%d_%H%M%S)-${FORJA_TAG:-run}"
    mkdir -p "$shots"
    export VICTORY_METAL_SHOT="$shots"
fi
before=$(readlink "runs/$profile.log" 2>/dev/null || true)
tools/macos/forjavi-play.sh "$@" > /dev/null 2>&1 &
pid=$!
stopped=
stop() {
    [ -n "$stopped" ] && return 0
    stopped=1
    WINEPREFIX="$prefix" "$(dirname "$wine")/wineserver" -k 2>/dev/null || true
    n=0; while kill -0 "$pid" 2>/dev/null && [ "$n" -lt 60 ]; do sleep 1; n=$((n + 1)); done
}
trap 'stop; exit 130' INT TERM

# The log forjavi-play.sh links as runs/<profile>.log once it starts.
log=; n=0
while [ -z "$log" ] && [ "$n" -lt 30 ]; do
    l=$(readlink "runs/$profile.log" 2>/dev/null || true)
    [ -n "$l" ] && [ "$l" != "$before" ] && log=$l
    kill -0 "$pid" 2>/dev/null || break
    sleep 1; n=$((n + 1))
done
[ -n "$log" ] || { stop; echo "bounded-run: forjavi-play.sh started no log (it exits 3 on a stale build; try FORJAVI_DRY_RUN=1)" >&2; exit 1; }
mon="${log%.log}.monitor.txt"
[ -z "$shots" ] || echo "shots in $shots" >> "$mon"
echo "bounded-run: log $log, ending after ${secs} s at most${after_world:+, $after_world s after the world came}"
t=0; reason="time ($secs s)"; world=; shot_done=
while :; do
    sleep 5; t=$((t + 5))
    if ! kill -0 "$pid" 2>/dev/null; then reason="the game ended by itself"; break; fi
    if [ -z "$world" ] && world_came "$log"; then world=$t; echo "t=$t world came" >> "$mon"; fi
    if [ -n "$world" ] && [ -n "$shots" ] && [ -z "$shot_done" ] && [ $((t - world)) -ge "$shot_at" ]; then
        : > "$shots/go"; shot_done=$t; echo "t=$t shot asked" >> "$mon"
    fi
    p=$(pressure); f=$(free_gib)
    fails=$(grep -a -c -E 'command buffer [0-9]+ failed' "$log" 2>/dev/null || true)
    s=; [ $((t % 30)) -ne 0 ] || s=" gpu_slack_gb=$(slack_gb)"
    echo "t=$t pressure=$p free_gib=$f cb_failures=${fails:-0}$s" >> "$mon"
    if [ "${p:-0}" -ge 2 ]; then reason="thermal pressure $p"; break; fi
    if ! awk -v f="$f" -v m="$minfree" 'BEGIN { exit !(f >= m) }'; then reason="free space $f GiB"; break; fi
    if [ "$stop_err" = 1 ] && [ "${fails:-0}" -gt 0 ]; then reason="GPU command buffer failure"; break; fi
    if [ -n "$world" ] && [ -n "$after_world" ] && [ $((t - world)) -ge "$after_world" ]; then
        reason="$after_world s after the world came (at $world s)"; break
    fi
    [ "$t" -lt "$secs" ] || break
done
stop
echo "bounded-run: stopped after $t s: $reason" | tee -a "$log"
# shellcheck disable=SC2086
python3 -I tools/macos/fps-window.py "$log" ${ZV_WINDOW:-}
