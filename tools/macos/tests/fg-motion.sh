#!/bin/sh
# Run the embedded SDR resolve on synthetic textures. Requires macOS with Metal.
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
OBJC
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src"
    cat <<'OBJC'
enum { R = 80, W = 2 * R };
static id<MTLTexture> texture(id<MTLDevice> dev, int w, int h, MTLPixelFormat format,
                              const void *data, int bytes) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
        width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = data ? MTLTextureUsageShaderRead : MTLTextureUsageShaderWrite;
    id<MTLTexture> t = [dev newTextureWithDescriptor:d];
    assert(t);
    if (data) [t replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:data bytesPerRow:w*bytes];
    return t;
}
static id<MTLTexture> field(id<MTLDevice> dev, int w, int h, float x, float y, float z) {
    float (*data)[4] = calloc(w*h, sizeof *data);
    assert(data);
    for (int i = 0; i < w*h; ++i) {
        data[i][0] = x; data[i][1] = y; data[i][2] = z; data[i][3] = 1;
    }
    id<MTLTexture> t = texture(dev, w, h, MTLPixelFormatRGBA32Float, data, sizeof *data);
    free(data);
    return t;
}
int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [dev newCommandQueue];
        assert(queue);
        MTLCompileOptions *opts = [MTLCompileOptions new];
        opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT)};
        NSError *err = nil;
        id<MTLLibrary> lib = [dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE]
                                            options:opts error:&err];
        if (!lib) { NSLog(@"%@", err); return 1; }
        id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:
            [lib newFunctionWithName:@"mvfg_resolve_sdr"] error:&err];
        if (!pipe) { NSLog(@"%@", err); return 1; }
        for (int vertical = 0; vertical <= 1; ++vertical)
        for (int doubled = 0; doubled <= 1; ++doubled) {
            int aw = doubled && !vertical ? W : R, ah = doubled && vertical ? W : R;
            int x = vertical ? 40 : 80, y = vertical ? 80 : 40;
            int dx = vertical ? 0 : 8, dy = vertical ? 8 : 0;
            // Same 16 output pixels of motion on both grids. Only A's width or height changes.
            struct fg_k k = { .rsz={R,R}, .rsz_a={aw,ah}, .osz={W,W}, .vscale={1,1},
                .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=0.1f, .farp=100 };
            uint32_t a[W*W], b[W*W];
            for (int i = 0; i < W*W; ++i) { a[i] = 0xff000000u; b[i] = 0xff00ff00u; }
            a[(y+dy)*W+x+dx] = 0xffffffffu; // white only at the correct half-step
            id<MTLTexture> out = texture(dev,W,W,MTLPixelFormatRGBA8Unorm,NULL,4);
            id<MTLTexture> inputs[] = {
                texture(dev,W,W,MTLPixelFormatRGBA8Unorm,a,4), texture(dev,W,W,MTLPixelFormatRGBA8Unorm,b,4),
                field(dev,R,R,0.5f,0,0), field(dev,R,R,dx,dy,0),
                field(dev,aw,ah,0.5f,0,0), field(dev,aw,ah,dx*aw/R,dy*ah/R,0)
            };
            id<MTLTexture> level = field(dev,R,R,dx,dy,0.5f);
            id<MTLBuffer> keys = [dev newBufferWithLength:(2*R*R+4)*sizeof(uint32_t) options:MTLResourceStorageModeShared];
            assert(keys);
            uint32_t *words = keys.contents;
            for (int hole = 0; hole <= 1; ++hole)
            for (int cut = 0; cut <= 1; ++cut) {
                for (int i = 0; i < R*R; ++i) words[i] = !hole;
                // Inject counts at and just below the strict cut boundary.
                words[2*R*R] = words[2*R*R+1] = 100;
                words[2*R*R+2] = FG_CUT_PCT - cut;
                id<MTLCommandBuffer> cb = [queue commandBuffer];
                id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
                [c setComputePipelineState:pipe];
                [c setBytes:&k length:sizeof k atIndex:0];
                [c setBuffer:keys offset:0 atIndex:1];
                for (int i = 0; i < 6; ++i) [c setTexture:inputs[i] atIndex:i];
                [c setTexture:level atIndex:7]; [c setTexture:out atIndex:8];
                [c dispatchThreadgroups:MTLSizeMake(W/8,W/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
                [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
                if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return 1; }
                uint8_t p[4];
                [out getBytes:p bytesPerRow:4 fromRegion:MTLRegionMake2D(x,y,1,1) mipmapLevel:0];
                // Cut copies green B. A hole takes white A. Otherwise both have equal weight.
                int expected = cut ? 0 : hole ? 255 : 128;
                int tolerance = cut ? 0 : 1;
                if (abs(p[0]-expected) > tolerance || p[1] != 255 ||
                    abs(p[2]-expected) > tolerance || p[3] != 255) {
                    NSLog(@"A %dx%d vertical %d hole %d cut %d got %d %d %d %d",
                        aw,ah,vertical,hole,cut,p[0],p[1],p[2],p[3]);
                    return 1;
                }
            }
        }
    }
    return 0;
}
OBJC
} | xcrun clang -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/fg-motion"
"$tmp/fg-motion"
echo 'FG motion checks passed'
