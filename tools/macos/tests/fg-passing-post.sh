#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Drive past posts beside the road. Half way between two pictures a near post
# stands where both of them show bare road. The generated picture must show the
# post there, not the road: neither the rules that keep the shadow of the
# camera's own car still nor the road's own passes may paint over it. Nor may
# anything of a post stay behind where it has gone by: in a last pass the posts
# have a color that nothing else has, and what is left of it is counted.
# The exact midpoint, drawn by the CPU, is the judge. Only places that one of
# the two pictures shows count. The shadow has to stay as steady as it was.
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
    ('c[0] = 0.45f; c[1] = 0.55f; c[2] = 0.75f; // sky', 'c[0] = 0.45f; c[1] = 0.55f; c[2] = 0.75f; kind = OTHER; // sky'),
    ('c[0] = 0.35f*w; c[1] = 0.5f*w;', 'kind = OTHER; c[0] = 0.35f*w; c[1] = 0.5f*w;'),
    ('const float g = Z < 60', 'kind = OTHER; const float g = Z < 60'),
    ('const float under = s->bridge', 'if (dark > 0) kind = SHADOW; const float under = s->bridge'),
    ('for (int i = 0; i < 3; ++i) c[i] = line ? 0.1f : 0.62f - 0.06f*i;', 'kind = OTHER; for (int i = 0; i < 3; ++i) c[i] = line ? 0.1f : 0.62f - 0.06f*i;'),
    ('{ best = t; c[0] = 0.16f; c[1] = 0.13f; c[2] = 0.11f; }', '{ best = t; kind = POST; memcpy(c, post, sizeof post); }'),
    ('fabsf(X - side*2.6f) < 0.22f', 'fabsf(X - side*2.6f) < radius'),
    # (The same posts in every picture of a drive: with a fixed number of them a new one appears 48 m ahead between two.)
    ('for (int n = 0; n < 6; ++n) {', 'for (int n = 0; n < 9 && 8.0f*(floorf((at + s->from + (side > 0 ? 4 : 0))/8.0f) + n + 1) < s->from + 19*STEP + 46; ++n) {'))
