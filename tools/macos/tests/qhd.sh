#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Synthetic offscreen scaling regression. No title or display.
set -eu
umask 077
case $# in
    0) src="$(dirname "$0")/../metal-bridge.sh" ;;
    1) src=$1 ;;
    *) echo "usage: sh qhd.sh [path/to/metal-bridge.sh]" >&2; exit 2 ;;
esac
[ -f "$src" ] || { echo "Missing bridge source: $src" >&2; exit 2; }
tmp=$(mktemp -d)
trap 'rm -f "$tmp/qhd.m" "$tmp/qhd"; rmdir "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <CoreGraphics/CoreGraphics.h>
#include <dispatch/dispatch.h>
#include <math.h>
#include <os/lock.h>
#include <stdint.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef uint64_t u64;
static _Atomic u64 words[7], *mod_menu_word = words;
static _Atomic int layer_scale = 2;
static id<MTLDevice> device;
static u64 clock_ns;
static u64 now_ns(void) { return clock_ns; }
static double fg_real_fps(void) { return 30.0; }
OBJC
    # Only extract source. The bridge shell program is never sourced or run.
    sed -n '/^static id<MTLRenderPipelineState> present_pipeline,/p; /^static NSString \*const PRESENT_SOURCE = @/,/^    ".*";$/p; /^static MTLCompileOptions \*fitted_sharpness(void)$/,/^}$/p; /^static id<MTLRenderPipelineState> make_present_pipeline(void)$/,/^}$/p' "$src"
    sed -n '/^struct fps_hud_uniform {/,/^};$/p; /^static int fps_overlay_enabled(/,/^}$/p; /^static uint8_t hud_char_code(/,/^}$/p; /^static BOOL prepare_fps_hud(/,/^}$/p' "$src"
    sed -n '/^static int present_fit(void)$/,/^}$/p; /^static BOOL present_viewport(/,/^}$/p; /^\/\/ MOD_MENU_BEGIN/,/^\/\/ MOD_MENU_END/p' "$src"
    cat <<'OBJC'

static struct fps_hud_uniform testHud;
static int generatedPath, r7;
static double gpu_ms;
enum { SW = 1920, SH = 1080, QW = 2560, QH = 1440 };
typedef struct { uint8_t c[4]; } QPixel; // BGRA8Unorm for inputs and readback
typedef struct { int width, height, top, rows; } QFrame;
static const QFrame exact = {QW,QH,0,QH}, bars = {QW,1600,80,QH};
static const QFrame large = {4112,2580,133,2313}, native = {SW,SH,0,SH};
static const QPixel black = {{0,0,0,255}}, bg = {{19,33,47,255}}, plate = {{237,229,215,255}};
static const QPixel stripe = {{224,177,102,255}}, wire = {{107,213,251,255}};
static const QPixel cut = {{194,17,92,255}}, badge = {{23,142,247,255}};
static QPixel source[SH][SW];
static id<MTLCommandQueue> queue;
static id<MTLTexture> picture, ui;
static const char *stage;
static int phase;
#define REQUIRE(expr) do { if (!(expr)) { \
    fprintf(stderr,"QHD %s phase %d line %d: %s\n",stage,phase,__LINE__,#expr); exit(1); \
} } while (0)
static void bad(const char *reason, int x, int y) {
    fprintf(stderr,"QHD %s phase %d at (%d,%d): %s\n",stage,phase,x,y,reason);
    exit(1);
}
static BOOL equal(QPixel a, QPixel b) { return memcmp(&a, &b, sizeof a) == 0; }
static size_t bytes(QFrame f) { return (size_t)f.width * f.height * sizeof(QPixel); }
static QPixel *buffer(QFrame f) {
    QPixel *p = malloc(bytes(f));
    REQUIRE(p);
    return p;
}
static id<MTLTexture> texture(int w, int h, BOOL output) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
        width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = output ? MTLTextureUsageRenderTarget : MTLTextureUsageShaderRead;
    id<MTLTexture> t = [device newTextureWithDescriptor:d];
    REQUIRE(t);
    return t;
}
static void upload(id<MTLTexture> t) {
    [t replaceRegion:MTLRegionMake2D(0,0,t.width,t.height) mipmapLevel:0
          withBytes:source bytesPerRow:sizeof source[0]];
}

