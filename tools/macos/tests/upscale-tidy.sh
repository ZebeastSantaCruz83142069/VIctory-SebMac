#!/bin/sh
# VICTORY_METALFX_WIRES and VICTORY_METALFX_DITHER through the bridge (K_UPSCALE), on a drawn picture whose right answer is
# known: wires before the sky with pixels dropped by the title's noise come out whole; the checkerboard along a shadow's
# edge goes; grooves, a lone post, scattered leaves and everything else stay bit for bit; the frame generator's copies of
# depth and motion are the title's, but for the wires, whose gaps get the wire's. Off, or with depth the other way round,
# the title's picture is not touched. Requires a Mac with Metal and MetalFX. No game, Wine, or saved data needed.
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
enum { W = 636, H = 356, OW = 954, OH = 534, WIRES = 5, PLACE = 3 }; // not whole tiles of 8
static id<MTLTexture> tex(MTLPixelFormat f, int w, int h, MTLTextureUsage u) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
    d.usage = u; d.storageMode = f == MTLPixelFormatDepth32Float ? MTLStorageModePrivate : MTLStorageModeShared;
    id<MTLTexture> t = [device newTextureWithDescriptor:d]; assert(t); make_resident(t); return t;
}
static id<MTLTexture> color, depth, motion, out;
static id<MTLBuffer> zb;
static uint32_t c[20];
static u64 words[8];
static _Atomic u64 done, errors, ns;
static __fp16 px[H][W][4], mv[H][W][2];
static float dz[H][W], share[H][W]; // share: what a wire should cover of a pixel
static uint8_t kind[H][W]; // 1 on or beside a wire, 2 the shadow's edge, 3 the outermost line of grooves or slats (nothing beside it: taken for a shadow's), 0 the rest
static float noise(int x, int y, uint32_t frame) {
    const float s = 5.588238f * (float)(((frame + PLACE) & 7) + 9), a = x + 0.5f + s, b = y + 0.5f + s;
    const float t = 0.06711056f * a + 0.00583715f * b, u = 52.9829189f * (t - floorf(t)); return u - floorf(u);
}
static uint32_t rnd(uint32_t v) { v ^= v >> 16; v *= 0x45d9f3bu; v ^= v >> 16; v *= 0x45d9f3bu; return v ^ v >> 16; }
static void paint(uint32_t n) {
    static const float at[WIRES][4] = { {20, 40, .31f, .45f}, {30, 90, -.12f, .7f}, {25, 20, .9f, .35f}, {200, 130, .05f, .55f}, {300, 10, .55f, .6f} }; // x, y, slope, opacity
    memset(kind, 0, sizeof kind); memset(share, 0, sizeof share);
    for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) {
        __fp16 *p = px[y][x]; const int sky = y < 200; const float grain = 0.98f + 0.04f * (rnd(y * W + x) & 255) / 255;
        dz[y][x] = sky ? 0 : 0.05f / (2.0f + 400.0f / (y - 190)); mv[y][x][0] = 0.25f; mv[y][x][1] = sky ? 0 : -1.5f;
        p[0] = sky ? 0.45f : 0.30f * grain; p[1] = sky ? 0.62f : 0.28f * grain; p[2] = sky ? 0.90f : 0.24f * grain; p[3] = 0.5f + (x & 3) * 0.125f;
        if (!sky && y > 210 && y < 300) {
            if (x > 40 && x < 140 && (y & 1)) for (int i = 0; i < 3; i++) p[i] *= 0.45f;                              // grooves across
            if (x > 180 && x < 280 && (x & 1)) for (int i = 0; i < 3; i++) p[i] *= 0.45f;                             // slats
            if ((x > 38 && x < 44) || (x > 135 && x < 142)) kind[y][x] = 3;
            if (x > 177 && x < 283 && (y < 215 || y > 294)) kind[y][x] = 3;
            if (x >= 330) { const int d = x - (400 + (y - 210) / 3), in = d > 1 || (d >= -1 && ((x + y + n) & 1));    // a shadow, its edge three pixels of a checkerboard
                if (in) for (int i = 0; i < 3; i++) p[i] *= 0.3f; if (d >= -4 && d <= 4) kind[y][x] = 2; }
        }
        if (sky && x > 470 && x < 474) { p[0] = p[1] = p[2] = 0.3f; dz[y][x] = 0.002f; }                              // a post, whole
        if (sky && x > 500 && y > 20 && y < 120 && (rnd(y * 7919 + x) & 7) == 0) { p[0] = 0.05f; p[1] = 0.1f; p[2] = 0.02f; dz[y][x] = 0.003f; } // leaves
    }
    for (int w = 0; w < WIRES; w++) { const float *a = at[w], l = sqrtf(1 + a[2] * a[2]);
        for (int y = 0; y < 206; y++) for (int x = (int)a[0] - 5; x < 460; x++) { const float off = fabsf(y - a[1] - (x - a[0]) * a[2]) / l;
            if (off < 6) kind[y][x] = 1;
            if (off < 0.75f && y < 200 && x >= (int)a[0]) { share[y][x] = a[3]; if (noise(x, y, n) < a[3]) { px[y][x][0] = px[y][x][1] = px[y][x][2] = 0.02f; dz[y][x] = 0.004f; mv[y][x][0] = 3; mv[y][x][1] = 2; } } } }
    for (int y = 0; y < 200; y++) for (int x = 0; x < W; x++) if (x >= 455 && x < 464) kind[y][x] = 1; // (their ends)
}
static void frame(int n, int inverted) {
    paint((uint32_t)up_number + 1);
    // A missing vector remains a sentinel at the original point. Its neighbors
    // must still fill gaps with (3,2), never an average involving the sentinel.
    if (n == 56 && fg_mvfg()) {
        // Every vector is invalid in just one component, exactly at the sentinel boundary.
        for (int y = 0; y < 200; ++y) for (int x = 0; x < 460; ++x)
            if (dz[y][x] == 0.004f) mv[y][x][y&1] = (x&1) ? 5000 : -5000;
    } else if (n >= 48 && fg_mvfg())
        for (int y = 0; y < 200; ++y) for (int x = 0; x < 460; ++x)
            if (dz[y][x] == 0.004f && (x+3*y)%7 == 0) mv[y][x][0] = mv[y][x][1] = -10000;
    if (upscale_clean_on()) {
        // Away from the synthetic wires and shadow. Alpha and unaffected channels must survive.
        px[8][8][0] = -0.25f; px[8][8][1] = NAN; px[8][8][2] = INFINITY;
        px[8][9][0] = -INFINITY; px[8][9][1] = -0.0f;
    }
    if (inverted && n >= 40 && getenv("TIDY_REPAIR_CASE")) {
        // Uniform sky gives an exact expected value for an isolated failure.
        // On a wire, corrupt a channel outside the red-channel geometry
        // score. The projected line and its background must both stay finite.
        px[8][8][1] = NAN;
        px[10][12][2] = INFINITY;
        for (int y = 10; y < 180; ++y) for (int x = 40; x < 446; ++x)
            if (kind[y][x] == 1 && (x + y*3 + n)%7 == 0)
                px[y][x][2] = dz[y][x] == 0.004f ? NAN : -INFINITY;
    }
    [color replaceRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0 withBytes:px bytesPerRow:W * 8];
    [motion replaceRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0 withBytes:mv bytesPerRow:W * 4];
    static id<MTLCommandQueue> q; if (!q) q = [device newCommandQueue];
    memcpy(zb.contents, dz, sizeof dz);
    id<MTLCommandBuffer> b = [q commandBuffer]; id<MTLBlitCommandEncoder> e = [b blitCommandEncoder];
    [e copyFromBuffer:zb sourceOffset:0 sourceBytesPerRow:W * 4 sourceBytesPerImage:sizeof dz sourceSize:MTLSizeMake(W, H, 1) toTexture:depth destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0, 0, 0)];
    [e endEncoding]; [b commit]; [b waitUntilCompleted];
    c[8] = 1 | (inverted ? 2 : 0) | (n == 0 ? 8 : 0);
    struct submit_args s = { .stream = (u64)words, .words = 8 };
    submit(&s); assert(s.ok);
    struct wait_args w = { .serial = s.serial, .timeout_ms = 5000 };
    wait_serial(&w); assert(w.done >= s.serial && !atomic_load(&errors));
}
static void fetch(id<MTLTexture> t, void *to, NSUInteger row) {
    static id<MTLCommandQueue> q; if (!q) q = [device newCommandQueue];
    id<MTLBuffer> o = [device newBufferWithLength:row * H options:MTLResourceStorageModeShared];
    id<MTLCommandBuffer> b = [q commandBuffer]; id<MTLBlitCommandEncoder> e = [b blitCommandEncoder];
    [e copyFromTexture:t sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(W, H, 1) toBuffer:o destinationOffset:0 destinationBytesPerRow:row destinationBytesPerImage:row * H];
    [e endEncoding]; [b commit]; [b waitUntilCompleted]; memcpy(to, o.contents, row * H);
}

