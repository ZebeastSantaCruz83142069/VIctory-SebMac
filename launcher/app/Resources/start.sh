#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Starts one packaged build of VIctory-SebMac with the launcher's options. The build is never changed: every file is
# checked against the build's own RELEASE.sha256 first.
# usage: start.sh [--dry-run] BUILD_DIR OPTIONS_FILE GAME_SETTINGS_FILE
#   BUILD_DIR           ~/Skydive/VIctory-SebMac-1.0.0-R7, or one of its rollbacks beside it
#   OPTIONS_FILE        a line NAME=value or -NAME for each switch that differs from the build's profile (Compose.swift)
#   GAME_SETTINGS_FILE  a line key=value for each value wanted in the game's own settings.xml (GameSettings.swift)
# From the environment: VL_APP is the launcher. VL_GAME_DIR and VL_BCPACK_TABLES are optional local selections.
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

ticket=
if [ "${1:-}" = --launcher-v1 ]; then
    shift
    ticket=${VL_TICKET:-}
    [ "${#ticket}" = 36 ] || stop 'Invalid launch identifier.'
elif [ -n "${VL_TICKET:-}" ]; then
    stop 'Use the matching launcher and its start script together.'
fi
unset VL_TICKET
dry=0
if [ "${1:-}" = --dry-run ]; then dry=1; shift; fi
[ "$#" = 3 ] || stop 'The launcher called its start script without a build and its options.'
rt=$1 options=$2 wanted=$3 own=$(cd "$(dirname "$0")" && pwd)
app=${VL_APP:-} place=${VL_GAME_DIR:-} chosen_tables=${VL_BCPACK_TABLES:-}
unset VL_APP VL_GAME_DIR VL_BCPACK_TABLES
launcher="$HOME/Library/Application Support/VIctory-SebMac/Launcher"
case "$options" in "$launcher/run/"* | "$launcher/run-v017/"*)
    [ -n "$ticket" ] || stop 'Use the matching launcher and its start script together.' ;;
esac

# All entry points acquire the same directory before reading any launch input.
# PID inspection can improve the message. It never grants a takeover.
h="$HOME/Library/Caches/victory-macos/harness"
lock="$h/wine.lock"
case "$ticket" in *[!0-9A-F-]*) stop 'Invalid launch identifier.' ;; esac
interrupted=0 skipped=0 requested=0
trap 'interrupted=1' HUP INT TERM
trap 'skipped=1' USR1
for dir in "$HOME/Library" "$HOME/Library/Caches" "$HOME/Library/Caches/victory-macos" "$h"; do
    [ ! -L "$dir" ] || stop 'The session folder is a link.'
done
[ -d "$h" ] || mkdir -p "$h" || stop 'The session folder is unavailable.'
if ! mkdir "$lock" 2>/dev/null; then
    if [ -d "$lock" ] && [ ! -L "$lock" ] && [ -f "$lock/owner" ] && [ ! -L "$lock/owner" ]; then
        IFS=' ' read -r owner role rest < "$lock/owner" || owner=
        { [ "$owner" != restore-v1 ] && [ "${role:-}" != launcher-restore ]; } ||
            stop 'The launcher is putting saves back at this moment. Press Play again when it is done.'
        case "$owner" in
            ''|*[!0-9]*) ;;
            *) /bin/ps -p "$owner" >/dev/null 2>&1 ||
                stop 'A session may have left its lock behind. Verify the session has ended before recovery.' ;;
        esac
    fi
    stop 'Another VIctory session runs or the session folder is unavailable. Nothing was stopped.'
fi

# A dead shell can have live children. Leave incomplete or changed claims alone.
mine="$$ game${ticket:+ $ticket}"
control="$lock/request-$ticket"
identity() { /usr/bin/stat -f '%d:%i' "$1"; }
claim=$(identity "$lock")
(set -C; printf '%s\n' "$mine" > "$lock/owner") || stop 'The session owner could not be recorded.'
owner_id=$(identity "$lock/owner")
if [ -n "$ticket" ]; then
    (set -C; : > "$control") || stop 'The session control could not be created.'
    control_id=$(identity "$control")
