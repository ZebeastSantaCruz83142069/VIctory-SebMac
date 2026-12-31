#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Synthetic MVFG rear-of-car regression. No title, Wine, assets or image output.
# sh fg-rear.sh [--bridge /path/to/metal-bridge.sh] [--ablate] [--scale 1.5|5/3|1.875|2]
# sh tools/macos/tests/fg-rear.sh --cross [--bridge FILE] [--scale 1.5|5/3|1.875|2]
# Add --r7-lamps to exercise the launcher lighting and moving traffic paths.
# --shoulders compares projected paint with the same path disabled. Opposing
# sweeps across the lamp-lit road test color, brightness and moving shadows.
# The steady case must improve so a disabled correction cannot pass.
# The previous lamp level stays available for historical comparisons.
# Compare only the road recovery at a fast bumper. The same source with
# its earlier rejection restored in memory supplies the reference. Read
# MAE as reference/candidate in SDR8. worse10 and better10 count changes
# of >=10 error, lost/saved cross from <=6 to >=20 or back. Hold counts
# pixels where substituting at least one endpoint would miss by >=20.
# Check bright and dark trim at rest and under changing illumination.
# sh tools/macos/tests/fg-rear.sh --chrome --scale 1.5
# Repeat per scale. Pairs of numbers are TRACK_FG off/on. Peak and jump
# are contrast errors in 8-bit levels. Excursions use 1/4 of true contrast,
# jumps 1/4 of mean adjacent truth. Any new crossing fails.
# A parked change or large parked error fails. The hold control substitutes
# unwarped A at the midpoint screen positions. No moving response from
# tracking, or a blind hold control, is inconclusive (exit 2). No images.
# Paired turn control only (trusted, ABI-compatible bridges in an isolated copy):
# sh tools/macos/tests/fg-rear.sh --turn-v016 "$V016" --bridge "$CANDIDATE" --scale 1.5
# Repeat per scale. Positive delta means higher RGB MAE than v016. Bias is signed G-M.
# Candidate must beat A, B and screen mix on slats and the near edge, and preserve text polarity.
# Check all 8 pairs and 46 rows. Positive bias is too bright. Paired differences
# are diagnostics. Both bridges use the same full drive preset and independent cold history.
# Requires macOS, Metal and the local Apple compiler. Use trusted bridge sources.
# --probe dev|holdout runs only the selected rear_probe_v1 stress path.
# Run rear_v1 separately. The new relative quality checks are provisional.
# Full is the 22-pipeline drive configuration. --ablate also reports the grouped
# road-off configuration on identical inputs, serially. Only full gates quality.
# A bridge comparison should keep scale, case, region and configuration fixed.
# Exit 0 = checks passed, 1 = quality/coverage failure, 2 = harness error.
set -eu
umask 077
unset CDPATH
here=$(cd "$(dirname "$0")" && pwd -P)
bridge="$here/../metal-bridge.sh"
scale=1.5
ablate=0
probe=0
selftest=0
v016=
cross=0
shoulders=0
lamps=1
chrome=0
usage() { echo 'sh fg-rear.sh [--bridge FILE] [--scale 1.5|5/3|1.875|2] [--chrome] [--turn-v016 FILE] [--cross] [--shoulders] [--r7-lamps] [--ablate] [--probe dev|holdout] [--score-selftest]'; }
while [ "$#" -gt 0 ]; do
    case "$1" in
        --bridge) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; bridge=$2; shift ;;
        --scale) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; scale=$2; shift ;;
        --cross) cross=1 ;;
        --shoulders) shoulders=1; lamps=2 ;;
        --r7-lamps) lamps=2 ;;
        --turn-v016) [ -n "${2-}" ] || { usage >&2; exit 2; }; v016=$2; shift ;;
        --chrome) chrome=1 ;;
        --ablate) ablate=1 ;;
        --score-selftest) selftest=1 ;;
        --probe)
            case "${2-}" in dev) probe=1 ;; holdout) probe=2 ;; *) usage >&2; exit 2 ;; esac
            shift ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done
case "$scale" in 1.5) width=1280 ;; 5/3) width=1152 ;; 1.875) width=1024 ;; 2) width=960 ;; *) usage >&2; exit 2 ;; esac
[ -f "$bridge" ] && [ -r "$bridge" ] || { echo 'Supply a readable bridge with --bridge' >&2; exit 2; }
tmp=$(/usr/bin/mktemp -d) || exit 2
trap 'rm -f "$tmp/v016.inc" "$tmp/mvfg.inc" "$tmp/rear.m" "$tmp/rear"; rmdir "$tmp" || :' EXIT
trap 'exit 2' HUP INT TERM
# Extract the literal and matching ABI, never source the bridge or call its build.
extract_fg() {
LC_ALL=C /usr/bin/awk '
    /^struct fg_k \{ .* \};$/ { abi++; print }
    /^#define FG_CUT_PCT [0-9]+$/ { pct++; print }
    /^static const char \*MVFG_SOURCE =$/ { start++; inside=1; print; next }
    inside {
        if ($0 !~ /^    "([^"\\]|\\.)*";?$/) exit 2
        print
        if ($0 ~ /";$/) { inside=0; stop++ }
    }
    END { if (abi!=1 || pct!=1 || start!=1 || stop!=1) exit 2 }
' < "$1"
}
extract_fg "$bridge" > "$tmp/mvfg.inc" || { echo 'Unrecognized MVFG source or host layout' >&2; exit 2; }
digest=$(/usr/bin/shasum -a 256 < "$tmp/mvfg.inc") || exit 2
if [ "$shoulders" = 1 ]; then
    [ "$probe$ablate$selftest$chrome$cross" = 00000 ] && [ -z "$v016" ] || { usage >&2; exit 2; }
    printf '\n#define REAR_SHOULDERS 1\n' >> "$tmp/mvfg.inc"
    label=rear_shoulders_v1
elif [ "$cross" = 1 ]; then
    [ "$probe$ablate$selftest$chrome" = 0000 ] && [ -z "$v016" ] || { usage >&2; exit 2; }
    printf '\n#define CROSS_PAIR 1\n' >> "$tmp/mvfg.inc"
    label=rear_cross_v1
elif [ "$chrome" = 1 ]; then
    [ "$probe$ablate$selftest" = 000 ] && [ -z "$v016" ] || { usage >&2; exit 2; }
    printf '\n#define REAR_CHROME 1\n' >> "$tmp/mvfg.inc"
    label=rear_chrome_v1
elif [ -n "$v016" ]; then
    [ "$probe$ablate$selftest" = 000 ] && [ -f "$v016" ] || { usage >&2; exit 2; }
    extract_fg "$v016" > "$tmp/v016.inc" || { echo 'Unrecognized v016 source' >&2; exit 2; }
    # (How far off the title draws the depth came last. A bridge from before that is compared all the same.)
    header_fg() { /usr/bin/grep -E '^struct fg_k |^#define FG_CUT_PCT ' "$1" | /usr/bin/sed 's/ float jitter_b\[2\];//'; }
    [ "$(header_fg "$tmp/v016.inc")" = "$(header_fg "$tmp/mvfg.inc")" ] || { echo 'Incompatible v016 ABI or cut policy' >&2; exit 2; }
    base=$(/usr/bin/shasum -a 256 < "$tmp/v016.inc") || exit 2
    printf 'rear_turn_v1 v016_sha256=%s\n' "${base%% *}"
    printf '\n#define TURN_V016_PAIR 1\n' >> "$tmp/mvfg.inc"
    /usr/bin/sed '/^struct fg_k /d; /^#define FG_CUT_PCT /d; s/^static const char \*MVFG_SOURCE =$/static const char *TURN_V016 =/' "$tmp/v016.inc" >> "$tmp/mvfg.inc"
    label=rear_turn_v1
elif [ "$selftest" = 1 ]; then
    label=rear_scorer_v1
    if [ "$probe" = 0 ]; then probe=1; fi
elif [ "$probe" = 0 ]; then label=rear_v1; else label=rear_probe_v1; fi
printf '%s shader_abi_sha256=%s scale=%s ablate=%s lamps=%s\n' "$label" "${digest%% *}" "$scale" "$ablate" "$lamps"
printf '\n#define REAR_LAMP %s\n' "$lamps" >> "$tmp/mvfg.inc"
cat > "$tmp/rear.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "mvfg.inc"

// The GPU harness is adapted from tools/macos/tests/fg-motion.sh. Render-grid
// sizes vary, while the output and its split resolve rows stay at 1920 x 1080.
// A/B are the two real input rasters, M is the independently drawn midpoint,
// G is Metal's generated result. Pair n spans input n and n+1, starting at 0.

static id<MTLTexture> texture(id<MTLDevice> dev, int w, int h, MTLPixelFormat format,
                              const void *data, int bytes) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
        width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = data ? MTLTextureUsageShaderRead : MTLTextureUsageShaderWrite;
    id<MTLTexture> t = [dev newTextureWithDescriptor:d];
    if (!t) { fprintf(stderr,"Texture allocation failed\n"); exit(2); }
    if (data) [t replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:data bytesPerRow:w*bytes];
    return t;
}
enum { DW = REAR_W, DH = DW*9/16, OW = 1920, OH = 1080, KEYW = 4*DW*DH + 4 + 64, ROADW = 32*18*8 + OW*(OH - OH/2)/4, HELD = 1024 + 768*480 + 240*81*12 };
enum { GX = (DW+7)/8, GY = (DH+7)/8, TX = (DW+63)/64, TY = (DH+63)/64 };
static const float NEARP=0.1f, FARP=10000.0f;

struct shot { id<MTLTexture> picture, depth, move; };
struct maker { id<MTLDevice> dev; id<MTLTexture> prior[2], latest[2]; id<MTLCommandQueue> queue; id<MTLLibrary> lib; id<MTLBuffer> keys, held[2]; int now; BOOL road; __strong id<MTLComputePipelineState> pipe[22]; };
#ifdef REAR_CHROME
static int chromeTrack;
#endif
static BOOL ready(struct maker *m, id<MTLDevice> dev, id<MTLCommandQueue> queue, BOOL road) {
    static NSString *names[22] = { @"mvfg_prep", @"mvfg_keys", @"mvfg_scatter", @"mvfg_tiled", @"mvfg_resolve_sdr", @"mvfg_resolve", @"mvfg_cut", @"mvfg_steps", @"mvfg_keys_a", @"mvfg_scatter_a",
        @"mvfg_light_sdr", @"mvfg_light", @"mvfg_slope", @"mvfg_slope_fill", @"mvfg_ground", @"mvfg_lit", @"mvfg_tones", @"mvfg_calm", @"mvfg_memory", @"mvfg_road", @"mvfg_long", @"mvfg_edges" };
    NSError *err = nil; MTLCompileOptions *opts = [MTLCompileOptions new];
    opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT), @"CUT_LOG_FG": @0, @"RIM_FG": @1, @"EDGE_FG": @1, @"CAMERA_FG": @1, @"PLANE_FG": @1, @"LIGHT_FG": @1,
                                @"SLOPE_FG": @(road), @"ROAD_FG": @(road), @"LEFT_FG": @(road), @"HALO_FG": @(road), @"DETAIL_FG": @(road), @"SHADE_FG": @(road ? 2 : 0), @"LAMP_FG": @(road ? REAR_LAMP : 0), @"TRAFFIC_FG": @2};
#ifdef REAR_CHROME
    NSMutableDictionary *defines=[opts.preprocessorMacros mutableCopy];
    defines[@"TRACK_FG"]=@(chromeTrack);
    opts.preprocessorMacros=defines;
