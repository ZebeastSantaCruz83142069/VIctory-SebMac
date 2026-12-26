#!/bin/bash
# The bridge's pipeline archive (VICTORY_METAL_CACHE) without the game: builds the bridge into
# target/bridge-archive, compiles N compute programs with D3DMetal's DXC (dxc-d3dmetal), and runs
# archive_test twice on a new cache folder. The first run must add N and save at exit; the second must
# find all N ("hits N, misses 0"). Then the same after a failed save, and saves one after another of render, mesh
# and compute pipelines that share programs: none may fail, and the second run must find all. Needs this checkout's target/wine-cx (CrossOver's wine) and
# target/dxc-d3dmetal (tools/macos/dxc-d3dmetal.sh builds it).
# Usage: tools/metal/bridge-archive/run.sh [N]   (default 6; ARCHIVE_TEST_THREADS, default 4, makes them side by side)
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
OUT="$ROOT/target/bridge-archive"
N=${1:-6}
if pgrep -qf 'victory\.exe run '; then echo "the game is running; run this when it isn't" >&2; exit 1; fi
RES="$ROOT/target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources"
export DXC_LIB="$RES/libdxcompiler.dylib" VICTORY_MSC_LIB="$RES/libmetalirconverter.dylib"
rm -rf "$OUT/cache" "$OUT/dxil"
mkdir -p "$OUT/dxil" "$OUT/cache"
sh "$ROOT/tools/macos/metal-bridge.sh" "$OUT/bridge" "$ROOT/tools/macos/gnullvm-cc.sh" >/dev/null
abi=$(sed -n 's/^#define ABI \([0-9]*\)$/\1/p' "$ROOT/tools/macos/metal-bridge.sh")
for k in $(seq 1 "$N"); do
    sed "s/@K@/$((k * 2 + 1))/" "$HERE/cs.hlsl" > "$OUT/dxil/cs_$k.hlsl"
    "$ROOT/target/dxc-d3dmetal" -T cs_6_6 -E main -Fo "$OUT/dxil/cs_$k.dxil" "$OUT/dxil/cs_$k.hlsl"
done
clang -arch x86_64 -O2 -fobjc-arc -framework Foundation -o "$OUT/archive_test" "$HERE/archive_test.m"
export VICTORY_METAL_CACHE="$OUT/cache" ARCHIVE_TEST_THREADS=${ARCHIVE_TEST_THREADS:-4}
for run in 1 2; do
    echo "== run $run"
    "$OUT/archive_test" "$OUT/bridge/x86_64-unix/victory_metal.so" "$abi" "$OUT"/dxil/cs_*.dxil 2>&1 | grep -E 'pipeline archive|made|FAILED|device'
done
ls -l "$OUT"/cache/*/pipelines*.metallib
# A failed save (the first, VICTORY_METAL_ARCHIVE_FAIL=1) on a new folder: its adds go to a new segment, saved at
# exit; the run after it must find all N.
rm -rf "$OUT/cache"
mkdir -p "$OUT/cache"
for run in failed after; do
    echo "== $run"
    [ $run = failed ] && export VICTORY_METAL_ARCHIVE_FAIL=1 || unset VICTORY_METAL_ARCHIVE_FAIL
    "$OUT/archive_test" "$OUT/bridge/x86_64-unix/victory_metal.so" "$abi" "$OUT"/dxil/cs_*.dxil 2>&1 | grep 'pipeline archive' | tail -1
done
# Pipelines added after a save, sharing a program with one saved or not: (before 17 December the saves after it
# failed, "missing 'vertex' stage", "expecting 'fragment' stage".)
for k in 1 2 3 4 5; do
    sed "s/@K@/$((k * 2 + 1))/" "$HERE/gfx.hlsl" > "$OUT/dxil/gfx_$k.hlsl"
    for stage in vs ms ps; do
        "$ROOT/target/dxc-d3dmetal" -T ${stage}_6_6 -E $stage -Fo "$OUT/dxil/${stage}_$k.dxil" "$OUT/dxil/gfx_$k.hlsl" >/dev/null
    done
done
D="$OUT/dxil"
render() { echo "$D/vs_$1.dxil,$D/ps_$2.dxil"; }
mesh() { echo "mesh:$D/ms_$1.dxil,$D/ps_$2.dxil"; }
compute() { echo "$D/cs_$1.dxil"; }
bad=0
again() { # <name> <program or +>...
    local name=$1 x line all=() n; shift
    for x in "$@"; do [ "$x" = + ] || all+=("$x"); done
    n=${#all[@]}
    rm -rf "$OUT/cache"; mkdir -p "$OUT/cache"
    line=$("$OUT/archive_test" "$OUT/bridge/x86_64-unix/victory_metal.so" "$abi" "$@" 2>&1 | grep 'pipeline archive: loaded' | tail -1)
    local first; first=$(echo "$line" | grep -oE 'misses [0-9]+|saves [0-9]+, failed [0-9]+' | tr '\n' ' ')
    line=$("$OUT/archive_test" "$OUT/bridge/x86_64-unix/victory_metal.so" "$abi" "${all[@]}" 2>&1 | grep 'pipeline archive: loaded' | tail -1)
    local second; second=$(echo "$line" | grep -oE 'hits [0-9]+, misses [0-9]+')
    if [[ "$first" == *"failed 0 "* && "$second" == "hits $n, misses 0" ]]; then x=ok; else x=WRONG; bad=1; fi
    echo "$x $name: first run $first; second $second; files $(ls "$OUT"/cache/*/pipelines*.metallib | wc -l | tr -d ' ')"
}
echo "== saved again"
again "compute after compute" $(compute 1) $(compute 2) + $(compute 3) $(compute 4)
again "nothing shared" $(render 1 1) $(mesh 2 2) + $(render 3 3) $(mesh 4 4)
again "a pixel program shared" $(render 1 1) $(render 2 2) + $(render 3 1) $(render 4 2)
again "a vertex program shared" $(render 1 1) + $(render 1 2)
again "a mesh program shared" $(mesh 1 1) + $(mesh 1 2)
again "compute among them" $(compute 1) $(compute 2) $(render 1 1) + $(compute 3) $(render 2 1)
again "three saves" $(render 1 1) $(mesh 1 1) + $(render 2 2) $(compute 1) + $(render 3 1) $(mesh 3 1)
# What a save that was cut off left goes at the next start, unless its process still runs. No process has the number 999999.
part=$(echo "$OUT"/cache/*/)pipelines-1-1-0.metallib.tmp
: > "$part.999999.0"; : > "$part.$$.0"
"$OUT/archive_test" "$OUT/bridge/x86_64-unix/victory_metal.so" "$abi" $(compute 1) >/dev/null 2>&1
if [ ! -e "$part.999999.0" ] && [ -e "$part.$$.0" ]; then echo "ok a save that was cut off"; else echo "WRONG a save that was cut off"; bad=1; fi
rm -f "$part.$$.0"
exit $bad
