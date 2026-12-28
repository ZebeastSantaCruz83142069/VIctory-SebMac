#!/bin/sh
# Plays with a ForjaVI profile (native Metal, Series S, 720p).
# Usage: tools/macos/forjavi-play.sh <profile> '<Windows path of the game executable>' [series-s|series-x]
#   profiles: recomendado (default), balanceado, baja, ultra-calidad
#   the console: the third argument, else VICTORY_CONSOLE, else series-s
# Run from the repository root after the build and bridge steps of docs/USAGE.md. It builds nothing itself unless
# ZV_REBUILD=1, and does not start a stale build unless ZV_ALLOW_STALE=1 (see "What runs is what was built" below).
# Any switch you set yourself before running this wins over the profile's (set to nothing counts as set).
# The log is runs/<date>_<time>_<profile>[_<tag>].log, and runs/<profile>.log links to the newest one.
#   FORJA_LOG_DIR=<folder> writes the logs there instead of runs/; FORJA_TAG=<word> names the run in the file name.
# It begins with what was run: the commit, when victory.exe and the Metal bridge were built, the switches given
# from outside; the game then prints every VICTORY_ variable it was started with ("switch         NAME=value").
# FORJAVI_DRY_RUN=1 prints the game's environment and command and starts nothing. WINE, WINEPREFIX and
# FORJAVI_BRIDGE (the bridge's folder in target/, metal-forja) are taken from outside too.
set -e
R=$(cd "$(dirname "$0")/../.." && pwd)
profile=${1:-recomendado}; exe=$2
[ -n "$exe" ] || { sed -n 3,13p "$0"; exit 2; }
case "$profile" in recomendado|balanceado|baja|ultra-calidad) ;; *) echo "unknown profile: $profile"; exit 2 ;; esac
console=${3:-${VICTORY_CONSOLE:-series-s}}
case "$console" in series-s|series-x) ;; *) echo "unknown console: $console (series-s or series-x)"; exit 2 ;; esac
# The switches given from outside, for the log, before any default below is added.
given=$(env | grep '^VICTORY_' | sort | tr '\n' ' ')
# Sets a variable unless it is set already (as play-main-mac.sh does).
d() { eval "[ -n \"\${$1+x}\" ]" || export "$1=$2"; }
d WINEMSYNC 1
d VICTORY_PIPELINE_WAIT_MS 50;            d VICTORY_METAL_MSC_APPLE10_FLAGS 1
d VICTORY_EXPOSURE_REALTIME 0;            d VICTORY_METAL_RESIDENCY_BATCH 1
d VICTORY_METAL_WRITABLE_ALIAS 1;         d VICTORY_METAL_SERIAL_NO_BARRIER 1
d VICTORY_PATCH_AMD wait
# The console the game is told (its --console below), in the environment for the log and play-main-mac.sh.
export VICTORY_CONSOLE="$console"
B=${FORJAVI_BRIDGE:-metal-forja}
case "$profile" in
  recomendado)   d VICTORY_METAL_CONCURRENT_PIPES c52d2de583aa484a,e09a85fc9ec0122c
                 d VICTORY_MWAITX_WAKE 1;             d VICTORY_MWAITX_US 250
                 d VICTORY_METAL_HIGH_PRIORITY 1;     d VICTORY_PIPELINE_WAITED_FAST 1
                 d VICTORY_METAL_ASYNC_RESIDENCY 1 ;;
  baja)          d VICTORY_RENDER_SCALE 0.5;          d VICTORY_LOD_SCALE 0.5 ;;
  ultra-calidad) d VICTORY_OUTPUT 1920x1080;          d VICTORY_METAL_TEX_MIP_DROP 1
                 d VICTORY_METAL_CONCURRENT_PIPES c52d2de583aa484a ;;
esac
cd "$R"
d VICTORY_GPU metal
d VICTORY_OUTPUT 1280x720
d VICTORY_METAL_TEX_MIP_DROP 2
d VICTORY_METAL_DLL "Z:$(echo "$R" | tr '/' '\\')\\target\\$B\\x86_64-windows\\victory_metal.dll"
export WINEDLLPATH="$R/target/$B:${WINEDLLPATH:-}"
d VICTORY_MSC_LIB "$R/target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib"
d VICTORY_NATIVE_CLEAR_LOOPS 1;           d VICTORY_NATIVE_SSE4A 1