// Coordinates in quarter source pixels. A 1080p sample integrates four units,
// a 1440p sample three. The two images come from the same continuous rectangles,
// with no resampling or shader formula in the oracle. All fixed edges align to both grids.
static int overlap(int x, int pitch, int a, int b) {
    int n = MIN(x + pitch, b) - MAX(x, a);
    return MAX(0, n);
}
static QPixel scene(int x, int y, int pitch, int t) {
    int u = x*pitch, v = y*pitch, n = 0;
    QPixel fg = plate;
    if (v >= 120*4 && v < 360*4) {
        n = overlap(u,pitch,480*4+t,1440*4+t);
    } else if (u >= 240*4 && u < 1680*4) {
        if (v >= 420*4 && v < 660*4) {
            fg = stripe; // one source pixel on, one off
            int z = (u + 16 - t) % 8;
            n = overlap(z,pitch,0,4) + overlap(z,pitch,8,12);
        } else {
            fg = wire; // one target pixel thick, moving vertically
            n = overlap(v,pitch,840*4+t,840*4+t+3);
        }
    }
    QPixel p = bg;
    for (int k=0; k<3; ++k)
        p.c[k] = (bg.c[k]*(pitch-n) + fg.c[k]*n + pitch/2) / pitch;
    return p;
}
static void frame(int t) {
    phase = t;
    for (int y=0; y<SH; ++y) for (int x=0; x<SW; ++x) source[y][x] = scene(x,y,4,t);
    upload(picture);
}
static void make_ui(void) {
    ui = texture(SW,SH,NO);
    // A saturated colour under zero alpha, a solid badge across the stripes,
    // and a half-covered patch on a flat part of the picture.
    for (int y=0; y<SH; ++y) for (int x=0; x<SW; ++x) {
        QPixel p = {{255,0,255,0}};
        if (x>=300 && x<540 && y>=480 && y<600) p = badge;
        if (x>=300 && x<540 && y>=30 && y<90) { p = badge; p.c[3] = 128; }
        source[y][x] = p;
    }
    upload(ui);
}

