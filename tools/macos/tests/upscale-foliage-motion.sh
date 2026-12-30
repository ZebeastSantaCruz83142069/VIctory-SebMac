#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Sweep motion and depth across the support cutoffs of synthetic alternating layers.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src=${1:-"$here/../metal-bridge.sh"}
tests=$here
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdint.h>
#include <stdlib.h>
#include <math.h>
#include <string.h>
static id<MTLDevice> device;
static id<MTLCommandQueue> own_queue;
static id<MTLTexture> tex(MTLPixelFormat fmt,int w,int h,MTLTextureUsage usage){
    MTLTextureDescriptor *t=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt width:w height:h mipmapped:NO];
    t.usage=usage;
    t.storageMode=fmt==MTLPixelFormatDepth32Float?MTLStorageModePrivate:MTLStorageModeShared;
    return [device newTextureWithDescriptor:t];
}
OBJC
sed -n '/^struct up_react_params {/,/^};/p; /^static const char \*UPSCALE_REACT_SOURCE =/,/^    ".*";$/p' "$src"
cat <<'OBJC'
int main(void) { @autoreleasepool {
    enum {motionW=256, strip=64, RW=motionW+2*strip, RH=32};
    device=MTLCreateSystemDefaultDevice();own_queue=[device newCommandQueue];
    NSError *err=nil;
    id<MTLLibrary> lib=[device newLibraryWithSource:[NSString stringWithUTF8String:UPSCALE_REACT_SOURCE] options:nil error:&err];
    if(!lib){NSLog(@"%@",err);return 2;}
    id<MTLComputePipelineState> pipe=[device newComputePipelineStateWithFunction:[lib newFunctionWithName:@"upscale_react"] error:&err];
    if(!pipe||pipe.threadExecutionWidth!=32){NSLog(@"%@",err);return 2;}
OBJC
sed -n '/^    id<MTLTexture> z = tex(MTLPixelFormatDepth32Float,RW/,/^    float \*d = buf.contents;/p' "$tests/upscale-trail.sh"
cat <<'OBJC'
    uint8_t prior[RW*RH],got[RW*RH];
    __fp16 vectors[RW*RH][2]={{0}};
    struct up_react_params k={RW,RH,1,1,2,8,.8f,1,.1f/56.f,.1f/28.f};
    for(int direction=-1;direction<=1;direction+=2) for(int layer=0;layer<2;layer++){
        // Sweep past both the 0.5 px trust cutoff and the more gradual
        // support cutoff. A fixed mask would be smooth but incorrect.
        enum { steps=80, samples=(motionW-16)/8*5*(RH-2), rows=(strip-16)/8*(RH-8) };
        int depthCount[2]={0},peak[2]={0},endpoint=0;
        int total=0, large=0, worst=0, boundary=0, biggest=0, control=0, responded=0;
        for(int step=0;step<=steps;step++) @autoreleasepool {
            // Two strips share the dispatch. Both cross the 0.7 depth
            // ratio, with fixed motion and a different vote changing in each.
            const float moving=.00145f*(.5f+.24f*step/steps);
            for(int i=0;i<RW*RH;i++){
                const int x=i%RW,y=i/RW;
                if(x<motionW){
                    d[i]=(x&1)?(layer?.00033f:0):.00145f;
                    vectors[i][0]=direction*(8.f+((x%8)==1 ? step/128.f:0));
                    continue;
                }
                vectors[i][0]=direction*8.f;
                if(x<motionW+strip){
                    // Two-pixel stripes with one or two openings per SIMD group.
                    const int vertical=direction>0,front=((vertical?x:y)&3)<2;
                    const int gap=vertical?(x%8<=layer&&y%4==1):(x%8==1&&y%4<=layer);
                    d[i]=gap?moving:front?.00145f:.00033f;
                }else{
                    // Two or three far columns move. Column 7 always
                    // supplies four openings, keeping that gate saturated.
                    d[i]=(x&1)?(x%8<4+2*layer?moving:.00033f):.00145f;
                }
            }
OBJC
sed -n '/^        \[flow replaceRegion:MTLRegionMake2D(0,0,RW/,/^        \[mask getBytes:got bytesPerRow:RW/p' "$tests/upscale-trail.sh"
cat <<'OBJC'
            for(int i=RW;i<RW*(RH-1);i++){
                const int x=i%RW;
                if(x>=motionW){
                    const int band=(x-motionW)/strip,y=i/RW;
                    if(y<4||y>=RH-4||x%strip<8||x%strip>=strip-8)continue;
                    if(band?x%8!=7:(x%8<3||x%8>=7))continue;
                    // Only score pixels whose entire 3x3 neighborhood is fixed.
                    // The second strip ends with 20 or 12 neighbors.
                    const int first=(!band&&!layer)?158:112,last=(band&&!layer)?187:204;
                    if(!step||step==steps)endpoint+=abs((int)got[i]-(step?last:first))>1;
                    if(step){
                        const int jump=abs((int)got[i]-prior[i]);
                        depthCount[band]++;
                        if(jump>peak[band])peak[band]=jump;
                    }
                    continue;
                }
                if(x<8||x>=motionW-8||x%8<3)continue;
                // None of the nine inputs of this pixel change on any step.
                if(!step) { control+=abs((int)got[i]-112)>1;continue; }
                int d=abs((int)got[i]-(int)prior[i]);
                total++;large+=d>8;
                if(step==steps && got[i]>113)responded++;
                if(d>worst){worst=d;biggest=step;}
                if(step==64&&d>boundary)boundary=d;
            }
            memcpy(prior,got,sizeof prior);
        }
        printf("direction=%d layer=%d stable_taps=%d changed_over8=%d max=%d worstStep=%d boundary=%d positive_fail=%d endpoint=%d/%d\n",direction,layer,total,large,worst,biggest,boundary,control,responded,samples);
        printf("depth opening_peak=%d layer_peak=%d endpoint_fail=%d\n",peak[0],peak[1],endpoint);
        assert(!endpoint && depthCount[0]==4*rows*steps && depthCount[1]==rows*steps);
        assert(peak[0]<=8 && peak[1]<=8);
        assert(!control && total==samples*steps && responded==samples && !large && worst<=8 && boundary<=8);
    }
    return 0;
} }
OBJC
}> "$tmp/vote.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Werror -framework Foundation -framework Metal "$tmp/vote.m" -o "$tmp/vote"
"$tmp/vote"
