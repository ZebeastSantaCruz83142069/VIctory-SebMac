#!/bin/sh
# Exercise the real mean + raise Metal kernels on a synthetic floor and wall.
set -eu
src=${1:-"$(dirname "$0")/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
OBJC
    sed -n '/^#define PACK_RGB9E5 /,/^$/p; /^static const char \*AMBIENT_SOURCE =/,/^    ".*";$/p' "$src"
    cat <<'OBJC'
enum { W = 641, H = 363, CELLS = 64*36, POINTS = 160*90 };
enum { NIGHT, DAY, CUSTOM, FLAT, DISABLED, BRIGHT, LEVEL, NOSKY, POSTS, GAP, MIXED, CASES };
typedef struct {
    float level, strength, radius, near_z, tan_y, follow, most;
    uint32_t width, height, flat;
    float air;
    uint32_t slices;
    float jump, fresh, dt, held, mean_part, turn, least_part, most_part;
    float sky_gain, sky_least, sky_power, floor_r, floor_g, floor_b;
    uint32_t sky_width, sky_height;
    float reflect_least;
} Settings;
static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLComputePipelineState> kernel(id<MTLLibrary> lib, NSString *name) {
    NSError *error = nil;
    id<MTLComputePipelineState> pipe = [device newComputePipelineStateWithFunction:[lib newFunctionWithName:name] error:&error];
    if (!pipe) { NSLog(@"%@", error); exit(2); }
    return pipe;
}
static id<MTLTexture> image(MTLPixelFormat format, int w, int h, int rw) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = MTLTextureUsageShaderRead | (rw ? MTLTextureUsageShaderWrite : 0);
    id<MTLTexture> tex = [device newTextureWithDescriptor:d];
    assert(tex);
    return tex;
}
static id<MTLBuffer> buffer(size_t bytes) {
    id<MTLBuffer> value = [device newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    assert(value);
    memset(value.contents,0,bytes);
    return value;
}
static void sample(id<MTLComputePipelineState> mean, id<MTLComputePipelineState> raise, int cached, int test, uint32_t *result) {
    @autoreleasepool {
        Settings s = {.level=1, .strength=test==DISABLED ? 0 : 1, .radius=.6f, .near_z=.1f, .tan_y=.45f,
            .width=W, .height=H, .flat=test==FLAT, .most_part=2.5f, .sky_gain=.108f,
            .sky_least=test==CUSTOM ? .04f : .05f, .sky_power=.4f, .floor_r=.05f, .floor_g=.05f, .floor_b=.05f,
            .sky_width=test==NOSKY ? 0 : 8, .sky_height=8};
        assert(sizeof s==29*4);
        id<MTLBuffer> cells = buffer((2*CELLS+2)*16), points = buffer(POINTS*3*16), z = buffer(POINTS*4);
        for (int k=0;k<POINTS;k++) {
            ((float *)z.contents)[k]=5;
            if (test==BRIGHT) for (int c=0;c<3;c++) ((float *)points.contents)[k*12+c*4+3]=.5f;
            if (test==MIXED) ((float *)points.contents)[k*12+3]=.5f;
        }
        id<MTLTexture> sky = image(MTLPixelFormatRGBA32Float,8,8,0);
        id<MTLTexture> depth = image(MTLPixelFormatR32Float,W,H,0), light = image(MTLPixelFormatR32Uint,W,H,1);
        float dome[8*8*4]={0};
        if (test==DAY) for (int i=0;i<8*8*4;i++) dome[i]=.15f;
        [sky replaceRegion:MTLRegionMake2D(0,0,8,8) mipmapLevel:0 withBytes:dome bytesPerRow:8*16];
        float *field = calloc(W*H,sizeof(*field));
        assert(field);
        // Ground at y=-1.65 m and upright wall at z=5 m. A one-pixel
        // partial column and three partial rows deliberately cross 8x8 tiles.
        for (int y=0;y<H;y++) for (int x=0;x<W;x++) {
            float down=(y+.5f-H*.5f)*.9f/H;
            float ground=1.65f/fmaxf(down,1e-6f);
            float distance=test==LEVEL ? 5 : fminf(5,ground);
            // Six 16 cm posts (projected half-width 6.45 pixels) on the ground
            // and a separate wall suspended 75 cm above it, beyond the AO radius.
            if (test==POSTS && (x<80 || x>=560 || abs(x%80-40)>6)) distance=ground;
            if (test==GAP && down*5>.9f) distance=ground;
            field[y*W+x]=.1f/distance;
        }
        [depth replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:field bytesPerRow:W*4];
        free(field);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> enc=[cb computeCommandEncoder];
        [enc setComputePipelineState:mean];
        [enc setBuffer:cells offset:0 atIndex:0];
        [enc setBytes:&s length:sizeof s atIndex:2];
        [enc setTexture:sky atIndex:2];
        [enc dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];
        [enc endEncoding];
        enc=[cb computeCommandEncoder];
        [enc setComputePipelineState:raise];
        [enc setBuffer:cells offset:0 atIndex:0];
        [enc setBuffer:points offset:0 atIndex:1];
        [enc setBytes:&s length:sizeof s atIndex:2];
        if (cached) [enc setBuffer:z offset:0 atIndex:3];
        [enc setTexture:light atIndex:0];
        [enc setTexture:depth atIndex:1];
        [enc dispatchThreadgroups:MTLSizeMake((W+7)/8,(H+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [enc endEncoding];
        [cb commit];
        [cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); exit(2); }
        [light getBytes:result bytesPerRow:W*4 fromRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0];
    }
}
static double channel(uint32_t packed,int i) {
    return ldexp((packed>>(i*9))&511,(int)(packed>>27)-24);
}
static int compare(int cache,int test,uint32_t *prior,uint32_t *now) {
    int wrong=0;
    for (int y=0;y<H;y++) for (int x=0;x<W;x++) {
        const int i=y*W+x;
        const int change=(test==NIGHT || test==POSTS || test==MIXED) && x<640 && y<360;
        if (prior[i]==now[i]) continue;
        for (int k=0;k<3;k++) {
            double a=channel(prior[i],k),b=channel(now[i],k);
            double base=k==0?.03:k==1?.0375:.05;
            // At most 15 points of artificial floor, plus RGB9E5 rounding.
            const int adjustable=change && !(test==MIXED && k==0);
            double rounding=test==MIXED ? .001 : .00025;
            wrong+=fabs(a-b)>(adjustable ? .15*base+rounding : fmax(.00025,.005*a));
        }
    }
    if (test==NIGHT || test==POSTS) {
        double means[2],dev[2];
        const int row=315; // first full row on the ground
        for (int j=0;j<2;j++) {
            double sum=0,sq=0;
            int n=0;
            for (int x=80;x<560;x++) {
                if (test==POSTS ? abs(x%80-40)>4 : (x<240 || x>=400)) continue;
                n++;
                double value=channel((j?now:prior)[row*W+x],2)/.05;
                sum+=value; sq+=value*value;
            }
            means[j]=sum/n;
            dev[j]=sqrt(fmax(0,sq/n-means[j]*means[j]));
        }
        printf("cache=%d %s floor mean %.5f -> %.5f, deviation %.5f -> %.5f\n",cache,test==POSTS?"posts":"wall",means[0],means[1],dev[0],dev[1]);
        wrong+=!(means[0]>.6 && means[0]<.99 && means[1]<means[0]-.01 && dev[1]<dev[0]*.95);
    }
    if (wrong) fprintf(stderr,"cache=%d test=%d violations=%d\n",cache,test,wrong);
    return wrong;
}
int main(void) {
    @autoreleasepool {
        device=MTLCreateSystemDefaultDevice();
        queue=[device newCommandQueue];
        assert(queue);
        int errors=0;
        uint32_t *old=malloc(W*H*4),*now=malloc(W*H*4);
        assert(old&&now);
        for (int cached=0;cached<2;cached++) {
            id<MTLComputePipelineState> mean[2],raise[2];
            for (int enabled=0;enabled<2;enabled++) {
                MTLCompileOptions *opt=[MTLCompileOptions new];
                opt.preprocessorMacros=@{@"AMBIENT_AREA":@1,@"AMBIENT_DEPTH_CACHE":@(cached),@"SEB_LAMP_CONTACT":@(enabled)};
                NSError *error=nil;
                id<MTLLibrary> lib=[device newLibraryWithSource:[NSString stringWithUTF8String:AMBIENT_SOURCE] options:opt error:&error];
                if (!lib) { NSLog(@"%@",error); return 2; }
                mean[enabled]=kernel(lib,@"ambient_mean");
                raise[enabled]=kernel(lib,@"ambient_raise");
            }
            for (int test=0;test<CASES;test++) {
                sample(mean[0],raise[0],cached,test,old);
                sample(mean[1],raise[1],cached,test,now);
                errors+=compare(cached,test,old,now);
            }
        }
        free(old); free(now);
        return errors!=0;
    }
}
OBJC
} | xcrun clang -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/contact"
"$tmp/contact"
