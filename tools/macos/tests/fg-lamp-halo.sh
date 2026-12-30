#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Synthetic 3D layers, independent image of the midpoint. No game data.
set -eu
umask 077
src=${1:-"$(dirname "$0")/../metal-bridge.sh"}
helper=${2:-"$(dirname "$0")/fg-motion.sh"}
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
    sed -n '/^static id<MTLTexture> texture(/,/^}/p; /^enum { DW = /,/^enum { GX = /p; /^static const float NEARP =/p; /^struct shot {/p; /^struct maker {/ ,/^\/\/ Mean difference to the picture/p' "$helper"
    cat <<'OBJC'
enum { SC_HALO, SC_OPAQUE, SC_SAME, SC_LIGHT, SC_OFF, SC_ON, SC_INTERRUPTED, SC_TEXTURE, SC_OVERLAP, SC_WALL, SC_WHITEBAR, SC_WARMBAR, SC_GRAIN, SC_WARMGRAIN, SC_FENCE, SC_WIRE };
struct Scene { float vx,vy,scale,depth; int kind; float speed; };
typedef struct Scene S;
static const char *names[]={"corona","opaque","same","light-only","off","on","interrupted","texture","overlap","wall","whitebar","warmbar","grain","warmgrain","fence","filament"};
// Four pairs of positions avoid a lucky sample phase. Positive y points down.
static const float xx[2][4]={{300.37f,748.07f,1123.68f,1627.18f},{355.19f,766.83f,1154.51f,1565.73f}};
static const float yy[2][4]={{143.12f,265.51f,197.77f,314.36f},{151.11f,394.23f,364.67f,225.39f}};
static const float *X=xx[0],*Y=yy[0];
static float power(S s, float t) {
    if(s.kind==SC_OFF)return .5f-t;
    if(s.kind==SC_ON)return .5f+t;
    if(s.kind==SC_WALL)return 0;
    return 1;
}
// The camera advances along +Z, with a measured side step and vertical motion.
// Optical axis 960,540. The same focal length and Z apply throughout.
static float project(S s,float x,float t,float z,int dy) {
    const float center = dy?540:960;
    return center + ((x-center)*z + (dy?s.vy:s.vx)*t)/(z-s.speed*t);
}
static uint32_t sample(S s,int i,float x,float y,float t) {
    const float u=x-project(s,X[i],t,s.depth,0),v=y-project(s,Y[i],t,s.depth,1);
    s.scale*=s.depth/(s.depth-s.speed*t);
    const float r=hypotf(u,v)/s.scale;
    const float b=x-project(s,X[i],t,96,0);
    const float a=y-project(s,Y[i],t,96,1);
    const int patterned=s.kind>=SC_WHITEBAR && s.kind<=SC_FENCE;
    const int bar=(s.kind==SC_TEXTURE || s.kind==SC_WALL || s.kind==SC_WHITEBAR || s.kind==SC_WARMBAR) && fabsf(b-12)<2;
    float color[3]={bar?112:13,bar?130:16,bar?156:23};
    const float lamp[3]={s.kind==SC_WHITEBAR||s.kind==SC_GRAIN||s.kind==SC_FENCE?219:248,219,s.kind==SC_WHITEBAR||s.kind==SC_GRAIN||s.kind==SC_FENCE?219:157};
    if(patterned){
        // Same-color background makes a color-only veto insufficient.
        const float signal=s.kind==SC_GRAIN||s.kind==SC_WARMGRAIN?16+7*sinf(.75f*b+.26f*a)+8*cosf(.4f*b-.27f*a):
            s.kind==SC_FENCE? (fabsf(remainderf(b-.25f*a,19))<1.4f?62:0):bar?96:0;
        for(int k=0;k<3;k++)color[k]=16+signal*(lamp[k]/219);
    }
    const float pole=fmaxf(0,fminf(1,1.5f*s.scale+.5f-fabsf(u)));
    if(s.kind!=SC_LIGHT && v>0) for(int k=0;k<3;k++)color[k]=color[k]*(1-pole)+pole*(9+3*k);
    float turn=power(s,t);
    const float core=fminf(1,fmaxf(0,(3.1f-r)*s.scale+.5f));
    float aura=(s.kind==SC_OPAQUE?0:turn)*expf(-.5f*r*r/(9*9));
    for(int k=0;k<3;k++){
        if(s.kind!=SC_LIGHT)color[k] = color[k]*(1-core) + core*(15+5*k+turn*(lamp[k]-(15+5*k)));
        color[k]=color[k]+aura*(lamp[k]-color[k])*(s.kind==SC_LIGHT?1:.356f);
    }
    if(s.kind==SC_INTERRUPTED && fabsf(x-project(s,X[i]-14,t,s.depth*.65f,0))<4)for(int k=0;k<3;k++)color[k]=24;
    if(s.kind==SC_WIRE && fabsf(y-project(s,Y[i]-6,t,s.depth*.65f,1))<.95f)
        for(int k=0;k<3;k++)color[k]=18;
    if(s.kind==SC_OVERLAP && fabsf(u-14)<2.5f*s.scale && fabsf(v)<3*s.scale)
        for(int k=0;k<3;k++)color[k]=(k==2?245:126);
    return 0xff000000u| (uint32_t)roundf(color[0]) | ((uint32_t)roundf(color[1])<<8) | ((uint32_t)roundf(color[2])<<16);
}
static uint32_t *picture(S s,float t) {
    uint32_t *rgb=malloc(4*OW*OH); assert(rgb);
    for(int i=0;i<OW*OH;i++)rgb[i]=0xff17100du;
    for(int i=0;i<4;i++)for(int y=32;y<480;y++)
        for(int x=(int)X[i]-162;x<(int)X[i]+162;x++)
            rgb[y*OW+x]=sample(s,i,x+.5f,y+.5f,t);
    return rgb;
}
static struct shot snap(id<MTLDevice> dev,S s,float t) {
    float *d=malloc(4*DW*DH), *m=malloc(8*DW*DH);
    assert(d&&m);
    for(int y=0;y<DH;y++)for(int x=0;x<DW;x++) {
        const float px=(x+.5f)*OW/DW, py=(y+.5f)*OH/DH;
        float z=s.kind==SC_SAME?s.depth:96;
        for(int i=0;i<4;i++){
            const float u=px-project(s,X[i],t,s.depth,0),v=py-project(s,Y[i],t,s.depth,1);
            const float extent=s.scale*s.depth/(s.depth-s.speed*t);
            if(py<32 || py>=480 || fabsf(u)>145)continue;
            if(s.kind!=SC_LIGHT && (u*u+v*v<3.1f*3.1f*extent*extent || (v>0 && fabsf(u)<1.5f*extent) ||
                (s.kind==SC_OVERLAP && fabsf(u-14)<2.5f*extent && fabsf(v)<3*extent))) {z=s.depth;}
            if(s.kind==SC_WIRE && fabsf(py-project(s,Y[i]-6,t,s.depth*.65f,1))<.95f){z=s.depth*.65f;}
            if(s.kind==SC_INTERRUPTED && fabsf(px-project(s,X[i]-14,t,s.depth*.65f,0))<4){z=s.depth*.65f;}
        }
        int j=y*DW+x;
        z -= s.speed*t;
        d[j]=NEARP*(FARP-z)/(z*(FARP-NEARP));
        m[2*j]=((960-px)*s.speed-s.vx)/(z+s.speed)*DW/OW;
        m[2*j+1]=((540-py)*s.speed-s.vy)/(z+s.speed)*DH/OH;
    }
    uint32_t *p=picture(s,t);
    struct shot a={texture(dev,OW,OH,MTLPixelFormatRGBA8Unorm,p,4),texture(dev,DW,DH,MTLPixelFormatR32Float,d,4),texture(dev,DW,DH,MTLPixelFormatRG32Float,m,8)};
    free(p);free(d);free(m);
    return a;
}
// Inspect only the synthetic test buffer. Give every tile a plausible
// anchor before a negative case, so missing prep clears are observable
// even when a second rejection would hide the stale color.
enum { TILE_BYTES = GX * GY * 8 * 4 };
static id<MTLBuffer> staging;
static int anchors(struct maker *m,int poison){
    @autoreleasepool{
        uint32_t *v=staging.contents;
        if(poison) {
            memset(v,0,TILE_BYTES);
            for(int i=0;i<GX*GY;i++)v[i*8+3]=(800u<<21)|(96u<<11)|200u;
        }
        id<MTLCommandBuffer> cb=[m->queue commandBuffer];
        id<MTLBlitCommandEncoder> enc=[cb blitCommandEncoder];
        NSUInteger off=(KEYW+ROADW)*4;
        assert(m->keys.length>=off+TILE_BYTES);
        if(poison)[enc copyFromBuffer:staging sourceOffset:0 toBuffer:m->keys destinationOffset:off size:TILE_BYTES];
        else [enc copyFromBuffer:m->keys sourceOffset:off toBuffer:staging destinationOffset:0 size:TILE_BYTES];
        [enc endEncoding];[cb commit];[cb waitUntilCompleted];
        assert(cb.status==MTLCommandBufferStatusCompleted);
        int count=0;
        for(int i=0;i<GX*GY;i++)count+=v[i*8+3]!=0;
        return count;
    }
}
static void clearRoad(struct maker *m){
    for(int i=0;i<2;i++){
        memset(m->held[i].contents,0,4);
        m->prior[i]=nil;m->latest[i]=nil;
    }
}
enum Goal { CHANGE, IDENTICAL, CLEAN, RESET, FOLLOW };
static int component(uint32_t v,int k){return (v>>(8*k))&255;}
static int compare(struct maker *on,struct maker *off,S s,float time,struct shot a,struct shot b,enum Goal goal){
    uint32_t flags=goal==RESET?1537:513;
    uint32_t *got=(uint32_t *)make(on,a,b,flags);
    uint32_t *old=(uint32_t *)make(off,a,b,flags);
    if(!got||!old){free(got);free(old);return 1;}
    uint32_t *truth=picture(s,time);
    int changed=0,alpha=0,where=0,newbad[3]={0},saved[3]={0},worst[3]={0};
    long long cost[3]={0};
    for(int j=0;j<OW*OH;j++)if(got[j]!=old[j]){
        changed++;
        alpha+=component(got[j],3)!=component(old[j],3);
        where+=j>=OW*OH/2;
        for(int k=0;k<3;k++){
            int target=component(truth[j],k);
            int before=abs(component(old[j],k)-target),after=abs(component(got[j],k)-target);
            if(after-before>worst[k])worst[k]=after-before;
            cost[k]+=after-before;
            saved[k]+=before>24&&after<=24;
            newbad[k]+=before<=24&&after>24;
        }
    }
    int marked=anchors(on,0),fail=alpha||where;
    if(goal==CLEAN||goal==IDENTICAL||goal==RESET)fail|=changed!=0;
    if(goal==CLEAN)fail|=marked!=0;
    if(goal==CHANGE)fail|=marked==0||changed<100||saved[1]<50;
    for(int k=0;k<3;k++)fail|=newbad[k]>0||worst[k]>5||cost[k]>0;
    printf("%-11s t%+.1f x%+.0f z%+.2f marked %d pixels %d, saved RGB %d/%d/%d new %d/%d/%d worst %d/%d/%d sum %lld/%lld/%lld%s\n",
            names[s.kind],time,s.vx,s.speed,marked,changed,saved[0],saved[1],saved[2],
            newbad[0],newbad[1],newbad[2],worst[0],worst[1],worst[2],cost[0],cost[1],cost[2],fail?" FAIL":"");
    free(got);free(old);free(truth);return fail;
}
static int one(struct maker *on,struct maker *off,S scene,enum Goal goal){
    @autoreleasepool {
        clearRoad(on);clearRoad(off);
        struct shot a=snap(on->dev,scene,-.5f),b=snap(on->dev,scene,.5f);
        return compare(on,off,scene,0,a,b,goal);
    }
}
static int sequence(struct maker *on,struct maker *off){
    // Five consecutive equal-time pairs, sharing the actual endpoint
    // object and the road history rather than remaking two stills.
    S scene={528,0,1,22,SC_HALO,0};
    clearRoad(on);clearRoad(off);
    struct shot a=snap(on->dev,scene,-2.5f);
    int fail=0;
    for(int t=-2;t<=2;t++) @autoreleasepool {
        struct shot b=snap(on->dev,scene,t+.5f);
        fail+=compare(on,off,scene,t,a,b,CHANGE);
        a=b;
    }
    // The same buffer next sees a reset, followed by no candidate.
    fail+=one(on,off,scene,RESET);
    scene.kind=SC_OPAQUE;
    fail+=one(on,off,scene,CLEAN);
    anchors(on,1);
    scene.kind=SC_SAME;
    fail+=one(on,off,scene,CLEAN);
    return fail;
}
int main(void){@autoreleasepool{
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> q=[dev newCommandQueue];
    staging=[dev newBufferWithLength:TILE_BYTES options:MTLResourceStorageModeShared];
    assert(dev&&q&&staging);
    struct maker on={0},off={0};
    if(!ready(&on,dev,q,YES))return 2;
    const char *source=MVFG_SOURCE;
    NSString *control=[@"#define CORONA_FG 0\n" stringByAppendingString:[NSString stringWithUTF8String:source]];
    MVFG_SOURCE=control.UTF8String;
    if(!ready(&off,dev,q,YES))return 2;
    MVFG_SOURCE=source;
    int fail=sequence(&on,&off);
    const S positive[]={
        {528,0,1,22,SC_HALO,0},{792,0,1,22,SC_HALO,0},{-1144,0,1,22,SC_HALO,0},
        {0,0,1,22,SC_HALO,.6f},{0,0,1,22,SC_HALO,1.2f},
        {325,52,1.2f,24,SC_HALO,1.2f},{-640,35,1.2f,24,SC_HALO,-.7f}};
    for(unsigned j=0;j<sizeof(positive)/sizeof(*positive);j++)fail+=one(&on,&off,positive[j],CHANGE);
    const int negative[]={SC_OPAQUE,SC_SAME,SC_LIGHT,SC_OFF,SC_ON,SC_WALL};
    for(unsigned j=0;j<sizeof(negative)/sizeof(*negative);j++){
        S s={792,0,1,22,negative[j],0};
        fail+=one(&on,&off,s,CLEAN);
    }
    S still={0,0,1,22,SC_HALO,0};
    fail+=one(&on,&off,still,CLEAN);
    // Real parallax with matched-hue bars, textured walls, occluders
    // and an approach that almost cancels lateral motion for one lamp.
    X=xx[1];Y=yy[1];
    const S stress[]={{650,250,.83f,25,SC_HALO,.8f},{-370,8,1.24f,24,SC_HALO,1.9f},
                      {-485,-365,1.1f,18,SC_HALO,-2.5f},{503,379,1,22,SC_HALO,2.6f}};
    for(unsigned j=0;j<sizeof(stress)/sizeof(*stress);j++){
        S s=stress[j];
        fail+=one(&on,&off,s,j?FOLLOW:CHANGE);
        for(int k=SC_WHITEBAR;k<=SC_FENCE;k++){s.kind=k;fail+=one(&on,&off,s,IDENTICAL);}
        s.kind=SC_WIRE;fail+=one(&on,&off,s,FOLLOW);
        s.kind=SC_INTERRUPTED;fail+=one(&on,&off,s,FOLLOW);
    }
    printf("Generated halo failures %d\n",fail);
    return fail?1:0;
}}
OBJC
} | xcrun clang -fobjc-arc -Wall -Werror -O2 -framework Foundation -framework Metal -x objective-c - -o "$tmp/out"
"$tmp/out"
