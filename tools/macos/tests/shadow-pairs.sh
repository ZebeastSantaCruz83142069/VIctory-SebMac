#!/bin/sh
# Build the shipping shadow and threadgroup paths under Rosetta. Exercise the
# real indirect fallback and compare paired filtering with a per-pixel oracle.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <math.h>
#include <stdint.h>
#include <string.h>
typedef uint64_t u64;
static id<MTLDevice> device;
#include <stdlib.h>
#include <stdatomic.h>
#include <os/lock.h>
static os_unfair_lock conc_lock = OS_UNFAIR_LOCK_INIT;
static u64 now_ns(void) { return 1; }
#define OBJ(handle) ((__bridge id)(void *)(uintptr_t)(handle))
static u64 handle(id object) { return (u64)(uintptr_t)(__bridge void *)object; }
OBJC
    sed -n '/^static const char \*SHADOW_PAIRS_SOURCE =/,/^static void conc_drop(u64 handle)/{ /^static void conc_drop(u64 handle)/!p; }
            /^@protocol victory_group_size/,/^static NTSTATUS make_pipeline(/{ /^static NTSTATUS make_pipeline(/!p; }' "$src"
    cat <<'OBJC'
enum { N = 256, STRIDE = N * 4 };
static float point(int x, int y, int c, int size) {
    x = x < 0 ? 0 : x >= size ? size - 1 : x;
    y = y < 0 ? 0 : y >= size ? size - 1 : y;
    return (float)((x*71 ^ y*97 ^ c*119 ^ (x+y)*5) & 255) / 256;
}
static float texel(float x, float y, int c, int size) {
    x = (x + .5f) * size / N - .5f;
    y = (y + .5f) * size / N - .5f;
    int ix = (int)floorf(x), iy = (int)floorf(y);
    float u = x - ix, v = y - iy;
    float a = point(ix, iy, c, size) * (1 - u) + point(ix+1, iy, c, size) * u;
    float b = point(ix, iy+1, c, size) * (1 - u) + point(ix+1, iy+1, c, size) * u;
    return a * (1 - v) + b * v;
}
static float oracle(int x, int y, int c, int size, int axis, float radius) {
    if (c == 3) return 0;
    float sum = 0, w = 0;
    for (float off = 1 - radius; off < radius; off++) {
        float weight = radius - fabsf(off);
        sum += weight * texel(x + (!axis ? off : 0), y + (axis ? off : 0), c, size);
        w += weight;
    }
    return sum / w;
}
static id<MTLTexture> make(int side, BOOL write) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float width:side height:side mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = write ? MTLTextureUsageShaderWrite : MTLTextureUsageShaderRead;
    id<MTLTexture> t = [device newTextureWithDescriptor:d];
    assert(t);
    return t;
}
// The original dispatch stands in with a sentinel color. A refused size or filter
// must write the entire grid, even after an eligible dispatch used this slot.
static void check(id<MTLCommandQueue> q, id<MTLComputePipelineState> base, int n, int axis, float radius, BOOL paired) {
    id<MTLTexture> input = make(n, NO), output = make(N, YES);
    __fp16 *pixels = calloc(4 * 512 * 512, sizeof(__fp16)); assert(pixels);
    for (int y=0; y<n; ++y) for (int x=0; x<n; ++x) for (int c=0; c<4; ++c)
        pixels[4*(y*n+x)+c] = point(x,y,c,n);
    [input replaceRegion:MTLRegionMake2D(0,0,n,n) mipmapLevel:0 withBytes:pixels bytesPerRow:8*n];
    id<MTLBuffer> constants = [device newBufferWithLength:1092 options:MTLResourceStorageModeShared];
    id<MTLBuffer> heap = [device newBufferWithLength:102*24 options:MTLResourceStorageModeShared];
    assert(heap && constants);
    float *f = constants.contents; f[271]=radius; f[272]=1.0f/512.0f;
    u64 *h=heap.contents;
    h[1] = input.gpuResourceID._impl; h[4] = output.gpuResourceID._impl;
    h[303]=constants.gpuAddress; h[305]=1092;
    uint32_t args[10]={0};
    u64 words[]={handle(base),handle(heap),0,(uintptr_t)args,sizeof args,32,32,1,8,8,1};
    assert(sb_bound(words, heap));
    h[305] = (1ull<<32) | 1091; assert(!sb_bound(words, heap)); h[305]=1092;
    args[5]=1; assert(!sb_bound(words, heap));
    args[5]=101*32; assert(!sb_bound(words, heap)); args[5]=0;
    args[4]=32; assert(!sb_bound(words, heap)); args[4]=0;
    id<MTLCommandBuffer> cb=[q commandBuffer];
    id<MTLComputeCommandEncoder> enc=[cb computeCommandEncoder];
    [enc useResource:constants usage:MTLResourceUsageRead];
    [enc useResource:input usage:MTLResourceUsageRead];
    [enc useResource:output usage:MTLResourceUsageWrite];
    [enc setComputePipelineState:base];
    [enc setBuffer:heap offset:0 atIndex:0];
    [enc setTexture:output atIndex:0];
    [enc setBytes:args length:sizeof args atIndex:2];
    assert(!sb_dispatch(enc, base, words));
    sb_add(handle(base), axis);
    assert(sb_dispatch(enc, base, words));
    sb_drop(handle(base));
    assert(!sb_dispatch(enc, base, words));
    [enc endEncoding];
    [cb commit]; [cb waitUntilCompleted];
    if (cb.error) NSLog(@"%@",cb.error);
    assert(cb.status==MTLCommandBufferStatusCompleted);
    [output getBytes:pixels bytesPerRow:8*N fromRegion:MTLRegionMake2D(0,0,N,N) mipmapLevel:0];
    for (int y=0; y<N; ++y) for (int x=0; x<N; ++x) for (int c=0; c<4; ++c) {
        float got=pixels[(y*N+x)*4+c], expect=paired ? oracle(x,y,c,n,axis,radius) : 2;
        if (!(fabsf(got-expect)<=0.0005f)) {
            fprintf(stderr,"shadow %dx%d axis %d radius %g (%d,%d) channel %d got %g expected %g\n",n,n,axis,radius,x,y,c,got,expect);
            abort();
        }
    }
    free(pixels);
}
int main(void) {
    @autoreleasepool {
        device=MTLCreateSystemDefaultDevice(); assert(device);
        id<MTLCommandQueue> q = [device newCommandQueue]; assert(q);
        NSError *error=nil;
        NSString *source=@"#include <metal_stdlib>\nusing namespace metal;\nkernel void standard(texture2d<float, access::write> out [[texture(0)]], uint2 xy [[thread_position_in_grid]]) {out.write(float4(2.0f),xy);}";
        id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&error];
        if(!lib) NSLog(@"%@",error);
        MTLComputePipelineDescriptor *desc=[MTLComputePipelineDescriptor new];
        desc.computeFunction=[lib newFunctionWithName:@"standard"]; assert(desc.computeFunction);
        const u64 tg[3]={8,8,1}, bad[3]={8,0,1}, enormous[3]={1024,1024,32}, wrong[3]={2,8,1};
        const u64 missing[3]={0}, overflow[3]={1,2,UINT64_MAX};
        assert(!gs_fits(missing,1024) && !gs_fits(bad,1024) && !gs_fits(enormous,1024) && !gs_fits(overflow,UINT64_MAX));
        assert(gs_fits(tg,64) && !gs_fits(tg,63));
        assert(!gs_tell(desc,bad,0)); assert(!gs_tell(desc,enormous,0));
        const int enabled=group_size_on();
        assert(gs_tell(desc,tg,0)==enabled);
        id<MTLComputePipelineState> base = [device newComputePipelineStateWithDescriptor:desc options:0 reflection:nil error:&error];
        if(!base) NSLog(@"%@",error);
        assert(base);
        assert(!gs_tell(desc,wrong,handle(base)));
        assert(gs_tell(desc,tg,handle(base))==enabled);
        assert(gs_fits(tg,base.maxTotalThreadsPerThreadgroup));
        assert(gs_matches(tg,handle(base)));
        if(enabled) assert(gs_of(handle(base)).width==8 && !gs_matches(wrong,handle(base)));
        assert(sb_make());
        unsigned cases=0;
        for(int axis=0;axis<2;axis++) {
            for(int n=N;n<=2*N;n*=2) for(int r=0;r<4;r++) @autoreleasepool {
                const float radii[4]={1,1.5f,5,16};
                check(q,base,n,axis,radii[r],YES); cases++;
            }
            check(q,base,128,axis,5,NO);
            check(q,base,256,axis,1.25f,NO);
            check(q,base,512,axis,NAN,NO); cases+=3;
        }
        printf("shadow-pairs: %u pixels, two axes, two source sizes, indirect fallback, threadgroup hint %s\n",cases*N*N,enabled ? "on" : "off");
    }
}
OBJC
} > "$tmp/test.m"
clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror -Wno-unused-function -Wno-unused-variable \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
VICTORY_METAL_GROUP_SIZE=0 "$tmp/test"
VICTORY_METAL_GROUP_SIZE=1 "$tmp/test"
