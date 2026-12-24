#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Starts one packaged build of VIctory-SebMac with the launcher's options. The build is never changed: every file is
# checked against the build's own RELEASE.sha256 first.
# usage: start.sh [--dry-run] BUILD_DIR OPTIONS_FILE GAME_SETTINGS_FILE
#   BUILD_DIR           ~/Skydive/VIctory-SebMac-1.0.0-R7, or one of its rollbacks beside it
#   OPTIONS_FILE        a line NAME=value or -NAME for each switch that differs from the build's profile (Compose.swift)
#   GAME_SETTINGS_FILE  a line key=value for each value wanted in the game's own settings.xml (GameSettings.swift)
# From the environment: VL_APP, the launcher's own program, and VL_GAME_DIR, the game's folder if it is not at the usual
# place. Based on ZverR7.sh of VIctory Metal Launcher 404.1; the order of the checks is the same.
# It says what it does in lines for the launcher: "STATE <word> <text>" (verify, prepare, start, playing with the log's
# path, ended with the exit status, cancelled), "NOTE <sentence>", and "PROBLEM <sentence>" when it stops here.
set -eu
unset CDPATH
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
umask 077
state() { printf 'STATE %s\n' "$*"; }
note() { printf 'NOTE %s\n' "$*"; }
stop() { printf 'PROBLEM %s\n' "$*"; exit 1; }

dry=0
if [ "${1:-}" = --dry-run ]; then dry=1; shift; fi
[ "$#" = 3 ] || stop 'The launcher called its start script without a build and its options.'
rt=$1 options=$2 wanted=$3
app=${VL_APP:-} place=${VL_GAME_DIR:-}
unset VL_APP VL_GAME_DIR

# The build: a real folder beside the installed one, never a link to somewhere else.
name=${rt##*/}
case "$name" in
    VIctory-SebMac-1.0.0-R7|VIctory-SebMac-1.0.0-R7-?*) ;;
    *) stop "This is not a build of VIctory-SebMac 1.0.0: $rt" ;;
esac
[ "$rt" = "$HOME/Skydive/$name" ] && [ -d "$rt" ] && [ ! -L "$rt" ] || stop "There is no build at $rt"
[ -f "$rt/RELEASE.sha256" ] && [ -f "$rt/tools/macos/zver-r7.sh" ] || stop "$name is not a complete build."

# The options, before anything runs. The rules are those of OwnLine in Core.swift. LC_ALL=C: ranges mean ASCII only.
[ -r "$options" ] && [ -r "$wanted" ] || stop 'The options for this start could not be read.'
# grep stops at a zero byte and read leaves it out: with one the two would see different lines.
[ "$(tr -d '\000' < "$options" | wc -c)" = "$(wc -c < "$options")" ] || stop 'The options have a character that is not allowed.'
if LC_ALL=C grep -qavE '^(-VICTORY_[A-Z0-9_]+|VICTORY_[A-Z0-9_]+=[-A-Za-z0-9 ._,:;=+/@%()*]*)?$' "$options"; then
    bad=$(LC_ALL=C grep -avE '^(-VICTORY_[A-Z0-9_]+|VICTORY_[A-Z0-9_]+=[-A-Za-z0-9 ._,:;=+/@%()*]*)?$' "$options" |
        head -1 | LC_ALL=C tr -cd '[:print:]' | cut -c1-80)
    stop "The options have a line that is not allowed: $bad"
fi
kept='VICTORY_DATA_DIR|VICTORY_GAME_DIR|VICTORY_PLAYER_OPTIONS|VICTORY_SET|VICTORY_METAL_DLL|VICTORY_MSC_LIB|VICTORY_CACHE_DIR|VICTORY_METAL_CACHE|VICTORY_BCPACK_TABLES|VICTORY_PILOT'
if LC_ALL=C grep -qaE "^-?($kept)(=|\$)" "$options"; then
    bad=$(LC_ALL=C grep -aoE "^-?($kept)" "$options" | head -1)
    stop "The options may not change where saves, game and caches are: ${bad#-}"
fi

state 'verify Checking the build'
cd "$rt"
/usr/bin/shasum -a 256 --status -c RELEASE.sha256 ||
    stop "A file of $name is not as it was released, so nothing was started. Choose another build on the page Builds."
unset RUST_LOG WINE WINEDLLPATH FORJAVI_BRIDGE FORJA_LOG_DIR CARGO_TARGET_DIR VICTORY_SET
# The picture's size comes from the launcher's options, not from the file render-size.
export VICTORY_PLAYER_OPTIONS=0
. ./tools/macos/zver-r7.sh
while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
        '') ;;
        -*) unset "${line#-}" ;;
        *) export "${line%%=*}=${line#*=}" ;;
    esac
