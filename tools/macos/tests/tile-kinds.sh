#!/bin/sh
# Adapted from Animacustoms/ZverDVD 098a8d38, GPL-3.0-or-later.
# Tests the table of tile sizes in tools/macos/metal-bridge.sh (VICTORY_METAL_TILE_KINDS): that a pass is found by its size, its
# targets and its depth, and only so. (That every size draws the same picture: tile-image.sh.) No GPU, no Wine and no game.
# Usage: tools/macos/tests/tile-kinds.sh
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/forjavi-tile-kinds.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
sed -n '/^\/\/ tile kinds: begin/,/^\/\/ tile kinds: end/p' "$here/metal-bridge.sh" > "$tmp/bridge-part.h"
cat > "$tmp/t.c" <<'TEST'
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef unsigned long long u64;
#include "bridge-part.h"
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "tile-kinds: line %d: %s\n", __LINE__, #x); return 1; } } while (0)
static int of(u64 w, u64 h, unsigned targets, u64 depth, u64 samples)
{
    u64 o[52] = {0};
    for (int i = 0; i < 8; i++) if (targets >> i & 1) o[5 * i] = 7;
    o[40] = depth; o[48] = w; o[49] = h; o[50] = samples;
    return tk_row(o);
}
int main(int argc, char **argv)
{
    CHECK(tile_kinds() == (argc > 1 && !strcmp(argv[1], "on")));
    if (!tile_kinds()) CHECK(tk_count == TK_OWN);
    for (int i = 0; i < tk_count; i++) {
        const unsigned t = (1u << tk_rows[i].colors) - 1;
        const u64 d = tk_rows[i].depth ? 9 : 0;
        CHECK(of(tk_rows[i].w, tk_rows[i].h, t, d, 1) == i && of(tk_rows[i].w, tk_rows[i].h, t, d, 0) == i);
        CHECK(of(tk_rows[i].w, tk_rows[i].h, t, d, 4) == -1);
        CHECK(of(tk_rows[i].w, tk_rows[i].h, t, !d, 1) == -1);
        CHECK(of(tk_rows[i].w + 1, tk_rows[i].h, t, d, 1) == -1 && of(tk_rows[i].w, tk_rows[i].h - 1, t, d, 1) == -1);
        CHECK((u64)tk_rows[i].w * tk_rows[i].h > 65536); // (a small pass is VICTORY_METAL_TILE16's)
        for (int k = 0; k < i; k++) CHECK(memcmp(&tk_rows[i], &tk_rows[k], sizeof *tk_rows));
    }
    CHECK(of(1280, 720, 0x54, 9, 1) == 2 && of(1280, 720, 0x80, 9, 1) == 1); // whichever targets they are
    CHECK(of(1280, 720, 0, 9, 1) == -1 && of(1280, 720, 3, 9, 1) == -1 && of(1280, 720, 1, 0, 1) == -1 && of(1152, 648, 0x3f, 9, 1) == -1);
    CHECK(of(1280 + 65536, 720, 0x3f, 9, 1) == -1);
    const int more = argc > 2 ? atoi(argv[2]) : 0; // kinds the value adds
    if (tile_kinds()) CHECK(tk_count == TK_OWN + more);
    if (more == 2) CHECK(of(1120, 630, 0x3f, 9, 1) == 3 && of(896, 504, 1, 0, 1) == 4 && of(896, 504, 1, 9, 1) == -1);
    else CHECK(of(1120, 630, 0x3f, 9, 1) == -1);
    return 0;
}
TEST
clang -Wall -Werror "$tmp/t.c" -o "$tmp/t"
for value in "" 0 2 on 1x; do VICTORY_METAL_TILE_KINDS=$value "$tmp/t" off 2> "$tmp/said"; test ! -s "$tmp/said"; done
VICTORY_METAL_TILE_KINDS=1 "$tmp/t" on 2> "$tmp/said" || { cat "$tmp/said" >&2; exit 1; }
grep -q 'VICTORY_METAL_TILE_KINDS=1: render passes of 3 kinds take 16x16 tiles' "$tmp/said"
VICTORY_METAL_TILE_KINDS=1,1120x630:6:1,896x504:1:0 "$tmp/t" on 2 2> "$tmp/said" || { cat "$tmp/said" >&2; exit 1; }
grep -q 'VICTORY_METAL_TILE_KINDS=1: render passes of 5 kinds take 16x16 tiles' "$tmp/said"
full=1; for i in $(seq 21); do full=$full,$((1300 + 2*i))x700:2:1; done
VICTORY_METAL_TILE_KINDS=$full "$tmp/t" on 21 2> "$tmp/said" || { cat "$tmp/said" >&2; exit 1; }
grep -q 'render passes of 24 kinds take 16x16 tiles' "$tmp/said"
for value in 1, 1,1120x630 1,1120x630:6 1,1120x630:6:2 1,1120x630:9:1 1,0x630:6:1 1,1120x99999:6:1 1,1120x630:6:1, 1,1120x630:6:1x "1, 1120x630:6:1" \
    1,-1120x630:6:1 1,,1120x630:6:1 "$full,1400x700:2:1"; do
    VICTORY_METAL_TILE_KINDS=$value "$tmp/t" off 2> "$tmp/said" || { cat "$tmp/said" >&2; exit 1; }
    grep -q ': OFF$' "$tmp/said" || { echo "tile-kinds: taken: $value" >&2; exit 1; }
    ! grep -q 'take 16x16 tiles' "$tmp/said"
done
echo 'tile-kinds: ok'