fi
owns_lock() {
    [ -d "$lock" ] && [ ! -L "$lock" ] && [ "$(identity "$lock")" = "$claim" ] &&
    [ -f "$lock/owner" ] && [ ! -L "$lock/owner" ] && [ "$(identity "$lock/owner")" = "$owner_id" ] &&
    printf '%s\n' "$mine" | /usr/bin/cmp -s - "$lock/owner" &&
    { [ -z "$ticket" ] || { [ -f "$control" ] && [ ! -L "$control" ] && [ "$(identity "$control")" = "$control_id" ]; }; }
}
require_owner() { owns_lock || stop 'The session owner changed. Nothing was stopped.'; }
children_pending=0
release_lock() (
    trap - EXIT
    [ "$children_pending" = 0 ] || exit 0
    cd "$lock" && [ "$(identity .)" = "$claim" ] && owns_lock || exit 0
    if [ -n "$ticket" ]; then rm "./request-$ticket" || exit 0; fi
    rm ./owner && [ "$lock" -ef . ] && rmdir "$lock" || :
)
trap release_lock EXIT
check_requests() {
    [ -n "$ticket" ] && [ -s "$control" ] || return 0
    [ -f "$control" ] && [ ! -L "$control" ] || stop 'The session control changed.'
    while IFS= read -r command; do
        case "$command" in stop) requested=1; interrupted=1 ;; skip) skipped=1 ;; esac
    done < "$control"
}
require_absent() {
    # Only pgrep status 1 proves no match. Treat inspection errors as busy.
    if found=$(/usr/bin/pgrep "$@"); then
        # Match Saves.isGameRunning. Ignore a path argument only for a known
        # system inspector. A failed lookup still blocks the start.
        [ -n "$found" ] || stop 'The session check returned no PID.'
        for who in $found; do
            case "$who" in *[!0-9]*) stop 'Invalid session PID.' ;; esac
            if [ "$1" = -if ] && tool=$(/bin/ps -p "$who" -o comm= 2>/dev/null); then
                case "$tool" in /usr/bin/pgrep|/usr/bin/stat) continue ;; esac
            fi
            stop 'Wine or a game session is running. Try again after it has closed.'
        done
    else
        [ "$?" = 1 ] || stop 'It could not be checked whether Wine and the game are closed.'
    fi
}
require_idle() {
    require_owner
    check_requests
    if [ "$interrupted" != 0 ]; then state 'cancelled'; exit 130; fi
    require_absent -ix 'wine|wine64|wineserver|wineserver64|wine-preloader|wine64-preloader|victory[.]exe|game_scarlett_master[.]exe'
    require_absent -if '(^|[[:space:]/\\"])victory[.]exe"?[[:space:]]+run([[:space:]]|$)|(^|[[:space:]/\\"])game_scarlett_master[.]exe"?([[:space:]]|$)|/wine-cx/bin/wine(server)?(64)?"?([[:space:]]|$)'
    require_owner
}
# A direct or preview invocation has no Swift recovery step. Never repair
# here. Reject any outstanding swap, including one copied with a new seed.
require_recovered() {
    player_data="$HOME"
    for part in Library 'Application Support' VIctory-SebMac 1.0.0-R7 wineprefix-play drive_c vmdata-zver-launcher 7952987A; do
        player_data="$player_data/$part"
        [ ! -L "$player_data" ] || stop 'The save folder is a link.'
        [ -e "$player_data" ] || return 0
        [ -d "$player_data" ] && [ -x "$player_data" ] || stop 'The save folder cannot be checked.'
    done
    [ -r "$player_data" ] || stop 'The save folder cannot be checked.'
    for part in "$player_data"/.saves-old-* "$player_data"/.saves-new-*; do
        [ ! -e "$part" ] && [ ! -L "$part" ] ||
            stop 'An interrupted restore needs attention. Reopen the launcher before playing.'
    done
}
require_idle
require_recovered

