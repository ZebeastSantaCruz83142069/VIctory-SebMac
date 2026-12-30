#!/bin/sh
# K_UPSCALE through the bridge and MetalFX, with and without VICTORY_METALFX_CLEAN_INPUT=1: one frame of the colour input
# has negative, NaN and infinite texels. Compares the output after four clean frames with a run that never had them.
# Requires a Mac with Metal and MetalFX. No game, Wine, or saved data needed.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    sh "$(dirname "$0")/bridge-body.sh" core
    cat <<'C'
#include <assert.h>
#include <math.h>
#define HEADER(k,n) ((k) | ((u64)(n)<<16))
enum { W = 640, H = 360, OW = 960, OH = 540 };
static id<MTLTexture> tex(MTLPixelFormat f, int w, int h, MTLTextureUsage u) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
    d.usage = u; d.storageMode = f == MTLPixelFormatDepth32Float ? MTLStorageModePrivate : MTLStorageModeShared;
    id<MTLTexture> t = [device newTextureWithDescriptor:d]; assert(t); make_resident(t); return t;
}
static id<MTLTexture> color, depth, motion, out;
static uint32_t c[20];
static u64 words[8];
static _Atomic u64 done, errors, ns;
static __fp16 px[W * H * 4];
static int dark, nth;
static void paint(int bad) {
    nth++;
    for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) {
        __fp16 *p = px + 4 * (y * W + x);
        p[0] = 0.2f + 0.3f * ((x / 16 + y / 16) & 1); p[1] = 0.1f + x * 0.5f / W; p[2] = 0.4f; p[3] = 1;
        if (bad == 1 && x % 40 == 20 && y % 40 == 20) { p[0] = NAN; p[1] = -50; p[2] = INFINITY; }
        if (dark) { // a program's rounding in very dark texels, other ones each frame
            p[0] = p[1] = p[2] = 0.002f;
            if (bad == 2 && ((x * 7 + y * 13 + nth * 5) % 11) == 0) p[0] = p[2] = -0.004f;
        }
    }
    [color replaceRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0 withBytes:px bytesPerRow:W * 8];
}
static void frame(int bad, int reset) {
    paint(bad);
    c[8] = 1 | 2 | (reset ? 8 : 0); // HDR, inverted depth
    struct submit_args s = { .stream = (u64)words, .words = 8 };
    submit(&s); assert(s.ok);
    struct wait_args w = { .serial = s.serial, .timeout_ms = 5000 };
    wait_serial(&w); assert(w.done >= s.serial && !atomic_load(&errors));
}
static void run(int bad, float *o) {
    static __fp16 got[OW * OH * 4];
    for (int i = 0; i < (bad == 2 ? 12 : 6); i++) frame(bad == 2 ? 2 : bad && i == 1, i == 0);
    [out getBytes:got bytesPerRow:OW * 8 fromRegion:MTLRegionMake2D(0, 0, OW, OH) mipmapLevel:0];
    for (int i = 0; i < OW * OH * 4; i++) o[i] = got[i];
}
int main(void) {
    @autoreleasepool {
        struct init_args setup = { .abi = ABI, .completion = (u64)&done, .errors = (u64)&errors, .gpu_ns = (u64)&ns };
        init(&setup);
        if (!setup.ok) { fprintf(stderr, "%s\n", setup.err); return 1; }
        color = tex(MTLPixelFormatRGBA16Float, W, H, MTLTextureUsageShaderRead);
        depth = tex(MTLPixelFormatDepth32Float, W, H, MTLTextureUsageShaderRead | MTLTextureUsageRenderTarget);
        motion = tex(MTLPixelFormatRG16Float, W, H, MTLTextureUsageShaderRead);
        out = tex(MTLPixelFormatRGBA16Float, OW, OH, MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite);
        { // depth cleared to one value, no motion
            id<MTLCommandBuffer> b = [[device newCommandQueue] commandBuffer];
            MTLRenderPassDescriptor *p = [MTLRenderPassDescriptor new];
            p.depthAttachment.texture = depth; p.depthAttachment.loadAction = MTLLoadActionClear; p.depthAttachment.clearDepth = 0.5;
            p.depthAttachment.storeAction = MTLStoreActionStore;
            [[b renderCommandEncoderWithDescriptor:p] endEncoding]; [b commit]; [b waitUntilCompleted];
            static uint32_t zero[W * H];
            [motion replaceRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0 withBytes:zero bytesPerRow:W * 4];
        }
        union { float f; uint32_t u; } v;
        c[0] = W; c[1] = H; c[2] = OW; c[3] = OH; c[11] = 1; c[12] = W; c[13] = H; c[14] = OW; c[15] = OH;
        v.f = 1; c[6] = c[7] = c[9] = v.u; v.f = 0; c[4] = c[5] = c[10] = v.u;
        u64 set[] = { HEADER(K_UPSCALE, 8), hand_out(color), hand_out(depth), hand_out(motion), 0, hand_out(out), (u64)c, sizeof c };
        memcpy(words, set, sizeof set);
        // Cold MetalFX compilation is asynchronous. Do not submit hundreds of
        // fallback frames or sample the state outside the publishing lock.
        const u64 began = now_ns();
        frame(0, 1);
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
            if (scaler == 2 && !tidy) frame(0, 1);
            usleep(20000);
        }
        frame(0, 1); // Exercise the requested paths together before scoring.
        static float clean[OW * OH * 4], hit[OW * OH * 4];
        run(0, clean); run(1, hit);
        int odd = 0, off = 0; float worst = 0;
        for (int i = 0; i < OW * OH * 4; i++) {
            if (!isfinite(hit[i]) || hit[i] < 0) { odd++; continue; }
            float d = fabsf(hit[i] - clean[i]); if (d > 0.02f) off++; if (d > worst) worst = d;
        }
        printf("clean input %s: %d channels not finite or negative, %d more than 0.02 off, worst %.3f\n", upscale_clean_on() ? "on " : "off", odd, off, worst);
        dark = 1;
        run(2, hit);
        int below = 0; float least = 0;
        for (int i = 0; i < OW * OH * 4; i++) if (i % 4 != 3) { if (hit[i] < 0) below++; if (hit[i] < least) least = hit[i]; }
        printf("clean input %s: dark picture with negative texels every frame: %d channels below zero, the least %.5f\n", upscale_clean_on() ? "on " : "off", below, least);
        const int first = (int)(clean[0] * 1000);
        assert(first > 50 && first < 900 && "the picture itself came through");
        if (getenv("CHECK_REPAIRED")) {
            printf("After repair and four clean frames, %d channels more than 0.02 from the clean sequence\n", off);
            return odd != 0 || below != 0 || off != 0;
        }
        return upscale_clean_on() ? odd != 0 || below != 0 : 0;
    }
}
C
} > "$tmp/t.m"
sdk=$(sed -n '/| \/usr\/bin\/clang -arch x86_64 -mmacosx-version-min=15.0/,$p' "$src" | grep -oE '\-framework [A-Za-z]+|\-weak_framework [A-Za-z]+|-l[a-z0-9]+' | sort -u | tr '\n' ' ')
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wno-everything "$tmp/t.m" $sdk -o "$tmp/t"
VICTORY_METAL_CACHE="$tmp" VICTORY_METAL_UPSCALER=metalfx "$tmp/t" 2>"$tmp/off.err" || { tail -5 "$tmp/off.err"; exit 1; }
VICTORY_METAL_CACHE="$tmp" VICTORY_METAL_UPSCALER=metalfx VICTORY_METALFX_CLEAN_INPUT=1 "$tmp/t" 2>"$tmp/on.err" || { tail -5 "$tmp/on.err"; exit 1; }
VICTORY_METAL_CACHE="$tmp" VICTORY_METAL_UPSCALER=metalfx VICTORY_METALFX_DITHER=1 VICTORY_METALFX_WIRES=1 \
    VICTORY_METALFX_REPAIR=1 VICTORY_METALFX_CLEAN_INPUT=0 CHECK_REPAIRED=1 "$tmp/t" 2>"$tmp/repair.err" || { tail -5 "$tmp/repair.err"; exit 1; }
grep -q 'VICTORY_METALFX_REPAIR=1: same-surface repair' "$tmp/repair.err"
