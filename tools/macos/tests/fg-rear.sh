#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Synthetic MVFG rear-of-car regression. No title, Wine, assets or image output.
# sh fg-rear.sh [--bridge /path/to/metal-bridge.sh] [--ablate] [--scale 1.5|2]
# Requires macOS, Metal and the local Apple compiler. Use trusted bridge sources.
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
usage() { echo 'sh fg-rear.sh [--bridge FILE] [--scale 1.5|2] [--ablate]'; }
while [ "$#" -gt 0 ]; do
    case "$1" in
        --bridge) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; bridge=$2; shift ;;
        --scale) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; scale=$2; shift ;;
        --ablate) ablate=1 ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done
case "$scale" in 1.5) width=1280 ;; 2) width=960 ;; *) usage >&2; exit 2 ;; esac
[ -f "$bridge" ] && [ -r "$bridge" ] || { echo 'Supply a readable bridge with --bridge' >&2; exit 2; }
tmp=$(/usr/bin/mktemp -d) || exit 2
trap 'rm -f "$tmp/mvfg.inc" "$tmp/rear.m" "$tmp/rear"; rmdir "$tmp" || :' EXIT
trap 'exit 2' HUP INT TERM
# Extract the literal and matching ABI, never source the bridge or call its build.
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
' < "$bridge" > "$tmp/mvfg.inc" || { echo 'Unrecognized MVFG source or host layout' >&2; exit 2; }
digest=$(/usr/bin/shasum -a 256 < "$tmp/mvfg.inc") || exit 2
printf 'rear_v1 shader_abi_sha256=%s scale=%s ablate=%s\n' "${digest%% *}" "$scale" "$ablate"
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
enum { DW = REAR_W, DH = DW*9/16, OW = 1920, OH = 1080, KEYW = 4*DW*DH + 4 + 64, ROADW = 32*18*8 + OW*(OH - OH/2)/4, HELD = 1024 + 768*480 + 240*81*7 };
enum { GX = (DW+7)/8, GY = (DH+7)/8, TX = (DW+63)/64, TY = (DH+63)/64 };
static const float NEARP=0.1f, FARP=10000.0f;

struct shot { id<MTLTexture> picture, depth, move; };
struct maker { id<MTLDevice> dev; id<MTLCommandQueue> queue; id<MTLLibrary> lib; id<MTLBuffer> keys, held[2]; int now; BOOL road; __strong id<MTLComputePipelineState> pipe[22]; };
static BOOL ready(struct maker *m, id<MTLDevice> dev, id<MTLCommandQueue> queue, BOOL road) {
    static NSString *names[22] = { @"mvfg_prep", @"mvfg_keys", @"mvfg_scatter", @"mvfg_tiled", @"mvfg_resolve_sdr", @"mvfg_resolve", @"mvfg_cut", @"mvfg_steps", @"mvfg_keys_a", @"mvfg_scatter_a",
        @"mvfg_light_sdr", @"mvfg_light", @"mvfg_slope", @"mvfg_slope_fill", @"mvfg_ground", @"mvfg_lit", @"mvfg_tones", @"mvfg_calm", @"mvfg_memory", @"mvfg_road", @"mvfg_long", @"mvfg_edges" };
    NSError *err = nil; MTLCompileOptions *opts = [MTLCompileOptions new];
    opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT), @"CUT_LOG_FG": @0, @"RIM_FG": @1, @"EDGE_FG": @1, @"CAMERA_FG": @1, @"PLANE_FG": @1, @"LIGHT_FG": @1,
                                @"SLOPE_FG": @(road), @"ROAD_FG": @(road), @"LEFT_FG": @(road), @"HALO_FG": @(road), @"DETAIL_FG": @(road), @"SHADE_FG": @(road), @"LAMP_FG": @(road)};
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
static Pose pose(int test, int n) {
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
static void surface(Pose p, float x, float y, float c[3], float *z) {
    const float u = x-p.x, v = y-p.y;
    const int mat = material(u,v);
    if (mat == AIR) {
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
            if (material(x-p.x,y-p.y)!=AIR) { px+=prev.x-p.x; py+=prev.y-p.y; }
            else if (p.at!=prev.at) project(x,y,z,p.at-prev.at,&px,&py);
            mv[i][0]=(px-x)*DW/OW; mv[i][1]=(py-y)*DH/OH;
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
    uint64_t n, bins[256], candidates, ghosts, leaks, linked;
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
typedef struct { struct maker gpu; Stats stats[REGIONS]; Edge edge[2]; Previous *prev; } Run;
static BOOL drive(Run *runs,int count,int test) {
    // 16 forward pairs span 41.6 m, beyond the road memory's 34 m startup.
    const int warm=test==PARKED?1:16, pairs=test==PARKED?3:12;
    for (int i=0;i<count;++i) {
        Run *r=runs+i;
        memset(r->stats,0,sizeof r->stats); memset(r->edge,0,sizeof r->edge);
        r->prev=calloc(RW*RH,sizeof *r->prev); assert(r->prev);
        r->gpu.now=0;
        for (int j=0;j<2;++j) memset(r->gpu.held[j].contents,0,HELD*4);
    }
    id<MTLDevice> dev=runs[0].gpu.dev;
    Pose a=pose(test,0);
    uint8_t *A=paint(a,NO);
    struct shot first=input(dev,a,pose(test,-1),A);
    BOOL ok=YES;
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
                score(r->stats,r->prev,n,a,m,b,A,M,B,G);
                contours(r->edge,m,A,M,B,G);
            }
            free(G);
        }
        free(M); free(A); A=B; a=b; first=second;
    }
    free(A);
    for (int i=0;i<count;++i) {
        ok &= report(i?"road_off":"full",test,runs[i].stats,runs[i].edge,i==0);
        free(runs[i].prev); runs[i].prev=NULL;
    }
    return ok;
}
int main(int argc,char **argv) { @autoreleasepool {
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[dev newCommandQueue];
    if (!dev || !queue) { fprintf(stderr,"Metal device/queue unavailable\n"); return 2; }
    const int count=argc==2 && !strcmp(argv[1],"1")?2:1;
    Run runs[2]={0};
    for (int i=0;i<count;++i) if (!ready(&runs[i].gpu,dev,queue,i==0)) return 2;
    printf("fixture rear_v1 render=%dx%d output=%dx%d step_m=%.2f moving_pairs=12 static_pairs=3 units=SDR8 NA=-1\n",DW,DH,OW,OH,STEP);
    BOOL ok=YES;
    for (int test=0;test<CASES;++test) @autoreleasepool { ok &= drive(runs,count,test); }
    printf("rear_v1 result=%s\n",ok?"PASS":"FAIL");
    return ok?0:1;
} }
OBJC
/usr/bin/xcrun clang -O2 -fobjc-arc -fblocks -DREAR_W="$width" -framework Foundation -framework Metal \
    "$tmp/rear.m" -o "$tmp/rear" || exit 2
"$tmp/rear" "$ablate"
