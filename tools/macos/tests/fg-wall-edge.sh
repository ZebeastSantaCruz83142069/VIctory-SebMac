#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Drive past tilted, colored posts in front of a wall with thin dark lines.
# Where a line meets a post, the pixels along the edge change color too. They
# must not cancel the red or blue that both pictures confirm across the edge.
# The exact midpoint, drawn by the CPU, judges the source against the same
# source with one weight for all three colors. Four render sizes, both
# directions and a reversal, then drives drawn from a fixed seed.
# Accepts an optional path to the bridge script. Requires macOS with Metal.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src=${1:-"$here/../metal-bridge.sh"}
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
/usr/bin/python3 -IB - "$src" "$here/fg-motion.sh" "$d/wall.m" <<'PY'
from pathlib import Path
import re, sys
bridge, motion = (Path(p).read_text() for p in sys.argv[1:3])
def part(text, first, last):
    m = re.search(first + r'.*?' + last, text, re.S | re.M)
    assert m, first
    return m.group(0)
def change(text, *edits):
    for a, b in edits:
        assert text.count(a) == 1, (text.count(a), a)
        text = text.replace(a, b)
    return text
source = part(bridge, r'^static const char \*MVFG_SOURCE =', r'^    "[^\n]*";$')
# The control: every color follows the weight that green earns.
common = change(source,
    ('const float2 supported = min(diff.rb,20.0f)*saturate(4.0f*evidence);', 'const float2 supported = diff.rb;'),
    ('* float3(support.x,agree,support.y);', '* agree;'))
drive = part(motion, r'^// A drive drawn by the CPU', r'^static BOOL drive\(')
drive = change(drive[:drive.rindex('\n') + 1],
    # One painted picture serves all render sizes, so they are variables here.
    ('enum { DW = 1280, DH = 720, OW = 1920, OH = 1080, KEYW = 4*DW*DH + 4 + 64, ROADW',
     'static int DW, DH, GX, GY, TX, TY, KEYW;\nenum { OW = 1920, OH = 1080, ROADW'),
    ('enum { GX = (DW+7)/8, GY = (DH+7)/8, TX = (DW+63)/64, TY = (DH+63)/64 };', ''),
    ('static const int GROUPS[22][3]', 'const int GROUPS[22][3]'),
    ('(side > 0 ? 4 : 0)', '(side == (flip ? -1 : 1) ? 4 : 0)'),
    ('fabsf(X - side*2.6f) < 0.22f', 'fabsf(X - side*(2.6f + tilt*Y + drift*(at - 18.5f*STEP))) < radius'),
    ('c[0] = 0.16f; c[1] = 0.13f; c[2] = 0.11f; }', 'memcpy(c, post, sizeof post); }'),
    ('c[i] = line ? 0.1f : 0.62f - 0.06f*i;', 'c[i] = line ? seam[i] : wall[i];'),
    ('Z = d[2]*z + STEP, n = 1', 'Z = d[2]*z + stride, n = 1'))
drive, moved = re.subn(r'(?m)^( *)(move\[i\]\[0\] = own.*|const float .*move\[i\]\[0\] = own.*)$',
    r'\g<0>\n\1if (drift != 0 && !own && !memcmp(c, post, sizeof post)) move[i][0] -= copysignf(1, x)*drift*stride*0.5f*DW/(w*LENS);', drive)
