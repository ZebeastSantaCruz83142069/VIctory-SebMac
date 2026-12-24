#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Uses only a synthetic build and a disposable home. Run after the Swift tests.
# Usage: start-script.sh APP_PROGRAM NEW_FOLDER [SYNTHETIC_SETTINGS_XML]
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd); start="$here/../Resources/start.sh"
app=$1; top=$2; xml=${3:-}
[[ $app == /* ]] || app="$PWD/$app"
[[ -x "$app" && -f "$app" ]] || { echo "Expected the launcher executable"; exit 2; }
[[ ! -e "$top" && ! -L "$top" ]] || { echo "$top is already there"; exit 2; }
mkdir -p "$(dirname "$top")" && mkdir "$top" || exit 2
top=$(cd "$top" && pwd -P) || exit 2
good=0; bad=0
ok() { good=$((good+1)); }; no() { bad=$((bad+1)); echo "FAILED: $*"; }
has() { if printf '%s\n' "$2" | grep -qF -- "$3"; then ok; else no "$1: no \"$3\" in: $(printf '%s' "$2" | tail -3)"; fi; }
hasnt() { if printf '%s\n' "$2" | grep -qF -- "$3"; then no "$1: \"$3\" is there"; else ok; fi; }
same() { if [ "$2" = "$3" ]; then ok; else no "$1: \"$2\" is not \"$3\""; fi; }
# run HOME [VL_GAME_DIR=…] -- ARGUMENTS: with nothing else in the environment, as the launcher does it.
run_direct() { local h=$1 more=(); shift; while [ "$1" != -- ]; do more+=("$1"); shift; done; shift
    exec env -i HOME="$h" USER="$USER" LOGNAME="$USER" TMPDIR="${TMPDIR:-/tmp}" LANG=en_US.UTF-8 PATH=/usr/bin:/bin:/usr/sbin:/sbin VL_APP="$app" ${more[@]+"${more[@]}"} /bin/sh "$start" "$@" 2>&1; }

run() ( run_direct "$@" )

stand_in_build() { # DIR
    mkdir -p "$1/tools/macos" "$1/target/wine-cx/bin"
    cat > "$1/tools/macos/zver-r7.sh" <<'X'
export VICTORY_LOD_SCALE=1.12
export VICTORY_METAL_PRESENT_ASPECT=fit
export VICTORY_GAME_DIR="$HOME/game view"
if [ "${CHECK_EXTERNAL_TABLES:-0}" != 1 ]; then
    export VICTORY_BCPACK_TABLES="$PWD/target/fixture-tables"
fi
[ "${VICTORY_PLAYER_OPTIONS:-1}" = 1 ] && export VICTORY_RENDER_SIZE=960x540
true
X
    echo synthetic > "$1/target/fixture-tables"
    cat "$here/stand-in-disk.sh" >> "$1/tools/macos/zver-r7.sh" || exit 2
    cat > "$1/tools/macos/forjavi-play.sh" <<'X'
#!/bin/sh
R=$(cd "$(dirname "$0")/../.." && pwd)
if [ "$FORJAVI_DRY_RUN" = 1 ]; then export VICTORY_ONLY_HERE='a  b=c\d;'; echo "# environment"; env | grep -E '^(VICTORY|WINEPREFIX|VL|FORJA)' | sort; echo "# command"; printf '%s|%s|%s\n' "$1" "$2" "$3"; exit 0; fi
[ -d "$R/runs" ] || exit 9
log="$R/runs/$(date +%Y%m%d_%H%M%S)_recomendado_r7.log"; env | sort > "$R/runs/environment.txt"; printf '%s|%s|%s\n' "$1" "$2" "$3" >> "$R/runs/started.txt"
echo playing > "$log"; ln -sfn "$log" "$R/runs/recomendado.log"; cp "$WINEPREFIX/drive_c/vmdata-zver-launcher/7952987A/storage/settings/settings.xml" "$R/runs/seen.xml" 2>/dev/null
n=0; while [ ! -e "$WINEPREFIX/stop" ] && [ $n -lt 100 ]; do sleep 0.1; n=$((n+1)); done
code=$(cat "$WINEPREFIX/stop" 2>/dev/null || echo 0); rm -f "$WINEPREFIX/stop"; exit "$code"
X
    printf '#!/bin/sh\nexit 0\n' > "$1/target/wine-cx/bin/wineserver"; chmod 755 "$1/tools/macos/"*.sh "$1/target/wine-cx/bin/wineserver"
    (cd "$1" && find tools target -type f -exec shasum -a 256 {} + > RELEASE.sha256)
}
stand_in_prefix() { # DIR
    mkdir -p "$1/drive_c/vmdata-zver-launcher/7952987A/saves" "$1/drive_c/vmdata-zver-launcher/7952987A/storage/settings" "$1/dosdevices"
    ln -s ../drive_c "$1/dosdevices/c:"; echo save > "$1/drive_c/vmdata-zver-launcher/7952987A/saves/one"
}

check_start() {
    h="$top/home"; s="$h/Skydive"; b="$s/VIctory-SebMac-1.0.0-R7"; base="$h/Library/Application Support/VIctory-SebMac/1.0.0-R7"; p="$base/wineprefix-play"
    lock="$h/Library/Caches/victory-macos/harness/wine.lock"; o="$top/options"; g="$top/game"; set1="$p/drive_c/vmdata-zver-launcher/7952987A/storage/settings/settings.xml"
    mkdir -p "$s" "$h/game view"; : > "$h/game view/game_scarlett_master.exe"; stand_in_build "$b"
    mkdir -p "$base"; stand_in_prefix "$p"; echo 1.0.0-R7 > "$p/.victory-r7-100-seeded"
    [ -z "$xml" ] || cp "$xml" "$set1"
    : > "$o"; : > "$g"
    # nothing_left WHAT: no lock, no start, no change of the build
    nothing_left() { [ ! -e "$lock" ] && [ ! -e "$b/runs/started.txt" ] && (cd "$b" && shasum -a 256 --status -c RELEASE.sha256) && ok || no "$1 left something behind"; }

    # A line of the options that is not allowed stops the start, and none of it is run.
    n=0
    while IFS= read -r line; do
        n=$((n+1)); printf 'VICTORY_LOD_SCALE=0.9\n%s\n' "$line" > "$o"
        for dry in --dry-run ''; do t=$(run "$h" -- $dry "$b" "$o" "$g"); same "bad line $n, status" "$?" 1; has "bad line $n" "$t" "PROBLEM The options"; done
    done <<'X'
LOD_SCALE=1
VICTORY_LOD=$(touch /tmp/victory-start-check)
VICTORY_LOD=`touch /tmp/victory-start-check`
VICTORY_X="1"
VICTORY_X='1'
victory_lod=1
VICTORY_lod=1
VICTORY_LÖD=1
VICTORY_X=ä
 VICTORY_X=1
VICTORY_X
-VICTORY_X=1
-PATH
PATH=/tmp
--VICTORY_X
VICTORY_=1 && true
VICTORY_X=a\b
VICTORY_X=1|2
VICTORY_X=<1>
VICTORY_DATA_DIR=C:/other
-VICTORY_DATA_DIR
VICTORY_GAME_DIR=/tmp
VICTORY_PLAYER_OPTIONS=1
VICTORY_CACHE_DIR=x
-VICTORY_METAL_CACHE
VICTORY_PILOT=x
VICTORY_SET=x
VICTORY_METAL_DLL=x
VICTORY_MSC_LIB=x
VICTORY_BCPACK_TABLES=x
X
    [ ! -e /tmp/victory-start-check ] && ok || no 'a line was run as a command'
    printf 'VICTORY_X=1\r\n' > "$o"; t=$(run "$h" -- --dry-run "$b" "$o" "$g"); has 'a line end of Windows' "$t" 'PROBLEM The options'
    printf 'VICTORY_X=1\0\n' > "$o"; t=$(run "$h" -- --dry-run "$b" "$o" "$g"); has 'a zero byte' "$t" 'PROBLEM The options'
    nothing_left 'a bad line'

    # What the options do: set, take away, values with blanks, no line end after the last line, a name that only begins like a kept one.
    printf -- '-VICTORY_METAL_PRESENT_ASPECT\n\nVICTORY_LOD_SCALE=0.75\nVICTORY_AMBIENT_SKY=0.36,0.05,0.4\nVICTORY_X=a b  (c) *;d=e\nVICTORY_SETTLE=1\nVICTORY_CONSOLE=series-x\nVICTORY_KEYS=' > "$o"
    t=$(run "$h" -- --dry-run "$b" "$o" "$g"); same 'a dry run, status' "$?" 0
    for x in 'VICTORY_LOD_SCALE=0.75' 'VICTORY_AMBIENT_SKY=0.36,0.05,0.4' 'VICTORY_X=a b  (c) *;d=e' 'VICTORY_SETTLE=1' 'VICTORY_PLAYER_OPTIONS=0' "WINEPREFIX=$p" 'VICTORY_DATA_DIR=C:\vmdata-zver-launcher' \
        "recomendado|Z:$(printf %s "$h" | tr / '\\')\\game view\\game_scarlett_master.exe|series-x"; do has 'options' "$t" "$x"; done
    printf '%s\n' "$t" | grep -qx 'VICTORY_KEYS=' && ok || no 'an empty value'
    for x in VICTORY_METAL_PRESENT_ASPECT VICTORY_RENDER_SIZE VL_; do hasnt 'options' "$t" "$x"; done
    echo 'VICTORY_CONSOLE=series-y' > "$o"; t=$(run "$h" -- --dry-run "$b" "$o" "$g"); has 'console' "$t" 'PROBLEM The console'
    : > "$o"

    # The build: only a real folder with its list of checksums, directly in Skydive.
    mkdir -p "$s/VIctory-SebMac-1.0.0-R7-Review" "$s/Other" "$h/Skydive2"; ln -s "$b" "$s/VIctory-SebMac-1.0.0-R7-link"; cp -R "$b" "$s/VIctory-SebMac-1.0.0-R7-before-bad"; echo x >> "$s/VIctory-SebMac-1.0.0-R7-before-bad/tools/macos/zver-r7.sh"; cp -R "$b" "$s/VIctory-SebMac-1.0.0-R7-before-x y"
    for x in "$s/VIctory-SebMac-1.0.0-R7-Review" "$s/VIctory-SebMac-1.0.0-R7-link" "$s/VIctory-SebMac-1.0.0-R7-" "$s/VIctory-SebMac-1.0.0-R7-none" "$s/Other" "$s/Other/../VIctory-SebMac-1.0.0-R7" "$b/" "VIctory-SebMac-1.0.0-R7" "$h/Skydive2/VIctory-SebMac-1.0.0-R7" / ''; do
        t=$(cd "$s" && run "$h" -- --dry-run "$x" "$o" "$g"); same "build '$x'" "$?" 1; has "build '$x'" "$t" PROBLEM; done
    t=$(run "$h" -- --dry-run "$s/VIctory-SebMac-1.0.0-R7-before-bad" "$o" "$g"); has 'a damaged build' "$t" 'not as it was released'; hasnt 'a damaged build' "$t" '# environment'
    t=$(run "$h" -- --dry-run "$s/VIctory-SebMac-1.0.0-R7-before-x y" "$o" "$g"); has 'a build with a blank in its name' "$t" '# environment'
    t=$(run "$h" -- "$b" "$o"); has 'too few arguments' "$t" PROBLEM
    t=$(run "$h" -- "$b" "$o" "$top/none"); has 'no settings file' "$t" 'PROBLEM The options for this start could not be read'

    # The game's folder.
    mkdir -p "$top/an other (game)"; : > "$top/an other (game)/game_scarlett_master.exe"
    t=$(run "$h" "VL_GAME_DIR=$top/an other (game)" -- --dry-run "$b" "$o" "$g"); has 'another folder of the game' "$t" 'an other (game)\game_scarlett_master.exe'
    for x in "$top/nowhere" relative "$top/a\\b"; do t=$(run "$h" "VL_GAME_DIR=$x" -- "$b" "$o" "$g"); same "game in $x" "$?" 1; has "game in $x" "$t" PROBLEM; done
    nothing_left 'a wrong game folder'
    t=$(run "$h" VL_APP=/nowhere -- "$b" "$o" "$g"); has 'no launcher program' "$t" 'PROBLEM The launcher'; nothing_left 'no launcher program'

    # The table file for textures comes with the launcher, and a build that names none gets it. Only the right one is taken,
    # and without it nothing starts. A held lock ends the starts that get past this check, so none of them plays.
    local bare="$top/bare" own_tables="$here/../Resources/bcpack-tables.bin" support="$base/../bcpack-tables.bin" past='PROBLEM Another VIctory session runs' stopped="PROBLEM The launcher's table file"
    mkdir -p "$bare" "$lock"; echo "$$ test-owner x" > "$lock/owner"; cp "$here/../Resources/start.sh" "$here/../Resources/first-pipelines.txt" "$bare/"
    tables() { t=$(start="$2" run "$h" CHECK_EXTERNAL_TABLES=1 -- "$b" "$o" "$g"); has "$1" "$t" "$3"; }
    tables 'the tables of the launcher' "$start" "$past"
    tables 'no tables at all' "$bare/start.sh" "$stopped"
    echo invalid > "$support"; tables 'wrong tables of the player' "$bare/start.sh" "$stopped"; tables 'wrong tables of the player beside the right ones' "$start" "$past"
    cp "$own_tables" "$support"; tables 'the tables a player put there' "$bare/start.sh" "$past"; rm "$support"
    cp "$own_tables" "$bare/"; tables 'a copy of the launcher' "$bare/start.sh" "$past"; printf x >> "$bare/bcpack-tables.bin"; tables 'damaged tables' "$bare/start.sh" "$stopped"
    rm "$lock/owner"; rmdir "$lock"; nothing_left 'missing or wrong tables'

    # A held lock: of a running session, of one that has ended. Neither is removed.
    mkdir -p "$lock"; echo "$$ test-owner x" > "$lock/owner"; t=$(run "$h" -- "$b" "$o" "$g"); same 'held lock' "$?" 1; has 'held lock' "$t" 'Another VIctory session runs'
    same 'held lock stays' "$(cat "$lock/owner")" "$$ test-owner x"
    echo '99999999 game' > "$lock/owner"; t=$(run "$h" -- "$b" "$o" "$g"); has 'left lock' "$t" 'left its lock behind'; same 'left lock stays' "$(cat "$lock/owner")" '99999999 game'
    rm "$lock/owner"; t=$(run "$h" -- "$b" "$o" "$g"); has 'lock without owner' "$t" 'Another VIctory session runs'; [ -d "$lock" ] && ok || no 'lock without owner removed'; rmdir "$lock"

    echo "$$ launcher-restore" > "$top/owner"; mkdir "$lock"; cp "$top/owner" "$lock/owner"; t=$(run "$h" -- "$b" "$o" "$g"); has 'saves are put back' "$t" 'putting saves back'; cmp -s "$top/owner" "$lock/owner" && ok || no 'the lock of a restore'; rm "$lock/owner"; rmdir "$lock"
    # Asked to stop just when the lock is taken: it is given back every time.
    n=0; for i in $(seq 1 40); do
        # The tracked child must be the script itself. Waiting on a wrapper
        # could finish before its child had a chance to release the lock.
        : > "$top/gap"
        run_direct "$h" -- "$b" "$o" "$g" > "$top/gap" 2>&1 &
        child=$!
        while ! grep -q '^STATE prepare' "$top/gap" && kill -0 "$child" 2>/dev/null; do :; done
        [ $((i % 3)) = 0 ] || sleep "0.00$((i % 8))"
        kill -TERM "$child" 2>/dev/null
        echo 0 > "$p/stop"
        wait "$child" 2>/dev/null
        [ ! -d "$lock" ] || { n=$((n+1)); rm -f "$lock/owner"; rmdir "$lock"; }
    done; rm -f "$p/stop" "$b/runs/started.txt"; same 'locks left by a stop at the wrong moment' "$n" 0

    # Saves that are not where they should be.
    mv "$p/drive_c/vmdata-zver-launcher/7952987A/saves" "$top/saves"; ln -s "$top/saves" "$p/drive_c/vmdata-zver-launcher/7952987A/saves"
    t=$(run "$h" -- "$b" "$o" "$g"); has 'linked saves' "$t" 'PROBLEM A part of the saves is a link'; nothing_left 'linked saves'
    rm "$p/drive_c/vmdata-zver-launcher/7952987A/saves"; mv "$top/saves" "$p/drive_c/vmdata-zver-launcher/7952987A/saves"
    echo 2 > "$p/.victory-r7-100-seeded"; t=$(run "$h" -- "$b" "$o" "$g"); has 'a foreign prefix' "$t" 'not one of this version'; nothing_left 'a foreign prefix'; echo 1.0.0-R7 > "$p/.victory-r7-100-seeded"

    # A whole start: states in order, the log, the settings of the game, the exit status, and the lock given back.
    printf 'grassLod=0.4\nmotionBlur=0\n' > "$g"; [ -z "$xml" ] || before=$(shasum -a 256 < "$set1")
    ( run "$h" -- "$b" "$o" "$g" > "$top/out1"; echo "$?" > "$top/status1" ) & sleep 2.5
    [ -f "$lock/owner" ] && grep -q ' game$' "$lock/owner" && ok || no 'the lock while playing'; echo 7 > "$p/stop"; wait
    same 'exit status' "$(cat "$top/status1")" 7; same 'states' "$(grep -oE '^STATE [a-z]+' "$top/out1" | tr '\n' ' ')" 'STATE verify STATE prepare STATE start STATE playing STATE ended '
    l=$(sed -n 's/^STATE playing //p' "$top/out1"); [ -f "$l" ] && same 'the log' "$(cat "$l")" playing || no "no log: $l"
    [ ! -e "$lock" ] && ok || no 'the lock after the end'; hasnt 'surroundings of the game' "$(cat "$b/runs/environment.txt")" VL_; same 'started once' "$(wc -l < "$b/runs/started.txt" | tr -d ' ')" 1
    if [ -n "$xml" ]; then has 'settings before the start' "$(cat "$b/runs/seen.xml")" '<grassLod value="0.400000" />'; has 'settings before the start' "$(cat "$b/runs/seen.xml")" '<motionBlur value="false" />'
        : > "$g"; echo 0 > "$p/stop"; run "$h" -- "$b" "$o" "$g" > "$top/out2"; same 'the settings put back' "$(shasum -a 256 < "$set1")" "$before"; fi
    : > "$g"; rm "$set1" 2>/dev/null; echo 'grassLod=0.4' > "$g"; echo 0 > "$p/stop"; t=$(run "$h" CHECK_EXTERNAL_TABLES=1 -- "$b" "$o" "$g"); same 'no settings file yet, status' "$?" 0; has 'no settings file yet' "$t" 'NOTE The game has no settings file yet'; : > "$g"
    has 'the tables the game gets' "$(cat "$b/runs/environment.txt")" "VICTORY_BCPACK_TABLES=$(cd "$here/../Resources" && pwd)/bcpack-tables.bin"

    # A signal while it plays: nothing is torn away, the lock is given back at the end. The same before the game starts.
    rm "$b/runs/started.txt"; ( run "$h" -- "$b" "$o" "$g" > "$top/out3"; echo "$?" > "$top/status3" ) & sleep 2.5; own=$(cut -d' ' -f1 "$lock/owner"); kill -TERM "$own"; sleep 0.5
    [ -f "$lock/owner" ] && ok || no 'a signal while playing gave the lock back too early'; echo 0 > "$p/stop"; wait; same 'status after a signal' "$(cat "$top/status3")" 130; [ ! -e "$lock" ] && ok || no 'the lock after a signal'
    printf '#!/bin/sh\nsleep 2\n' > "$top/slow.sh"; chmod 755 "$top/slow.sh"; rm "$b/runs/started.txt"
    ( run "$h" "VL_APP=$top/slow.sh" -- "$b" "$o" "$g" > "$top/out4"; echo "$?" > "$top/status4" ) & sleep 1.5; own=$(cut -d' ' -f1 "$lock/owner"); kill -TERM "$own"; wait
    same 'status of a start that was cancelled' "$(cat "$top/status4")" 130; has 'cancelled' "$(cat "$top/out4")" 'STATE cancelled'; nothing_left 'a cancelled start'

    # The first start of all: the play folder is a copy of the seed, with its mark, and the seed is not touched.
    mv "$base" "$top/base-before"; seed="$h/Library/Application Support/VIctory-SebMac/seed"; mkdir -p "$(dirname "$seed")"; stand_in_prefix "$seed"; echo 0 > "$seed/stop"
    t=$(run "$h" -- "$b" "$o" "$g"); same 'a first start' "$?" 0; same 'its mark' "$(cat "$p/.victory-r7-100-seeded")" 1.0.0-R7; same 'its saves' "$(cat "$p/drive_c/vmdata-zver-launcher/7952987A/saves/one")" save
    [ ! -e "$seed/.victory-r7-100-seeded" ] && [ -e "$seed/stop" ] && ok || no 'the seed was touched'; same 'nothing left of the copy' "$(ls -A "$base")" wineprefix-play
    (cd "$b" && shasum -a 256 --status -c RELEASE.sha256) && ok || no 'the build was changed'
}

# The shaders before the game. The stand-in for Wine notes what it was given; the file "translator" in the home says how it goes.
check_shaders() {
    h="$top/shaders home"; b="$h/Skydive/VIctory-SebMac-1.0.0-R7"; base="$h/Library/Application Support/VIctory-SebMac/1.0.0-R7"; p="$base/wineprefix-play"
    lock="$h/Library/Caches/victory-macos/harness/wine.lock"; o="$top/options"; g="$top/game"; cache="$h/Library/Caches/a cache"; layer=target/x86_64-pc-windows-gnullvm/release
    mkdir -p "$h/Skydive" "$h/game view" "$base"; : > "$h/game view/game_scarlett_master.exe"; echo one > "$h/game view/shaders.rpf"; : > "$o"; : > "$g"
    stand_in_build "$b"; stand_in_prefix "$p"; echo 1.0.0-R7 > "$p/.victory-r7-100-seeded"
    # shellcheck disable=SC2016
    echo 'export VICTORY_CACHE_DIR="Z:$(printf %s "$HOME/Library/Caches/a cache" | tr / "\\")" VICTORY_METAL_CACHE="$HOME/Library/Caches/a Metal cache"' >> "$b/tools/macos/zver-r7.sh"
    mkdir -p "$b/$layer"; echo synthetic > "$b/$layer/victory.exe"
    cat > "$b/target/wine-cx/bin/wine" <<'X'
#!/bin/sh
printf '%s|' "$@" >> "$HOME/translations.txt"; echo >> "$HOME/translations.txt"; env | sort > "$HOME/surroundings.txt"
how=$(cat "$HOME/translator")
case "$how $*" in 'older '*--listed*) echo "error: unexpected argument '--listed' found" >&2; exit 2 ;; esac
echo 'Z:\game view\common.rpf: 5 of 9 containers (55%), 1 s; all files so far: 0 cached, 5 translated, 0 refused' >&2
echo 'Z:\game view\shaders.rpf: 1200 of 2400 containers (50%), 1 s; all files so far: 0 cached, 1200 translated, 0 refused' >&2
case "$how" in slow) echo $$ > "$HOME/translator-pid"; exec sleep 30 ;; fails) exit 3 ;; ends) exit 0 ;; esac
sleep 1.2; mkdir -p "$HOME/Library/Caches/a cache/shaders/0123456789abcdef"
echo 'containers   2400 in 1.2 s: 0 already cached, 2400 translated, 0 refused'
case "$*" in *' --pipelines '*) ;; *) exit 0 ;; esac
case "$how" in builds|breaks)
    echo 'Z:\game view\shaders.rpf: 700 of 4100 pipelines to make (17%), 1 s; 700 ready' >&2; sleep 1.2
    [ "$how" = builds ] || { echo 'Error: no Metal device through the bridge' >&2; exit 1; } ;;
esac
mkdir -p "$HOME/Library/Caches/a Metal cache/metal-cache-v1-f1007"
echo 'pipelines    25471 in the pack, 2.4 s: 4100 of 4100 ready for Metal'
X
    chmod 755 "$b/target/wine-cx/bin/wine"; (cd "$b" && find tools target -type f -exec shasum -a 256 {} + > RELEASE.sha256)
    # play: a start whose game ends at once. The numbers of the shaders are part of the states. Logs are named by the second:
    # without the link to the last one, a start in that same second is still seen as a new one.
    play() { echo 0 > "$p/stop"; rm -f "$b/runs/recomendado.log"; t=$(run "$h" -- "$b" "$o" "$g"); code=$?; states=$(printf '%s\n' "$t" | grep -oE '^STATE [a-z]+( [0-9]+ [0-9]+)?' | tr '\n' ' '); }
    passes() { wc -l < "$h/translations.txt" | tr -d ' '; }
    folder="Z:$(printf %s "$h/game view" | tr / '\\')"; mkdir "$h/game view/data"; echo big > "$h/game view/data/world.rpf"; echo text > "$h/game view/readme.txt"
    without='STATE verify STATE prepare STATE start STATE playing STATE ended '
    with='STATE verify STATE prepare STATE shaders 0 0 STATE shaders 1200 2400 STATE start STATE playing STATE ended '
    both='STATE verify STATE prepare STATE shaders 0 0 STATE shaders 1200 2400 STATE pipelines 700 4100 STATE start STATE playing STATE ended '

    # The first start prepares them, with the surroundings of the game. The next one does not.
    echo works > "$h/translator"; echo 'VICTORY_POSTFX_AIM_VIGNETTE=0' > "$o"
    play; same 'the first start, status' "$code" 0; same 'the first start' "$states" "$with"; hasnt 'the first start' "$t" NOTE
    same 'what the translator is asked' "$(cat "$h/translations.txt")" "$b/$layer/victory.exe|translate|--cache|--pipelines|--listed|$folder\\game_scarlett_master.exe|$folder\\shaders.rpf|"
    for x in VICTORY_LOD_SCALE=1.12 VICTORY_POSTFX_AIM_VIGNETTE=0 "WINEPREFIX=$p" VICTORY_PLAYER_OPTIONS=0 'VICTORY_ONLY_HERE=a  b=c\d;'; do has 'surroundings of the translator' "$(cat "$h/surroundings.txt")" "$x"; done
    hasnt 'surroundings of the translator' "$(cat "$h/surroundings.txt")" VL_
    [ ! -e "$cache/prepare-shaders.env" ] && ok || no 'the list of variables was left behind'
    list="$cache/pipelines/early-pipelines.txt"; cmp -s "$list" "$here/../Resources/first-pipelines.txt" && ok || no 'a first start gets the list of pipelines'
    grep -qvxE '[0-9a-f]{32}' "$list" && no 'a line of the list is not a hash' || ok
    echo 0123456789abcdef0123456789abcdef > "$list"
    play; same 'the second start' "$states" "$without"; same 'prepared once' "$(passes)" 1; same 'the list of the runtime stays' "$(cat "$list")" 0123456789abcdef0123456789abcdef

    # Another pass only for what a translation depends on. What was prepared before stays known.
    printf 'VICTORY_POSTFX_AIM_VIGNETTE=0\nVICTORY_LOD_SCALE=0.75\nVICTORY_FRAMEGEN=0\nVICTORY_METAL_FULLSCREEN=0\nVICTORY_PAD_RUMBLE=0\nVICTORY_RENDER_SIZE=960x540\nVICTORY_METAL_CONSERVATIVE_GRID=1\n' > "$o"; play; same 'settings that change no shader' "$states" "$without"
    echo 'VICTORY_POSTFX_DOF=0' > "$o"; play; same 'a setting that changes shaders' "$states" "$with"; play; same 'the same setting again' "$states" "$without"
    echo 'VICTORY_POSTFX_AIM_VIGNETTE=0' > "$o"; play; same 'the first settings again' "$states" "$without"; same 'two passes' "$(passes)" 2
    echo other >> "$h/game view/shaders.rpf"; play; same 'other shaders of the game' "$states" "$with"
    mv "$cache" "$top/cache-before"; play; same 'an emptied cache' "$states" "$with"; same 'four passes' "$(passes)" 4

    mv "$cache/shaders" "$top/shaders-before"; mkdir "$cache/shaders"; play; same 'an emptied folder of shaders' "$states" "$with"; same 'five passes' "$(passes)" 5

    # After the shaders the pipelines Metal makes of them, how far they are included. They are in a cache of their own.
    mv "$h/Library/Caches/a Metal cache" "$top/metal-before"; echo builds > "$h/translator"; play; same 'an emptied Metal cache' "$states" "$both"; same 'an emptied Metal cache, status' "$code" 0
    play; same 'the start after it' "$states" "$without"; same 'six passes' "$(passes)" 6
    # Shaders without their pipelines are not all: the game starts, and the next start tries again.
    mv "$h/Library/Caches/a Metal cache" "$top/metal-between"; echo breaks > "$h/translator"; play; same 'pipelines that cannot be built, status' "$code" 0
    has 'pipelines that cannot be built' "$t" 'NOTE Not all shaders could be prepared'; has 'pipelines that cannot be built' "$states" 'STATE pipelines 700 4100 STATE start STATE playing STATE ended '
    # A runtime of before builds them in the game: it is asked again without the words it does not know, and that is all there is to do.
    mv "$top/metal-between" "$h/Library/Caches/a Metal cache"; echo older > "$h/translator"; echo 'VICTORY_POSTFX_BLOOM=0' > "$o"
    play; same 'an older runtime' "$states" "$with"; hasnt 'an older runtime' "$t" NOTE; same 'asked twice' "$(passes)" 9
    same 'an older runtime is asked again' "$(tail -1 "$h/translations.txt")" "$b/$layer/victory.exe|translate|--cache|$folder\\game_scarlett_master.exe|$folder\\shaders.rpf|"
    play; same 'an older runtime, the next start' "$states" "$without"; echo works > "$h/translator"

    # What goes wrong does not keep the game from starting, and the next start tries again.
    mkdir -p "$cache/prepared.new"; echo 'VICTORY_POSTFX_DOF=0' > "$o"; play; same 'a note that cannot be written, status' "$code" 0; same 'a note that cannot be written' "$states" "$with"; rmdir "$cache/prepared.new"
    : > "$o"; for how in fails ends; do
        echo "$how" > "$h/translator"
        for _ in 1 2; do play; same "it $how, status" "$code" 0; has "it $how" "$states" 'STATE start STATE playing STATE ended '; has "it $how" "$t" 'NOTE Not all shaders could be prepared'; done
    done
    same 'tried again every time' "$(passes)" 14
    mv "$cache" "$top/cache-between"; : > "$cache"; play; same 'no folder for the cache, status' "$code" 0; has 'no folder for the cache' "$t" 'NOTE The shaders could not be prepared'; has 'no folder for the cache' "$states" 'STATE playing'; rm "$cache"

    # Called off in the middle, or only the rest left out.
    echo slow > "$h/translator"
    for how in TERM USR1; do
        started=$(wc -l < "$b/runs/started.txt"); echo 0 > "$p/stop"; : > "$top/out5"
        run_direct "$h" -- "$b" "$o" "$g" > "$top/out5" 2>&1 & child=$!
        n=0; while ! grep -q '^STATE shaders 1200 2400' "$top/out5" && [ $n -lt 200 ]; do sleep 0.05; n=$((n+1)); done
        kill -"$how" "$child"; wait "$child"; code=$?; t=$(cat "$top/out5"); [ ! -e "$lock" ] && ok || no "the lock after $how"
        kill -0 "$(cat "$h/translator-pid")" 2>/dev/null && no "the translator still runs after $how" || ok
        if [ "$how" = TERM ]; then same 'called off, status' "$code" 130; has 'called off' "$t" 'STATE cancelled'; hasnt 'called off' "$t" 'STATE start'; same 'no game after that' "$(wc -l < "$b/runs/started.txt")" "$started"
        else same 'the rest left out, status' "$code" 0; has 'the rest left out' "$t" 'NOTE You skipped preparing the shaders'; has 'the rest left out' "$t" 'STATE playing'; fi
    done
    echo works > "$h/translator"; play; same 'the next start goes on' "$states" "$with"; play; same 'and then it is done' "$states" "$without"
    (cd "$b" && shasum -a 256 --status -c RELEASE.sha256) && ok || no 'the build was changed'

    # No switch that the translator reads may be left out of the comparison.
    local apart=; eval "$(sed -n '/^apart=/p' "$start")"; from="$here/../../.."
    read_by=$(grep -rhoE 'VICTORY_[A-Z0-9_]+' "$from/crates/victory-shader" "$from/crates/victory-gpu/src/shader_cache.rs" "$from/crates/victory-gpu/src/mac_switches.rs" "$from/apps/victory/src/translate.rs" | sort -u)
    has 'the switches of the translator are found' "$read_by" VICTORY_POSTFX_DOF; [ -n "$apart" ] && ok || no 'no list of switches that do not count'
    same 'switches that change shaders but are not compared' "$(printf '%s\n' "$read_by" | grep -xE "VICTORY_($apart)")" ''
}

check_start
check_shaders
echo "$good passed, $bad failed"; [ "$bad" = 0 ]