# What runs is what was built (mac). Nothing is built here unless ZV_REBUILD=1: then victory.exe (through
# tools/macos/victory.sh, FORJAVI_BUILD_ONLY=1, as a run builds it) and the Metal bridge, before the log begins; each
# build leaves a stamp beside what it built (the commit and whether its sources were clean). victory.exe or the
# bridge built before the last change to its sources, or from sources with uncommitted changes, is not started (exit
# 3) unless ZV_ALLOW_STALE=1; then the log begins with a WARNING block. One built without a stamp (by hand) is stale if a
# file of its sources was written after it. FORJAVI_DRY_RUN=1 prints the same verdict and ends as a run would.
# CARGO_TARGET_DIR (absolute), as tools/macos/victory.sh asks Cargo: victory.exe built into another target folder
# (mac: a dev build beside the stable one), judged by its own stamp; the log's header names it.
exe_built="${CARGO_TARGET_DIR:-$R/target}/x86_64-pc-windows-gnullvm/release/victory.exe"
dll_built="$R/target/$B/x86_64-windows/victory_metal.dll"
so_built="$R/target/$B/x86_64-unix/victory_metal.so"
exe_stamp="$exe_built.stamp"
so_stamp="$R/target/$B/build.stamp"
built() { [ -e "$1" ] && stat -f '%Sm' -t '%Y-%m-%d %H:%M:%S' "$1" || echo MISSING; }
g() { git -C "$R" "$@"; }
# `with_sources exe|bridge <command>...`: the command with the sources of victory.exe or of the bridge appended (examples
# are not part of victory.exe).
with_sources() {
    k=$1; shift
    case "$k" in
        exe) "$@" crates apps Cargo.toml Cargo.lock launcher/app/Resources/first-pipelines.txt ':(exclude,glob)crates/*/examples/**' ;;
        *) "$@" tools/macos/metal-bridge.sh tools/macos/metal-bridge-mach.sh tools/macos/metal-contact-rays.sh tools/macos/gnullvm-cc.sh ;;
    esac
}
# "clean", or "dirty:" and the changed and untracked files among the paths given.
tree_state() {
    t=$(g status --porcelain --untracked-files=all -- "$@" 2>/dev/null | cut -c4- | head -12 | tr '\n' ' ')
    if [ -z "$t" ]; then echo clean; else echo "dirty: $t"; fi
}
problems=; notes=
problem() { problems="${problems}forjavi-play:   $1
"; }
# `judge exe|bridge <built file> <stamp> <name>`: sets `line` (for the log) and adds to `problems`.
judge() {
    k=$1; a=$2; s=$3; n=$4
    if [ ! -e "$a" ]; then line="$n MISSING"; problem "$n is missing: build it (ZV_REBUILD=1)"; return 0; fi
    at=$(built "$a")
    if [ -f "$s" ] && [ ! "$a" -nt "$s" ]; then
        sc=$(sed -n 's/^commit=//p' "$s"); st=$(sed -n 's/^tree=//p' "$s")
        short=$(g rev-parse --short "$sc" 2>/dev/null) || short=$sc
        line="$n $at, from $short, sources $st"
        if ! g cat-file -e "$sc^{commit}" 2>/dev/null; then
            problem "$n was built from commit $sc, which this checkout does not have"
        elif ! with_sources "$k" g diff --quiet "$sc" HEAD --; then
            problem "$n was built from $short; its sources changed since: $(with_sources "$k" g diff --name-only "$sc" HEAD -- | head -6 | tr '\n' ' ')"
        fi
        case "$st" in dirty*) problem "$n was built from sources with uncommitted changes ($st)" ;; esac
    else
        line="$n $at, no stamp (not built with ZV_REBUILD=1: the sources it was built from are unknown)"
        # Commits come after builds here (build, check, commit), so a commit's time says nothing; a source file
        # written after the build (an edit, a checkout) does.
        newer=$(with_sources "$k" g ls-files -- | while IFS= read -r f; do [ ! "$R/$f" -nt "$a" ] || echo "$f"; done | head -6 | tr '\n' ' ')
        [ -z "$newer" ] || problem "$n ($at) is older than these of its sources: $newer"
    fi
}
# `stamp exe|bridge <file> <commit> <tree state>`: written after a build that succeeded.
stamp() { printf 'commit=%s\ntree=%s\nbuilt=%s\n' "$3" "$4" "$(date '+%Y-%m-%d %H:%M:%S')" > "$2"; }
rebuild() {
    head=$(g rev-parse HEAD)
    st=$(with_sources exe tree_state)
    echo "forjavi-play: ZV_REBUILD=1: building victory.exe (sources $st)" >&2
    FORJAVI_BUILD_ONLY=1 tools/macos/victory.sh || { echo "forjavi-play: the build of victory.exe failed: not started" >&2; exit 1; }
    stamp exe "$exe_stamp" "$head" "$st"
    st=$(with_sources bridge tree_state)
    echo "forjavi-play: ZV_REBUILD=1: building the Metal bridge in target/$B (sources $st)" >&2
    sh tools/macos/metal-bridge.sh "target/$B" tools/macos/gnullvm-cc.sh || { echo "forjavi-play: the build of the bridge failed: not started" >&2; exit 1; }
    stamp bridge "$so_stamp" "$head" "$st"
}
# The longest step of the title's clamped timers, as victory-loader's time_step.rs takes VICTORY_TIME_STEP_MAX: unset,
# empty, or 1/15 s or less, the title's own 1/15 s (no default sets it since 12 December 2026; it was 0.25 before);
# over 1/15 up to 2, the nearest step the title holds (of two as near, the shorter); anything else is refused.
time_step() {
    [ -n "${VICTORY_TIME_STEP_MAX+x}" ] || { echo "the title's own 1/15 s (VICTORY_TIME_STEP_MAX unset)"; return 0; }
    LC_ALL=C awk -v v="$VICTORY_TIME_STEP_MAX" -v own="the title's own 1/15 s" 'BEGIN {
        s = v; gsub(/^[ \t]+|[ \t]+$/, "", s)
        if (s == "") { print own " (VICTORY_TIME_STEP_MAX empty)"; exit }
        if (s !~ /^[+-]?([0-9]+[.]?[0-9]*|[.][0-9]+)([eE][+-]?[0-9]+)?$/) { print own " (VICTORY_TIME_STEP_MAX=" v " is refused: not a number)"; exit }
        x = s + 0
        if (x <= 0.0666667) { print own " (VICTORY_TIME_STEP_MAX=" v " is not longer than it)"; exit }
        if (x > 2) { print own " (VICTORY_TIME_STEP_MAX=" v " is refused: over 2 s)"; exit }
        n = split("0.1 0.125 0.2 0.25 0.3333333 0.5 0.75 1 2", c, " "); b = c[1]
        for (i = 2; i <= n; i++) if ((c[i] - x) ^ 2 < (b - x) ^ 2) b = c[i]
        print "up to " (b == 0.3333333 ? "1/3" : b) " s (VICTORY_TIME_STEP_MAX=" v ")"
    }'
}
# Sets `warning` and `header` (the log's first lines) or ends: exit 3 if what would run is stale and ZV_ALLOW_STALE is not 1.
verdict() {
    judge exe "$exe_built" "$exe_stamp" victory.exe; exe_line=$line
    [ -z "${CARGO_TARGET_DIR:-}" ] || exe_line="$exe_line (target folder $CARGO_TARGET_DIR)"
    judge bridge "$so_built" "$so_stamp" victory_metal.so; so_line=$line
    tree=$(with_sources exe tree_state); btree=$(with_sources bridge tree_state)
    commit=$(g rev-parse --short HEAD 2>/dev/null) || commit=unknown
    [ "$tree$btree" = cleanclean ] || commit="$commit with uncommitted changes"
    if [ -n "$problems" ] && [ "${ZV_ALLOW_STALE:-0}" != 1 ]; then
        printf 'forjavi-play: NOT STARTED: what would run is not what HEAD builds:\n%s' "$problems" >&2
        echo "forjavi-play: build it (ZV_REBUILD=1), or run it anyway (ZV_ALLOW_STALE=1; the log then says so)" >&2
        exit 3
    fi
    warning=
    [ -z "$problems" ] || warning="forjavi-play: ==================== WARNING: STALE BUILD (ZV_ALLOW_STALE=1) ====================
${problems}forjavi-play: ================================================================================
"
    header="forjavi-play: commit $commit
forjavi-play: sources of victory.exe: $tree; of the bridge: $btree
forjavi-play: built $exe_line
forjavi-play: built victory_metal.dll $(built "$dll_built"), $so_line
forjavi-play: time step: $(time_step)
"
}

