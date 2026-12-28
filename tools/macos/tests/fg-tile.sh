#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# sh tools/macos/tests/fg-tile.sh [path/to/metal-bridge.sh]
# Compare every stable tile output against an independent CPU scan.
set -eu
umask 077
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
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
OBJC
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src"
    cat <<'OBJC'
typedef struct { _Float16 v[4]; } Cell;
static int mx[4096], my[4096];
static int present(int mode,int x,int y,int w,int h) {
    switch(mode) {
    case 0: return 1; // no gaps
    case 1: return ((x|y)&1)==0; // exactly one winner in each 2x2
    case 2: return (x/2+y/2)%3!=0; // gaps that need their first parent
    case 3: return ((x|y)&63)==0; // only the tile root reaches the far half
    case 4: return 0;
    case 5: return x==w-1 && y==h-1; // one winner on the outer boundary
    case 6: return ((x/64^y/64)&1) ? (x*97+y*13)%11<2 : ((x|y)&1)==0;
    default: return ((x^y)&3)!=0; // equal-depth ties
    }
}
int main(void) { @autoreleasepool {
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[dev newCommandQueue];
    MTLCompileOptions *opts=[MTLCompileOptions new];
    opts.preprocessorMacros=@{@"STABLE_FG":@1,@"HALO_FG":@1,@"FILL_FG":@1,@"CAMERA_FG":@1,
        @"SLOPE_FG":@1,@"LIGHT_FG":@1,@"ROAD_FG":@1,@"LEFT_FG":@1,@"PLANE_FG":@1,@"TRAFFIC_FG":@2};
    NSError *err=nil;
    id<MTLLibrary> lib=[dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE] options:opts error:&err];
    if (!lib || !queue) { NSLog(@"tile probe: %@",err); return 2; }
    id<MTLComputePipelineState> pipe=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"mvfg_tiled"] error:&err];
    if (!pipe) { NSLog(@"tile pipeline: %@",err); return 2; }
    // Equal depths keep the first child in Morton order. The CPU scans
    // entire blocks, without using the shader's reduction or its votes.
    for(int n=0;n<4096;++n) for(int bit=0;bit<6;++bit) {
        mx[n]|=((n>>(2*bit))&1)<<bit; my[n]|=((n>>(2*bit+1))&1)<<bit;
    }
    const int sizes[][2]={{1,1},{1,65},{65,1},{2,3},{15,9},{31,33},{63,63},{64,64},
                          {65,65},{66,67},{127,128},{129,137},{1280,720}};
    int count=0,checked=0;
    for(unsigned i=0;i<sizeof sizes/sizeof sizes[0];++i) for(int mode=0;mode<8;++mode) @autoreleasepool {
        const int w=sizes[i][0], h=sizes[i][1], n=w*h;
        struct fg_k k={.rsz={w,h},.rsz_a={w,h},.osz={w,h},.t=.5f,.flags=513,.nearp=.1f,.farp=10000};
        id<MTLBuffer> keys=[dev newBufferWithLength:2*n*4 options:MTLResourceStorageModeShared];
        MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float width:w height:h mipmapped:NO];
        d.storageMode=MTLStorageModeShared; d.usage=MTLTextureUsageShaderRead;
        id<MTLTexture> dil=[dev newTextureWithDescriptor:d];
        d.usage=MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
        id<MTLTexture> dst=[dev newTextureWithDescriptor:d];
        Cell *v=malloc(n*sizeof(Cell)), *got=malloc(n*sizeof(Cell)), empty={{0}};
        int *ref=malloc(n*sizeof(int));
        if(!keys || !dil || !dst || !v || !got || !ref) return 2;
        uint32_t *a=keys.contents;
        for(int y=0;y<h;++y) for(int x=0;x<w;++x) {
            const int p=y*w+x, set=present(mode,x,y,w,h);
            v[p]=(Cell){{x+1,y+1,(mode==7 ? 1 : 1+(x+3*y)%7)/32.f,1}};
            ref[p]=set ? p : -1;
            a[p]=0xf0000000u|set; a[n+p]=set ? ((unsigned)(p&15)<<28)|p : 0u;
        }
        const MTLRegion region=MTLRegionMake2D(0,0,w,h);
        memset(got,0xff,n*sizeof(Cell));
        [dil replaceRegion:region mipmapLevel:0 withBytes:v bytesPerRow:w*sizeof(Cell)];
        [dst replaceRegion:region mipmapLevel:0 withBytes:got bytesPerRow:w*sizeof(Cell)];
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
        [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:keys offset:0 atIndex:1];
        [c setTexture:dil atIndex:6]; [c setTexture:dst atIndex:7];
        [c setComputePipelineState:pipe];
        [c dispatchThreadgroups:MTLSizeMake((w+63)/64,(h+63)/64,1) threadsPerThreadgroup:MTLSizeMake(16,16,1)];
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if(cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return 2; }
        [dst getBytes:got bytesPerRow:w*sizeof(Cell) fromRegion:region mipmapLevel:0];
        for(int side=2;side<=64;side*=2) for(int y=0;y<h;y+=side) for(int x=0;x<w;x+=side) {
            int best=-1;
            for(int j=0;j<side*side;++j) {
                if (x+mx[j]>=w || y+my[j]>=h) continue;
                const int p=(y+my[j])*w+x+mx[j];
                if ((a[p]&1u) && (best<0 || v[p].v[2]<v[best].v[2])) best=p;
            }
            if (best<0) continue;
            for(int t=y;t<MIN(y+side,h);++t) for(int s=x;s<MIN(x+side,w);++s)
                if(ref[t*w+s]<0) ref[t*w+s]=best;
        }
        for(int p=0;p<n;++p) {
            const Cell want=ref[p]<0 ? empty : v[ref[p]];
            if(memcmp(&want,got+p,sizeof want)) {
                fprintf(stderr,"tile %dx%d mode %d at %d,%d got %.0f,%.0f wanted %.0f,%.0f\n",
                    w,h,mode,p%w,p/w,(double)got[p].v[0],(double)got[p].v[1],(double)want.v[0],(double)want.v[1]); return 1;
            }
        }
        free(v); free(got); free(ref); ++count; checked+=n;
    }
    printf("tile fill: %d cases, %d cells match the CPU scan\n",count,checked);
    return 0;
} }
OBJC
} > "$tmp/tile.m"
xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/tile.m" -o "$tmp/tile"
"$tmp/tile"
