#!/bin/sh
# Offscreen only. Compile the shipping menu and compositor against a generated test
# pattern. No window, game, host input, cache directory or title assets are used.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <CoreGraphics/CoreGraphics.h>
#include <assert.h>
#include <math.h>
#include <os/lock.h>
#include <stdint.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
typedef uint64_t u64;
static _Atomic u64 state[2], *mod_menu_word;
static _Atomic int layer_scale = 1;
static id<MTLDevice> device;
static unsigned pipelineCalls, effectCalls, panelBuilds;
OBJC
    sed -n '/^static id<MTLRenderPipelineState> present_pipeline,/p; /^static NSString \*const PRESENT_SOURCE = @/,/^    ".*";$/p; /^static id<MTLRenderPipelineState> make_present_pipeline(void)$/,/^}$/p' "$src"
    sed -n '/^static int present_fit(void)$/,/^}$/p; /^static BOOL present_viewport(/,/^}$/p; /^static int fps_overlay_enabled(/,/^}$/p; /^\/\/ MOD_MENU_BEGIN/,/^\/\/ MOD_MENU_END/p' "$src" |
        sed -e '/^static id<MTLRenderPipelineState> mod_pipeline(/,/^{$/s/^{$/{ ++pipelineCalls;/' \
            -e '/^static BOOL mod_effects(/,/^{$/s/^{$/{ ++effectCalls;/' \
            -e '/^static id<MTLTexture> mod_panel(/,/^{$/s/^{$/{ ++panelBuilds;/'
    cat <<'OBJC'