#endif
    for (int h=0; h<2; ++h) { m->prior[h]=nil; m->latest[h]=nil; }
    m->dev = dev; m->queue = queue; m->road = road; m->now = 0; m->lib = [dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE] options:opts error:&err];
    if (!m->lib) { NSLog(@"%@", err); return NO; }
    if (!road && [m->lib newFunctionWithName:@"mvfg_road"]) { NSLog(@"the source turns its own switches on: VICTORY_FRAMEGEN_ROAD=0 would not be the generator without them"); return NO; }
    for (int i = 0; i < (road ? 22 : 12); ++i) if (!(m->pipe[i] = [dev newComputePipelineStateWithFunction:[m->lib newFunctionWithName:names[i]] error:&err])) { NSLog(@"%@: %@", names[i], err); return NO; }
    m->keys = [dev newBufferWithLength:(KEYW + ROADW + GX*GY*8)*4 options:MTLResourceStorageModePrivate];
    for (int i = 0; i < 2; ++i) {
        m->held[i] = [dev newBufferWithLength:HELD*4 options:MTLResourceStorageModeShared];
        if (!m->held[i]) return NO;
        memset(m->held[i].contents, 0, 4);
    }
    return m->keys != nil;
}
static uint8_t *make(struct maker *m, struct shot a, struct shot b, uint32_t flags) {
    // (4: the picture in three parts, by rows of groups, as the bridge makes it.)
    static const int ROAD[13][3] = { {7,0,-1}, {1,6,21}, {14,2,8}, {3,12,9}, {13,-1,-1}, {15,4,-1}, {16,4,-1}, {17,-1,-1}, {18,-1,-1}, {19,-1,-1}, {20,-1,-1}, {10,-1,-1}, {4,-1,-1} };
    static const int PART[13][2] = { [5] = {0,30}, [6] = {30,37}, [12] = {67,68} };
    static const int PLAIN[10][3] = { {0,-1,-1}, {6,-1,-1}, {7,-1,-1}, {1,-1,-1}, {2,-1,-1}, {8,-1,-1}, {9,-1,-1}, {3,-1,-1}, {4,-1,-1}, {10,-1,-1} };
    static const int GROUPS[22][3] = { {GX,GY,8}, {GX,GY,8}, {GX,GY,8}, {TX,TY,16}, {240,135,8}, {240,135,8}, {TX,TY,8}, {2,1,16}, {GX,GY,8}, {GX,GY,8}, {240,68,8}, {240,68,8},
                                       {32,18,8}, {1,1,16}, {1,1,16}, {30,11,8}, {1,1,16}, {30,11,8}, {96,60,8}, {240,68,8}, {240,68,8}, {GX,GY,8} };
    struct fg_k k = { .rsz={DW,DH}, .rsz_a={DW,DH}, .osz={OW,OH}, .vscale={1,1}, .vscale_a={1,1}, .t=0.5f, .flags=flags, .nearp=NEARP, .farp=FARP };
    id<MTLTexture> prev = m->prior[m->now];
    if (prev && m->latest[m->now] == a.picture && prev != a.picture && prev != b.picture &&
        m->road && (flags & (512u|1024u)) == 512u && prev.width == a.picture.width &&
        prev.height == a.picture.height && prev.pixelFormat == a.picture.pixelFormat) k.pad = 1;
    id<MTLTexture> (^scratch)(int, int, MTLPixelFormat) = ^(int w, int h, MTLPixelFormat f) {
        MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
        d.storageMode = MTLStorageModeShared; d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite; return [m->dev newTextureWithDescriptor:d]; };
    id<MTLTexture> out = scratch(OW, OH, MTLPixelFormatRGBA8Unorm);
    id<MTLCommandBuffer> cb = [m->queue commandBuffer];
    id<MTLComputeCommandEncoder> c = [cb computeCommandEncoderWithDispatchType:m->road ? MTLDispatchTypeConcurrent : MTLDispatchTypeSerial];
    [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:m->keys offset:0 atIndex:1]; [c setBuffer:m->held[m->now] offset:0 atIndex:2]; m->now ^= 1; [c setBuffer:m->held[m->now] offset:0 atIndex:3];
    id<MTLTexture> bound[9] = { a.picture, b.picture, b.depth, b.move, a.depth, a.move, scratch(DW, DH, MTLPixelFormatRGBA16Float), scratch(DW, DH, MTLPixelFormatRGBA16Float), out };
    if (!c || !out || !bound[6] || !bound[7]) { fprintf(stderr,"Missing compute resources\n"); return NULL; }
    for (int i = 0; i < 9; ++i) [c setTexture:bound[i] atIndex:i];
    [c setTexture:k.pad ? prev : a.picture atIndex:9];
    for (int s = 0; s < (m->road ? 13 : 10); ++s) {
        if (s) [c memoryBarrierWithScope:MTLBarrierScopeTextures | MTLBarrierScopeBuffers];
        for (int i = 0; i < 3; ++i) {
            int pass = (m->road ? ROAD : PLAIN)[s][i];
            if (pass < 0 || (pass == 10 && !(flags & 512))) continue;
            // As in fg_generate, both specialized SDR kernels overwrite flags.
            if (pass == 10 && flags != 513) pass = 11;
            int rows = GROUPS[pass][1];
            if (pass == 4) {
                const uint32_t from = m->road ? PART[s][0]*8 : 0; [c setBytes:&from length:4 atIndex:4];
                if (m->road) rows = PART[s][1];
                if (flags != 513) pass = 5;
            }
            [c setComputePipelineState:m->pipe[pass]];
            [c dispatchThreadgroups:MTLSizeMake(GROUPS[pass][0],rows,1) threadsPerThreadgroup:pass == 21 ? MTLSizeMake(32,1,1) : MTLSizeMake(GROUPS[pass][2],GROUPS[pass][2],1)];
        }
    }
    [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
    m->prior[m->now] = (flags & 512u) && cb.status == MTLCommandBufferStatusCompleted ? a.picture : nil;
    m->latest[m->now] = b.picture;
    if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return NULL; }
    uint8_t *p = malloc(OW*OH*4); assert(p);
    [out getBytes:p bytesPerRow:OW*4 fromRegion:MTLRegionMake2D(0,0,OW,OH) mipmapLevel:0];
    return p;
}

#define LENS 0.7f   // half the picture's width at one metre
#define DOWN 0.0875f // how far it looks down (a tangent)
#define STEP 2.6f
struct scene { float road[3], from, light, high, left, right; int text; float bridge; }; // high: the camera over the road; left, right: the walls beside it; bridge: where its shadow, four metres of it, begins
static uint32_t mixed(uint32_t h) { h ^= h >> 15; h *= 0x2c1b3c6du; h ^= h >> 12; h *= 0x297a2d39u; return h ^ (h >> 15); }
static float grain(float x, float z) { // smooth noise, 8 cm wide
    x *= 12; z *= 5;
    const int ix = (int)floorf(x), iz = (int)floorf(z); const float fx = x-ix, fz = z-iz; float v[4];
    for (int i = 0; i < 4; ++i) v[i] = (float)(mixed((uint32_t)(ix+(i&1))*73856093u ^ (uint32_t)(iz+(i>>1))*19349663u) & 1023u)/1023.0f;
    return (v[0]*(1-fx)+v[1]*fx)*(1-fz) + (v[2]*(1-fx)+v[3]*fx)*fz;
}
// The ray through (x, y): right, down, ahead, one metre deep.
static void ray(float x, float y, float d[3]) { d[0] = x*LENS; d[1] = y*LENS + DOWN; d[2] = 1 - y*LENS*DOWN; }
#ifdef REAR_SHOULDERS
static int shoulderLight;
// A passing beam and an adjacent shadow cross the dash. Exposure on
// either side changes in opposite directions, keeping their mean level.
// The third moving case changes tint at nearly constant luminance.
static void sweep(float at,float x,float z,float c[3]){
    if(!shoulderLight||fabsf(x+.55f)>.8f)return;
    if(shoulderLight==4){
        // A broad, warm pool fixed on the road sweeps over a moving dash.
        const float w=fminf(1,fmaxf(0,1.6f-.26f*fabsf(z-6.1f)));
        const float level=w*(.16f+.08f*cosf(.42f*(at+z)+x));
        c[0]*=1+level;c[1]*=1+.78f*level;c[2]*=1+.36f*level;
        return;
    }
    if(fabsf(z-6.29f)>.52f)return;
    const float dab=fabsf(x+.55f-.202f*cosf(3.14159265f*at/STEP));
    const float beam=fminf(1,fmaxf(0,(.105f-dab)/.055f));
    const float edge=fminf(1,fmaxf(0,(.105f-fabsf(dab-.404f))/.055f));
    const float near=fminf(1,fmaxf(0,(.52f-fabsf(z-6.29f))/.1f));
    const float light=(shoulderLight==2?.4f:-.4f)*(beam-edge)*near;
    c[0]*=1+light*(shoulderLight==3?-.95f:1);
    c[1]*=1+light*(shoulderLight==3?.80f:1);
    c[2]*=1+light*(shoulderLight==3?-.65f:1);
}
#endif
// The existing drive's procedural road, walls, lane paint, shadow and posts.
static void background(float at, float shift, float x, float y, float c[3], float *z) {
    static const struct scene scene = { {0.42f,0.40f,0.37f}, 100, 1, 2.1f, 6, 0, 0 };
    const struct scene *s = &scene;
    float best = 1e9f, d[3]; ray(x, y, d);
    c[0] = 0.45f; c[1] = 0.55f; c[2] = 0.75f; // sky
    if (d[1] > 1e-3f) { // the road
        const float t = s->high/d[1], X = d[0]*t, Z = d[2]*t, W = Z + at + s->from;
        if (Z < 300) {
            best = t;
            const float g = Z < 60 ? 0.85f + 0.3f*grain(X, W) : 1.0f;
            for (int i = 0; i < 3; ++i) c[i] = s->road[i]*g;
            if (fabsf(X - 0.75f) < 0.07f) { c[0] = 0.85f; c[1] = 0.6f; c[2] = 0.1f; }           // a solid line under the car's right half
            if (fabsf(X + 0.55f) < 0.07f && fmodf(W, 6) < 3) c[0] = c[1] = c[2] = 0.9f;         // dashes under its left
            if (fmodf(W, 7.3f) < 0.4f) for (int i = 0; i < 3; ++i) c[i] *= 0.45f;                   // dark bands across
            const float in_ = fminf(1.25f - fabsf(X - shift), fminf(Z - 5.0f, 9.5f - Z)), dark = in_ > 0 ? fminf(in_/0.15f, 1) : 0; // its shadow
            const float under = s->bridge > 0 ? fmaxf(fminf(fminf(W - s->bridge, s->bridge + 4 - W)/0.15f, 1), 0) : 0; // (one shadow in another is not darker)
            for (int i = 0; i < 3; ++i) c[i] *= 1 - 0.65f*fmaxf(dark, under);
#ifdef REAR_SHOULDERS
            sweep(at,X,Z,c);
#endif
        }
    }
    if (d[0] < 0 || s->right > 0) { // a wall to the left, or on both sides, thin lines along it
        const float t = d[0] < 0 ? -s->left/d[0] : s->right/fmaxf(d[0], 1e-6f), Y = d[1]*t;
        if (t < best && Y > -3 && Y < s->high) {
            best = t; const BOOL line = fabsf(fmodf(Y + 10, 0.8f) - 0.4f) < 0.02f;
            for (int i = 0; i < 3; ++i) c[i] = line ? 0.1f : 0.62f - 0.06f*i;
        }
    }
    for (int side = -1; side <= 1; side += 2) // posts on both sides, one every 8 m
        for (int n = 0; n < 6; ++n) {
            const float t = (8.0f*n + 8.0f - fmodf(at + s->from + (side > 0 ? 4 : 0), 8.0f))/d[2], X = d[0]*t, Y = d[1]*t;
            if (t > 0.3f && t < best && fabsf(X - side*2.6f) < 0.22f && Y > -4 && Y < s->high) { best = t; c[0] = 0.16f; c[1] = 0.13f; c[2] = 0.11f; }
        }
    *z = best;
}


