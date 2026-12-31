#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Uses only a synthetic build and a disposable home. Run after the Swift tests.
# Usage: start-script.sh APP_PROGRAM NEW_FOLDER [SYNTHETIC_SETTINGS_XML]
set -uo pipefail
[[ $# == 2 || $# == 3 ]] || { echo "Expected APP_PROGRAM NEW_FOLDER [SYNTHETIC_SETTINGS_XML]" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd); template="$here/../Resources/start.sh"
app=$1; top=$2
[[ $app == /* ]] || app="$PWD/$app"
[[ -x "$app" && -f "$app" ]] || { echo "Expected the launcher executable"; exit 2; }
[[ ! -e "$top" && ! -L "$top" ]] || { echo "$top is already there"; exit 2; }
mkdir -p "$(dirname "$top")" && mkdir "$top" || exit 2
top=$(cd "$top" && pwd -P) || exit 2
# Exercise both the edit and the restore in the normal two-argument CI run.
if [[ $# == 3 ]]; then
    xml=$3
    [[ -f "$xml" && -r "$xml" && -s "$xml" ]] || { echo "Missing synthetic settings XML" >&2; exit 2; }
else
    xml="$top/original.xml"
    cat > "$xml" <<'XML' || exit 2
<settings>
  <grassLod value="0.800000" />
  <motionBlur value="true" />
</settings>
XML
fi
# Use a synthetic digest only in the temporary test script. Production never
# accepts a digest from the environment, and these tests need no real tables.
start="$top/start.sh"
fixture_digest=$(echo synthetic | /usr/bin/shasum -a 256 | cut -c1-64)
sed "s/^tables_sha256=.*/tables_sha256=$fixture_digest/" "$template" > "$start" || exit 2
cp "$here/../Resources/first-pipelines.txt" "$top/" || exit 2
good=0; bad=0
ok() { good=$((good+1)); }; no() { bad=$((bad+1)); echo "FAILED: $*"; }
has() { if [[ $2 == *"$3"* ]]; then ok; else no "$1: no \"$3\" in: $(printf '%s' "$2" | tail -3)"; fi; }
hasnt() { if [[ $2 == *"$3"* ]]; then no "$1: \"$3\" is there"; else ok; fi; }
same() { if [ "$2" = "$3" ]; then ok; else no "$1: \"$2\" is not \"$3\""; fi; }
# run HOME [VL_GAME_DIR=…] -- ARGUMENTS: with nothing else in the environment, as the launcher does it.
run_direct() { local h=$1 more=(); shift; while [ "$1" != -- ]; do more+=("$1"); shift; done; shift
    exec env -i HOME="$h" USER="$USER" LOGNAME="$USER" TMPDIR="${TMPDIR:-/tmp}" LANG=en_US.UTF-8 PATH=/usr/bin:/bin:/usr/sbin:/sbin VL_APP="$app" ${more[@]+"${more[@]}"} /bin/sh "$start" "$@" 2>&1; }

run() ( run_direct "$@" )

stand_in_build() { # DIR
    mkdir -p "$1/tools/macos" "$1/target/wine-cx/bin" "$1/target/x86_64-pc-windows-gnullvm/release"
    echo synthetic > "$1/target/x86_64-pc-windows-gnullvm/release/victory.exe"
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
    for tool in target/wine-cx/bin/wine target/wine-cx/bin/wineserver tools/macos/play-main-mac.sh tools/macos/victory.sh target/dxc-d3dmetal \
        target/metal-forja/x86_64-unix/victory_metal.so target/metal-forja/x86_64-windows/victory_metal.dll \
        target/wine-cx/lib/wine/x86_64-unix/winebus.so target/wine-cx/lib/wine/x86_64-unix/ntdll.so target/wine-cx/lib/wine/x86_64-unix/winemac.so \
        target/wine-cx/lib/wine/x86_64-windows/winemac.drv target/wine-cx/lib/external/D3DMetal.framework/Versions/A/D3DMetal \
        target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib; do
        mkdir -p "$1/${tool%/*}"
        printf '#!/bin/sh\nexit 0\n' > "$1/$tool"
    done
    chmod 755 "$1/tools/macos/"*.sh "$1/target/wine-cx/bin/"* "$1/target/dxc-d3dmetal"
    (cd "$1" && find tools target -type f -exec shasum -a 256 {} + > RELEASE.sha256)
}
stand_in_prefix() { # DIR
    mkdir -p "$1/drive_c/vmdata-zver-launcher/7952987A/saves" "$1/drive_c/vmdata-zver-launcher/7952987A/storage/settings" "$1/dosdevices"
    ln -s ../drive_c "$1/dosdevices/c:"; ln -s / "$1/dosdevices/z:"; echo save > "$1/drive_c/vmdata-zver-launcher/7952987A/saves/one"
}

check_start() {
    h="$top/home"; s="$h/Skydive"; b="$s/VIctory-SebMac-1.0.0-R7"; base="$h/Library/Application Support/VIctory-SebMac/1.0.0-R7"; p="$base/wineprefix-play"
    lock="$h/Library/Caches/victory-macos/harness/wine.lock"; o="$top/options"; g="$top/game"; set1="$p/drive_c/vmdata-zver-launcher/7952987A/storage/settings/settings.xml"
    mkdir -p "$s" "$h/game view"; echo fake > "$h/game view/game_scarlett_master.exe"; stand_in_build "$b"
    mkdir -p "$base"; stand_in_prefix "$p"; echo 1.0.0-R7 > "$p/.victory-r7-100-seeded"
    cp "$xml" "$set1" || exit 2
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

    # The checksums alone would pass a partially listed profile and a broken executable bit.
    cp "$b/RELEASE.sha256" "$top/complete"
    grep -v 'zver-r7.sh' "$top/complete" > "$b/RELEASE.sha256"
    t=$(run "$h" -- "$b" "$o" "$g"); has 'an incomplete manifest' "$t" 'PROBLEM The build is incomplete'
    for x in v0.1.7 v0.1.8 v0.1.9 v0.2.0 v0.2.2 v0.2.3; do
        echo "Runtime release $x" > "$b/PROVENANCE.txt"
        grep -v '/winebus.so$' "$top/complete" > "$b/RELEASE.sha256"
        (cd "$b" && shasum -a 256 PROVENANCE.txt >> RELEASE.sha256)
        t=$(run "$h" -- --dry-run "$b" "$o" "$g"); has "$x missing its controller driver entry" "$t" 'PROBLEM The build is incomplete'
    done
    echo 'Runtime release v0.1.6' >> "$b/PROVENANCE.txt"
    t=$(run "$h" -- --dry-run "$b" "$o" "$g"); has 'conflicting versions' "$t" 'Ambiguous build metadata'
    rm "$b/PROVENANCE.txt"
    mv "$top/complete" "$b/RELEASE.sha256"
    mv "$b/target/wine-cx/bin" "$b/target/wine-cx/real-bin"
    ln -s real-bin "$b/target/wine-cx/bin"
    t=$(run "$h" -- --dry-run "$b" "$o" "$g"); has 'redirected Wine folder' "$t" 'Redirected folder'
    rm "$b/target/wine-cx/bin"
    mv "$b/target/wine-cx/real-bin" "$b/target/wine-cx/bin"
    chmod 644 "$b/target/wine-cx/bin/wineserver"
    t=$(run "$h" -- "$b" "$o" "$g"); has 'a non-executable server' "$t" 'PROBLEM The build cannot run'
    chmod 755 "$b/target/wine-cx/bin/wineserver"; nothing_left 'a broken runtime'

    # The game's folder.
    mkdir -p "$top/an other (game)"; : > "$top/an other (game)/game_scarlett_master.exe"
    t=$(run "$h" "VL_GAME_DIR=$top/an other (game)" -- "$b" "$o" "$g"); has 'an empty program' "$t" 'missing, empty or unreadable'
    echo fake > "$top/an other (game)/game_scarlett_master.exe"
    t=$(run "$h" "VL_GAME_DIR=$top/an other (game)" -- --dry-run "$b" "$o" "$g"); has 'another folder of the game' "$t" 'an other (game)\game_scarlett_master.exe'
    for x in "$top/nowhere" relative "$top/a\\b"; do t=$(run "$h" "VL_GAME_DIR=$x" -- "$b" "$o" "$g"); same "game in $x" "$?" 1; has "game in $x" "$t" PROBLEM; done
    nothing_left 'a wrong game folder'
    t=$(run "$h" VL_APP=/nowhere -- "$b" "$o" "$g"); has 'no launcher program' "$t" 'PROBLEM The launcher'; nothing_left 'no launcher program'

    # Test table selection in a gated dry run without reaching play.
    local support="$h/Library/Application Support/VIctory-SebMac/bcpack-tables.bin" past='# environment' stopped='PROBLEM Missing or incompatible BCPack tables'
    local donor="$b-before-x y/launcher/app/Resources" oldapp="$h/Applications/VIctory Launcher.app/Contents/Resources"
    mkdir -p "$donor" "$oldapp"
    tables() { t=$(run "$h" CHECK_EXTERNAL_TABLES=1 -- --dry-run "$b" "$o" "$g"); has "$1" "$t" "$2"; }
    tables 'no tables at all' "$stopped"
    echo invalid > "$support"; tables 'wrong tables of the player' "$stopped"
    echo synthetic > "$oldapp/bcpack-tables.bin"; tables 'previous launcher with matching tables' "$past"
    rm "$oldapp/bcpack-tables.bin"; echo synthetic > "$donor/bcpack-tables.bin"
    echo 'exit 99' >> "$b-before-x y/tools/macos/zver-r7.sh"
    tables 'a previous runtime can contribute its tables without executing its profile' "$past"
    t=$(run "$h" CHECK_EXTERNAL_TABLES=1 -- --dry-run "$b" "$o" "$g")
    has 'dry run names the previous table location' "$t" "VICTORY_BCPACK_TABLES=$donor/bcpack-tables.bin"
    same 'a previous table is never installed' "$(cat "$support")" invalid
    printf x >> "$donor/bcpack-tables.bin"; tables 'damaged tables' "$stopped"
    echo synthetic > "$support"; tables 'the tables a player put there' "$past"
    t=$(run "$h" "VL_BCPACK_TABLES=$support" -- --dry-run "$b" "$o" "$g"); has 'a manually chosen table wins' "$t" "VICTORY_BCPACK_TABLES=$support"
    hasnt 'no launcher-only path is inherited by the game' "$t" VL_BCPACK_TABLES
    t=$(run "$h" "VL_BCPACK_TABLES=$donor/bcpack-tables.bin" -- --dry-run "$b" "$o" "$g"); has 'a damaged explicit choice is explained' "$t" 'PROBLEM The selected BCPack file'
    t=$(start="$template" run "$h" -- --dry-run "$b" "$o" "$g")
    has 'the real launcher refuses synthetic tables, including from a verified build' "$t" "$stopped"
    nothing_left 'missing or wrong tables'

    # A lost launcher must release the claim before doing any setup.
    local ticket=00000000-0000-4000-8000-000000000001 runroot="$h/Library/Application Support/VIctory-SebMac/Launcher/run-v017"
    t=$(run "$h" "VL_TICKET=$ticket" -- "$b" "$o" "$g" < /dev/null)
    same 'unpaired launcher' "$?" 1
    for mode in '' --dry-run; do
        t=$(run "$h" -- $mode "$b" "${runroot%-v017}/options.txt" "$g" < /dev/null)
        same 'missing pairing' "$?" 1
        has 'old launcher call' "$t" 'matching launcher'
    done
    t=$(run "$h" -- --launcher-v1 "$b" "$o" "$g" < /dev/null)
    same 'missing ticket' "$?" 1
    nothing_left 'unpaired launch'
    t=$(run "$h" "VL_TICKET=$ticket" -- --launcher-v1 "$b" "$runroot/options.txt" "$runroot/game-settings.txt" < /dev/null)
    same 'launcher EOF' "$?" 130
    [[ "$t" =~ ^READY\ $ticket(\ -?[0-9]+:[0-9]+){3}$ ]] && ok || no 'missing admission identities'
    nothing_left 'cancelled before GO'

    local interrupted="$p/drive_c/vmdata-zver-launcher/7952987A/.saves-old-98765"
    mkdir "$interrupted" || exit 2
    for mode in '' --dry-run; do
        t=$(run "$h" -- $mode "$b" "$o" "$g")
        same 'pending restore denied' "$?" 1
        has 'pending restore message' "$t" 'interrupted restore'
        hasnt 'no profile read first' "$t" 'STATE verify'
        nothing_left 'pending restore'
    done
    rmdir "$interrupted" || exit 2

    # Stop an actual child after admission, before it reads a single option.
    # A competing dry run loses. Even identical owner bytes in a replacement
    # directory do not let the old child's EXIT trap remove the successor.
    sed '/^# The build: a real folder/i\
: > "$HOME/admitted"\
n=0; while [ ! -f "$HOME/continue" ] && [ "$n" -lt 200 ]; do sleep 0.05; n=$((n+1)); done\
require_owner
' "$start" > "$top/hold-start.sh" || exit 2
    start="$top/hold-start.sh" run_direct "$h" -- --dry-run "$b" "$o" "$g" > "$top/holding" 2>&1 &
    local held=$!
    n=0
    while [ ! -f "$h/admitted" ] && [ "$n" -lt 200 ]; do sleep 0.05; n=$((n+1)); done
    [ -f "$h/admitted" ] && [ -f "$lock/owner" ] || exit 2
    t=$(run "$h" -- --dry-run "$b" "$o" "$g")
    same 'two competing previews' "$?" 1
    has 'second preview refused' "$t" 'Another VIctory session runs'
    mv "$lock" "$top/retired" && mkdir "$lock" && cp "$top/retired/owner" "$lock/owner" || exit 2
    : > "$h/continue"
    wait "$held"; same 'changed owner refused' "$?" 1
    cmp -s "$lock/owner" "$top/retired/owner" && ok || no 'replaced claim was removed'
    rm "$lock/owner" && rmdir "$lock" || exit 2

    # A held lock: of a running session, of one that has ended. Neither is removed.
    mkdir -p "$lock"; echo "$$ test-owner x" > "$lock/owner"; t=$(run "$h" -- "$b" "$o" "$g"); same 'held lock' "$?" 1; has 'held lock' "$t" 'Another VIctory session runs'
    for mode in '' --dry-run; do
        t=$(run "$h" -- $mode "$b" "$top/no-options" "$top/no-settings")
        same 'exclusion before inputs' "$?" 1
        has 'exclusion before inputs' "$t" 'Another VIctory session runs'
        hasnt 'no profile evaluated' "$t" 'STATE verify'
        t=$(run "$h" "VL_TICKET=$ticket" -- --launcher-v1 $mode "$b" "$o" "$g" < /dev/null)
        has 'an identifier never grants admission' "$t" 'Another VIctory session runs'
    done
    same 'held lock stays' "$(cat "$lock/owner")" "$$ test-owner x"
    echo '99999999 game' > "$lock/owner"; t=$(run "$h" -- "$b" "$o" "$g"); has 'left lock' "$t" 'left its lock behind'; same 'left lock stays' "$(cat "$lock/owner")" '99999999 game'
    rm "$lock/owner"; t=$(run "$h" -- "$b" "$o" "$g"); has 'lock without owner' "$t" 'Another VIctory session runs'; [ -d "$lock" ] && ok || no 'lock without owner removed'; rmdir "$lock"

    echo "$$ launcher-restore" > "$top/owner"; mkdir "$lock"; cp "$top/owner" "$lock/owner"; t=$(run "$h" -- "$b" "$o" "$g"); has 'saves are put back' "$t" 'putting saves back'; cmp -s "$top/owner" "$lock/owner" && ok || no 'the lock of a restore'; rm "$lock/owner"; rmdir "$lock"
    # Asked to stop just when the lock is taken: it is given back every time.
    n=0; for i in {1..40}; do
        # The tracked child must be the script itself. Waiting on a wrapper
        # could finish before its child had a chance to release the lock.
        : > "$top/gap"
        run_direct "$h" -- "$b" "$o" "$g" > "$top/gap" 2>&1 &
        child=$!
        while ! grep -q '^STATE prepare' "$top/gap" && kill -0 "$child" 2>/dev/null; do :; done
        [ $((i % 3)) = 0 ] || sleep "0.00$((i % 8))"
        grep -q '^STATE prepare' "$top/gap" && kill -TERM "$child" 2>/dev/null || no "stop $i missed preparation"
        echo 0 > "$p/stop"
        wait "$child" 2>/dev/null
        [ ! -d "$lock" ] || { n=$((n+1)); rm -f "$lock/owner"; rmdir "$lock"; }
    done; rm -f "$p/stop" "$b/runs/started.txt"; same 'locks left by a stop at the wrong moment' "$n" 0

    # Saves that are not where they should be.
    mv "$p/drive_c/vmdata-zver-launcher/7952987A/saves" "$top/saves"; ln -s "$top/saves" "$p/drive_c/vmdata-zver-launcher/7952987A/saves"
    t=$(run "$h" -- "$b" "$o" "$g"); has 'linked saves' "$t" 'PROBLEM A part of the saves is a link'; nothing_left 'linked saves'
    rm "$p/drive_c/vmdata-zver-launcher/7952987A/saves"; mv "$top/saves" "$p/drive_c/vmdata-zver-launcher/7952987A/saves"
    ln "$p/drive_c/vmdata-zver-launcher/7952987A/saves/one" "$top/hardlink"
    t=$(run "$h" -- "$b" "$o" "$g"); has 'hard-linked saves' "$t" 'PROBLEM A part of the saves is a link'; rm "$top/hardlink"
    mv "$p/dosdevices/z:" "$top/z"; t=$(run "$h" -- "$b" "$o" "$g"); has 'a missing Wine Z drive' "$t" 'PROBLEM The Wine Z drive'; mv "$top/z" "$p/dosdevices/z:"
    nothing_left 'unsafe save locations'
    echo 2 > "$p/.victory-r7-100-seeded"; t=$(run "$h" -- "$b" "$o" "$g"); has 'a foreign prefix' "$t" 'not one of this version'; nothing_left 'a foreign prefix'; echo 1.0.0-R7 > "$p/.victory-r7-100-seeded"

    # A whole start: states in order, the log, the settings of the game, the exit status, and the lock given back.
    printf 'grassLod=0.4\nmotionBlur=0\n' > "$g"
    ( run "$h" -- "$b" "$o" "$g" > "$top/out1"; echo "$?" > "$top/status1" ) & sleep 2.5
    [ -f "$lock/owner" ] && grep -q ' game$' "$lock/owner" && ok || no 'the lock while playing'; echo 7 > "$p/stop"; wait
    same 'exit status' "$(cat "$top/status1")" 7; same 'states' "$(grep -oE '^STATE [a-z]+' "$top/out1" | tr '\n' ' ')" 'STATE verify STATE prepare STATE start STATE playing STATE ended '
    l=$(sed -n 's/^STATE playing //p' "$top/out1"); [ -f "$l" ] && same 'the log' "$(cat "$l")" playing || no "no log: $l"
    [ ! -e "$lock" ] && ok || no 'the lock after the end'; hasnt 'surroundings of the game' "$(cat "$b/runs/environment.txt")" VL_; same 'started once' "$(wc -l < "$b/runs/started.txt" | tr -d ' ')" 1
    has 'settings before the start' "$(cat "$b/runs/seen.xml")" '<grassLod value="0.400000" />'
    has 'settings before the start' "$(cat "$b/runs/seen.xml")" '<motionBlur value="false" />'
    : > "$g"; echo 0 > "$p/stop"; run "$h" -- "$b" "$o" "$g" > "$top/out2"
    same 'restoring settings, status' "$?" 0
    cmp -s "$xml" "$set1" && ok || no 'the original settings were not restored'
    : > "$g"; rm "$set1" 2>/dev/null; echo 'grassLod=0.4' > "$g"; echo 0 > "$p/stop"; t=$(run "$h" CHECK_EXTERNAL_TABLES=1 -- "$b" "$o" "$g"); same 'no settings file yet, status' "$?" 0; has 'no settings file yet' "$t" 'NOTE The game has no settings file yet'; : > "$g"
    has 'the tables the game gets' "$(cat "$b/runs/environment.txt")" "VICTORY_BCPACK_TABLES=$support"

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
    mkdir -p "$h/Skydive" "$h/game view" "$base"; echo fake > "$h/game view/game_scarlett_master.exe"; echo one > "$h/game view/shaders.rpf"; : > "$o"; : > "$g"
    stand_in_build "$b"; stand_in_prefix "$p"; echo 1.0.0-R7 > "$p/.victory-r7-100-seeded"
    # shellcheck disable=SC2016
    echo 'export VICTORY_CACHE_DIR="Z:$(printf %s "$HOME/Library/Caches/a cache" | tr / "\\")" VICTORY_METAL_CACHE="$HOME/Library/Caches/a Metal cache"' >> "$b/tools/macos/zver-r7.sh"
    mkdir -p "$b/$layer"; echo synthetic > "$b/$layer/victory.exe"
    cat > "$b/target/wine-cx/bin/wine" <<'X'
#!/bin/sh
printf '%s|' "$@" >> "$HOME/translations.txt"; echo >> "$HOME/translations.txt"; env | sort > "$HOME/surroundings.txt"
how=$(cat "$HOME/translator")
await_server() {
    echo $$ > "$HOME/translator-pid"
    n=0
    while [ ! -e "$HOME/server-stop" ] && [ "$n" -lt 200 ]; do sleep 0.05; n=$((n+1)); done
    [ -e "$HOME/server-stop" ] || exit 13
    rm "$HOME/server-stop"
    exit 1
}
case "$how $*" in 'older '*--listed*) echo "error: unexpected argument '--listed' found" >&2; exit 2 ;; esac
echo 'Z:\game view\common.rpf: 5 of 9 containers (55%), 1 s; all files so far: 0 cached, 5 translated, 0 refused' >&2
echo 'Z:\game view\shaders.rpf: 1200 of 2400 containers (50%), 1 s; all files so far: 0 cached, 1200 translated, 0 refused' >&2
case "$how" in slow) await_server ;; fails) exit 3 ;; ends) exit 0 ;; unrelated) echo "error: bad input" >&2; exit 2 ;; esac
key=0123456789abcdef
if grep -qx 'next translator' "$1"; then key=fedcba9876543210; fi
dir="$HOME/Library/Caches/a cache/shaders/$key/ab"
[ "$how" = flushing ] || sleep 1.2
mkdir -p "$dir"
echo cached > "$dir/cafe"
printf '%s\n' "cache        Z:\\a cache\\shaders\\$key (1 MB)"
echo 'containers   2400 in 1.2 s: 0 already cached, 2400 translated, 0 refused'
case "$*" in *' --pipelines '*) ;; *) exit 0 ;; esac
if [ "$how" = untagged ]; then
    echo 'pipelines    25471 in the pack, 2.4 s: 4100 of 4100 ready for Metal'
    exit 0