# READY permits Swift to prepare the launch. EOF before GO means cancel.
if [ -n "$ticket" ]; then
    run="$launcher/run-v017"
    [ ! -L "$launcher" ] && [ ! -L "$run" ] || stop 'The launch folder is a link.'
    [ "$dry" = 0 ] || run="$run/try-$ticket"
    [ "$options" = "$run/options.txt" ] && [ "$wanted" = "$run/game-settings.txt" ] ||
        stop 'The launcher supplied unexpected start files.'
    # A signal must not release a live writer's claim while awaiting its reply.
    trap '' HUP INT TERM USR1
    printf 'READY %s %s %s %s\n' "$ticket" "$claim" "$owner_id" "$control_id"
    exec >/dev/null 2>&1
    IFS= read -r answer && [ "$answer" = GO ] || exit 130
    trap 'interrupted=1' HUP INT TERM
    trap 'skipped=1' USR1
    require_owner
    [ -f "$run/output.txt" ] && [ ! -L "$run/output.txt" ] || stop 'The launch output changed.'
    exec </dev/null >> "$run/output.txt" 2>&1
fi

# The build: a real folder beside the installed one, never a link to somewhere else.
name=${rt##*/}
case "$name" in
    VIctory-SebMac-1.0.0-R7|VIctory-SebMac-1.0.0-R7-?*) ;;
    *) stop "This is not a build of VIctory-SebMac R7: $rt" ;;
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
# A checksum alone does not check permissions, and a truncated list must never
# let an unchecked profile start preparing a prefix or writing settings.
executables='tools/macos/forjavi-play.sh tools/macos/play-main-mac.sh tools/macos/victory.sh
target/wine-cx/bin/wine target/wine-cx/bin/wineserver target/dxc-d3dmetal'
required="$executables tools/macos/zver-r7.sh target/x86_64-pc-windows-gnullvm/release/victory.exe
target/metal-forja/x86_64-unix/victory_metal.so target/metal-forja/x86_64-windows/victory_metal.dll
target/wine-cx/lib/wine/x86_64-unix/ntdll.so target/wine-cx/lib/wine/x86_64-unix/winemac.so
target/wine-cx/lib/wine/x86_64-windows/winemac.drv target/wine-cx/lib/external/D3DMetal.framework/Versions/A/D3DMetal
target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib"
[ ! -L RELEASE.sha256 ] && [ ! -L PROVENANCE.txt ] || stop 'R7 release verification failed. Redirected metadata.'
if [ -e PROVENANCE.txt ]; then
    [ -f PROVENANCE.txt ] && LC_ALL=C awk '
        /^Runtime release / && ++releases > 1 { exit 1 }
        /^Runtime feature mod-menu-v1$/ && ++menus > 1 { exit 1 }
        /^Runtime feature max-visuals-v1$/ && ++visuals > 1 { exit 1 }
    ' PROVENANCE.txt || stop 'R7 release verification failed. Ambiguous build metadata.'
    required="$required PROVENANCE.txt"
    if LC_ALL=C grep -Fqx -e 'Runtime release v0.1.7' -e 'Runtime release v0.1.8' -e 'Runtime release v0.1.9' -e 'Runtime release v0.2.0' -e 'Runtime release v0.2.2' -e 'Runtime release v0.2.3' PROVENANCE.txt; then
        required="$required target/wine-cx/lib/wine/x86_64-unix/winebus.so"
    fi
