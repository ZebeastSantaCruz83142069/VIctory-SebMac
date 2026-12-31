#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Drive so far that the road is remembered: only 34 m after a cut does light
# near the camera's own car count, and with it what was seen of the road before
# it came close. Half way between two pictures that car uncovers road which
# neither of them shows: it still hides it in the older one, and in the newer
# one it has left the picture. Paint on it has to be whole there, with no
# blotches of another color, and its own shadow has to stay as it was. Nor may
# the foot of a post by the roadside be taken for road, or road be painted over
# it. In one pass the road is brighter far away than close by, as light from
# the sky makes it: what the car hides for thirty pictures has to follow that,
# and nothing else. In the last two depth and motion are drawn up to half a
# pixel off, somewhere else in every picture, as the title draws them to help
# its upscaler: the pictures themselves are not, and the road has to fit those.
# The very last has posts as wide as a man: none of their color may be found on
# the road beside them.
# The exact midpoint, drawn by the CPU, is the judge.
# Accepts an optional path to the bridge script. Requires macOS with Metal.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src=${1:-"$here/../metal-bridge.sh"}
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
/usr/bin/python3 -IB - "$src" "$here/fg-motion.sh" "$d" <<'PY'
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
drive = part(motion, r'^// A drive drawn by the CPU', r'^static BOOL drive\(')
drive = change(drive[:drive.rindex('\n') + 1],
    ('DW = 1280, DH = 720', 'DW = WIDE, DH = WIDE*9/16'),
    ('#define STEP 2.6f', 'static float STEP;'),
    ('static void measure(const struct scene *s, float at,', '''// How far off the title draws a picture, in its own pixels: eighteen places, then the first again.
static void shift_of(float at, float j[2]) {
    const double n = (int)lroundf(at/STEP) % 18;
    j[0] = shifted ? 0.5 - fmod(0.5 + n*0.7548776662466927, 1) : 0;
    j[1] = shifted ? 0.5 - fmod(0.5 + n*0.5698402909980532, 1) : 0;
}
static void measure(const struct scene *s, float at,'''),
    ('const float x = (px + 0.5f - 0.5f*DW)/(0.5f*DW), y = ((float)py + 0.5f - 0.5f*DH)/(0.5f*DW); float c[3], z, d[3];',
     'float j[2]; shift_of(at, j); const float x = (px + 0.5f - j[0] - 0.5f*DW)/(0.5f*DW), y = ((float)py + 0.5f - j[1] - 0.5f*DH)/(0.5f*DW); float c[3], z, d[3];'),
    ('struct shot { id<MTLTexture> picture, depth, move; };', 'struct shot { id<MTLTexture> picture, depth, move; float shift[2]; };'),
    ('uint8_t *p = paint(s, at); measure(s, at, d, m);', 'uint8_t *p = paint(s, at); measure(s, at, d, m); shift_of(at, o.shift);'),
    # (A bridge that does not tell the shader about it is judged all the same.)
    ('id<MTLTexture> prev = m->prior[m->now];', ('memcpy(k.jitter_b, b.shift, sizeof k.jitter_b); ' if 'float jitter_b[2]' in bridge else '') + 'id<MTLTexture> prev = m->prior[m->now];'),
    ('c[0] = 0.45f; c[1] = 0.55f; c[2] = 0.75f; // sky', 'c[0] = 0.45f; c[1] = 0.55f; c[2] = 0.75f; kind = OTHER; // sky'),
    ('c[0] = 0.35f*w; c[1] = 0.5f*w;', 'kind = OTHER; c[0] = 0.35f*w; c[1] = 0.5f*w;'),
    ('const float g = Z < 60', 'kind = ROAD; const float g = Z < 60'),
    ('{ c[0] = 0.85f; c[1] = 0.6f; c[2] = 0.1f; }', '{ c[0] = 0.85f; c[1] = 0.6f; c[2] = 0.1f; kind = PAINT; }'),
    ('fmodf(W, 6) < 3) c[0] = c[1] = c[2] = 0.9f;', 'fmodf(W, 6) < 3) { c[0] = c[1] = c[2] = 0.9f; kind = PAINT; }'),
    ('if (fmodf(W, 7.3f) < 0.4f) for', 'if (fmodf(W, 7.3f) < 0.4f) kind = BAND; if (fmodf(W, 7.3f) < 0.4f) for'),
    ('const float under = s->bridge', 'if (dark > 0) kind = SHADOW; const float under = s->bridge'),
    ('for (int i = 0; i < 3; ++i) c[i] = line ? 0.1f : 0.62f - 0.06f*i;', 'kind = OTHER; for (int i = 0; i < 3; ++i) c[i] = line ? 0.1f : 0.62f - 0.06f*i;'),
    ('{ best = t; c[0] = 0.16f; c[1] = 0.13f; c[2] = 0.11f; }', '{ best = t; kind = POST; memcpy(c, post, sizeof post); }'),
    ('fabsf(X - side*2.6f) < 0.22f', 'fabsf(X - side*2.6f) < radius'),
    ('for (int i = 0; i < 3; ++i) c[i] = s->road[i]*g;', 'for (int i = 0; i < 3; ++i) c[i] = s->road[i]*g*(1 + sheen*fminf(Z/40, 1));'),
    # (The same posts in every picture of a drive: with a fixed number of them a new one appears 48 m ahead between two.)
    ('for (int n = 0; n < 6; ++n) {', 'for (int n = 0; n < 9 && 8.0f*(floorf((at + s->from + (side > 0 ? 4 : 0))/8.0f) + n + 1) < s->from + LAST*STEP + 46; ++n) {'))