// Coordinates are output-pixel centers. A translating rear assembly follows
// the camera at a fixed range. The step in road space is independent of bob.
enum { PARKED, TRACK, SWERVE, CASES };
static const char *sceneID[] = { "C00_static", "C01_fast", "C02_lateral" };
typedef struct { float at; int x, y; } Pose;
// Selected once before dispatch. Zero keeps the original three scenes.
static int probe;
static float rearAdvance(void) { return probe==2 ? 3.10f : 2.85f; }
static Pose pose(int test, int n) {
    if (probe) {
        static const int train[]={-60,-32,0,32,60,32,0,-32}, blind[]={68,34,-4,-32,-68,-36,2,32};
        static const int lift[]={-8,0,8,0}, bounce[]={10,0,-6,0};
        return (Pose){(probe==2?11.7f:0.f)+rearAdvance()*n,
            OW/2+(probe==2?blind:train)[(n+8)%8], 690+(probe==2?bounce:lift)[(n+4)%4]};
    }
    // Even displacements keep the analytic half-step on the pixel lattice.
    static const int dx[] = {-72,-48,-24,0,24,48,72,48,24,0,-24,-48};
    static const int dy[] = {-6,0,6,0};
    return (Pose){ test == PARKED ? 0 : STEP*n,
        OW/2 + (test == SWERVE ? dx[(n+12)%12] : 0),
        690 + (test == SWERVE ? dy[(n+4)%4] : 0) };
}
static Pose middle(Pose a, Pose b) {
    return (Pose){(a.at+b.at)*0.5f, (a.x+b.x)/2, (a.y+b.y)/2};
}
enum { AIR, PANEL, GLASS, LAMP, PLATE, BUMPER };
static float margin(float u, float v) {
    const float x = fabsf(u), side = fminf(220,145+(v+160)*0.48f);
    return fminf(side-x,fminf(v+160,168-v-0.45f*fmaxf(0,x-174)));
}
static int material(float u, float v) {
    if (margin(u,v) <= 0) return AIR;
    const float x = fabsf(u);
    if (v >= 108) return BUMPER;
    if (v >= -142 && v < -40 && x < 127+(v+142)*0.39f) return GLASS;
    if (v >= -15 && v < 25 && x > 107 && x < 192) return LAMP;
    if (v >= 42 && v < 84 && x < 65) return PLATE;
    return PANEL;
}
// A partially occluded oblique wheel disc. Rotation is an authored stress
// signal, with a chosen angle per metre. Body clips the upper part of the rim.
static int wheel(float u,float v) {
    if (v<134 || v>222 || fabsf(fabsf(u)-180)>31 || margin(u,v)>0) return 0;
    const float x=(fabsf(u)-180)/31, y=(v-178)/44;
    return x*x+y*y<=1 ? (u<0?-1:1) : 0;
}
static void spin(int side,float u,float v,float distance,float *x,float *y) {
    const float a=side*distance*0.25f, c=cosf(a), s=sinf(a);
    const float i=(u-side*180)/31, j=(v-178)/44;
    *x=side*180+31*(i*c-j*s); *y=178+44*(i*s+j*c);
}
static BOOL glint(Pose p,float u,float v) {
    return v>=-114 && v< -58 && fabsf(u-92*sinf(.31f*p.at)-.55f*(v+86))<6;
}
#ifdef CROSS_PAIR
// Same analytic scene for color, visibility and velocity. The left pair
// crosses in opposite directions. The right lane has an oncoming vehicle,
// a matched-pace neighbor, and a slim moving antenna. The colored wires
// test subpixel aliasing when a full-resolution static part misses depth.
// A reference pixel counts as object interior only if all 4 samples agree.
enum { EMPTY_X, CROSSING, CONTRARY, APPROACH, FIXED, SLIDE, WIRE, PULSE,
       MISSED, REAR_X, OUT_X, REVEAL_X, EDGE_X, OCCLUDED_X, XR };
static const char *xnames[]={"","cross","contrary","approach","fixed","slide",
    "wire","pulse","missing_mv","bumper_in","bumper_out","reveal","aa_edge","new_road"};
typedef struct { float z,dx,dy; int id; } Hit;
static Hit traffic(Pose p,float x,float y) {
    if (y<568 || y>963 || (x>746 && x<1185)) return (Hit){0};
    const float t=p.at/STEP-20;
    if (x<746) {
        const float u=x-(526+32*t), v=y-(799+3*t);
        const float r=x-(550-24*t), s=y-(871-2*t);
        if (fabsf(x-699.25f-0.43f*t)<1.45f && y>776 && y<925)
            return (Hit){3.8f,-0.43f,0,SLIDE};
        if (fabsf(r)<86 && fabsf(s)<47 &&
            (s> -25 || fabsf(r)<62))
            return (Hit){4.3f,24,2,CONTRARY};
        if (fabsf(u)<82 && fabsf(v)<58 &&
            (v> -37 || fabsf(u)<55))
            return (Hit){4.8f,-32,-3,CROSSING};
        return (Hit){0};
    }
    // A thin bar and a second bar under alternating light. Widths straddle
    // the render-grid pitch. Keep both bright enough to expose road leaks.
    if (x>1240 && x<1536 && y>=896 && y<936) {
        const int line=(int)((y-896)/5);
        const float center=898.5f+5*line;
        if (fabsf(y-center)<(line&2 ? .9f:.5f))
            return (Hit){2.95f,0,0,(line&1)?PULSE:WIRE};
    }
    if (x>1463 && x<1618 && y>759 && y<882 &&
        (y>784 || (x>1489 && x<1592))) return (Hit){3.1f,0,0,FIXED};
    // Relative approach exceeds camera advance. The near endpoint can
    // leave the field entirely. The history and midpoint remain analytic.
    const float z=5.1f+3.35f*(3-t), fx=.5f*OW/LENS, cy=.5f*OH-DOWN*fx;
    if (z>0 && fabsf((x-.5f*OW)*z/fx-1.97f)<.54f &&
        fabsf((y-cy)*z/fx-1.52f)<.45f) {
        const float d=-3.35f/(z+3.35f);
        const int id=(y-cy)*z/fx>1.93f ? MISSED:APPROACH;
        return (Hit){z,(x-.5f*OW)*d,(y-cy)*d,id};
    }
    return (Hit){0};
}
static void hue(Hit h,Pose p,float c[3]) {
    static const float rgb[][3]={{0},{237,15,27},{49,225,15},{244,30,163},{244,196,28},
        {35,36,246},{237,13,218},{245,36,14},{244,30,163}};
    const float g=h.id==PULSE ? .77f+.23f*cosf(p.at/STEP*3.14159265f) : 1;
    for(int k=0;k<3;++k) c[k]=rgb[h.id][k]*g/255;
}
#endif
static void surface(Pose p, float x, float y, float c[3], float *z) {
#ifdef CROSS_PAIR
    const Hit obj=traffic(p,x,y);
    if (obj.id) { *z=obj.z; hue(obj,p,c); return; }
#endif
    const float u = x-p.x, v = y-p.y;
    const int mat = material(u,v);
    if (mat == AIR) {
        const int side=probe?wheel(u,v):0;
        if (side) {
            float i,j; spin(side,u,v,-p.at,&i,&j);
            i=(i-side*180)/31; j=(j-178)/44;
            const float r2=i*i+j*j;
            const BOOL spoke=(fabsf(i)<.065f || (i>0 && fabsf(j)<.10f));
            const float tone=r2>.68f?11:(r2>.50f?178:(spoke?222:43));
            c[0]=c[1]=c[2]=tone/255; *z=5.65f; return;
        }
        const float halfW = 0.5f*OW;
        background(p.at,(p.x-halfW)*LENS*5.6f/halfW,(x-halfW)/halfW,(y-OH*0.5f)/halfW,c,z);
        return;
    }
    *z = 5.6f + fmaxf(-v-25,0)*0.009f;
    // The bright cyan fascia is deliberately distinct from neutral asphalt,
    // paint and shadow. The glass lines, split lamps and plate bars are analytic.
    float r=0, g=0, b=0;
    if (mat == BUMPER) { r=20; g=216; b=235; }
    if (mat == PANEL) {
        const float w = 12*sinf(0.047f*u)*cosf(0.064f*v);
        r=33+w; g=72+w; b=134+w;
        if (fabsf(v-32) < 2 || fabsf(v+31) < 1.5f) { r=15; g=23; b=32; }
    }
    if (mat == GLASS) {
        const float e = fmodf(v+142,17)<1.6f ? 34 : 0;
        r=12+e; g=26+e; b=40+e+0.25f*(v+142);
        if (fabsf(u)<46 && v < -135) { r=250; g=26; b=9; }
    }
    if (mat == LAMP) {
        r=245; g=24; b=15;
        if (fabsf(v-5)<2 || fabsf(fabsf(u)-152)<2) { r=48; g=8; b=6; }
    }
    if (mat == PLATE) {
        const BOOL ink=fabsf(u)<54 && v>49 && v<77 && fmodf(u+54,15)<6;
        r=ink?19:234; g=ink?22:232; b=ink?28:206;
    }
    // Lighting slides across the glass. Motion vectors follow the glass.
    if (probe && glint(p,u,v)) { r=218; g=236; b=251; }
#ifdef REAR_CHROME
    // Repeating polished ribs and recessed grooves. The second strip
    // reflects a changing light as the vehicle swings across the view.
    const int strip=v>=-87;
    const float h=v+129-42*strip;
    if (fabsf(u)<110 && h>=0 && h<36) {
        const float d=u<0?fmodf(u+112,11)-5:fmodf(h,12)-6;
        const float gain=strip?112+60*cosf(.051f*(p.x-OW/2)+.033f*(u<0?u:v)):144;
        const float shine=fabsf(d)<1?gain:0;
        r=g=b=u<0?40+shine:213-shine;
    }
#endif
    c[0]=r/255; c[1]=g/255; c[2]=b/255;
}
// Render A, M and B independently. No generator input or score is made by
// averaging the endpoint images. Only M's region of interest needs shading.
enum { RX=300, TOP=185, BOTTOM=354, RW=2*RX, RH=TOP+BOTTOM };
static uint8_t *paint(Pose p, BOOL reference) {
    uint8_t *rgba=malloc(OW*OH*4); assert(rgba);
    const int left=reference?p.x-RX:0, top=reference?p.y-TOP:0;
    const int width=reference?RW:OW, height=reference?RH:OH;
    assert(left>=0 && top>=0 && left+width<=OW && top+height<=OH);
    dispatch_apply(height,dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0),^(size_t row) {
        const int y=top+(int)row;
        for (int x=left; x<left+width; ++x) {
            float sum[3]={0};
            for (int i=0; i<4; ++i) {
                float c[3], z;
                surface(p,x+0.25f+0.5f*(i&1),y+0.25f+0.5f*(i>>1),c,&z);
                for (int j=0;j<3;++j) sum[j]+=c[j];
            }
            uint8_t *o=rgba+4*(y*OW+x);
            for (int j=0;j<3;++j) o[j]=(uint8_t)(255*fminf(1,sum[j]*0.25f)+0.5f);
            o[3]=255;
        }
    });
    return rgba;
}
// Reproject a static world point into a second camera. The input and output
// are continuous full-resolution pixel coordinates, before render-grid scaling.
static void project(float x,float y,float z,float dz,float *px,float *py) {
    const float halfW=0.5f*OW;
    float d[3]; ray((x-halfW)/halfW,(y-OH*0.5f)/halfW,d);
    const float Y=d[1]*z, Z=d[2]*z+dz, den=Z+DOWN*Y;
    *px=halfW + halfW*d[0]*z*(1+DOWN*DOWN)/(den*LENS);
    *py=OH*0.5f + halfW*(Y-DOWN*Z)/(den*LENS);
}
static struct shot input(id<MTLDevice> dev, Pose p, Pose prev, const uint8_t *rgba) {
    float *depth=malloc(DW*DH*sizeof *depth), (*mv)[2]=malloc(DW*DH*sizeof *mv);
    assert(depth && mv);
    dispatch_apply(DH,dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0),^(size_t row) {
        for (int j=0;j<DW;++j) {
            const int i=(int)row*DW+j;
            const float x=(j+0.5f)*OW/DW, y=(row+0.5f)*OH/DH;
            float c[3], z, px=x, py=y;
            surface(p,x,y,c,&z);
            z=fminf(z,0.9f*FARP);
            depth[i]=NEARP*(FARP-z)/(z*(FARP-NEARP));
#ifdef CROSS_PAIR
            const Hit obj=traffic(p,x,y);
            if (obj.id) { px+=obj.dx; py+=obj.dy; }
            else
#endif
            if (material(x-p.x,y-p.y)!=AIR) { px+=prev.x-p.x; py+=prev.y-p.y; }
            else if (probe && wheel(x-p.x,y-p.y)) {
                spin(x<p.x?-1:1,x-p.x,y-p.y,prev.at-p.at,&px,&py);
                px+=prev.x; py+=prev.y;
            }
            else if (p.at!=prev.at) project(x,y,z,p.at-prev.at,&px,&py);
            mv[i][0]=(px-x)*DW/OW; mv[i][1]=(py-y)*DH/OH;
#ifdef CROSS_PAIR
            if (obj.id==MISSED) mv[i][0]=mv[i][1]=65504;
#endif
        }
    });
    struct shot q={texture(dev,OW,OH,MTLPixelFormatRGBA8Unorm,rgba,4),
                   texture(dev,DW,DH,MTLPixelFormatR32Float,depth,4),
                   texture(dev,DW,DH,MTLPixelFormatRG32Float,mv,8)};
    free(depth); free(mv); return q;
}


// Membership is derived solely from geometry at pixel centers, never G.
// R07/R08 overlap intentionally. R09/R10 isolate exposed endpoint footprints.
enum { BODY, WINDOW, LIGHTS, TAG, INNER, OUTER, STRIP, REVEAL, TRAIL, ENTER, FASCIA, REGIONS };
static const char *regionID[] = {"R01_body","R02_glass","R03_lamps","R04_plate",
    "R05_bumper_in","R06_bumper_out","R07_strip","R08_reveal","R09_trail","R10_enter","R11_fascia"};
