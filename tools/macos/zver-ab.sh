#!/bin/sh
# mac: matched comparisons of switch sets: one tools/macos/bounded-run.sh run per arm, in the order given.
# Usage: tools/macos/zver-ab.sh <name> '<arm>' ['<arm>' ...]
#   <arm>: <tag>[:SWITCH=VALUE[+SWITCH=VALUE...]]; SWITCH=- unsets it. ZV_REPEAT=<n> (1) runs the whole list n
#   times (two arms and ZV_REPEAT=2: A B A B). ZV_COMMON: switches for every arm, the same way (before the arm's).
#   An arm's ZV_CACHE=<dir> is its own cache to clone (a warm cache of its own translations); its CARGO_TARGET_DIR
#   (absolute) runs the victory.exe built there (tools/macos/forjavi-play.sh judges that one's stamp).
# Every run starts from the same state: the switches of tools/macos/zver-best.env, then ZV_COMMON's, then the
# arm's; as its data folder a fresh clone of the save folder ZV_SAVE (vmdata-zver-launcher, in this checkout's
# prefix); as VICTORY_METAL_CACHE a fresh clone of ZV_CACHE (cache/zverdvd-cache-base); the bridge in
# target/$FORJAVI_BRIDGE (metal-forja-dev). bounded-run.sh's own variables (ZV_AFTER_WORLD, ZV_SHOT_AT, ZV_WINDOW,
# ZV_COOL_SECONDS, ...) pass through. One line per run (fps-window.py's kv line) goes to runs/ab-<name>-<date>.txt.
# Stops at a run bounded-run.sh would not start (another game alive, heat, free space).
set -e
R=$(cd "$(dirname "$0")/../.." && pwd)
cd "$R"
[ -n "$2" ] || { sed -n 2,12p "$0"; exit 2; }
name=$1; shift
P="$R/target/wineprefix-play/drive_c"
save=${ZV_SAVE:-vmdata-zver-launcher}; cache=${ZV_CACHE:-cache/zverdvd-cache-base}
export FORJAVI_BRIDGE="${FORJAVI_BRIDGE:-metal-forja-dev}"
[ -d "$P/$save" ] || { echo "zver-ab: no save folder $P/$save" >&2; exit 2; }
[ -d "$R/$cache" ] || { echo "zver-ab: no cache $R/$cache" >&2; exit 2; }
sid="$name-$(date +%H%M%S)"; out="runs/ab-$name-$(date +%Y%m%d_%H%M%S).txt"
echo "# zver-ab $name: $(date '+%Y-%m-%d %H:%M:%S %z'), commit $(git rev-parse --short HEAD), bridge target/$FORJAVI_BRIDGE, save $save, cache $cache, common ${ZV_COMMON:-none}" > "$out"
apply() { # '+'-separated SWITCH=VALUE list into this shell's environment
    old_ifs=$IFS; IFS='+'
    for kv in $1; do case $kv in *=-) unset "${kv%=-}" ;; ?*=*) export "$kv" ;; esac; done
    IFS=$old_ifs
}
i=0; rep=0
while [ "$rep" -lt "${ZV_REPEAT:-1}" ]; do
    rep=$((rep + 1))
    for arm in "$@"; do
        i=$((i + 1)); tag=${arm%%:*}; sw=; [ "$arm" = "$tag" ] || sw=${arm#*:}
        data="vmdata-claude-$sid-$i"; runcache="cache/run-$sid-$i"; armcache=$cache
        old_ifs=$IFS; IFS='+'; for kv in $sw; do case $kv in ZV_CACHE=?*) armcache=${kv#ZV_CACHE=} ;; esac; done; IFS=$old_ifs
        [ -d "$R/$armcache" ] || { echo "zver-ab: no cache $R/$armcache" >&2; exit 2; }
        [ ! -e "$P/$data" ] && [ ! -e "$runcache" ] || { echo "zver-ab: $data or $runcache exists already" >&2; exit 2; }
        cp -cpR "$P/$save" "$P/$data"
        cp -cpR "$R/$armcache" "$runcache"
        echo "zver-ab: run $i ($tag${sw:+: $sw}) $(date +%H:%M:%S)"
        set +e
        (
            set -a; . tools/macos/zver-best.env; set +a
            apply "${ZV_COMMON:-}"; apply "$sw"
            export VICTORY_DATA_DIR="C:\\$data" VICTORY_METAL_CACHE="$R/$runcache" FORJA_TAG="$sid-$i-$tag"
            exe="Z:$(printf '%s' "$VICTORY_GAME_DIR/game_scarlett_master.exe" | tr '/' '\\')"
            tools/macos/bounded-run.sh recomendado "$exe"
        ) > "runs/ab-$sid-$i-$tag.out" 2>&1
        code=$?
        set -e
        kv=$(grep '^kv ' "runs/ab-$sid-$i-$tag.out" | tail -1)
        stop=$(grep '^bounded-run: stopped' "runs/ab-$sid-$i-$tag.out" | tail -1)
        echo "run=$i arm=$tag exit=$code switches=${sw:-none} ${kv#kv } # ${stop#bounded-run: }" >> "$out"
        tail -1 "$out"
        case $code in 4|5) echo "zver-ab: run $i not started (exit $code): stopping" >&2; tail -3 "runs/ab-$sid-$i-$tag.out" >&2; exit "$code" ;; esac
    done
done
echo "zver-ab: results in $out"
