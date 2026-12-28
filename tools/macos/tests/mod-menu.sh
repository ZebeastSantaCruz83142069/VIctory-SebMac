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
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef uint64_t u64;
static _Atomic u64 state[7], *mod_menu_word;
static _Atomic int layer_scale = 1;
static id<MTLDevice> device;
static unsigned pipelineCalls, effectCalls, panelBuilds;
static u64 clock_ns;
static u64 now_ns(void) { return clock_ns; }
static double fg_real_fps(void) { return 30.0; }
OBJC
    sed -n '/^static id<MTLRenderPipelineState> present_pipeline,/p; /^static NSString \*const PRESENT_SOURCE = @/,/^    ".*";$/p; /^static MTLCompileOptions \*fitted_sharpness(void)$/,/^}$/p; /^static id<MTLRenderPipelineState> make_present_pipeline(void)$/,/^}$/p' "$src"
    sed -n '/^struct fps_hud_uniform {/,/^};$/p; /^static int fps_overlay_enabled(/,/^}$/p; /^static uint8_t hud_char_code(/,/^}$/p; /^static BOOL prepare_fps_hud(/,/^}$/p' "$src"
    sed -n '/^static int present_fit(void)$/,/^}$/p; /^static BOOL present_viewport(/,/^}$/p; /^\/\/ MOD_MENU_BEGIN/,/^\/\/ MOD_MENU_END/p' "$src" |
        sed -e '/^static id<MTLRenderPipelineState> mod_pipeline(/,/^{$/s/^{$/{ ++pipelineCalls;/' \
            -e '/^static BOOL mod_effects(/,/^{$/s/^{$/{ ++effectCalls;/' \
            -e '/^static id<MTLTexture> mod_panel(/,/^{$/s/^{$/{ ++panelBuilds;/'
    cat <<'OBJC'
