#!/bin/sh
set -u
# This script's own folder (forjavi-r4.sh is beside it), found before the cd below.
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd) || exit 1
h="$HOME/Library/Caches/victory-macos/harness"
lock="$h/wine.lock"
mkdir -p "$h" || exit 1
if ! mkdir "$lock" 2>/dev/null; then echo "Another Victory session is using the lock; nothing was stopped."; exit 1; fi
printf '%s game\n' "$$" > "$lock/owner" || { rmdir "$lock"; exit 1; }
release_lock() { if [ -f "$lock/owner" ] && [ "$(cat "$lock/owner")" = "$$ game" ]; then rm "$lock/owner"; rmdir "$lock"; fi; }
trap release_lock EXIT
trap 'exit 130' HUP INT TERM
if pgrep -x 'wine|wineserver|wine64|wine-preloader|wine64-preloader' >/dev/null || pgrep -f 'victory[.]exe run|game_scarlett_master[.]exe' >/dev/null; then echo "Another Wine or game session is running; nothing was stopped."; exit 1; fi
test -d "${SEBMAC_LEGACY_ROOT:-$HOME/Library/Application Support/VIctory-SebMac/legacy}/zver-launcher-stamped/target/wineprefix-play/drive_c/vmdata-zver-launcher" || { echo "Separate Zver save folder is missing."; exit 1; }
export WINEPREFIX="${SEBMAC_LEGACY_ROOT:-$HOME/Library/Application Support/VIctory-SebMac/legacy}/zver-launcher-stamped/target/wineprefix-play"
cd "${SEBMAC_LEGACY_ROOT:-$HOME/Library/Application Support/VIctory-SebMac/legacy}/zver-r4-release" || exit 1
# Below 8 GB free the shader cache and the pipeline list cannot be saved (the game logs "Disk full"), and every
# later session compiles them again while you play. iCloud Drive can take 4 GB more at any time.
free_kb=$(df -Pk "$HOME" | awk 'NR==2 {print $4}')
if [ "${free_kb:-0}" -lt 8388608 ]; then
    free_gb=$(awk -v k="${free_kb:-0}" 'BEGIN {printf "%.1f", k / 1048576}')
    if ! osascript -e "display dialog \"Only $free_gb GB is free on this Mac. Zver R4 needs about 8 GB to save its shader cache; without it every session stutters again while shaders compile.\" with title \"Zver R4\" buttons {\"Cancel\", \"Play anyway\"} default button \"Play anyway\" with icon caution" >/dev/null 2>&1; then
        echo "Not started: only $free_gb GB free."
        exit 0
    fi
fi
unset RUST_LOG
export FORJA_TAG=r4 FORJAVI_DRY_RUN=${FORJAVI_DRY_RUN:-0} ZV_REBUILD=0 ZV_ALLOW_STALE=0
# R4's switches are the checkout's own profile, which its benchmark runs read too.
[ -r tools/macos/zver-r4.sh ] || { echo "The Zver R4 profile (tools/macos/zver-r4.sh) is missing."; exit 1; }
. ./tools/macos/zver-r4.sh
export VICTORY_CPU_LOAD=0
/bin/sh "$here/forjavi-r4.sh" recomendado "Z:$(printf '%s' "$VICTORY_GAME_DIR/game_scarlett_master.exe" | tr '/' '\\')" series-s
