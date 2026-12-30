#!/bin/sh
# Packed MetalFX finish against moving lights before and after optical blur.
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
    sed -n '/^#define PACK_RGB9E5 /,/^$/p; /^static const char \*UPSCALE_SOURCE =/,/^    ".*";$/p' "$src"
    cat <<'OBJC'
enum { W=269,H=149,N=W*H };
typedef struct {uint32_t w,h;float strength;uint32_t hdr;float sx,sy;} Params;
typedef struct {__fp16 v[4];} Half;
typedef struct {float v[4];} Full;
static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLComputePipelineState> pipeline[2][3];
static id<MTLTexture> source,packed,linear;
static Half data[N];

static uint32_t words[2][N];

static id<MTLTexture> tex(MTLPixelFormat fmt,int w,int h) {
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt width:w height:h mipmapped:NO];
    d.storageMode=MTLStorageModeShared;d.usage=MTLTextureUsageShaderRead|MTLTextureUsageShaderWrite;
    id<MTLTexture> t=[device newTextureWithDescriptor:d];assert(t);return t;
}
static void targets(int w,int h) {
    source=tex(MTLPixelFormatRGBA16Float,w,h);
    packed=tex(MTLPixelFormatR32Uint,w,h);linear=tex(MTLPixelFormatRGBA32Float,w,h);
}
static void init(void) {
    device=MTLCreateSystemDefaultDevice();assert(device);
    queue=[device newCommandQueue];assert(queue);targets(W,H);
    for(int variant=0;variant<2;variant++)for(int tiled=0;tiled<2;tiled++){
        MTLCompileOptions *co=[MTLCompileOptions new];
        NSMutableDictionary *defs=[@{@"SHARPEN_LIMIT":@1,@"FAST_RGB9E5":@1} mutableCopy];
        if(tiled)defs[@"SHARPEN_TILE"]=@1;
        if(variant)defs[@"SHARPEN_LINEAR"]=@1;
        co.preprocessorMacros=defs;NSError *e=nil;
        id<MTLLibrary> lib=[device newLibraryWithSource:[NSString stringWithUTF8String:UPSCALE_SOURCE] options:co error:&e];
        if(!lib){NSLog(@"%@",e);exit(2);}
        for(int i=tiled?2:0;i<(tiled?3:2);i++){
            id<MTLFunction> f=[lib newFunctionWithName:i?@"upscale_sharpen_packed":@"upscale_sharpen"];assert(f);
            pipeline[variant][i]=[device newComputePipelineStateWithFunction:f error:&e];
            if(!pipeline[variant][i]){NSLog(@"%@",e);exit(2);}
        }
    }
}
static double run(int v,int fmt,Params p,int repeat,void *out) {
    @autoreleasepool {
        id<MTLTexture> dst=fmt?packed:linear;
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
        [e setComputePipelineState:pipeline[v][fmt]];
        [e setTexture:source atIndex:0];[e setTexture:dst atIndex:1];
        [e setBytes:&p length:sizeof p atIndex:0];
        for(int r=0;r<repeat;r++) {
            if(r)[e memoryBarrierWithScope:MTLBarrierScopeTextures];
            [e dispatchThreadgroups:MTLSizeMake((p.w+7)/8,(p.h+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        }
        [e endEncoding];[cb commit];[cb waitUntilCompleted];
        if(cb.status!=MTLCommandBufferStatusCompleted){NSLog(@"%@",cb.error);exit(2);}
        if(out)[dst getBytes:out bytesPerRow:p.w*(fmt?4:16) fromRegion:MTLRegionMake2D(0,0,p.w,p.h) mipmapLevel:0];
        return (cb.GPUEndTime-cb.GPUStartTime)*1e6/repeat;
    }
}
static double component(uint32_t word,int c){
    return ldexp((word>>(9*c))&511,(int)(word>>27)-24);
}


static double idealRGB[N][3],prior[N][2][3];
static double screen(double v){return 255*pow(v/(1+v),1/2.2);}
static double soft(double x,double width){return fmax(0,fmin(1,(width+.5)-fabs(x)));}
static void scene(int model,int phase,float blur) {
    for(int y=0;y<H;y++)for(int x=0;x<W;x++){
        int i=y*W+x;
        double u=x-phase*.35,v=y-phase*.125;
        double a=u/18.,b=v/15.;
        double dx=u-54.*floor((u+27)/54.),dy=v-43.*floor((v+21.5)/43.);
        double texture=.25*cos(.55*u+.67*v)+.18*sin(1.85*v-.48*u)+.25*cos(1.97*u-.23*v);
        double ground=.075+.03*texture+.012*cos(.77*u)*cos(.27*v);
        double lamp=exp(-.04*(dx*dx+dy*dy));
        double *s=idealRGB[i];
        switch(model){
          case 0:
            s[0]=s[1]=s[2]=.45+.32*texture;break;
          case 1:{
            double hard=soft(dx,1.2)*soft(dy,2.5);
            double post=soft(dx+2.6,1.1)*fmax(0,fmin(1,dy+4));
            for(int c=0;c<3;c++) {
                double L=(double[]){15,7,1.5}[c],road=(double[]){.5,.87,1.35}[c]*ground;
                s[c]=(.06*L*lamp+road)*(1-.78*post)+L*hard+post*.007;
            } break;}
          case 2:{
            double brake=soft(dx-3,6)*soft(dy,1.4)+soft(dx+8,1.3)*soft(dy,2.5);
            double marker=soft(dx+14,1.6)*soft(dy+1,2.);
            double reflection=soft(dx-4,11)*exp(-.22*fabs(dy-6));
            s[0]=ground+6*brake+.02*marker+.8*reflection;
            s[1]=ground+.12*brake+.6*marker+.014*reflection;
            s[2]=ground+.04*brake+2.8*marker+.02*reflection;break;}
          case 3:{
            double pole=soft(dx+2*sin(b),.7),glow=22*exp(-.4*dy*dy-.15*dx*dx);
            double strip=3*soft(dy+.15*dx+7,.7);
            s[0]=.7*ground+glow+strip;
            s[1]=ground+.44*glow+.03*strip;
            s[2]=1.6*ground+.1*glow+.24*strip;
            for(int c=0;c<3;c++)s[c]=s[c]*(1-pole)+.02*pole;break;}
          case 5:{ // Saturated brake assembly over neutral paint.
            double brake=7.*soft(dx-4.,5.4)*soft(dy-2.,.8)+10.*exp(-.17*(dx*dx+dy*dy));
            s[0]=.125+brake;s[1]=.125;s[2]=.125;break;}
          case 6:{ // A narrow blue marker and textured warm light crossing.
            double lamp=soft(dx-7,.9)*soft(dy-3,9);
            s[0]=.125+.05*texture;s[1]=.0625;s[2]=.125+lamp*3.;break;}
          case 7:{ // A constant channel at the shared exponent threshold.
            s[0]=.0625+.85*lamp*soft(dy+2,1.9);
            s[1]=1.;s[2]=.256+.044*texture;break;}
          case 8:{ // Low contrast chroma at an isolated HDR edge.
            double lit=2.8*soft(dx+dy*.25,1.25)*soft(dy,5.);
            s[0]=.125+lit;s[1]=.125+fmax(0,.0001*texture);s[2]=.08+lit*.1;break;}
          default:{
            s[0]=.21+.115*sin(.42*u)+.048*texture;
            s[1]=.42+.24*cos(.27*v)+.10*texture;
            s[2]=.34+.16*sin(a+b)+.07*texture;
          }
        }
    }
    for(int i=0;i<N;i++){
        const int x=i%W,y=i/W;
        for(int c=0;c<3;c++){
            double around=idealRGB[x?i-1:i][c]+idealRGB[x<W-1?i+1:i][c]+idealRGB[y?i-W:i][c]+idealRGB[y<H-1?i+W:i][c];
            data[i].v[c]=(1-blur)*idealRGB[i][c]+.25*blur*around;
        }
        data[i].v[3]=1;
    }
    [source replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:data bytesPerRow:W*8];
}
typedef struct {double err,pulse,detail,full,halo,peak;int severe;} Metric;
static int compare(int model,float blur) {
    Metric m[2]={{0}};
    int count=0,changes=0,won=0,lost=0;
    for(int f=0;f<12;f++){
        scene(model,f,blur);
        for(int a=0;a<2;a++)run(a,2,(Params){W,H,.6f,1,1,1},1,words[a]);
        for(int i=W+1;i<N-W-1;i++){
            if(i%W==0||i%W==W-1)continue;
            changes+=words[0][i]!=words[1][i];
            for(int c=0;c<3;c++){
                double t=screen(idealRGB[i][c]),errors[2];count++;
                for(int a=0;a<2;a++){
                    double v=screen(component(words[a][i],c));
                    double e=v-t;errors[a]=fabs(e);
                    if(f)m[a].pulse+=fabs(e-prior[i][a][c]);
                    prior[i][a][c]=e;m[a].err+=fabs(e);
                    m[a].peak=fmax(m[a].peak,fabs(e));m[a].severe+=fabs(e)>8;
                    for(int dir=0;dir<2;dir++){
                        int j=i-(dir?W:1);
                        double ref=t-screen(idealRGB[j][c]);
                        double actual=v-screen(component(words[a][j],c));
                        if(fabs(ref)>4){
                            m[a].detail+=fmin(ref*ref,fmax(0,ref*actual));m[a].full+=ref*ref;
                        }
                        m[a].halo+=fmax(0,fabs(actual)-fabs(ref));
                    }
                }
                won+=errors[0]-errors[1]>2;lost+=errors[1]-errors[0]>2;
            }
        }
    }
    printf("Truth scene%d blur%.2f changed%d improved/worse>2 %d/%d over8 %d/%d MAE %.5f/%.5f motion %.5f/%.5f edge%% %.4f/%.4f excess %.6f/%.6f\n",
        model,blur,changes,won,lost,m[0].severe,m[1].severe,m[0].err/count,m[1].err/count,m[0].pulse/count,m[1].pulse/count,
        100*m[0].detail/m[0].full,100*m[1].detail/m[1].full,m[0].halo/count,m[1].halo/count);
    return (model==0&&changes)||m[1].err>m[0].err+.0005*count||m[1].detail<m[0].detail-.001*m[0].full||
           m[1].pulse>m[0].pulse+.0005*count||m[1].severe>m[0].severe||lost>won;
}
int main(void) {
    @autoreleasepool {
        init();int bad=0;
        for(int i=0;i<9;i++){
            bad+=compare(i,0);bad+=compare(i,.20f);bad+=compare(i,.45f);
        }
        printf("HDR truth findings %d\n",bad);
        return bad!=0;
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
