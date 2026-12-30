#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# sh fg-fringe.sh [path/to/metal-bridge.sh]
# Exercise prep through resolve on a stripe moving behind the camera car.
# The raw pictures are painted separately from the expected midpoint.
# Compare invalid inputs and fixed or flashing marks byte for byte against
# the same resolve with trail correction off. No game files are used.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
bridge=${1:-"$here/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'EOF'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
EOF
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$bridge"
    sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$here/fg-motion.sh"
    cat <<'EOF'
enum { R=80, W=2*R };
static int distance8(uint32_t x, uint32_t y) {
    int error=0;
    for (int i=0; i<4; ++i) {
        int d=abs((int)(x&255u)-(int)(y&255u));
        if (d>error) error=d;
        x>>=8; y>>=8;
    }
    return error;
}
// The panel has only tangential motion. The stripe must be continuous
// through the background row where the panel wins the depth scatter.
static BOOL moving_fringe(id<MTLDevice> dev,id<MTLCommandQueue> queue,MTLCompileOptions *opts,id<MTLLibrary> lib) {
    MTLCompileOptions *control=[MTLCompileOptions new];
    NSMutableDictionary *macros=[opts.preprocessorMacros mutableCopy];
    macros[@"TRAIL_FG"]=@0;
    control.preprocessorMacros=macros;
    NSError *err=nil;
    id<MTLLibrary> prior=[dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE]
                                          options:control error:&err];
    if (!prior) { NSLog(@"%@",err); return NO; }
    enum { tiles=(R+7)/8, count=4*R*R+4+64+8*32*18+W*W/4+8*tiles*tiles };
    NSString *names[]={@"mvfg_prep",@"mvfg_cut",@"mvfg_keys",@"mvfg_scatter",@"mvfg_tiled",@"mvfg_resolve_sdr",@"mvfg_resolve"};
    id<MTLComputePipelineState> pipe[7],old[2];
    for (int i=0;i<7;++i) {
        pipe[i]=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:names[i]] error:&err];
        if (!pipe[i]) { NSLog(@"%@ %@",names[i],err); return NO; }
        if (i>=5) {
            old[i-5]=[dev newComputePipelineStateWithFunction:[prior newFunctionWithName:names[i]] error:&err];
            if (!old[i-5]) { NSLog(@"%@ %@",names[i],err); return NO; }
        }
    }
    id<MTLBuffer> keys=[dev newBufferWithLength:count*4 options:MTLResourceStorageModeShared];
    MTLTextureDescriptor *desc=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                                                width:R height:R mipmapped:NO];
    desc.storageMode=MTLStorageModeShared;
    desc.usage=MTLTextureUsageShaderRead|MTLTextureUsageShaderWrite;
    id<MTLTexture> dil=[dev newTextureWithDescriptor:desc],level=[dev newTextureWithDescriptor:desc];
    if (!keys || !dil || !level) return NO;
    enum { stripe, fixedInk, pulse, flash, oldMissing, newMissing, reversing, occluded, changed, resetA, noPlane, modes };
    int cases=0, links=0, wrong=0, oldMiss[2]={0}, changedControls=0, controls=0;
    int endpoints=0, centers=0, extra=0;
    const int sizes[]={120,160,120,128,144,160};
    const int speeds[]={-16,-4,4,16}, shifts[]={-13,-3,3,13};
    const float travel[]={0.f,-.17f,.41f};
    // First, integer render motion and two panel positions. Then normalized
    // half-precision motion with both edge directions and subpixel car drift.
    for (int size=0; size<6; ++size) for (int axis=0; axis<2; ++axis)
    for (int pos=0; pos<2; ++pos) for (int flow=0; flow<4; ++flow)
    for (int ds=0; ds<(size<2?1:3); ++ds)
    for (int mode=0; mode<modes; ++mode) @autoreleasepool {
        const int norm=size>=2;
        if (norm ? mode>flash : mode==pulse || mode==flash) continue;
        const int side=sizes[size], edge=33+14*(norm?(size&1):pos);
        const int mirror=norm && pos;
        const float scale=(float)side/R, drift=travel[ds];
        const int halfShift=norm?shifts[flow]:(int)(.5f*speeds[flow]*scale);
        const float speed=2*halfShift/scale;
        const float sx=norm?R:1, sy=norm?-R:1;
        const int shift=mode>=fixedInk && mode<=flash ? 0 : halfShift;
        const int center=side/2, first=(int)ceilf((edge+.501f)*scale-.5f);
        const uint32_t plane=0xffd19019u, ink=speed>0?0xffe8e8e8u:0xff161616u, base=ink^0x00ffffffu;
        static uint32_t a[W*W],b[W*W],out[2][W*W];
        float zA[R*R],zB[R*R];
        __fp16 va[R*R][2],vb[R*R][2];
        for (int j=0;j<R*R;++j) {
            const int z=axis?j%R:j/R;
            const BOOL near=(mirror?R-1-z:z)<edge;
            const float motion=near?drift:speed;
            zA[j]=near||mode==occluded?.03f:.005f;
            zB[j]=near?.03f:.005f;
            va[j][0]=vb[j][0]=axis?0:motion/sx;
            va[j][1]=vb[j][1]=axis?motion/sy:0;
            if (!near && mode==oldMissing) va[j][0]=-10000;
            if (!near && mode==newMissing) vb[j][0]=-10000;
            if (!near && mode==reversing) { va[j][0]=-vb[j][0]; va[j][1]=-vb[j][1]; }
        }
        for (int j=0;j<side*side;++j) {
            const int p=(axis?j/side:j%side)-center;
            const int z=axis?j%side:j/side;
            const BOOL close=(mirror?side-1-z:z)+.5f<edge*scale;
            a[j]=close?plane:abs(p-shift)<=1?ink:base;
            b[j]=close?plane:abs(p+shift)<=1?ink:base;
            if (!close && (mode==changed || (mode==pulse && abs(p)<=1))) a[j]=0xff7c5b93u;
            if (!close && mode==flash) a[j]=base;
        }
        struct fg_k k={.rsz={R,R},.rsz_a={R,R},.osz={side,side},.vscale={sx,sy},.vscale_a={sx,sy},
            .t=0.5f,.flags=mode==noPlane?1u:mode==resetA?1537u:513u,.nearp=0.15f,.farp=10000};
        id<MTLTexture> img[]={
            texture(dev,side,side,MTLPixelFormatRGBA8Unorm,a,4),texture(dev,side,side,MTLPixelFormatRGBA8Unorm,b,4),
            texture(dev,R,R,MTLPixelFormatR32Float,zB,4),texture(dev,R,R,MTLPixelFormatRG16Float,vb,4),
            texture(dev,R,R,MTLPixelFormatR32Float,zA,4),texture(dev,R,R,MTLPixelFormatRG16Float,va,4),dil,level,
            texture(dev,side,side,MTLPixelFormatRGBA8Unorm,NULL,4),texture(dev,side,side,MTLPixelFormatRGBA8Unorm,NULL,4)
        };
        memset(keys.contents,0,count*4);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
        const uint32_t zero=0;
        [c setBytes:&k length:sizeof k atIndex:0];[c setBuffer:keys offset:0 atIndex:1];
        [c setBytes:&zero length:4 atIndex:2];[c setBytes:&zero length:4 atIndex:4];
        for (int j=0;j<8;++j) [c setTexture:img[j] atIndex:j];
        [c setTexture:img[0] atIndex:9];
        for (int i=0;i<7;++i) {
            const int groups=i==1||i==4?(R+63)/64:i>=5?side/8:tiles,group=i==4?16:8;
            if (i<5) [c setComputePipelineState:pipe[i]];
            else {
                const int plain=k.flags!=513u;
                [c setTexture:img[8+i-5] atIndex:8];
                [c setComputePipelineState:i==5?old[plain]:pipe[5+plain]];
            }
            [c dispatchThreadgroups:MTLSizeMake(groups,groups,1) threadsPerThreadgroup:MTLSizeMake(group,group,1)];
            if (i<5) [c memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
        }
        [c endEncoding];[cb commit];[cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) {NSLog(@"%@",cb.error);return NO;}
        for (int j=0;j<2;++j) [img[8+j] getBytes:out[j] bytesPerRow:4*side fromRegion:MTLRegionMake2D(0,0,side,side) mipmapLevel:0];
        ++cases;
        for (int v=first-5;v<=first+4;++v) for (int d=-abs(halfShift)-3;d<=abs(halfShift)+3;++d) {
            const int y=mirror?side-1-v:v;
            const int j=axis?(center+d)*side+y:y*side+center+d;
            if (mode!=stripe || v<first) {
                ++controls;
                if (out[0][j]!=out[1][j]) {
                    if (!changedControls) NSLog(@"control mode=%d side=%d axis=%d flip=%d drift=%.2f step=%d row=%d dx=%d",
                                                  mode,side,axis,mirror,drift,halfShift,v,d);
                    ++changedControls;
                }
                continue;
            }
            const uint32_t want=abs(d)<=1?ink:base;
            // Allow three 8-bit codes at a high contrast edge when the
            // stored motion is a normalized half rather than an integer.
            const int before=distance8(out[0][j],want), after=distance8(out[1][j],want);
            const int tolerance=norm?3:0;
            if (v>first) {
                extra+=before<=tolerance && after>tolerance;
                continue;
            }
            ++links;
            oldMiss[norm]+=before>tolerance;
            if (after>tolerance) {
                if (!wrong) NSLog(@"fringe side=%d axis=%d flip=%d drift=%.2f step=%d row=%d dx=%d got %08x want %08x",
                                    side,axis,mirror,drift,halfShift,v,d,out[1][j],want);
                ++wrong;
                centers+=abs(d)<=1;
                endpoints+=abs(abs(d)-abs(halfShift))<=1;
            }
        }
    }
    printf("moving fringe: %d scenes, wrong %d + %d -> %d / %d, missed centers %d, leftover endpoints %d, "
           "new misses beyond edge %d, changed controls %d / %d\n",
           cases,oldMiss[0],oldMiss[1],wrong,links,centers,endpoints,extra,changedControls,controls);
    return cases==1056 && links==5200 && controls==221200 && oldMiss[0]>=96 && oldMiss[1]>=288 &&
           !wrong && !extra && !changedControls;
}

int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue=[dev newCommandQueue];
        if (!dev || !queue) return 2;
        MTLCompileOptions *opts=[MTLCompileOptions new];
        opts.preprocessorMacros=@{@"STABLE_FG":@1,@"FILL_FG":@1,@"CUT_PCT":@(FG_CUT_PCT),
            @"CAMERA_FG":@1,@"PLANE_FG":@1,@"HALO_FG":@1,@"RIM_FG":@1,@"EDGE_FG":@1,
            @"LIGHT_FG":@1,@"SLOPE_FG":@1,@"ROAD_FG":@1,@"LEFT_FG":@1,@"DETAIL_FG":@1,
            @"SHADE_FG":@2,@"LAMP_FG":@2,@"TRAFFIC_FG":@2};
        NSError *err=nil;
        id<MTLLibrary> lib=[dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE]
                                            options:opts error:&err];
        if (!lib) {NSLog(@"%@",err);return 2;}
        return moving_fringe(dev,queue,opts,lib)?0:1;
    }
}
EOF
} | xcrun clang -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/fg-fringe"
"$tmp/fg-fringe"