fi
case "$how" in builds|breaks)
    echo 'Z:\game view\shaders.rpf: 700 of 4100 pipelines to make (17%), 1 s; 700 ready' >&2; sleep 1.2
    [ "$how" = builds ] || { echo 'Error: no Metal device through the bridge' >&2; exit 1; } ;;
esac
tag=metal-cache-v1-f1007
if grep -qx 'next converter' target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib; then
    tag="$tag-ir0123456789abcdef0123456789abcdef"
fi
echo "victory_metal: archive directory $tag"
dir="$HOME/Library/Caches/a Metal cache/$tag"
mkdir -p "$dir/ir"
# A completed segment is immutable. Reusing it must not mask a stale marker
# by changing the representative file's timestamp on every retry.
archive="$dir/pipelines-test.metallib"
case "$how" in
    ironly) ;;
    pending|delayed) echo saved > "$archive.tmp.1234.0" ;;
    *) [ -s "$archive" ] || echo saved > "$archive" ;;
esac
case "$how" in
    partial) echo 'pipelines    25471 in the pack, 2.4 s: 4099 of 4100 ready for Metal'; exit 0 ;;
    none) echo 'pipelines    25471 in the pack, 2.4 s: 0 of 0 ready for Metal'; exit 0 ;;
    disk) echo 'victory_metal: pipeline archive: loaded 1; added 5, add failed 0; saves 2, failed 1' >&2 ;;
    addfail) echo 'victory_metal: pipeline archive: loaded 1; added 5, add failed 1; saves 2, failed 0' >&2 ;;
