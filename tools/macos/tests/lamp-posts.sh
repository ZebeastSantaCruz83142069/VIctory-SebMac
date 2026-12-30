#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Off-center posts and gaps against a lit or dark wall. The fixture
# isolates probe coverage by supplying an analytic light at the actual
# probe depth. The shading pass and optional full gather are production.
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
#include <stdlib.h>
#include <string.h>
OBJC
    sed -n '/^#define PACK_RGB9E5 /,/^$/p; /^static const char \*AMBIENT_SOURCE =/,/^    ".*";$/p' "$src"
    cat <<'OBJC'
enum { N=160*90, C=64*36, F=2*C+1, COUNT_AT=8*C+4, W=1280,H=720 };
typedef struct {
    float level, strength, radius, near_z, tan_y, follow, most;
    uint32_t width, height, flat;
    float air;
    uint32_t slices;
    float jump, fresh, dt, held, mean_part, turn, least_part, most_part;
    float sky_gain, sky_least, sky_power, floor_r, floor_g, floor_b;
    uint32_t sky_width, sky_height;
    float reflect_least;
} Settings;
static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLComputePipelineState> selectPoints[2], raiseLight[2], gather[2];
static id<MTLBuffer> cells, points, zbuf, loc;
static id<MTLTexture> depth, light;
static Settings s={.level=1,.strength=1,.radius=.6f,.near_z=.1f,.tan_y=.45f,.width=W,.height=H,
                   .mean_part=.2f,.turn=1.2f,.least_part=.2f,.most_part=2.5f};
static const char *probe =
    "kernel void fixture(device uint2 *texel [[buffer(0)]], device float4 *points [[buffer(1)]],\n"
    "                     constant AmbientSet &s [[buffer(2)]], device float *cache [[buffer(3)]],\n"
    "                     texture2d<float, access::read> depth [[texture(1)]], uint2 at [[thread_position_in_grid]]) {\n"
    "    if (at.x >= PX || at.y >= PY) return;\n"
    "    uint id = at.y*PX + at.x;\n"
    "    int2 q = point_texel(depth, at, float2(s.width,s.height));\n"
    "    float z = seen(depth, q, float2(s.width,s.height), s.near_z, s.tan_y).z;\n"
    "    texel[id] = uint2(q); cache[id] = z;\n"
    "    bool bright = (z < 10.0f) != (s.slices == 0u);\n"
    "    float3 c = bright ? float3(1.8f,1.5f,1.1f) : float3(.1f,.13f,.18f);\n"
    "    for (uint i=0; i<3; i++) points[3*id+i]=float4(0,0,0,c[i]);\n"
    "}\n";
