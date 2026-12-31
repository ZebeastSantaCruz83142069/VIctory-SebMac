#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Trees beside a road as the title draws them (1280 x 720, one sample a pixel, its shift of 18 places), through MetalFX with the bridge's
# reactive mask: the camera stands, then drives on slowly. Each picture is compared with the same trees drawn at 1920 x 1080, sixteen
# samples a pixel, and with what MetalFX makes of them without a mask. Once the car moves, the crowns have to be nearer to the true
# picture and show more of its detail; as long as it stands the mask has to be empty. The third scene has a plain wall behind the trees:
# no old picture is wrong there, less history would only make the leaves flicker, and nothing may change.
# Usage: sh tools/macos/tests/upscale-leaves.sh [metal-bridge.sh]
# Requires macOS with Metal and MetalFX; no game. Drawings, nothing of a game.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src=${1:-"$here/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <MetalFX/MetalFX.h>
#include <assert.h>
#include <math.h>
OBJC
sed -n '/^struct up_react_params {/,/^};/p; /^static const char \*UPSCALE_REACT_SOURCE =/,/^    ".*";$/p' "$src"
cat <<'OBJC'
enum { W = 1280, H = 720, OW = 1920, OH = 1080, TOP = 330, ROWS = 250, STILL = 20, MOVE = 36, LAST = 18, SS = 4 };
static const float F = 914.6f, HIGH = 1.5f, NEARP = 0.1f, FARP = 10000.f; // (focal length in input pixels, the eye's height, the planes)
static uint32_t seed; static float R1, R2; static int plain;
static inline float dice(int x, int y, uint32_t s) { uint32_t h = (uint32_t)x*73856093u ^ (uint32_t)y*19349663u ^ (s + seed*7919u)*83492791u; h ^= h >> 15; h *= 0x2c1b3c6du; h ^= h >> 12; h *= 0x297a2d39u; h ^= h >> 15; return (h & 0xffffff)/16777216.f; }
static inline float cloud(float x, float y, uint32_t s) { const float fx = floorf(x), fy = floorf(y); const int X = (int)fx, Y = (int)fy; float a = x - fx, b = y - fy; a = a*a*(3 - 2*a); b = b*b*(3 - 2*b);
    return (dice(X,Y,s)*(1-a) + dice(X+1,Y,s)*a)*(1-b) + (dice(X,Y+1,s)*(1-a) + dice(X+1,Y+1,s)*a)*b; }
struct hit { int leaf; float z, c[3], P[3]; }; // (z 0: the sky)
// Crowns with leaves about a pixel wide and gaps between them, on a circle R round the start
static BOOL crown(float R, float u, float v, uint32_t s, float c[3]) {
    const float m = R/F, high = 0.13f*R*(0.45f + 0.55f*cloud(u/(70*m), 7.5f, s)); if (v <= 0 || v >= high) return NO;
    const float up = v/high; if (0.45f*cloud(u/(1.15f*m), v/(1.15f*m), s+1) + 0.30f*cloud(u/(4*m), v/(4*m), s+2) + 0.25f*cloud(u/(14*m), v/(14*m), s+3) < 0.38f + 0.30f*up*up) return NO;
    const float l = (0.35f + 1.9f*cloud(u/(1.3f*m), v/(1.3f*m), s+4)*cloud(u/(9*m), v/(9*m), s+5))*(0.5f + 0.7f*up); c[0] = 0.085f*l; c[1] = 0.14f*l; c[2] = 0.05f*l; return YES;
}
static struct hit look(float gone, float X, float Y) { // gone: how far the camera has driven, X and Y: right and down in focal lengths
    struct hit h = {0}; const float a = X*X + 1, ground = Y > 1e-5f ? HIGH/Y : 1e9f;
    for (int i = 0; i < 2; ++i) { const float R = i ? R2 : R1, q = gone*gone - a*(gone*gone - R*R), t = (-gone + sqrtf(q))/a, px = t*X, pz = gone + t, v = HIGH - t*Y;
        const BOOL wall = i && plain; if (t >= ground || !(wall ? v > 0 && v < 0.2f*R : crown(R, atan2f(px, pz)*R, v, i ? 31 : 11, h.c))) continue;
        if (wall) h.c[0] = h.c[1] = h.c[2] = 0.3f;
        h.leaf = !wall; h.z = t; h.P[0] = px; h.P[1] = v; h.P[2] = pz; return h; }
    if (ground < 1e8f) { const float n = 0.85f + 0.3f*(ground < 60 ? cloud(ground*X*1.5f, (gone + ground)*1.5f, 61) : 0.5f); h.z = ground; h.P[0] = ground*X; h.P[2] = gone + ground; h.c[0] = 0.21f*n; h.c[1] = 0.20f*n; h.c[2] = 0.18f*n; return h; }
    h.c[0] = 0.75f + 0.3f*Y; h.c[1] = 1.0f + 0.3f*Y; h.c[2] = 1.45f; return h;
}
static void came(const struct hit *h, float before, float x, float y, float o[2]) { // where the camera saw it from `before`, in input pixels from the middle
    if (!h->z) { o[0] = x; o[1] = y; return; } const float d = h->P[2] - before; o[0] = F*h->P[0]/d; o[1] = F*(HIGH - h->P[1])/d; }
