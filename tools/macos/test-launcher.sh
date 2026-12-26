#!/bin/sh
# Tests what tools/macos/forjavi-play.sh says about what it would run (mac): the stamps ZV_REBUILD=1 leaves,
# stale builds (not started, exit 3), ZV_ALLOW_STALE=1 (a WARNING block), uncommitted sources (said in the header),
# builds without a stamp (judged by file times). Usage: tools/macos/test-launcher.sh
# Everything runs with FORJAVI_DRY_RUN=1 in a temporary clone of this checkout, with this checkout's launchers, a
# stand-in victory.exe, bridge and Wine: nothing is built and no game starts. The clone is removed at the end.
set -eu
R=$(cd "$(dirname "$0")/../.." && pwd)
t=$(mktemp -d "${TMPDIR:-/tmp}/forjavi-launcher-test.XXXXXX")
trap 'rm -rf "$t"' EXIT
git clone -q --no-checkout "$R" "$t/repo" && git -C "$t/repo" checkout -q "$(git -C "$R" rev-parse HEAD)" || exit 1
c="$t/repo"
gc() { git -C "$c" -c user.name=test -c user.email=test@invalid "$@"; }
for f in forjavi-play.sh victory.sh play-main-mac.sh; do cp "$R/tools/macos/$f" "$c/tools/macos/$f"; done
gc commit -qam "the launchers under test" --allow-empty || exit 1
mkdir -p "$t/wine/bin" "$t/wine/lib/external/D3DMetal.framework"
printf '#!/bin/sh\n' > "$t/wine/bin/wine"; chmod +x "$t/wine/bin/wine"
exe="$c/target/x86_64-pc-windows-gnullvm/release/victory.exe"
so="$c/target/metal-forja/x86_64-unix/victory_metal.so"
mkdir -p "$(dirname "$exe")" "$(dirname "$so")" "$c/target/metal-forja/x86_64-windows"
: > "$c/target/metal-forja/x86_64-windows/victory_metal.dll"
# `built <commit> <tree state>`: both built now (in the future, after every source file), with stamps.
built() {
    : > "$exe"; : > "$so"; touch -t 209901010000 "$exe" "$so"
    printf 'commit=%s\ntree=%s\nbuilt=test\n' "$1" "$2" > "$exe.stamp"
    cp "$exe.stamp" "$c/target/metal-forja/build.stamp"
    touch -t 209901010001 "$exe.stamp" "$c/target/metal-forja/build.stamp"
}
fails=0
# `run <name> <expected exit> <text the output must have> [<text it must not have>] [VAR=value ...]`
run() {
    name=$1; want=$2; has=$3; hasnt=$4; shift 4
    got=0
    out=$(cd "$c" && env WINE="$t/wine/bin/wine" FORJAVI_DRY_RUN=1 "$@" sh tools/macos/forjavi-play.sh recomendado X 2>&1) || got=$?
    if [ "$got" -ne "$want" ] || ! printf '%s' "$out" | grep -qF -- "$has" || { [ -n "$hasnt" ] && printf '%s' "$out" | grep -qF -- "$hasnt"; }; then
        echo "FAIL $name: exit $got (wanted $want), wanted \"$has\"${hasnt:+, not \"$hasnt\"}:"
        printf '%s\n' "$out" | grep -v '^VICTORY_\|^WINE\|^ROSETTA\|^DXC\|^/\|^Z:\|^run$\|^--' | sed 's/^/    /'
        fails=$((fails + 1))
    else
        echo "ok   $name"
    fi
}
head=$(gc rev-parse HEAD)
built "$head" clean
run "built from HEAD, clean" 0 "sources of victory.exe: clean; of the bridge: clean" "WARNING"
# The time step: no default sets it (the title's own 1/15 s); a value given from outside is passed and said.
run "time step unset: the title's own, not passed" 0 "time step: the title's own 1/15 s (VICTORY_TIME_STEP_MAX unset)" "VICTORY_TIME_STEP_MAX="
run "time step 0.25 given: passed and said" 0 "time step: up to 0.25 s (VICTORY_TIME_STEP_MAX=0.25)" "the title's own" VICTORY_TIME_STEP_MAX=0.25
run "time step 0.033 given: the title's own, said" 0 "time step: the title's own 1/15 s (VICTORY_TIME_STEP_MAX=0.033 is not longer than it)" "" VICTORY_TIME_STEP_MAX=0.033
run "time step 0.3: the nearest the title holds" 0 "time step: up to 1/3 s (VICTORY_TIME_STEP_MAX=0.3)" "" VICTORY_TIME_STEP_MAX=0.3
mkdir -p "$c/crates/victory-gpu/examples"; : > "$c/crates/victory-gpu/examples/local_tool.rs"
run "an untracked example is not a source of victory.exe" 0 "sources of victory.exe: clean" "uncommitted"
echo "// edit" >> "$c/crates/victory-gpu/src/lib.rs"
run "uncommitted edit: said, still started" 0 "dirty: crates/victory-gpu/src/lib.rs" "NOT STARTED"
: > "$c/crates/victory-gpu/src/new_module.rs"
run "an untracked source file counts" 0 "crates/victory-gpu/src/new_module.rs" "NOT STARTED"
gc add crates/victory-gpu/src/lib.rs crates/victory-gpu/src/new_module.rs
gc commit -qm "a change after the build"
run "sources changed since the build: not started" 3 "its sources changed since: crates/victory-gpu/src/lib.rs" ""
run "ZV_ALLOW_STALE=1: started, with a WARNING block" 0 "WARNING: STALE BUILD" "NOT STARTED" ZV_ALLOW_STALE=1
built "$(gc rev-parse HEAD)" "dirty: crates/victory-gpu/src/lib.rs"
run "built from uncommitted sources: not started" 3 "built from sources with uncommitted changes" ""
built "$(gc rev-parse HEAD)" clean
echo "x" >> "$c/tools/macos/metal-bridge.sh"; gc commit -qam "a bridge change"
run "the bridge's sources changed: not started" 3 "victory_metal.so was built from" "victory.exe was built from"
built "$(gc rev-parse HEAD)" clean
rm -f "$exe.stamp" "$c/target/metal-forja/build.stamp"
run "no stamp, built after every source file: started" 0 "no stamp" "NOT STARTED"
touch -t 200001010000 "$exe"
run "no stamp, a source file newer: not started" 3 "victory.exe (2000-01-01 00:00:00) is older than these of its sources" ""
rm -f "$so"
run "no bridge: not started" 3 "victory_metal.so is missing" ""
run "ZV_REBUILD=1 in a dry run: says it would build" 0 "ZV_REBUILD=1 would build" "NOT STARTED" ZV_REBUILD=1
[ "$fails" -eq 0 ] && echo "all passed" || { echo "$fails failed"; exit 1; }
