#!/bin/sh
# Exercise the actual Metal overlay shader and its blend descriptor on synthetic texels only.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <stdatomic.h>
typedef unsigned long long u64;
static id<MTLDevice> device;
OBJC
    sed -n '/^static id<MTLRenderPipelineState> present_pipeline,/p; /^static NSString \*const PRESENT_SOURCE = @/,/^    ".*";$/p; /^static MTLCompileOptions \*fitted_sharpness(void)$/,/^}$/p; /^static id<MTLRenderPipelineState> make_present_pipeline(void)$/,/^}$/p' "$src"
    sed -n '/^static int present_fit(void)$/,/^}$/p; /^static BOOL present_viewport(/,/^}$/p; /^\/\/ PRESENT_PLANES_BEGIN/,/^\/\/ PRESENT_PLANES_END/p' "$src"
    cat <<'OBJC'
typedef uint8_t Grid[5][5][4]; // BGRA, including a black border around the viewport
static void draw(id<MTLCommandQueue> queue, const uint8_t *rgba, int h, int wOut, int hOut, Grid pixels) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
        width:2 height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> tex = [device newTextureWithDescriptor:d];
    [tex replaceRegion:MTLRegionMake2D(0,0,2,h) mipmapLevel:0 withBytes:rgba bytesPerRow:8];
    d.pixelFormat = MTLPixelFormatBGRA8Unorm;
    d.width = d.height = 5;
    d.usage = MTLTextureUsageRenderTarget;
    id<MTLTexture> out = [device newTextureWithDescriptor:d];
    assert(tex && out);
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = out;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].storeAction = MTLStoreActionStore;
    rp.colorAttachments[0].clearColor = MTLClearColorMake(0,0,0,1);
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLRenderCommandEncoder> e = [cb renderCommandEncoderWithDescriptor:rp];
    [e setViewport:(MTLViewport){1,1,wOut,hOut,0,1}];
    [e setRenderPipelineState:overlay_pipeline];
    [e setFragmentTexture:tex atIndex:0];
    [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [e endEncoding]; [cb commit]; [cb waitUntilCompleted];
    assert(cb.status == MTLCommandBufferStatusCompleted);
    [out getBytes:pixels bytesPerRow:20 fromRegion:MTLRegionMake2D(0,0,5,5) mipmapLevel:0];
}
static void check(const uint8_t *p, int r, int g, int b) {
    if (abs(p[2]-r)>1 || abs(p[1]-g)>1 || abs(p[0]-b)>1 || p[3]!=255) {
        fprintf(stderr, "overlay expected %d %d %d 255, got %d %d %d %d\n",r,g,b,p[2],p[1],p[0],p[3]);
        exit(1);
    }
}
static void check_planes(id<MTLCommandQueue> queue) {
    setenv("VICTORY_METAL_PRESENT_ASPECT", "fit", 1);
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
        width:2 height:1 mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> base = [device newTextureWithDescriptor:d], ui = [device newTextureWithDescriptor:d];
    const uint8_t blue[] = {0,0,255,255, 0,0,255,255}, red[] = {255,0,0,128, 255,0,0,128};
    [base replaceRegion:MTLRegionMake2D(0,0,2,1) mipmapLevel:0 withBytes:blue bytesPerRow:8];
    [ui replaceRegion:MTLRegionMake2D(0,0,2,1) mipmapLevel:0 withBytes:red bytesPerRow:8];
    d.height = 2;
    id<MTLTexture> square = [device newTextureWithDescriptor:d];
    d.height = 1; d.pixelFormat = MTLPixelFormatBGRA8Unorm;
    id<MTLTexture> bgra = [device newTextureWithDescriptor:d];
    assert(base && ui && square && bgra);
    assert(pair_planes(base,nil,ui,nil) && pair_planes(base,ui,ui,base));
    assert(!pair_planes(nil,ui,nil,ui) && !pair_planes(base,ui,nil,ui) && !pair_planes(nil,ui,base,ui));
    assert(!pair_planes(base,ui,base,nil) && !pair_planes(base,nil,base,ui));
    assert(!pair_planes(base,ui,base,square) && !pair_planes(base,ui,base,bgra));
    assert(!pair_planes(base,ui,square,ui) && !pair_planes(base,ui,bgra,ui));

    d.width = d.height = 4;
    d.usage = MTLTextureUsageRenderTarget;
    id<MTLTexture> out = [device newTextureWithDescriptor:d];
    assert(out && blend_pipeline);
    // Reuse one target. Each missing layer must erase the previous one.
    for (int mode = 4; mode >= 0; mode--) {
        id<MTLTexture> p = (mode & 1) || mode == 4 ? base : nil;
        id<MTLTexture> o = mode & 2 ? ui : nil;
        MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
        rp.colorAttachments[0].texture = out;
        rp.colorAttachments[0].storeAction = MTLStoreActionStore;
        MTLViewport view;
        BOOL bars = prepare_planes(rp,p,o,&view);
        assert(bars == (mode != 0) && rp.colorAttachments[0].loadAction == MTLLoadActionClear);
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLRenderCommandEncoder> e = [cb renderCommandEncoderWithDescriptor:rp];
        draw_planes(e,out,p,mode == 4 ? ui : nil,o,bars,view);
        [e endEncoding]; [cb commit]; [cb waitUntilCompleted];
        assert(cb.status == MTLCommandBufferStatusCompleted);
        uint8_t pixels[4][4][4];
        [out getBytes:pixels bytesPerRow:16 fromRegion:MTLRegionMake2D(0,0,4,4) mipmapLevel:0];
        check(pixels[0][1],0,0,0); check(pixels[3][2],0,0,0);
        if (mode == 4) check(pixels[1][1],128,0,128);
        else check(pixels[1][1],o ? 128 : 0,0,p ? (o ? 127 : 255) : 0);
    }
    // Overlay alone still needs a black background with no letterboxing.
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = out;
    MTLViewport view;
    assert(!prepare_planes(rp,nil,square,&view) && rp.colorAttachments[0].loadAction == MTLLoadActionClear);
    assert(!prepare_planes(rp,square,nil,&view) && rp.colorAttachments[0].loadAction == MTLLoadActionDontCare);
}
int main(void) {
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [device newCommandQueue];
        Grid a, b;
        setenv("VICTORY_METAL_PRESENT_SHARP", "1", 1);
        assert(queue && make_present_pipeline() && overlay_pipeline && fps_hud_pipeline);
        check_planes(queue);
        for (int hidden = 0; hidden <= 255; hidden += 255) {
            // Opaque white and a transparent neighbour, first black then magenta.
            const uint8_t edge[] = {255,255,255,255, hidden,0,hidden,0};
            draw(queue,edge,1,3,1,a);
            check(a[1][1],255,255,255); check(a[1][2],128,128,128); check(a[1][3],0,0,0);
            check(a[0][2],0,0,0); check(a[1][0],0,0,0);
        }
        // Four contributing texels at the centre, with distinct colours and coverage.
        const uint8_t tile[] = {255,0,0,255, 0,255,0,128, 0,0,255,64, 255,0,255,0};
        draw(queue,tile,2,3,3,a);
        check(a[2][2],64,32,16); check(a[1][3],0,128,0); check(a[3][1],0,0,64);
        draw(queue,tile,2,2,2,a);
        present_pipeline = nil;
        setenv("VICTORY_METAL_PRESENT_SHARP", "0", 1);
        assert(make_present_pipeline() && overlay_pipeline && fps_hud_pipeline);
        draw(queue,tile,2,2,2,b);
        assert(memcmp(a,b,sizeof a)==0); // 1:1 must match nearest exactly
        check(b[1][2],0,128,0); check(b[2][1],0,0,64);
    }
    return 0;
}
OBJC
} | xcrun clang -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/overlay"
"$tmp/overlay"
echo 'Overlay alpha checks passed'