// Padding is legal storage in this fixture. A stray access from a partial
// tile changes a sentinel deterministically, even when Metal would otherwise
// discard an out-of-bounds write. Exercise both sides of the wire barrier.
static int tidy_edges(void) {
    enum { X=13, Y=9, P=16, N=P*P };
    id<MTLTexture> rgb = tex(MTLPixelFormatRGBA16Float, X, Y, MTLTextureUsageShaderRead);
    id<MTLTexture> z0 = tex(MTLPixelFormatDepth32Float, X, Y, MTLTextureUsageShaderRead | MTLTextureUsageRenderTarget);
    id<MTLTexture> v0 = tex(MTLPixelFormatRG16Float, P, P, MTLTextureUsageShaderRead);
    id<MTLTexture> rgba = tex(MTLPixelFormatRGBA16Float, P, P, MTLTextureUsageShaderWrite);
    id<MTLTexture> z1 = tex(MTLPixelFormatR32Float, P, P, MTLTextureUsageShaderWrite);
    id<MTLTexture> v1 = tex(MTLPixelFormatRG16Float, P, P, MTLTextureUsageShaderWrite);
    __fp16 in[X*Y*4], vec[N][2], c1[N][4], vel[N][2];
    float z[N];
    for (int i=0; i<X*Y*4; ++i) in[i] = .5f;
    for (int i=0; i<N; ++i) { vec[i][0] = 3; vec[i][1] = -2; }
    MTLRegion all = MTLRegionMake2D(0,0,P,P);
    [rgb replaceRegion:MTLRegionMake2D(0,0,X,Y) mipmapLevel:0 withBytes:in bytesPerRow:X*8];
    [v0 replaceRegion:all mipmapLevel:0 withBytes:vec bytesPerRow:P*4];
    id<MTLCommandQueue> queue0 = [device newCommandQueue];
    id<MTLBuffer> counts = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
    id<MTLBuffer> tiles = [device newBufferWithLength:UP_TIDY_SEATS*4 options:MTLResourceStorageModeShared];
    assert(queue0 && counts && tiles && up_tidy_pipe[0]);
    int bad=0;
    for (unsigned wires=0; wires<=1; ++wires) {
        for (int i=0; i<N; ++i) {
            z[i] = -3;
            vel[i][0] = vel[i][1] = -4;
            for (int j=0; j<4; ++j) c1[i][j] = -5;
        }
        [rgba replaceRegion:all mipmapLevel:0 withBytes:c1 bytesPerRow:P*8];
        [z1 replaceRegion:all mipmapLevel:0 withBytes:z bytesPerRow:P*4];
        [v1 replaceRegion:all mipmapLevel:0 withBytes:vel bytesPerRow:P*4];
        id<MTLCommandBuffer> b = [queue0 commandBuffer];
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.depthAttachment.texture=z0;
        pass.depthAttachment.loadAction=MTLLoadActionClear;
        pass.depthAttachment.storeAction=MTLStoreActionStore;
        pass.depthAttachment.clearDepth=.25;
        [[b renderCommandEncoderWithDescriptor:pass] endEncoding];
        id<MTLComputeCommandEncoder> e = [b computeCommandEncoder];
        uint32_t k[8] = { X,Y,1,0,wires,0,UP_TIDY_SEATS,0 };
        [e setComputePipelineState:up_tidy_pipe[0]];
        [e setBytes:k length:sizeof k atIndex:0];
        [e setBuffer:counts offset:0 atIndex:1];
        [e setBuffer:tiles offset:0 atIndex:2];
        [e setTexture:rgb atIndex:0]; [e setTexture:z0 atIndex:1]; [e setTexture:v0 atIndex:2];
        [e setTexture:rgba atIndex:3]; [e setTexture:z1 atIndex:4]; [e setTexture:v1 atIndex:5];
        [e dispatchThreadgroups:MTLSizeMake(P/8,P/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [e endEncoding]; [b commit]; [b waitUntilCompleted];
        assert(b.status==MTLCommandBufferStatusCompleted);
        [rgba getBytes:c1 bytesPerRow:P*8 fromRegion:all mipmapLevel:0];
        [z1 getBytes:z bytesPerRow:P*4 fromRegion:all mipmapLevel:0];
        [v1 getBytes:vel bytesPerRow:P*4 fromRegion:all mipmapLevel:0];
        int active=0, padding=0;
        for (int i=0; i<N; ++i) {
            const int on = i%P<X && i/P<Y;
            int ok = z[i]==(on?.25f:-3.f) && vel[i][0]==(on?3:-4) && vel[i][1]==(on?-2:-4);
            for (int j=0; j<4; ++j) ok &= c1[i][j]==(on?.5f:-5.f);
            if (!ok) { if (on) ++active; else ++padding; }
        }
        printf("partial tile wires %u: %d/%d active and %d/%d padding mismatches\n",
               wires, active, X*Y, padding, N-X*Y);
        bad += active+padding;
    }
    return !!bad;
}
int main(int argc, char **argv) {
    @autoreleasepool {
        const int wires = getenv("VICTORY_METALFX_WIRES") != NULL, dither = getenv("VICTORY_METALFX_DITHER") != NULL, gen = fg_on();
        struct init_args setup = { .abi = ABI, .completion = (u64)&done, .errors = (u64)&errors, .gpu_ns = (u64)&ns };
        init(&setup);
        if (!setup.ok) { fprintf(stderr, "%s\n", setup.err); return 1; }
        color = tex(MTLPixelFormatRGBA16Float, W, H, MTLTextureUsageShaderRead);
        depth = tex(MTLPixelFormatDepth32Float, W, H, MTLTextureUsageShaderRead | MTLTextureUsageRenderTarget);
        motion = tex(MTLPixelFormatRG16Float, W, H, MTLTextureUsageShaderRead);
        out = tex(MTLPixelFormatRGBA16Float, OW, OH, MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite);
        zb = [device newBufferWithLength:sizeof dz options:MTLResourceStorageModeShared];
        union { float f; uint32_t u; } v;
        c[0] = W; c[1] = H; c[2] = OW; c[3] = OH; c[11] = 1; c[12] = W; c[13] = H; c[14] = OW; c[15] = OH;
        v.f = 1; c[6] = c[7] = c[9] = v.u; v.f = 0; c[4] = c[5] = c[10] = v.u; v.f = 0.05f; c[17] = v.u; v.f = 0.8f; c[18] = v.u;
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
        if (getenv("TIDY_EDGE_ONLY")) return tidy_edges();
        frame(0, 1); // Exercise the requested paths together before scoring.
        // Reversed convention disabled. A requested standalone clamp still applies.
        frame(0, 0);
        if (upscale_clean_on()) assert(up_clean && up_scaler.colorTexture == up_clean);
        else assert(up_clean == nil || up_scaler.colorTexture == color);
        if (!wires && !dither) { frame(1, 1); assert(up_scaler.colorTexture == color && up_clean == nil); printf("off: the title's own picture goes in\n"); return 0; }
        static __fp16 got[H][W][4], gm[H][W][2]; static float gz[H][W];
        float beads = 0, beads0 = 0, weight = 0, weight0 = 0, comb = 0, comb0 = 0; int n = 0, nc = 0, spoiled = 0, copies = 0, filled = 0, gaps = 0;
        for (int i = 0; i < 56; i++) {
            frame(i, 1); assert(up_scaler.colorTexture == up_clean);
            if (i < 40) continue; // (the noise's place takes 16 to 32 frames)
            fetch(up_clean, got, W * 8);
            if (upscale_clean_on()) {
                memset(px[8][8], 0, 3 * sizeof(__fp16));
                memset(px[8][9], 0, 2 * sizeof(__fp16));
            }
            if (getenv("TIDY_REPAIR_CASE")) {
                px[8][8][1] = 0.62f;
                px[10][12][2] = 0.90f;
                for (int y = 0; y < H; y++) for (int x = 0; x < W; x++)
                    for (int j = 0; j < 3; ++j) assert(isfinite((float)got[y][x][j]));
            }
            if (gen) { fetch(fg_pdepth, gz, W * 4); fetch(fg_pmotion, gm, W * 4); }
            for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) {
                const int same = !memcmp(got[y][x], px[y][x], 8);
                if (got[y][x][3] != px[y][x][3]) spoiled++;
                if (!same && !(kind[y][x] == 1 && wires) && !(kind[y][x] >= 2 && dither)) { if (spoiled++ < 12) printf("changed at %d,%d: %g %g\n", x, y, (double)px[y][x][0], (double)got[y][x][0]); }
                if (gen) { const int zsame = gz[y][x] == dz[y][x] && !memcmp(gm[y][x], mv[y][x], 4);
                    if (!zsame) { if (kind[y][x] == 1 && wires && dz[y][x] < 0.0036f && fabsf(gz[y][x] / 0.004f - 1) < 0.01f && fabsf((float)gm[y][x][0] - 3) < 0.05f && fabsf((float)gm[y][x][1] - 2) < 0.05f) filled++; else copies++; }
                    if (share[y][x] > 0 && dz[y][x] == 0 && x < 440 && y < 190) gaps++; }
                if (kind[y][x] == 2 && y > 214 && y < 296 && x > 1) { const float a = logf(got[y][x][0]) - 0.5f * (logf(got[y - 1][x][0]) + logf(got[y + 1][x][0])), b = logf(px[y][x][0]) - 0.5f * (logf(px[y - 1][x][0]) + logf(px[y + 1][x][0])); comb += a * a; comb0 += b * b; nc++; }
            }
            // Along the first and second wire: the darkness of each column of 5 pixels round it, its mean and how much it goes up and down
            for (int w = 0; w < 2; w++) { static const float at[2][3] = { {20, 40, .31f}, {30, 90, -.12f} }; float s = 0, s2 = 0, t = 0, t2 = 0; int m = 0;
                for (int x = 40; x < 430; x++) { const int y0 = (int)lroundf(at[w][1] + (x - at[w][0]) * at[w][2]); float a = 0, b = 0; for (int d = -2; d <= 2; d++) { a += sqrtf(0.45f) - sqrtf(got[y0 + d][x][0]); b += sqrtf(0.45f) - sqrtf(px[y0 + d][x][0]); } s += a; s2 += a * a; t += b; t2 += b * b; m++; }
                beads += sqrtf(s2 / m - s * s / m / m); beads0 += sqrtf(t2 / m - t * t / m / m); weight += s / m; weight0 += t / m; n++; }
        }
        printf("wires %d dither %d copies %d: place %u; beads %.3f of %.3f, weight %.3f of %.3f; the shadow's edge %.3f of %.3f; spoiled %d, wrong copies %d, gaps filled %d of %d\n", wires, dither, gen,
               upscale_tidy_place(), beads / n, beads0 / n, weight / n, weight0 / n, sqrtf(comb / nc), sqrtf(comb0 / nc), spoiled, copies, filled, gaps);
        assert(spoiled == 0 && copies == 0);
        if (wires) assert(upscale_tidy_place() == PLACE && beads < 0.5f * beads0 && fabsf(weight / weight0 - 1) < 0.12f); else assert(beads == beads0);
        if (dither) assert(comb < 0.25f * comb0); // (squares: half of it) else assert(comb == comb0);
        if (wires && gen) {
            assert(filled > gaps * 6 / 10);
            // Color may be repaired. Without valid motion, depth and motion must both remain intact.
            frame(56, 1);
            fetch(fg_pdepth, gz, W * 4); fetch(fg_pmotion, gm, W * 4);
            assert(!memcmp(gz, dz, sizeof dz) && !memcmp(gm, mv, sizeof mv));
        }
        return 0;
    }
}
C
} > "$tmp/t.m"
sdk=$(sed -n '/| \/usr\/bin\/clang -arch x86_64 -mmacosx-version-min=15.0/,$p' "$src" | grep -oE '\-framework [A-Za-z]+|\-weak_framework [A-Za-z]+|-l[a-z0-9]+' | sort -u | tr '\n' ' ')
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wno-everything "$tmp/t.m" $sdk -o "$tmp/t"
run() { name=$1; shift; env VICTORY_METALFX_CLEAN_INPUT=0 VICTORY_METAL_CACHE="$tmp" VICTORY_METAL_UPSCALER=metalfx "$@" "$tmp/t" 2>"$tmp/$name.err" || { tail -5 "$tmp/$name.err"; exit 1; }; }
run edges VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 VICTORY_FRAMEGEN=mvfg TIDY_EDGE_ONLY=1
run off
run explicit-off VICTORY_FRAMEGEN=off VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1
run both VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1
run wires VICTORY_METALFX_WIRES=1
run dither VICTORY_METALFX_DITHER=1
run gen VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 VICTORY_FRAMEGEN=mvfg
run clean VICTORY_METALFX_CLEAN_INPUT=1 VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1
run clean-gen VICTORY_METALFX_CLEAN_INPUT=1 VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 VICTORY_FRAMEGEN=mvfg
run repair-edges VICTORY_METALFX_REPAIR=1 VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 VICTORY_FRAMEGEN=mvfg TIDY_EDGE_ONLY=1
run repair VICTORY_METALFX_REPAIR=1 VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 TIDY_REPAIR_CASE=1
run repair-gen VICTORY_METALFX_REPAIR=1 VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 VICTORY_FRAMEGEN=mvfg TIDY_REPAIR_CASE=1
