#!/bin/sh
# Exercise the actual Zver shaders on Metal, without starting a title or Wine.
# Based on VIctory Metal 49001f3c's tools/metal/rgb9e5/run.sh.
set -eu
cd "$(dirname "$0")/../../.."
bin=$(mktemp -t zver-rgb9)
trap 'unlink "$bin"' EXIT
{
cat <<'HEAD'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
HEAD
sed -n '
    /^#define PACK_RGB9E5 /,/^$/p
    /^static id<MTLLibrary> rgb9_library(/,/^}/p
    /^static const char \*AMBIENT_SOURCE =/,/^    "}\\n";/p
    /^static const char \*UPSCALE_SOURCE =/,/^    "}\\n";/p
' tools/macos/metal-bridge.sh
cat <<'TEST'
static id<MTLTexture> tex(MTLPixelFormat fmt, int w, int h) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt
        width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    id<MTLTexture> t = [device newTextureWithDescriptor:d];
    assert(t);
    return t;
}
static double finish(id<MTLCommandBuffer> cb) {
    [cb commit];
    [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted) {
        NSLog(@"%@", cb.error);
        exit(2);
    }
    return (cb.GPUEndTime - cb.GPUStartTime) * 1e6;
}
static int cmp(const void *a, const void *b) {
    double d = *(const double *)a - *(const double *)b;
    return (d > 0) - (d < 0);
}
static id<MTLComputePipelineState> pipeline(id<MTLLibrary> lib, NSString *name) {
    NSError *error = nil;
    id<MTLFunction> fn = [lib newFunctionWithName:name];
    assert(fn);
    id<MTLComputePipelineState> p = [device newComputePipelineStateWithFunction:fn error:&error];
    if (!p) { NSLog(@"%@",error); exit(2); }
    return p;
}
static void equal(const char *name, const uint32_t *a, const uint32_t *b, size_t n) {
    size_t bad = 0;
    for (size_t i=0; i<n; ++i)
        if (a[i] != b[i] && !bad++) fprintf(stderr,"%s first difference %zu: %08x vs %08x\n",name,i,a[i],b[i]);
    printf("%s: %zu differences / %zu words\n",name,bad,n);
    if (bad) exit(3);
}
// Check the carry boundary and its two nearest neighbours for all exponents.
// Probe each channel and unpack all 512 component values at each exponent.
static void boundaries(void) {
    enum { n = 32*512 };
    static float inputs[n][4];
    for (int i=0; i<n; i++) {
        float edge = ldexpf(511.5f,(i>>9)-24);
        inputs[i][(i%9)/3] = i%3 == 0 ? nextafterf(edge,0) : i%3 == 1 ? edge : nextafterf(edge,INFINITY);
        inputs[i][(i%9/3+1)%3] = ldexpf((i&511)+0.5f,(i>>9)-24);
    }
    NSString *probe = @"\nkernel void rgb_probe(device const float4 *src [[buffer(0)]],"
        " device uint4 *dst [[buffer(1)]], uint i [[thread_position_in_grid]]) {"
        " uint w = ((i >> 9) << 27) | ((i & 511) * 0x40201u);"
        " dst[i] = uint4(pack9995(src[i].xyz), as_type<uint3>(unpack9995(w))); }";
    NSString *src = [[NSString stringWithUTF8String:AMBIENT_SOURCE] stringByAppendingString:probe];
    id<MTLBuffer> input = [device newBufferWithBytes:inputs length:sizeof inputs options:MTLResourceStorageModeShared];
    id<MTLBuffer> out[2];
    for (int i=0; i<2; ++i) {
        NSError *err = nil;
        NSString *code = i ? [@"#define FAST_RGB9E5 1\n" stringByAppendingString:src] : src;
        id<MTLLibrary> lib = [device newLibraryWithSource:code options:nil error:&err];
        if (!lib) { NSLog(@"%@",err); exit(2); }
        out[i] = [device newBufferWithLength:sizeof inputs options:MTLResourceStorageModeShared];
        memset(out[i].contents,i ? 0xaa : 0x55,sizeof inputs);
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
        [e setComputePipelineState:pipeline(lib,@"rgb_probe")];
        [e setBuffer:input offset:0 atIndex:0];
        [e setBuffer:out[i] offset:0 atIndex:1];
        [e dispatchThreads:MTLSizeMake(n,1,1) threadsPerThreadgroup:MTLSizeMake(64,1,1)];
        [e endEncoding];
        finish(cb);
    }
    equal("ambient pack + unpack",out[0].contents,out[1].contents,n*4);
}
static void upscale(NSString *name, float strength, uint32_t hdr, int tile, int limit) {
    const int edges = limit==2;
    const int w = edges ? 1917 : 1920, h = edges ? 1079 : 1080, n=w*h;
    enum { samples=32 };
    static __fp16 pixels[1920*1080][4];
    static uint32_t output[2][1920*1080];
    unsigned seed=123;
    for (int i=0; i<n; ++i)
        for (int k=0; k<3; ++k) {
            seed = 1664525u * seed + 1013904223u;
            uint16_t bits = i<65536 ? i : seed>>16;
            if (edges) pixels[i][k] = ((i%w)/11+(i/w)/17)%2 ? 0.75f : 0.125f;
            else if (i<131072) memcpy(&pixels[i][k], &bits, 2);
            else pixels[i][k] = (float)(seed>>8)/4096000.f;
        }
    id<MTLTexture> src = tex(MTLPixelFormatRGBA16Float,w,h), dst = tex(MTLPixelFormatR32Uint,w,h);
    [src replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:pixels bytesPerRow:w*8];
    id<MTLComputePipelineState> p[2];
    for (int m=0; m<2; ++m) {
        const char *flag = "VICTORY_METALFX_FAST_PACK";
        setenv(flag,m ? "1" : "0",1);
        NSError *err = nil;
        // A fallback to the baseline must not count as a successful fast test.
        NSString *src = [NSString stringWithUTF8String:UPSCALE_SOURCE];
        if (m) src = [@"#ifndef FAST_RGB9E5\n#error fast path failed\n#endif\n" stringByAppendingString:src];
        if (limit==1 || (edges && m)) src = [@"#define SHARPEN_LIMIT 1\n" stringByAppendingString:src];
        if (tile && m) src = [@"#define SHARPEN_TILE 1\n" stringByAppendingString:src];
        id<MTLLibrary> lib = rgb9_library(src.UTF8String,flag,nil,&err);
        if (!lib) { NSLog(@"%@",err); exit(2); }
        p[m] = pipeline(lib,name);
    }
    struct { uint32_t w,h; float strength; uint32_t hdr; float sx,sy; } args = {w,h,strength,hdr,1,1};
    double times[2][samples];
    for (int j=-4; j<samples; ++j)
        for (int k=0; k<2; ++k) @autoreleasepool {
            int m=(j+4+k)%2;
            if (j==-4) {
                memset(output[m],m ? 0x55 : 0xaa,sizeof output[m]);
                [dst replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:output[m] bytesPerRow:w*4];
            }
            id<MTLCommandBuffer> cb = [queue commandBuffer];
            id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
            [e setComputePipelineState:p[m]];
            [e setTexture:src atIndex:0];
            [e setTexture:dst atIndex:1];
            [e setBytes:&args length:sizeof args atIndex:0];
            [e dispatchThreadgroups:MTLSizeMake((w+7)/8,(h+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
            [e endEncoding];
            double us=finish(cb);
            if (j>=0) times[m][j]=us;
            if (j==-4)
                [dst getBytes:output[m] bytesPerRow:w*4 fromRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0];
        }
    printf("tile=%d limit=%d ",tile,limit);
    if (edges) {
        // Exact grayscale steps have no detail to recover. Count ringing
        // beyond the two plateaus, including the partial groups at right/bottom.
        int halos[2]={0};
        for (int m=0;m<2;m++) for (int i=0;i<n;i++) {
            uint32_t v=output[m][i];
            float red=ldexpf(v&511,(int)(v>>27)-24);
            if (red<0.125f || red>0.75f) halos[m]++;
            if (m) assert(red==(float)pixels[i][0]);
        }
        printf("overshoot pixels %d -> %d / %d\n",halos[0],halos[1],n);
        assert(halos[0]>0 && !halos[1]);
    } else equal(name.UTF8String,output[0],output[1],n);
    for (int m=0; m<2; ++m) {
        qsort(times[m],samples,sizeof(double),cmp);
        printf("hdr=%u strength=%g %s median %.2f us p95 %.2f us\n",hdr,strength,m?"fast":"base",
               (times[m][15]+times[m][16])/2,times[m][30]);
    }
}
int main(void) {
    @autoreleasepool {
        device=MTLCreateSystemDefaultDevice();
        queue=[device newCommandQueue];
        assert(queue);
        puts(device.name.UTF8String);
        boundaries();
        upscale(@"upscale_sharpen_packed",0.2f,1,1,2);
        upscale(@"upscale_sharpen_packed",0.2f,0,1,2);
        upscale(@"upscale_sharpen_packed",0.2f,1,1,1);
        upscale(@"upscale_sharpen_packed",0.2f,0,1,1);
        upscale(@"upscale_sharpen_packed",0.2f,1,0,0);
        upscale(@"upscale_sharpen_packed",0.2f,0,0,0);
        upscale(@"upscale_sharpen_packed",0,1,0,0);
        upscale(@"upscale_plain_packed",0,1,0,0);
    }
    return 0;
}
TEST
} | /usr/bin/clang -O2 -fobjc-arc -Wall -fblocks -x objective-c - -framework Metal -framework Foundation -o "$bin"
"$bin"
