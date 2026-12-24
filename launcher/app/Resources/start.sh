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
# It says what it does in lines for the launcher: "STATE <word> <text>" (verify, prepare, shaders with how many are done
# and how many there are, start, playing with the log's path, ended with the exit status, cancelled), "NOTE <sentence>", and
# "PROBLEM <sentence>" when it stops here. The signal TERM calls the start off, USR1 leaves out the rest of the shaders.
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
rt=$1 options=$2 wanted=$3 own=$(cd "$(dirname "$0")" && pwd)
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

# Packed textures are read with a table file, which comes with the launcher. A build that names one of its own has it in the
# list of checksums looked at above. Up to 1.1.4 players had to put the file into the support folder themselves.
if [ -z "${VICTORY_BCPACK_TABLES:-}" ]; then
    for tables in "$own/bcpack-tables.bin" "$HOME/Library/Application Support/VIctory-SebMac/bcpack-tables.bin"; do
        [ -f "$tables" ] && [ -r "$tables" ] || continue
        digest=$(/usr/bin/shasum -a 256 "$tables" | cut -c1-64)
        [ "$digest" = 1f1d4760419202bb5672f0c428ce51e456b5d08fbaec8f371d043fd94e01c36b ] || continue
        export VICTORY_BCPACK_TABLES="$tables"
        break
    done
    [ -n "${VICTORY_BCPACK_TABLES:-}" ] ||
        stop "The launcher's table file for textures is missing or damaged. Download the launcher again."
fi

