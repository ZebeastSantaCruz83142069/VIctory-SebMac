#!/bin/sh
# Exact comparison of the Standard lighting gather under multiple dispatches.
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
static id<MTLComputePipelineState> ps[4];
static id<MTLBuffer> cells, points, zbuf;
static id<MTLTexture> light;
static Settings s={.level=1,.strength=1,.radius=.6f,.near_z=.1f,.tan_y=.45f,.width=W,.height=H,
    .mean_part=.2f,.turn=1.2f,.least_part=.2f,.most_part=2.5f,.sky_gain=.108f,.sky_least=.05f,.sky_power=.4f,
    .sky_width=8,.sky_height=8,.slices=4,.follow=1,.dt=.063f};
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
static int cmp(const void *a,const void *b) {
    double x=*(const double*)a,y=*(const double*)b;
    return (x>y)-(x<y);
}


enum{ FAR_AT=2*C+4, R=18, REPEAT=4 };
static const struct {int x,y,k;} contract[]={
    {8,4,0},{8,4,1},{8,4,2},{8,4,3}
};
enum{ VARIANTS = sizeof(contract)/sizeof(contract[0]) };
static const int unroll[]={0,0,4,4};
static float z[H][W];
static void init(void) {
    device=MTLCreateSystemDefaultDevice();assert(device);
    queue=[device newCommandQueue];assert(queue);
    for(int i=0;i<4;i++){
        MTLCompileOptions *co=[MTLCompileOptions new];
        co.preprocessorMacros=@{@"AMBIENT_AREA":@1,@"AMBIENT_LAYERS":@1,@"AMBIENT_POINTS":@1,
          @"AMBIENT_DEPTH_CACHE":@1,@"AMBIENT_POSTS":@1,@"AMBIENT_COVERAGE":@1,@"SEB_LAMP_CONTACT":@1,
          @"AMBIENT_ROWS":@(i&1),@"AMBIENT_LIGHT_GRID":@(i&1),@"AMBIENT_UNROLL":@(unroll[i])};
        NSError *e=nil;
        id<MTLLibrary> l=[device newLibraryWithSource:[NSString stringWithUTF8String:AMBIENT_SOURCE] options:co error:&e];
        if(!l){NSLog(@"%@",e);exit(2);}
        ps[i]=kernel(l,@"ambient_gather");
    }
    cells=buf((COUNT_AT+577)*16+C*576);points=buf(N*64+64);zbuf=buf(N*4+64);
    light=target(MTLPixelFormatR32Float,W,H,0);
}
static void setup(int behind) {
    float *c=cells.contents;
    memset(c,0,cells.length);
    unsigned seed=123;
    c[COUNT_AT*4]=behind;
    for(int i=0;i<C;i++){
        int j=(i*821+47)%C;
        if(i<behind)c[(COUNT_AT+1)*4+i]=j;
        for(int side=0;side<2;side++){
            int at=side?FAR_AT+j:j;
            float depth=side?80:3+(j/64)*.45;
            seed=seed*1664525u+1013904223u;
            for(int k=0;k<3;k++)c[4*at+k]=.1f+((seed>>(8*k))&255)/48.f;
            float *p=c+4*(at+C+(side?0:1));
            p[0]=(j%64-31.5f)*depth/40.f;
            p[1]=(17.5f-j/64)*depth/40.f;
            p[2]=depth;p[3]=depth*depth*(side?.25f:i<behind?.75f:1.f);
        }
    }
    for(int y=0;y<H;y++)for(int x=0;x<W;x++)z[y][x]=(x%73<=1||y%43==0)?.025f:.1f/(7+y*.045f);
    [light replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:z bytesPerRow:W*4];
}
static double run(int v,int steps) {
    @autoreleasepool {
        int x=contract[v].x,y=contract[v].y;
        id<MTLCommandBuffer> cb=[queue commandBuffer];id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
        [e setComputePipelineState:ps[contract[v].k]];
        [e setBuffer:cells offset:0 atIndex:0];[e setBuffer:points offset:0 atIndex:1];[e setBuffer:zbuf offset:0 atIndex:3];
        [e setBytes:&s length:sizeof s atIndex:2];[e setTexture:light atIndex:1];
        for(int j=0;j<steps;j++){
            if(j)[e memoryBarrierWithScope:MTLBarrierScopeBuffers];
            [e dispatchThreadgroups:MTLSizeMake((160+x-1)/x,(90+y-1)/y,1) threadsPerThreadgroup:MTLSizeMake(x,y,1)];
        }
        [e endEncoding];[cb commit];[cb waitUntilCompleted];assert(cb.status==MTLCommandBufferStatusCompleted);
        return (cb.GPUEndTime-cb.GPUStartTime)*1.e6/steps;
    }
}
static int check(int behind) {
    setup(behind);uint32_t *out=points.contents,*depth=zbuf.contents;
    static uint32_t ref[N*12],refDepth[N];int fails=0;
    double timings[VARIANTS][R],delta[VARIANTS][R];int errs[VARIANTS]={0};
    for(int v=0;v<VARIANTS;v++){
        memset(out,0xa5,points.length);memset(depth,0xa5,zbuf.length);run(v,1);
        if(!v){memcpy(ref,out,sizeof ref);memcpy(refDepth,depth,sizeof refDepth);}
        for(int i=0;i<N;i++){
            errs[v]+=refDepth[i]!=depth[i]||!isfinite(((float *)zbuf.contents)[i]);
            for(int k=0;k<12;k++)errs[v]+=ref[i*12+k]!=out[i*12+k]||!isfinite(((float *)points.contents)[i*12+k]);
            if((contract[v].k&1))for(int k=0;k<3;k++)errs[v]+=out[N*12+i*4+k]!=ref[i*12+k*4+3];
        }
        for(int j=0;j<16;j++){
            errs[v]+=depth[N+j]!=0xa5a5a5a5;
            errs[v]+=out[N*((contract[v].k&1)?16:12)+j]!=0xa5a5a5a5;
        }
        fails+=errs[v];
    }
    for(int r=-2;r<R;r++){
        for(int k=0;k<VARIANTS;k++){
            int v=(r+VARIANTS+((r&1)?VARIANTS-1-k:k))%VARIANTS;
            double us=run(v,REPEAT);if(r>=0)timings[v][r]=us;
        }
        if(r>=0)for(int v=0;v<VARIANTS;v++)delta[v][r]=timings[v][r]-timings[0][r];
    }
    for(int v=0;v<VARIANTS;v++){
        qsort(timings[v],R,sizeof(double),cmp);qsort(delta[v],R,sizeof(double),cmp);
        printf("gather near+%4d %2dx%d rows=%d unroll%d bad%d median %.2f us vs 8x4 %.2f p10 %.2f p90 %.2f\n",
            behind,contract[v].x,contract[v].y,(contract[v].k&1),unroll[contract[v].k],errs[v],
            .5*(timings[v][8]+timings[v][9]),.5*(delta[v][8]+delta[v][9]),delta[v][1],delta[v][16]);
    }
    return fails;
}
int main(void){
    @autoreleasepool{
        init();int bad=check(0)+check(287)+check(1152);printf("Exact gather findings %d\n",bad);return bad!=0;
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
