#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# sh fg-camera-support.sh [path/to/metal-bridge.sh] [path/to/macos/tests]
# Synthetic R32F depth and RG32F, RG16F or RGBA16F motion only.
# Fit and validation rays have independent analytic pinhole projections.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
bridge=${1:-"$here/../metal-bridge.sh"}
tests=${2:-"$here"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdint.h>
#include <string.h>
OBJC
sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$bridge"
sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$tests/fg-motion.sh"
cat <<'OBJC'
enum { W=300, H=150, N=W*H, at=4*N+4, count=at+64 };
enum depthKind {geometry,clearZ,negativeZero,lessThanZero,greaterThanOne,infZ,nanZ};
struct view {int points,row,kind; float angle; int valid;};
struct scene {const char *name; struct view B,A; int reset; unsigned expectedB,expectedA;};
static void paint(struct view v,float *z,float (*motion)[2],int flip){
    for(int i=0;i<N;i++){
        z[i]=.0025f;
        motion[i][0]=65504;motion[i][1]=65504;
    }
    // 5 x 5 render cells per sample. The first n of a full permutation
    // are scattered over the image, or snapped to one row on purpose.
    const float C=cosf(v.angle),S=sinf(v.angle),lens=1.28f;
    for(int j=0;j<v.points;j++){
        int i=v.row>=0 ? v.row*60+j : (173*j)%1800;
        // Sixty genuine camera measurements. Put them on one horizontal
        // line, or spread them over two separated rows. Forty discordant
        // measurements supply spatial coverage during the first solve.
        // Every group sees the same five-depth distribution, so different
        // constant offsets cannot be traded for viewpoint translation.
        if(v.row==-2 || v.row==-3){
            const int inlierRow=v.row==-2 ? 14 : (j&1) ? 6 : 24;
            const int row=j<60?inlierRow:j<80?3:27;
            const int col=j<60?j:3*(j%20)+1;
            i=row*60+col;
        }
        // Original minority control. Only 60/180 distant points agree,
        // and every measurement is on one plane. The existing 40% far
        // gate should reject this, whatever its apparent screen span.
        if(v.row==-4 || v.row==-5){
            const int row=j>=60?(j<120?11:17):v.row==-4?14:(j&1)?12:16;
            i=row*60+(j%60);
        }
        int x=(i%60)*5+((i/60)%2==0?1:3), y=(i/60)*5+2,p=y*W+x;
        float u=(x+.5f-W*.5f)/(W*.5f), t=(y+.5f-H*.5f)/(W*.5f);
        const float denom=C-S*u/lens;
        motion[p][0]=((C*u+S*lens)/denom-u)*(.5f*W);
        motion[p][1]=(t/denom-t)*(.5f*W);
        const float values[]={.001f+.0004f*(i%8),0.f,-0.f,-.001f,1.001f,INFINITY,NAN};
        z[p]=values[v.kind];
        // With valid > 0, the rest have genuine-looking motion and
        // invalid depth. They give no support for a camera hypothesis.
        if(v.valid>0 && j>=v.valid)z[p]=values[lessThanZero+j%4];
        if(v.row<=-2){
            z[p]=v.row<=-4?.002f:.001f+.001f*(j%5);
            if(j>=60)motion[p][0]+=(j%4==0||j%4==3)?3.75f:-3.75f;
        }
        if(flip){
            z[p]=1.f-z[p];motion[p][0]=-motion[p][0];motion[p][1]=-motion[p][1];
        }
    }
}
// paint() describes positions in render pixels. Missing vectors are raw
// codes, including single bad components. They must never be normalized.
struct badVector {const char *name; float x,y;};
static const struct badVector malformed[]={
    {"bar",-10000,-10000},{"unknown-x",65504,0},{"unknown-y",0,-65504},
    {"limit-x",-5000,0},{"limit-y",0,5000},{"nan-x",NAN,0},{"inf-y",0,INFINITY}
};
static id<MTLTexture> velocities(id<MTLDevice> dev,MTLPixelFormat fmt,const float (*v)[2],
                                 const float scale[2],const struct badVector *missing){
    if(fmt==MTLPixelFormatRG32Float)return texture(dev,W,H,fmt,v,8);
    const int stride=fmt==MTLPixelFormatRG16Float?2:4;
    static __fp16 raw[4*N];
    for(int i=0;i<N;i++){
        __fp16 *p=raw+stride*i;
        if(v[i][0]==65504.f && v[i][1]==65504.f){
            p[0]=missing?missing->x:65504.f;
            p[1]=missing?missing->y:65504.f;
        }else{
            p[0]=v[i][0]/scale[0];
            p[1]=v[i][1]/scale[1];
        }
        // Only XY carry motion. Extra channels must not affect validity.
        if(stride==4){p[2]=65504.f;p[3]=-10000.f;}
    }
    return texture(dev,W,H,fmt,raw,stride*sizeof *raw);
}
static float residual(const uint32_t *record,float angle){
    float m[12];memcpy(m,record,sizeof m);
    float worst=0;
    // Independent continuous held-out rays, at depths distinct from the fit.
    const float C=cosf(angle),S=sinf(angle),lens=1.28f;
    for(int i=0;i<91;i++){
        float x=((i%13)-6)*.14471f,y=((i/13)-3)*.1391f,iz=.0093f+.005f*(i%7);
        float denom=C-S*x/lens,h=m[8]*x+m[9]*y+m[10]+m[11]*iz;
        float a=(m[0]*x+m[1]*y+m[2]+m[3]*iz)/h, b=(m[4]*x+m[5]*y+m[6]+m[7]*iz)/h;
        float error=hypotf(a-(C*x+S*lens)/denom,b-y/denom)*(.5f*W);
        if(!isfinite(error)||h<=0)return INFINITY;
        worst=fmaxf(worst,error);
    }
    return worst;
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
        if(!lib){NSLog(@"%@",err);return 2;}
        id<MTLComputePipelineState> pipe=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"mvfg_steps"] error:&err];
        if(!pipe){NSLog(@"%@",err);return 2;}
        id<MTLBuffer> keys=[dev newBufferWithLength:count*4 options:MTLResourceStorageModeShared];
        if(!keys)return 2;
        const struct view many={1800,-1},one={1,-1},row={60,1},right={1800,-1,geometry,.072f},left={1800,-1,geometry,-.041f};
        const struct scene scene[]={
            {"empty",{0,-1},{0,-1},0,0,0},
            {"one",one,one,0,0,0},
            {"few",{7,-1},{12,-1},0,0,0},
            {"below",{31,-1},{32,-1},0,0,0},
            {"minimum",{33,-1},{34,-1},0,2,1},
            {"spread",{48,-1},{96,-1},0,2,1},
            {"one-line",row,{60,15},0,0,0},
            {"minority-line",{180,-4},{180,-4},0,0,0},
            {"minority-split",{180,-5},{180,-5},0,0,0},
            {"minority-mixed",{180,-5},{180,-4},0,0,0},
            {"line-inliers",{100,-2},{100,-2},0,0,0},
            {"split-inliers",{100,-3},{100,-3},0,2,1},
            {"mixed-inliers",{100,-3},{100,-2},0,2,0},
            {"alternate",{100,-2},{100,-3},0,0,1},
            {"turn-split",{100,-3,geometry,-.041f},{100,-3,geometry,.072f},0,2,1},
            {"turn-mixed",{100,-2,geometry,.072f},{100,-3,geometry,-.041f},0,0,1},
            {"mixed-B",many,one,0,2,0},
            {"mixed-A",one,many,0,0,1},
            {"mixed-line",row,right,0,0,1},
            {"both",many,many,0,2,1},
            {"reverse",left,right,0,2,1},
            {"reset",right,left,1,2,0},
            {"sky",{1800,-1,clearZ},{1800,-1,negativeZero},0,2,1},
            {"invalid-range",{1800,-1,lessThanZero},{1800,-1,greaterThanOne},0,0,0},
            {"invalid-nonfinite",{1800,-1,nanZ},{1800,-1,infZ},0,0,0},
            {"invalid-padding",{180,-1,geometry,.047f,31},{180,-1,geometry,-.04f,32},0,0,0},
            {"mixed-depth",{180,-1,geometry,.047f,96},{180,-1,geometry,-.04f,32},0,2,0},
            {"mixed-other",{180,-1,geometry,.047f,31},{180,-1,geometry,-.04f,96},0,0,1}
        };
        const struct {MTLPixelFormat fmt;const char *name;} inputs[]={
            {MTLPixelFormatRG32Float,"RG32F pixels"},{MTLPixelFormatRG16Float,"RG16F"},
            {MTLPixelFormatRGBA16Float,"RGBA16F"}
        };
        enum { formats=sizeof inputs/sizeof *inputs, scenes=sizeof scene/sizeof *scene,
               extra=1+sizeof malformed/sizeof *malformed };
        int fails=0;
        for(int f=0;f<formats;f++)for(int flip=0;flip<2;flip++)
        for(int n=0;n<scenes+(inputs[f].fmt==MTLPixelFormatRG32Float?0:extra);n++)@autoreleasepool{
            const MTLPixelFormat fmt=inputs[f].fmt;
            if(!n&&!flip)printf("camera motion=%s\n",inputs[f].name);
            const struct badVector *missing=n<=scenes?NULL:&malformed[n-scenes-1];
            // Keep the same B turn and test both valid and invalid A
            // vectors at tiny scale. The small yaw peaks below 4600 raw.
            struct scene s;
            if(n<scenes)s=scene[n];
            else if(!missing)s=(struct scene){"small-scale",{96,-1,geometry,.047f},{1800,-1,geometry,.0018f},0,2,1};
            else s=(struct scene){missing->name,{96,-1,geometry,.047f},{0,-1},0,2,0};
            struct fg_k k={.rsz={W,H},.rsz_a={W,H},.osz={450,225},.vscale={1,1},.vscale_a={1,1},
                           .t=.5f,.flags=512u|(s.reset?1024u:0u)|(flip?256u:1u),.nearp=.1f,.farp=10000.f};
            if(fmt!=MTLPixelFormatRG32Float){
                // Distinct signs catch accidental reuse of the other frame's scale.
                k.vscale[0]=W;k.vscale[1]=-H;
                k.vscale_a[0]=-W;k.vscale_a[1]=H;
                // A finite sentinel would look like a plausible displacement
                // if the magnitude check ran after scaling instead of before it.
                if(n>=scenes)k.vscale_a[0]=k.vscale_a[1]=1.f/8192.f;
            }
            static float z[N],v[N][2];
            paint(s.B,z,v,flip);
            id<MTLTexture> zb=texture(dev,W,H,MTLPixelFormatR32Float,z,4);
            id<MTLTexture> vb=velocities(dev,fmt,v,k.vscale,missing);
            paint(s.A,z,v,flip);
            // With zero painted rays the background still needs the same depth convention.
            if(missing&&flip)for(int i=0;i<N;i++)z[i]=1.f-z[i];
            id<MTLTexture> za=texture(dev,W,H,MTLPixelFormatR32Float,z,4);
            id<MTLTexture> va=velocities(dev,fmt,v,k.vscale_a,missing);
            memset(keys.contents,0xf1,count*4);
            id<MTLCommandBuffer> cb=[queue commandBuffer];
            id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
            [c setComputePipelineState:pipe];
            [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:keys offset:0 atIndex:1];
            [c setTexture:zb atIndex:2];[c setTexture:vb atIndex:3];
            [c setTexture:za atIndex:4];[c setTexture:va atIndex:5];
            [c dispatchThreadgroups:MTLSizeMake(2,1,1) threadsPerThreadgroup:MTLSizeMake(16,16,1)];
            [c endEncoding];[cb commit];[cb waitUntilCompleted];
            if(cb.status!=MTLCommandBufferStatusCompleted){NSLog(@"%@",cb.error);return 2;}
            const uint32_t *record=(const uint32_t *)keys.contents+at;
            // The unfitted matrix has no projection contract. Score only
            // an advertised estimate, including erroneous acceptances.
            float errB=record[36]==2u?residual(record,s.B.angle):0;
            float errA=record[38]==1u?residual(record+24,s.A.angle):0;
            const int bad=record[36]!=s.expectedB || record[38]!=s.expectedA || errB>.25f || errA>.25f ||
                        (!s.expectedB && record[37]!=0);
            fails+=bad;
            printf("camera flip=%d %-17s good=%u/%u want=%u/%u residual_px=%.5f/%.5f %s\n",flip,s.name,record[36],record[38],
                   s.expectedB,s.expectedA,errB,errA,bad?"FAIL":"ok");
        }
        printf("camera support failures=%d\n",fails);
        return fails!=0;
    }
}
OBJC
} | xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/camera-support"
"$tmp/camera-support"