state 'prepare Checking the saves'
h="$HOME/Library/Caches/victory-macos/harness"
lock="$h/wine.lock"
mkdir -p "$h"
# Asked to stop: looked at between the steps. Set before the lock is taken, or a stop at that very moment would leave it behind.
interrupted=0 skipped=0
trap 'interrupted=1' HUP INT TERM
trap 'skipped=1' USR1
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
# The game's shaders are translated before it starts, not while it plays: it waits for a shader that is not there, and one
# of them takes 45 to 76 seconds (M1 Max), so a first session stood still for up to 14 seconds at a time. victory.exe does
# it (translate --cache) with the surroundings of this very start, since a translation fits only the switches it was made
# with. What the cache has is kept: a pass that was cut off goes on where it was. No failure here stops the game.
#
# Switches that no translation depends on, so that a change of them is no reason for another pass. Only names that the
# translator does not read may stand here (tests/start-script.sh looks); one that is missing costs a short pass, no more.
apart='FRAMEGEN|FRAMEGEN_[A-Z_]*|WINDOW_[A-Z_]*|RENDER_SIZE|LOD_SCALE|SMALL_CULL|VEHICLE_LOD_BIAS|SPEED_DETAIL_PATCH'
apart="$apart|METAL_(UPSCALER|UPSCALER_SHARPEN|FULLSCREEN|PRESENT_ASPECT|PRESENT_SHARP|RETINA|DISPLAY_SYNC|FPS_OVERLAY|BUDGET_GB|HIGH_PRIORITY|CONSERVATIVE_GRID)"
apart="$apart|PAD_[A-Z_]*|STICK_DEADZONE|ONE_PAD|MOUSE|MOUSE_SENS|INPUT_[A-Z_]*|DUALSENSE|DS_[A-Z_]*|PROMPTS|SILENT_AUDIO|DSP_[A-Z_]*"
apart="$apart|TIME_STEP_MAX|PIPELINE_WAIT_MS|KEPT_MIPS_MB|BCPACK_TABLES|DSTORAGE_INFLATE_CACHE|THREAD_PRIORITY|QOS|CRASH_TRAIL|CPU_LOAD|NO_HANG_WATCHDOG|KEYS"
apart="$apart|AMBIENT|AMBIENT_[A-Z_]*|LOD_MASK_ALL|DISPATCH_WAIT|STEP_OVER|CONSOLE"
#
# Then Metal makes pipelines of them, and its compiler takes up to seconds for one. The runtime keeps a list of those that
# earlier starts used; a first start gets the list that comes with the launcher, the ones a world wants first at its top. A
# line is a hash of shaders and their state, the same on every Mac; one that does not fit is never asked for. From then on the
# list is the runtime's own. What is on it is built here too (--pipelines --listed), and the game finds it done: left to the
# game, a first world stood still for 15 seconds at a time while it waited for one after another. A runtime up to v1.0.2 does
# not know those words, says so with status 2 at once, and is asked without them; it builds the list while the game loads.
prepare_shaders() {
    wine="$rt/target/wine-cx/bin/wine" layer=target/x86_64-pc-windows-gnullvm/release/victory.exe
    # The profile names the cache as Wine sees it.
    cache=${VICTORY_CACHE_DIR:-}
    cache=$(printf '%s' "${cache#[Zz]:}" | tr '\\' '/')
    case "$cache" in /*) ;; *) return 0 ;; esac
    [ -x "$wine" ] && [ -f "$rt/$layer" ] || return 0
    list="$cache/pipelines/early-pipelines.txt"
    if [ ! -e "$list" ] && [ -r "$own/first-pipelines.txt" ]; then
        { mkdir -p "$cache/pipelines" && cp "$own/first-pipelines.txt" "$list"; } 2>/dev/null || true
    fi
    # Done before with this translator, these switches and these files of the game: nothing to do, and nothing is started.
    # What Metal built holds for one version of macOS.
    mark=$({
        grep -F "$layer" RELEASE.sha256 || true
        /usr/bin/sw_vers -buildVersion 2>/dev/null || true
        env | LC_ALL=C grep '^VICTORY_' | LC_ALL=C grep -vE "^VICTORY_($apart)=" | LC_ALL=C sort
        stat -L -f '%N %z %m' "$game" "$VICTORY_GAME_DIR/shaders.rpf" 2>/dev/null || true
    } | /usr/bin/shasum -a 256 | cut -c1-64)
    metal=${VICTORY_METAL_CACHE:-}
    if [ -n "$(ls -A "$cache/shaders" 2>/dev/null)" ] && { [ -z "$metal" ] || [ -n "$(ls -A "$metal" 2>/dev/null)" ]; } &&
        grep -qxF "$mark" "$cache/prepared.txt" 2>/dev/null; then return 0; fi

    state 'shaders 0 0'
    plan="$cache/prepare-shaders.env" record="$cache/prepare-shaders.log"
    # A dry run of the build prints every variable the game would get, the defaults of its scripts included.
    if ! mkdir -p "$cache" 2>/dev/null ||
        ! FORJAVI_DRY_RUN=1 ./tools/macos/forjavi-play.sh recomendado "$exe" "$console" 2>/dev/null > "$plan"; then
        note 'The shaders could not be prepared, so the game may stutter while it builds them.'
        return 0
    fi
    for ahead in '--pipelines --listed' ''; do
    (
        trap - HUP INT TERM USR1 EXIT
        given=0
        while IFS= read -r line; do
            case "$line" in
                '# environment') given=1 ;;
                '# command') break ;;
                *=*) [ "$given" = 0 ] || export "${line%%=*}=${line#*=}" ;;
            esac
        done < "$plan"
        # The game's shaders are in files beside its program. The folders below hold tens of GB without any, and the
        # translator would read them all.
        set --
        for file in "$VICTORY_GAME_DIR"/*.exe "$VICTORY_GAME_DIR"/*.dll "$VICTORY_GAME_DIR"/*.rpf; do
            [ ! -f "$file" ] || set -- "$@" "Z:$(printf '%s' "$file" | tr '/' '\\')"
        done
        # shellcheck disable=SC2086
        exec "$wine" "$rt/$layer" translate --cache $ahead "$@"
    ) > "$record" 2>&1 < /dev/null &
    translating=$! shown=
    while kill -0 "$translating" 2>/dev/null; do
        if [ "$interrupted" != 0 ] || [ "$skipped" != 0 ]; then
            # The way the launcher ends a game: by the Wine of the play folder, which is ours while the lock is held.
            "$rt/target/wine-cx/bin/wineserver" -k 2>/dev/null || true
            kill "$translating" 2>/dev/null || true
            break
        fi
        sleep 1
        # "<file>: 13420 of 26503 containers (50%), ...". A file with only a few of them is no measure of the way to go.
        # Then "<file>: 1200 of 3200 pipelines ...", between a line for every program that Metal has built.
        now=$(tail -c 65536 "$record" | LC_ALL=C tr '\r' '\n' |
            LC_ALL=C sed -nE 's/^.*: ([0-9]+) of ([0-9]{4,}) containers .*$/shaders \1 \2/p; s/^.*: ([0-9]+) of ([0-9]+) pipelines .*$/pipelines \1 \2/p' | tail -1)
        if [ -n "$now" ] && [ "$now" != "$shown" ]; then shown=$now; state "$now"; fi
    done
    # A signal ends a wait early, so it is asked again until the child is gone.
    while :; do
        status=0
        wait "$translating" || status=$?
        kill -0 "$translating" 2>/dev/null || break
    done
    [ "$status" = 2 ] && [ "$interrupted$skipped" = 00 ] || break
    done
    # Wine itself takes a moment longer. A signal cuts that short too.
    "$rt/target/wine-cx/bin/wineserver" -w 2>/dev/null &
    leaving=$!
    until wait "$leaving" || ! kill -0 "$leaving" 2>/dev/null; do "$rt/target/wine-cx/bin/wineserver" -k 2>/dev/null || true; done
    rm -f "$plan"
    if [ "$interrupted" != 0 ]; then return 0; fi
    if [ "$status" = 0 ] && grep -q '^containers ' "$record"; then
        { tail -n 40 "$cache/prepared.txt" 2>/dev/null || true; printf '%s\n' "$mark"; } > "$cache/prepared.new" &&
            mv -f "$cache/prepared.new" "$cache/prepared.txt" || true
    elif [ "$skipped" != 0 ]; then
        note 'You skipped preparing the shaders, so the game may stutter while it builds the rest. The next start goes on where this one stopped.'
    else
        note "Not all shaders could be prepared, so the game may stutter while it builds the rest. Details are in $record"
    fi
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
prepare_shaders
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
