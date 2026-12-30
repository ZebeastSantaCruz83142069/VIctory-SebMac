#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Test the shipping input shader on its own. Exercise odd extents, both
# copy modes and opposing pairs across a depth discontinuity.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
if [ "$#" -gt 0 ]; then src=$1; fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'C'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
C
    sed -n '/^static const char \*UPSCALE_TIDY_SOURCE =/,/^    ".*";$/p' "$src"
    cat <<'C'
static id<MTLDevice> dev;
static id<MTLCommandQueue> queue;
static id<MTLTexture> src,dep,vel,dst,z2,m2;
static id<MTLBuffer> count,tiles;
static id<MTLComputePipelineState> pipeSet[2][2];
enum { MAX_W=1280, MAX_H=720, N=MAX_W*MAX_H, TRIALS=16 };
static __fp16 rgba[N][4],want[N][4],got[N][4],mv[N][2];
static float z[N];
static int w,h;
static id<MTLTexture> texture(MTLPixelFormat format, BOOL write) {
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format width:w height:h mipmapped:NO];
    d.storageMode=format==MTLPixelFormatDepth32Float ? MTLStorageModePrivate : MTLStorageModeShared;
    d.usage=write ? MTLTextureUsageShaderWrite : MTLTextureUsageShaderRead;
    id<MTLTexture> t=[dev newTextureWithDescriptor:d]; assert(t); return t;
}
static void setup(int width,int height) {
    w=width; h=height;
    src=texture(MTLPixelFormatRGBA16Float,NO); dst=texture(MTLPixelFormatRGBA16Float,YES);
    dep=texture(MTLPixelFormatDepth32Float,NO); z2=texture(MTLPixelFormatR32Float,YES);
    vel=texture(MTLPixelFormatRG16Float,NO); m2=texture(MTLPixelFormatRG16Float,YES);
    count=[dev newBufferWithLength:256 options:MTLResourceStorageModeShared];
    tiles=[dev newBufferWithLength:(w+7)*(h+7)/16 options:MTLResourceStorageModeShared];
    assert(count && tiles);
}
static void load(void) {
    [src replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:rgba bytesPerRow:8*w];
    [vel replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:mv bytesPerRow:4*w];
    id<MTLBuffer> d=[dev newBufferWithBytes:z length:w*h*4 options:MTLResourceStorageModeShared];
    id<MTLCommandBuffer> b=[queue commandBuffer];
    id<MTLBlitCommandEncoder> e=[b blitCommandEncoder];
    [e copyFromBuffer:d sourceOffset:0 sourceBytesPerRow:4*w sourceBytesPerImage:4*w*h
           sourceSize:MTLSizeMake(w,h,1) toTexture:dep destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0,0,0)];
    [e endEncoding]; [b commit]; [b waitUntilCompleted]; assert(b.status==MTLCommandBufferStatusCompleted);
}
static double run(int repair,int bare,int repeats,int detail) {
    id<MTLCommandBuffer> b=[queue commandBuffer];
    memset(count.contents,0,256);
    for (int i=0;i<repeats;++i) {
        id<MTLComputeCommandEncoder> e=[b computeCommandEncoder];
        uint32_t k[]={w,h,1,0,detail,detail,(uint32_t)tiles.length/4,0};
        [e setComputePipelineState:pipeSet[repair][bare]];
        [e setBytes:k length:sizeof k atIndex:0];
        [e setBuffer:count offset:0 atIndex:1]; [e setBuffer:tiles offset:0 atIndex:2];
        [e setTexture:src atIndex:0]; [e setTexture:dep atIndex:1]; [e setTexture:dst atIndex:3];
        if (!bare) { [e setTexture:vel atIndex:2]; [e setTexture:z2 atIndex:4]; [e setTexture:m2 atIndex:5]; }
        [e dispatchThreadgroups:MTLSizeMake((w+7)/8,(h+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [e endEncoding];
    }
    [b commit]; [b waitUntilCompleted]; assert(b.status==MTLCommandBufferStatusCompleted);
    return (b.GPUEndTime-b.GPUStartTime)*1e6/repeats;
}
static void verify(void) {
    setup(83,59);
    for (int i=0;i<w*h;i++) {
        z[i]=0.25f;
        rgba[i][0]=0.25f; rgba[i][1]=1.0f; rgba[i][2]=2.0f; rgba[i][3]=(i%5)*0.25f;
    }
    rgba[7][0]=-0.125f;
    rgba[10][2]=65504.0f;
    memcpy(want,rgba,sizeof rgba);
    for (int mode=0;mode<11;mode++) {
        int i=mode==0?0:mode==1?w*h-1:(mode*4+5)*w+35;
        rgba[i][0]=NAN;
        if (mode==2) { rgba[i][1]=-50; rgba[i][2]=INFINITY; }
        if (mode==3) { rgba[i][1]=want[i][1]=7.0f; rgba[i][2]=-INFINITY; }
        if (mode==4 || mode==5) {
            z[i-1]=z[i+1]=.8f;
            rgba[i-1][0]=rgba[i+1][0]=want[i-1][0]=want[i+1][0]=125.0f;
        }
        if (mode==5) { z[i-w]=z[i+w]=.8f; want[i][0]=0; }
        if (mode==6) { rgba[i+1][0]=want[i+1][0]=8; rgba[i-w][0]=want[i-w][0]=8; want[i][0]=0; }
        if (mode==7) { z[i]=z[i-1]=z[i+1]=0; }
        if (mode==8) { rgba[i-1][0]=want[i-1][0]=.234375f; rgba[i+1][0]=want[i+1][0]=.265625f; z[i-w]=.75f; }
        if (mode==9) { rgba[i+1][0]=INFINITY; }
        if (mode==10) { rgba[i][0]=-INFINITY; z[i-1]=z[i+w]=0; want[i][0]=0; }
        if (mode<2) want[i][0]=0;
    }
    // Opposing bright texels at the same depth cannot override a known
    // dark channel. Reject invalid depths even when compiled with fast math.
    for (int j=0;j<3;j++) {
        int i=(4+j)*w+57;
        if (j==0) { rgba[i][1]=want[i][1]=0.001f; }
        if (j==1) z[i]=INFINITY;
        if (j==2) z[i]=NAN;
        rgba[i][0]=NAN; want[i][0]=0;
    }
    // Two agreeing pairs cross. Rotate the stripe 90 degrees and demand
    // the same recovered center. Reject grossly brighter estimates and
    // average equal-confidence mild variations without bias to either axis.
    for (int j=0;j<4;++j) {
        int i=(16+8*j)*w+63, step=(j&1)?w:1;
        float stripe=j<2?125.0f:0.375f;
        rgba[i-step][0]=want[i-step][0]=stripe;
        rgba[i+step][0]=want[i+step][0]=stripe;
        rgba[i][0]=NAN;
        want[i][0]=j<2?0.25f:0.3125f;
    }
    load();
    for (int bare=0;bare<2;bare++) {
        run(1,bare,1,0);
        [dst getBytes:got bytesPerRow:8*w fromRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0];
        int bad=0;
        for (int i=0;i<w*h;++i) for (int j=0;j<4;++j) if (memcmp(&want[i][j],&got[i][j],2)) {
            if (bad<5) printf("%d,%d c%d expected %.5f actual %.5f\n",i%w,i/w,j,(float)want[i][j],(float)got[i][j]);
            ++bad;
        }
        printf("repair bare=%d wrong=%d/%d channels\n",bare,bad,4*w*h); fflush(stdout);
        assert(bad==0);
    }
}
static void saturated(void) {
    setup(128,80);
    for (int i=0;i<w*h;i++) {
        z[i]=0.125f;
        rgba[i][0]=rgba[i][1]=rgba[i][2]=60000.f;
        rgba[i][3]=0.625f;
    }
    int i=w*40+40;
    for (int a=-2;a<=2;a+=2) {
        rgba[i+a][0]=rgba[i+a][1]=0.0f;
        rgba[i+a][2]=65504.0f;
    }
    load();
    for (int bare=0;bare<2;bare++) {
        for (int on=0;on<2;on++) {
            run(on,bare,1,1);
            [dst getBytes:got bytesPerRow:8*w fromRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0];
            unsigned overflow=0;
            for (int j=0;j<w*h;j++) {
                for (unsigned c=0;c<3;c++) overflow+=!isfinite((float)got[j][c]);
                assert(got[j][3]==rgba[j][3]);
            }
            printf("saturated bare=%d repair=%d overflow=%u blue=%g\n",bare,on,overflow,(float)got[i][2]);
            fflush(stdout);
            if (on) assert(!overflow && got[i][2]==rgba[i][2]);
        }
    }
}
static int compare(const void *a,const void *b) {
    double x=*(const double*)a,y=*(const double*)b;
    return (x>y)-(x<y);
}
static double median(double *values) {
    qsort(values,TRIALS,sizeof(double),compare);
    return (values[TRIALS/2-1]+values[TRIALS/2])*0.5;
}
static void bench(int corrupt,int bare) {
    for (int i=0;i<w*h;++i) {
        int x=i%w,y=i/w;
        z[i]=y<180?0.0f:((x%211==102)?0.4f:0.06f);
        rgba[i][0]=corrupt && x%40==3 && y%40==3?NAN:0.25f;
        rgba[i][1]=0.25f*(1+(x+y)%2); rgba[i][2]=x%211==102?5:0.35f; rgba[i][3]=0.625f;
    }
    load();
    double d[TRIALS], t[2][TRIALS];
    for (int i=-4;i<TRIALS;i++) @autoreleasepool {
        for (int j=0;j<2;++j) {
            int k=(j+i+4)%2;
            double us=run(k,bare,6,1);
            if (i>=0) t[k][i]=us;
        }
        if (i>=0) d[i]=t[1][i]-t[0][i];
    }
    if (!corrupt) {
        run(0,bare,1,1);
        [dst getBytes:want bytesPerRow:8*w fromRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0];
        run(1,bare,1,1);
        [dst getBytes:got bytesPerRow:8*w fromRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0];
        assert(!memcmp(want,got,w*h*8));
    }
    printf("tidy bare=%d badInput=%d median %.1f to %.1f us, paired %+.1f us\n",bare,corrupt,median(t[0]),median(t[1]),median(d));
}
int main(void) { @autoreleasepool {
    dev=MTLCreateSystemDefaultDevice(); queue=[dev newCommandQueue]; assert(queue);
    for (int on=0;on<2;++on) for (int bare=0;bare<2;++bare) {
        MTLCompileOptions *o=[MTLCompileOptions new];
        o.preprocessorMacros=bare?@{@"REPAIR_INPUT":@(on),@"NO_COPIES":@1}:@{@"REPAIR_INPUT":@(on)};
        NSError *error=nil;
        id<MTLLibrary> lib=[dev newLibraryWithSource:[NSString stringWithUTF8String:UPSCALE_TIDY_SOURCE] options:o error:&error];
        id<MTLFunction> kernel=[lib newFunctionWithName:@"clean_all"];
        pipeSet[on][bare]=kernel?[dev newComputePipelineStateWithFunction:kernel error:&error]:nil;
        if (!pipeSet[on][bare]) { fprintf(stderr,"%s\n",error.localizedDescription.UTF8String); return 1; }
    }
    verify();
    saturated();
    setup(MAX_W,MAX_H);
    for (int bare=0;bare<2;++bare) { bench(0,bare); bench(1,bare); }
    return 0;
}}
C
} > "$tmp/check.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror -framework Foundation -framework Metal "$tmp/check.m" -o "$tmp/check"
"$tmp/check"
