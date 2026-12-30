#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# The title's own pictures of a drive, through the bridge and MetalFX (K_UPSCALE): what is left of a car, its shadow and its
# lamps' light on the road they have passed, and whether the lamps are as bright in every picture. The drive is that of
# fg-seat.sh; each frame is drawn at 1280 x 720, one sample a pixel, shifted as the title shifts it, with depth and motion as
# the title gives them, and compared with the same moment drawn at 1920 x 1080, four samples a pixel.
# Usage: sh tools/macos/tests/upscale-trail.sh [--bridge FILE] [--drive 0..6] [--view seat|chase] [--set NAME=VALUE]... [--out FOLDER] [--measure]
# --set: a switch for the second run ("with"); without one it is VICTORY_METALFX_REACTIVE=1. The first run ("without") has it off.
# TRAIL_JITTER=-1,-1 tells the upscaler the opposite shift; TRAIL_ALONE=1 gives it no history; TRAIL_BLINK=0.7 dims the lamps in every other frame; TRAIL_LIGHT=0.02 a darker scene; TRAIL_NOISE=0.2 grain that
# changes from frame to frame, by that share of the light, as the title's half-drawn shades leave it; TRAIL_SHARP=0.6 the strength of the sharpening (0.4 without it).
# Requires macOS with Metal and MetalFX; no game. --out: pictures of the last frame as PPM. Drawings, nothing of a game.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src="$here/../metal-bridge.sh"
drives='1 5 6'
view=chase
sets=
out=
judge=1
usage() { echo 'usage: sh upscale-trail.sh [--bridge FILE] [--drive 0..6] [--view seat|chase] [--set NAME=VALUE]... [--out FOLDER] [--measure]' >&2; exit 2; }
while [ "$#" -gt 0 ]; do
    case "$1" in --measure) judge=0; shift; continue ;; esac
    [ "$#" -ge 2 ] || usage
    case "$1" in
        --bridge) [ -f "$2" ] || usage; src=$2 ;;
        --drive) case "$2" in [0-6]) drives=$2 ;; *) usage ;; esac ;;
        --view) case "$2" in seat|chase) view=$2 ;; *) usage ;; esac ;;
        --set) case "$2" in VICTORY_*=*|TRAIL_*=*) sets="$sets $2" ;; *) usage ;; esac ;;
        --out) [ -d "$2" ] || usage; out=$2 ;;
        *) usage ;;
    esac
    shift 2
done
[ -n "$sets" ] || sets='VICTORY_METALFX_REACTIVE=1'
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# 1. The scene, on its own: the bridge has names of its own.
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>
OBJC
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$here/../metal-bridge.sh"
    sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$here/fg-motion.sh"
    sed -n '/^\/\/ A drive drawn by the CPU/,/^static BOOL drive(/p' "$here/fg-motion.sh" | sed '$d'
    sed -n '/^#define SL 0.7f/,/^static BOOL run(/p' "$here/fg-seat.sh" | sed '$d'
    cat <<'OBJC'