#define BIT(k) (1u<<(k))
static unsigned regions(Pose a,Pose m,Pose b,float u,float v) {
    const int id=material(u,v);
    const float d=margin(u,v), x=m.x+u, y=m.y+v;
    unsigned mask=0;
    if (id==PANEL && d>10) mask|=BIT(BODY);
    if (id==GLASS) mask|=BIT(WINDOW);
    if (id==LAMP) mask|=BIT(LIGHTS);
    if (id==PLATE) mask|=BIT(TAG);
    if (id==BUMPER && d>6) mask|=BIT(FASCIA);
    if (v>=110 && fabsf(d)<=6) mask|=d>0?BIT(INNER):BIT(OUTER);
    if (v>=180 && fabsf(u)<190) mask|=BIT(STRIP);
    if (v>=95 && d < -1) {
        // Which actual ground samples M sees behind the departing bumper
        // were hidden by the car in A and visible in B? Reject offscreen B,
        // silhouette antialiasing and the lanes of the posts beside the road.
        float rayM[3], ax,ay,bx,by;
        ray((x-OW*0.5f)/(OW*0.5f),(y-OH*0.5f)/(OW*0.5f),rayM);
        const float z=2.1f/rayM[1];
        project(x,y,z,m.at-a.at,&ax,&ay); project(x,y,z,m.at-b.at,&bx,&by);
        if (fabsf(rayM[0]*z)<2.25f && ax>=1 && ax<OW-1 && ay>=1 && ay<OH-1 &&
            bx>=1 && bx<OW-1 && by>=1 && by<OH-1 &&
            margin(ax-a.x,ay-a.y)>2 && margin(bx-b.x,by-b.y)<-2) mask|=BIT(REVEAL);
    }
    if (v>=-30 && fabsf(d)<24) {
        const float da=margin(x-a.x,y-a.y), db=margin(x-b.x,y-b.y);
        if (d < -1 && fmaxf(da,db)>1) mask|=BIT(TRAIL);
        if (d > 1 && fminf(da,db)<-1) mask|=BIT(ENTER);
    }
    return mask;
}
typedef struct {
    uint64_t n, bins[256], candidates, ghosts, leaks, linked, sideN, sideGhosts;
    uint64_t paintN, paintMiss, bandN, bandMiss;
    double am,bm,ab,blend,gm,ga,gb,temporal,peakMAE;
    int peakPair;
} Stats;
typedef struct { unsigned mask; int16_t error[3]; } Previous;
static int error3(const uint8_t *a,const uint8_t *b) {
    return abs(a[0]-b[0])+abs(a[1]-b[1])+abs(a[2]-b[2]);
}
static int cyan(const uint8_t *p) { return (p[1]<p[2]?p[1]:p[2])-p[0]; }
static double rate(uint64_t n,uint64_t total) { return total?100.0*n/total:-1; }
static int p95(const Stats *s) {
    uint64_t n=0;
    for (int i=0;i<256;++i) { n+=s->bins[i]; if (20*n>=19*s->n) return i; }
    return 255;
}
// A ghost is a generated pixel closer to a clearly wrong endpoint by at
// least half that endpoint's error. Count each eligible endpoint separately.
// Temporal MAE is |(G-M)_t - (G-M)_(t-1)|, in bumper-local coordinates,
// restricted to pixels belonging to that same region on both midpoints.
static void score(Stats *stats,Previous *prev,int pair,Pose a,Pose m,Pose b,
                  const uint8_t *A,const uint8_t *M,const uint8_t *B,const uint8_t *G) {
    uint64_t startN[REGIONS]; double startError[REGIONS];
    for (int k=0;k<REGIONS;++k) { startN[k]=stats[k].n; startError[k]=stats[k].gm; }
    for (int v=-TOP;v<BOTTOM;++v) for (int u=-RX;u<RX;++u) {
        Previous *old=prev+(v+TOP)*RW+u+RX;
        const unsigned bits=regions(a,m,b,u+0.5f,v+0.5f);
        if (!bits) { old->mask=0; continue; }
        const int i=4*((m.y+v)*OW+m.x+u);
        const uint8_t *pa=A+i,*pm=M+i,*pb=B+i,*pg=G+i;
        const int am=error3(pa,pm), bm=error3(pb,pm), gm=error3(pg,pm),
                  ga=error3(pg,pa), gb=error3(pg,pb), ab=error3(pa,pb);
        int mix2=0, change=0;
        for (int c=0;c<3;++c) {
            mix2+=abs(pa[c]+pb[c]-2*pm[c]);
            const int err=pg[c]-pm[c];
            change+=abs(err-old->error[c]); old->error[c]=(int16_t)err;
        }
        for (int k=0;k<REGIONS;++k) if (bits & BIT(k)) {
            Stats *s=stats+k;
            s->n++; s->am+=am; s->bm+=bm; s->ab+=ab; s->blend+=0.5*mix2;
            s->gm+=gm; s->ga+=ga; s->gb+=gb; s->bins[(gm+1)/3]++;
            if (am>=3*32) { ++s->candidates; s->ghosts+=2*ga<am; }
            if (bm>=3*32) { ++s->candidates; s->ghosts+=2*gb<bm; }
            // Beyond the flat section the road passes the sloping flank.
            // Count both endpoints independently, as in the whole strip.
            if (k==OUTER && fabsf(u+0.5f)>174.0f) {
                s->sideN+=(am>=96)+(bm>=96);
                s->sideGhosts+=(am>=96 && 2*ga<am)+(bm>=96 && 2*gb<bm);
            }
            // Label challenging center pixels from geometry and the three
            // independent renders. A dash remains bright in the middle
            // then disappears. A dark band can pass between two samples
            // of equally bright lane paint. An endpoint hold fails at
            // least one class, including a hold chosen by screen contrast.
            if (k==OUTER && fabsf(u+0.5f)<=174.0f) {
                if (am<=18 && bm>=96 && pm[1]>=pb[1]+32) {
                    ++s->paintN;
                    s->paintMiss+=gm>36;
                }
                if (ab<=12 && am>=96 && bm>=96 && pa[1]>=pm[1]+32 && pb[1]>=pm[1]+32) {
                    ++s->bandN;
                    s->bandMiss+=gm>36;
                }
            }
            if (k==INNER) s->leaks+=cyan(pg)<96;
            if (k==OUTER) s->leaks+=cyan(pg)>96;
            if (old->mask & BIT(k)) { ++s->linked; s->temporal+=change; }
        }
        old->mask=bits;
    }
    for (int k=0;k<REGIONS;++k) if (stats[k].n>startN[k]) {
        const double mae=(stats[k].gm-startError[k])/(3.0*(stats[k].n-startN[k]));
        if (!startN[k] || mae>stats[k].peakMAE) { stats[k].peakMAE=mae; stats[k].peakPair=pair; }
    }
}
// Scan from car to road normal to the flat bottom and the two straight sides.
// A secondary drop separated by >=3 px is a doubled edge. A lone shifted or
// missing edge has its own counter. Verify the detector on truth and a known
// double image (unwarped half blend), using exactly the same profiles as G.
typedef struct { unsigned n, duplicate, shifted, missing, control; } Edge;
static int edge_signal(const uint8_t *p,const uint8_t *other,int i) {
    // Only positive cyan marks the bumper. A neutral road meeting a yellow
    // stripe is a drop in signed cyan, but neither pixel is a bumper.
    const int signal = other ? (cyan(p+i)+cyan(other+i))/2 : cyan(p+i);
    return signal > 0 ? signal : 0;
}
static int peak(const uint8_t *p,const uint8_t *other,int origin,int stride,int *where) {
    int d[33], best=0;
    for (int j=0;j<33;++j) {
        const int at=origin+(j-16)*stride;
        d[j]=edge_signal(p,other,at-stride)-edge_signal(p,other,at+stride);
        if (d[j]>d[best]) best=j;
    }
    *where=best-16;
    if (d[best]<48) return 0;
    for (int j=0;j<33;++j) if (abs(j-best)>=3 && d[j]>=48) return 2;
    return 1;
}
static void profile(Edge *e, const uint8_t *A,const uint8_t *M,const uint8_t *B,const uint8_t *G,
                    int x,int y,int step) {
    int truth, actual, blend;
    const int i=4*(y*OW+x);
    if (peak(M,NULL,i,4*step,&truth)!=1 || abs(truth)>1) {
        fprintf(stderr,"Invalid synthetic edge reference x=%d y=%d step=%d at=%d\n",x,y,step,truth); exit(2);
    }
    const int n=peak(G,NULL,i,4*step,&actual);
    ++e->n; e->missing+=n==0; e->duplicate+=n==2;
    e->shifted+=n==1 && abs(actual-truth)>2;
    e->control+=peak(A,B,i,4*step,&blend)==2;
}
static void contours(Edge *e,Pose m,const uint8_t *A,const uint8_t *M,const uint8_t *B,const uint8_t *G) {
    for (int u=-145;u<=145;u+=2) profile(e,A,M,B,G,m.x+u,m.y+168,OW);
    for (int v=115;v<140;++v) {
        profile(e+1,A,M,B,G,m.x-221,m.y+v,-1);
        profile(e+1,A,M,B,G,m.x+220,m.y+v,1);
    }
}


// Loose synthetic smoke budgets, not a performance claim or a tuned baseline.
// All mean errors are RGB code levels per channel. An unavailable rate is -1.
// R05/R06 use the cyan marker as a class test independent of luma agreement.
static BOOL report(const char *config,int test,Stats *s,Edge *edge,BOOL quality) {
    static const double limit[REGIONS]={12,18,26,26,60,60,32,45,65,65,15};
    BOOL ok=YES;
    for (int k=0;k<REGIONS;++k) {
        const Stats *r=s+k;
        const BOOL footprint=k==TRAIL || k==ENTER;
        const BOOL required=footprint ? test==SWERVE : k!=REVEAL || test!=PARKED;
        if (!r->n) {
            printf("region cfg=%s case=%s id=%s n=0 status=%s\n",config,sceneID[test],regionID[k],required?"EMPTY":"NA");
            if (required) ok=NO;
            continue;
        }
        const double d=3.0*r->n, gm=r->gm/d, temporal=r->linked?r->temporal/(3.0*r->linked):-1;
        const double leak=(k==INNER || k==OUTER)?rate(r->leaks,r->n):-1;
        const BOOL coverage=!required || (r->n>=100 && (footprint || r->linked>0));
        if (test==PARKED && (r->am!=0 || r->bm!=0)) {
            fprintf(stderr,"Static input/reference mismatch in %s\n",regionID[k]); exit(2);
        }
        const double cap=test==PARKED?3:limit[k];
        const BOOL good=gm<=cap && temporal<=1.6*cap && leak<=35;
        printf("region cfg=%s case=%s id=%s n=%llu A_M=%.3f B_M=%.3f A_B=%.3f mix_M=%.3f G_M=%.3f G_A=%.3f G_B=%.3f p95=%d worst_MAE=%.3f pair=%d temporal=%.3f links=%llu ghost_pct=%.3f eligible=%llu leak_pct=%.3f status=%s\n",
            config,sceneID[test],regionID[k],(unsigned long long)r->n,r->am/d,r->bm/d,r->ab/d,r->blend/d,
            gm,r->ga/d,r->gb/d,p95(r),r->peakMAE,r->peakPair,temporal,(unsigned long long)r->linked,rate(r->ghosts,r->candidates),
            (unsigned long long)r->candidates,leak,!coverage?"EMPTY":!quality?"INFO":good?"ok":"FAIL");
        if (!coverage || (quality && !good)) ok=NO;
        if (quality && REAR_LAMP==2 && test==TRACK && k==OUTER) {
            const BOOL enough=r->sideN>=300 && r->candidates>=1000;
            const BOOL clear=3*r->sideGhosts<r->sideN && 3*r->ghosts<r->candidates;
            printf("bumper sides=%llu/%llu all=%llu/%llu status=%s\n",
                (unsigned long long)r->sideGhosts,(unsigned long long)r->sideN,
                (unsigned long long)r->ghosts,(unsigned long long)r->candidates,
                !enough?"EMPTY":clear?"ok":"FAIL");
            if (!enough || !clear) ok=NO;
            const uint64_t count=r->candidates-r->sideN, misses=r->ghosts-r->sideGhosts;
            const BOOL coverage=count>=1000 && r->paintN>=64 && r->bandN>=64;
            // Keep each grid below one fifth. Standard also has enough
            // fully covered pixels for a separate check on each feature.
            const BOOL stable=5*misses<count && (DW!=1280 ||
                (20*misses<count && 5*r->paintMiss<r->paintN && 5*r->bandMiss<r->bandN));
            printf("bumper center=%llu/%llu paint_error12=%llu/%llu band_error12=%llu/%llu status=%s\n",
                (unsigned long long)misses,(unsigned long long)count,
                (unsigned long long)r->paintMiss,(unsigned long long)r->paintN,
                (unsigned long long)r->bandMiss,(unsigned long long)r->bandN,
                !coverage?"EMPTY":stable?"ok":"FAIL");
            if (!coverage || !stable) ok=NO;
        }
    }
    // A well tracked plate and two lamps must beat simple screen substitution.
    // The static case intentionally has no such improvement available.
    if (test==SWERVE) {
        const double base=fmin(s[TAG].blend+s[LIGHTS].blend,
            fmin(s[TAG].am+s[LIGHTS].am,s[TAG].bm+s[LIGHTS].bm));
        const double ratio=base>0?(s[TAG].gm+s[LIGHTS].gm)/base:INFINITY;
        printf("tracking cfg=%s case=%s lamp_plate_ratio=%.4f status=%s\n",
            config,sceneID[test],ratio,!quality?"INFO":ratio<0.8?"ok":"FAIL");
        if (!(base>0) || (quality && !(ratio<0.8))) ok=NO;
    }
    for (int j=0;j<2;++j) {
        const Edge e=edge[j];
        const BOOL control=e.n && (test==SWERVE ? 10*e.control>=9*e.n : e.control==0);
        const BOOL good=5*e.duplicate<e.n && 2*(e.missing+e.shifted+e.duplicate)<e.n;
        printf("edge cfg=%s case=%s id=%s n=%u double_pct=%.3f missing_pct=%.3f shifted_pct=%.3f mix_double_pct=%.3f status=%s\n",
            config,sceneID[test],j?"E02_sides":"E01_lower",e.n,rate(e.duplicate,e.n),rate(e.missing,e.n),
            rate(e.shifted,e.n),rate(e.control,e.n),!control?"BAD_CONTROL":!quality?"INFO":good?"ok":"FAIL");
        if (!control || (quality && !good)) ok=NO;
    }
    return ok;
}
// Separate per-pair denominators. Neither selection nor temporal support uses G.
enum { P_PL, P_PR, P_GL, P_GI, P_BI, P_BO, P_BA, P_WL, P_WR, P_WA, P_LA, P_GA, P_RIM, P_NP };
static const char *probeID[P_NP]={"P01_plate","P02_prior_plate","P03_glass","P04_glint",
    "P05_inner","P06_outer","P07_prior_bumper","P08_left","P09_right","P10_prior_wheel","P11_lamps",
    "P12_prior_glint","P13_tire_out"};