# FORJAVI_DRY_RUN=1: nothing is built, stopped, waited for, logged or started; the verdict on what would run is printed,
# then tools/macos/victory.sh prints the environment and the command the game would get.
if [ "${FORJAVI_DRY_RUN:-0}" = 1 ]; then
    if [ "${ZV_REBUILD:-0}" = 1 ]; then
        echo "forjavi-play: dry run: ZV_REBUILD=1 would build victory.exe and the bridge first"
    else
        verdict
        printf '%s%s' "$warning" "$header"
    fi
    [ "${VICTORY_CPU_LOAD:-0}" != 1 ] || echo "forjavi-play: dry run: VICTORY_CPU_LOAD=1 would start tools/macos/cpu-load.py beside the game (nice 19)"
    export FORJAVI_NO_BUILD=1
    exec tools/macos/play-main-mac.sh "$exe" --console "$console"
fi

# The run before must be gone, not only told to go: a victory.exe still unloading keeps its GPU memory counted, and a
# game started beside it ran into the accelerator's limit and froze macOS (10 December). Its wineserver is told to
# end, then both are waited for (3 minutes at most; then nothing is started). The prefix and the Wine are the ones
# tools/macos/victory.sh will use (WINEPREFIX, WINE; a relative WINE is from the repository root, as there).
wine=${WINE:-$R/target/wine-cx/bin/wine}
WINEPREFIX="${WINEPREFIX:-$R/target/wineprefix-play}" "$(dirname "$wine")/wineserver" -k 2>/dev/null || true
alive() { pgrep -f 'victory\.exe run |wine-cx/.*bin/wineserver' 2>/dev/null | tr '\n' ' '; }
waited=0
while old=$(alive); [ -n "$old" ]; do
    [ "$waited" -lt 180 ] || { echo "forjavi-play: an earlier victory.exe or wineserver is still there after ${waited} s (pid $old): not starting beside it. End it (kill $old), or wait, and run this again." >&2; exit 1; }
    [ "$waited" -gt 0 ] || echo "forjavi-play: waiting for the run before to end (pid $old)..." >&2
    sleep 1; waited=$((waited + 1))
