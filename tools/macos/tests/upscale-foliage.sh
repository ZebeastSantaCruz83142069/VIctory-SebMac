#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Compare the actual MetalFX mask with and without the distant-cutout band.
# Each shape traverses eight alignments of the 8x4 SIMD footprint.
set -eu
here=$(cd "$(dirname "$0")" && pwd -P)
src=${1:-"$here/../metal-bridge.sh"}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
{
cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <math.h>
OBJC
sed -n '/^struct up_react_params {/,/^};/p; /^static const char \*UPSCALE_REACT_SOURCE =/,/^    ".*";$/p' "$src"
cat <<'OBJC'
typedef struct up_react_params K;
_Static_assert(sizeof(K)==40,"reactive parameters");
static const char *forms[]={"wire1","bar2","bar3","bar4","diagonal","steep","vertical","dot","lamp2","lamp3","lamp4","lamppost","clump","pickets"};
static const char *modes[]={"sky","unknown-sky","wall","parallax"};
// The first three rows test two layers. For three layers the nearest and
// farthest velocities agree. Only the motion inside one picket gap changes.
enum GapFlow { coherent, divergent, missingFlow, partialFlow, nanFlow, infFlow, limitFlow };
typedef struct {
    const char *name;
    float nearZ, centerZ, farZ, speed, along, across;
    enum GapFlow flow;
} GapCase;
static const GapCase layers[]={
    {"two-same",    .0013f,.00022f,.00022f,14,  0,  0, coherent},
    {"two-reverse", .0013f,.00022f,.00022f,14,-28,  0, divergent},
    {"two-unknown", .0013f,.00022f,.00022f,14,  0,  0, missingFlow},
    {"three-same",  .0013f,.00065f,.00022f,14,  0,  0, coherent},
    {"small-jitter",.0013f,.00065f,.00022f,14,.20f,.15f,coherent},
    {"reverse-mid", .0013f,.00065f,.00022f,14,-28,  0, divergent},
    {"stopped-mid", .0013f,.00065f,.00022f,14,-14,  0, divergent},
    {"turn-mid",    .0013f,.00065f,.00022f,14,-14, 14, divergent},
    {"offset-mid",  .0013f,.00065f,.00022f,14,.75f, 0, divergent},
    {"across-mid",  .0013f,.00065f,.00022f,14,  0, -1, divergent},
    {"high-speed",  .0017f,.00110f,.00042f,48,-96,  0, divergent},
    {"deep-mid",    .0008f,.00030f,.00010f, 9,-18,  0, divergent},
    {"sky-behind",  .0013f,.00055f,     0,14,  0,  2, divergent},
    {"sentinel",    .0013f,.00065f,.00022f,14,  0,  0, missingFlow},
    {"partial",     .0013f,.00065f,.00022f,14,  0,  0, partialFlow},
    {"nonfinite",   .0013f,.00065f,.00022f,14,  0,  0, nanFlow},
    {"infinite",    .0013f,.00065f,.00022f,14,  0,  0, infFlow},
    {"unsupported", .0013f,.00065f,.00022f,14,  0,  0, limitFlow}
};
enum { T=32, phases=8, W=phases*T, F=sizeof forms/sizeof *forms,
       L=sizeof layers/sizeof *layers, H=2*L*T, modesCount=sizeof modes/sizeof *modes };
_Static_assert(F*T<=H,"shape tiles must fit");
static int inside(int i,int x,int y){
    switch(i){
    case 0:return y==0;
    case 1:return y==0||y==1;
    case 2:return abs(y)<=1;
    case 3:return y>=-1&&y<=2;
    case 4:return abs(3*y-x)<=2;
    case 5:return abs(3*x-y)<=2;
    case 6:return x==0;
    case 7:return x==0&&y==0;
    case 8:return x>=0&&x<=1&&y>=0&&y<=1;
    case 9:return abs(x)<=1&&abs(y)<=1;
    case 10:return x>=-1&&x<=2&&y>=-1&&y<=2;
    case 11:return (x*x+y*y<=4)||(y>0&&x==0);
    case 12:return ((x*13+y*7)&7)<3;
    default:return x&1;
    }
}
static id<MTLTexture> image(id<MTLDevice> dev, MTLPixelFormat f, BOOL depth, MTLTextureUsage usage){
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:W height:H mipmapped:NO];
    d.storageMode=depth?MTLStorageModePrivate:MTLStorageModeShared;
    d.usage=usage;
    id<MTLTexture> t=[dev newTextureWithDescriptor:d];
    assert(t);return t;
}
static uint8_t values[2][H][W];
static __fp16 vectors[H][W][2];
static int gapX(int phase){return phase*T+8+phase;}
static int gapY(int row,int phase){return row*2*T+8+(phase&3);}
static void paintLayers(float *depth,int scene,const float scale[2]){
    const int axis=scene&1, sign=(scene&2)?1:-1;
    // Each reference row is followed by its test row at the same SIMD phase.
    for(int row=0;row<L;row++)for(int phase=0;phase<phases;phase++){
        const GapCase c=layers[row];
        int cx=gapX(phase),cy=gapY(row,phase);
        for(int y=2*row*T;y<2*(row+1)*T;y++)for(int x=phase*T;x<(phase+1)*T;x++){
            int front=(axis?(y^cy):(x^cx))&1;
            depth[y*W+x]=front?c.nearZ:c.farZ;
            vectors[y][x][axis]=sign*c.speed/scale[axis];
            vectors[y][x][1-axis]=0;
        }
        depth[cy*W+cx]=depth[(cy+T)*W+cx]=c.centerZ;
        __fp16 *v=vectors[cy+T][cx];
        v[axis]=sign*(c.speed+c.along)/scale[axis];
        v[1-axis]=c.across/scale[1-axis];
        // Sentinel and out-of-range values are raw RG16F components.
        switch(c.flow){
        case missingFlow:v[0]=v[1]=65504.f;break;
        case partialFlow:v[1-axis]=-65504.f;break;
        case nanFlow:v[axis]=NAN;break;
        case infFlow:v[1-axis]=INFINITY;break;
        case limitFlow:v[axis]=sign*5000.f;break;
        case coherent:case divergent:break;
        }
    }
}
static int checkLayers(int scene){
    int controls=0,errors=0;
    for(int row=0;row<L;row++)for(int phase=0;phase<phases;phase++){
        int x=gapX(phase),y=gapY(row,phase);
        int off=values[0][y][x],on=values[1][y][x];
        int plain=values[0][y+T][x],got=values[1][y+T][x];
        // The raw mask is 0.8, reduced by 45% with coherent motion.
        int invalid=abs(off-204)>1||abs(on-112)>1||abs(plain-off)>1;
        int miss=abs(got-(layers[row].flow==coherent?on:plain))>1;
        if((invalid||miss)&&!(controls||errors))
            fprintf(stderr,"%s phase=%d reference=%d/%d test=%d/%d\n",
                    layers[row].name,phase,off,on,plain,got);
        controls+=invalid;
        errors+=miss;
    }
    printf("Picket gaps axis=%c sign=%c normalized=%d controls=%d mismatches=%d/%d\n",
           (scene&1)?'y':'x',(scene&2)?'+':'-',!!(scene&4),controls,errors,L*phases);
    return controls?2:!!errors;
}
int main(void){@autoreleasepool{
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> q=[dev newCommandQueue];
    NSError *err=nil;
    id<MTLLibrary> lib=[dev newLibraryWithSource:[NSString stringWithUTF8String:UPSCALE_REACT_SOURCE] options:nil error:&err];
    if(!lib){NSLog(@"%@",err);return 2;}
    id<MTLComputePipelineState> pipe=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"upscale_react"] error:&err];
    if(!pipe){NSLog(@"%@",err);return 2;}
    assert(pipe.threadExecutionWidth==32);
    id<MTLTexture> z=image(dev,MTLPixelFormatDepth32Float,YES,MTLTextureUsageShaderRead|MTLTextureUsageRenderTarget);
    id<MTLTexture> motion=image(dev,MTLPixelFormatRG16Float,NO,MTLTextureUsageShaderRead);
    id<MTLTexture> mask=image(dev,MTLPixelFormatR8Unorm,NO,MTLTextureUsageShaderWrite);
    id<MTLBuffer> b=[dev newBufferWithLength:W*H*4 options:MTLResourceStorageModeShared];
    assert(dev&&q&&b);
    float *d=b.contents;
    int errors=0;
    // Eight additional scenes cover both axes, signs and pixel/normalized flow.
    for(int mode=0;mode<modesCount+8;mode++)@autoreleasepool{
        int scene=mode-modesCount;
        const uint32_t h=scene<0?F*T:H;
        const float scale[2]={scene>=4?1280.f:1.f,scene>=4?-720.f:1.f};
        if(scene>=0)paintLayers(d,scene,scale);
        else for(int y=0;y<F*T;y++)for(int x=0;x<W;x++){
            int phase=x/T;
            int hit=inside(y/T,x%T-12-phase,y%T-12-(phase&3));
            d[y*W+x]=hit?.0013f:mode<2?0.f:.00022f;
            vectors[y][x][0]=mode==1?(hit?48:65504):mode==3&&!hit?-14:14;
            vectors[y][x][1]=mode==1&&!hit?65504:0;
        }
        [motion replaceRegion:MTLRegionMake2D(0,0,W,h) mipmapLevel:0 withBytes:vectors bytesPerRow:4*W];
        for(int on=0;on<2;on++){
            K k={W,h,scale[0],scale[1],2,8,.8f,1,on?.1f/56.f:0,on?.1f/28.f:0};
            id<MTLCommandBuffer> cb=[q commandBuffer];
            id<MTLBlitCommandEncoder> blit=[cb blitCommandEncoder];
            [blit copyFromBuffer:b sourceOffset:0 sourceBytesPerRow:W*4 sourceBytesPerImage:W*h*4 sourceSize:MTLSizeMake(W,h,1)
                toTexture:z destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0,0,0)];
            [blit endEncoding];
            id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
            [e setComputePipelineState:pipe];[e setBytes:&k length:sizeof k atIndex:0];
            [e setTexture:motion atIndex:0];[e setTexture:z atIndex:1];[e setTexture:mask atIndex:2];
            [e dispatchThreadgroups:MTLSizeMake(W/8,h/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
            [e endEncoding];[cb commit];[cb waitUntilCompleted];
            if(cb.status!=MTLCommandBufferStatusCompleted){NSLog(@"%@",cb.error);return 2;}
            [mask getBytes:values[on] bytesPerRow:W fromRegion:MTLRegionMake2D(0,0,W,h) mipmapLevel:0];
        }
        if(scene>=0){
            int result=checkLayers(scene);
            if(result==2)return 2;
            errors+=result;
            continue;
        }
        for(int shape=0;shape<F;shape++){
            int changed=0,raised=0,maxLoss=0,core=0,phaseCount=0,eligible=0;
            for(int i=0;i<8;i++){
                int count=0;
                for(int v=8;v<24;v++)for(int u=8;u<24;u++){
                    int x=i*T+u,y=shape*T+v,loss=values[0][y][x]-values[1][y][x];
                    int hit=inside(shape,u-12-i,v-12-(i&3));
                    eligible+=values[0][y][x]>=203;
                    raised+=loss < -1;
                    if(loss>1){changed++;count++;core+=hit;if(loss>maxLoss)maxLoss=loss;}
                }
                phaseCount+=count>0;
            }
            int bad=raised || (mode==3||shape<12 ? changed!=0 :
                    shape==13 ? changed<1500||maxLoss<60||phaseCount!=8 : changed<256);
            printf("%-11s %-10s reduced=%4d/%4d  on-core=%4d  worst=%3d/255  phases=%d/8  raised=%d%s\n",
                   modes[mode],forms[shape],changed,eligible,core,maxLoss,phaseCount,raised,bad?" CHECK":"");
            errors+=bad;
        }
    }
    printf("Distant foliage and lamp controls outside bounds %d\n",errors);
    return !!errors;
}}
OBJC
} >"$work/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror -framework Metal -framework Foundation "$work/test.m" -o "$work/test"
"$work/test"