fi
REQUIRED_INPUTS="$required" LC_ALL=C awk '
    BEGIN { n=split(ENVIRON["REQUIRED_INPUTS"], paths, /[[:space:]]+/) }
    {
        path=substr($0, 67)
        if (length < 67 || substr($0, 65, 2) !~ /^ [ *]$/ || substr($0, 1, 64) !~ /^[0-9a-f]+$/ ||
            path ~ /(^|\/)\.\.?(\/|$)|^\// || path ~ /\/\/|\/$/ || seen[path]++) exit 1
    }
    END { for (i=1; i<=n; i++) if (!seen[paths[i]]) exit 1 }
' RELEASE.sha256 || stop "The build is incomplete or its file list is damaged. Stage a fresh copy of $name and verify its files."
for item in $required; do
    part=$item
    while [ "$part" != "${part%/*}" ]; do
        part=${part%/*}
        [ ! -L "$part" ] || stop "R7 release verification failed. Redirected folder in $item."
    done
    [ -f "$item" ] && [ -s "$item" ] && [ ! -L "$item" ] || stop "The build is incomplete. Check $item in $name."
done
for item in $executables; do
    [ -x "$item" ] || stop "The build cannot run $item. Stage a new copy of $name to restore executable permissions."
done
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
if [ ! -f "$game" ] || [ ! -r "$game" ] || [ ! -s "$game" ]; then
    # macOS asks once whether this app may read Downloads. After a "no" the folder looks as if it were missing.
    if LC_ALL=C ls "$VICTORY_GAME_DIR" 2>&1 | grep -q 'Operation not permitted'; then
        stop "macOS does not let the launcher read the game's folder. Allow it in System Settings, Privacy & Security, Files & Folders."
    fi
    stop "Choose the game folder in Launch options. The game file is missing, empty or unreadable at $game"
fi

# Local inputs only. A v1.0.2 runtime can still supply this file after the app
# is upgraded. Never source another build's scripts or copy the table into ours.
tables_sha256=1f1d4760419202bb5672f0c428ce51e456b5d08fbaec8f371d043fd94e01c36b
use_tables() {
    case "$1" in *\\*|*'
'*) return 1 ;; /*) ;; *) return 1 ;; esac
    [ -f "$1" ] && [ -r "$1" ] && [ -s "$1" ] || return 1
    # Bound the work even if a multi-gigabyte game archive was chosen by mistake.
    [ "$(stat -L -f '%z' "$1")" -le 1048576 ] || return 1
    digest=$(/usr/bin/shasum -a 256 < "$1") || return 1
    [ "${digest%% *}" = "$tables_sha256" ] || return 1
    export VICTORY_BCPACK_TABLES="$1"
}
find_tables() {
    support="$HOME/Library/Application Support/VIctory-SebMac"
    file=launcher/app/Resources/bcpack-tables.bin
    for tables in "${VICTORY_BCPACK_TABLES:-}" "$support/bcpack-tables.bin" "$rt/$file" \
        "$own/bcpack-tables.bin" "$HOME/Applications/VIctory Launcher.app/Contents/Resources/bcpack-tables.bin" \
        "$support/runtime-dev/$file"; do
        use_tables "$tables" && return 0
    done
    for build in "$HOME/Skydive/VIctory-SebMac-1.0.0-R7" "$HOME/Skydive/VIctory-SebMac-1.0.0-R7-"?*; do
        [ -f "$build/RELEASE.sha256" ] && [ ! -L "$build" ] && use_tables "$build/$file" && return 0
    done
    return 1
}
if [ -n "$chosen_tables" ]; then
    use_tables "$chosen_tables" || stop 'The selected BCPack file is missing or incompatible. In Launch options, choose a compatible bcpack-tables.bin or use automatic lookup.'
else
    find_tables || stop 'Missing or incompatible BCPack tables. In Launch options, choose your local bcpack-tables.bin for packed textures.'
fi
exe="Z:$(printf '%s' "$game" | tr '/' '\\')"
if [ "$dry" = 1 ]; then
    printf 'VIctory-SebMac R7\nBuild: %s\nProfile: %s/tools/macos/zver-r7.sh\n' "$name" "$PWD"
    require_idle
    ./tools/macos/forjavi-play.sh recomendado "$exe" "$console"
    exit 0
fi
[ -n "$app" ] && [ -x "$app" ] || stop "The launcher's own program was not found. Put the app back in Applications."

state 'prepare Checking the saves'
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
    [ "$root/dosdevices/z:" -ef / ] || stop 'The Wine Z drive must point to / so it can read the game and runtime.'
    links=$(/usr/bin/find "$saves" \( -type l -o \( -type f -links +1 \) \) -print) || stop 'The folder with the saves could not be checked.'
    [ -z "$links" ] || stop 'A part of the saves is a link. They could be written somewhere else, so nothing was started.'
}
# The game's shaders are translated before it starts, not while it plays: it waits for a shader that is not there, and one
# of them takes 45 to 76 seconds (M1 Max), so a first session stood still for up to 14 seconds at a time. victory.exe does
# it (translate --cache) with the surroundings of this very start, since a translation fits only the switches it was made
# with. What the cache has is kept: a pass that was cut off goes on where it was. No failure here stops the game.
#
# Switches that no translation depends on, so that a change of them is no reason for another pass. Only names that the
# translator does not read may stand here (tests/start-script.sh looks); one that is missing costs a short pass, no more.
apart='MOD_MENU|FRAMEGEN|FRAMEGEN_[A-Z_]*|WINDOW_[A-Z_]*|RENDER_SIZE|LOD_SCALE|SMALL_CULL|VEHICLE_LOD_BIAS|SPEED_DETAIL_PATCH'
apart="$apart|METAL_(UPSCALER|UPSCALER_SHARPEN|UPSCALE_QHD|CONTACT_RAYS|FULLSCREEN|PRESENT_ASPECT|PRESENT_SHARP|PRESENT_STRENGTH|RETINA|DISPLAY_SYNC|FPS_OVERLAY|BUDGET_GB|KEEP_HEAPS|MESH_PULL_AHEAD|HIGH_PRIORITY)|METALFX_REACTIVE"
apart="$apart|PAD_[A-Z_]*|STICK_DEADZONE|ONE_PAD|MOUSE|MOUSE_SENS|INPUT_[A-Z_]*|DUALSENSE|DS_[A-Z_]*|PROMPTS|SILENT_AUDIO|AUDIO_PACING|SPATIAL_QUEUE|XMA_FAST|XMA_FIRST|AUDIO_STEADY|AUDIO_REPORT|DSP_[A-Z_]*"
apart="$apart|TIME_STEP_MAX|PIPELINE_WAIT_MS|KEPT_MIPS_MB|SPILL_SHADERS|BCPACK_TABLES|DSTORAGE_INFLATE_CACHE|THREAD_PRIORITY|BUILDING_HOLDER_FIRST|FRAME_WAIT_DIRECT|FRAME_LATE|STARTUP_FLOOR|STARTUP_REPORT|QOS|CRASH_TRAIL|CPU_LOAD|NO_HANG_WATCHDOG|KEYS"
apart="$apart|AMBIENT|AMBIENT_[A-Z_]*|LOD_MASK_ALL|DISPATCH_WAIT|STEP_OVER|CONSOLE"
apart="$apart|METALFX_REPAIR|METAL_SMALL_LOOKS|IMPOSTER_MIP_BIAS|METALFX_FOLIAGE|METAL_SHARPEN_LINEAR|METAL_LOD_HISTORY|MIP_REUSE_TAIL|MIP_EARLY_VIEW"
#
# At preparation time retain the most recent pipelines first, then fill any
# gaps from the launcher's list. An older build may have left a short list or
# one with a partial final line. The game owns the list between preparations.
list_complete() {
    [ -s "$list" ] && [ -f "$list" ] && [ ! -L "$list" ] || return 1
    # At EARLY_MAX the runtime deliberately drops the least recent entries.
    # Do not keep rebuilding them on every launch of a well-travelled cache.
    # Gameplay can record even a failed pipeline. Its return to a warm
    # list should not force another preparation on every rollback start.
    LC_ALL=C awk -v omit="$omit_pipeline" '
        NR == FNR { if ($0 != omit) wanted[$0] = 1; next }
        length != 32 || !/^[a-f0-9]+$/ { bad=1; exit }
        !seen[$0]++ { count++; delete wanted[$0] }
        END { if (bad) exit 1; if (count < 8192) for (k in wanted) exit 1 }
    ' "$own/first-pipelines.txt" "$list" 2>/dev/null
}

seed_pipelines() {
    [ -s "$own/first-pipelines.txt" ] && [ ! -L "$list" ] || return 1
    earlier=/dev/null
    if [ -e "$list" ]; then
        [ -f "$list" ] && [ -r "$list" ] || return 1
        earlier=$list
    fi
    mkdir -p "$cache/pipelines" || return 1
    pending=$(mktemp "$cache/pipelines/.early.XXXXXXXX") || return 1
    if LC_ALL=C awk -v omit="$omit_pipeline" '
        { sub(/\r$/, "") }
        length == 32 && /^[a-f0-9]+$/ && $0 != omit && !seen[$0]++ { print }
    ' "$earlier" "$own/first-pipelines.txt" > "$pending" && [ -s "$pending" ]; then
        if cmp -s "$pending" "$list"; then rm -f "$pending"; return 0; fi
        mv -f "$pending" "$list" && return 0
    fi
    rm -f "$pending"
    return 1
}

# Other profiles share the cache. Keep the translator directory's identity and
# one immutable archive segment from this preparation. If the cache is cleared
# and a different profile rebuilds first, its files cannot revive our marker.
cache_present() {
    shader_key=${1%%-*}
    case "$shader_key" in ''|*[!0-9a-f]*) return 1 ;; esac
    [ "${#shader_key}" = 16 ] && [ "$1" = "$shader_key-$(stat -L -f '%i' "$cache/shaders/$shader_key" 2>/dev/null)" ] || return 1
    [ -n "$(/usr/bin/find "$cache/shaders/$shader_key" -mindepth 2 -type f -name '[0-9a-f]*' -size +0c -print -quit 2>/dev/null)" ] || return 1
    case "$2" in
        legacy) return 0 ;;
        *[!a-z0-9./-]*|*..*) return 1 ;;
        metal-cache-v*/pipelines*.metallib) [ -f "$metal/$2" ] && [ -s "$metal/$2" ] ;;
        *) return 1 ;;
    esac
}