static float shown(const float *c) { static const float w[3] = { 0.25f, 0.65f, 0.10f }; float l = 0; for (int k = 0; k < 3; ++k) l += w[k]*powf(fminf(fmaxf(c[k], 0), 1), 1/2.2f); return 255*l; }
static id<MTLDevice> dev;
static id<MTLTexture> tex(MTLPixelFormat f, int w, int h, MTLTextureUsage u) { MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO]; d.usage = u; d.storageMode = MTLStorageModePrivate; id<MTLTexture> t = [dev newTextureWithDescriptor:d]; assert(t); return t; }
static float laplace(const float *p, size_t i) { return fabsf(4*p[i] - p[i-1] - p[i+1] - p[i-OW] - p[i+OW]); }
int main(void) { @autoreleasepool {
    dev = MTLCreateSystemDefaultDevice(); id<MTLCommandQueue> queue = [dev newCommandQueue]; NSError *err = nil; int bad = 0;
    id<MTLLibrary> lib = [dev newLibraryWithSource:@(UPSCALE_REACT_SOURCE) options:nil error:&err]; if (!lib) { NSLog(@"%@", err); return 2; }
    id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"upscale_react"] error:&err]; if (!pipe || pipe.threadExecutionWidth != 32) { NSLog(@"%@", err); return 2; }
    static const struct { const char *what; uint32_t seed; float r1, r2, step; int plain; } scenes[] = { { "far trees", 3, 105, 195, 0.6f, 0 }, { "trees beside the road", 2, 35, 65, 0.5f, 0 }, { "trees before a wall", 4, 105, 195, 0.6f, 1 } };
    for (size_t s = 0; s < sizeof scenes/sizeof *scenes; ++s) {
        seed = scenes[s].seed; R1 = scenes[s].r1; R2 = scenes[s].r2; plain = scenes[s].plain; const float step = scenes[s].step; const size_t N = (size_t)OW*ROWS;
        id<MTLFXTemporalScaler> S[2]; id<MTLTexture> out[2]; // 0: without a mask, 1: with the bridge's
        for (int m = 0; m < 2; ++m) { MTLFXTemporalScalerDescriptor *d = [MTLFXTemporalScalerDescriptor new]; d.colorTextureFormat = d.outputTextureFormat = MTLPixelFormatRGBA16Float; d.depthTextureFormat = MTLPixelFormatDepth32Float; d.motionTextureFormat = MTLPixelFormatRG16Float;
            d.inputWidth = W; d.inputHeight = H; d.outputWidth = OW; d.outputHeight = OH; d.autoExposureEnabled = YES; d.requiresSynchronousInitialization = YES; if (m) { d.reactiveMaskTextureEnabled = YES; d.reactiveMaskTextureFormat = MTLPixelFormatR8Unorm; }
            S[m] = [d newTemporalScalerWithDevice:dev]; assert(S[m]); out[m] = tex(MTLPixelFormatRGBA16Float, OW, OH, S[m].outputTextureUsage | MTLTextureUsageShaderRead); }
        id<MTLTexture> color = tex(MTLPixelFormatRGBA16Float, W, H, S[1].colorTextureUsage | MTLTextureUsageShaderRead), depth = tex(MTLPixelFormatDepth32Float, W, H, S[1].depthTextureUsage | MTLTextureUsageShaderRead | MTLTextureUsageRenderTarget),
            motion = tex(MTLPixelFormatRG16Float, W, H, S[1].motionTextureUsage | MTLTextureUsageShaderRead), mask = tex(MTLPixelFormatR8Unorm, W, H, MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite | S[1].reactiveTextureUsage);
        id<MTLBuffer> cb = [dev newBufferWithLength:W*H*8 options:0], zb = [dev newBufferWithLength:W*H*4 options:0], mb = [dev newBufferWithLength:W*H*4 options:0], kb = [dev newBufferWithLength:W*H options:0], back = [dev newBufferWithLength:2*N*8 options:0];
        float *want = malloc(N*4), *got = malloc(N*4), *far_ = malloc(N*4), *share = malloc(N*4); double E[2][2] = {{0}}, D[2][2] = {{0}}, D0[2] = {0}; long C[2] = {0}; int still = 0; // ([slow, quick])
        for (int n = 0; n < STILL + MOVE; ++n) @autoreleasepool {
            const float now = n < STILL ? 0 : step*(n - STILL + 1), before = n <= STILL ? 0 : now - step, jx = 0.5 - fmod(0.5 + (n%18)*0.7548776662466927, 1), jy = 0.5 - fmod(0.5 + (n%18)*0.5698402909980532, 1);
            __fp16 *c = cb.contents, *mv = mb.contents; float *z = zb.contents;
            dispatch_apply(H, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^(size_t py) { for (int px = 0; px < W; ++px) { const float x = px + 0.5f - jx - 0.5f*W, y = (float)py + 0.5f - jy - 0.5f*H; const struct hit h = look(now, x/F, y/F); const size_t i = py*W + px; float o[2]; came(&h, before, x, y, o);
                for (int k = 0; k < 3; ++k) c[4*i+k] = (__fp16)h.c[k];
                c[4*i+3] = 1; z[i] = h.z ? NEARP*(FARP - h.z)/(h.z*(FARP - NEARP)) : 0; mv[2*i] = (__fp16)(o[0] - x); mv[2*i+1] = (__fp16)(o[1] - y); } });
            id<MTLCommandBuffer> b = [queue commandBuffer]; id<MTLBlitCommandEncoder> l = [b blitCommandEncoder]; const MTLSize all = MTLSizeMake(W, H, 1); const MTLOrigin zero = MTLOriginMake(0, 0, 0);
            [l copyFromBuffer:cb sourceOffset:0 sourceBytesPerRow:W*8 sourceBytesPerImage:W*H*8 sourceSize:all toTexture:color destinationSlice:0 destinationLevel:0 destinationOrigin:zero];
            [l copyFromBuffer:zb sourceOffset:0 sourceBytesPerRow:W*4 sourceBytesPerImage:W*H*4 sourceSize:all toTexture:depth destinationSlice:0 destinationLevel:0 destinationOrigin:zero];
            [l copyFromBuffer:mb sourceOffset:0 sourceBytesPerRow:W*4 sourceBytesPerImage:W*H*4 sourceSize:all toTexture:motion destinationSlice:0 destinationLevel:0 destinationOrigin:zero]; [l endEncoding];
            const struct up_react_params k = { .w = W, .h = H, .sx = 1, .sy = 1, .from = 2, .to = 8, .most = 0.8f, .inverted = 1, .full = (NEARP/56)*((FARP - 56)/(FARP - NEARP)), .start = (NEARP/28)*((FARP - 28)/(FARP - NEARP)) };
            id<MTLComputeCommandEncoder> e = [b computeCommandEncoder]; [e setComputePipelineState:pipe]; [e setBytes:&k length:sizeof k atIndex:0]; [e setTexture:motion atIndex:0]; [e setTexture:depth atIndex:1]; [e setTexture:mask atIndex:2]; [e setTexture:color atIndex:3];
            [e dispatchThreadgroups:MTLSizeMake(W/8, H/8, 1) threadsPerThreadgroup:MTLSizeMake(8, 8, 1)]; [e endEncoding];
            for (int m = 0; m < 2; ++m) { S[m].colorTexture = color; S[m].depthTexture = depth; S[m].motionTexture = motion; S[m].outputTexture = out[m]; S[m].jitterOffsetX = jx; S[m].jitterOffsetY = jy; S[m].motionVectorScaleX = S[m].motionVectorScaleY = 1; S[m].depthReversed = YES; S[m].preExposure = 1; S[m].reset = n == 0;
                if (m) S[m].reactiveMaskTexture = mask;
                [S[m] encodeToCommandBuffer:b]; }
            l = [b blitCommandEncoder]; [l copyFromTexture:mask sourceSlice:0 sourceLevel:0 sourceOrigin:zero sourceSize:all toBuffer:kb destinationOffset:0 destinationBytesPerRow:W destinationBytesPerImage:W*H];
            for (int m = 0; m < 2; ++m) [l copyFromTexture:out[m] sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, TOP, 0) sourceSize:MTLSizeMake(OW, ROWS, 1) toBuffer:back destinationOffset:m*N*8 destinationBytesPerRow:OW*8 destinationBytesPerImage:N*8];
            [l endEncoding]; [b commit]; [b waitUntilCompleted]; if (b.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", b.error); return 2; }
            if (n < STILL) { const uint8_t *q = kb.contents; for (int i = 0; i < W*H; ++i) if (q[i] > still) still = q[i]; }
            if (n < STILL + MOVE - LAST) continue;
            dispatch_apply(ROWS, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^(size_t r) { for (int px = 0; px < OW; ++px) { float sum[3] = {0}, way = 0; int leaves = 0;
                for (int i = 0; i < SS*SS; ++i) { const float x = (px + (i%SS + 0.5f)/SS - 0.5f*OW)/1.5f, y = (TOP + (float)r + (i/SS + 0.5f)/SS - 0.5f*OH)/1.5f; const struct hit h = look(now, x/F, y/F); for (int j = 0; j < 3; ++j) sum[j] += h.c[j]/(SS*SS);
                    if (h.leaf) { float o[2]; came(&h, before, x, y, o); way += hypotf(o[0] - x, o[1] - y); ++leaves; } }
                want[r*OW + px] = shown(sum); share[r*OW + px] = leaves/(float)(SS*SS); far_[r*OW + px] = leaves ? way/leaves : 0; } });
            for (int m = 0; m < 2; ++m) { const __fp16 *g = (const __fp16 *)back.contents + m*N*4; for (size_t i = 0; i < N; ++i) { const float v[3] = { g[4*i], g[4*i+1], g[4*i+2] }; got[i] = shown(v); }
                for (int y = 1; y < ROWS-1; ++y) for (int x = 1; x < OW-1; ++x) { const size_t i = (size_t)y*OW + x; if (share[i] < 0.1f || far_[i] < 0.25f || far_[i] >= 8) continue; const int q = far_[i] >= 2; E[m][q] += fabsf(got[i] - want[i]); D[m][q] += laplace(got, i); if (!m) { D0[q] += laplace(want, i); C[q]++; } } }
        }
        free(want); free(got); free(far_); free(share);
        const double slow = E[1][0]/E[0][0], quick = E[1][1]/E[0][1], more = 100*(D[1][0] - D[0][0])/D0[0]; const int miss = still != 0 || (plain ? fabs(more) > 2.5 || slow > 1.005 : slow > 0.95 || quick > 1.0 || more < 3); bad |= miss;
        printf("%-22s leaves at 0.25-2 px a picture: error %.2f without a mask, %.2f with it (x %.3f), detail %.0f%% and %.0f%% of the true picture's | at 2-8 px: %.2f, %.2f | mask while the car stands: %d%s\n",
               scenes[s].what, E[0][0]/C[0], E[1][0]/C[0], slow, 100*D[0][0]/D0[0], 100*D[1][0]/D0[0], E[0][1]/C[1], E[1][1]/C[1], still, miss ? "  FAILED" : "");
    }
    return bad; } }
OBJC
} > "$tmp/leaves.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -ffast-math -fobjc-arc -Wall -Werror -framework Foundation -framework Metal -framework MetalFX "$tmp/leaves.m" -o "$tmp/leaves"
"$tmp/leaves"