Path(sys.argv[3], 'post.m').write_text('''#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>
''' + '\n'.join(re.findall(r'^struct fg_k \{.*$|^#define FG_CUT_PCT .*$', bridge, re.M)) + '\n' +
part(bridge, r'^static const char \*MVFG_SOURCE =', r'^    "[^\n]*";$') + '\n' +
part(motion, r'^static id<MTLTexture> texture\(', r'^\}') + '''
enum { OTHER, POST, SHADOW, KINDS };
static __thread int kind;
static float radius, post[3];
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
int main(void) { @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    struct maker m = {0};
    if (!queue || !ready(&m, dev, queue, YES)) return 2;
    int fail = 0;
    static const float steps[3] = { 2.6f, 1.3f, 2.6f };
    for (int pass = 0; pass < 3; ++pass) {
        const int speed = pass == 1, marked = pass == 2;
        static long wrong[KINDS], all, traces;
        long pixels = 0;
        memset(wrong, 0, sizeof wrong);
        all = traces = 0;
        STEP = steps[pass];
        dice = speed ? 9 : 5;
        for (int n = 0; n < DRIVES; ++n) @autoreleasepool {
            radius = any(0, 1) < 0.3f ? any(0.02f, 0.06f) : any(0.1f, 0.3f);
            const BOOL dark = any(0, 1) < 0.5f;
            for (int j = 0; j < 3; ++j) post[j] = dark ? any(0.05f, 0.2f) : any(0.3f, 0.95f);
            if (marked) { post[0] = 0.80f; post[1] = 0.10f; post[2] = 0.75f; }
            const float g = any(0.18f, 0.5f);
            // (A lower camera would have road in front of its own car.)
            const struct scene s = { {g, g*0.97f, g*0.93f}, any(0, 700), any(0.4f, 1), any(1.8f, 2.6f), any(3.4f, 9),
                                     any(0, 1) < 0.5f ? any(3.4f, 9) : 0, 0, any(0, 1) < 0.3f ? any(40, 60) + any(0, 700) : 0 };
            m.now = 0;
            for (int j = 0; j < 2; ++j) { m.prior[j] = nil; m.latest[j] = nil; memset(m.held[j].contents, 0, HELD*4); }
            struct shot before = take(dev, &s, 16*STEP);
            uint8_t *out = NULL;
            for (int k = 17; k < 20; ++k) @autoreleasepool {
                struct shot now = take(dev, &s, k*STEP);
                free(out);
                if (!(out = make(&m, before, now, 513))) return 2;
                before = now;
            }
            const float mid = 18.5f*STEP;
            uint8_t *want = paint(&s, mid);
            NSObject *gate = [NSObject new];
            dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^(size_t row) {
                long bad[KINDS] = {0}, sum = 0, left = 0;
                for (int px = 0; px < OW; ++px) {
                    const int i = 4*((int)row*OW + px);
                    int e = 0;
                    for (int j = 0; j < 3; ++j) e = MAX(e, abs(out[i+j] - want[i+j]));
                    sum += e;
                    if (e <= 12) continue;
                    float c[3], z;
                    const float x = (px + 0.5f - 0.5f*OW)/(0.5f*OW), y = ((float)row + 0.5f - 0.5f*OH)/(0.5f*OW);
                    const int own = look(&s, mid, x, y, c, &z), what = kind;
                    if (marked) {
                        const int tint = MIN(out[i], out[i+2]) - out[i+1], right = MIN(want[i], want[i+2]) - want[i+1];
                        if (what == POST || tint <= 10 || tint - right <= 16) continue;
                        BOOL beside = NO; // (two pixels from a post is its edge)
                        for (int k = 0; k < 8 && !beside; ++k) {
                            static const int AT[8][2] = { {2,0}, {-2,0}, {0,2}, {0,-2}, {1,1}, {-1,1}, {1,-1}, {-1,-1} };
                            float t;
                            look(&s, mid, x + AT[k][0]/(0.5f*OW), y + AT[k][1]/(0.5f*OW), c, &t);
                            beside = kind == POST;
                        }
                        left += !beside;
                        continue;
                    }
                    if (own || what == OTHER) continue;
                    BOOL edge = NO;
                    for (int k = 0; k < 9 && !edge; ++k) {
                        float t;
                        look(&s, mid, (px + (k%3 + 0.5f)/3 - 0.5f*OW)/(0.5f*OW), ((float)row + (k/3 + 0.5f)/3 - 0.5f*OH)/(0.5f*OW), c, &t);
                        edge = kind != what;
                    }
                    if (!edge && (what == SHADOW || seen(&s, mid, x, y, z, -0.5f*STEP) || seen(&s, mid, x, y, z, 0.5f*STEP))) ++bad[what];
                }
                @synchronized (gate) { for (int j = 0; j < KINDS; ++j) wrong[j] += bad[j]; all += sum; traces += left; }
            });
            pixels += OW*OH;
            free(want); free(out);
        }
        const double mean = (double)all/pixels;
        if (marked) {
            printf("%d wide, %.1f m a picture: %ld pixels with traces of a post beside it (each of %d pictures), mean error %.3f\n",
                   DW, STEP, traces/DRIVES, DRIVES, mean);
            fail += traces > TRACES*DRIVES;
            continue;
        }
        printf("%d wide, %.1f m a picture: %ld wrong pixels on posts, %ld in the car's shadow (each of %d pictures), mean error %.3f\n",
               DW, STEP, wrong[POST]/DRIVES, wrong[SHADOW]/DRIVES, DRIVES, mean);
        // Without the rule that the nearer thing stays in front it was 7,400 to 12,300 on the posts, and the traces were 7,200.
        fail += wrong[POST] > (speed ? 2500 : 3700)*DRIVES;
        fail += wrong[SHADOW] > (speed ? SHADOW_SLOW : SHADOW_FAST)*DRIVES;
    }
    printf("passing post findings=%d\n", fail);
    return fail != 0;
} }
''')
PY
# Render width, then the most wrong pixels a picture may have in the shadow at each speed, and of a post beside it.
result=0
for size in "1280 4700 3060 750" "960 4430 3570 750"
do
    set -- $size
    xcrun clang -O3 -fobjc-arc -framework Foundation -framework Metal \
        -DWIDE="$1" -DDRIVES=6 -DSHADOW_FAST="$2" -DSHADOW_SLOW="$3" -DTRACES="$4" "$d/post.m" -o "$d/post-$1"
    "$d/post-$1" || result=1
done
exit "$result"