typedef struct {
    int n,ea,eb,ha,hb,eligible,ghost,unique,hit,links,spikes,jumps;
    double am,bm,mix,gm,dt;
} ProbeRow;
static BOOL probeScore(const char *cfg, BOOL full, Previous *prev, int pair, BOOL first,
                       Pose a,Pose m,Pose b,const uint8_t *A,const uint8_t *M,
                       const uint8_t *B,const uint8_t *G,ProbeRow *inspect) {
    ProbeRow rows[P_NP]={0};
    Previous *before=prev+(pair&1)*RW*RH, *now=prev+((pair+1)&1)*RW*RH;
    memset(now,0,sizeof(*now)*RW*RH);
    for (int j=-TOP;j<BOTTOM;++j) for (int i=-RX;i<RX;++i) {
        const float u=i+.5f,v=j+.5f, ax=u+m.x-a.x,ay=v+m.y-a.y,bx=u+m.x-b.x,by=v+m.y-b.y;
        const int mat=material(u,v), prior=material(ax,ay), side=wheel(u,v);
        const float d=margin(u,v);
        unsigned mask=0;
        if (mat==PLATE) mask|=BIT(P_PL);
        if (prior==PLATE && mat!=PLATE && material(bx,by)!=PLATE) mask|=BIT(P_PR);
        if (mat==GLASS) mask|=BIT(P_GL);
        const BOOL ga=glint(a,ax,ay), gmLight=glint(m,u,v), gb=glint(b,bx,by);
        if (ga || gmLight || gb) mask|=BIT(P_GI);
        if (ga && !gmLight && !gb) mask|=BIT(P_GA);
        if (mat==AIR && !side && v>=168) {
            const float wx=(fabsf(u)-180)/31, wy=(v-178)/44;
            if (wx*wx+wy*wy<=1.21f) mask|=BIT(P_RIM);
        }
        if (v>=110 && fabsf(d)<=6 && !side) mask|=d>0?BIT(P_BI):BIT(P_BO);
        if (mat==AIR && !side && d< -1 && material(bx,by)==AIR && !wheel(bx,by)) {
            if (prior==BUMPER) mask|=BIT(P_BA);
            if (wheel(ax,ay)) mask|=BIT(P_WA);
        }
        if (side) mask|=side<0?BIT(P_WL):BIT(P_WR);
        if (mat==LAMP) mask|=BIT(P_LA);
        if (!mask) continue;
        // Use body-local residuals, rotating with each wheel. Its old texel may be
        // occluded by the body, in which case its region bit will be absent.
        float pu=u,pv=v;
        if (side) spin(side,u,v,a.at-b.at,&pu,&pv);
        const int col=(int)floorf(pu)+RX,row=(int)floorf(pv)+TOP;
        if (col<0 || col>=RW || row<0 || row>=RH) exit(2);
        const Previous *old=&before[row*RW+col];
        Previous *cur=&now[(j+TOP)*RW+i+RX];
        cur->mask=mask;
        const int at=4*((m.y+j)*OW+m.x+i);
        const uint8_t *pa=A+at,*pm=M+at,*pb=B+at,*pg=G+at;
        const int am=error3(pa,pm),bm=error3(pb,pm),gm=error3(pg,pm);
        const BOOL ea=am>=96,eb=bm>=96,ha=ea && 2*error3(pg,pa)<am,hb=eb && 2*error3(pg,pb)<bm;
        int twice=0,change=0;
        for (int c=0;c<3;++c) {
            twice+=abs(pa[c]+pb[c]-2*pm[c]);
            cur->error[c]=pg[c]-pm[c];
            change+=abs(cur->error[c]-old->error[c]);
        }
        for (int k=0;k<P_NP;++k) if (mask&BIT(k)) {
            ProbeRow *r=&rows[k];
            ++r->n; r->spikes+=(gm>=192); r->am+=am; r->bm+=bm; r->gm+=gm; r->mix+=.5*twice;
            r->ea+=ea; r->eb+=eb; r->ha+=ha; r->hb+=hb;
            r->eligible+=(ea||eb); r->ghost+=(ha||hb);
            if (ea && eb && twice>=192) { ++r->unique; r->hit+=gm<=48; }
            if (old->mask&BIT(k)) { ++r->links; r->jumps+=(change>=96); r->dt+=change; }
        }
    }
    if (inspect) memcpy(inspect,rows,sizeof rows);
    BOOL ok=YES;
    for (int k=0;k<P_NP;++k) {
        const ProbeRow r=rows[k];
        const BOOL motion=k==P_PL || k==P_LA || k==P_BI || k==P_WL || k==P_WR;
        const BOOL tracked=motion || k==P_GL;
        const double base=fmin(r.mix,fmin(r.am,r.bm)), den=3.*r.n;
        // A nearly stationary glint can leave only three 12-pixel rows.
        const BOOL supported=r.n>=(k==P_GA?24:64) && (!tracked || first || r.links>=64) &&
            (!motion || (r.eligible>=64 && base>0));
        // Gross substitution guard only. Calibrate temporal and appearance
        // tolerances on development data before unsealing the other path.
        const BOOL better=!full || !motion || r.gm<base;
        if (!inspect) printf("probe cfg=%s case=%s pair=%d id=%s n=%d A_M=%.3f B_M=%.3f mix_M=%.3f G_M=%.3f"
               " prior=%d/%d future=%d/%d ghost_any=%d/%d midpoint_hit=%d/%d spikes=%d temporal=%.3f links=%d jumps=%d status=%s\n",
               cfg,sceneID[SWERVE],pair,probeID[k],r.n,den?r.am/den:-1,den?r.bm/den:-1,
               den?r.mix/den:-1,den?r.gm/den:-1,r.ha,r.ea,r.hb,r.eb,r.ghost,r.eligible,
               r.hit,r.unique,r.spikes,r.links?r.dt/(3.*r.links):-1,r.links,r.jumps,
               !supported?"EMPTY":!better?"FAIL":full&&motion?"ok":"INFO");
        if (!supported || !better) ok=NO;
    }
    return ok;
}

// R02 horizontal defroster lines. At a fixed screen column, sample the
// same ridge at its A, midpoint and B heights. Green has no blue ramp.
// Count errors >= 1/4 of the measured step, halfway to a half-strength copy.
typedef struct { int n, prior, lost, future, twins; } GlassRows;
static void glassRow(GlassRows *r,int lo,int hi,int x,int y,int z) {
    const int d=hi-lo;
    ++r->n;
    r->prior+=4*abs(x-lo)>=d;
    r->lost+=4*abs(y-hi)>=d;
    r->future+=4*abs(z-lo)>=d;
    r->twins+=4*abs(2*x-hi-lo)<=d && 4*abs(2*z-hi-lo)<=d;
}
static BOOL glassGood(GlassRows r) {
    // Fail each pair independently at one stripe's worth of errors in five.
    return r.n>0 && 5*r.prior<r.n && 5*r.lost<r.n && 5*r.future<r.n;
}
static BOOL glassDetail(const char *cfg,BOOL full,int n,unsigned *turns,Pose a,Pose m,Pose b,
                        const uint8_t *A,const uint8_t *M,const uint8_t *B,const uint8_t *G) {
    GlassRows r={0}, half={0}, flat={0}, holdA={0}, holdB={0};
    enum { GLASS_RX=104, GLASS_LINES=5, GLASS_SAMPLES=2*GLASS_RX*GLASS_LINES*2 };
    const int da=4*((a.y-m.y)*OW+a.x-m.x), db=4*((b.y-m.y)*OW+b.x-m.x);
    if (da!=-db || abs(a.y-m.y)<2 || abs(a.y-m.y)>5 || abs(a.x-m.x)>20) {
        fprintf(stderr,"Glass sample geometry changed pair=%d\n",n); return NO;
    }
    int lit=0;
    // Five interior lines, including their antialiased second row. Stay
    // inside the window at all three poses and clear of the high brake lamp.
    for (int line=1;line<=GLASS_LINES;++line) for (int j=0;j<2;++j) for (int u=-GLASS_RX;u<GLASS_RX;++u) {
        const int v=-142+17*line;
        const int p=4*((m.y+v+j)*OW+m.x+u)+1, i=p+4*(a.y-m.y)*OW, k=2*p-i;
        // A single glint subsample exceeds the unlit green maximum (26+34).
        // Exclude both screen and motion-aligned taps. P04/P12 score lighting.
        BOOL light=NO;
        for (int t=-1;t<=1;++t) {
            const int q=p+t*(i-p);
            light |= A[q]>60 || M[q]>60 || B[q]>60 || A[q+da]>60 || B[q+db]>60;
        }
        if (probe && light) { ++lit; continue; }
        const int lo=M[i], hi=M[p];
        if (hi<=lo || M[k]!=lo || A[i]!=hi || B[k]!=hi || A[k]!=lo || B[i]!=lo ||
            A[p]!=lo || B[p]!=lo) { fprintf(stderr,"Invalid glass control pair=%d\n",n); return NO; }
        glassRow(&r,lo,hi,G[i],G[p],G[k]);
        if (!cfg) {
            glassRow(&half,lo,hi,(A[i]+B[i]+1)/2,hi,(A[k]+B[k]+1)/2);
            glassRow(&flat,lo,hi,lo,lo,lo);
            glassRow(&holdA,lo,hi,A[i],A[p],A[k]);
            glassRow(&holdB,lo,hi,B[i],B[p],B[k]);
        }
    }
    const BOOL support=r.n+lit==GLASS_SAMPLES && 2*r.n>=GLASS_SAMPLES && (!probe || lit>0);
    if (!cfg) return support && glassGood(r) && !r.prior && !r.lost && !r.future &&
        half.twins==r.n && half.prior==r.n && half.future==r.n && !half.lost && !glassGood(half) &&
        flat.lost==r.n && !flat.prior && !flat.future && !glassGood(flat) &&
        holdA.prior==r.n && !holdA.future && !glassGood(holdA) &&
        holdB.future==r.n && !holdB.prior && !glassGood(holdB);
    const int dx=b.x-a.x, turn=dx*(a.x-pose(SWERVE,n-1).x)<0;
    if (turn) *turns |= dx>0?1u:2u;
    printf("glass cfg=%s case=%s pair=%d id=R02_lines dx=%d dy=%d reverse=%d n=%d light_skip=%d prior=%d mid_error=%d future=%d paired_half=%d status=%s\n",
        cfg,sceneID[SWERVE],n,dx,b.y-a.y,turn,r.n,lit,
        r.prior,r.lost,r.future,r.twins,!support?"EMPTY":!full?"INFO":glassGood(r)?"ok":"FAIL");
    return support && (!full || glassGood(r));
}

