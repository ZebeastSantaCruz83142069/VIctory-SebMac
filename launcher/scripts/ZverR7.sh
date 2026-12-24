#!/bin/sh
set -eu
unset CDPATH
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
umask 077
stop() { printf '%s\n' "$*" >&2; exit 1; }
dry=${FORJAVI_DRY_RUN:-0}
case "$#:${1:-}" in
    0:) ;;
    1:--dry-run) dry=1 ;;
    *) stop 'Expected no arguments or --dry-run.' ;;
esac
case "$dry" in 0|1) ;; *) stop 'Invalid dry-run mode.' ;; esac
here=$(cd -P "$(dirname "$0")" && pwd)
rt="${SEBMAC_RUNTIME:-$HOME/Library/Application Support/VIctory-SebMac/runtime-dev}"
case "$rt" in /*) ;; *) stop 'SEBMAC_RUNTIME must be an absolute macOS path.' ;; esac
[ -d "$rt" ] && [ ! -L "$rt" ] || stop "Missing R7 runtime at $rt"
cd "$rt"
[ -f RELEASE.sha256 ] && [ -r RELEASE.sha256 ] || stop 'R7 release verification failed. Missing RELEASE.sha256.'
/usr/bin/shasum -a 256 --status -c RELEASE.sha256 || stop 'R7 release verification failed.'
# The manifest checks file contents, but cannot check executable bits or
# missing symlinks. In particular, we need wineserver to wait before unlock.
for tool in target/wine-cx/bin/wine target/wine-cx/bin/wineserver \
    tools/macos/forjavi-play.sh tools/macos/play-main-mac.sh tools/macos/victory.sh; do
    [ -f "$tool" ] && [ -x "$tool" ] || stop "Missing or non-executable R7 dependency: $tool"
done
case "$0" in
    -s|/bin/sh|sh) wrapper=./tools/macos/forjavi-play.sh ;;
    *) wrapper="$here/forjavi-r7.sh" ;;
esac
[ -f "$wrapper" ] && [ -r "$wrapper" ] || stop "Missing R7 launcher helper at $wrapper"
unset RUST_LOG WINE WINEDLLPATH FORJAVI_BRIDGE FORJA_LOG_DIR CARGO_TARGET_DIR VICTORY_SET
. ./tools/macos/zver-r7.sh
export FORJA_TAG=r7 FORJAVI_DRY_RUN="$dry" FORJAVI_NO_BUILD=1 ZV_REBUILD=0 ZV_ALLOW_STALE=0
base="$HOME/Library/Application Support/VIctory-SebMac/R7-dev"
export WINEPREFIX="$base/wineprefix-play"
export VICTORY_DATA_DIR='C:\vmdata-zver-launcher'
game="${VICTORY_GAME_DIR:?Missing game directory}/game_scarlett_master.exe"
case "$game" in /*) ;; *) stop 'VICTORY_GAME_DIR must be an absolute macOS path.' ;; esac
exe="Z:$(printf '%s' "$game" | tr '/' '\\')"
if [ "$dry" = 1 ]; then
    printf 'VIctory-SebMac 1.0.0\nProfile: %s/tools/macos/zver-r7.sh\n' "$PWD"
    exec /bin/sh "$wrapper" recomendado "$exe" series-s
fi
tables="${VICTORY_BCPACK_TABLES:-$HOME/Library/Application Support/VIctory-SebMac/bcpack-tables.bin}"
case "$tables" in /*) ;; *) stop 'VICTORY_BCPACK_TABLES must be an absolute macOS path.' ;; esac
[ -f "$tables" ] && [ -r "$tables" ] || stop "Missing local BCPack tables at $tables. Builds staged from v1.0.2 on include them."
[ -f "$game" ] && [ -r "$game" ] && [ -s "$game" ] || stop "The game executable is missing or empty at $game"
digest=$(/usr/bin/shasum -a 256 "$tables" | cut -c1-64)
[ "$digest" = 1f1d4760419202bb5672f0c428ce51e456b5d08fbaec8f371d043fd94e01c36b ] || stop 'Incompatible BCPack tables.'

h="$HOME/Library/Caches/victory-macos/harness"
lock="$h/wine.lock"
mkdir -p "$h"
mkdir "$lock" 2>/dev/null || stop 'Another VIctory session holds the Wine lock. Nothing was stopped.'
printf '%s game\n' "$$" > "$lock/owner" || { rmdir "$lock"; exit 1; }
release_lock() {
    if [ -f "$lock/owner" ] && [ "$(cat "$lock/owner")" = "$$ game" ]; then
        rm "$lock/owner" && rmdir "$lock"
    fi
}
trap release_lock EXIT
interrupted=0
trap 'interrupted=1' HUP INT TERM
require_absent() {
    # Only pgrep status 1 proves no match. Treat inspection errors as busy.
    if /usr/bin/pgrep "$@" >/dev/null; then
        stop 'Wine or a game session is running. Try again after it closes.'
    else
        [ "$?" = 1 ] || stop 'Cannot verify that Wine and the game are idle.'
    fi
}
require_idle() {
    [ "$interrupted" = 0 ] || exit 130
    require_absent -x 'wine|wine64|wineserver|wineserver64|wine-preloader|wine64-preloader'
    require_absent -f 'victory[.]exe run|game_scarlett_master[.]exe|/wine-cx/bin/wine(server)?( |$)'
    [ "$(cat "$lock/owner")" = "$$ game" ] || stop 'Lost the Wine lock.'
}
check_disk() {
    free_kb=$(df -Pk "$HOME" | awk 'NR==2 {print $4}')
    case "$free_kb" in ''|*[!0-9]*) stop 'Cannot check free disk space.' ;; esac
    if [ "$free_kb" -lt 8388608 ]; then
        free_gib=$(awk -v k="$free_kb" 'BEGIN {printf "%.1f", k / 1048576}')
        /usr/bin/osascript -e "display dialog \"Only $free_gib GiB is free. R7 needs about 8 GiB for shader caches. Low space can prevent cache writes and cause repeated stutters.\" with title \"VIctory-SebMac 1.0.0\" buttons {\"Cancel\", \"Play anyway\"} default button \"Cancel\" cancel button \"Cancel\" with icon caution" >/dev/null 2>&1 || exit 0
    fi
}
# Wine normally has a relative dosdevices/c: link. An absolute link back to
# the player's original drive, or a linked save directory, defeats isolation.
check_data() {
    root=$1
    saves="$root/drive_c/vmdata-zver-launcher"
    for dir in "$root" "$root/drive_c" "$root/dosdevices" "$saves"; do
        [ -d "$dir" ] && [ ! -L "$dir" ] || stop "Missing or redirected directory at $dir"
    done
    [ "$root/dosdevices/c:" -ef "$root/drive_c" ] || stop 'The C drive does not point inside its own Wine prefix.'
    [ "$root/dosdevices/z:" -ef / ] || stop 'The Wine Z drive must map to / for R7 game and runtime paths.'
    [ -w "$saves" ] && [ -x "$saves" ] || stop "Save directory is not writable at $saves"
    links=$(/usr/bin/find "$saves" \( -type l -o \( -type f -links +1 \) \) -print) ||
        stop 'Could not check the save directory.'
    [ -z "$links" ] || stop 'A save path is a symbolic link or hard link. R7 cannot isolate these saves safely.'
}
require_idle
seed="$HOME/Library/Application Support/VIctory-SebMac/seed"
marker=.victory-r7-100-seeded
[ ! -L "$base" ] && [ ! -L "$WINEPREFIX" ] || stop 'The R7 play location is redirected.'
if [ ! -e "$WINEPREFIX" ]; then
    check_data "$seed"
    [ ! -e "$seed/$marker" ] && [ ! -L "$seed/$marker" ] || stop 'Unexpected seed marker in the original prefix.'
    check_disk
    mkdir -p "$base"
    scratch=$(mktemp -d "$base/.seed.XXXXXXXX")
    copy="$scratch/wineprefix-play"
    require_idle
    # macOS clone-on-write, recursive, preserving links without following them.
    # A failed copy is never a play prefix. Never merge, refresh or sync back.
    /bin/cp -cpRP "$seed" "$copy" || stop "Could not clone the idle prefix. Incomplete copy at $scratch"
    require_idle
    check_data "$copy"
    require_idle
    [ ! -e "$copy/$marker" ] && [ ! -L "$copy/$marker" ] || stop 'Unexpected seed marker in the original prefix.'
    printf '1.0.0-R7\n' > "$copy/$marker"
    [ ! -e "$WINEPREFIX" ] && [ ! -L "$WINEPREFIX" ] || stop 'A play prefix appeared during setup.'
    /bin/mv -n "$copy" "$base/"
    [ ! -e "$copy" ] || stop "The copy was left at $scratch because a prefix already exists."
    rmdir "$scratch"
    # Copy-on-write might have fallen back to a full copy.
    if [ "$free_kb" -ge 8388608 ]; then check_disk; fi
else
    check_disk
fi
[ -f "$WINEPREFIX/$marker" ] && [ ! -L "$WINEPREFIX/$marker" ] &&
    [ "$(cat "$WINEPREFIX/$marker")" = 1.0.0-R7 ] || stop 'Unrecognized R7 play prefix. Existing files were left in place.'
check_data "$WINEPREFIX"
if [ "$WINEPREFIX" -ef "$seed" ]; then stop 'The original prefix cannot be used for R7.'; fi
require_idle
status=0
/bin/sh "$wrapper" recomendado "$exe" series-s || status=$?
trap '' HUP INT TERM
"$rt/target/wine-cx/bin/wineserver" -w || status=1
[ "$interrupted" = 0 ] || exit 130
exit "$status"