# Each Metal save adds an immutable segment. Track the segments that were
# present at preparation, allowing later gameplay to add more. Compare cheap
# metadata here so a warm start need not read gigabytes of archive contents.
segment_ids() (
    cd "$metal/${1%/*}" || exit 1
    LC_ALL=C /usr/bin/find . -maxdepth 1 -type f -name 'pipelines*.metallib' -size +0c \
        -exec /usr/bin/stat -f '%i:%z:%Fm:%N' {} +
)

segments_present() {
    [ "$track_segments" = 1 ] && [ "$1" != legacy ] || return 0
    segment_ids "$1" | LC_ALL=C awk -v mark="$mark" '
        NR == FNR { if ($1 == mark) expected=$4; next }
        { now[$0]=1 }
        END {
            if (!length(expected)) exit 1
            n=split(expected,need,",")
            for (i=1; i<=n; i++) if (!(need[i] in now)) exit 1
        }
    ' "$cache/prepared.txt" -
}

# The older shader-only translator has no pipeline summary. A development
# runtime supporting --listed may return zero even when it built only part
# of the requested set or could not save it. Never mark that run complete.
prepared() {
    LC_ALL=C grep -Eq '^containers +[1-9][0-9]* in ' "$record" || return 1
    if [ "$method" = metal ]; then
        LC_ALL=C awk '/^pipelines +.*: [0-9]+ of [0-9]+ ready for Metal/ {
            ok = ($(NF-5) > 0 && $(NF-5) == $(NF-3))
        } END { exit !ok }' "$record" || return 1
        if LC_ALL=C grep -Eq 'pipeline archive: .*(add failed|saves [0-9]+, failed) [1-9]' "$record"; then return 1; fi
        tag=$(LC_ALL=C sed -nE 's/^victory_metal: archive directory (metal-cache-v[a-z0-9-]+)[[:space:]]*$/\1/p' "$record" | tail -1)
        if [ -n "$tag" ]; then set -- "$metal/$tag"/pipelines*.metallib
        elif [ "$archive_tag_required" = 1 ]; then
            # This bridge announces the active directory after initialization.
            # A failed setup must not borrow an archive from an earlier converter.
            return 1
        else set -- "$metal"/metal-cache-v*/pipelines*.metallib  # pre-release bridge
        fi
        for archive do
            if [ -f "$archive" ] && [ -s "$archive" ]; then method=${archive#"$metal"/}; fi
        done
    fi
    key=$(LC_ALL=C sed -nE 's/^cache +.*shaders[/\\]([0-9a-f]{16}) \([0-9]+ MB\).*/\1/p' "$record" | tail -1)
    key="$key-$(stat -L -f '%i' "$cache/shaders/$key" 2>/dev/null)" || return 1
    cache_present "$key" "$method" || return 1
    inventory=
    if [ "$track_segments" = 1 ] && [ "$method" != legacy ]; then
        ids=$(segment_ids "$method") || return 1
        [ -n "$ids" ] || return 1
        inventory=" $(printf '%s\n' "$ids" | paste -sd, -)"
    fi
    return 0
}