// sh fg-rear.sh --score-selftest [--probe holdout]. CPU only, before device
// creation. Independent histories exercise the normal accumulator and gates.
static int scorerChecks(void) {
    enum { STREAMS=5, SPAN=2*RW*RH };
    Previous *history=calloc(STREAMS*SPAN,sizeof *history);
    if (!history) return 2;
    int failures=0, unique=0, jumps=0, plateEA=0;
    double plateAM=0;
    int16_t last[42][130][3]={0};
    Pose a=pose(SWERVE,16);
    uint8_t *A=paint(a,NO);
    for (int n=16;n<=18;++n) {
        const Pose b=pose(SWERVE,n+1), m=middle(a,b);
        uint8_t *M=paint(m,YES), *B=paint(b,NO);
        if (!glassDetail(NULL,YES,n,NULL,a,m,b,A,M,B,M)) {
            fprintf(stderr,"scorer glass pair=%d\n",n); ++failures;
        }
        const uint8_t *g[STREAMS]={M,A,B,n==17?A:M,n==17?B:A};
        ProbeRow rows[STREAMS][P_NP];
        for (int i=0;i<STREAMS;++i) {
            const BOOL pass=probeScore(NULL,YES,history+i*SPAN,n,n==16,a,m,b,A,M,B,g[i],rows[i]);
            if ((pass!=NO)!=(g[i]==M)) {
                fprintf(stderr,"scorer gate pair=%d stream=%d\n",n,i); ++failures;
            }
        }
        for (int k=0;k<P_NP;++k) {
            const ProbeRow t=rows[0][k];
            unique+=t.unique;
            for (int i=0;i<STREAMS;++i) {
                const ProbeRow r=rows[i][k];
                BOOL ok=r.n>0 && r.n==t.n && r.links==t.links && r.ea==t.ea && r.eb==t.eb &&
                    r.eligible==t.eligible && r.unique==t.unique && r.am==t.am && r.bm==t.bm && r.mix==t.mix &&
                    r.ghost<=r.eligible && r.ghost<=r.ha+r.hb && r.ghost>=r.ha && r.ghost>=r.hb &&
                    r.ha<=r.ea && r.hb<=r.eb && r.jumps<=r.links;
                if (n==16) ok &= !r.links && !r.dt && !r.jumps;
                if (!i) ok &= !r.dt && !r.jumps;
                if (g[i]==M) ok &= !r.gm && !r.ghost && !r.spikes && r.hit==r.unique;
                else if (g[i]==A) ok &= r.gm==r.am && r.ha==r.ea && !r.hit;
                else ok &= r.gm==r.bm && r.hb==r.eb && !r.hit;
                if (!ok) { fprintf(stderr,"scorer pair=%d stream=%d id=%s\n",n,i,probeID[k]); ++failures; }
            }
        }
        // The rigid plate has identical local support. Entering and leaving
        // A in M,A,M must each cost exactly the middle pair's A-minus-M error.
        const ProbeRow p=rows[3][P_PL], swap=rows[4][P_PL];
        if (n==17) { plateAM=p.am; plateEA=p.ea; if (!p.spikes) ++failures; }
        if (n>16 && (p.links!=p.n || p.dt!=plateAM || p.jumps!=plateEA || !p.jumps)) {
            fprintf(stderr,"scorer plate transition pair=%d\n",n); ++failures;
        }
        // Independent signed residuals for A,B,A on the authored plate rectangle.
        int sum=0, count=0;
        for (int y=0;y<42;++y) for (int x=0;x<130;++x) {
            const int at=4*((m.y+42+y)*OW+m.x-65+x);
            int delta=0;
            for (int c=0;c<3;++c) {
                const int err=g[4][at+c]-M[at+c];
                delta+=abs(err-last[y][x][c]);
                last[y][x][c]=err;
            }
            if (n>16) { sum+=delta; count+=delta>=96; }
        }
        if (swap.n!=42*130 || swap.dt!=sum || swap.jumps!=count) {
            fprintf(stderr,"scorer ABA plate pair=%d\n",n); ++failures;
        }
        jumps+=swap.jumps;
        free(A); free(M); A=B; a=b;
    }
    free(A); free(history);
    if (!unique || !jumps || !plateEA) ++failures;
    printf("scorer case=%s streams=M,A,B,MAM,ABA midpoint_checks=%d mam_jumps_per_switch=%d aba_jumps=%d failures=%d %s\n",
           sceneID[SWERVE],unique,plateEA,jumps,failures,failures?"FAIL":"PASS");
    return failures?1:0;
}