assert moved == 1
Path(sys.argv[3]).write_text('''#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>
''' + '\n'.join(re.findall(r'^struct fg_k \{.*$|^#define FG_CUT_PCT .*$', bridge, re.M)) + '\n' +
source + '\n' + common.replace('MVFG_SOURCE', 'COMMON_SOURCE', 1) + '\n' +
part(motion, r'^static id<MTLTexture> texture\(', r'^\}') + '''
static int flip;
static float radius, tilt, drift, stride, post[3], wall[3], seam[3];
''' + drive + r'''
static const int WIDTHS[] = { 1280, 1152, 1024, 960 };
enum { SIZES = 4, DRIVES = 24 };
static void size_(int w) {
    DW = w; DH = w*9/16; KEYW = 4*DW*DH + 4 + 64;
    GX = (DW+7)/8; GY = (DH+7)/8; TX = (DW+63)/64; TY = (DH+63)/64;
}
static struct shot sized(id<MTLDevice> dev, const struct scene *s, float at, id<MTLTexture> picture) {
    struct shot o;
    float (*d)[1] = malloc(DW*DH*sizeof *d), (*m)[2] = malloc(DW*DH*sizeof *m);
    assert(d && m);
    measure(s, at, d, m);
    o.picture = picture;
    o.depth = texture(dev, DW, DH, MTLPixelFormatR32Float, d, 4);
    o.move = texture(dev, DW, DH, MTLPixelFormatRG32Float, m, 8);
    free(d); free(m);
    return o;
}
static uint32_t dice;
static float any(float a, float b) {
    dice = dice*1664525u + 1013904223u;
    return a + (b - a)*((mixed(dice) >> 8)/16777216.0f);
}
struct score { long common, now, lost, changed; };
// `path` holds four camera positions in steps. The last two make the picture that is judged.
static BOOL judge(id<MTLDevice> dev, struct maker makers[SIZES][2], const struct scene *s, const float *path, uint32_t flags, struct score *score) {
    id<MTLTexture> pictures[4];
    for (int i = 0; i < 4; ++i) {
        uint8_t *p = paint(s, path[i]*STEP);
        pictures[i] = texture(dev, OW, OH, MTLPixelFormatRGBA8Unorm, p, 4);
        free(p);
    }
    uint8_t *want = paint(s, 0.5f*(path[2] + path[3])*STEP);
    for (int z = 0; z < SIZES; ++z) @autoreleasepool {
        size_(WIDTHS[z]);
        uint8_t *out[2] = {0};
        for (int v = 0; v < 2; ++v) {
            struct maker *m = &makers[z][v];
            m->now = 0;
            for (int j = 0; j < 2; ++j) { m->prior[j] = nil; m->latest[j] = nil; memset(m->held[j].contents, 0, HELD*4); }
        }
        stride = (path[1] - path[0])*STEP;
        struct shot before = sized(dev, s, path[0]*STEP, pictures[0]);
        for (int i = 1; i < 4; ++i) {
            stride = (path[i] - path[i-1])*STEP;
            struct shot now = sized(dev, s, path[i]*STEP, pictures[i]);
            for (int v = 0; v < 2; ++v) {
                free(out[v]);
                if (!(out[v] = make(&makers[z][v], before, now, i == 3 ? flags : 513))) return NO;
            }
            before = now;
        }
        for (int i = 0; i < OW*OH*4; i += 4) {
            if (!memcmp(out[0] + i, out[1] + i, 4)) continue;
            int worst[2] = {0}, lost = 0;
            for (int c = 0; c < 3; ++c) {
                const int a = abs(out[0][i+c] - want[i+c]), b = abs(out[1][i+c] - want[i+c]);
                worst[0] = MAX(worst[0], a); worst[1] = MAX(worst[1], b);
                lost += b > a + 2;
            }
            ++score[z].changed; score[z].common += worst[0]; score[z].now += worst[1]; score[z].lost += lost;
        }
        free(out[0]); free(out[1]);
    }
    free(want);
    return YES;
}
int main(void) { @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    if (!queue) return 2;
    static struct maker makers[SIZES][2];
    const char *sources[2] = { COMMON_SOURCE, MVFG_SOURCE };
    size_(WIDTHS[0]);
    for (int v = 0; v < 2; ++v) { MVFG_SOURCE = sources[v]; if (!ready(&makers[0][v], dev, queue, YES)) return 2; }
    for (int z = 1; z < SIZES; ++z) {
        size_(WIDTHS[z]);
        for (int v = 0; v < 2; ++v) {
            makers[z][v] = makers[0][v];
            makers[z][v].keys = [dev newBufferWithLength:(KEYW + ROADW + GX*GY*8)*4 options:MTLResourceStorageModePrivate];
            for (int j = 0; j < 2; ++j) makers[z][v].held[j] = [dev newBufferWithLength:HELD*4 options:MTLResourceStorageModeShared];
        }
    }
    int fail = 0;
    static const float paths[3][4] = { {16,17,18,19}, {21,20,19,18}, {17,18,19,18} };
    static const char *ways[3] = { "forward", "backward", "reversal" };
    const float orange[3] = { 0.98f, 0.68f, 0.035f };
    // The post and wall that showed the loss at 960 x 540.
    for (int way = 0; way < 3; ++way) {
        struct score score[SIZES] = {{0}};
        for (flip = 0; flip < 2; ++flip) for (int phase = 0; phase < (way ? 1 : 4); ++phase) @autoreleasepool {
            const struct scene s = { {0.42f,0.4f,0.37f}, 100 + phase*0.0012f, 1, 2.1f, 6, 6, 0 };
            radius = 0.14f; tilt = 0.27f; drift = 0;
            for (int c = 0; c < 3; ++c) { post[c] = orange[c]; wall[c] = 0.62f - 0.06f*c; seam[c] = 0.1f; }
            if (!judge(dev, makers, &s, paths[way], 513, score)) return 2;
        }
        for (int z = 0; z < SIZES; ++z) {
            printf("tilted post, %s, %d wide: %ld pixels differ, error %ld with one weight, %ld now, %ld colors lost\n",
                   ways[way], WIDTHS[z], score[z].changed, score[z].common, score[z].now, score[z].lost);
            fail += score[z].lost != 0 || score[z].now*100 > score[z].common*101 + 400;
        }
    }
    // Thin poles, crossings and moving posts in any color.
    struct score all = {0}, off[SIZES] = {{0}};
    dice = 11;
    for (int n = 0; n < DRIVES; ++n) @autoreleasepool {
        const float kind = any(0, 1), way = any(0, 1);
        radius = kind < 0.25f ? any(0.002f, 0.012f) : kind < 0.6f ? any(0.012f, 0.08f) : any(0.08f, 0.3f);
        tilt = any(0, 1) < 0.3f ? 0 : any(-0.45f, 0.45f);
        drift = any(0, 1) < 0.6f ? 0 : any(-0.06f, 0.06f);
        flip = any(0, 1) < 0.5f;
        struct scene s = { {0.42f,0.4f,0.37f}, any(0, 700), any(0.35f, 1), any(1.3f, 2.5f), any(3.2f, 8), any(3.2f, 8), 0 };
        const BOOL plain = any(0, 1) < 0.4f;
        for (int c = 0; c < 3; ++c) {
            post[c] = any(0.02f, 0.99f); wall[c] = plain ? 0.62f - 0.06f*c : any(0.05f, 0.98f); seam[c] = plain ? 0.1f : any(0.02f, 0.98f);
        }
        struct score score[SIZES] = {{0}};
        if (!judge(dev, makers, &s, paths[way < 0.5f ? 0 : way < 0.8f ? 1 : 2], 513, score)) return 2;
        for (int z = 0; z < SIZES; ++z) { all.changed += score[z].changed; all.common += score[z].common; all.now += score[z].now; all.lost += score[z].lost; }
        // After a reset there is no earlier picture to confirm an edge.
        if (n < 2 && !judge(dev, makers, &s, paths[0], 513 | 1024, off)) return 2;
    }
    long reset = 0;
    for (int z = 0; z < SIZES; ++z) reset += off[z].changed;
    printf("%d drives: %ld pixels differ, error %ld with one weight, %ld now, %ld colors lost; %ld pixels differ after a reset\n",
           DRIVES, all.changed, all.common, all.now, all.lost, reset);
    fail += all.now*100 > all.common*101 || all.lost*25 > all.changed || reset != 0;
    printf("wall edge findings=%d\n", fail);
    return fail != 0;
} }
''')
PY
xcrun clang -O3 -fobjc-arc -framework Foundation -framework Metal "$d/wall.m" -o "$d/wall"
"$d/wall"
