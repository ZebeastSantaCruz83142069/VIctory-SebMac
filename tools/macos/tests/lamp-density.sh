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
    {8,4,0},{8,4,1}
};
enum{ VARIANTS = sizeof(contract)/sizeof(contract[0]) };

static float z[H][W];
static void init(void) {
    device=MTLCreateSystemDefaultDevice();assert(device);
    queue=[device newCommandQueue];assert(queue);
    for(int i=0;i<2;i++){
        MTLCompileOptions *co=[MTLCompileOptions new];
        co.preprocessorMacros=@{@"AMBIENT_AREA":@1,@"AMBIENT_LAYERS":@1,@"AMBIENT_POINTS":@1,
          @"AMBIENT_DEPTH_CACHE":@1,@"AMBIENT_POSTS":@1,@"AMBIENT_COVERAGE":@1,@"SEB_LAMP_CONTACT":@1,
          @"AMBIENT_ROWS":@1,@"AMBIENT_LIGHT_GRID":@1,@"AMBIENT_BULBS":@(i&1)};
        NSError *e=nil;
        id<MTLLibrary> l=[device newLibraryWithSource:[NSString stringWithUTF8String:AMBIENT_SOURCE] options:co error:&e];
        if(!l){NSLog(@"%@",e);exit(2);}
        ps[i]=kernel(l,@"ambient_gather");
    }
    cells=buf((COUNT_AT+577)*16+C*576);points=buf(N*112+64);zbuf=buf(N*4+64);
    light=target(MTLPixelFormatR32Float,W,H,0);
}
static int expected;
static void setup(int behind,int density) {
    expected=0;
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
    for(int y=0;y<H;y++)for(int x=0;x<W;x++) {
        int ix=x/8,iy=y/8;
        unsigned key=(unsigned)(ix*19+iy*47+ix*iy*9);
        int square=!(1&(ix+iy)) && (x&7)>=2 && (x&7)<6 && (y&7)>=2 && (y&7)<6 && (int)(key&1023)<density;
        if(square && (x&7)==4 && (y&7)==4) expected++;
        int odd=(ix+iy)&1;
        int center=(x&7)>=2 && (x&7)<6 && (y&7)>=2 && (y&7)<6;
        switch(density){
            case -4: // Each compact piece has an adjacent valid checker probe.
                z[y][x]=(odd ? ((x&7)<2&&(y&7)<2) : center)?.02f:.0025f;break;
            case -3: // Sky clear seen in an aperture.
                z[y][x]=odd&&center?0.f:.02f;break;
            case -2: // Disconnected single-pixel outliers.
                z[y][x]=!odd&&(x&7)==3&&(y&7)==3?.02f:.0025f;break;
            case -1:
                z[y][x]=(x%73<=1||y%43==0)?.025f:.1f/(7+y*.045f);break;
            default:
                z[y][x]=square?.02f:.0025f;break;
        }
    }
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
// Independent integral over a known rectangular target. The center
// pixel of each 8x8 tile lies on its 4x4 insert, including partial
// dispatches at the bottom of the screen.
static double extraError(int t,int behind,const float *observed) {
    double z=5., x=((t%160)*8+4.5-640)*z/800., y=(360-(t/160)*8-4.5)*z/800.;
    const double r=.25+.0025*z*z;
    const float *c=cells.contents;
    double weight=0,dir[3]={0},colors[3]={0},v[3][3]={{0}};
    for(int i=0;i<C+behind;i++) {
        int at=i<C?i:FAR_AT+((i-C)*821+47)%C;
        const float *a=c+4*at,*pos=c+4*(at+C+(i<C));
        double d[3]={pos[0]-x,pos[1]-y,pos[2]-z};
        double dd=d[0]*d[0]+d[1]*d[1]+d[2]*d[2];
        double w=pos[3]/(dd+r),q=w/sqrt(dd+r*.25);
        weight+=w;
        for(int k=0;k<3;k++) {
            dir[k]+=d[k]*q;
            colors[k]+=a[k]*w;
            for(int l=0;l<3;l++)v[k][l]+=a[k]*d[l]*q;
        }
    }
    double peak=0;
    for(int k=0;k<3;k++) {
        double l=colors[k]/weight;
        peak=fmax(peak,fabs(observed[4*k+3]-l));
        for(int m=0;m<3;m++)
            peak=fmax(peak,fabs(observed[4*k+m]-(v[k][m]-l*dir[m])/weight));
    }
    return peak;
}
static int check(int behind,int density) {
    setup(behind,density);uint32_t *out=points.contents,*depth=zbuf.contents;
    double worst=0;
    static uint32_t ref[N*12],refDepth[N];int fails=0;
    double timings[VARIANTS][R],delta[VARIANTS][R];int errs[VARIANTS]={0},extras[VARIANTS]={0};
    for(int v=0;v<VARIANTS;v++){
        memset(out,0xa5,points.length);memset(depth,0xa5,zbuf.length);run(v,1);
        if(!v){memcpy(ref,out,sizeof ref);memcpy(refDepth,depth,sizeof refDepth);}
        for(int i=0;i<N;i++){
            errs[v]+=refDepth[i]!=depth[i]||!isfinite(((float *)zbuf.contents)[i]);
            for(int k=0;k<12;k++)errs[v]+=ref[i*12+k]!=out[i*12+k]||!isfinite(((float *)points.contents)[i*12+k]);
            float spare=((float *)points.contents)[N*12+i*4+3];
            errs[v]+=!isfinite(spare)||spare<0.f;
            if(spare>0.f){
                if(density>=0) {
                    errs[v]+=fabs(spare-5.f)>1.e-4f;
                    double peak=extraError(i,behind,(const float *)points.contents+16*N+i*12);
                    worst=fmax(worst,peak);
                    errs[v]+=peak>.00010;
                }
                extras[v]++;
                errs[v]+=!v||!isfinite(spare);
                if(v)for(int k=0;k<12;k++)errs[v]+=!isfinite(((float *)points.contents)[N*16+i*12+k]);
            }
            for(int k=0;k<3;k++)errs[v]+=out[N*12+i*4+k]!=ref[i*12+k*4+3];
        }
        for(int j=0;j<16;j++){
            errs[v]+=depth[N+j]!=0xa5a5a5a5;
            errs[v]+=out[N*((contract[v].k&1)?28:16)+j]!=0xa5a5a5a5;
        }
        if(density!=-1 && v)errs[v]+=extras[v]!=expected;
        fails+=errs[v];
    }
    printf("Extra depth target density%d maximum coefficient error %.10g\n",density,worst);
    for(int r=-2;r<R;r++){
        for(int k=0;k<VARIANTS;k++){
            int v=(r+VARIANTS+((r&1)?VARIANTS-1-k:k))%VARIANTS;
            double us=run(v,REPEAT);if(r>=0)timings[v][r]=us;
        }
        if(r>=0)for(int v=0;v<VARIANTS;v++)delta[v][r]=timings[v][r]-timings[0][r];
    }
    for(int v=0;v<VARIANTS;v++){
        qsort(timings[v],R,sizeof(double),cmp);qsort(delta[v],R,sizeof(double),cmp);
        printf("density%d extra%d/%d %2dx%d bulbs=%d bad%d median %.2f us vs 8x4 %.2f p10 %.2f p90 %.2f\n",
            density,extras[v],v&&density!=-1?expected:-1,contract[v].x,contract[v].y,(contract[v].k&1),errs[v],
            .5*(timings[v][8]+timings[v][9]),.5*(delta[v][8]+delta[v][9]),delta[v][1],delta[v][16]);
    }
    return fails;
}
// The Standard variant must also accept a resized picture without
// allocating or consuming secondary data. Leave stale valid depth and
// secondary coefficients from a previous Standard frame in the buffer.
static int resized(void) {
    const int sizes[][2]={{1279,720},{1280,719},{1279,717},{1024,576},{640,360},{641,359},{160,90},{1,1}};
    static uint32_t rgb[N*16],prior[N*12],depth[N];
    const uint32_t *q=points.contents;
    setup(287,1024);
    int bad=0;
    for(unsigned k=0;k<sizeof sizes/sizeof sizes[0];k++) {
        s.width=sizes[k][0];s.height=sizes[k][1];
        run(0,1);
        memcpy(rgb,q,sizeof rgb);memcpy(depth,zbuf.contents,sizeof depth);
        s.width=W;s.height=H;
        run(1,1);
        memcpy(prior,q+16*N,sizeof prior);
        int populated=0;
        for(int i=0;i<N;i++)populated+=q[12*N+i*4+3]!=0;
        bad+=populated!=7200;
        s.width=sizes[k][0];s.height=sizes[k][1];
        run(1,1);
        bad+=!!memcmp(rgb,q,sizeof rgb)||!!memcmp(depth,zbuf.contents,sizeof depth);
        bad+=!!memcmp(prior,q+16*N,sizeof prior);
        for(int j=0;j<16;j++)bad+=q[N*28+j]!=0xa5a5a5a5;
    }
    s.width=W;s.height=H;
    printf("Resized secondary data mismatches %d\n",bad);
    return bad;
}
int main(void){
    @autoreleasepool{
        init();int bad=0; for(int i=0;i<11;i++)bad+=check(287,(int[]){-4,-3,-2,-1,0,1,8,16,64,128,1024}[i]);bad+=resized();printf("Exact gather findings %d\n",bad);return bad!=0;
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
