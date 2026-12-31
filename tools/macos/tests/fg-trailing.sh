#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# sh fg-trailing.sh [path/to/metal-bridge.sh]
# Use the real mvfg_memory and mvfg_long kernels. Isolate a single stale
# color from changes to camera fitting, scatter, exposure and lighting.
# Only the synthetic bumper is cyan. The real road behind it is grey.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
bridge=${1:-"$here/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
OBJC
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$bridge"
    sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$here/fg-motion.sh"
    cat <<'OBJC'
// Seed the chart, the measured car bounds, the plane and a uniform light.
// Height is 3 camera units. An 8.0625 m cell projects at y=897.2. With a
// 3 m step its midpoint is near row 979 and its newer sample is offscreen.
// A trim piece 9.5% nearer in reverse depth passes open_at (<12%) when
// stored, yet fails bare (>8%) when the old image is sampled at reveal.
enum { OW=1920, OH=1080, MW=768, MH=480, MEM=1024, CELLS=240*81,
       LIT=MEM+MW*MH, LIE=LIT+2*CELLS, WORDS=LIT+12*CELLS,
       CHART=688, BACK=700, FIRST=724, SAME=726, SIDE=978, WAY=982,
       X0=920, Y0=978, NX=80, NY=4 };
enum { case_lock, case_bend, case_cold, case_paint, case_missing, case_slow, case_away, case_stands, case_tests };
static const char *kind[]={"locked","turning","unseeded","moving paint","missing motion","slow","away","standing"};
static const uint8_t grey[]={96,96,96}, cyan[]={20,216,235};
static void matrix(uint32_t *p,float yaw,float step) {
    float s=sinf(yaw),c=cosf(yaw), a[]={c,0,s,0, 0,1,0,0, -s,0,c,step};
    memcpy(p,a,sizeof a);
}
static void setup(uint32_t *m,int test) {
    memset(m,0,4*WORDS);
    m[0]=1;
    float y=1.f/3;
    memcpy(m+5,&y,4);
    matrix(m+CHART,0,0);
    matrix(m+BACK,0,0);
    m[FIRST]=(uint32_t)(-MW/2); m[FIRST+1]=32; m[SAME]=1;
    m[SIDE]=test==case_away ? 30 : 95;
    m[SIDE+1]=test==case_away ? 80 : 145;
    m[SIDE+2]=56;
    matrix(m+WAY,0,3);
    matrix(m+WAY+12,0,1.5f);
    matrix(m+WAY+24,0,-1.5f);
    for (int i=0;i<CELLS;i++) {
        m[LIT+2*i+1]=0x3c000000u; // half2(0,1)
        m[LIE+i]=0x3fe00000u;     // half2(0,1.96875), high partial coverage
    }
}
static float rz(float z) { return .1f*(10000-z)/(z*9999.9f); }
static BOOL finished(id<MTLCommandBuffer> cb) {
    [cb commit]; [cb waitUntilCompleted];
    if (cb.status==MTLCommandBufferStatusCompleted) return YES;
    NSLog(@"%@",cb.error); return NO;
}
int main(void) { @autoreleasepool {
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[dev newCommandQueue];
    if (!queue) return 2;
    NSError *err=nil;
    MTLCompileOptions *opts=[MTLCompileOptions new];
    opts.preprocessorMacros=@{@"STABLE_FG":@1, @"FILL_FG":@1, @"CUT_PCT":@(FG_CUT_PCT),
        @"CUT_LOG_FG":@0, @"RIM_FG":@1, @"EDGE_FG":@1, @"CAMERA_FG":@1, @"PLANE_FG":@1,
        @"LIGHT_FG":@1, @"SLOPE_FG":@1, @"ROAD_FG":@1, @"LEFT_FG":@1, @"HALO_FG":@1,
        @"DETAIL_FG":@1, @"SHADE_FG":@2, @"LAMP_FG":@2, @"TRAFFIC_FG":@2};
    id<MTLLibrary> lib=[dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE] options:opts error:&err];
    if (!lib) { NSLog(@"%@",err); return 2; }
    id<MTLComputePipelineState> save=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"mvfg_memory"] error:&err];
    id<MTLComputePipelineState> readout=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"mvfg_long"] error:&err];
    if (!save || !readout) { NSLog(@"%@",err); return 2; }
    uint32_t *pixels=malloc(OW*OH*4);
    assert(pixels);
    for (int i=0;i<OW*OH;++i) pixels[i]=0xff606060;
    id<MTLTexture> b=texture(dev,OW,OH,MTLPixelFormatRGBA8Unorm,pixels,4);
    for (int y=860;y<934;++y) for (int x=840;x<1080;++x) pixels[y*OW+x]=0xffebd814;
    id<MTLTexture> a=texture(dev,OW,OH,MTLPixelFormatRGBA8Unorm,pixels,4);
    free(pixels);
    int failures=0;
    for (int scale=3;scale<=4;++scale) for (int test=0;test<case_tests;++test) @autoreleasepool {
        const int w=OW*2/scale, h=OH*2/scale;
        const struct fg_k k={.rsz={w,h},.rsz_a={w,h},.osz={OW,OH},.vscale={1,1},
            .vscale_a={1,1},.flags=513,.t=.5f,.nearp=.1f,.farp=10000};
        const int cam=4*w*h+4, made=cam+64+8*32*18;
        const NSUInteger nbytes=4*made+OW*(OH/2);
        id<MTLBuffer> keys=[dev newBufferWithLength:nbytes options:MTLResourceStorageModeShared];
        id<MTLBuffer> old=[dev newBufferWithLength:4*WORDS options:MTLResourceStorageModeShared];
        id<MTLBuffer> saved=[dev newBufferWithLength:4*WORDS options:MTLResourceStorageModeShared];
        if (!keys || !old || !saved) return 2;
        uint32_t *q=keys.contents, *seed=old.contents, *chart=saved.contents;
        memset(q,0,nbytes); setup(seed,test); setup(chart,test);
        seed[0]=test!=case_cold;
        const uint32_t code=(uint32_t)lroundf(96*1023.f/320);
        if (seed[0]) for (int i=0;i<MW*MH;++i)
            seed[MEM+i]=(1u<<30)|(code<<20)|(code<<10)|code;
        // This step is for the write. The subsequent reveal always uses
        // the same geometry. Only the previous road flow changes here.
        const float yaw=test==case_bend ? .12f : 0, step=test==case_slow ? .13f : 2.6f;
        const float sn=sinf(yaw),cs=cosf(yaw);
        matrix(q+cam,yaw,step);
        q[cam+36]=2;
        float *depth=malloc(w*h*4);
        _Float16 (*motion)[2]=calloc(w*h,sizeof *motion);
        assert(depth && motion);
        for (int y=0;y<h;++y) for (int x=0;x<w;++x) {
            const int i=y*w+x;
            const float px=(x+.5f)*OW/w, py=(y+.5f)*OH/h, z=2880.f/fmaxf(py-OH/2,1);
            const int trim=px>=840 && px<1080 && py>=860 && py<934;
            // The unseeded case has road depth through the trim. Paint on ground that is a little higher recedes as the ground does.
            // What the car carries has one depth, and so has a wall or a parked car: that goes by like paint, but it is no road.
            const int upright=test==case_lock || test==case_bend || test==case_stands;
            depth[i]=trim && test!=case_cold ? rz(upright ? 8.0625f : z)*1.095f : rz(z);
            if (test==case_missing) motion[i][0]=65504;
            else if (!trim || test==case_paint || test==case_stands) {
                const float u=x+.5f-w/2, v=y+.5f-h/2;
                const float az=cs-sn*u/(.5f*w)+step/z;
                motion[i][0]=(cs*u+sn*.5f*w)/az-u;
                motion[i][1]=v/az-v;
            }
            else if (test==case_bend) { motion[i][0]=5; motion[i][1]=-1; }
        }
        id<MTLTexture> da=texture(dev,w,h,MTLPixelFormatR32Float,depth,4);
        id<MTLTexture> ma=texture(dev,w,h,MTLPixelFormatRG16Float,motion,4);
        free(motion);
        for (int y=0;y<h;++y) for (int x=0;x<w;++x)
            depth[y*w+x]=rz(2880.f/fmaxf((y+.5f)*OH/h-OH/2,1));
        id<MTLTexture> db=texture(dev,w,h,MTLPixelFormatR32Float,depth,4);
        free(depth);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
        [c setComputePipelineState:save]; [c setBytes:&k length:sizeof k atIndex:0];
        [c setBuffer:keys offset:0 atIndex:1]; [c setBuffer:old offset:0 atIndex:2]; [c setBuffer:saved offset:0 atIndex:3];
        [c setTexture:a atIndex:1]; [c setTexture:da atIndex:2]; [c setTexture:ma atIndex:3];
        [c dispatchThreadgroups:MTLSizeMake(MW/8,MH/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c endEncoding];
        if (!finished(cb)) return 2;
        const uint8_t *want=(test==case_lock || test==case_bend || test==case_stands) ? grey : cyan;
        int bad=0, leaks=0, absent=0;
        for (int dx=-16;dx<16;++dx) {
            uint32_t v=chart[MEM+32*MW+MW/2+dx];
            int wrong=test==case_cold ? v!=0 : !(v&(1u<<30));
            if (test!=case_cold) for (int j=0;j<3;++j)
                wrong |= fabsf(((v>>(10*j)) & 1023u)*(320.f/1023)-want[j])>1;
            bad+=wrong;
        }
        // Expose carried color through the production long path. Both
        // present-time screen pixels are neutral. The entire old sample
        // is from memory, so a colored pixel is an unambiguous echo.
        if (test!=case_cold) {
            setup(seed,test);
            uint8_t *flags=(uint8_t *)(q+made);
            for (int y=Y0;y<Y0+NY;++y) memset(flags+(y-OH/2)*OW+X0,3,NX);
            id<MTLTexture> out=texture(dev,OW,OH,MTLPixelFormatRGBA8Unorm,NULL,4);
            cb=[queue commandBuffer]; c=[cb computeCommandEncoder];
            [c setComputePipelineState:readout]; [c setBytes:&k length:sizeof k atIndex:0];
            [c setBuffer:keys offset:0 atIndex:1]; [c setBuffer:saved offset:0 atIndex:2]; [c setBuffer:old offset:0 atIndex:3];
            [c setTexture:a atIndex:0]; [c setTexture:b atIndex:1]; [c setTexture:db atIndex:2];
            [c setTexture:ma atIndex:3]; [c setTexture:da atIndex:4]; [c setTexture:ma atIndex:5]; [c setTexture:out atIndex:8];
            [c dispatchThreadgroups:MTLSizeMake(OW/8,(OH/2+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
            [c endEncoding];
            if (!finished(cb)) return 2;
            uint8_t rgb[NY][NX][4];
            [out getBytes:rgb bytesPerRow:NX*4 fromRegion:MTLRegionMake2D(X0,Y0,NX,NY) mipmapLevel:0];
            for (int y=0;y<NY;++y) for (int x=0;x<NX;++x) {
                if (flags[(y+Y0-OH/2)*OW+x+X0]!=1) { ++absent; continue; }
                int wrong=0;
                for (int j=0;j<3;++j) wrong |= abs(rgb[y][x][j]-want[j])>2;
                leaks+=wrong;
            }
        }
        printf("%.1fx %-14s wrong cells %d/32, missing %d, wrong reveal %d/%d\n",scale*.5,kind[test],bad,absent,leaks,test==case_cold ? 0 : NX*NY);
        failures+=bad+absent+leaks;
    }
    return failures ? 1 : 0;
} }
OBJC
} >"$tmp/probe.m"
xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/probe.m" -o "$tmp/probe"
"$tmp/probe"