esac
echo 'pipelines    25471 in the pack, 2.4 s: 4100 of 4100 ready for Metal'
if [ "$how" = timeout ]; then echo 'victory_metal: pipeline archive: saves 0, failed 1 (writer timed out)' >&2; fi
if [ "$how" = flushing ]; then await_server; fi
X
    # Model a slow save without racing a timer. The file becomes visible
    # only when the launcher waits for the synthetic server to finish.
    cat > "$b/target/wine-cx/bin/wineserver" <<'X'
#!/bin/sh
if [ "$1" = -k ]; then : > "$HOME/server-stop"; fi
if [ "$1" = -w ] && grep -qx delayed "$HOME/translator"; then
    for tmp in "$HOME/Library/Caches/a Metal cache"/metal-cache-v*/pipelines-test.metallib.tmp.1234.0; do
        [ ! -f "$tmp" ] || mv "$tmp" "${tmp%.tmp.1234.0}" || exit 1
    done
fi
X
    chmod 755 "$b/target/wine-cx/bin/wine"; (cd "$b" && find tools target -type f -exec shasum -a 256 {} + > RELEASE.sha256)
    # play: a start whose game ends at once. The numbers of the shaders are part of the states. Logs are named by the second:
    # without the link to the last one, a start in that same second is still seen as a new one.
    play() {
        echo 0 > "$p/stop"; rm -f "$b/runs/recomendado.log"
        t=$(run "$h" -- "$b" "$o" "$g"); code=$?
        [[ $code == 0 ]] || no "shader fixture exited with $code"
        states=$(printf '%s\n' "$t" | grep -oE '^STATE [a-z]+( [0-9]+ [0-9]+)?' | tr '\n' ' ')
    }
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
    LC_ALL=C awk 'length != 32 || /[^0-9a-f]/ { exit 1 } END { if (!NR) exit 1 }' "$list" && ok || no 'missing, empty or invalid pipeline list'
    { echo 0123456789abcdef0123456789abcdef; cat "$top/first-pipelines.txt"; } > "$list"
    play; same 'the second start' "$states" "$without"; same 'prepared once' "$(passes)" 1; same 'the list of the runtime stays' "$(head -1 "$list")" 0123456789abcdef0123456789abcdef

    # Another pass only for what a translation depends on. What was prepared before stays known.
    printf 'VICTORY_POSTFX_AIM_VIGNETTE=0\nVICTORY_LOD_SCALE=0.75\nVICTORY_FRAMEGEN=0\nVICTORY_METAL_FULLSCREEN=0\nVICTORY_MOD_MENU=0\nVICTORY_PAD_RUMBLE=0\nVICTORY_RENDER_SIZE=960x540\n' > "$o"; play; same 'settings that change no shader' "$states" "$without"
    printf '0123456789abcdef0123456789abcdef\r\nincomplete' > "$list"
    echo 'VICTORY_POSTFX_DOF=0' > "$o"; play; same 'a setting that changes shaders' "$states" "$with"; play; same 'the same setting again' "$states" "$without"
    same 'local pipelines kept at the front' "$(head -1 "$list")" 0123456789abcdef0123456789abcdef
    tail -n +2 "$list" | cmp -s - "$here/../Resources/first-pipelines.txt" && ok || no 'a damaged list was not supplemented on upgrade'
    echo 'VICTORY_POSTFX_AIM_VIGNETTE=0' > "$o"; play; same 'the first settings again' "$states" "$without"; same 'two passes' "$(passes)" 2
    echo other >> "$h/game view/shaders.rpf"; play; same 'other shaders of the game' "$states" "$with"
    mv "$cache" "$top/cache-before"; play; same 'an emptied cache' "$states" "$with"; same 'four passes' "$(passes)" 4

    mv "$cache/shaders" "$top/shaders-before"; mkdir -p "$cache/shaders/ffffffffffffffff/ab"; echo old > "$cache/shaders/ffffffffffffffff/ab/abcd"
    play; same 'only a different translator is cached' "$states" "$with"; same 'five passes' "$(passes)" 5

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

    # Cancel midway, then skip while a complete-looking result is still being flushed.
    for how in TERM USR1; do
        if [ "$how" = TERM ]; then echo slow > "$h/translator"; else echo flushing > "$h/translator"; fi
        : > "$h/translator-pid"
        started=$(wc -l < "$b/runs/started.txt"); echo 0 > "$p/stop"; : > "$top/out5"
        run_direct "$h" -- "$b" "$o" "$g" > "$top/out5" 2>&1 & child=$!
        n=0
        while [ $n -lt 200 ] && kill -0 "$child" 2>/dev/null; do
            [ -s "$h/translator-pid" ] && grep -q '^STATE shaders 1200 2400' "$top/out5" && break
            sleep 0.05; n=$((n+1))
        done
        grep -q '^STATE shaders 1200 2400' "$top/out5" || no "$how missed the translator"
        kill -"$how" "$child" || no "could not signal the launcher with $how"
        wait "$child"; code=$?; t=$(cat "$top/out5"); [ ! -e "$lock" ] && ok || no "the lock after $how"
        [ ! -s "$cache/prepared.txt" ] && ok || no "$how recorded an interrupted preparation"
        [ ! -e "$cache/prepare-shaders.env" ] && ok || no "$how left a preparation plan"
        local pid
        pid=$(cat "$h/translator-pid")
        if [[ ! "$pid" =~ ^[1-9][0-9]*$ ]]; then no "missing translator PID for $how"
        elif kill -0 "$pid" 2>/dev/null; then no "the translator still runs after $how"
        else ok; fi
        if [ "$how" = TERM ]; then same 'called off, status' "$code" 130; has 'called off' "$t" 'STATE cancelled'; hasnt 'called off' "$t" 'STATE start'; same 'no game after that' "$(wc -l < "$b/runs/started.txt")" "$started"
        else same 'the rest left out, status' "$code" 0; has 'the rest left out' "$t" 'NOTE You skipped preparing the shaders'; has 'the rest left out' "$t" 'STATE playing'; fi
    done
    echo works > "$h/translator"; play; same 'the next start goes on' "$states" "$with"; play; same 'and then it is done' "$states" "$without"
    (cd "$b" && shasum -a 256 --status -c RELEASE.sha256) && ok || no 'the build was changed'

    # What is built into a pipeline calls for a pass too, and so does another Metal bridge under the same translator.
    printf 'VICTORY_RENDER_SIZE=960x540\nVICTORY_METAL_CONSERVATIVE_GRID=30x17\n' > "$o"; play; same 'a setting that is built into pipelines' "$states" "$with"
    play; same 'the same setting of pipelines again' "$states" "$without"
    mkdir -p "$b/target/metal-forja/x86_64-unix"; echo another > "$b/target/metal-forja/x86_64-unix/victory_metal.so"
    (cd "$b" && find tools target -type f -exec shasum -a 256 {} + > RELEASE.sha256); play; same 'another Metal bridge' "$states" "$with"
    play; same 'the same Metal bridge again' "$states" "$without"
    echo library > "$h/game view/another.dll"; play; same 'a new library in the game folder' "$states" "$with"
    echo changed >> "$h/game view/another.dll"; play; same 'a changed library in the game folder' "$states" "$with"
    # A replacement can preserve both size and mtime. Only its inode differs.
    printf 'Library\nchanged\n' > "$top/replacement.dll"
    touch -r "$h/game view/another.dll" "$top/replacement.dll" && mv "$top/replacement.dll" "$h/game view/another.dll" || exit 2
    play; same 'same-size replacement with preserved timestamp' "$states" "$with"
    play; same 'unchanged replacement' "$states" "$without"
    # A same-size rewrite can keep the inode and the integer part of mtime.
    python3 -B - "$h/game view/another.dll" <<'PYTIME' || exit 2
