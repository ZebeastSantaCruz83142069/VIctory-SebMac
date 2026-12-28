#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# sh tools/macos/tests/fg-winner.sh [path/to/metal-bridge.sh]
# Inspect stable winners directly, before gap filling can hide a zero.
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
enum { W=32, N=W*W, WORDS=4*N+4+64 };
int main(void) { @autoreleasepool {
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[dev newCommandQueue];
    MTLCompileOptions *opts=[MTLCompileOptions new];
    opts.preprocessorMacros=@{@"STABLE_FG":@1,@"HALO_FG":@1,@"FILL_FG":@1,@"CAMERA_FG":@1,
        @"SLOPE_FG":@1,@"LIGHT_FG":@1,@"ROAD_FG":@1,@"LEFT_FG":@1,@"PLANE_FG":@1,@"TRAFFIC_FG":@2};
    NSString *source=[[NSString stringWithUTF8String:MVFG_SOURCE] stringByAppendingString:
        @"\nkernel void inspect_winner(constant K &k [[buffer(0)]], device uint *keys [[buffer(1)]],"
         " device float4 *out [[buffer(2)]], T dil [[texture(6)]], uint2 id [[thread_position_in_grid]]) {"
         " out[id.y*k.rsz.x+id.x]=chosen(keys,dil,id,k.rsz); }\n"];
    NSError *err=nil;
    id<MTLLibrary> lib=[dev newLibraryWithSource:source options:opts error:&err];
    if (!lib || !queue) { NSLog(@"winner probe: %@",err); return 2; }
    NSString *names[]={@"mvfg_keys",@"mvfg_scatter",@"inspect_winner"};
    id<MTLComputePipelineState> pipes[3];
    for(int i=0;i<3;++i) {
        pipes[i]=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:names[i]] error:&err];
        if(!pipes[i]) { NSLog(@"%@ pipeline: %@",names[i],err); return 2; }
    }
    float v[N][4]={{0}};
    // Source 0 contributes to the exact center (rank 15), an adjacent
    // cell (7) and a diagonal at squared distance 2 (rank 0).
    const struct { unsigned p; float dx; } sources[]={
        {0,0},{4,0},{2*W+8,1},{2*W+9,-1},{3*W+13,-.5f},{3*W+14,-.5f}};
    for (unsigned i=0;i<sizeof sources/sizeof sources[0];++i) {
        float *a=v[sources[i].p]; a[0]=sources[i].dx; a[2]=.03125f; a[3]=1;
    }
    const struct { unsigned dst,rank,src; int present; } check[]={
        {0,15,0,1},{1,7,0,1},{W+1,0,0,1},{W+5,0,4,1},{2*W+2,0,0,0},
        // Equal ranks favor the larger index. Unequal ranks favor the closer tap.
        {2*W+8,13,2*W+9,1},{3*W+13,15,3*W+13,1}};
    struct fg_k k={.rsz={W,W},.rsz_a={W,W},.osz={W,W},.vscale={1,1},.vscale_a={1,1},
        .t=.5f,.flags=513,.nearp=.1f,.farp=10000};
    id<MTLBuffer> keys=[dev newBufferWithLength:WORDS*4 options:MTLResourceStorageModeShared];
    id<MTLBuffer> out=[dev newBufferWithLength:sizeof v options:MTLResourceStorageModeShared];
    MTLTextureDescriptor *desc=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA32Float width:W height:W mipmapped:NO];
    desc.storageMode=MTLStorageModeShared; desc.usage=MTLTextureUsageShaderRead;
    id<MTLTexture> dil=[dev newTextureWithDescriptor:desc];
    if (!keys || !dil || !out) return 2;
    [dil replaceRegion:MTLRegionMake2D(0,0,W,W) mipmapLevel:0 withBytes:v bytesPerRow:16*W];
    uint32_t *words=keys.contents; memset(words,0,keys.length);
    for (int halo=0;halo<=1;++halo) {
        // Apply the completed OR between dispatches. The baseline shader
        // must never be made to race a plain read and an atomic write.
        if (halo) for (int i=0;i<N;++i) words[i]|=0xf0000000u;
        memset(out.contents,0xff,out.length);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
        [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:keys offset:0 atIndex:1];
        [c setBuffer:out offset:0 atIndex:2]; [c setTexture:dil atIndex:6];
        for (int i=halo?2:0;i<3;++i) {
            if (i && !halo) [c memoryBarrierWithScope:MTLBarrierScopeBuffers];
            [c setComputePipelineState:pipes[i]];
            [c dispatchThreadgroups:MTLSizeMake(W/8,W/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        }
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if(cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return 2; }
        const float (*got)[4]=out.contents, hole[4]={0};
        for (unsigned i=0;i<sizeof check/sizeof check[0];++i) {
            const unsigned dst=check[i].dst, src=check[i].src, packed=(check[i].rank<<28)|src;
            const int used=(words[dst]&0x3ffffu)!=0;
            if (used!=check[i].present || words[N+dst]!=packed ||
                memcmp(got[dst],used?v[src]:hole,sizeof hole)) {
                fprintf(stderr,"halo %d dst %u key %08x winner %08x wanted %08x sample %g,%g,%g,%g\n",
                    halo,dst,words[dst],words[N+dst],packed,got[dst][0],got[dst][1],got[dst][2],got[dst][3]); return 1;
            }
        }
    }
    puts("Winner rank, source zero, hole and tie order preserved before and after halo flags (14/14)");
    return 0;
} }
OBJC
} > "$tmp/winner.m"
xcrun clang -fobjc-arc -framework Foundation -framework Metal "$tmp/winner.m" -o "$tmp/winner"
"$tmp/winner"