enum { W = 640, H = 360 };
typedef uint8_t Pixels[H][W][4];
static Pixels pattern, plain, actual, overlay, first;
static id<MTLTexture> image, other, hud, target;
static id<MTLCommandQueue> queue;
static id<MTLTexture> texture(BOOL output, Pixels data) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:
        (output ? MTLPixelFormatBGRA8Unorm : MTLPixelFormatRGBA8Unorm) width:W height:H mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = output ? MTLTextureUsageRenderTarget : MTLTextureUsageShaderRead;
    id<MTLTexture> t = [device newTextureWithDescriptor:d];
    assert(t);
    if (data) [t replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:data bytesPerRow:4*W];
    return t;
}
static void render(u64 value, BOOL original, BOOL blend, BOOL showHUD, BOOL bars, Pixels pixels) {
    @autoreleasepool {
        atomic_store(&state[0], value);
        id<MTLCommandBuffer> b = [queue commandBuffer];
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = target;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        pass.colorAttachments[0].loadAction = MTLLoadActionClear;
        pass.colorAttachments[0].clearColor = MTLClearColorMake(0,0,0,1);
        id<MTLRenderCommandEncoder> e = [b renderCommandEncoderWithDescriptor:pass];
        MTLViewport view = bars ? (MTLViewport){0,12,W,H-24,0,1} : (MTLViewport){0,0,W,H,0,1};
        id<MTLTexture> mix = blend ? other : nil, ui = showHUD ? hud : nil;
        if (original) draw_planes(e, target, image, mix, ui, bars, view);
        else {
            u64 word = mod_draw_planes(e, target, image, mix, ui, bars, view);
            assert(word == value);
            assert(mod_draw_panel(e, target, word));
        }
        [e endEncoding]; [b commit]; [b waitUntilCompleted];
        assert(b.status == MTLCommandBufferStatusCompleted);
        [target getBytes:pixels bytesPerRow:4*W fromRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0];
    }
}
static unsigned changed(Pixels a, Pixels b) {
    unsigned n = 0;
    for (int y = 0; y < H; ++y) for (int x = 0; x < W; ++x) {
        assert(b[y][x][3] == 255);
        n += memcmp(a[y][x], b[y][x], 3) != 0;
    }
    return n;
}
int main(void) {
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        if (!device) { fprintf(stderr,"SKIPPED: mod menu needs Metal\n"); return 77; }
        queue = [device newCommandQueue];
        setenv("VICTORY_METAL_FPS_OVERLAY","0",1);
        assert(!setenv("VICTORY_METAL_UPSCALE_QHD","0",1));
        assert(!fps_overlay_enabled(0) && fps_overlay_enabled(1ull<<20) && !fps_overlay_enabled(2ull<<20));
        assert(mod_snapshot() == 0);
        mod_menu_word = state;
        assert(mod_snapshot() == 0 && !atomic_load(&state[1]));
        assert(make_present_pipeline() && overlay_pipeline && blend_pipeline);
        assert(mod_snapshot() == 0 && !atomic_load(&state[1]));
        // Check before explicit pipeline warmup. Equal pixels alone can hide an extra draw.
        target = texture(YES,NULL);
        image = texture(NO,pattern);
        mod_menu_word = NULL;
        assert(!mod_encoded(YES) && !mod_encoded(NO));
        render(0,YES,NO,NO,NO,plain);
        render(0,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        mod_menu_word = state;
        render((6ull<<56) | (1ull<<24) | (2ull<<20),NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        assert(!pipelineCalls && !effectCalls && !panelBuilds);
        atomic_store(&state[0],0);
        assert(!mod_draw_panel(nil, nil, 0));
        const u64 firstTicket = mod_encoded(YES);
        assert(!atomic_load(&state[1]));
        mod_feedback(firstTicket, YES);
        assert(atomic_load(&state[1]) == (firstTicket | 1));
        assert(!mod_encoded(NO));
        mod_feedback(firstTicket, YES);
        assert(!(atomic_load(&state[1]) & 1));
        const u64 resumed = mod_encoded(YES);
        mod_feedback(resumed, YES);
        mod_feedback(firstTicket, NO);
        assert(atomic_load(&state[1]) == (resumed | 1));
        // Command failure is associated with the original ticket. Neither a
        // stale positive callback nor a delayed error can roll back the result.
        const u64 older = mod_encoded(YES), failed = mod_encoded(YES);
        mod_feedback(failed, NO);
        mod_feedback(older, YES);
        mod_feedback(failed, YES);
        assert(atomic_load(&state[1]) == failed);
        const u64 recovered = mod_encoded(YES);
        mod_feedback(recovered, YES);
        mod_feedback(failed, NO);
        assert(atomic_load(&state[1]) == (recovered | 1));
        assert(mod_pipeline());
        for (int y = 0; y < H; ++y) for (int x = 0; x < W; ++x) {
            pattern[y][x][0] = (x + y) & 255;
            pattern[y][x][1] = 40 + (x / 8 + y / 4);
            pattern[y][x][2] = x < W / 2 ? 10 : 240;
            pattern[y][x][3] = 255;
            if (x < 75 && y < 80) {
                overlay[y][x][0] = 203; overlay[y][x][1] = 91;
                overlay[y][x][2] = 53; overlay[y][x][3] = 255;
            }
        }
        [image replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:pattern bytesPerRow:4*W];
        hud = texture(NO,overlay);
        memset(pattern,0,sizeof(pattern));
        other = texture(NO,pattern);
        for (int test = 0; test < 8; ++test) {
            render(0, YES, test & 1, test & 2, test & 4, plain);
            render(0, NO, test & 1, test & 2, test & 4, actual);
            assert(!changed(plain,actual));
        }
        assert(pipelineCalls == 1 && !effectCalls && !panelBuilds); // explicit warmup only
        render(0,YES,NO,NO,NO,plain);
        const int options[] = {9,6,5,4,4};
        unsigned count = 0;
        for (int i=0; i<5; i++) for (int v=1; v<options[i]; v++) {
            render((u64)v << (i*4),NO,NO,NO,NO,actual);
            if (changed(plain,actual) < 4) {
                fprintf(stderr,"no effect in row %d choice %d\n",i,v);
                return 1;
            }
            count++;
        }
        // Inversion and reflection are not permitted to touch the separate HUD.
        render(0x18,NO,NO,YES,NO,actual);
        assert(actual[20][24][0] == 53 && actual[20][24][1] == 91 && actual[20][24][2] == 203);
        for (int c=0;c<3;c++) assert(abs(actual[100][157][c] + plain[100][W-158][c] - 255) <= 1);
        render(8,NO,YES,NO,YES,actual);
        assert(actual[0][100][0] == 0 && actual[0][100][1] == 0 && actual[0][100][2] == 0);
        for (int c=0;c<3;c++) assert(actual[125][150][c] >= 126);
        // Different selections must change a legible panel, including at
        // half size. A closed menu, including control-only mods, is invisible.
        const u64 open = 1ull<<63;
        render(open,NO,NO,NO,NO,first);
        assert(changed(plain,first) > W*H/4);
        // Positive controls for all three instrumentation sites and a cache hit.
        assert(pipelineCalls > 1 && effectCalls && panelBuilds == 1);
        render(open,NO,NO,NO,NO,actual);
        assert(panelBuilds == 1 && !changed(first,actual));
        for (int row = 1; row < MOD_ROWS; ++row) {
            render(open | ((u64)row << 56),NO,NO,NO,NO,actual);
            assert(changed(first,actual) > 500);
            assert(!memcmp(first[H/2][0],actual[H/2][0],4));
        }
        render(open,NO,NO,NO,NO,actual);
        assert(!changed(first,actual));
        render(1ull<<48,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        render(0,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        printf("Mod menu: %u visual choices, %d panel rows, 8 unmodified paths, HUD, FPS, blending, bars and reset passed\n",count,MOD_ROWS);
    }
}
OBJC
} > "$tmp/menu.m"
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Wno-unused-function \
    -framework Foundation -framework CoreGraphics -framework CoreText -framework Metal "$tmp/menu.m" -o "$tmp/menu"
"$tmp/menu"