import os, sys
os.utime(sys.argv[1], ns=(1700000000100000000,)*2)
PYTIME
    play; same 'input with a fractional timestamp' "$states" "$with"
    python3 -B - "$h/game view/another.dll" <<'PYTIME' || exit 2
import os, sys
with open(sys.argv[1], "r+b") as f:
    f.write(b"l")
os.utime(sys.argv[1], ns=(1700000000900000000,)*2)
PYTIME
    play; same 'same second, same inode, changed input' "$states" "$with"
    play; same 'rewritten input reused' "$states" "$without"
    # An updated launcher includes one learned key and one new one.
    # Keep the learned prefix, then append only the genuinely missing key.
    { echo abcdef0123456789abcdef0123456789; echo 0123456789abcdef0123456789abcdef; cat "$top/first-pipelines.txt"; } > "$list"
    { cat "$list"; echo fedcba9876543210fedcba9876543210; } > "$top/expected-upgrade"
    { echo 0123456789abcdef0123456789abcdef; echo fedcba9876543210fedcba9876543210; } >> "$top/first-pipelines.txt"
    play; same 'new launcher list' "$states" "$with"
    cmp -s "$top/expected-upgrade" "$list" && ok || no 'new launcher list lost, repeated or reordered learned pipelines'
    play; same 'same launcher list' "$states" "$without"
    cmp -s "$top/expected-upgrade" "$list" && ok || no 'warm restart changed the upgraded pipeline list'
    printf '0123456789abcdef0123456789abcdef' > "$list"
    play; same 'truncated list despite an existing marker' "$states" "$with"
    play; same 'restored list is retained' "$states" "$without"

    # A surviving IR directory, an unrelated device or a zero-length archive cannot qualify this configuration.
    local metal="$h/Library/Caches/a Metal cache" attempts
    mkdir -p "$metal/metal-cache-v1-f1002"; echo old > "$metal/metal-cache-v1-f1002/pipelines-test.metallib"
    : > "$metal/metal-cache-v1-f1007/pipelines-test.metallib"
    echo unrelated > "$metal/metal-cache-v1-f1007/pipelines-another-profile.metallib"
    for how in partial none disk addfail timeout unrelated; do
        echo "$how" > "$h/translator"; attempts=$(passes); play
        same "$how, play still works" "$code" 0
        has "$how, no success marker" "$t" 'NOTE Not all shaders could be prepared'
        same "$how, no legacy fallback" "$(passes)" "$((attempts + 1))"
    done
    echo works > "$h/translator"; play; same 'incomplete pipeline preparation is retried' "$states" "$with"
    play; same 'complete pipeline preparation is kept' "$states" "$without"

    # Keep the old translator and archive intact. Changing the executable alone must
    # trigger preparation. A partial pass with files on disk must not count as ready.
    local previous="$cache/shaders/0123456789abcdef/ab/cafe"
    local updated="$cache/shaders/fedcba9876543210/ab/cafe"
    echo 'next translator' > "$b/$layer/victory.exe"
    (cd "$b" && find tools target -type f -exec shasum -a 256 {} + > RELEASE.sha256)
    echo partial > "$h/translator"; attempts=$(passes); play
    has 'changed translator, incomplete' "$t" 'NOTE Not all shaders could be prepared'
    [ -s "$previous" ] && [ -s "$updated" ] && ok || no 'the two translator caches must coexist'
    echo works > "$h/translator"; play
    has 'changed translator, retry succeeded' "$(tail -1 "$cache/prepared.txt")" ' fedcba9876543210-'
    play; same 'changed translator, warm restart' "$states" "$without"
    same 'changed translator, two attempts' "$(passes)" "$((attempts + 2))"
    mv "$updated" "${updated%/*}/.tmp-1234-0" || exit 2
    play; same 'only a staged translation under the current key' "$states" "$with"
    play; same 'repaired translation stays warm' "$states" "$without"

    # A different converter needs its own archive even while the shaders and
    # previous converter's archive are intact. An IR folder alone is insufficient.
    local converted=metal-cache-v1-f1007-ir0123456789abcdef0123456789abcdef
    echo 'next converter' > "$b/target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib"
    (cd "$b" && find tools target -type f -exec shasum -a 256 {} + > RELEASE.sha256)
    echo ironly > "$h/translator"; attempts=$(passes); play
    has 'converter changed, old archive ignored' "$t" 'NOTE Not all shaders could be prepared'
    echo pending > "$h/translator"; play
    has 'converter changed, temporary archive ignored' "$t" 'NOTE Not all shaders could be prepared'
    [ -s "$metal/$converted/pipelines-test.metallib.tmp.1234.0" ] && ok || no 'missing staged archive'
    echo delayed > "$h/translator"; play
    hasnt 'archive saved on server exit' "$t" 'NOTE Not all shaders could be prepared'
    has 'converter changed, saved in correct archive' "$(tail -1 "$cache/prepared.txt")" " $converted/pipelines-test.metallib"
    echo works > "$h/translator"
    play; same 'changed converter, warm restart' "$states" "$without"
    same 'changed converter, three attempts' "$(passes)" "$((attempts + 3))"

    # No switch that the translator reads may be left out of the comparison. The crate's examples are programs of their own:
    # their comments name switches of the game too.
    local apart=; eval "$(sed -n '/^apart=/p' "$start")"; from="$here/../../.."
    read_by=$(grep -rhoE 'VICTORY_[A-Z0-9_]+' "$from/crates/victory-shader/"{src,build.rs} \
        "$from/crates/victory-gpu/src/"{shader_cache,mac_switches}.rs "$from/apps/victory/src/"{translate,prebuild}.rs | sort -u) ||
        no 'could not scan all translator and pipeline sources'
    has 'the switches of the translator are found' "$read_by" VICTORY_POSTFX_DOF; [ -n "$apart" ] && ok || no 'no list of switches that do not count'
    same 'switches that change shaders but are not compared' "$(printf '%s\n' "$read_by" | grep -xE "VICTORY_($apart)")" ''

    # A current bridge that could not initialize its archive must never
    # use the pre-release fallback, even when older archives survive.
    local list release n=0; list=$(cat "$b/RELEASE.sha256")
    for release in v0.1.4 V1.05 v0.1.6 v1.0.6 v0.1.7 v0.1.8 v0.1.9 v0.2.0 v0.2.2 v0.2.3; do
        n=$((n + 1)); echo "Runtime release $release" > "$b/PROVENANCE.txt"
        (echo "$list"; cd "$b" && shasum -a 256 PROVENANCE.txt) > "$b/RELEASE.sha256"
        echo "VICTORY_POSTFX_BLOOM=$n" > "$o"
        echo untagged > "$h/translator"; attempts=$(passes); play
        has "$release, missing archive tag, leave preparation pending" "$t" 'NOTE Not all shaders could be prepared'
        echo works > "$h/translator"; play
        play; same "$release, archive tag restored, warm restart" "$states" "$without"
        same "$release, missing archive tag, two attempts" "$(passes)" "$((attempts + 2))"
    done

    # Keep the representative file intact. A later save is harmless, but the
    # next preparation must remember both segments and detect damage to either.
    local extra="$metal/$converted/pipelines-a.metallib"
    echo first > "$extra"; play; same 'additional segment after play' "$states" "$without"
    echo VICTORY_POSTFX_BLOOM=$((n + 1)) > "$o"; play; same 'both segments recorded' "$states" "$with"
    play; same 'two segments, warm restart' "$states" "$without"
    # The current release must upgrade a three-field marker even if the
    # representative archive and the translator cache are both present.
    tail -1 "$cache/prepared.txt" | cut -d' ' -f1-3 > "$top/old-marker" || exit 2
    mv "$top/old-marker" "$cache/prepared.txt" || exit 2
    play; same 'marker without a segment inventory' "$states" "$with"
    has 'repair records the earlier segment' "$(tail -1 "$cache/prepared.txt")" 'pipelines-a.metallib'
    # Restore the exact missing inode after a failed repair. The old success
    # must have been invalidated before the retry, even if every file is back.
    mv "$extra" "$top/held-segment" || exit 2
    echo partial > "$h/translator"; attempts=$(passes); play
    has 'partial repair of missing segment' "$t" 'NOTE Not all shaders could be prepared'
    mv "$top/held-segment" "$extra" || exit 2
    echo works > "$h/translator"; play; same 'restoring a segment cannot revive a stale marker' "$states" "$with"
    play; same 'complete repair stays warm' "$states" "$without"
    same 'failed repair and one successful retry' "$(passes)" "$((attempts + 2))"
    printf x > "$extra"; play; same 'truncated earlier segment' "$states" "$with"
    play; same 'updated segment, warm restart' "$states" "$without"
    rm "$extra"; play; same 'missing earlier segment' "$states" "$with"
    play; same 'remaining segment, warm restart' "$states" "$without"

    # Roll back with the v0.2.3 list already on disk. Change only the
    # verified provenance so the fixture also checks preparation identity.
    local history="$cache/pipelines/early-pipelines.txt" incompatible=22b3807dbcc21fc2868256a7434511d6
    local rollback="$top/expected-rollback" upgraded="$top/expected-return"
    grep -Fqx "$incompatible" "$history" && ok || no 'v0.2.3 did not seed the repaired pipeline'
    { echo abcdef0123456789abcdef0123456789; cat "$history"; } > "$top/learned" || exit 2
    cp "$top/learned" "$history" || exit 2
    grep -Fvx "$incompatible" "$history" > "$rollback" || exit 2
    { cat "$rollback"; echo "$incompatible"; } > "$upgraded" || exit 2
    echo 'Runtime release v0.1.9' > "$b/PROVENANCE.txt"
    (echo "$list"; cd "$b" && shasum -a 256 PROVENANCE.txt) > "$b/RELEASE.sha256"
    play; same 'v0.1.9 prepares after rollback' "$states" "$with"
    cmp -s "$rollback" "$history" && ok || no 'rollback must omit only the incompatible key from both lists'
    play; same 'v0.1.9 stays warm without the omitted key' "$states" "$without"
    cmp -s "$rollback" "$history" && ok || no 'warm rollback changed the learned order'
    # A failed draw can reintroduce the key. The next preparation must
    # filter it again, but a warm launch should leave the history alone.
    echo "$incompatible" >> "$history"
    play; same 'a learned incompatible key does not force another pass' "$states" "$without"
    cmp -s "$upgraded" "$history" && ok || no 'warm rollback rewrote gameplay history'
    echo "VICTORY_POSTFX_BLOOM=$((n + 2))" > "$o"
    play; same 'changed settings prepare on rollback' "$states" "$with"
    cmp -s "$rollback" "$history" && ok || no 'rollback retained the incompatible key on re-preparation'
    echo 'Runtime release v0.2.3' > "$b/PROVENANCE.txt"
    (echo "$list"; cd "$b" && shasum -a 256 PROVENANCE.txt) > "$b/RELEASE.sha256"
    play; same 'return to v0.2.3 prepares the complete list' "$states" "$with"
    cmp -s "$upgraded" "$history" && ok || no 'upgrade must restore the repaired key after all learned entries'
    play; same 'v0.2.3 stays warm after rollback' "$states" "$without"
    cmp -s "$upgraded" "$history" && ok || no 'warm upgrade changed the restored list'
    # v0.2.0 supports the same repaired blend. With identical fixture binaries,
    # changing the version alone must preserve every learned pipeline.
    echo 'Runtime release v0.2.0' > "$b/PROVENANCE.txt"
    (echo "$list"; cd "$b" && shasum -a 256 PROVENANCE.txt) > "$b/RELEASE.sha256"
    play; same 'v0.2.0 accepts a compatible warm marker' "$states" "$without"
    cmp -s "$upgraded" "$history" && ok || no 'v0.2.0 lost a supported pipeline'
}

check_start || exit 1
check_shaders || exit 1
echo "$good passed, $bad failed"; [[ $good -gt 0 && $bad == 0 ]]