prepare_shaders() {
    wine="$rt/target/wine-cx/bin/wine" layer=target/x86_64-pc-windows-gnullvm/release/victory.exe
    # The profile names the cache as Wine sees it.
    cache=${VICTORY_CACHE_DIR:-}
    cache=$(printf '%s' "${cache#[Zz]:}" | tr '\\' '/')
    case "$cache" in /*) ;; *) return 0 ;; esac
    [ -x "$wine" ] && [ -f "$rt/$layer" ] || return 0
    list="$cache/pipelines/early-pipelines.txt"
    # Only v0.2.0 and later can repair the dual-source blend on this
    # single-output shader. Older R7 packages share the same history.
    # Limit the exception to known releases in the verified manifest.
    omit_pipeline=
    if [ -f "$rt/PROVENANCE.txt" ] && LC_ALL=C grep -Fqx \
        -e 'Runtime release v0.1.4' -e 'Runtime release V1.05' -e 'Runtime release v0.1.6' -e 'Runtime release v1.0.6' \
        -e 'Runtime release v0.1.7' -e 'Runtime release v0.1.8' -e 'Runtime release v0.1.9' "$rt/PROVENANCE.txt"; then
        omit_pipeline=22b3807dbcc21fc2868256a7434511d6
    fi
    # Done before with this translator, this Metal bridge, these switches and these files of the game: nothing to do, and
    # nothing is started. What Metal built holds for one version of macOS.
    mark=$({
        grep -F -e "$layer" -e target/metal-forja/ -e libmetalirconverter.dylib -e tools/macos/forjavi-play.sh \
            -e tools/macos/play-main-mac.sh -e tools/macos/victory.sh RELEASE.sha256 || true
        /usr/bin/shasum -a 256 < "$own/first-pipelines.txt" || true
        [ -z "$omit_pipeline" ] || printf 'omit pipeline %s\n' "$omit_pipeline"
        /usr/bin/sw_vers -buildVersion 2>/dev/null || true
        env | LC_ALL=C grep '^VICTORY_' | LC_ALL=C grep -vE "^VICTORY_($apart)=" | LC_ALL=C sort
        # Match the complete set passed to the translator, including additional packs and libraries.
        stat -L -f '%N %i %z %Fm %Fc' "$VICTORY_GAME_DIR"/*.exe "$VICTORY_GAME_DIR"/*.dll "$VICTORY_GAME_DIR"/*.rpf 2>/dev/null || true
    } | /usr/bin/shasum -a 256 | cut -c1-64)
    metal=${VICTORY_METAL_CACHE:-$cache}
    # Every segment-aware bridge also identifies its active archive. v0.1.4
    # identifies the archive but predates the per-segment inventory.
    track_segments=0 archive_tag_required=0
    if [ -f "$rt/PROVENANCE.txt" ]; then
        if LC_ALL=C grep -Fqx -e 'Runtime release V1.05' -e 'Runtime release v0.1.6' -e 'Runtime release v1.0.6' -e 'Runtime release v0.1.7' -e 'Runtime release v0.1.8' -e 'Runtime release v0.1.9' -e 'Runtime release v0.2.0' -e 'Runtime release v0.2.2' -e 'Runtime release v0.2.3' "$rt/PROVENANCE.txt"; then
            track_segments=1 archive_tag_required=1
        elif LC_ALL=C grep -Fqx 'Runtime release v0.1.4' "$rt/PROVENANCE.txt"; then
            archive_tag_required=1
        fi
    fi
    saved=$(awk -v mark="$mark" '$1 == mark && (NF == 3 || NF == 4) { last=$2 " " $3 } END { print last }' "$cache/prepared.txt" 2>/dev/null || true)
    if [ -n "$saved" ]; then
        if list_complete && cache_present "${saved%% *}" "${saved#* }" && segments_present "${saved#* }"; then return 0; fi
        # Invalidate this entry before a retry. Otherwise a partial run could
        # recreate just one segment and make a stale success look current.
        awk -v mark="$mark" -v stamp="$saved" '$1 != mark && ($2 " " $3) != stamp' "$cache/prepared.txt" > "$cache/prepared.new" &&
            mv -f "$cache/prepared.new" "$cache/prepared.txt" || true
    fi

    state 'shaders 0 0'
    plan="$cache/prepare-shaders.env" record="$cache/prepare-shaders.log"
    # A dry run of the build prints every variable the game would get, the defaults of its scripts included.
    if ! seed_pipelines 2>/dev/null ||
        ! FORJAVI_DRY_RUN=1 ./tools/macos/forjavi-play.sh recomendado "$exe" "$console" 2>/dev/null > "$plan"; then
        rm -f "$plan" 2>/dev/null || true
        note 'The shaders could not be prepared, so the game may stutter while it builds them.'
        return 0
    fi
    method=metal
    require_owner
    children_pending=1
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
        require_owner
        check_requests
        if [ "$interrupted" != 0 ] || [ "$skipped" != 0 ]; then
            # The way the launcher ends a game: by the Wine of the play folder, which is ours while the lock is held.
            require_owner
            "$rt/target/wine-cx/bin/wineserver" -k 2>/dev/null || true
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
    # Only an older runtime rejecting --listed should be retried in shader-only mode.
    [ "$status" = 2 ] && [ -n "$ahead" ] && [ "$interrupted$skipped" = 00 ] &&
        LC_ALL=C grep -qE 'unexpected argument .*--listed' "$record" || break
    method=legacy
    done
    # A signal may interrupt wait. No Stop is implied.
    require_owner
    "$rt/target/wine-cx/bin/wineserver" -w 2>/dev/null &
    leaving=$!
    until wait "$leaving"; do
        kill -0 "$leaving" 2>/dev/null || stop 'Wine shutdown could not be confirmed. The session remains reserved.'
    done
    require_owner
    children_pending=0
    check_requests
    rm -f "$plan"
    if [ "$interrupted" != 0 ]; then return 0; fi
    if [ "$skipped" != 0 ]; then
        note 'You skipped preparing the shaders, so the game may stutter while it builds the rest. The next start goes on where this one stopped.'
    elif [ "$status" = 0 ] && prepared; then
        { tail -n 39 "$cache/prepared.txt" 2>/dev/null || true; printf '%s %s %s%s\n' "$mark" "$key" "$method" "$inventory"; } > "$cache/prepared.new" &&
            mv -f "$cache/prepared.new" "$cache/prepared.txt" || true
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
require_recovered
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
require_idle
children_pending=1
./tools/macos/forjavi-play.sh recomendado "$exe" "$console" < /dev/null &
player=$!
shown_game=0 attempts=0
while kill -0 "$player" 2>/dev/null; do
    if [ "$shown_game" = 0 ] && playing; then shown_game=1; fi
    check_requests
    if [ "$requested" = 1 ] && [ "$attempts" -lt 15 ] && kill -0 "$player" 2>/dev/null; then
        require_owner
        "$rt/target/wine-cx/bin/wineserver" -k 2>/dev/null || true
        attempts=$((attempts+1))
        sleep 1
        [ "$attempts" -lt 15 ] || note 'Stop did not finish. Waiting for the game to close.'
    fi
    sleep 0.5
done
status=0
wait "$player" || status=$?
trap '' HUP INT TERM
[ "$shown_game" = 1 ] || playing || true
require_owner
"$rt/target/wine-cx/bin/wineserver" -w || stop 'Wine shutdown could not be confirmed. The session remains reserved.'
children_pending=0
state "ended $status"
[ "$interrupted" = 0 ] || exit 130
exit "$status"