typedef struct { struct maker gpu; Stats stats[REGIONS]; Edge edge[2]; Previous *prev; } Run;
static BOOL drive(Run *runs,int count,int test) {
    // 16 forward pairs span 41.6 m, beyond the road memory's 34 m startup.
    const int warm=test==PARKED?1:16, pairs=test==PARKED?3:12;
    for (int i=0;i<count;++i) {
        Run *r=runs+i;
        memset(r->stats,0,sizeof r->stats); memset(r->edge,0,sizeof r->edge);
        r->prev=calloc((probe?2:1)*RW*RH,sizeof *r->prev); assert(r->prev);
        r->gpu.now=0;
        for (int j=0;j<2;++j) memset(r->gpu.held[j].contents,0,HELD*4);
    }
    id<MTLDevice> dev=runs[0].gpu.dev;
    Pose a=pose(test,0);
    uint8_t *A=paint(a,NO);
    struct shot first=input(dev,a,pose(test,-1),A);
    BOOL ok=YES;
    unsigned turns=0;
    for (int n=0;n<warm+pairs;++n) @autoreleasepool {
        const Pose b=pose(test,n+1), m=middle(a,b);
        uint8_t *B=paint(b,NO), *M=n>=warm?paint(m,YES):NULL;
        struct shot second=input(dev,b,a,B);
        for (int i=0;i<count;++i) @autoreleasepool {
            Run *r=runs+i;
            const char *name=i?"road_off":"full";
            uint8_t *G=make(&r->gpu,first,second,1u|512u|(n==0?1024u:0u));
            if (!G) { fprintf(stderr,"MVFG failed at %s %s pair %d\n",name,sceneID[test],n); exit(2); }
            if (M) {
                if (i==0 && test!=PARKED) {
                    const uint32_t *history=r->gpu.held[r->gpu.now].contents;
                    if (!(history[0]&1u) || (history[0]&4u) || !history[1]) {
                        fprintf(stderr,"Unlinked ground/cut in %s pair %d\n",sceneID[test],n); ok=NO;
                    }
                }
                for (int j=3;j<OW*OH*4;j+=4) if (G[j]!=255) {
                    fprintf(stderr,"Invalid alpha in %s %s pair %d\n",name,sceneID[test],n); ok=NO; break;
                }
                if (test==SWERVE) ok &= glassDetail(name,i==0,n,&turns,a,m,b,A,M,B,G);
                if (probe) ok &= probeScore(name,i==0,r->prev,n,n==warm,a,m,b,A,M,B,G,NULL);
                else {
                    score(r->stats,r->prev,n,a,m,b,A,M,B,G);
                    contours(r->edge,m,A,M,B,G);
                }
            }
            free(G);
        }
        free(M); free(A); A=B; a=b; first=second;
    }
    free(A);
    if (test==SWERVE && turns!=3u) { fprintf(stderr,"Missing glass direction reversal\n"); ok=NO; }
    for (int i=0;i<count;++i) {
        if (!probe) ok &= report(i?"road_off":"full",test,runs[i].stats,runs[i].edge,i==0);
        free(runs[i].prev); runs[i].prev=NULL;
    }
    return ok;
}
#ifdef REAR_CHROME
static Pose chromePose(int move,int n) {
    static const int dx[]={-40,-22,0,24,40,50,42,26,4,-22,-40,-50};
    static const int dy[]={-8,0,8,12,6,-2,-8,-2,6,10,2,-4};
    const int j=(n+12)%12;
    return (Pose){move*STEP*n,OW/2+move*dx[j],690+move*dy[j]};
}
// Twice the signed ridge contrast relative to two shoulders, in body space.
static int chromeC(const uint8_t *img,Pose p,int x,int y,int horiz) {
    const int i=4*((p.y+y)*OW+p.x+x)+1, d=horiz?4*OW:4;
    if (img[i+2]!=255 || img[i-d+2]!=255 || img[i-4*d+2]!=255 || img[i+3*d+2]!=255) {
        fprintf(stderr,"Invalid chrome alpha\n"); exit(2);
    }
    return (horiz?-1:1)*(img[i-d]+img[i]-img[i-4*d]-img[i+3*d]);
}
static int chromeCase(struct maker gpu[2],int move) {
    struct Stat {
        int n,links,changed,lit,exc[2],pop[2],newExc,newPop,peak[2],jump[2],worst,pair;
        int prev[2][180],truth[180],hold[180],holdPop;
    } s[4]={0};
    const int warm=move?2:1, pairs=move?13:3; // One closed steering cycle including the seam.
    for (int k=0;k<2;++k) for (int j=0;j<2;++j) memset(gpu[k].held[j].contents,0,HELD*4);
    id<MTLDevice> dev=gpu[0].dev;
    Pose a=chromePose(move,0);
    uint8_t *A=paint(a,NO);
    struct shot first=input(dev,a,chromePose(move,-1),A);
    for (int n=0;n<warm+pairs;++n) @autoreleasepool {
        const Pose b=chromePose(move,n+1), m=middle(a,b);
        uint8_t *B=paint(b,NO), *M=n>=warm?paint(m,YES):NULL, *G[2];
        struct shot second=input(dev,b,a,B);
        for (int k=0;k<2;++k) {
            G[k]=make(gpu+k,first,second,n?513:1537);
            if (!G[k]) return 2;
        }
        if (M) for (int r=0;r<4;++r) for (int j=0;j<(r%2?60:180);++j) {
            const int h=r%2, x=h?10+4*(j%20):-96+11*(j/20);
            const int y=-129+42*(r/2)+(h?6+12*(j/20):8+j%20);
            const int ref=chromeC(M,m,x,y,h), ca=chromeC(A,a,x,y,h), cb=chromeC(B,b,x,y,h);
            if (ref<=0 || ca<=0 || cb<=0 || ((!move || r<2) && (ca!=ref || cb!=ref))) return 2;
            struct Stat *p=s+r;
            ++p->n; p->lit+=ca!=cb; p->links+=n>warm;
            // Compare signed G-M in car coordinates. Expected light changes cancel.
            const int span=n>warm?ref+p->truth[j]:2*ref;
            const int held=chromeC(A,m,x,y,h)-ref;
            if (n>warm && 8*abs(held-p->hold[j])>=span) ++p->holdPop;
            p->hold[j]=held; p->truth[j]=ref;
            int err[2], jump[2];
            for (int k=0;k<2;++k) {
                err[k]=chromeC(G[k],m,x,y,h)-ref;
                jump[k]=n>warm?abs(err[k]-p->prev[k][j]):0;
                p->prev[k][j]=err[k];
                if (abs(err[k])>p->peak[k]) p->peak[k]=abs(err[k]);
                if (jump[k]>p->jump[k]) p->jump[k]=jump[k];
                p->exc[k]+=4*abs(err[k])>=ref;
                p->pop[k]+=8*jump[k]>=span;
            }
            p->changed+=err[0]!=err[1];
            p->newExc+=4*abs(err[1])>=ref && 4*abs(err[0])<ref;
            p->newPop+=8*jump[1]>=span && 8*jump[0]<span;
            if (jump[1]-jump[0]>p->worst) { p->worst=jump[1]-jump[0]; p->pair=n; }
        }
        free(G[0]); free(G[1]); free(M); free(A); A=B; a=b; first=second;
    }
    free(A);
    int changed=0,bad=0,blind=0;
    for (int r=0;r<4;++r) {
        const struct Stat *p=s+r;
        const int count=r%2?60:180;
        if (p->n!=pairs*count || p->links!=(pairs-1)*count || (move && r>=2 && !p->lit)) return 2;
        changed+=p->changed; bad+=p->newExc+p->newPop;
        if (move && !p->holdPop) ++blind;
        if (!move && (p->changed || p->exc[0] || p->pop[0])) ++bad;
        printf("chrome move=%d strip=%s axis=%s n=%d links=%d changed=%d lit=%d peak=%.1f/%.1f jump=%.1f/%.1f exc=%d/%d pop=%d/%d new_exc=%d new_pop=%d hold_pop=%d worst_added=%.1f pair=%d\n",
            move,r<2?"fixed":"specular",r%2?"H":"V",p->n,p->links,p->changed,p->lit,
            .5*p->peak[0],.5*p->peak[1],.5*p->jump[0],.5*p->jump[1],p->exc[0],p->exc[1],
            p->pop[0],p->pop[1],p->newExc,p->newPop,p->holdPop,.5*p->worst,p->worst?p->pair:-1);
    }
    if (bad) return 1;
    if (move && (!changed || blind)) { fprintf(stderr,"Inconclusive chrome response changed=%d blind=%d\n",changed,blind); return 2; }
    return 0;
}
#endif
#ifdef TURN_V016_PAIR
// Independent pinhole scene. X,Y are coordinates on the zero-yaw image
// plane. Slats and letters stay in world space. Only the near panel moves.
enum { FOCAL=1100 };
typedef struct { float c,s,center,gain; int hud; } Turn;
static Turn viewAt(int dir,int mode,int t) {
    const float a=dir*t*0.045f; // t=-1,0,+1 are A, truth, B
    return (Turn){cosf(a),sinf(a),-dir*t*96,0.8f+(mode==1?t:mode==2?-t:0)*.2f,mode==3};
}
// Original 3x5 EXIT lettering. -1 outside the sign, 0 backing, 1 ink.
static int lettering(float x,float y) {
    static const unsigned rows[]={0xeaee,0x8a44,0xe444,0x8a44,0xeae4};
    if (x<0 || y<0 || x>=160 || y>=50) return -1;
    return (rows[(int)y/10]>>(15-(int)x/10))&1;
}
static int turnRay(Turn v,float x,float y,float *X,float *Y,float *z) {
    const float d=v.c-v.s*x/FOCAL;
    *X=(v.c*x+v.s*FOCAL)/d; *Y=y/d;
    const int layer=fabsf(*X-v.center)<48 && fabsf(*Y)<210 ? 4 :
        lettering(*X+470,*Y+230)>=0 ? 9 :
        fabsf(*Y)<310 && (int)floorf(*X+4096)%29<11 ? 12 : 22;
    *z=layer/d;
    return layer;
}
static struct shot turnFrame(id<MTLDevice> dev,Turn v,Turn prev,uint8_t *pic) {
    dispatch_apply(OH,dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0),^(size_t j) {
        for (int i=0;i<OW;++i) {
            float value=0;
            for (int s=0;s<4;++s) {
                const float x=i-OW/2+.25f+.5f*(s&1), y=(int)j-OH/2+.25f+.5f*(s>>1);
                float X,Y,z;
                const int layer=turnRay(v,x,y,&X,&Y,&z);
                const int hud=v.hud?lettering(x-240,y+155):-1;
                const int gray=layer==4?18:layer==9?(lettering(X+470,Y+230)?244:28):
                               layer==12?216:fabsf(Y)>310?132:82;
                value+=hud>=0?(hud?244:28):v.gain*gray;
            }
            uint8_t *q=pic+4*(j*OW+i);
            q[0]=q[1]=q[2]=(uint8_t)(.25f*value+.5f); q[3]=255;
        }
    });
    if (!dev) return (struct shot){0};
    float *depth=malloc(DW*DH*sizeof *depth), (*mv)[2]=malloc(DW*DH*sizeof *mv);
    assert(depth && mv);
    for (int j=0;j<DH;++j) for (int i=0;i<DW;++i) {
        const float x=(i+.5f)*OW/DW-OW/2, y=(j+.5f)*OH/DH-OH/2;
        float X,Y,z;
        if (turnRay(v,x,y,&X,&Y,&z)==4) X+=prev.center-v.center;
        const float d=prev.c+prev.s*X/FOCAL;
        const int k=j*DW+i;
        depth[k]=NEARP*(FARP-z)/(z*(FARP-NEARP));
        mv[k][0]=((prev.c*X-prev.s*FOCAL)/d-x)*DW/OW;
        mv[k][1]=(Y/d-y)*DH/OH;
    }
    struct shot out={texture(dev,OW,OH,MTLPixelFormatRGBA8Unorm,pic,4),
        texture(dev,DW,DH,MTLPixelFormatR32Float,depth,4),texture(dev,DW,DH,MTLPixelFormatRG32Float,mv,8)};
    free(depth); free(mv); return out;
}
// The camera only turns, so a fixed point is hidden iff its zero-yaw
// bearing intersects the near panel at that time. No generated masks.
static int turnRegion(float x,float y,Turn a,Turn b) {
    if (a.hud) { int h=lettering(x-240,y+155); return h<0?-1:7+h; }
    const int w=lettering(x+470,y+230);
    if (w>=0) return 1+w;
    if (fabsf(y)>360) return 6;
    if (fabsf(y)>280) return -1;
    if (fabsf(y)<195) {
        if (fabsf(fabsf(x)-48)<6) return 5;
        if (fabsf(x)<54) return -1;
        if (fabsf(x-a.center)<46) return 3;
        if (fabsf(x-b.center)<46) return 4;
    }
    return fabsf(x)>160?0:-1;
}
static int turnPairs(id<MTLDevice> dev,id<MTLCommandQueue> queue) {
    static const char *idn[]={"T01_fence","T02_sign_bg","T03_sign_ink","T04_hidden_A","T05_hidden_B",
                              "T06_near_edge","T07_light","T08_screen_bg","T09_screen_ink"};
    struct maker ref={0}, cur={0};
    if (!ready(&cur,dev,queue,YES)) return 2;
    const char *candidate=MVFG_SOURCE;
    MVFG_SOURCE=TURN_V016;
    if (!ready(&ref,dev,queue,YES)) return 2;
    MVFG_SOURCE=candidate;
    static const char *modes[]={"steady","brighten","dim","baked"};
    int bad=0, worse=0, rows=0;
    for (int dir=-1;dir<=1;dir+=2) for (int mode=0;mode<4;++mode) @autoreleasepool {
        const Turn a=viewAt(dir,mode,-1), b=viewAt(dir,mode,1);
        const int bytes=OW*OH*4;
        uint8_t *A=malloc(bytes), *M=malloc(bytes), *B=malloc(bytes);
        assert(A && M && B);
        struct shot first=turnFrame(dev,a,viewAt(dir,mode,-3),A), second=turnFrame(dev,b,a,B);
        turnFrame(nil,viewAt(dir,mode,0),a,M);
        for (int j=0;j<2;++j) {
            memset(ref.held[j].contents,0,HELD*4); memset(cur.held[j].contents,0,HELD*4);
        }
        const unsigned flags=a.hud?1:513;
        uint8_t *R=make(&ref,first,second,flags), *G=make(&cur,first,second,flags);
        if (!R || !G) { fprintf(stderr,"Incomplete turn pair\n"); return 2; }
        struct Row { int n; double a,b,mix,ref,cur,sr,sg,truth; } r[9]={0};
        for (int y=-400;y<400;++y) for (int x=-650;x<650;++x) {
            const int k=turnRegion(x+.5f,y+.5f,a,b);
            if (k<0) continue;
            const int i=4*((OH/2+y)*OW+OW/2+x);
            if (G[i+3]!=255 || R[i+3]!=255) return 2;
            struct Row *s=r+k; ++s->n;
            s->a+=error3(A+i,M+i); s->b+=error3(B+i,M+i);
            s->ref+=error3(R+i,M+i); s->cur+=error3(G+i,M+i);
            for (int j=i;j<i+3;++j) {
                s->mix+=.5*abs(A[j]+B[j]-2*M[j]);
                s->truth+=M[j]; s->sr+=R[j]-M[j]; s->sg+=G[j]-M[j];
            }
        }
        int ok=1;
        for (int k=a.hud?7:0;k<(a.hud?9:7);++k) {
            const struct Row s=r[k]; const double d=3.*s.n;
            if (!s.n || (a.hud && (s.a || s.b))) { fprintf(stderr,"Invalid control %s\n",idn[k]); return 2; }
            if ((k==0 || k==5) && !(s.cur<fmin(s.mix,fmin(s.a,s.b)))) {
                fprintf(stderr,"Weak geometry dir=%d mode=%s id=%s\n",dir,modes[mode],idn[k]); ok=0;
            }
            ++rows; worse+=s.cur>s.ref;
            printf("turn dir=%d mode=%s id=%s n=%d A_M=%.4f B_M=%.4f mix_M=%.4f v016=%.5f candidate=%.5f delta=%+.5f bias016=%+.4f bias=%+.4f\n",
                dir,modes[mode],idn[k],s.n,s.a/d,s.b/d,s.mix/d,s.ref/d,s.cur/d,
                (s.cur-s.ref)/d,s.sr/d,s.sg/d);
        }
        const struct Row bg=r[a.hud?7:1], ink=r[a.hud?8:2];
        const double truth=ink.truth/(3.*ink.n)-bg.truth/(3.*bg.n);
        const double before=truth+ink.sr/(3.*ink.n)-bg.sr/(3.*bg.n);
        const double contrast=truth+ink.sg/(3.*ink.n)-bg.sg/(3.*bg.n);
        if (!(truth>0)) return 2;
        if (!(contrast>0)) ok=0;
        printf("turn_text dir=%d mode=%s contrast_M=%.3f v016=%.3f candidate=%.3f controls=%s\n",
            dir,modes[mode],truth,before,contrast,ok?"ok":"FAIL");
        bad+=!ok; free(A); free(M); free(B); free(R); free(G);
    }
    if (rows!=46) return 2;
    printf("rear_turn_v1 pairs=8 higher_mae=%d/%d controls=%s\n",worse,rows,bad?"FAIL":"PASS");
    return bad?1:0;
}
#endif
#ifdef CROSS_PAIR
// This is the previous rejection in road_at. Remove only the exception
// between two unique instructions. All other shader paths must match.
// Refuse the comparison if the source changes under this fixture.
static BOOL rejectedRoad(struct maker *m,id<MTLDevice> dev,id<MTLCommandQueue> queue) {
    NSString *s=[NSString stringWithUTF8String:MVFG_SOURCE];
    NSString *begin=@"if (abs(then - dG) > 0.1f * dG || length(v.xy - step) >= 0.25f * length(step) + 1.5f)";
    NSString *end=@"        if ((plain_of_cell(now, (float2(o) + 0.5f) * sc, lim) & CELL_OPEN) == 0u && upright_at(k, depthB,";
    if ([s componentsSeparatedByString:begin].count!=2 ||
        [s componentsSeparatedByString:end].count!=2) return NO;
    const NSUInteger lo=NSMaxRange([s rangeOfString:begin]), hi=[s rangeOfString:end].location;
    if (hi<=lo || ![[s substringFromIndex:lo] hasPrefix:@" {\n"] ||
        ![[s substringToIndex:hi] hasSuffix:@"        }\n"]) return NO;
    __attribute__((objc_precise_lifetime)) NSString *prior =
        [s stringByReplacingCharactersInRange:NSMakeRange(lo,hi-lo) withString:@"\n            return 0u;\n"];
    const char *saved=MVFG_SOURCE;
    MVFG_SOURCE=prior.UTF8String;
    const BOOL ok=ready(m,dev,queue,YES);
    MVFG_SOURCE=saved;
    return ok;
}
typedef struct { unsigned n,changed,worse,better,lost,saved,hold; double a,b; int maxChannel; } XStats;
static int xdiff(const uint8_t *a, const uint8_t *b) {
    return abs(a[0]-b[0])+abs(a[1]-b[1])+abs(a[2]-b[2]);
}
static void xadd(XStats *s,const uint8_t *a,const uint8_t *b,const uint8_t *m,const uint8_t *r,const uint8_t *g) {
    const int er=xdiff(r,m), eg=xdiff(g,m), jump=eg-er;
    s->n++; s->a+=er; s->b+=eg; s->changed+=xdiff(g,r)>0;
    s->worse+=jump>=30; s->better+=jump<=-30;
    s->lost+=er<=18 && eg>=60; s->saved+=eg<=18 && er>=60;
    s->hold+=xdiff(a,m)>=60 || xdiff(b,m)>=60;
    for (int k=0;k<3;++k) {
        int delta=abs(r[k]-g[k]);
        if (delta>s->maxChannel) s->maxChannel=delta;
    }
}
static void xscore(XStats *stats,Pose a,Pose m,Pose b,uint8_t *A,uint8_t *M,uint8_t *B,uint8_t *R,uint8_t *G) {
    for (int y=568;y<960;++y) for (int x=270;x<1830;++x) {
        const float u=x+.5f,v=y+.5f;
        const int o=4*(y*OW+x);
        int id=traffic(m,u,v).id;
        for (int j=0;j<4;++j) {
            const int q=traffic(m,x+.25f+.5f*(j&1),y+.25f+.5f*(j>>1)).id;
            if (q!=id) { id=EDGE_X; break; }
        }
        if (id==EMPTY_X) {
            if (traffic(a,u,v).id || traffic(b,u,v).id) id=OCCLUDED_X;
            else if (fabsf(u-m.x)<155 && v-m.y>110) {
                const unsigned region=regions(a,m,b,u-m.x,v-m.y);
                if (region & BIT(REVEAL))
                    xadd(&stats[REVEAL_X],A+o,B+o,M+o,R+o,G+o);
                id=(region&BIT(INNER))?REAR_X:(region&BIT(OUTER))?OUT_X:EMPTY_X;
            }
        }
        if (id) xadd(&stats[id],A+o,B+o,M+o,R+o,G+o);
    }
}
static int crossingPairs(id<MTLDevice> dev,id<MTLCommandQueue> queue) {
    struct maker ref={0},cur={0};
    if (!ready(&cur,dev,queue,YES)) return 2;
    if (!rejectedRoad(&ref,dev,queue)) {
        fprintf(stderr,"Cannot isolate previous road_at decision\n"); return 2;
    }
    XStats stats[XR]={0};
    Pose a=pose(TRACK,0);
    uint8_t *A=paint(a,NO);
    struct shot first=input(dev,a,pose(TRACK,-1),A);
    for (int n=0;n<24;++n) @autoreleasepool {
        const Pose b=pose(TRACK,n+1), m=middle(a,b);
        uint8_t *B=paint(b,NO);
        struct shot second=input(dev,b,a,B);
        const unsigned flags=513u|(n?0:1024u);
        uint8_t *R=make(&ref,first,second,flags),*G=make(&cur,first,second,flags);
        if (!R || !G) return 2;
        if (n>=16) {
            const uint32_t *a0=ref.held[ref.now].contents,*a1=cur.held[cur.now].contents;
            if ((a0[0]&7u)!=3u || (a1[0]&7u)!=3u || !a0[1] || !a1[1]) {
                fprintf(stderr,"cross unlinked camera pair=%d history=%u/%u\n",n,a0[0],a1[0]); return 2;
            }
            if (memcmp(R,G,4*OW*(OH/3))) {
                fprintf(stderr,"Unrelated change above road in pair %d\n",n); return 1;
            }
            for (int i=3;i<OW*OH*4;i+=4) if (G[i]!=255 || R[i]!=255) return 2;
            uint8_t *M=paint(m,NO);
            xscore(stats,a,m,b,A,M,B,R,G); free(M);
        }
        free(R); free(G); free(A); A=B; a=b; first=second;
    }
    free(A);
    int bad=0,blind=0;
    for (int i=1;i<XR;++i) {
        const XStats r=stats[i];
        const double d=fmax(1,3*r.n);
        const BOOL moving=i==CROSSING || i==CONTRARY || i==APPROACH;
        const BOOL road=i==OUT_X || i==REVEAL_X;
        const BOOL weak=!r.n || ((road || moving || i==SLIDE || i==PULSE || i==MISSED) && !r.hold);
        // Recover substantial misses on both narrow and wide road masks.
        // Neither a no-op nor a broad change to the image should pass.
        BOOL good;
        if (road) {
            good=r.saved && !r.lost && r.better>8*r.worse &&
                 r.b<(i==OUT_X ? .95:.995)*r.a;
        } else if (moving) {
            // Allow at most one code value in one pixel per ten thousand
            // between independently compiled moving-object paths.
            good=r.maxChannel<=1 && r.changed*10000u<=r.n;
        } else {
            good=!r.changed;
            if (i==FIXED || i==REAR_X) good &= !r.b;
        }
        printf("cross %-10s n=%u MAE=%.5f/%.5f changed=%u maxRGB=%d worse10=%u better10=%u lost=%u saved=%u hold=%u %s\n",
            xnames[i],r.n,r.a/d,r.b/d,r.changed,r.maxChannel,r.worse,r.better,
            r.lost,r.saved,r.hold,weak?"EMPTY":good?"ok":"FAIL");
        bad+=!good; blind+=weak;
    }
    printf("rear_cross_v1 pairs=8 result=%s\n",blind?"INCONCLUSIVE":bad?"FAIL":"PASS");
    return blind?2:bad?1:0;
}
#endif
#ifdef REAR_SHOULDERS
// Compare only the extra projected-paint choice. The reference keeps every
// other road, material, motion and lighting rule on these same inputs.
// Signed stripe contrast in eighths of an SDR level. Compare the
// center against its two flanks, independent of the generator score.
static int lightSum(const uint8_t *p){return p[0]+2*p[1]+p[2];}
static int stripeContrast(const uint8_t *p){
    return 2*lightSum(p)-lightSum(p-4*42)-lightSum(p+4*42);
}
static int shoulderPairs(id<MTLDevice> dev,id<MTLCommandQueue> queue){
    struct maker ref={0},cur={0};
    NSString *s=[NSString stringWithUTF8String:MVFG_SOURCE];
    NSString *guard=@"if (supported && !crossed &&";
    if([s componentsSeparatedByString:guard].count!=2||!ready(&cur,dev,queue,YES))return 2;
    __attribute__((objc_precise_lifetime)) NSString *off=
        [s stringByReplacingOccurrencesOfString:guard withString:@"if (false && supported && !crossed &&"];
    const char *saved=MVFG_SOURCE;
    MVFG_SOURCE=off.UTF8String;
    if(!ready(&ref,dev,queue,YES))return 2;
    MVFG_SOURCE=saved;
    int failures=0;
    const char *names[]={"steady","shadow","glow","color","warm"};
    for(int kind=0;kind<5;kind++)@autoreleasepool{
        for(int k=0;k<2;k++){
            memset(ref.held[k].contents,0,4);memset(cur.held[k].contents,0,4);
            ref.prior[k]=cur.prior[k]=nil;ref.latest[k]=cur.latest[k]=nil;
        }
        shoulderLight=kind;
        long changed=0,major=0,ghosts=0,body=0,opposite=0,unmatched=0,selected=0;
        long long before=0,after=0;
        long long err[2]={0},trend[2]={0};
        long support=0,events=0,soft[2]={0},flat[2]={0};
        int16_t prev[61][91][3]={0};
        Pose a=pose(TRACK,0);
        uint8_t *A=paint(a,NO);
        struct shot first=input(dev,a,pose(TRACK,-1),A);
        for(int n=0;n<28;n++)@autoreleasepool{
            Pose b=pose(TRACK,n+1),m=middle(a,b);
            uint8_t *B=paint(b,NO);
            struct shot second=input(dev,b,a,B);
            uint32_t flags=n?513:1537;
            uint8_t *R=make(&ref,first,second,flags),*G=make(&cur,first,second,flags);
            if(!R||!G)return 2;
            if(n>=16){
                const uint32_t *c0=ref.held[ref.now].contents,*c1=cur.held[cur.now].contents;
                if((c0[0]&7)!=3||(c1[0]&7)!=3||!c0[1]||!c1[1])return 2;
                uint8_t *M=paint(m,YES);
                for(int v=132;v<244;v++)for(int u=-237;u<237;u++){
                    const int j=4*((m.y+v)*OW+m.x+u);
                    if(R[j+3]!=255||G[j+3]!=255)return 2;
                    const int am=error3(A+j,M+j),bm=error3(B+j,M+j);
                    const BOOL air=material(u+.5f,v+.5f)==AIR;
                    const int left=j-4*42+1,right=j+4*42+1;
                    const int dl=(int)A[left]-B[left],dr=(int)A[right]-B[right];
                    const int sa=A[left]+A[right],sb=B[left]+B[right];
                    const BOOL swaps=air&&u>=-160&&u< -70&&v>=166&&v<=226&&dl*dr<0&&
                        abs(dl)>=10&&abs(dr)>=10&&100*MAX(sa,sb)<118*MIN(sa,sb);
                    opposite+=swaps;unmatched+=swaps&&am>=30&&bm>=30;
                    if(air&&u>=-160&&u<=-70&&v>=166&&v<=226){
                        int16_t *cell=prev[v-166][u+160];
                        const int c[3]={stripeContrast(R+j),stripeContrast(G+j),stripeContrast(M+j)};
                        const int change=c[2]-cell[2];
                        const BOOL edge=c[2]>=8*24, step=n>16&&abs(change)>=8*24;
                        support+=edge;events+=step;
                        for(int k=0;k<2;k++){
                            const int d=c[k]-cell[k];
                            if(edge){err[k]+=abs(c[k]-c[2]);soft[k]+=2*c[k]<c[2];}
                            if(step){trend[k]+=abs(d-change);flat[k]+=2*(change>0?d:-d)<abs(change);}
                        }
                        for(int k=0;k<3;k++)cell[k]=c[k];
                    }
                    if(!error3(R+j,G+j))continue;
                    ++changed;selected+=swaps;body+=!air;
                    const int pr=error3(R+j,M+j),cu=error3(G+j,M+j);
                    before+=pr;after+=cu;major+=cu>=pr+30;
                    ghosts+=(am>=96&&2*error3(A+j,R+j)>=am&&2*error3(A+j,G+j)<am);
                    ghosts+=(bm>=96&&2*error3(B+j,R+j)>=bm&&2*error3(B+j,G+j)<bm);
                }
                free(M);
            }
            free(A);free(R);free(G);A=B;a=b;first=second;
        }
        free(A);
        const BOOL positive=kind==0||kind==4;
        const BOOL blind=!support||!events||(positive?!changed:opposite<100||unmatched<100);
        const BOOL bad=after>before||(positive&&after==before)||major||ghosts||body||
            err[1]>err[0]||trend[1]>trend[0]||soft[1]>soft[0]||flat[1]>flat[0];
        printf("contrast %s n=%ld weak=%ld->%ld abs=%lld->%lld events=%ld flat=%ld->%ld temporal=%lld->%lld\n",
               names[kind],support,soft[0],soft[1],err[0],err[1],events,flat[0],flat[1],trend[0],trend[1]);
        printf("shoulders %s balanced=%ld unmatched=%ld selected=%ld changed=%ld error=%lld->%lld major=%ld ghosts=%ld body=%ld %s\n",
               names[kind],opposite,unmatched,selected,changed,before,after,major,ghosts,body,blind?"EMPTY":bad?"FAIL":"ok");
        if(blind)return 2;
        failures+=bad;
    }
    return failures?1:0;
}
#endif
int main(int argc,char **argv) { @autoreleasepool {
    probe=argc>=3?atoi(argv[2]):0;
    if (probe) sceneID[SWERVE]=probe==2?"C04_holdout":"C03_dev";
    if (argc==4 && !strcmp(argv[3],"1")) return scorerChecks();
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[dev newCommandQueue];
    if (!dev || !queue) { fprintf(stderr,"Metal device/queue unavailable\n"); return 2; }
#ifdef REAR_CHROME
    struct maker both[2]={0};
    for (int k=0;k<2;++k) {
        chromeTrack=k;
        if (!ready(&both[k],dev,queue,YES)) return 2;
    }
    const int parked=chromeCase(both,0);
    const int moving=chromeCase(both,1);
    const int status=(parked==1 || moving==1)?1:(parked || moving)?2:0;
    printf("rear_chrome_v1 result=%s\n",status==2?"INCONCLUSIVE":status?"FAIL":"PASS");
    return status;
#endif
#ifdef REAR_SHOULDERS
    return shoulderPairs(dev,queue);
#elif defined(CROSS_PAIR)
    return crossingPairs(dev,queue);
#elif defined(TURN_V016_PAIR)
    return turnPairs(dev,queue);
#endif
    const int count=argc>=2 && !strcmp(argv[1],"1")?2:1;
    Run runs[2]={0};
    for (int i=0;i<count;++i) if (!ready(&runs[i].gpu,dev,queue,i==0)) return 2;
    if (probe) printf("fixture rear_probe_v1 case=%s render=%dx%d output=%dx%d step_m=%.2f moving_pairs=12 units=SDR8 NA=-1\n",sceneID[SWERVE],DW,DH,OW,OH,rearAdvance());
    else printf("fixture rear_v1 render=%dx%d output=%dx%d step_m=%.2f moving_pairs=12 static_pairs=3 units=SDR8 NA=-1\n",DW,DH,OW,OH,STEP);
    BOOL ok=YES;
    for (int test=probe?SWERVE:0;test<CASES;++test) @autoreleasepool { ok &= drive(runs,count,test); }
    printf("%s result=%s\n",probe?"rear_probe_v1":"rear_v1",ok?"PASS":"FAIL");
    return ok?0:1;
} }
OBJC
/usr/bin/xcrun clang -O2 -fobjc-arc -fblocks -DREAR_W="$width" -framework Foundation -framework Metal \
    "$tmp/rear.m" -o "$tmp/rear" || exit 2
"$tmp/rear" "$ablate" "$probe" "$selftest"
