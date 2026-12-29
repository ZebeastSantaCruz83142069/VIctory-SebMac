#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# A moving, receding corner of bright trim or dark bodywork. No game or images.
# Two render texels separate its inner and outer limits. The midpoint is
# still covered. The B surface is visible only in a diagonal beside the ray.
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
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
OBJC
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src"
    cat <<'OBJC'
enum { R = 96, W = 2*R, TOTAL = 4*R*R + 4 + 64 + 8*32*18 + W*W/4 + 8*(R/8)*(R/8) };
static id<MTLTexture> tex(id<MTLDevice> dev, int side, MTLPixelFormat fmt, void *data, int stride) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt width:side height:side mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = data ? MTLTextureUsageShaderRead : (MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite);
    id<MTLTexture> t = [dev newTextureWithDescriptor:d]; assert(t);
    if (data) [t replaceRegion:MTLRegionMake2D(0,0,side,side) mipmapLevel:0 withBytes:data bytesPerRow:side*stride];
    return t;
}
static BOOL finished(id<MTLCommandBuffer> cb) {
    [cb commit]; [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return NO; }
    return YES;
}
int main(void) {
    @autoreleasepool {
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[dev newCommandQueue]; assert(queue);
    MTLCompileOptions *opts=[MTLCompileOptions new];
    opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT),
        @"CAMERA_FG": @1, @"PLANE_FG": @1, @"HALO_FG": @1, @"RIM_FG": @1, @"EDGE_FG": @1,
        @"LIGHT_FG": @1, @"SLOPE_FG": @1, @"ROAD_FG": @1, @"LEFT_FG": @1, @"DETAIL_FG": @1,
        @"SHADE_FG": @2, @"LAMP_FG": @2, @"TRAFFIC_FG": @2};
    NSError *error=nil;
    id<MTLLibrary> lib=[dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE] options:opts error:&error];
    if (!lib) { NSLog(@"%@",error); return 1; }
    NSString *names[]={@"mvfg_prep",@"mvfg_keys",@"mvfg_scatter",@"mvfg_tiled",@"mvfg_resolve_sdr",@"mvfg_resolve"};
    id<MTLComputePipelineState> pipe[6];
    for (int i=0;i<6;i++) {
        pipe[i]=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:names[i]] error:&error];
        if (!pipe[i]) { NSLog(@"%@: %@",names[i],error); return 1; }
    }
    id<MTLBuffer> keys=[dev newBufferWithLength:TOTAL*4 options:MTLResourceStorageModeShared]; assert(keys);
    enum { covered, opposite, sentinel, unconfirmed, multiple, tooDeep, noCorner, reset, cut, hud, speck, spoke, crossing, flashing, shutter, disabled,
           lightPulse, witnessPulse, landingPulse, exits };
    int passed[exits]={0},count[exits]={0};
    const int sizes[]={144,160,180,192};
    for (int size=0;size<4;size++) for (int vertical=0;vertical<2;vertical++)
    for (int s=-1;s<=1;s+=2) for (int t=-1;t<=1;t+=2)
    for (int kind=covered;kind<exits;kind++) for (int dark=0;dark<2;dark++) {
        // Probe the old discontinuities with fixed coverage. Vary only the
        // diagonal's illumination in B or a single motion witness in A.
        // The pulse cases use all signs and both contrasts at a 2x scale.
        const BOOL pulse=kind>=lightPulse, prepare=kind==covered || pulse;
        if (pulse && sizes[size]!=W) continue;
        int previous=0;
        for (int step=0;step<=(pulse ? 12 : 0);step++) @autoreleasepool {
        const int side=sizes[size],x=vertical ? side/4 : side/2,y=vertical ? side/2 : side/4;
        const int speed=size==2 ? 16 : 12,dx=vertical ? 0 : speed*s,dy=vertical ? speed*t : 0;
        const int rx=x*R/side,ry=y*R/side,ax=rx+dx/2,ay=ry+dy/2,bx=rx-dx/2,by=ry-dy/2;
        const int fg=dark ? 24 : 232, bg=dark ? 232 : 24;
        const int lit=fg+(dark ? 1 : -1)*(38+2*step);
        const uint32_t car=pulse ? 0xff000000u|fg*0x010101u : dark ? 0xff302018u : 0xff1020ffu;
        const uint32_t wall=pulse ? 0xff000000u|bg*0x010101u : dark ? 0xffdceff8u : 0xff000000u;
        const uint32_t carB=kind==lightPulse ? 0xff000000u|lit*0x010101u : car;
        static uint32_t a[W*W],b[W*W];
        static float da[R*R],db[R*R],ma[R*R][2],mb[R*R][2],direct[R*R][4];
        // The depth and color pictures share the same continuous moving corner.
        // At t=0 its limits are -1.5 and at t=1 they are +0.5, in cells from
        // the nominal center. The test ray lies within 0.25 cells of center.
        for (int j=0;j<side;j++) for (int i=0;i<side;i++) {
            const float u=(i+0.5f)*R/side-0.5f,v=(j+0.5f)*R/side-0.5f;
            a[j*side+i]=s*(u-ax)>-1.5f && t*(v-ay)>-1.5f ? car : wall;
            b[j*side+i]=s*(u-bx)>0.5f && t*(v-by)>0.5f ? carB : wall;
        }
        for (int j=0;j<R;j++) for (int i=0;i<R;i++) {
            int n=j*R+i;
            const BOOL aCar=s*(i-ax)>=-1 && t*(j-ay)>=-1,bCar=s*(i-bx)>=1 && t*(j-by)>=1;
            da[n]=aCar ? 0.03f : 0.003f; db[n]=bCar ? 0.03f : 0.003f;
            ma[n][0]=aCar ? dx : 0; ma[n][1]=aCar ? dy : 0;
            mb[n][0]=bCar ? dx : 0; mb[n][1]=bCar ? dy : 0;
            direct[n][0]=dx; direct[n][1]=dy; direct[n][2]=0.03f; direct[n][3]=1;
        }
        if (kind==witnessPulse || kind==landingPulse) {
            const int sample=kind==witnessPulse ? (ay-t)*R+ax-s : ay*R+ax;
            ma[sample][vertical ? 1 : 0]+=(0.95f+0.05f*step)*(vertical ? t : s);
        }
        // Negative controls isolate resolve from whichever field preparation
        // would choose. Keep the normal two taps or the cut/reset behavior.
        const int diag=(by+t)*R+bx+s;
        if (kind==opposite) { mb[diag][0]=-dx; mb[diag][1]=-dy; }
        if (kind==sentinel) mb[diag][0]=-10000;
        if (kind==unconfirmed) da[(ay-t)*R+ax-s]=0.003f;
        if (kind==multiple) db[(by-t)*R+bx-s]=0.03f;
        if (kind==tooDeep) db[diag]=0.013f;
        if (kind==noCorner) db[diag]=0.003f;
        // A lone glint, a crossing spoke, another moving object at the
        // same depth, and a light switching off are ambiguous. Preserve
        // the two-tap blend for each, and for a baked HUD or no edges.
        if (kind==speck) db[(by+2*t)*R+bx+2*s]=0.003f;
        if (kind==spoke) da[(ay-t)*R+ax]=da[ay*R+ax-s]=0.003f;
        if (kind==crossing) {
            ma[(ay-t)*R+ax-s][0]=-dx; ma[(ay-t)*R+ax-s][1]=-dy;
        }
        if (kind==flashing) for(int i=0;i<side*side;i++) b[i]=wall;
        if (kind==shutter) {
            mb[(by+2*t)*R+bx+2*s][0]=-dx; mb[(by+2*t)*R+bx+2*s][1]=-dy;
        }
        struct fg_k k={.rsz={R,R},.rsz_a={R,R},.osz={side,side},.vscale={1,1},.vscale_a={1,1},.t=0.5f,
            .flags=513u | (kind==reset ? 1024u : 0u),.nearp=0.1f,.farp=10000};
        if (kind==hud) k.flags=33u;
        if (kind==disabled) k.flags|=16u;
        id<MTLTexture> bound[]={
            tex(dev,side,MTLPixelFormatRGBA8Unorm,a,4),tex(dev,side,MTLPixelFormatRGBA8Unorm,b,4),
            tex(dev,R,MTLPixelFormatR32Float,db,4),tex(dev,R,MTLPixelFormatRG32Float,mb,8),
            tex(dev,R,MTLPixelFormatR32Float,da,4),tex(dev,R,MTLPixelFormatRG32Float,ma,8),
            tex(dev,R,MTLPixelFormatRGBA16Float,NULL,0),
            prepare ? tex(dev,R,MTLPixelFormatRGBA16Float,NULL,0) : tex(dev,R,MTLPixelFormatRGBA32Float,direct,16),
            tex(dev,side,MTLPixelFormatRGBA8Unorm,NULL,0)};
        uint32_t *w=keys.contents;memset(w,0,TOTAL*4);
        if (prepare) {
            id<MTLCommandBuffer> cb=[queue commandBuffer];
            id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
            [c setBytes:&k length:sizeof k atIndex:0];[c setBuffer:keys offset:0 atIndex:1];
            for (int i=0;i<8;i++) [c setTexture:bound[i] atIndex:i];
            for (int i=0;i<4;i++) {
                if (i) [c memoryBarrierWithScope:MTLBarrierScopeTextures|MTLBarrierScopeBuffers];
                const int n=i==3 ? (R+63)/64 : R/8,m=i==3 ? 16 : 8;
                [c setComputePipelineState:pipe[i]];
                [c dispatchThreadgroups:MTLSizeMake(n,n,1) threadsPerThreadgroup:MTLSizeMake(m,m,1)];
            }
            [c endEncoding]; if(!finished(cb))return 1;
            _Float16 got[4];
            [bound[7] getBytes:got bytesPerRow:8 fromRegion:MTLRegionMake2D(rx,ry,1,1) mipmapLevel:0];
            if (fabsf(got[0]-dx)>0.01f || fabsf(got[1]-dy)>0.01f || fabsf(got[2]-0.03f)>0.0001f || got[3]<0.5f) {
                fprintf(stderr,"Did not select the physical diagonal: (%g,%g,%g,%g)\n",
                    (double)got[0],(double)got[1],(double)got[2],(double)got[3]); return 2;
            }
        } else for (int i=0;i<R*R;i++) w[i]=1;
        w[2*R*R]=w[2*R*R+1]=100; w[2*R*R+2]=FG_CUT_PCT-(kind==cut);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
        [c setComputePipelineState:pipe[kind==reset || kind==hud || kind==disabled ? 5 : 4]];
        [c setBytes:&k length:sizeof k atIndex:0];[c setBuffer:keys offset:0 atIndex:1];
        const uint32_t zero=0;
        [c setBytes:&zero length:4 atIndex:4];[c setBytes:&zero length:4 atIndex:2];
        for(int i=0;i<9;i++) [c setTexture:bound[i] atIndex:i];
        [c setTexture:bound[0] atIndex:9];
        [c dispatchThreadgroups:MTLSizeMake((side+7)/8,(side+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c endEncoding];if(!finished(cb))return 1;
        uint8_t p[4];[bound[8] getBytes:p bytesPerRow:4 fromRegion:MTLRegionMake2D(x,y,1,1) mipmapLevel:0];
        int err=0;
        if (pulse) {
            // Both a constant blend and a relocated hard cutoff fail. As
            // evidence weakens, move smoothly from the supported foreground
            // to the ordinary two-tap blend. Allow one code of rounding.
            const int value=p[0];
            err=p[1]!=value || p[2]!=value || p[3]!=255;
            if (!step) err|=abs(value-fg)>1;
            else {
                const int change=(value-previous)*(dark ? 1 : -1);
                err|=change < -1 || change > 20;
            }
            if (step==12) err|=abs(value-(fg+bg)/2)>1;
            previous=value;
        } else for(int n=0;n<4;n++){
            const int f=car>>(8*n)&255, g=wall>>(8*n)&255;
            const int want=kind==covered ? f : kind==reset || kind==cut ? g : (f+g+1)/2;
            err|=abs(p[n]-want)>1;
        }
        if(!err) ++passed[kind];
        else if(passed[kind]==count[kind])
            fprintf(stderr,"case %d output %d dark %d signs %d,%d vertical %d step %d got %d,%d,%d,%d\n",
                kind,side,dark,s,t,vertical,step,p[0],p[1],p[2],p[3]);
        ++count[kind];
        }
    }
    int failed=0;
    for(int i=0;i<exits;i++) {printf("corner case %d: %d/%d\n",i,passed[i],count[i]);failed+=count[i]-passed[i];}
    return failed!=0;
    }
}
OBJC
} | xcrun clang -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/fg-corner"
"$tmp/fg-corner"