done

[ "${ZV_REBUILD:-0}" != 1 ] || rebuild
verdict
export FORJAVI_NO_BUILD=1
dir=${FORJA_LOG_DIR:-$R/runs}
mkdir -p "$dir" "$R/runs"
stamp=$(date '+%Y%m%d_%H%M%S')
log="$dir/${stamp}_$profile${FORJA_TAG:+_$FORJA_TAG}.log"
{
    printf '%s' "$warning"
    echo "forjavi-play: started $(date '+%Y-%m-%d %H:%M:%S %z') profile=$profile tag=${FORJA_TAG:-none} log=$log"
    printf '%s' "$header"
    [ "$waited" -eq 0 ] || echo "forjavi-play: waited $waited s for the run before to end"
    echo "forjavi-play: switches given from outside: ${given:-none}"
} > "$log"
# runs/<profile>.log names the newest log. An older launcher wrote the log itself there: such a file is kept beside it.
latest="$R/runs/$profile.log"
if [ -e "$latest" ] && [ ! -L "$latest" ]; then mv "$latest" "$R/runs/$profile-before-$stamp.log"; fi
ln -sfn "$log" "$latest"
echo "ForjaVI ($profile). Log: $log"
# VICTORY_CPU_LOAD=1: a line a minute on the Mac's cores (the game, Wine, MTLCompilerService, everything else) into
# <log without .log>.cpu.txt and a summary at the end of the log, by tools/macos/cpu-load.py at nice 19 beside the game;
# it ends with the game. Off by default.
if [ "${VICTORY_CPU_LOAD:-0}" = 1 ]; then
    nice -n 19 python3 tools/macos/cpu-load.py "$log" $$ < /dev/null > /dev/null 2>> "$log" &
fi
exec tools/macos/play-main-mac.sh "$exe" --console "$console" >> "$log" 2>&1