enum { W = 640, H = 360 };
typedef uint8_t Pixels[H][W][4];
static Pixels pattern, plain, actual, overlay, first;
static id<MTLTexture> image, other, hud, target;
static id<MTLCommandQueue> queue;
static struct fps_hud_uniform fps;
static BOOL drewFPS;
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
        drewFPS = NO;
        if (original) draw_planes(e, target, image, mix, ui, bars, view);
        else {
            u64 word = mod_draw_planes(e, target, image, mix, ui, bars, view);
            assert(word == value);
            // Same stage order as a direct present. No display clock or drawable.
            clock_ns += 16666667;
            drewFPS = prepare_fps_hud(&fps, word, W, H, 0);
            if (drewFPS) {
                [e setRenderPipelineState:fps_hud_pipeline];
                [e setVertexBytes:&fps length:sizeof(fps) atIndex:0];
                [e setFragmentBytes:&fps length:sizeof(fps) atIndex:0];
                [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
            }
            assert(mod_draw_panel(e, target, word) == MOD_SEEN);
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
// Keep the title badge active throughout. The profile enables FPS, so a
// broken Hide override cannot pass just because the profile was already off.
static void check_hud_layers(void) {
    const u64 row = 25ull << 56, panel = (1ull << 63) | row;
    const u64 show = 1ull << 20, hide = 2ull << 20;
    const struct mod_layout box = mod_fit(W, H, atomic_load(&layer_scale));
    const uint8_t badge[] = {53, 91, 203, 255}; // target is BGRA
    render(0, YES, NO, YES, NO, plain); // title + HUD only
    assert(!memcmp(plain[20][24], badge, 4));

    // The texture upload copied pattern, so reuse its bytes for the cold Profile reference.
    render(panel, NO, NO, YES, NO, pattern);
    assert(drewFPS && fps.chars[0] == hud_char_code('-'));
    render(panel | hide, NO, NO, YES, NO, first);
    assert(!drewFPS);
    render(panel | show, NO, NO, YES, NO, actual);
    assert(drewFPS && fps.chars[0] == hud_char_code('-'));
    const float *r = fps.rect;
    BOOL panelInk = NO, counterOverBadge = NO, labelChanged = NO;
    for (int y = 0; y < H; ++y) for (int x = 0; x < W; ++x) {
        const BOOL inPanel = x >= box.x && x < box.x + box.w && y >= box.y && y < box.y + box.h;
        const BOOL inFPS = x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3];
        assert(!(inPanel && inFPS));
        assert(first[y][x][3] == 255 && actual[y][x][3] == 255);
        const BOOL hiddenDiff = memcmp(first[y][x], plain[y][x], 4) != 0;
        const BOOL toggled = memcmp(first[y][x], actual[y][x], 4) != 0;
        if (inPanel) {
            panelInk |= hiddenDiff;
            labelChanged |= toggled; // same row, Hide changes to Show
        } else {
            assert(!hiddenDiff); // all title HUD and scene pixels outside the panel survive
            // Both cold Profile and Show must draw the same counter over the badge.
            assert(!memcmp(actual[y][x], pattern[y][x], 4));
            if (!inFPS) assert(!toggled);
            else if (overlay[y][x][3] == 255) counterOverBadge |= toggled;
        }
    }
    assert(panelInk && labelChanged && counterOverBadge);

    // Warm the counter, hide it, close and reopen with Hide retained. R clears
    // values but keeps the panel and selected row. Its first sample starts cold.
    render(panel | show, NO, NO, YES, NO, actual);
    assert(drewFPS && fps.chars[0] == hud_char_code('6')); // 60.0 FPS at the synthetic cadence
    render(panel | hide, NO, NO, YES, NO, actual);
    assert(!drewFPS && !memcmp(actual, first, sizeof first));
    render(row | hide, NO, NO, YES, NO, actual);
    assert(!drewFPS && !memcmp(actual, plain, sizeof plain));
    render(panel | hide, NO, NO, YES, NO, actual);
    assert(!drewFPS && !memcmp(actual, first, sizeof first));
    render(panel, NO, NO, YES, NO, actual);
    assert(drewFPS && fps.chars[0] == hud_char_code('-'));
    assert(!memcmp(actual, pattern, sizeof pattern) && !effectCalls);
}
int main(int argc, char **argv) {
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        if (!device) { fprintf(stderr,"SKIPPED: mod menu needs Metal\n"); return 77; }
        queue = [device newCommandQueue];
        const BOOL profileOn = argc == 2 && !strcmp(argv[1], "--fps-on");
        assert(argc == 1 || profileOn);
        assert(!setenv("VICTORY_METAL_FPS_OVERLAY", profileOn ? "1" : "0", 1));
        assert(!setenv("VICTORY_METAL_UPSCALE_QHD","0",1));
        assert(fps_overlay_enabled(0) == profileOn && fps_overlay_enabled(1ull<<20) && !fps_overlay_enabled(2ull<<20));
        assert(mod_snapshot() == 0);
        mod_menu_word = state;
        assert(mod_snapshot() == 0 && !atomic_load(&state[1]));
        assert(make_present_pipeline() && overlay_pipeline && blend_pipeline && fps_hud_pipeline);
        assert(mod_snapshot() == 0 && !atomic_load(&state[1]));
        target = texture(YES,NULL);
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
        image = texture(NO,pattern);
        hud = texture(NO,overlay);
        memset(pattern,0,sizeof(pattern));
        other = texture(NO,pattern);
        if (profileOn) {
            check_hud_layers();
            puts("Mod menu: title HUD, Hide/Show, reopen and profile reset passed");
            return 0;
        }
        // Check before explicit pipeline warmup. Equal pixels alone can hide an extra draw.
        mod_menu_word = NULL;
        assert(!mod_encoded(MOD_SEEN) && !mod_encoded(MOD_LOST) && !mod_encoded(MOD_BARE));
        render(0,YES,NO,NO,NO,plain);
        render(0,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        mod_menu_word = state;
        render((13ull<<56) | (1ull<<24) | (2ull<<20),NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        assert(!pipelineCalls && !effectCalls && !panelBuilds);
        atomic_store(&state[0],0);
        assert(mod_draw_panel(nil, nil, 0) == MOD_LOST);
        const u64 firstTicket = mod_encoded(MOD_SEEN);
        assert(firstTicket && !(firstTicket & 3) && !atomic_load(&state[1]));
        mod_feedback(firstTicket, MOD_SEEN);
        assert(atomic_load(&state[1]) == (firstTicket | MOD_SEEN));
        assert(!mod_encoded(MOD_LOST));
        mod_feedback(firstTicket, MOD_SEEN);
        assert((atomic_load(&state[1]) & 3) == MOD_LOST);
        const u64 resumed = mod_encoded(MOD_SEEN);
        mod_feedback(resumed, MOD_SEEN);
        mod_feedback(firstTicket, MOD_LOST);
        assert(atomic_load(&state[1]) == (resumed | MOD_SEEN));
        // Command failure is associated with the original ticket. Neither a
        // stale positive callback nor a delayed error can roll back the result.
        const u64 older = mod_encoded(MOD_SEEN), failed = mod_encoded(MOD_SEEN);
        mod_feedback(failed, MOD_LOST);
        mod_feedback(older, MOD_SEEN);
        mod_feedback(failed, MOD_SEEN);
        assert(atomic_load(&state[1]) == (failed | MOD_LOST));
        const u64 recovered = mod_encoded(MOD_SEEN);
        mod_feedback(recovered, MOD_SEEN);
        mod_feedback(failed, MOD_LOST);
        assert(atomic_load(&state[1]) == (recovered | MOD_SEEN));
        // A menu that cannot be drawn is told apart from a picture that was
        // lost, and at once. The next good picture takes it back.
        assert(!mod_encoded(MOD_BARE));
        assert(atomic_load(&state[1]) > recovered + 3 && (atomic_load(&state[1]) & 3) == MOD_BARE);
        id<MTLRenderPipelineState> layer = overlay_pipeline;
        overlay_pipeline = nil;
        {
            id<MTLCommandBuffer> b = [queue commandBuffer];
            MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
            pass.colorAttachments[0].texture = target;
            id<MTLRenderCommandEncoder> e = [b renderCommandEncoderWithDescriptor:pass];
            assert(mod_draw_panel(e, target, 1ull<<63) == MOD_BARE && mod_draw_panel(e, nil, 1ull<<63) == MOD_LOST);
            [e endEncoding]; [b commit]; [b waitUntilCompleted];
        }
        overlay_pipeline = layer;
        mod_feedback(mod_encoded(MOD_SEEN), MOD_SEEN);
        assert((atomic_load(&state[1]) & 3) == MOD_SEEN && !panelBuilds);
        assert(mod_pipeline());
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
        // The laps, what was just done and the key signs repaint it once each. The pad's readings never do.
        unsigned builds = panelBuilds;
        const struct { unsigned word; u64 value; } says[] = {{3,(2ull<<60)|4502|(8230ull<<20)|(8014ull<<40)},{4,3},{6,3},{6,1<<3},{6,2<<3},{6,0}};
        for (unsigned i=0;i<sizeof says/sizeof says[0];i++) {
            atomic_store(&state[says[i].word],says[i].value);
            for (int k=0;k<2;k++) render(open,NO,NO,NO,NO,k ? actual : first);
            assert(panelBuilds == ++builds && !changed(first,actual));
        }
        atomic_store(&state[5],100|(3<<24));
        render(open,NO,NO,NO,NO,actual);
        assert(panelBuilds == builds && !changed(first,actual));
        // Caught between two words of a new set it keeps the one it has.
        atomic_store(&state[2],1);
        atomic_store(&state[3],0);
        render(open,NO,NO,NO,NO,actual);
        assert(panelBuilds == builds && !changed(first,actual));
        atomic_store(&state[2],0);
        for (int i=3;i<6;i++) atomic_store(&state[i],0);
        // A native camera request has no postprocessing or FPS side effect.
        render(1ull<<22,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        for (u64 marker = 0; marker < 4; ++marker) {
            assert(fps_overlay_enabled((marker<<22)|(1ull<<20)));
            assert(!fps_overlay_enabled((marker<<22)|(2ull<<20)));
        }
        render(1ull<<34,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        render(0,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        // F6 with the panel closed: a word in its own place, then the plain picture again.
        // What was done in the panel says nothing on a closed one.
        const struct mod_layout note = mod_note_fit(W,H,atomic_load(&layer_scale));
        for (u64 code=0;code<=MOD_VIEW_PENDING;code++) {
            atomic_store(&state[6],code);
            render(1ull<<22,NO,NO,NO,NO,actual);
            assert(code < MOD_VIEW_ON ? !changed(plain,actual) : changed(plain,actual) > 500);
            for (int y=0;y<H;y++) for (int x=0;x<W;x++)
                if (x<note.x || x>=note.x+note.w || y<note.y || y>=note.y+note.h) assert(!memcmp(plain[y][x],actual[y][x],4));
        }
        atomic_store(&state[6],0);
        render(1ull<<22,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        // Dashboard-only draws keep every pixel outside their viewport,
        // including the title HUD. A half-published lap cannot be used.
        atomic_store(&state[2],1);
        render(1ull<<47,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        atomic_store(&state[3],(1ull<<60)|2014|(9832ull<<20)|(9156ull<<40));
        atomic_store(&state[4],5);
        atomic_store(&state[5],75|(20<<8)|(61<<16)|(3<<24));
        atomic_store(&state[2],2);
        for (u64 kind=1;kind<=3;kind++) for (u64 corner=0;corner<=2;corner++) {
            const u64 word = (kind<<47)|(corner<<49);
            const struct mod_layout b = mod_race_fit(W,H,atomic_load(&layer_scale),word);
            render(word,NO,NO,NO,NO,actual);
            assert(changed(plain,actual) > 1000);
            for (int y=0;y<H;y++) for (int x=0;x<W;x++) {
                if (x<b.x || x>=b.x+b.w || y<b.y || y>=b.y+b.h)
                    assert(!memcmp(plain[y][x],actual[y][x],4));
            }
        }
        // A set caught half written leaves the last whole readout up. It must not blink.
        const u64 shown = (3ull<<47)|(2ull<<49);
        render(shown,NO,NO,NO,NO,first);
        atomic_store(&state[2],3);
        atomic_store(&state[5],0);
        render(shown,NO,NO,NO,NO,actual);
        assert(!changed(first,actual));
        atomic_store(&state[2],4);
        render(shown,NO,NO,NO,NO,actual);
        assert(changed(first,actual));
        render(0,NO,NO,NO,NO,actual);
        assert(!changed(plain,actual));
        printf("Mod menu: %u visual choices, %d panel rows, 9 dashboard layouts, 8 unmodified paths, HUD, FPS, blending, bars and reset passed\n",count,MOD_ROWS);
    }
}
OBJC
} > "$tmp/menu.m"
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Wno-unused-function \
    -framework Foundation -framework CoreGraphics -framework CoreText -framework Metal "$tmp/menu.m" -o "$tmp/menu"
"$tmp/menu"
# fps_overlay_enabled caches the profile for the lifetime of the process.
"$tmp/menu" --fps-on
