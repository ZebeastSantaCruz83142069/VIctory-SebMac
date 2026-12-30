#!/bin/sh
# Exercise the real reflection floor and cap with checker, gradient, pole
# and edge lighting. Each timing sample starts with a fresh texture.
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
static id<MTLBuffer> cells, points;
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
static double channel(uint32_t v,int k) {
    return ldexp((v>>(k*9))&511,(int)(v>>27)-24);
}
static int cmp(const void *a,const void *b) {
    double x=*(const double*)a,y=*(const double*)b;
    return (x>y)-(x<y);
}

static uint32_t pixels[W*H],initial[W*H];
static void init(void) {
    device=MTLCreateSystemDefaultDevice();assert(device);queue=[device newCommandQueue];assert(queue);
    for(int i=0;i<4;i++){
        MTLCompileOptions *co=[MTLCompileOptions new];
        co.preprocessorMacros=@{@"AMBIENT_AREA":@1,@"AMBIENT_LAYERS":@1,@"AMBIENT_POINTS":@1,
                                @"AMBIENT_DEPTH_CACHE":@1,@"AMBIENT_LIGHT_GRID":@(i>>1),@"AMBIENT_ROWS":@(i&1)};
        NSError *e=nil;
        id<MTLLibrary> l=[device newLibraryWithSource:[NSString stringWithUTF8String:AMBIENT_SOURCE] options:co error:&e];
        if(!l){NSLog(@"%@",e);exit(2);}
        ps[i]=kernel(l,@"ambient_hold");
    }
    s.held=.5f;s.reflect_least=.15f;
    cells=buf((F+1)*16);points=buf(N*64);light=target(MTLPixelFormatR32Uint,W,H,1);
    float *co=cells.contents;
    for(int k=0;k<3;k++){co[4*C+k]=1;co[4*F+k]=.03;}
}
static void arrange(void) {
    float *f=points.contents;
    for(int i=0;i<N;i++)for(int c=0;c<3;c++)f[N*12+4*i+c]=f[12*i+4*c+3];
}
static double run(int variant,int readback) {
    @autoreleasepool {
        [light replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:initial bytesPerRow:W*4];
        id<MTLCommandBuffer> cb=[queue commandBuffer];id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
        [e setComputePipelineState:ps[variant]];
        [e setBuffer:cells offset:0 atIndex:0];[e setBuffer:points offset:0 atIndex:1];
        [e setBytes:&s length:sizeof s atIndex:2];[e setTexture:light atIndex:0];
        [e dispatchThreadgroups:MTLSizeMake((s.width+7)/8,(s.height+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [e endEncoding];[cb commit];[cb waitUntilCompleted];assert(cb.status==MTLCommandBufferStatusCompleted);
        if(readback) [light getBytes:pixels bytesPerRow:W*4 fromRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0];
        return (cb.GPUEndTime-cb.GPUStartTime)*1.e6;
    }
}
static double color(int mode,double x,double y,int ideal) {
    int i=(int)x,j=(int)y;
    double pole = mode==2 ? x-80.5 : y-44.5;
    int parity = mode==2 ? j&1 : i&1;
    switch(mode){
        case 0: return ideal?1:((i+j)&1)?1.75:.25;
        case 1: return .6+x*.0125+y*.025+(ideal?0:((i+j)&1)?.5:-.5);
        case 2:
        case 3: return 1+(ideal?fmin(1,fmax(0,1.5-fabs(pole))):(pole==0&&parity?4:0));
        case 4: return 1.;
        default: return .0;
    }
}
static void set(int mode,int floor) {
    float *buf=points.contents;
    for(int y=0;y<90;y++) for(int x=0;x<160;x++){
        for(int k=0;k<3;k++) buf[12*(y*160+x)+4*k+3]=color(mode,x+.5,y+.5,0);
    }
    uint32_t white=(256u|(256u<<9)|(256u<<18)|((16u+4u)<<27));
    if(mode==4) white=256u|(256u<<9)|(256u<<18)|(14u<<27);
    for(int i=0;i<W*H;i++) initial[i]=floor?0:white;
}
static int check(int mode,int floor) {
    set(mode,floor);arrange();int fail=0;
    for(int v=0;v<4;v++){
        run(v,1);
        double err=0,worst=0,jump=0,total=0,expect=0;
        int n=0,bad=0;
        for(int y=0;y<H;y++) for(int x=0;x<W;x++){
            double xf=(x+.5)/8,yf=(y+.5)/8;
            if(mode==1&&(xf<1||xf>159||yf<1||yf>89))continue;
            if(mode==2&&fabs(xf-80.5)>2.5)continue;
            if(mode==3&&fabs(yf-44.5)>2.5)continue;
            double ref=(.8*color(mode,xf,yf,1)+.2)*(floor?.15:.5);
            if(mode==4&&!floor) ref=.25;
            double val=channel(pixels[y*W+x],0),e=fabs(ref-val);
            if(channel(pixels[y*W+x],1)!=val||channel(pixels[y*W+x],2)!=val) return 1;
            int p=x>0&&mode!=2 ? y*W+x-1 : y*W+x;
            int q=y>0&&mode!=3 ? (y-1)*W+x : y*W+x;
            jump=fmax(jump,fmax(fabs(channel(pixels[p],0)-val),fabs(channel(pixels[q],0)-val)));
            n++;err+=e;worst=fmax(worst,e);total+=val;expect+=ref;
            bad+=e>.008;
        }
        printf("%s %s grid%d n%d mean-abs=%.6f peak-abs=%.6f jump=%.6f energy-ratio=%.6f >.008=%d\n",
          (const char*[]){"checker","gradient","vertical","horizontal","flat"}[mode],floor?"floor":"cap",v,n,err/n,worst,jump,total/expect,bad);
        fail+=v>1&&bad>0;
    }
    return fail;
}

static uint32_t reference[W*H];
static int same(int w,int h,int floor) {
    s.width=w;s.height=h;
    unsigned seed=333;float *f=points.contents;
    for(int i=0;i<N;i++)for(int c=0;c<3;c++){
        seed=1664525u*seed+1013904223u;
        f[12*i+4*c+3]=(seed>>11)/8388608.f+.005f;
    }
    for(int i=0;i<W*H;i++)initial[i]=floor?0:(256u|(256u<<9)|(256u<<18)|(20u<<27));
    arrange();
    int fails=0;
    for(int v=1;v<4;v+=2){
        run(v-1,1);memcpy(reference,pixels,sizeof pixels);
        run(v,1);int diff=0;double peak=0;
        for(int y=0;y<h;y++)for(int x=0;x<w;x++){
            int i=y*W+x;if(pixels[i]!=reference[i]){
                diff++;
                for(int c=0;c<3;c++)peak=fmax(peak,fabs(channel(pixels[i],c)-channel(reference[i],c)));
            }
        }
        printf("Random %dx%d %s vs exact grid%d diff %d of %d max %.6f\n",w,h,floor?"floor":"cap",v,diff,w*h,peak);
        fails+=diff;
    }
    return fails;
}
static void timing(int w,int h,int floor) {
    s.width=w;s.height=h;
    enum{R=40};double u[4][R],d[4][R];
    set(1,floor);arrange();
    for(int r=-4;r<R;r++){
        for(int k=0;k<4;k++){
            int v=(r+4+k)%4;double t=run(v,0);if(r>=0)u[v][r]=t;
        }
        if(r>=0)for(int k=0;k<4;k++)d[k][r]=u[k][r]-u[0][r];
    }
    for(int v=0;v<4;v++){
        qsort(u[v],R,sizeof(double),cmp);qsort(d[v],R,sizeof(double),cmp);
        printf("Hold %dx%d %s grid%d %d pairs median %.2f us, paired delta %.2f, p10 %.2f p90 %.2f\n",
            w,h,floor?"floor":"cap",v,R,.5*(u[v][19]+u[v][20]),.5*(d[v][19]+d[v][20]),d[v][3],d[v][36]);
    }
}
int main(void) {
    @autoreleasepool {
        init();int issues=0;
        for(int k=0;k<5;k++)for(int f=0;f<2;f++) issues+=check(k,f);
        const int dims[][2]={{W,H},{1152,648},{1024,576},{960,540},{640,360},{643,361},{639,359},{87,43}};
        for(int f=0;f<2;f++)for(int i=0;i<8;i++)issues+=same(dims[i][0],dims[i][1],f);
        if(getenv("LAMP_TIMING")){
            timing(W,H,0);timing(W,H,1);timing(640,360,0);timing(640,360,1);
        }
        printf("Light-grid findings %d\n",issues);
        return issues!=0;
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
