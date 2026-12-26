#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Generated frames around the camera's own car, as a drive at night shows them. Requires macOS with Metal; no game.
# Usage: sh tools/macos/tests/fg-night.sh
set -eu
here=$(dirname "$0")
src="$here/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
head_() {
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdlib.h>
OBJC
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src"
    sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$here/fg-motion.sh"
}
# Road that something nearer hid in the older frame gets the newer frame's own picture of its place only if that was the
# camera's own car, which stands still on the screen (hold_at). What has no motion vector is not known to.
{
    head_
    cat <<'OBJC'
static const char *PROBE =
"\nkernel void hold_probe(uint i [[thread_position_in_grid]], constant K &k [[buffer(0)]], constant uint *none [[buffer(2)]],\n"
"    device uint *held [[buffer(4)]], constant float4 *at [[buffer(5)]], T frame [[texture(0)]], T depthA [[texture(4)]], T mvA [[texture(5)]])\n"
"{ float3 o; const float2 c = at[i].xy + 0.5f; held[i] = hold_at(k, int2(at[i].xy), none, none, frame, frame, depthA, mvA, true, c, c + float2(0.0f, at[i].w), at[i].z, at[i].w, float2(0.0f), o) ? 1u : 0u; }\n";
enum { N = 128, HELD = 1024 + 768*480 + 240*81*7 };
int main(void) { @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice(); id<MTLCommandQueue> queue = [dev newCommandQueue]; NSError *err = nil;
    MTLCompileOptions *opts = [MTLCompileOptions new];
    opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT), @"CUT_LOG_FG": @0, @"RIM_FG": @1, @"EDGE_FG": @1, @"CAMERA_FG": @1, @"PLANE_FG": @1,
                                @"LIGHT_FG": @1, @"SLOPE_FG": @1, @"ROAD_FG": @1, @"LEFT_FG": @1, @"HALO_FG": @1, @"DETAIL_FG": @1, @"SHADE_FG": @1};
    id<MTLLibrary> lib = [dev newLibraryWithSource:[[NSString stringWithUTF8String:MVFG_SOURCE] stringByAppendingString:[NSString stringWithUTF8String:PROBE]] options:opts error:&err];
    if (!lib) { NSLog(@"%@", err); return 1; }
    id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"hold_probe"] error:&err]; assert(pipe);
    id<MTLBuffer> none = [dev newBufferWithLength:HELD*4 options:MTLResourceStorageModeShared]; memset(none.contents, 0, HELD*4);
    static const struct { const char *what; float x, y; int hold; uint32_t flags; } cases[] = {
        {"measured, stands still", 0, 0, 1, 0}, {"measured, nearly still", 1.5f, -1, 1, 0}, {"measured, runs with the road", 0, 36, 0, 0}, {"measured, crosses", -28, 4, 0, 0},
        {"no vector (not a number)", NAN, NAN, 0, 0}, {"no vector (infinite)", INFINITY, 0, 0, 0}, {"no vector (65504)", 65504, 65504, 0, 0}, {"no vector (one half of it)", 0, -6000, 0, 0},
        {"the first pair after a reset", 0, 0, 0, 1024} };
    int bad = 0, all = 0;
    for (unsigned i = 0; i < sizeof cases/sizeof *cases; ++i) for (int scale = 2; scale <= 4; ++scale) @autoreleasepool { // rendered at 1, 1/1.5 and 1/2 of the output
        const int R = N*2/scale; float (*d)[1] = malloc(R*R*sizeof *d), (*m)[2] = malloc(R*R*sizeof *m); assert(d && m);
        for (int j = 0; j < R*R; ++j) {
            const BOOL hider = j%R > R/4 && j%R < R*3/4 && j/R > R/4 && j/R < R*3/4;
            d[j][0] = hider ? 0.03f : 0.02f; m[j][0] = hider ? cases[i].x : 0; m[j][1] = hider ? cases[i].y : 36;
        }
        uint8_t *px = calloc(N*N, 4); assert(px);
        id<MTLTexture> depth = texture(dev, R, R, MTLPixelFormatR32Float, d, 4), move = texture(dev, R, R, MTLPixelFormatRG32Float, m, 8), frame = texture(dev, N, N, MTLPixelFormatRGBA8Unorm, px, 4);
        free(d); free(m); free(px);
        const struct fg_k k = { .rsz={R,R}, .rsz_a={R,R}, .osz={N,N}, .vscale={1,1}, .vscale_a={1,1}, .t=0.5f, .flags=1|512|cases[i].flags, .nearp=0.1f, .farp=10000 };
        static const float at[4][4] = { {60,60,0.02f,36}, {70,50,0.02f,36}, {50,70,0.02f,36}, {64,64,0.02f,36} };
        id<MTLBuffer> held = [dev newBufferWithLength:16 options:MTLResourceStorageModeShared];
        id<MTLCommandBuffer> cb = [queue commandBuffer]; id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        [c setComputePipelineState:pipe]; [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:none offset:0 atIndex:2]; [c setBuffer:held offset:0 atIndex:4]; [c setBytes:at length:sizeof at atIndex:5];
        [c setTexture:frame atIndex:0]; [c setTexture:depth atIndex:4]; [c setTexture:move atIndex:5];
        [c dispatchThreads:MTLSizeMake(4,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)]; [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return 1; }
        const uint32_t *h = held.contents; int wrong = 0;
        for (int j = 0; j < 4; ++j) wrong += h[j] != (uint32_t)cases[i].hold;
        if (wrong) printf("%s, output %.1f times the render size: %d of 4 places %s\n", cases[i].what, scale/2.0, wrong, cases[i].hold ? "not held" : "held as if the camera's car had hidden them");
        all += 4; bad += wrong;
    }
    printf("what hid the road: %d of %d right\n", all - bad, all);
    return bad != 0;
} }
OBJC
} > "$tmp/hold.m"
xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/hold.m" -o "$tmp/hold"
"$tmp/hold"
# The drive of fg-motion.sh in light that stands still on the screen, as the car drives in it at night: a generated frame has
# to show the road brighter where it has come into the light. Without VICTORY_FRAMEGEN_LAMP=1 and with it, against the frame
# drawn for that very moment. What lies on the road, or changes all at once, must come out as before.
drive_() {
    head_
    sed -n '/^\/\/ A drive drawn by the CPU/,/^static BOOL drive(/p' "$here/fg-motion.sh" | sed '$d' | sed "$1"
    cat <<'OBJC'
enum { FRAMES = 23, SCORES = 5 };
static float ease(float a, float b, float x) { const float t = fminf(fmaxf((x-a)/(b-a),0),1); return t*t*(3-2*t); }
// What is on the screen (x, y in pixels), and what is on the road (X to the side, W along it, in metres).
static float on_screen(int l, float x, float y) {
    const float dim = 0.18f;
    if (l == 1) return dim + (1-dim)*ease(898, 902, y);
    if (l == 2) return dim + (1-dim)*ease(860, 940, y);
    if (l == 3) { const float u = (x-960)/560, v = (y-900)/260; return dim + (1-dim)*(1-ease(0.98f, 1.02f, sqrtf(u*u+v*v))); }
    if (l == 4) return dim + (1-dim)*(1-ease(818, 822, y));
    if (l == 5) return dim + (1-dim)*ease(598, 602, x);
    return 1;
}
static float on_road(int l, float X, float W) {
    if (l == 6) { const float u = X/2.6f, v = (fmodf(W, 26) - 13)/5; return 0.18f + 0.82f*expf(-(u*u+v*v)*1.2f); }
    if (l == 7) return fmodf(W, 13) < 5 && fmodf(W, 1.0f) < 0.5f && fabsf(X) < 2 ? 2.0f : 1;
    return l == 8 && fmodf(W, STEP) < 0.5f*STEP ? 0.45f : 1;
}
static float light(int l, const struct scene *s, float at, int px, int py) {
    if (l < 6) return on_screen(l, px+0.5f, py+0.5f);
    if (l == 9) return fmodf(at/STEP, 3) < 0.9f ? 1.0f : 0.6f;
    const float x = (px+0.5f-0.5f*OW)/(0.5f*OW), y = (py+0.5f-0.5f*OH)/(0.5f*OW); float c[3], z, d[3];
    if (look(s, at, x, y, c, &z)) return 1;
    ray(x, y, d); const float t = d[1] > 1e-3f ? s->high/d[1] : 1e9f;
    return fabsf(z - t) < 1e-3f*t && t < 60 ? on_road(l, d[0]*t, d[2]*t + at + s->from) : l == 6 ? 0.18f : 1;
}
static uint8_t *lit(const uint8_t *p, int l, const struct scene *s, float at) {
    uint8_t *o = malloc(OW*OH*4); assert(o);
    dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^(size_t y) { for (int x = 0; x < OW; ++x) { const float v = light(l, s, at, x, (int)y);
        for (int j = 0; j < 3; ++j) o[(y*OW+x)*4+j] = (uint8_t)fminf(p[(y*OW+x)*4+j]*v + 0.5f, 255); o[(y*OW+x)*4+3] = 255; } });
    return o;
}
int main(void) { @autoreleasepool {
    // most: how far off it may be beside the car, behind it and along the light's edge; or 0: no farther than before, but for "more".
    static const struct { const char *what; float most[3], more; } cases[] = {
        {"day", {0}, 0.3f}, {"out of the dark into light", {10,20,10}, 0}, {"the same, softer", {10,20,8}, 0}, {"a round pool of light", {6,14,12}, 0},
        {"out of the light into the dark", {0}, 0.3f}, {"half the road in the dark", {0}, 0.3f}, {"street lamps", {0}, 0.3f}, {"a crossing's bars", {0}, 0.3f},
        // (Bands as far apart as a step look the same in every frame: nobody could tell them from a light that stands still. Wrong before as well.)
        {"bands a step apart", {0}, 4}, {"flashes", {0}, 0.3f} };
    enum { CASES = sizeof cases/sizeof *cases };
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice(); id<MTLCommandQueue> queue = [dev newCommandQueue];
    static const struct scene plain = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 0 };
    uint8_t *pic[FRAMES], *want[FRAMES]; float (*depth[FRAMES])[1], (*move[FRAMES])[2]; int bad = 0;
    for (int n = 0; n < FRAMES; ++n) {
        pic[n] = paint(&plain, n*STEP); want[n] = n >= FRAMES-1-SCORES && n < FRAMES-1 ? paint(&plain, (n+0.5f)*STEP) : NULL;
        depth[n] = malloc(DW*DH*4); move[n] = malloc(DW*DH*8); assert(depth[n] && move[n]); measure(&plain, n*STEP, depth[n], move[n]);
    }
    printf("%d x %d to %d x %d, mean levels off beside the car, behind it, along the light's edge: without and with the lamp's light\n", DW, DH, OW, OH);
    for (int l = 0; l < CASES; ++l) {
        double off[2][3] = {{0}};
        for (int on = 0; on < 2; ++on) @autoreleasepool {
            struct maker m = {0}; lamp = on; if (!ready(&m, dev, queue, YES)) return 1;
            struct shot prior = {0};
            for (int n = 0; n < FRAMES; ++n) @autoreleasepool {
                uint8_t *p = lit(pic[n], l, &plain, n*STEP);
                const struct shot now = { texture(dev, OW, OH, MTLPixelFormatRGBA8Unorm, p, 4), texture(dev, DW, DH, MTLPixelFormatR32Float, depth[n], 4), texture(dev, DW, DH, MTLPixelFormatRG32Float, move[n], 8) };
                free(p);
                if (n) {
                    uint8_t *q = make(&m, prior, now, 513); if (!q) return 1;
                    if (want[n-1]) {
                        uint8_t *w = lit(want[n-1], l == 9 ? 0 : l, &plain, (n-0.5f)*STEP);
                        off[on][0] += (off_by(q, w, 480, 800, 720, 1075, NULL) + off_by(q, w, 1200, 800, 1440, 1075, NULL))/2/SCORES;
                        off[on][1] += off_by(q, w, 768, 885, 1152, 1075, NULL)/SCORES;
                        if (l > 0 && l < 6) off[on][2] += off_by(q, w, 300, 700, 1620, 1075, ^BOOL(int x, int y) {
                            return fabsf(on_screen(l,x+8.5f,y+0.5f)-on_screen(l,x-7.5f,y+0.5f)) > 0.2f || fabsf(on_screen(l,x+0.5f,y+8.5f)-on_screen(l,x+0.5f,y-7.5f)) > 0.2f; })/SCORES;
                        free(w);
                    }
                    free(q);
                }
                prior = now;
            }
        }
        BOOL ok = YES;
        for (int i = 0; i < 3; ++i) ok &= cases[l].most[0] > 0 ? off[1][i] <= cases[l].most[i] : off[1][i] <= off[0][i] + cases[l].more;
        printf("  %-32s %5.1f %5.1f %5.1f   %5.1f %5.1f %5.1f   %s\n", cases[l].what, off[0][0], off[0][1], off[0][2], off[1][0], off[1][1], off[1][2], ok ? "ok" : "WRONG");
        bad += !ok;
    }
    return bad != 0;
} }
OBJC
}
drive_ 's/^//' > "$tmp/night-15.m"
drive_ 's/DW = 1280, DH = 720/DW = 960, DH = 540/' > "$tmp/night-20.m"
grep -q 'DW = 960, DH = 540' "$tmp/night-20.m"
for n in 15 20; do
    xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/night-$n.m" -o "$tmp/night-$n"
done
"$tmp/night-15" > "$tmp/15.txt" 2>&1 & a=$!
"$tmp/night-20" > "$tmp/20.txt" 2>&1 & b=$!
ok=0
wait "$a" || ok=1
wait "$b" || ok=1
cat "$tmp/15.txt" "$tmp/20.txt"
[ "$ok" = 0 ] || exit 1
echo 'FG night checks passed'
