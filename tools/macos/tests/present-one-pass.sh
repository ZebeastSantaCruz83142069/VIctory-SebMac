#!/bin/sh
# Exercise the shipping compositors against each other, without a window or game data.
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
static id<MTLTexture> field(int w, int h, int pattern) {
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:pattern ? MTLPixelFormatRGBA8Unorm : MTLPixelFormatBGRA8Unorm width:w height:h mipmapped:NO];
    d.storageMode=MTLStorageModeShared;
    d.usage=pattern ? MTLTextureUsageShaderRead : MTLTextureUsageRenderTarget;
    id<MTLTexture> t=[device newTextureWithDescriptor:d]; assert(t);
    if (pattern) {
        uint8_t *b=malloc(4*w*h); assert(b);
        for (int y=0; y<h; ++y) for (int x=0; x<w; ++x) {
            uint8_t *p=b+(y*w+x)*4;
            p[0]=x*87+y*67; p[1]=x*97+y*71; p[2]=x^y;
            p[3]=(pattern==1 || ((x+y)%7)==0) ? 255 : x%9 ? 0 : y*79;
        }
        [t replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:b bytesPerRow:w*4];
        free(b);
    }
    return t;
}
static double render(id<MTLCommandQueue> q, id<MTLTexture> target, id<MTLTexture> p, id<MTLTexture> ui,
                     id<MTLTexture> blend, int fast, int n) {
    id<MTLRenderPipelineState> one=present_one, exact=present_one_exact, raw=present_exact;
    if (!fast) present_one=present_one_exact=present_exact=nil;
    id<MTLCommandBuffer> cb=[q commandBuffer];
    for (int i=0;i<n;i++) {
        MTLRenderPassDescriptor *pass=[MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture=target;
        pass.colorAttachments[0].storeAction=MTLStoreActionStore;
        MTLViewport view;
        BOOL bars=prepare_planes(pass,p,ui,&view);
        id<MTLRenderCommandEncoder> enc=[cb renderCommandEncoderWithDescriptor:pass];
        draw_planes(enc,target,p,blend,ui,bars,view);
        [enc endEncoding];
    }
    [cb commit]; [cb waitUntilCompleted];
    assert(cb.status==MTLCommandBufferStatusCompleted);
    present_one=one; present_one_exact=exact; present_exact=raw;
    return 1000.0*(cb.GPUEndTime-cb.GPUStartTime)/n;
}
static void compare(id<MTLCommandQueue> q, int w, int h, int dw, int dh, int bench) {
    id<MTLTexture> base=field(w,h,1), ui=field(w+1,h-1,2), mid=field(w,h,2);
    id<MTLTexture> target=field(dw,dh,0);
    size_t n=(size_t)dw*dh*4;
    uint8_t *a=malloc(n), *b=malloc(n); assert(a&&b);
    for (int variant=0;variant<4;variant++) {
        id<MTLTexture> overlay=variant?ui:nil, picture=variant==2?nil:base, blend=variant==3?mid:nil;
        for (int fast=0;fast<2;fast++) {
            render(q,target,picture,overlay,blend,fast,1);
            [target getBytes:fast?b:a bytesPerRow:dw*4 fromRegion:MTLRegionMake2D(0,0,dw,dh) mipmapLevel:0];
        }
        unsigned peak=0, changed=0;
        for (size_t k=0;k<n;k++) {
            unsigned gap=(unsigned)abs((int)a[k]-b[k]);
            peak=gap>peak?gap:peak; changed+=gap>0;
        }
        printf("present %dx%d to %dx%d mode %d changed %u/%zu bytes, max difference %u\n",w,h,dw,dh,variant,changed,n,peak);
        fflush(stdout);
        assert(peak<=(variant==1?1:0));
    }
    if (bench) {
        double ms[2]={0};
        for(int trial=0;trial<6;trial++) for(int turn=0;turn<2;turn++) @autoreleasepool {
            int fast=(trial+turn)&1;
            ms[fast]+=render(q,target,base,ui,nil,fast,8);
        }
        printf("present synthetic %dx%d to %dx%d two draws %.4f ms, one draw %.4f ms\n",w,h,dw,dh,ms[0]/6,ms[1]/6);
    }
    free(a); free(b);
}
int main(void) {
    @autoreleasepool {
        setenv("VICTORY_METAL_PRESENT_ASPECT","fit",1);
        setenv("VICTORY_METAL_PRESENT_ONE_PASS","1",1);
        setenv("VICTORY_METAL_PRESENT_SHARP","1",1);
        device=MTLCreateSystemDefaultDevice(); assert(device);
        id<MTLCommandQueue> q=[device newCommandQueue]; assert(q);
        assert(make_present_pipeline() && present_one && present_one_exact && present_exact);
        compare(q,161,93,161,93,0);
        compare(q,161,93,211,137,0);
        compare(q,145,83,79,41,0);
        if (getenv("PRESENT_TIMES")) {
            compare(q,1920,1080,1920,1080,1);
            compare(q,1920,1080,3456,2160,1);
        }
        present_pipeline=nil;
        setenv("VICTORY_METAL_PRESENT_SHARP","0",1);
        assert(make_present_pipeline() && !present_one && !present_one_exact && !present_exact);
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror -Wno-unused-function -Wno-unused-variable \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
VICTORY_METAL_PRESENT_STRENGTH=1 "$tmp/test"
unset PRESENT_TIMES
VICTORY_METAL_PRESENT_STRENGTH=0.4 "$tmp/test"