Path(sys.argv[3], 'behind.m').write_text('''#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>
''' + '\n'.join(re.findall(r'^struct fg_k \{.*$|^#define FG_CUT_PCT .*$', bridge, re.M)) + '\n' +
part(bridge, r'^static const char \*MVFG_SOURCE =', r'^    "[^\n]*";$') + '\n' +
part(motion, r'^static id<MTLTexture> texture\(', r'^\}') + '''
enum { OTHER, ROAD, PAINT, BAND, SHADOW, POST, KINDS };
enum { LAST = 19 }; // (the number of the picture after the one that is judged)
static __thread int kind;
static float radius, sheen, post[3];
static int shifted;
''' + drive + r'''
static uint32_t dice;
static float any(float a, float b) {
    dice = dice*1664525u + 1013904223u;
    return a + (b - a)*((mixed(dice) >> 8)/16777216.0f);
}
// Whether a camera `by` metres further along sees the point that the midpoint shows at (x, y), z metres away.
static BOOL seen(const struct scene *s, float mid, float x, float y, float z, float by) {
    float d[3], c[3], other;
    ray(x, y, d);
    const float Y = d[1]*z, Z = d[2]*z - by, n = 1 + DOWN*DOWN, w = (Z + DOWN*Y)/n, v = (Y - DOWN*Z)/n;
    if (w < 0.05f) return NO;
    const float px = d[0]*z/(w*LENS), py = v/(w*LENS);
    if (fabsf(px) > 1 || fabsf(py) > (float)OH/OW || look(s, mid + by, px, py, c, &other)) return NO;
    return fabsf(other - w) < 0.02f*w + 0.02f;
}
int main(int argc, char **argv) { @autoreleasepool {
    if (argc != 11) return 2;
    STEP = strtof(argv[1], NULL);
    sheen = strtof(argv[2], NULL);
    const int warm = atoi(argv[3]), drives = atoi(argv[4]);
    dice = (uint32_t)atoi(argv[5]);
    shifted = atoi(argv[6]);
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    struct maker m = {0};
    if (!queue || !ready(&m, dev, queue, YES)) return 2;
    static long wrong[KINDS], hidden, all;
    long pixels = 0;
    for (int n = 0; n < drives; ++n) @autoreleasepool {
        radius = any(0, 1) < 0.3f ? any(0.02f, 0.06f) : any(0.1f, 0.3f);
        const BOOL dark = any(0, 1) < 0.5f;
        for (int j = 0; j < 3; ++j) post[j] = dark ? any(0.05f, 0.2f) : any(0.3f, 0.95f);
        const float g = any(0.18f, 0.5f);
        const struct scene s = { {g, g*0.97f, g*0.93f}, any(0, 700), any(0.4f, 1), any(1.8f, 2.6f), any(3.4f, 9),
                                 any(0, 1) < 0.5f ? any(3.4f, 9) : 0, 0, any(0, 1) < 0.3f ? any(40, 60) + any(0, 700) : 0 };
        m.now = 0;
        for (int j = 0; j < 2; ++j) { m.prior[j] = nil; m.latest[j] = nil; memset(m.held[j].contents, 0, HELD*4); }
        struct shot before = take(dev, &s, (LAST - warm)*STEP);
        uint8_t *out = NULL;
        for (int k = LAST - warm + 1; k <= LAST; ++k) @autoreleasepool {
            struct shot now = take(dev, &s, k*STEP);
            free(out);
            if (!(out = make(&m, before, now, 513))) return 2;
            before = now;
        }
        const float mid = (LAST - 0.5f)*STEP;
        uint8_t *want = paint(&s, mid);
        NSObject *gate = [NSObject new];
        dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^(size_t row) {
            long bad[KINDS] = {0}, sum = 0, unseen = 0;
            for (int px = 0; px < OW; ++px) {
                const int i = 4*((int)row*OW + px);
                int e = 0;
                for (int j = 0; j < 3; ++j) e = MAX(e, abs(out[i+j] - want[i+j]));
                sum += e;
                if (e <= 12) continue;
                float c[3], z;
                const float x = (px + 0.5f - 0.5f*OW)/(0.5f*OW), y = ((float)row + 0.5f - 0.5f*OH)/(0.5f*OW);
                const int own = look(&s, mid, x, y, c, &z), what = kind;
                if (own || what == OTHER) continue;
                BOOL edge = NO;
                for (int k = 0; k < 9 && !edge; ++k) {
                    float t;
                    look(&s, mid, (px + (k%3 + 0.5f)/3 - 0.5f*OW)/(0.5f*OW), ((float)row + (k/3 + 0.5f)/3 - 0.5f*OH)/(0.5f*OW), c, &t);
                    edge = kind != what;
                }
                if (edge) continue;
                const BOOL shown = seen(&s, mid, x, y, z, -0.5f*STEP) || seen(&s, mid, x, y, z, 0.5f*STEP);
                if (what != POST || shown) ++bad[what]; // (what neither shows of a post is nowhere to be had)
                unseen += what != POST && !shown && px > 0.36f*OW && px < 0.64f*OW && row > 0.8f*OH;
            }
            @synchronized (gate) { for (int j = 0; j < KINDS; ++j) wrong[j] += bad[j]; hidden += unseen; all += sum; }
        });
        pixels += OW*OH;
        free(want); free(out);
    }
    const long road = (wrong[ROAD] + wrong[PAINT] + wrong[BAND])/drives, shadow = wrong[SHADOW]/drives, posts = wrong[POST]/drives;
    hidden /= drives;
    const int fail = (road > atol(argv[7])) + (hidden > atol(argv[8])) + (shadow > atol(argv[9])) + (posts > atol(argv[10]));
    printf("%d wide, %.1f m a picture%s%s, %d drives: wrong pixels a picture: %ld on the road and its paint, %ld that neither picture shows, "
           "%ld in the car's shadow, %ld on posts, mean error %.3f, findings %d\n",
           DW, STEP, sheen > 0 ? ", brighter far away" : "", shifted ? ", depth up to half a pixel off" : "", drives, road, hidden, shadow, posts, (double)all/pixels, fail);
    return fail != 0;
} }
''')
PY
# Render width, meters a picture, how much brighter the road is 40 m away, pictures before the one that counts, drives and
# where their dice begin, and 1 where depth and motion are off as the title's are. Then the most wrong pixels a picture may
# have: on the road and its paint, behind the car where neither picture shows it, in the shadow of the car, and on posts.
for width in 1280 960
do
    xcrun clang -O3 -fobjc-arc -framework Foundation -framework Metal -DWIDE="$width" "$d/behind.m" -o "$d/behind-$width"
done
result=0
while read -r width pass
do
    # shellcheck disable=SC2086 # (ten numbers)
    "$d/behind-$width" $pass || result=1
done <<'PASSES'
1280 2.6 0 18 4 5 0 8800 900 5200 2250
1280 1.3 0 32 2 15 0 4100 50 1700 1200
1280 1.3 0 32 2 13 0 1100 50 800 1150
960 1.3 0.5 32 1 12 0 15500 50 1600 3700
960 2.0 0 35 2 64 1 7000 50 2900 2400
1280 2.6 0 27 1 101 1 12000 1300 2300 950
PASSES
[ "$result" = 0 ] || { echo "the road behind the car is not whole"; exit 1; }
echo "the road behind the car is whole"
