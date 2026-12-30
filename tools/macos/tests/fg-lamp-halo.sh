#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Synthetic 3D layers, independent image of the midpoint. No game data.
# Optional arguments are the bridge, fg-motion.sh, and a pre-fix bridge
# with the same motion ABI for the invalid-depth sensitivity check.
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
    if [ -n "${3:-}" ]; then
        printf '%s\n' '#define MVFG_SOURCE BEFORE_DEPTH'
        sed -n '/^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$3"
        printf '%s\n' '#undef MVFG_SOURCE'
    else
        printf '%s\n' 'static const char *BEFORE_DEPTH;'
    fi
    sed -n '/^static id<MTLTexture> texture(/,/^}/p; /^enum { DW = /,/^enum { GX = /p; /^static const float NEARP =/p; /^struct shot {/p; /^struct maker {/ ,/^\/\/ Mean difference to the picture/p' "$helper"
    cat <<'OBJC'
enum { SC_HALO, SC_OPAQUE, SC_SAME, SC_LIGHT, SC_OFF, SC_ON, SC_INTERRUPTED, SC_TEXTURE, SC_OVERLAP, SC_WALL, SC_WHITEBAR, SC_WARMBAR, SC_GRAIN, SC_WARMGRAIN, SC_FENCE, SC_WIRE, SC_PAIR };
struct Scene { float vx,vy,scale,depth; int kind; float speed; };
typedef struct Scene S;
static const char *names[]={"corona","opaque","same","light-only","off","on","interrupted","texture","overlap","wall","whitebar","warmbar","grain","warmgrain","fence","filament","pair"};
// Four pairs of positions avoid a lucky sample phase. Positive y points down.
static const float xx[2][4]={{300.37f,748.07f,1123.68f,1627.18f},{355.19f,766.83f,1154.51f,1565.73f}};
static const float yy[2][4]={{143.12f,265.51f,197.77f,314.36f},{151.11f,394.23f,364.67f,225.39f}};
static const float *X=xx[0],*Y=yy[0];
static float radius = 3.1f;
// A marking on the distant wall can share the bulb's color. Distances
// are measured along its unit normal in output pixels.
static struct { float nx, ny, offset, halfwidth, rise; } stripe={1,0,12,2,96};
static int grid;
static float stripeGap(float x,float y){
    if(grid){
        // A 24 m source moves (48,20) pixels and a 96 m facade
        // moves (12,5). Orient a 39-pixel cell along the difference.
        const float u=(12*x+5*y)/13, v=(12*y-5*x)/13;
        const float a=fabsf(remainderf(u,39)), b=fabsf(remainderf(v-19.5f,39));
        if(grid==1)return fminf(a,b)-3.1f; // joined bars
        if(grid==2)return fmaxf(a,b)-3.1f; // isolated intersections
        // Cross the diagonal of a smaller cell in exactly one step.
        return .70710678f*fmaxf(fabsf(remainderf(u+v,39)),fabsf(remainderf(v-u,39)))-2.7f;
    }
    return fabsf(stripe.nx*x+stripe.ny*y-stripe.offset)-stripe.halfwidth;
}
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
    const int bar=(s.kind==SC_TEXTURE || s.kind==SC_WALL || s.kind==SC_WHITEBAR || s.kind==SC_WARMBAR) && stripeGap(b,a)<0;
    float color[3]={bar?112:13,bar?130:16,bar?156:23};
    const float lamp[3]={s.kind==SC_WHITEBAR||s.kind==SC_GRAIN||s.kind==SC_FENCE?219:248,219,s.kind==SC_WHITEBAR||s.kind==SC_GRAIN||s.kind==SC_FENCE?219:157};
    if(patterned){
        // Same-color background makes a color-only veto insufficient.
        const float signal=s.kind==SC_GRAIN||s.kind==SC_WARMGRAIN?16+7*sinf(.75f*b+.26f*a)+8*cosf(.4f*b-.27f*a):
            s.kind==SC_FENCE? (fabsf(remainderf(b-.25f*a,19))<1.4f?62:0):bar?stripe.rise:0;
        for(int k=0;k<3;k++)color[k]=16+signal*(lamp[k]/219);
    }
    const float pole=fmaxf(0,fminf(1,1.5f*s.scale+.5f-fabsf(u)));
    if(s.kind!=SC_LIGHT && v>0) for(int k=0;k<3;k++)color[k]=color[k]*(1-pole)+pole*(9+3*k);
    float turn=power(s,t);
    if(s.kind==SC_PAIR && !(i&1))turn*=.90f;
    const float core=fminf(1,fmaxf(0,(radius-r)*s.scale+.5f));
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
    for(int i=0;i<4;i++){
        int left=(int)X[i]-162;
        // Keep the closer emitter where the two drawing regions overlap.
        if(s.kind==SC_PAIR && (i&1))
            left=(int)ceilf(project(s,.5f*(X[i-1]+X[i]),t,s.depth,0)-.5f);
        for(int y=32;y<480;y++)for(int x=left;x<(int)X[i]+162;x++)
            rgb[y*OW+x]=sample(s,i,x+.5f,y+.5f,t);
    }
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
            if(s.kind!=SC_LIGHT && (u*u+v*v<radius*radius*extent*extent || (v>0 && fabsf(u)<1.5f*extent) ||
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
    if(grid==4 && t>0){
        // The last horizontal depth probe may carry a stale zero
        // motion even when its surface and brightness look plausible.
        for(int i=0;i<4;i++){
            int x=(int)(project(s,X[i],t,s.depth,0)*DW/OW)+5;
            int y=(int)(project(s,Y[i],t,s.depth,1)*DH/OH);
            m[2*(y*DW+x)]=m[2*(y*DW+x)+1]=0;
        }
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
enum Goal { CHANGE, IDENTICAL, CLEAN, RESET, FOLLOW, MARKING, BARE };
static int component(uint32_t v,int k){return (v>>(8*k))&255;}
static int compare(struct maker *on,struct maker *off,S s,float time,struct shot a,struct shot b,enum Goal goal){
    uint32_t flags=goal==RESET?1537:513;
    uint32_t *got=(uint32_t *)make(on,a,b,flags);
    uint32_t *old=(uint32_t *)make(off,a,b,flags);
    if(!got||!old){free(got);free(old);return 1;}
    uint32_t *truth=picture(s,time);
    int changed=0,alpha=0,where=0,newbad[3]={0},saved[3]={0},worst[3]={0};
    long long cost[3]={0},edgeCost=0;
    int touched=0,edgeWorst=0;
    for(int j=0;j<OW*OH;j++)if(got[j]!=old[j]){
        changed++;
        alpha+=component(got[j],3)!=component(old[j],3);
        where+=j>=OW*OH/2;
        int nearEdge=0;
        if(goal==MARKING)for(int i=0;i<4;i++){
            float dx=j%OW+.5f-X[i],dy=j/OW+.5f-Y[i];
            if(fabsf(dx)>=162 || fabsf(dy)>=110)continue;
            float gap=stripeGap(dx,dy);
            touched+=gap<0;
            nearEdge=gap<=1.5f;
            break;
        }
        for(int k=0;k<3;k++){
            int target=component(truth[j],k);
            int before=abs(component(old[j],k)-target),after=abs(component(got[j],k)-target);
            if(nearEdge){
                if(after-before>edgeWorst)edgeWorst=after-before;
                edgeCost+=after-before;
            }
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
    if(goal==BARE)fail|=!marked||!changed||!saved[1]||cost[0]+cost[1]+cost[2]>=0;
    if(goal==MARKING)fail|=touched||edgeWorst>2||edgeCost>0;
    for(int k=0;k<3;k++)fail|=newbad[k]>0||worst[k]>5||cost[k]>0;
    printf("%-11s t%+.1f x%+.0f z%+.2f marked %d pixels %d, saved RGB %d/%d/%d new %d/%d/%d worst %d/%d/%d sum %lld/%lld/%lld%s\n",
            names[s.kind],time,s.vx,s.speed,marked,changed,saved[0],saved[1],saved[2],
            newbad[0],newbad[1],newbad[2],worst[0],worst[1],worst[2],cost[0],cost[1],cost[2],fail?" FAIL":"");
    if(goal==MARKING&&fail)
        printf("  edge vy %.1f normal %.3f,%.3f offset %.2f width %.2f rise %.1f touched %d worst %d net %lld\n",
               s.vy,stripe.nx,stripe.ny,stripe.offset,2*stripe.halfwidth,stripe.rise,touched,edgeWorst,edgeCost);
    free(got);free(old);free(truth);return fail;
}
static int one(struct maker *on,struct maker *off,S scene,enum Goal goal){
    @autoreleasepool {
        clearRoad(on);clearRoad(off);
        struct shot a=snap(on->dev,scene,-.5f),b=snap(on->dev,scene,.5f);
        return compare(on,off,scene,0,a,b,goal);
    }
}
// Run each motion on a clean wall first. A disabled filter cannot pass
// by ignoring every marking. Then vary both width and intensity, and
// rotate the marking to cross different parts of the projected glow.
static int stripeChecks(struct maker *on,struct maker *off){
    const S moves[]={
        {-426,8,1.24f,24,SC_HALO,1.9f},{-370,8,1.24f,24,SC_HALO,1.9f},{-314,8,1.24f,24,SC_HALO,1.9f},
        {528,0,1,22,SC_HALO,0},{792,0,1,22,SC_HALO,0},{-1144,0,1,22,SC_HALO,0},
        {0,528,1,22,SC_HALO,0},{684,264,1,22,SC_HALO,0}};
    const float normals[][2]={{0,1},{.70710678f,.70710678f},{.70710678f,-.70710678f},{-.70710678f,-.70710678f}};
    X=xx[1];Y=yy[1];
    int fails=0,checked=0,positive=0;
    for(unsigned i=0;i<sizeof(moves)/sizeof(*moves);++i){
        S s=moves[i];
        fails+=one(on,off,s,BARE);
        ++positive;
        s.kind=SC_WARMBAR;
        for(int j=0;j<3;++j){
            stripe.offset=8.25f+3.75f*j;
            stripe.nx=1;stripe.ny=0;
            for(int k=0;k<3;++k){
                stripe.halfwidth=k?.66f:2.f;
                stripe.rise=k==0?96.f:k==1?48.f:20.f;
                fails+=one(on,off,s,MARKING);
                ++checked;
            }
            if(i==1 || i==2 || i==3){
                stripe.halfwidth=.66f;
                stripe.rise=48.f;
                for(unsigned k=0;k<sizeof(normals)/sizeof(*normals);++k){
                    stripe.nx=normals[k][0];stripe.ny=normals[k][1];
                    fails+=one(on,off,s,MARKING);
                    ++checked;
                }
            }
        }
    }
    printf("Lamp wall controls %d markings %d failed %d\n",positive,checked,fails);
    return fails+(positive!=8||checked!=108);
}
// Exercise registration directly so invalid depth reaches only mvfg_cut.
// Mark both halves as depth edges. No rejected tile can mask a bad test.
static int depthMarkers(struct maker *m,id<MTLBuffer> buffer,struct shot a,struct shot b){
    struct fg_k k={.rsz={DW,DH},.rsz_a={DW,DH},.osz={OW,OH},.vscale={1,1},.vscale_a={1,1},
                   .t=.5f,.flags=513,.nearp=NEARP,.farp=FARP};
    uint32_t *key=buffer.contents,*tile=key+KEYW+ROADW;
    const size_t cut=2u*DW*DH; // CUT_AT for STABLE_FG=1, before both A banks
    memset(key+cut,0,4*sizeof *key);
    memset(tile,0,TILE_BYTES);
    for(int i=0;i<GX*GY;i++)tile[8*i]=tile[8*i+1]=1;
    id<MTLCommandBuffer> cb=[m->queue commandBuffer];
    id<MTLComputeCommandEncoder> enc=[cb computeCommandEncoder];
    [enc setComputePipelineState:m->pipe[6]];
    [enc setBytes:&k length:sizeof k atIndex:0];[enc setBuffer:buffer offset:0 atIndex:1];
    [enc setTexture:a.picture atIndex:0];[enc setTexture:b.picture atIndex:1];
    [enc setTexture:b.depth atIndex:2];[enc setTexture:b.move atIndex:3];[enc setTexture:a.depth atIndex:4];
    [enc dispatchThreadgroups:MTLSizeMake(TX,TY,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
    [enc endEncoding];[cb commit];[cb waitUntilCompleted];
    if(cb.status!=MTLCommandBufferStatusCompleted){NSLog(@"depth marker failure %@",cb.error);exit(2);}
    if(key[cut]!=GX*GY){fprintf(stderr,"cut votes %u expected %u\n",key[cut],GX*GY);exit(2);}
    int marked=0;
    for(int i=0;i<GX*GY;i++){
        assert(tile[8*i] && tile[8*i+1] && !tile[8*i+2]);
        for(int j=4;j<8;j++)assert(!tile[8*i+j]);
        marked+=tile[8*i+3]!=0;
    }
    return marked;
}
// A and B each receive a sentinel in turn. Exercise the emitter and the
// farther layer independently. The two clear-depth encodings must still
// produce anchors, including when only one endpoint is clear.
static int depthCases(struct maker *on,struct maker *before){
    const S s={528,0,1,22,SC_HALO,0};
    struct shot goodA=snap(on->dev,s,-.5f),goodB=snap(on->dev,s,.5f);
    id<MTLBuffer> buffer=[on->dev newBufferWithLength:(KEYW+ROADW)*4+TILE_BYTES options:MTLResourceStorageModeShared];
    uint32_t *pixels=malloc(4*DW*DH);
    assert(buffer&&pixels);
    const uint32_t tests[]={0,0x80000000u,0xbf800000u,0x7fc12345u,0xffc12345u,0x7f800000u,0xff800000u,0x3f800001u};
    int failed=0,blind=0,cases=0;
    const int good=depthMarkers(on,buffer,goodA,goodB);
    if(!good || (before&&depthMarkers(before,buffer,goodA,goodB)!=good))failed++;
    for(int side=0;side<2;side++)for(int core=0;core<2;core++)
        for(int j=0;j<(int)(sizeof tests/sizeof *tests);j++)@autoreleasepool{
            struct shot a=goodA,b=goodB;
            struct shot *edit=side?&b:&a;
            [edit->depth getBytes:pixels bytesPerRow:4*DW fromRegion:MTLRegionMake2D(0,0,DW,DH) mipmapLevel:0];
            int changed=0;
            for(int i=0;i<DW*DH;i++){
                float z;
                memcpy(&z,pixels+i,4);
                if((z>.002f)==core){pixels[i]=tests[j];changed++;}
            }
            assert(changed>0&&changed<DW*DH);
            edit->depth=texture(on->dev,DW,DH,MTLPixelFormatR32Float,pixels,4);
            int now=depthMarkers(on,buffer,a,b);
            int old=before?depthMarkers(before,buffer,a,b):-1;
            const int clear=!core&&j<2;
            int bad=clear?(!now||(before&&now!=old)):now!=0;
            if(before&&!core&&j==2&&!old)blind++;
            if(bad||before)printf("depth %c %s=%08x anchors %d -> %d%s\n",
                                  'A'+side,core?"core":"background",tests[j],old,now,bad?" FAIL":"");
            failed+=bad;cases++;
        }
    free(pixels);
    printf("halo depth pairs=%d regular=%d failures=%d blind_negative_controls=%d\n",cases,good,failed,blind);
    return failed+blind;
}
// Compile the actual per-pixel depth clause on its own. Replace only
// the two depth reads so NaNs never enter unrelated camera arithmetic.
static int depthResolve(id<MTLDevice> dev,id<MTLCommandQueue> queue,const char *src,BOOL primary){
    const char *start="dot(delta,delta)>6.25f && ";
    const char *p=strstr(src,start);
    assert(p&&!strstr(p+1,start));p+=strlen(start);
    const char *end=strstr(p,") {\n");
    const char *h=strstr(src,"static inline bool corona_depth(");
    const char *note=strstr(src,"static inline void corona_note(");
    assert(end&&note&&(!h||h<note));
    NSMutableString *msl=[NSMutableString stringWithString:@"#include <metal_stdlib>\nusing namespace metal;\n"];
    if(h)[msl appendString:[[NSString alloc]initWithBytes:h length:note-h encoding:NSUTF8StringEncoding]];
    [msl appendString:@"#define rzA(q) av\n#define rzB(q) bv\n"
        "kernel void check_depth(device const uint4* raw [[buffer(0)]],device uint* ok [[buffer(1)]],"
        " uint i [[thread_position_in_grid]]){\n"
        " float4 v=as_type<float4>(raw[i]); float z=.5f,av=v.x,bv=v.y;\n"
        " ok[i]=uint("];
    [msl appendString:[[NSString alloc]initWithBytes:p length:end-p encoding:NSUTF8StringEncoding]];
    [msl appendString:@"); }\n"];
    NSError *error=nil;
    id<MTLLibrary> lib=[dev newLibraryWithSource:msl options:nil error:&error];
    id<MTLComputePipelineState> pipe=lib?[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"check_depth"] error:&error]:nil;
    if(!pipe){NSLog(@"%@",error);return 1;}
    const uint32_t values[]={0u,0x80000000u,0x3e000000u,0xbf800000u,0x7fc12345u,0xffc12345u,
                             0x7f800000u,0xff800000u,0x3f800001u,0x3f000000u,0x3f800000u};
    enum {Count=sizeof values/sizeof *values,N=Count*3};
    uint32_t raw[N][4];
    for(int i=0;i<N;i++){
        for(int j=0;j<4;j++)raw[i][j]=0x3e000000u;
        raw[i][i/Count]=values[i%Count];
    }
    id<MTLBuffer> in=[dev newBufferWithBytes:raw length:sizeof raw options:MTLResourceStorageModeShared];
    id<MTLBuffer> out=[dev newBufferWithLength:N*4 options:MTLResourceStorageModeShared];
    assert(in&&out);memset(out.contents,0xa5,N*4);
    id<MTLCommandBuffer> cb=[queue commandBuffer];
    id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
    [c setComputePipelineState:pipe];
    [c setBuffer:in offset:0 atIndex:0];[c setBuffer:out offset:0 atIndex:1];
    [c dispatchThreadgroups:MTLSizeMake(N,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];
    [c endEncoding];[cb commit];[cb waitUntilCompleted];
    assert(cb.status==MTLCommandBufferStatusCompleted);
    const uint32_t *got=out.contents;
    int extra=0,miss=0;
    for(int i=0;i<N;i++){
        assert(got[i]<=1u);
        if(i%Count<3)miss+=!got[i];
        else extra+=got[i];
    }
    printf("halo resolve %s n=%d false_accepts=%d false_rejects=%d\n",primary?"current":"baseline",N,extra,miss);
    return miss||(primary&&extra);
}
// Keep the broad optical falloff and motion fixed and shrink only the
// emitter. Its depth occupies a single render pixel. The B center moves
// by eight render pixels from the midpoint, so each four-lamp picture
// covers all four parities at a different location in an 8x8 tile.
// Check the real prep and cut passes, not the synthetic full-edge mask.
static int lampPhases(struct maker *on,struct maker *off){
    const float *savedX=X,*savedY=Y;
    const float savedRadius=radius;
    float x[4],y[4];
    X=x;Y=y;radius=.90f;
    int found=0,failed=0;
    for(int p=0;p<16;++p){
        int qx[4],qy[4];
        for(int i=0;i<4;++i){
            qx[i]=208+280*i+2*(p%4)+(i&1);
            qy[i]=96+48*i+2*(p/4)+(i>>1);
            x[i]=(qx[i]+.5f)*1.5f-12.f;
            y[i]=(qy[i]+.5f)*1.5f;
        }
        S s={528,0,1,22,SC_HALO,0};
        failed+=one(on,off,s,BARE);
        const uint32_t *tile=staging.contents;
        for(int i=0;i<4;++i){
            uint32_t code=tile[8*((qy[i]/8)*GX+qx[i]/8)+3];
            uint32_t expected=((uint32_t)qy[i]<<11)|(uint32_t)qx[i];
            found+=(code&0x1fffffu)==expected;
        }
        if(p%5==0){
            const int negative[]={SC_OPAQUE,SC_OFF,SC_ON,SC_SAME,SC_LIGHT};
            for(unsigned i=0;i<sizeof negative/sizeof *negative;++i){
                s.kind=negative[i];
                failed+=one(on,off,s,CLEAN);
            }
        }
    }
    // Each pair has a dimmer ordinary anchor (odd/odd) and a
    // brighter off-grid one. Require the first in a shared tile
    // and the second in its own tile, independent of arrival order.
    const int px[]={209,248,777,816},py[]={97,97,223,223};
    for(int i=0;i<4;i++){
        x[i]=(px[i]+.5f)*1.5f-12;
        y[i]=(py[i]+.5f)*1.5f;
    }
    failed+=one(on,off,(S){528,0,1,22,SC_PAIR,0},BARE);
    const uint32_t *tile=staging.contents;
    for(int i=0;i<4;i++){
        const int check=px[i]+((i&1)?0:12);
        const uint32_t code=tile[8*((py[i]/8)*GX+check/8)+3];
        failed+=(code&0x1fffffu)!=(((uint32_t)py[i]<<11)|(uint32_t)px[i]);
    }
    // A periodic surface can match both endpoint images and all four
    // quarter turns while its true midpoint differs. All four emitters
    // miss the ordinary scan. First prove the plain wall is corrected.
    for(int i=0;i<4;i++){
        x[i]=(208+282*i+(i==1)+.5f)*1.5f-24;
        y[i]=(96+50*i+(i>>1)+.5f)*1.5f-10;
    }
    S facade={1152,480,1,24,SC_HALO,0};
    failed+=one(on,off,facade,BARE);
    const float rise=stripe.rise;
    stripe.rise=35;
    facade.kind=SC_WHITEBAR;
    for(grid=1;grid<=4;grid++)failed+=one(on,off,facade,CLEAN);
    grid=0;
    stripe.rise=rise;
    X=savedX;Y=savedY;radius=savedRadius;
    printf("Small lamp positions %d/64, image failures %d\n",found,failed);
    return failed+(found!=64);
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
    struct maker before={0};
    if(BEFORE_DEPTH){
        MVFG_SOURCE=BEFORE_DEPTH;
        if(!ready(&before,dev,q,YES))return 2;
        MVFG_SOURCE=source;
    }
    int fail=depthCases(&on,BEFORE_DEPTH?&before:NULL);
    if(BEFORE_DEPTH)fail+=depthResolve(dev,q,BEFORE_DEPTH,NO);
    fail+=depthResolve(dev,q,source,YES);
    fail+=lampPhases(&on,&off);
    fail+=sequence(&on,&off);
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
    fail+=stripeChecks(&on,&off);
    printf("Generated halo failures %d\n",fail);
    return fail?1:0;
}}
OBJC
} | xcrun clang -fobjc-arc -Wall -Werror -O2 -framework Foundation -framework Metal -x objective-c - -o "$tmp/out"
"$tmp/out"