int trail_frames(int d) { return drives[d].frames; }
const char *trail_name(int d) { return drives[d].what; }
// Light as the title has it before its upscaler: linear, a lamp many times brighter than white.
static float lamps_ = 1; // TRAIL_BLINK: how bright this frame's lamps are, of what they are
static void linear(const struct moment *m, const struct eye *e, float x, float y, struct hit *h, float c[3]) {
    *h = seen(m, e, x, y);
    const BOOL inside = h->id == CABIN || h->id == WHEEL, lamp = !inside && h->c[0] > 0.94f && (h->id >= OWN || (h->id == STANDS && h->c[1] < 0.95f)) && (h->c[1] < 0.08f || h->c[2] > 0.65f) && m->night;
    if ((m->extra & GLOW) && !inside && !lamp) glow(m, e, x, y, h->c);
    for (int j = 0; j < 3; ++j) c[j] = powf(fmaxf(h->c[j], 0), 2.2f)*(lamp ? 14*lamps_ : 1);
}
// One sample a pixel, the picture moved by `j` (pixels, right and down). color: 4 half floats, move: 2.
void trail_input(int d, int n, int seat, const float j[2], float light, __fp16 *color, float *depth, __fp16 *move) {
    const struct moment b = moment_of(d, n, seat), a = moment_of(d, n-1, seat); const struct eye eb = eye_of(&b), ea = eye_of(&a); const float jx = j[0], jy = j[1]; const char *dim = getenv("TRAIL_BLINK"); lamps_ = dim && n&1 ? atof(dim) : 1; const char *grain = getenv("TRAIL_NOISE"); const float noise = grain ? atof(grain) : 0;
    dispatch_apply(DH, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^(size_t py) { for (int px = 0; px < DW; ++px) {
        const float x = (px + 0.5f - jx - 0.5f*DW)/(0.5f*DW), y = ((float)py + 0.5f - jy - 0.5f*DH)/(0.5f*DW); struct hit h; float c[3], to[2]; const size_t i = py*DW + px;
        linear(&b, &eb, x, y, &h, c); const BOOL known = came_from(&b, &a, &eb, &ea, &h, x, y, to);
        if (noise > 0 && h.id != CABIN && h.id != WHEEL) { uint32_t g = (uint32_t)(px*73856093u ^ (uint32_t)py*19349663u ^ (uint32_t)n*83492791u); g ^= g >> 13; g *= 0x5bd1e995u; g ^= g >> 15; const float up = 1 + noise*((g & 65535)/32767.5f - 1); for (int k = 0; k < 3; ++k) c[k] *= up; }
        for (int k = 0; k < 3; ++k) color[4*i+k] = (__fp16)(c[k]*light);
        color[4*i+3] = 1; depth[i] = h.id == SKY ? 0 : NEARP*(FARP - h.z)/(h.z*(FARP - NEARP));
        move[2*i] = (__fp16)(known ? (to[0]-x)*0.5f*DW : 65504); move[2*i+1] = (__fp16)(known ? (to[1]-y)*0.5f*DW : 65504);
    } });
    lamps_ = 1;
}
void trail_truth(int d, int n, int seat, uint8_t *p) { // as the screen shows it
    const struct moment m = moment_of(d, n, seat); const struct eye e = eye_of(&m);
    dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^(size_t py) { for (int px = 0; px < OW; ++px) {
        float sum[3] = {0};
        for (int i = 0; i < 4; ++i) { struct hit h; float c[3]; linear(&m, &e, UX(px + (i&1 ? 0.75f : 0.25f), OW), UX((float)py + (i&2 ? 0.75f : 0.25f), OH), &h, c); for (int j = 0; j < 3; ++j) sum[j] += powf(fminf(c[j], 1), 1/2.2f)/4; }
        for (int j = 0; j < 3; ++j) p[(py*OW+px)*4+j] = (uint8_t)(255*sum[j] + 0.5f);
        p[(py*OW+px)*4+3] = 255;
    } });
}
// A bit for each part of the picture (`trail_parts`): road that something hid up to four frames ago, road whose light has changed since then, road that has seen neither, ...
enum { T_HIDDEN, T_RELIT, T_OLD, T_OWN, T_CARS, T_STANDS, T_GLOW, T_ALL, PARTS };
const char *const trail_parts[PARTS] = { "road a car hid before", "road whose light moved on", "the other road near by", "the camera's own car", "the other cars", "rails, posts, lamps", "lamps and their glow", "the whole picture" };
void trail_regions(int d, int n, int seat, uint16_t *o) {
    struct moment then_[5]; struct eye eyes_[5]; for (int k = 0; k < 5; ++k) { then_[k] = moment_of(d, n-k, seat); eyes_[k] = eye_of(&then_[k]); }
    const struct moment *then = then_; const struct eye *eyes = eyes_;
    dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^(size_t py) { for (int px = 0; px < OW; ++px) {
        const float x = UX(px + 0.5f, OW), y = UX((float)py + 0.5f, OH); const struct hit h = seen(&then[0], &eyes[0], x, y); uint16_t b = 1 << T_ALL;
        if (h.id == ROAD_ && h.z < 25) {
            const float t = h.z/sqrtf(eyes[0].n); float P[3]; for (int j = 0; j < 3; ++j) P[j] = eyes[0].at[j] + t*(eyes[0].right[j]*x*SL + eyes[0].ahead[j] + eyes[0].down[j]*y*SL);
            const float red = then[0].extra & GLOW ? red_on(&then[0], P[0], P[2]) : 0; BOOL hidden = NO, relit = NO;
            for (int k = 1; k < 5 && !hidden; ++k) {
                float u, v; if (!project_(&eyes[k], P, &u, &v) || fabsf(u) > 1 || fabsf(v) > (float)OH/OW) break;
                const struct hit g = seen(&then[k], &eyes[k], u, v);
                hidden = g.id >= OWN; relit |= fabsf(light_on(&then[k], P[0], P[2]) - h.lit) + fabsf((then[k].extra & GLOW ? red_on(&then[k], P[0], P[2]) : 0) - red) > 0.12f;
            }
            b |= hidden ? 1 << T_HIDDEN : relit ? 1 << T_RELIT : 1 << T_OLD;
        } else if (h.id == OWN) b |= 1 << T_OWN; else if (h.id > OWN && h.id < WHEEL) b |= 1 << T_CARS; else if (h.id == STANDS) b |= 1 << T_STANDS;
        if ((then[0].extra & GLOW) && h.id != CABIN && h.id != WHEEL) { float c[3] = {0}; glow(&then[0], &eyes[0], x, y, c); if (c[0] > 0.06f) b |= 1 << T_GLOW; }
        o[py*OW+px] = b;
    } });
}
OBJC
} > "$tmp/scene.m"
# 2. The bridge as it is built, and the drive through it.
{
    sh "$here/bridge-body.sh" core
    cat <<'C'
#include <assert.h>
#include <math.h>
#define HEADER(k,n) ((k) | ((u64)(n)<<16))
enum { W = 1280, H = 720, OW = 1920, OH = 1080, SCORED = 6, PARTS = 8, T_GLOW = 6 };
int trail_frames(int d); const char *trail_name(int d); extern const char *const trail_parts[];
void trail_input(int d, int n, int seat, const float j[2], float light, __fp16 *color, float *depth, __fp16 *move);
void trail_truth(int d, int n, int seat, uint8_t *p); void trail_regions(int d, int n, int seat, uint16_t *o);
static id<MTLTexture> tex(MTLPixelFormat f, int w, int h, MTLTextureUsage u) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
    d.usage = u; d.storageMode = f == MTLPixelFormatDepth32Float ? MTLStorageModePrivate : MTLStorageModeShared;
    id<MTLTexture> t = [device newTextureWithDescriptor:d]; assert(t); make_resident(t); return t;
}
static id<MTLTexture> color, depth, motion, picture;
static id<MTLBuffer> zb;
static id<MTLCommandQueue> own_queue;
static uint32_t c[20];
static u64 words[8];
static _Atomic u64 done, errors, ns;
static __fp16 *px, *mv, *back;
static double last; static int restarted; // (the bridge starts the history afresh after half a second without a picture)
static void through(int first) {
    [color replaceRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0 withBytes:px bytesPerRow:W * 8];
    [motion replaceRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0 withBytes:mv bytesPerRow:W * 4];
    const double at = CACurrentMediaTime(); if (!first && last && at - last > 0.4) restarted++; last = at;
    id<MTLCommandBuffer> b = [own_queue commandBuffer]; id<MTLBlitCommandEncoder> e = [b blitCommandEncoder];
    [e copyFromBuffer:zb sourceOffset:0 sourceBytesPerRow:W * 4 sourceBytesPerImage:W * H * 4 sourceSize:MTLSizeMake(W, H, 1) toTexture:depth destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0, 0, 0)];
    [e endEncoding]; [b commit]; [b waitUntilCompleted];
    c[8] = 1 | 2 | 4 | (first ? 8 : 0);
    struct submit_args s = { .stream = (u64)words, .words = 8 };
    submit(&s); assert(s.ok);
    struct wait_args w = { .serial = s.serial, .timeout_ms = 5000 };
    wait_serial(&w); assert(w.done >= s.serial && !atomic_load(&errors));
}
// The closest tap owns motion on a silhouette. On coplanar surfaces
// the center must win, including when it reports no valid motion.
static int react_test(void) {
    enum { RW=192, RH=8, Y=4 };
    id<MTLComputePipelineState> pipe = upscale_react_pipeline();
    if (!pipe || !own_queue) return 2;
    id<MTLTexture> z = tex(MTLPixelFormatDepth32Float,RW,RH,MTLTextureUsageShaderRead|MTLTextureUsageRenderTarget);
    id<MTLTexture> flow = tex(MTLPixelFormatRG16Float,RW,RH,MTLTextureUsageShaderRead);
    id<MTLTexture> mask = tex(MTLPixelFormatR8Unorm,RW,RH,MTLTextureUsageShaderWrite);
    id<MTLBuffer> buf = [device newBufferWithLength:RW*RH*4 options:MTLResourceStorageModeShared];
    if (!buf || !flow || !z || !mask) return 2;
    float *d = buf.contents;
    const int want[] = {204,102,204,0,0};
    int bad = 0, checked = 0;
    uint32_t cam[20] = {0};
    const float planes[2] = {10000.f, .1f};
    struct up_react_params guard = {.inverted = 1};
    memcpy(cam+16, planes, sizeof planes);
    up_react_band(&guard, NULL, 79);
    assert(!guard.start && !guard.full);
    cam[16] = 0x7fc00000u;
    up_react_band(&guard, cam, sizeof cam);
    assert(!guard.start && !guard.full);
    cam[16] = 0x7f800000u;
    up_react_band(&guard, cam, sizeof cam);
    assert(fabsf(guard.start-.1f/28.f)<1e-7f && fabsf(guard.full-.1f/56.f)<1e-7f);
    memcpy(cam+16, planes, sizeof planes);
    for (uint32_t enabled=0; enabled<2; enabled++)
    for (uint32_t padded=0; padded<2; padded++) for (uint32_t inv=0; inv<2; inv++) {
        struct up_react_params k = {RW-padded,RH-padded,1,1,2,8,0.8f,inv,0,0};
        if (enabled) up_react_band(&k, cam, sizeof cam);
        assert((k.start > k.full) == (inv && enabled));
        __fp16 vectors[RW*RH][2] = {{0}};
        uint8_t got[RW*RH];
        for (int i=0; i<RW*RH; i++) d[i] = 0.5f;
        for (int j=0; j<5; j++) {
            int at = Y*RW+4+8*j;
            vectors[at][0] = j==3 ? 0 : j==4 ? 65504 : 8;
            vectors[at+1][0] = 5;
            if (j==1 || j==2) d[at+(j==1)] = inv ? 0.75f : 0.25f;
        }
        // Layered silhouette, parallax, sky sentinel, malformed motion,
        // close occluder, same plane, unknown on geometry, sky at center.
        for (int j=0; j<8; j++) {
            const int pos = Y*RW+56+8*j;
            for (int y=-1; y<=1; y++) for (int x=-1; x<=1; x++) {
                int at = pos+y*RW+x;
                d[at] = j==4 ? .010f : .0015f;
                vectors[at][0] = 8;
            }
            const int back = pos + (j==7 ? 0 : 1);
            if (j!=5) d[back] = j==6 ? .00025f : 0;
            if (j==1) vectors[back][0] = 3;
            if (j==2 || j==6) vectors[back][0] = vectors[back][1] = 65504;
            if (j==3) vectors[back][0] = NAN;
        }
        // Several depth discontinuities per lane group. Exercise
        // coherent motion, unknown sky and genuine parallax separately.
        for (int i=0; i<3; ++i) for (int y=0; y<6; ++y) for (int x=0; x<18; ++x) {
            int pos = y*RW+120+24*i+x;
            d[pos] = (x&1) ? 0 : .0015f;
            vectors[pos][0] = i==1 ? 48 : 8;
            if (x&1) {
                if (i==1) vectors[pos][0] = vectors[pos][1] = 65504;
                if (i==2) vectors[pos][0] = 3;
            }
        }
        // A nearer surface in backing padding must not direct the edge
        // pixel to another active neighbor with a different motion.
        if (padded) {
            for (int x=0;x<RW;x++) d[(RH-1)*RW+x] = inv ? .95f : .05f;
            for (int y=0;y<RH;y++) d[y*RW+RW-1] = inv ? .95f : .05f;
            vectors[Y*RW+RW-2][0]=8;
            vectors[(RH-2)*RW+52][0]=8;
            vectors[(RH-2)*RW+RW-2][0]=8;
        }
        [flow replaceRegion:MTLRegionMake2D(0,0,RW,RH) mipmapLevel:0 withBytes:vectors bytesPerRow:4*RW];
        id<MTLCommandBuffer> cb = [own_queue commandBuffer];
        id<MTLBlitCommandEncoder> b = [cb blitCommandEncoder];
        [b copyFromBuffer:buf sourceOffset:0 sourceBytesPerRow:4*RW sourceBytesPerImage:4*RW*RH
            sourceSize:MTLSizeMake(RW,RH,1) toTexture:z destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0,0,0)];
        [b endEncoding];
        id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
        [e setComputePipelineState:pipe]; [e setBytes:&k length:sizeof k atIndex:0];
        [e setTexture:flow atIndex:0]; [e setTexture:z atIndex:1]; [e setTexture:mask atIndex:2];
        [e dispatchThreadgroups:MTLSizeMake(RW/8,RH/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [e endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return 2; }
        [mask getBytes:got bytesPerRow:RW fromRegion:MTLRegionMake2D(0,0,RW,RH) mipmapLevel:0];
        for (int j=0; j<8; j++) {
            const int actual = got[Y*RW+56+8*j];
            const int expected = inv ? 204
                                     : j==1 ? 14 : (j==2 || j==3 || j==6) ? 0 : 204;
            if (abs(actual-expected)>1) {
                fprintf(stderr,"cutout enabled=%u inverted=%u case=%d expected=%d got=%d\n",enabled,inv,j,expected,actual);
                bad++;
            }
        }
        const int dense[] = {112, 126, 204};
        for (int i=0; i<3; ++i) {
            const int actual = got[RW+128+24*i];
            const int expected = inv ? (enabled ? dense[i] : 204) : i==1 ? 0 : i==2 ? 14 : 204;
            if (abs(actual-expected)>1) {
                fprintf(stderr,"dense enabled=%u inverted=%u case=%d expected=%d got=%d\n",enabled,inv,i,expected,actual);
                bad++;
            }
        }
        checked += 16;
        if (padded) {
            checked += 3;
            const int edge[]={Y*RW+RW-2,(RH-2)*RW+52,(RH-2)*RW+RW-2};
            for (int i=0;i<3;i++) if (abs((int)got[edge[i]]-204)>1) bad++;
        }
        for (int j=0; j<5; j++) {
            int v = got[Y*RW+4+8*j];
            if (abs(v-want[j])>1) { fprintf(stderr,"reactive inverted=%u case=%d expected=%d got=%d\n",inv,j,want[j],v); bad++; }
        }
    }
    printf("Reactive mask passed %d of %d depth, motion and padding checks\n",checked-bad,checked);
    return bad != 0;
}
int main(int argc, char **argv) { @autoreleasepool {
    const int d = atoi(argv[1]), seat = !strcmp(argv[2], "seat"); const char *folder = argc > 4 ? argv[4] : NULL;
    const char *js = getenv("TRAIL_JITTER"), *ls = getenv("TRAIL_LIGHT"); const int alone = getenv("TRAIL_ALONE") != NULL;
    float sx = 1, sy = 1, light = ls ? atof(ls) : 1; if (js) sscanf(js, "%f,%f", &sx, &sy);
    struct init_args setup = { .abi = ABI, .completion = (u64)&done, .errors = (u64)&errors, .gpu_ns = (u64)&ns };
    init(&setup); if (!setup.ok) { fprintf(stderr, "%s\n", setup.err); return 1; }
    own_queue = [device newCommandQueue];
    if (!strcmp(argv[3], "selftest")) return react_test();
    color = tex(MTLPixelFormatRGBA16Float, W, H, MTLTextureUsageShaderRead);
    depth = tex(MTLPixelFormatDepth32Float, W, H, MTLTextureUsageShaderRead | MTLTextureUsageRenderTarget);
    motion = tex(MTLPixelFormatRG16Float, W, H, MTLTextureUsageShaderRead);
    picture = tex(MTLPixelFormatRGBA16Float, OW, OH, MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite);
    zb = [device newBufferWithLength:W * H * 4 options:MTLResourceStorageModeShared];
    id<MTLBuffer> rows = [device newBufferWithLength:(NSUInteger)SCORED * OW * OH * 8 options:MTLResourceStorageModeShared];
    px = calloc(W * H, 8); mv = calloc(W * H, 4); uint8_t *want = malloc(OW * OH * 4), *got = malloc(OW * OH * 4); uint16_t *where = malloc(OW * OH * 2);
    union { float f; uint32_t u; } v;
    c[0] = W; c[1] = H; c[2] = OW; c[3] = OH; c[11] = 1; c[12] = W; c[13] = H; c[14] = OW; c[15] = OH;
    const char *sharp = getenv("TRAIL_SHARP"); v.f = 1; c[6] = c[7] = c[9] = v.u; v.f = sharp ? atof(sharp) : 0.4f; c[10] = v.u; v.f = 10000; c[16] = v.u; v.f = 0.1f; c[17] = v.u; v.f = 0.75f; c[18] = v.u; v.f = 62; c[19] = v.u;
    u64 set[] = { HEADER(K_UPSCALE, 8), hand_out(color), hand_out(depth), hand_out(motion), 0, hand_out(picture), (u64)c, sizeof c };
    memcpy(words, set, sizeof set);
    // Cold MetalFX compilation is asynchronous. Do not submit hundreds of
    // fallback frames or sample the state outside the publishing lock.
    const u64 began = now_ns();
    through(1);
    for (;;) {
        os_unfair_lock_lock(&up_lock);
        int scaler = up_state;
        u64 ticket = up_ticket;
        os_unfair_lock_unlock(&up_lock);
        int tidy = upscale_tidy_on() ? atomic_load(&up_tidy_state) : 2;
        if (scaler == 2 && tidy == 2) break;
        if (scaler == 3 || tidy == 3 || now_ns() - began > 60000000000ull) {
            fprintf(stderr, "MetalFX initialization failed after %.3f s, scaler %d ticket %llu tidy %d\n",
                    (now_ns() - began) * 1e-9, scaler, ticket, tidy);
            return 1;
        }
        if (scaler == 2 && !tidy) through(1);
        usleep(20000);
    }
    through(1); // Exercise the requested paths together before scoring.
    const int frames = trail_frames(d); double sum[PARTS] = {0}, tone[PARTS] = {0}, fine[PARTS] = {0}, fine0[PARTS] = {0}; long count[PARTS] = {0}, wrong[PARTS] = {0}; double lamps[SCORED] = {0};
    // Every frame is drawn first, then all go through one after another as in play, then the last ones are judged.
    __fp16 *pxs[64], *mvs[64]; float *zs[64], js2[64][2]; assert(frames <= 64);
    for (int n = 0; n < frames; n++) {
        // The title's own sequence: 0.2451 to the right and 0.4302 down from frame to frame, wrapped to one pixel.
        js2[n][0] = (float)(fmod(n * 0.2451223338 + 0.13, 1) - 0.5); js2[n][1] = (float)(fmod(n * 0.4301597090 + 0.37, 1) - 0.5);
        pxs[n] = malloc(W * H * 8); mvs[n] = malloc(W * H * 4); zs[n] = malloc(W * H * 4); assert(pxs[n] && mvs[n] && zs[n]);
        trail_input(d, n, seat, js2[n], light, pxs[n], zs[n], mvs[n]);
    }
    for (int n = 0; n < frames; n++) @autoreleasepool {
        px = pxs[n]; mv = mvs[n]; memcpy(zb.contents, zs[n], W * H * 4); v.f = sx * js2[n][0]; c[4] = v.u; v.f = sy * js2[n][1]; c[5] = v.u;
        through(n == 0 || alone);
        if (n < frames - SCORED) continue;
        id<MTLCommandBuffer> b = [own_queue commandBuffer]; id<MTLBlitCommandEncoder> e = [b blitCommandEncoder];
        [e copyFromTexture:picture sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(OW, OH, 1) toBuffer:rows destinationOffset:(NSUInteger)(n - frames + SCORED) * OW * OH * 8 destinationBytesPerRow:OW * 8 destinationBytesPerImage:OW * OH * 8];
        [e endEncoding]; [b commit]; [b waitUntilCompleted];
    }
    assert(!restarted);
    for (int n = frames - SCORED; n < frames; n++) @autoreleasepool {
        back = (__fp16 *)rows.contents + (size_t)(n - frames + SCORED) * OW * OH * 4;
        trail_truth(d, n, seat, want); trail_regions(d, n, seat, where); double red = 0, red0 = 0;
        for (int i = 0; i < OW * OH; i++) for (int k = 0; k < 4; k++) got[4*i+k] = k == 3 ? 255 : (uint8_t)(255 * powf(fminf(fmaxf((float)back[4*i+k] / light, 0), 1), 1 / 2.2f) + 0.5f);
        for (int y = 2; y < OH - 2; y++) for (int x = 2; x < OW - 2; x++) { const int i = y * OW + x; int most = 0, all = 0, way = 0;
            for (int k = 0; k < 3; k++) { const int g = got[4*i+k] - want[4*i+k]; way += g; all += abs(g); most = MAX(most, abs(g)); }
            const double f = abs(2 * got[4*i+1] - got[4*(i-1)+1] - got[4*(i+1)+1]) + abs(2 * got[4*i+1] - got[4*(i-OW)+1] - got[4*(i+OW)+1]), f0 = abs(2 * want[4*i+1] - want[4*(i-1)+1] - want[4*(i+1)+1]) + abs(2 * want[4*i+1] - want[4*(i-OW)+1] - want[4*(i+OW)+1]);
            for (int r = 0; r < PARTS; r++) if (where[i] >> r & 1) { sum[r] += all / 3.0; tone[r] += way / 3.0; count[r]++; wrong[r] += most > 24; fine[r] += f; fine0[r] += f0; }
            if (where[i] >> T_GLOW & 1) { red += got[4*i]; red0 += want[4*i]; } }
        lamps[n - frames + SCORED] = red0 > 0 ? 100 * red / red0 : 0;
        if (folder && n == frames - 1) for (int k = 0; k < 2; k++) { char f[1024]; snprintf(f, sizeof f, "%s/trail-%d-%s-%s.ppm", folder, d, argv[2], k ? "true" : argv[3]); FILE *o = fopen(f, "wb"); if (o) { fprintf(o, "P6\n%d %d\n255\n", OW, OH); for (int i = 0; i < OW * OH; i++) fwrite((k ? want : got) + 4 * i, 1, 3, o); fclose(o); } }
    }
    printf("T\t%s\n", trail_name(d));
    for (int r = 0; r < PARTS; r++) if (count[r] >= 400 * SCORED) printf("%d\t%s\t%ld\t%.3f\t%.3f\t%.2f\t%.0f\n", r, trail_parts[r], count[r] / SCORED, sum[r] / count[r], tone[r] / count[r], 100.0 * wrong[r] / count[r], 100 * fine[r] / fmax(fine0[r], 1));
    if (lamps[0] > 0) { double lo = 1e9, hi = 0, m = 0; for (int i = 0; i < SCORED; i++) { lo = fmin(lo, lamps[i]); hi = fmax(hi, lamps[i]); m += lamps[i] / SCORED; } printf("L\t%.1f\t%.1f\t%.1f\n", m, lo, hi); }
    if (getenv("VICTORY_METAL_BLINK_METER")) { usleep(5200000); for (int i = 0; i < 3; i++) through(1); usleep(300000); } // (its line comes every 5 s)
    return 0;
} }
C
} > "$tmp/t.m"
sdk=$(sed -n '/| \/usr\/bin\/clang -arch x86_64 -mmacosx-version-min=15.0/,$p' "$src" | grep -oE '\-framework [A-Za-z]+|\-weak_framework [A-Za-z]+|-l[a-z0-9]+' | sort -u | tr '\n' ' ')
[ "$src" = "$here/../metal-bridge.sh" ] || { # (another bridge: the same assembly, its own source)
    mkdir "$tmp/other"; cp "$here/"*.sh "$tmp/other/" 2>/dev/null; o=$(cd "$(dirname "$src")" && pwd -P)
    sed -i '' '/^#include <assert.h>$/,$!d' "$tmp/t.m"; { sh "$o/tests/bridge-body.sh" core; cat "$tmp/t.m"; } > "$tmp/t2.m"; mv "$tmp/t2.m" "$tmp/t.m"
}
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wno-everything -c "$tmp/scene.m" -o "$tmp/scene.o" & a=$!
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wno-everything -c "$tmp/t.m" -o "$tmp/t.o" & b=$!
wait "$a"; wait "$b"
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 "$tmp/t.o" "$tmp/scene.o" $sdk -framework Foundation -o "$tmp/t"
VICTORY_METAL_CACHE="$tmp" "$tmp/t" 0 seat selftest
[ -z "${TRAIL_REACT_SELFTEST:-}" ] || exit 0
run() { name=$1; shift; env VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 VICTORY_METAL_SHARPEN_LIMIT=1 VICTORY_METAL_CACHE="$tmp" VICTORY_METAL_UPSCALER=metalfx "$@" "$tmp/t" "$d" "$view" "$name" ${out:+"$out"} > "$tmp/$name.txt" 2> "$tmp/$name.err" || { tail -5 "$tmp/$name.err" >&2; exit 1; }; }
bad=0
for d in $drives; do
    run without VICTORY_METALFX_REACTIVE=0
    # shellcheck disable=SC2086 # (names without spaces, checked above)
    run with $sets
    grep -h 'did not build\|refused the\|: blink ' "$tmp/with.err" >&2 || true
    awk -F '\t' -v judge="$judge" -v view="$view" '
        $1 == "T" { title = $2; next }
        NR == FNR { if ($1 == "L") { split($0, l0, "\t"); next } n[$1] = $0; next }
        FNR == 2 { printf "%s, %s\n  %-28s %8s  %-34s  %s\n  %-28s %8s  %6s %6s %7s %7s    %6s %6s %7s %7s\n", title, (view == "seat" ? "from the driver'"'"'s seat" : "from behind the car"), "", "", "without", "with", "levels off", "pixels", "mean", "tone", "wrong", "detail", "mean", "tone", "wrong", "detail" }
        $1 == "L" { printf "  the lamps'"'"' light, %% of the true: without %.1f (%.1f to %.1f), with %.1f (%.1f to %.1f)\n", l0[2], l0[3], l0[4], $2, $3, $4; if (judge && ($4 - $3 > l0[4] - l0[3] + 1.5 || $4 - $3 > 6)) { print "  THE LAMPS BLINK"; bad = 1 } next }
        { split(n[$1], o, "\t"); worse = judge && ($4 > o[4] + 0.25 || $6 > o[6] + 0.7 || ($7 < o[7] - 4 && $7 < 96))
          printf "  %-28s %8d  %6.2f %+6.2f %6.1f%% %6.0f%%    %6.2f %+6.2f %6.1f%% %6.0f%%  %s\n", $2, $3, o[4], o[5], o[6], o[7], $4, $5, $6, $7, (worse ? "WORSE" : ""); if (worse) bad = 1 }
        END { exit bad }' "$tmp/without.txt" "$tmp/with.txt" || bad=1
done
[ "$bad" = 0 ] || exit 1
[ "$judge" = 0 ] && echo 'measured only' || echo 'upscaler trail checks passed'
