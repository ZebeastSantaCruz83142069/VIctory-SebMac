#!/bin/sh
# mac: builds victory.exe and the Metal bridge with the stamps tools/macos/forjavi-play.sh checks (as its
# ZV_REBUILD=1 does), without starting the game, and writes target/build-manifest.txt (commit, source state,
# SHA-256 of what was built), so a run's log can be tied to its sources.
# Offline: Cargo fetches no crate and rustup installs no toolchain; anything missing stops the build instead.
# Usage: tools/macos/build-stamped.sh
#   FORJAVI_BRIDGE=<folder in target/> as forjavi-play.sh (metal-forja); ZV_JOBS=<n> Cargo's jobs (4), at nice 10.
#   ZV_BRIDGE_ONLY=1: only the Metal bridge (seconds, a few MB). victory.exe stays with the stamp of its own build;
#   one whose sources changed since that commit is refused here, as forjavi-play.sh would refuse it.
# Commit first: a build from sources with uncommitted changes is stamped "dirty", and forjavi-play.sh refuses
# to start it unless ZV_ALLOW_STALE=1.
set -e
R=$(cd "$(dirname "$0")/../.." && pwd)
cd "$R"
B=${FORJAVI_BRIDGE:-metal-forja}
export CARGO_NET_OFFLINE=true RUSTUP_AUTO_INSTALL=0 CARGO_BUILD_JOBS="${ZV_JOBS:-4}"
# rustc as tools/macos/victory.sh finds it (Homebrew's rustup keeps its proxies off the default PATH).
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
g() { git -C "$R" "$@"; }
# The same source sets and stamp format as forjavi-play.sh's with_sources, tree_state and stamp.
tree_state() {
    t=$(g status --porcelain --untracked-files=all -- "$@" 2>/dev/null | cut -c4- | head -12 | tr '\n' ' ')
    if [ -z "$t" ]; then echo clean; else echo "dirty: $t"; fi
}
stamp() { printf 'commit=%s\ntree=%s\nbuilt=%s\n' "$2" "$3" "$(date '+%Y-%m-%d %H:%M:%S')" > "$1"; }
head=$(g rev-parse HEAD)
exe="target/x86_64-pc-windows-gnullvm/release/victory.exe"
dll="target/$B/x86_64-windows/victory_metal.dll"
so="target/$B/x86_64-unix/victory_metal.so"

st_exe=$(tree_state crates apps Cargo.toml Cargo.lock launcher/app/Resources/first-pipelines.txt ':(exclude,glob)crates/*/examples/**')
if [ "${ZV_BRIDGE_ONLY:-0}" = 1 ]; then
    was=$(sed -n 's/^commit=//p' "$exe.stamp" 2>/dev/null); was_tree=$(sed -n 's/^tree=//p' "$exe.stamp" 2>/dev/null)
    if [ ! -f "$exe" ] || [ -z "$was" ] || [ "$exe" -nt "$exe.stamp" ] || [ "$was_tree" != clean ] || [ "$st_exe" != clean ] ||
        ! g diff --quiet "$was" HEAD -- crates apps Cargo.toml Cargo.lock launcher/app/Resources/first-pipelines.txt ':(exclude,glob)crates/*/examples/**'; then
        echo "build-stamped: ZV_BRIDGE_ONLY=1: no victory.exe here built from these sources: build it too" >&2; exit 1
    fi
    st_exe="clean, unchanged since it was built from $was"
    echo "build-stamped: victory.exe stays (built from $(g rev-parse --short "$was"); its sources are the same)"
else
    echo "build-stamped: victory.exe from $(g rev-parse --short HEAD) (sources $st_exe)"
    # An inherited dry-run or alternate target must never stamp an older
    # executable with this checkout's revision.
    FORJAVI_BUILD_ONLY=1 FORJAVI_DRY_RUN=0 FORJAVI_NO_BUILD=0 CARGO_TARGET_DIR="$R/target" \
        nice -n 10 tools/macos/victory.sh
    stamp "$exe.stamp" "$head" "$st_exe"
fi

st_bridge=$(tree_state tools/macos/metal-bridge.sh tools/macos/metal-bridge-mach.sh tools/macos/metal-contact-rays.sh tools/macos/gnullvm-cc.sh)
echo "build-stamped: Metal bridge in target/$B (sources $st_bridge)"
nice -n 10 sh tools/macos/metal-bridge.sh "target/$B" tools/macos/gnullvm-cc.sh
stamp "target/$B/build.stamp" "$head" "$st_bridge"

{
    echo "commit=$head"
    echo "victory.exe sources: $st_exe"
    echo "bridge sources: $st_bridge"
    echo "built=$(date '+%Y-%m-%d %H:%M:%S %z')"
    echo "rustc=$(rustc --version 2>/dev/null)"
    shasum -a 256 "$exe" "$dll" "$so"
} > target/build-manifest.txt
cat target/build-manifest.txt