static id<MTLComputePipelineState> kernel(id<MTLLibrary> lib,NSString *name) {
    NSError *e=nil;
    id<MTLComputePipelineState> ps=[device newComputePipelineStateWithFunction:[lib newFunctionWithName:name] error:&e];
    if (!ps) { NSLog(@"%@ %@",name,e); exit(2); }
    return ps;
}
static id<MTLTexture> target(MTLPixelFormat fmt,int w,int h,int writable) {
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt width:w height:h mipmapped:NO];
    d.usage=MTLTextureUsageShaderRead | (writable ? MTLTextureUsageShaderWrite : 0);
    d.storageMode=MTLStorageModeShared;
    id<MTLTexture> image=[device newTextureWithDescriptor:d]; assert(image);
    return image;
}
static id<MTLBuffer> buf(size_t n) {
    id<MTLBuffer> b=[device newBufferWithLength:n options:MTLResourceStorageModeShared]; assert(b);
    memset(b.contents,0,n); return b;
}
static void init(void) {
    device=MTLCreateSystemDefaultDevice(); assert(device);
    queue=[device newCommandQueue]; assert(queue);
    assert(sizeof s==29*4);
    for (int i=0;i<=1;i++) {
        MTLCompileOptions *options=[MTLCompileOptions new];
        options.preprocessorMacros=@{@"AMBIENT_AREA":@1,@"AMBIENT_DEPTH_CACHE":@1,@"AMBIENT_LAYERS":@1,
                                     @"AMBIENT_POINTS":@1,@"AMBIENT_POSTS":@(i),@"SEB_LAMP_CONTACT":@1};
        NSError *error=nil;
        NSString *program=[NSString stringWithFormat:@"%s\n%s",AMBIENT_SOURCE,probe];
        id<MTLLibrary> lib=[device newLibraryWithSource:program options:options error:&error];
        if (!lib) { NSLog(@"%@",error); exit(2); }
        selectPoints[i]=kernel(lib,@"fixture");
        raiseLight[i]=kernel(lib,@"ambient_raise");
        gather[i]=kernel(lib,@"ambient_gather");
    }
    cells=buf((COUNT_AT+1+576)*16+C*576); points=buf(N*48); zbuf=buf(N*4); loc=buf(N*8);
    float (*c)[4]=cells.contents;
    for (int j=0;j<3;j++) { c[C][j]=.3f; c[F][j]=.05f; }
    depth=target(MTLPixelFormatR32Float,W,H,0); light=target(MTLPixelFormatR32Uint,W,H,1);
}
static double apply(int variant, int runs, uint32_t *image) {
    @autoreleasepool {
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
        [e setComputePipelineState:(runs?gather[variant]:selectPoints[variant])];
        [e setBuffer:(runs?cells:loc) offset:0 atIndex:0];
        [e setBuffer:points offset:0 atIndex:1];
        [e setBytes:&s length:sizeof s atIndex:2];
        [e setBuffer:zbuf offset:0 atIndex:3];
        [e setTexture:depth atIndex:1];
        for (int k=0;k<(runs ? runs : 1);k++)
            [e dispatchThreadgroups:MTLSizeMake(20,23,1) threadsPerThreadgroup:MTLSizeMake(8,4,1)];
        if (image) {
            [e memoryBarrierWithScope:MTLBarrierScopeBuffers];
            [e setComputePipelineState:raiseLight[variant]];
            [e setBuffer:cells offset:0 atIndex:0];
            [e setTexture:light atIndex:0];
            [e dispatchThreadgroups:MTLSizeMake(W/8,H/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        }
        [e endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); exit(2); }
        if (image) [light getBytes:image bytesPerRow:W*4 fromRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0];
        return (cb.GPUEndTime-cb.GPUStartTime)*1e6/(runs?runs:1);
    }
}
static double channel(uint32_t v,int k) {
    return ldexp((v>>(k*9))&511,(int)(v>>27)-24);
}
static int fixtures(int vertical,int slit,int lit,int width) {
    float *z=malloc(W*H*4);
    uint32_t *rgb[2]={malloc(W*H*4),malloc(W*H*4)};
    assert(z && rgb[0] && rgb[1]);
    const int stride=vertical?16:9;
    // Eight separated strips in one picture, one of each sub-tile phase.
    int phase[W],close[W];
    for(int i=0;i<W;i++) {
        phase[i]=-1; close[i]=0;
        for(int j=0;j<8;j++) {
            int offset=i-(8+(j+1)*stride)*8-j;
            if (offset>=0 && offset<width) phase[i]=j;
            if (offset>=-16 && offset<width+16) close[i]=1;
        }
    }
    for(int y=0;y<H;y++) for(int x=0;x<W;x++) {
        int post=phase[vertical?x:y]>=0;
        z[y*W+x]=post!=slit ? .1f/5 : .1f/40;
    }
    [depth replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:z bytesPerRow:W*4];
    s.slices=lit;
    int missed[2]={0},mistakes=0;
    for(int m=0;m<2;m++) {
        apply(m,0,rgb[m]);
        const float *out=zbuf.contents;
        for(int y=0;y<90;y++) for(int x=0;x<160;x++) {
            int px=vertical?x:y;
            int target=0;
            for (int j=0;j<8;j++) target+=phase[8*px+j]>=0;
            int near=target ? (x+y)%2 : slit;
            missed[m]+=fabsf(out[y*160+x]-(near?5:40))>.001f;
        }
    }
    unsigned count=0,borders=0,bad[2]={0},edge[2]={0},newBad=0;
    double sum[2]={0},worst[2]={0},adj[2]={0},by[2][8]={{0}};
    for(int y=0;y<H;y++) for(int x=0;x<W;x++) {
        int i=vertical?x:y,j=phase[i],at=y*W+x;
        int near=j>=0 ? !slit : slit;
        if (!close[i]) { mistakes+=rgb[0][at]!=rgb[1][at]; continue; }
        const double hi[]={1.8,1.5,1.1},lo[]={.1,.13,.18};
        const double *point=(near==lit)?hi:lo;
        double d[2]={0};
        for(int m=0;m<2;m++) {
            for(int k=0;k<3;k++) d[m]=fmax(d[m],fabs(channel(rgb[m][at],k)-(.8*point[k]+.06)));
            if (j>=0) {
                sum[m]+=d[m]; worst[m]=fmax(worst[m],d[m]); bad[m]+=d[m]>.05;
                by[m][j]+=channel(rgb[m][at],0);
            } else {
                edge[m]+=d[m]>.05; adj[m]=fmax(adj[m],d[m]);
            }
        }
        newBad+=d[0]<=.05 && d[1]>.05;
        count+=j>=0; borders+=j<0;
    }
    double spread[2]={0};
    for (int m=0;m<2;m++) for(int k=1;k<8;k++)
        spread[m]=fmax(spread[m],fabs(by[m][k]-by[m][k-1])*8/count);
    printf("%s %s w=%d near-bright=%d probes=%d/%d target>.05=%u/%u of %u MAE=%.5f/%.5f max=%.5f/%.5f phase jump=%.5f/%.5f edge>.05=%u/%u of %u max=%.5f/%.5f new=%u outside=%d\n",
        vertical?"vertical":"horizontal",slit?"gap":"post",width,lit,missed[0],missed[1],bad[0],bad[1],count,sum[0]/count,sum[1]/count,
        worst[0],worst[1],spread[0],spread[1],edge[0],edge[1],borders,adj[0],adj[1],newBad,mistakes);
    for(int i=0;i<2;i++) free(rgb[i]);
    free(z);
    return mistakes || missed[1] || newBad || edge[1] || bad[1] || spread[1]>.02 ||
           (width==1 && (missed[0]==0 || bad[0]<count/4 || spread[0]<.5)) || sum[1]>sum[0]+count*.002;
}
static int planes(int w,int h) {
    @autoreleasepool {
        float *field=malloc(w*h*4); assert(field);
        s.width=w; s.height=h;
        depth=target(MTLPixelFormatR32Float,w,h,0);
        int wrong=0;
        for(int axis=0;axis<4;axis++) {
            for(int y=0;y<h;y++) for(int x=0;x<w;x++)
                field[y*w+x]=.00001f+.00009f*((axis==1 || axis==3 ? x : 0)+(axis>=2 ? y : 0));
            [depth replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:field bytesPerRow:w*4];
            uint32_t *orig=malloc(N*8); assert(orig);
            apply(0,0,NULL); memcpy(orig,loc.contents,N*8);
            apply(1,0,NULL);
            const uint32_t *p=loc.contents;
            for(int y=0;y<90;y++) for(int x=0;x<160;x++) {
                // Integer centres except when single-precision tile multiplication
                // rounds a half-integer rational exactly to a pixel boundary.
                double mx=(x+.5)*w/160.,my=(y+.5)*h/90.;
                int i=(y*160+x)*2;
                wrong+=p[i]!=orig[i] || p[i+1]!=orig[i+1] || fabs(p[i]+.5-mx)>.5001 || fabs(p[i+1]+.5-my)>.5001;
            }
            free(orig);
        }
        printf("flat and oblique depth planes %dx%d off center %d/%d\n",w,h,wrong,N*4);
        free(field); return wrong;
    }
}
static int cmp(const void *a,const void *b) {
    double x=*(const double*)a,y=*(const double*)b;
    return (x>y)-(x<y);
}
static void timing(void) {
    // A complete production gather under alternating order on the same depth.
    // Assign the same far index list and the same grid to both variants.
    float (*c)[4]=cells.contents;
    for (int i=0;i<C;i++) {
        c[i][0]=.15f; c[i][1]=.35f; c[i][2]=.05f;
        c[C+1+i][0]=(i%64-32)*.12f; c[C+1+i][1]=(18-i/64)*.12f;
        c[C+1+i][2]=5; c[C+1+i][3]=25;
        if (i%4!=0) continue;
        c[COUNT_AT+1+i/16][i/4%4]=i;
        c[2*C+4+i][0]=.1f; c[2*C+4+i][1]=.7f; c[2*C+4+i][2]=1.5f;
        c[3*C+4+i][0]=c[C+1+i][0]; c[3*C+4+i][1]=c[C+1+i][1];
        c[3*C+4+i][2]=40; c[3*C+4+i][3]=1600;
    }
    c[COUNT_AT][0]=C/4;
    enum { BATCH=10, PAIRS=16 };
    double elapsed[2][PAIRS],delta[PAIRS];
    for (int i=-2;i<PAIRS;i++) {
        for (int j=0;j<2;j++) {
            int v=j^(i&1); double t=apply(v,BATCH,NULL);
            if (i>=0) elapsed[v][i]=t;
        }
        if (i>=0) delta[i]=elapsed[1][i]-elapsed[0][i];
    }
    for(int v=0;v<2;v++) qsort(elapsed[v],PAIRS,sizeof(double),cmp);
    qsort(delta,PAIRS,sizeof(double),cmp);
    printf("%d alternating pairs x %d full gathers, median us %.3f/%.3f, paired delta %.3f, range %.3f to %.3f\n",
           PAIRS,BATCH,.5*(elapsed[0][7]+elapsed[0][8]),.5*(elapsed[1][7]+elapsed[1][8]),
           .5*(delta[7]+delta[8]),delta[0],delta[PAIRS-1]);
}
int main(void) {
    @autoreleasepool {
        init();
        int wrong=0;
        for(int vertical=0;vertical<2;vertical++) for(int slit=0;slit<2;slit++)
            for(int lit=0;lit<2;lit++) for(int width=1;width<=2;width++) wrong+=fixtures(vertical,slit,lit,width);
        if(getenv("LAMP_TIMING")) timing();
        wrong+=planes(W,H); wrong+=planes(1152,648); wrong+=planes(1024,576); wrong+=planes(960,540);
        return wrong!=0;
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror -Wno-sign-compare \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