done < "$options"
export FORJA_TAG=r7 FORJAVI_DRY_RUN="$dry" FORJAVI_NO_BUILD=1 ZV_REBUILD=0 ZV_ALLOW_STALE=0
base="$HOME/Library/Application Support/VIctory-SebMac/1.0.0-R7"
export WINEPREFIX="$base/wineprefix-play"
export VICTORY_DATA_DIR='C:\vmdata-zver-launcher'
console=${VICTORY_CONSOLE:-series-s}
case "$console" in series-s|series-x) ;; *) stop "The console can be series-s or series-x, not $console" ;; esac
[ -z "$place" ] || export VICTORY_GAME_DIR="$place"
# The path goes to Wine with every / turned into \.
case "${VICTORY_GAME_DIR:-}" in /*) ;; *) stop 'Choose your game folder in Launch options.' ;; esac
case "$VICTORY_GAME_DIR" in *\\*|*'
'*) stop 'The folder of the game has a backslash or a line break in its path, which Wine cannot open.' ;; esac
game="$VICTORY_GAME_DIR/game_scarlett_master.exe"
if [ ! -r "$game" ]; then
    # macOS asks once whether this app may read Downloads. After a "no" the folder looks as if it were missing.
    if LC_ALL=C ls "$VICTORY_GAME_DIR" 2>&1 | grep -q 'Operation not permitted'; then
        stop "macOS does not let the launcher read the game's folder. Allow it in System Settings, Privacy & Security, Files & Folders."
    fi
    stop "The game was not found: $game"
fi
exe="Z:$(printf '%s' "$game" | tr '/' '\\')"
if [ "$dry" = 1 ]; then
    printf 'VIctory-SebMac 1.0.0\nBuild: %s\nProfile: %s/tools/macos/zver-r7.sh\n' "$name" "$PWD"
    exec ./tools/macos/forjavi-play.sh recomendado "$exe" "$console"
fi
[ -n "$app" ] && [ -x "$app" ] || stop "The launcher's own program was not found. Put the app back in Applications."

# Locally staged runtimes use external tables. Older private profiles already
# name their own input, covered by the build manifest above.
if [ -z "${VICTORY_BCPACK_TABLES:-}" ]; then
    tables="$HOME/Library/Application Support/VIctory-SebMac/bcpack-tables.bin"
    [ -f "$tables" ] && [ -r "$tables" ] || stop "Missing local BCPack tables at $tables"
    digest=$(/usr/bin/shasum -a 256 "$tables" | cut -c1-64)
    [ "$digest" = 1f1d4760419202bb5672f0c428ce51e456b5d08fbaec8f371d043fd94e01c36b ] || stop 'Incompatible BCPack tables.'
    export VICTORY_BCPACK_TABLES="$tables"
fi

state 'prepare Checking the saves'
h="$HOME/Library/Caches/victory-macos/harness"
lock="$h/wine.lock"
mkdir -p "$h"
# Asked to stop: looked at between the steps. Set before the lock is taken, or a stop at that very moment would leave it behind.
interrupted=0
trap 'interrupted=1' HUP INT TERM
if ! mkdir "$lock" 2>/dev/null; then
    owner=$(cut -d' ' -f1 "$lock/owner" 2>/dev/null || true)
    case "$owner" in
        ''|*[!0-9]*) ;;
        *) /bin/ps -p "$owner" >/dev/null 2>&1 ||
            stop "A session that has ended left its lock behind. If nothing of VIctory runs, remove the folder $lock" ;;
    esac
    [ "$(cut -d' ' -f2 "$lock/owner" 2>/dev/null)" != launcher-restore ] ||
        stop 'The launcher is putting saves back at this moment. Press Play again when it is done.'
    stop 'Another VIctory session runs. Close it first. Nothing was stopped.'
fi
printf '%s game\n' "$$" > "$lock/owner" || { rmdir "$lock"; stop 'The lock for this session could not be written.'; }
release_lock() {
    if [ -f "$lock/owner" ] && [ "$(cat "$lock/owner")" = "$$ game" ]; then
        rm "$lock/owner" && rmdir "$lock"
    fi
}
trap release_lock EXIT
require_absent() {
    # Only pgrep status 1 proves no match. Treat inspection errors as busy.
    if /usr/bin/pgrep "$@" >/dev/null; then
        stop 'Wine or a game session is running. Try again after it has closed.'
    else
        [ "$?" = 1 ] || stop 'It could not be checked whether Wine and the game are closed.'
    fi
}
require_idle() {
    if [ "$interrupted" != 0 ]; then state 'cancelled'; exit 130; fi
    require_absent -x 'wine|wine64|wineserver|wineserver64|wine-preloader|wine64-preloader'
    require_absent -f 'victory[.]exe run|game_scarlett_master[.]exe|/wine-cx/bin/wine(server)?( |$)'
    [ "$(cat "$lock/owner")" = "$$ game" ] || stop 'Another session took the lock.'
}
check_disk() {
    free_kb=$(df -Pk "$HOME" | awk 'NR==2 {print $4}')
    case "$free_kb" in ''|*[!0-9]*) stop 'The free disk space could not be checked.' ;; esac
    if [ "$free_kb" -lt 8388608 ]; then
        free_gib=$(awk -v k="$free_kb" 'BEGIN {printf "%.1f", k / 1048576}')
        state 'prepare Waiting for your answer: little disk space is left'
        if ! /usr/bin/osascript -e "display dialog \"Only $free_gib GiB is free. The game needs about 8 GiB for its shader caches. With less it can stutter again and again.\" with title \"VIctory\" buttons {\"Cancel\", \"Play anyway\"} default button \"Cancel\" cancel button \"Cancel\" with icon caution" >/dev/null 2>&1; then
            state 'cancelled'; exit 0
        fi
    fi
}
# Wine normally has a relative dosdevices/c: link. An absolute link back to
# the player's original drive, or a linked save directory, defeats isolation.
check_data() {
    root=$1
    saves="$root/drive_c/vmdata-zver-launcher"
    for dir in "$root" "$root/drive_c" "$root/dosdevices" "$saves"; do
        [ -d "$dir" ] && [ ! -L "$dir" ] || stop "A folder is missing or is a link: $dir"
    done
    [ "$root/dosdevices/c:" -ef "$root/drive_c" ] || stop 'The C drive does not point inside its own Wine folder.'
    links=$(/usr/bin/find "$saves" -type l -print) || stop 'The folder with the saves could not be checked.'
    [ -z "$links" ] || stop 'A part of the saves is a link. They could be written somewhere else, so nothing was started.'
}
require_idle
check_disk
seed="$HOME/Library/Application Support/VIctory-SebMac/seed"
if [ ! -e "$seed" ] && [ ! -L "$seed" ] && [ -d "$HOME/Skydive/zver-launcher-stamped/target/wineprefix-play" ]; then
    seed="$HOME/Skydive/zver-launcher-stamped/target/wineprefix-play"
fi
marker=.victory-r7-100-seeded
[ ! -L "$base" ] && [ ! -L "$WINEPREFIX" ] || stop 'The folder the game plays in is a link.'
if [ ! -e "$WINEPREFIX" ]; then
    state 'prepare Setting up the folder the game plays in'
    check_data "$seed"
    mkdir -p "$base"
    scratch=$(mktemp -d "$base/.seed.XXXXXXXX")
    copy="$scratch/wineprefix-play"
    require_idle
    # macOS clone-on-write, recursive, preserving links without following them.
    # A failed copy is never a play prefix. Never merge, refresh or sync back.
    /bin/cp -cpRP "$seed" "$copy" || stop "The Wine folder could not be copied. The part that was copied is in $scratch"
    require_idle
    check_data "$copy"
    require_idle
    [ ! -e "$copy/$marker" ] && [ ! -L "$copy/$marker" ] || stop 'The Wine folder to copy already carries the mark of a play folder.'
    printf '1.0.0-R7\n' > "$copy/$marker"
    [ ! -e "$WINEPREFIX" ] && [ ! -L "$WINEPREFIX" ] || stop 'A play folder appeared while this one was made.'
    /bin/mv -n "$copy" "$base/"
    [ ! -e "$copy" ] || stop "The copy was left at $scratch because a play folder already exists."
    rmdir "$scratch"
    # Copy-on-write might have fallen back to a full copy.
    if [ "$free_kb" -ge 8388608 ]; then check_disk; fi
fi
[ -f "$WINEPREFIX/$marker" ] && [ ! -L "$WINEPREFIX/$marker" ] &&
    [ "$(cat "$WINEPREFIX/$marker")" = 1.0.0-R7 ] || stop 'The folder the game plays in is not one of this version. It was left as it is.'
check_data "$WINEPREFIX"
if [ "$WINEPREFIX" -ef "$seed" ]; then stop 'The original Wine folder cannot be played in.'; fi
require_idle

# The game is closed and the lock is held: the only time its own settings may be written.
"$app" --game-settings "$wanted" "$WINEPREFIX/drive_c/vmdata-zver-launcher/7952987A/storage/settings/settings.xml" \
    "$HOME/Library/Application Support/VIctory-SebMac/Launcher/game-settings.json" 2>&1 ||
    note "The game's own settings could not be written. It starts with the ones it has."
# The rollbacks come without the folder for logs.
[ -d runs ] || mkdir runs
require_idle
state 'start Starting the game'
# The package names its log by the link runs/recomendado.log, set just before the game starts. Asked for beside the game,
# so that the game stays this script's own child, as it was tested.
link=runs/recomendado.log
before=$(readlink "$link" 2>/dev/null || true)
playing() {
    now=$(readlink "$link" 2>/dev/null || true)
    [ -n "$now" ] && [ "$now" != "$before" ] && state "playing $now"
}
(
    trap - EXIT HUP INT TERM
    n=0
    while [ "$n" -lt 600 ]; do
        if playing; then exit 0; fi
        n=$((n + 1)); sleep 0.5
    done
    exit 1
) &
look=$!
status=0
./tools/macos/forjavi-play.sh recomendado "$exe" "$console" || status=$?
trap '' HUP INT TERM
kill "$look" 2>/dev/null || true
wait "$look" 2>/dev/null || playing || true
"$rt/target/wine-cx/bin/wineserver" -w || status=1
state "ended $status"
[ "$interrupted" = 0 ] || exit 130
exit "$status"