// Use the actual production choice of viewport, load action, filter and plane
// ordering. The control is the original sharp draw on exactly the same target.
static void draw(QFrame f, id<MTLTexture> target, id<MTLTexture> image, id<MTLTexture> mix,
                 id<MTLTexture> hud, u64 state, BOOL baseline, QPixel *out) {
    @autoreleasepool {
        REQUIRE(target.width == f.width && target.height == f.height);
        atomic_store(&words[0],state);
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = target;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        MTLViewport v;
        BOOL fit = prepare_planes(pass,image,hud,&v);
        REQUIRE(v.originX == 0 && v.originY == f.top && v.width == f.width && v.height == f.rows);
        REQUIRE(!!fit == (f.rows != f.height));
        if (fit || !image) REQUIRE(pass.colorAttachments[0].loadAction == MTLLoadActionClear);
        id<MTLRenderCommandEncoder> e = [cb renderCommandEncoderWithDescriptor:pass];
        REQUIRE(e);
        if (baseline) {
            draw_planes(e,target,image,mix,hud,fit,v);
        } else {
            u64 word = mod_draw_planes(e,target,image,mix,hud,fit,v);
            REQUIRE(word == state);
            if (prepare_fps_hud(&testHud,word,f.width,f.height,generatedPath)) {
                [e setRenderPipelineState:fps_hud_pipeline];
                [e setVertexBytes:&testHud length:sizeof(testHud) atIndex:0];
                [e setFragmentBytes:&testHud length:sizeof(testHud) atIndex:0];
                [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
            }
            REQUIRE(mod_draw_panel(e,target,word));
        }
        [e endEncoding];
        [cb commit];
        [cb waitUntilCompleted];
        REQUIRE(cb.status == MTLCommandBufferStatusCompleted);
        gpu_ms = (cb.GPUEndTime - cb.GPUStartTime) * 1e3;
        if (!out) return;
        [target getBytes:out bytesPerRow:f.width*sizeof(QPixel)
              fromRegion:MTLRegionMake2D(0,0,f.width,f.height) mipmapLevel:0];
    }
}

// floor((outputPixel + 1/2) * inputSize / outputSize - 1/2), including
// the half texel at the left/top. No floating-point viewport arithmetic.
static int first(int pos, int inSize, int outSize) {
    int n = (2*pos+1)*inSize - outSize;
    return n < 0 ? -1 : n / (2*outSize);
}
static void check_bounds(QFrame f, const QPixel *pixels) {
    for (int y=0; y<f.height; ++y) {
        const QPixel *line = pixels + y*f.width;
        if (y < f.top || y >= f.top + f.rows) {
            for (int x=0; x<f.width; ++x)
                if (!equal(line[x],black)) bad("bar is not opaque black",x,y);
            continue;
        }
        int sy = first(y-f.top,SH,f.rows), y0 = MAX(0,sy), y1 = MIN(SH-1,sy+1);
        for (int x=0; x<f.width; ++x) {
            int sx = first(x,SW,f.width), x0 = MAX(0,sx), x1 = MIN(SW-1,sx+1);
            QPixel a = source[y0][x0], b = source[y0][x1], c = source[y1][x0], d = source[y1][x1];
            QPixel p = line[x];
            if (p.c[3] != 255) bad("picture alpha",x,y);
            for (int k=0; k<3; ++k) {
                int lo = MIN(MIN(a.c[k],b.c[k]),MIN(c.c[k],d.c[k]));
                int hi = MAX(MAX(a.c[k],b.c[k]),MAX(c.c[k],d.c[k]));
                if (p.c[k] < lo || p.c[k] > hi) bad("outside central 2x2 channel range",x,y);
            }
        }
    }
}

typedef struct { unsigned long long n, absError, sqError; } Score;
static Score scores[3][2];
static void measure(Score *s, QPixel result, QPixel truth) {
    for (int k=0; k<3; ++k) {
        int delta = (int)result.c[k] - truth.c[k];
        s->n++;
        s->absError += abs(delta);
        s->sqError += delta*delta;
    }
}
static void compare_sample(int kind, int x, int y, const QPixel *base, const QPixel *qhd) {
    QPixel truth = scene(x,y,3,phase);
    measure(&scores[kind][0],base[y*QW+x],truth);
    measure(&scores[kind][1],qhd[y*QW+x],truth);
}
static void profiles(const QPixel *base, const QPixel *qhd) {
    // Orthogonal profiles across both plate edges, the stripe train and the wire.
    // Include the whole two-source-pixel filter support on either side.
    for (int edge=640; edge<=1920; edge+=1280)
        for (int x=edge+phase/3-4; x<=edge+phase/3+4; ++x)
            compare_sample(0,x,320,base,qhd);
    for (int x=320; x<2240; ++x) compare_sample(1,x,720,base,qhd);
    // Four target pixels advance by three source pixels, exchanging dark and
    // bright stripes. A half-source-pixel shift gives uniform 50% coverage.
    int left = qhd[720*QW+640].c[0], right = qhd[720*QW+644].c[0];
    if (phase % 4 == 2) REQUIRE(left == right);
    if (phase % 4 == 0) {
        int expected = scene(640,720,3,phase).c[0] - scene(644,720,3,phase).c[0];
        REQUIRE((left-right)*expected > 0);
    }
    BOOL visible = NO;
    for (int y=1120+phase/3-4; y<=1120+phase/3+5; ++y) {
        compare_sample(2,1280,y,base,qhd);
        if (!equal(scene(1280,y,3,phase),bg) && !equal(qhd[y*QW+1280],bg)) visible = YES;
    }
    REQUIRE(visible);
    // At phase zero both steps coincide with pixel boundaries on both grids.
    // At 0.4 require a strict gain. At R7 strength the control is already
    // exact on aligned edges, so both outputs must match the target exactly.
    if (!phase) {
        Score a = {0}, b = {0};
        for (int edge=640; edge<=1920; edge+=1280) for (int x=edge-1; x<=edge; ++x) {
            QPixel truth = scene(x,320,3,0);
            measure(&a,base[320*QW+x],truth);
            measure(&b,qhd[320*QW+x],truth);
        }
        printf("aligned plate edges, target absolute error, baseline/QHD %llu/%llu\n",a.absError,b.absError);
        if (r7) REQUIRE(b.absError == 0 && a.absError == 0);
        else REQUIRE(b.absError < a.absError);
    }
}
static void report(void) {
    const char *names[] = {"plate", "stripes", "wire"};
    for (int i=0; i<3; ++i) {
        Score a = scores[i][0], b = scores[i][1];
        REQUIRE(a.n && a.n == b.n);
        REQUIRE(b.absError < a.absError && b.sqError < a.sqError);
        printf("%s (%llu channels), target error in UNorm8, baseline/QHD MAE %.6f/%.6f MSE %.6f/%.6f\n",
               names[i],a.n,(double)a.absError/a.n,(double)b.absError/b.n,
               (double)a.sqError/a.n,(double)b.sqError/b.n);
    }
}

static void equivalent(QFrame f, id<MTLTexture> image, id<MTLTexture> mix, id<MTLTexture> hud) {
    @autoreleasepool {
        id<MTLTexture> target = texture(f.width,f.height,YES);
        QPixel *a = buffer(f), *b = buffer(f);
        draw(f,target,image,mix,hud,0,YES,a);
        draw(f,target,image,mix,hud,0,NO,b);
        REQUIRE(!memcmp(a,b,bytes(f)));
        free(a); free(b);
    }
}
// With a stationary scene, alternating real and blended frames should
// have exactly the same edges. With movement, both filtered inputs count.
static void blend_quality(QFrame f) {
    @autoreleasepool {
        id<MTLTexture> target = texture(f.width,f.height,YES);
        id<MTLTexture> first = texture(SW,SH,NO);
        frame(0);
        upload(first);
        frame(5);
        QPixel *a = buffer(f), *b = buffer(f), *c = buffer(f), *d = buffer(f);
        for (unsigned look=0; look<=2; ++look) {
            u64 state = look==2 ? (5ull<<4) : look ? (1ull<<4) : 0;
            // Alpha and HUD are independent of the two scene inputs.
            draw(f,target,first,nil,ui,state,NO,a);
            draw(f,target,first,first,ui,state,NO,b);
            REQUIRE(!memcmp(a,b,bytes(f)));
            draw(f,target,first,nil,nil,state,NO,a);
            draw(f,target,picture,nil,nil,state,NO,b);
            REQUIRE(memcmp(a,b,bytes(f)));
            draw(f,target,first,picture,nil,state,NO,c);
            draw(f,target,picture,first,nil,state,NO,d);
            for (size_t i=0; i<(size_t)f.width*f.height; i++) {
                for (unsigned k=0; k<4; ++k) {
                    int delta = 2*(int)c[i].c[k] - a[i].c[k] - b[i].c[k];
                    REQUIRE(abs(delta)<=2);
                    REQUIRE(abs((int)d[i].c[k] - c[i].c[k])<=1);
                }
            }
        }
        free(a); free(b); free(c); free(d);
        frame(0);
    }
}
static void fitted(QFrame f) {
    @autoreleasepool {
        id<MTLTexture> target = texture(f.width,f.height,YES);
        QPixel *a = buffer(f), *b = buffer(f);
        draw(f,target,picture,nil,nil,0,YES,a);
        draw(f,target,picture,nil,nil,0,NO,b);
        check_bounds(f,b);
        // Require an actual filter difference inside the picture, away from bars.
        REQUIRE(memcmp(a + f.top*f.width,b + f.top*f.width,
                       (size_t)f.width*f.rows*sizeof(QPixel)) != 0);
        free(a); free(b);
    }
}
static void motion(void) {
    @autoreleasepool {
        id<MTLTexture> target = texture(QW,QH,YES);
        QPixel *a = buffer(exact), *b = buffer(exact), *initial = buffer(exact);
        stage = "motion";
        // 12 quarter-pixel steps cover every relative phase of the two grids.
        for (int t=0; t<12; ++t) {
            frame(t);
            draw(exact,target,picture,nil,nil,0,YES,a);
            draw(exact,target,picture,nil,nil,0,NO,b);
            check_bounds(exact,b);
            profiles(a,b);
            if (!t) memcpy(initial,b,bytes(exact));
        }
        stage = "cut and return";
        for (int y=0; y<SH; ++y) for (int x=0; x<SW; ++x) source[y][x] = cut;
        upload(picture);
        draw(exact,target,picture,nil,nil,0,NO,b);
        for (int i=0; i<QW*QH; ++i)
            if (!equal(b[i],cut)) bad("previous image survived cut",i%QW,i/QW);
        frame(0);
        draw(exact,target,picture,nil,nil,0,NO,b);
        REQUIRE(!memcmp(initial,b,bytes(exact)));
        free(initial); free(a); free(b);
        report();
    }
}

static void layers(void) {
    @autoreleasepool {
        stage = "separate UI";
        QFrame f = bars;
        id<MTLTexture> target = texture(f.width,f.height,YES);
        QPixel *clean = buffer(f), *composed = buffer(f), *test = buffer(f);
        draw(f,target,picture,nil,nil,0,NO,clean);
        draw(f,target,picture,nil,ui,0,NO,composed);
        draw(f,target,picture,nil,ui,0,YES,test);
        // Classify the fully covered regions from the 2x2 UI footprint.
        // Fractional edges are covered separately by overlay-alpha.sh.
        for (int y=0; y<QH; ++y) for (int x=0; x<QW; ++x) {
            int i = (y+f.top)*QW+x;
            int u = first(x,SW,QW), v = first(y,SH,QH);
            BOOL inside = u>=300 && u+1<540;
            if (inside && v>=480 && v+1<600) {
                if (!equal(composed[i],badge) || !equal(test[i],badge)) bad("opaque UI",x,y);
            } else if (inside && v>=30 && v+1<90) {
                if (!equal(composed[i],test[i]) || equal(composed[i],bg) || equal(composed[i],badge))
                    bad("partial coverage on constant field",x,y);
            } else if (u+1<300 || u>=540 || v+1<30 || (v>=90 && v+1<480) || v>=600) {
                if (!equal(composed[i],clean[i])) bad("transparent UI contaminated world",x,y);
            }
        }
        // Invert the picture. The opaque badge must retain its colour and position.
        draw(f,target,picture,nil,ui,8,NO,test);
        REQUIRE(equal(test[(f.top+720)*QW+500],badge));
        QPixel inverted = test[(f.top+10)*QW+10];
        for (int k=0; k<3; ++k) REQUIRE(inverted.c[k] == 255-bg.c[k]);

        stage = "FPS history and placement";
        const u64 show = 1ull<<20, hide = 2ull<<20;
        for (int path=0; path<2; ++path) {
            generatedPath = path;
            clock_ns += 1000000000ull;
            draw(f,target,picture,nil,ui,show,NO,test);
            REQUIRE(testHud.chars[0] == hud_char_code('-'));
            clock_ns += 16666667ull;
            draw(f,target,picture,nil,ui,show,NO,test);
            const char *line = path ? "30.0 FPS | FG 60.0 FPS" : "60.0 FPS | 16.7 ms";
            REQUIRE(testHud.count == strlen(line));
            for (unsigned i=0; i<testHud.count; ++i)
                REQUIRE(testHud.chars[i] == hud_char_code(line[i]));
            // The full drawable viewport must be restored before drawing the HUD.
            const float *r = testHud.rect;
            BOOL inkInBar = NO;
            for (int y=0; y<f.height; ++y) for (int x=0; x<f.width; ++x) {
                int i = y*f.width+x;
                if (equal(test[i],composed[i])) continue;
                if (x<r[0] || x>=r[0]+r[2] || y<r[1] || y>=r[1]+r[3])
                    bad("FPS leaked outside its rectangle",x,y);
                REQUIRE(test[i].c[3] == 255);
                // Green digits on black, excluding the blue pill and grey border.
                const uint8_t *p = test[i].c;
                if (y<f.top && p[1]>p[0] && p[0]>p[2]) inkInBar = YES;
            }
            REQUIRE(inkInBar);
            draw(f,target,picture,nil,ui,hide,NO,test);
            REQUIRE(!memcmp(test,composed,bytes(f)));
            clock_ns += 2000000000ull;
            draw(f,target,picture,nil,ui,show,NO,test);
            REQUIRE(testHud.chars[0] == hud_char_code('-'));
            draw(f,target,picture,nil,ui,hide,NO,test);
        }
        generatedPath = 0;

        stage = "controls and menu";
        const u64 controls = (13ull<<56) | (1ull<<24); // camera speed, no picture bits
        draw(f,target,picture,nil,ui,controls,NO,test);
        REQUIRE(!memcmp(test,composed,bytes(f)));
        draw(f,target,picture,nil,ui,controls | (1ull<<63),NO,test);
        struct mod_layout box = mod_fit(f.width,f.height,atomic_load(&layer_scale));
        BOOL changed = NO;
        for (int y=0; y<f.height; ++y) for (int x=0; x<f.width; ++x) {
            int i = y*f.width+x;
            if (equal(test[i],composed[i])) continue;
            if (x<box.x || x>=box.x+box.w || y<box.y || y>=box.y+box.h)
                bad("panel changed pixels outside its viewport",x,y);
            REQUIRE(test[i].c[3] == 255);
            changed = YES;
        }
        REQUIRE(changed);
        draw(f,target,picture,nil,ui,0,NO,test);
        REQUIRE(!memcmp(test,composed,bytes(f)));
        free(test); free(composed); free(clean);
    }
}

int main(int argc, char **argv) {
    @autoreleasepool {
        stage = "configuration";
        REQUIRE(argc == 3);
        r7 = getenv("VICTORY_METAL_PRESENT_STRENGTH") && atof(getenv("VICTORY_METAL_PRESENT_STRENGTH")) == 1.0;
        REQUIRE(!setenv("VICTORY_METAL_PRESENT_ASPECT","fit",1));
        REQUIRE(!setenv("VICTORY_METAL_FPS_OVERLAY","0",1));
        REQUIRE(!setenv("VICTORY_METAL_UPSCALE_QHD",argv[1],1));
        REQUIRE(!setenv("VICTORY_METAL_PRESENT_SHARP",argv[2],1));
        const BOOL enabled = !strcmp(argv[1],"1") && !strcmp(argv[2],"1");
        REQUIRE(qhd_requested() == enabled);
        device = MTLCreateSystemDefaultDevice();
        if (!device) { fprintf(stderr,"SKIPPED: QHD requires Metal\n"); return 77; }
        queue = [device newCommandQueue];
        REQUIRE(queue && make_present_pipeline() && overlay_pipeline && blend_pipeline && fps_hud_pipeline);
        picture = texture(SW,SH,NO);
        make_ui();
        frame(0);
        if (!enabled) {
            stage = "disabled parity";
            equivalent(exact,picture,nil,ui);
            equivalent(exact,picture,picture,ui);
            printf("QHD=%s sharp=%s: original pixels preserved\n",argv[1],argv[2]);
            return 0;
        }
        REQUIRE(mod_pipeline());
        MTLViewport v = {0,0,QW,QH,0,1};
        REQUIRE(qhd_fit(SW,SH,v));
        REQUIRE(qhd_for_look(0) && qhd_for_look(4u << 4));
        REQUIRE(!qhd_for_look(5u << 4) && !qhd_for_look((5u << 4) | 8u | (2u << 12)));
        REQUIRE(!qhd_fit(SW-1,SH,v) && !qhd_fit(SW,SH-1,v));
        v.width -= 1;
        REQUIRE(!qhd_fit(SW,SH,v));
        v.width += 1; v.height -= 1;
        REQUIRE(!qhd_fit(SW,SH,v));

        stage = "1080p fallback";
        equivalent(native,picture,nil,nil);
        stage = "other source extent";
        id<MTLTexture> small = texture(1280,720,NO);
        upload(small);
        equivalent(exact,small,nil,nil);
        stage = "blend fallback";
        equivalent(native,picture,ui,nil);
        equivalent(exact,picture,small,nil);
        if (getenv("VICTORY_FRAMEGEN") && !strcmp(getenv("VICTORY_FRAMEGEN"),"1")) {
            stage = "frame blend, stationary, moving, UI and lens";
            blend_quality(exact);
            blend_quality(bars);
            puts("QHD blended midpoint matches both filtered inputs at fit and full screen");
        } else equivalent(exact,picture,ui,nil);
        stage = "overlay only";
        equivalent(bars,nil,nil,ui);
        motion();
        stage = "2560x1600 fit";
        fitted(bars);
        stage = "4112x2580 fit";
        fitted(large);
        if (r7) {
            id<MTLTexture> target = texture(large.width,large.height,YES);
            double costs[2] = {0};
            frame(3);
            for (int i=0; i<36; ++i) for (int j=0; j<2; ++j) {
                int variant = (i & 1) ^ j;
                draw(large,target,picture,nil,nil,0,!variant,NULL);
                REQUIRE(isfinite(gpu_ms) && gpu_ms > 0);
                if (i >= 4) costs[variant] += gpu_ms;
            }
            printf("Fitted GPU time at %dx%d, 32 pairs, baseline/QHD %.4f/%.4f ms\n",
                   large.width,large.rows,costs[0]/32,costs[1]/32);
        }
        layers();
        puts("QHD: 12 moving phases, hard cut, fallback paths, fitted bars, UI and controls passed");
    }
    return 0;
}
OBJC
} > "$tmp/qhd.m"
/usr/bin/clang -O2 -fobjc-arc -fblocks -Wall -Wno-unused-function \
    -framework Foundation -framework CoreGraphics -framework CoreText -framework Metal \
    "$tmp/qhd.m" -o "$tmp/qhd"
# Each process starts with fresh dispatch_once state for the real switch gates.
unset VICTORY_FRAMEGEN
"$tmp/qhd" 0 1
"$tmp/qhd" 1 0
VICTORY_METAL_PRESENT_STRENGTH=0.4 "$tmp/qhd" 1 1
VICTORY_METAL_PRESENT_STRENGTH=1.0 "$tmp/qhd" 1 1
VICTORY_FRAMEGEN=1 VICTORY_METAL_PRESENT_STRENGTH=0.6 "$tmp/qhd" 1 1
