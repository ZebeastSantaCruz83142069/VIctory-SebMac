#!/bin/sh
# The upscaler's input pass (VICTORY_METALFX_CLEAN_INPUT) on a synthetic picture: negative, NaN and infinite texels are
# made fit, every other texel is bit for bit as it was. Requires macOS with Metal.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
OBJC
    sed -n '/^static const char \*UPSCALE_CLEAN_SOURCE =/,/^    "}.*";$/p' "$src"
    cat <<'OBJC'
enum { W = 17, H = 9 }; // not whole 8x8 groups
static id<MTLTexture> picture(id<MTLDevice> dev) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float width:W height:H mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    return [dev newTextureWithDescriptor:d];
}
int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        NSError *e = nil;
        MTLCompileOptions *co = [MTLCompileOptions new];
        co.fastMathEnabled = NO;
        id<MTLLibrary> l = [dev newLibraryWithSource:[NSString stringWithUTF8String:UPSCALE_CLEAN_SOURCE] options:co error:&e];
        if (!l) { NSLog(@"%@", e); return 1; }
        id<MTLComputePipelineState> p = [dev newComputePipelineStateWithFunction:[l newFunctionWithName:@"upscale_clean"] error:&e];
        assert(p);
        const __fp16 odd[8] = { -1e-4f, -0.0f, NAN, INFINITY, -INFINITY, 65504.0f, 6e-8f, -65504.0f };
        const __fp16 want[8] = { 0, 0, 0, 65504.0f, 0, 65504.0f, 6e-8f, 0 };
        __fp16 in[W * H * 4], out[W * H * 4];
        for (int i = 0; i < W * H * 4; i++) in[i] = i % 4 == 3 ? 0.25f : (i % 5 == 0 ? odd[(i / 5) % 8] : (__fp16)(i * 0.37f));
        id<MTLTexture> a = picture(dev), b = picture(dev);
        [a replaceRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0 withBytes:in bytesPerRow:W * 8];
        id<MTLCommandBuffer> c = [[dev newCommandQueue] commandBuffer];
        id<MTLComputeCommandEncoder> enc = [c computeCommandEncoder];
        [enc setComputePipelineState:p];
        [enc setTexture:a atIndex:0];
        [enc setTexture:b atIndex:1];
        [enc dispatchThreadgroups:MTLSizeMake((W + 7) / 8, (H + 7) / 8, 1) threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
        [enc endEncoding];
        [c commit];
        [c waitUntilCompleted];
        assert(c.status == MTLCommandBufferStatusCompleted);
        [b getBytes:out bytesPerRow:W * 8 fromRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0];
        int fixed = 0;
        for (int i = 0; i < W * H * 4; i++) {
            const int bad = i % 4 != 3 && i % 5 == 0;
            const __fp16 w = bad ? want[(i / 5) % 8] : in[i];
            fixed += bad;
            if (!(out[i] == w)) { printf("texel %d channel %d: %g in, %g out, %g wanted\n", i / 4, i % 4, (float)in[i], (float)out[i], (float)w); return 1; }
        }
        printf("upscale clean: %d channels made fit, %d left as they were\n", fixed, W * H * 4 - fixed);
    }
    return 0;
}
OBJC
} > "$tmp/clean.m"
clang -fobjc-arc -Wno-deprecated-declarations -framework Foundation -framework Metal "$tmp/clean.m" -o "$tmp/clean"
"$tmp/clean"
