#!/bin/sh
# Invariants of the MetalFX finish pass. A varying channel keeps its original
# sharpening. A constant channel is protected against false color changes.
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
static Full pixels[2][N];
static uint32_t words[2][N],unshared[N];
static int errors;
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

static void pattern(Half *buf,int w,int h,int scene,int phase) {
    uint32_t seed=39;
    for(int y=0;y<h;y++)for(int x=0;x<w;x++){
        float z[3];
        seed=1664525u*seed+1013904223u;
        double off=(x%31)-15+phase*.25;
        double r=off*off+pow(((y%27)-13)*.75,2),t=exp(-.07*r);
        switch(scene) {
            case 0: // Fine achromatic detail.
                z[0]=z[1]=z[2]=.125+.6*(.5+.5*sin(.7*x)*cos(.56*y))+.1*(seed>>24)/255.;break;
            case 1: // Constant secondary channels under a red light.
                z[0]=.125+12*t;z[1]=.125;z[2]=.125;break;
            case 2: // Warm lamp over a cold road.
                z[0]=.03+30*t;z[1]=.09+8*t;z[2]=.21+1.75*t;break;
            case 3: // Adjacent colored lights with narrow specular streaks.
                z[0]=.025+4*t+.5*(seed>>24)/255.;
                z[1]=.0625+1.5*exp(-.3*fabs(off+3));
                z[2]=.25+9*exp(-.17*(off-4)*(off-4))*exp(-.05*abs(y%29-14));break;
            case 4: // Bright plateaus within the packed and half-float range.
                z[0]=(float[]){.25,4096,5000,8192,16384,32768,64000}[(x/9+y/11)%7];
                z[1]=.5*z[0];z[2]=.25*z[0];break;
            case 5: // Invalid samples beside normal light.
                for(int c=0;c<3;c++)z[c]=(float[]){1,.125,.25,.5,-1,NAN,-INFINITY,INFINITY}[(seed>>(c*3))&7];break;
            case 6: // A red line swept through subpixel phases.
                z[0]=.0625+8*fmax(0,1-fabs(off));z[1]=.125;z[2]=.25;break;
            default: // Colored gradients and high-frequency paint.
                z[0]=.2+.1*cos(.73*x)+.08*sin(.37*y);
                z[1]=.25+.11*sin(.24*x)+.045*cos(.6*y);
                z[2]=.2+.08*cos(.17*x+.12*y)+.08*(seed>>24)/255.;
        }
        for(int c=0;c<3;c++)buf[y*w+x].v[c]=z[c];
        buf[y*w+x].v[3]=(seed>>28)/16.f;
    }
}

static void load_input(void) {
    [source replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:data bytesPerRow:W*8];
}
static int invariant(int scene,int phase,int channel,int hdr,float amount) {
    Params p={W,H,amount,hdr,1,1};
    pattern(data,W,H,scene,phase);
    for(int i=0;i<N;i++){
        __fp16 swap=data[i].v[channel];data[i].v[channel]=data[i].v[0];data[i].v[0]=swap;
    }
    load_input();
    for(int v=0;v<2;v++){
        run(v,0,p,1,pixels[v]);run(v,2,p,1,words[v]);
    }
    run(1,1,p,1,unshared);
    int bad=0,wrong[2]={0},clipped[2]={0},moved=0,protected=0;
    double max_error[2]={0};
    for(int i=0;i<N;i++){
        int x=i%W,y=i/W;
        int at[5]={i,y?i-W:i,x?i-1:i,x<W-1?i+1:i,y<H-1?i+W:i};
        bad+=words[1][i]!=unshared[i];
        bad+=pixels[1][i].v[3]!=data[i].v[3];
        if(!hdr||!amount||scene==0)bad+=words[1][i]!=words[0][i];
        int all_vary=1;
        if(scene==5)continue;
        for(int c=0;c<3;c++){
            double v=data[i].v[c];
            int same=1;
            for(int k=1;k<5;k++)same&=data[at[k]].v[c]==v;
            all_vary&=!same;
            if(same&&hdr&&amount){
                protected++;
                for(int m=0;m<2;m++){
                    double step=ldexp(.500001,(int)(words[m][i]>>27)-24);
                    double diff=fabs(pixels[m][i].v[c]-v);
                    max_error[m]=fmax(max_error[m],diff);
                    wrong[m]+=diff>1e-6;
                    clipped[m]+=fabs(component(words[m][i],c)-v)>step;
                }
            } else if(scene!=4){
                moved+=pixels[0][i].v[c]!=pixels[1][i].v[c];
            }
            bad+=!isfinite(pixels[1][i].v[c]);
        }
        if(all_vary&&scene!=4)bad+=words[0][i]!=words[1][i];
    }
    if(scene==5) {
        // The result with NaN and both infinities must agree bit-for-bit
        // with applying the input validity policy before dispatch.
        for(int i=0;i<N;i++)for(int c=0;c<3;c++)
            if(!isfinite(data[i].v[c])||data[i].v[c]<0)data[i].v[c]=0;
        load_input();
        run(1,0,p,1,pixels[0]);run(1,2,p,1,words[0]);
        bad+=!!memcmp(words[0],words[1],sizeof words[0]);
        bad+=!!memcmp(pixels[0],pixels[1],sizeof pixels[0]);
    }
    if(amount&&hdr&&(scene==1||scene==4))bad+=wrong[0]<50;
    bad+=wrong[1]+clipped[1]+moved;
    printf("scene%d phase%d color%d hdr%d amount%.2f constant%d violations%d/%d peak%.6f/%.6f packed%d/%d moved%d findings%d\n",
       scene,phase,channel,hdr,amount,protected,wrong[0],wrong[1],max_error[0],max_error[1],clipped[0],clipped[1],moved,bad);
    return bad;
}
static int cmp(const void *a,const void *b){
    double x=*(const double*)a,y=*(const double*)b;return (x>y)-(x<y);
}
static void timing(int scene){
    enum{ X=1920,Y=1080,R=26,Q=7 };
    targets(X,Y);
    Half *ptr=malloc(X*Y*sizeof *ptr);assert(ptr);pattern(ptr,X,Y,scene,0);
    [source replaceRegion:MTLRegionMake2D(0,0,X,Y) mipmapLevel:0 withBytes:ptr bytesPerRow:X*8];free(ptr);
    Params p={X,Y,.6f,1,1,1};double t[2][R],paired[R];
    for(int i=-4;i<R;i++){
        for(int j=0;j<2;j++){
            int v=j^(i&1);double us=run(v,2,p,Q,NULL);
            if(i>=0)t[v][i]=us;
        }
        if(i>=0)paired[i]=t[1][i]-t[0][i];
    }
    qsort(paired,R,sizeof(double),cmp);
    for(int v=0;v<2;v++)qsort(t[v],R,sizeof(double),cmp);
    printf("Packed 1080p scene %d %d alternating pairs of %d, median us %.3f/%.3f paired delta %.3f p10 %.3f p90 %.3f\n",
         scene,R,Q,.5*(t[0][12]+t[0][13]),.5*(t[1][12]+t[1][13]),.5*(paired[12]+paired[13]),paired[2],paired[23]);
}

int main(void) {
    @autoreleasepool {
        init();
        for(int color=0;color<3;color++)for(int phase=-2;phase<=2;phase++){
            errors+=invariant(1,phase,color,1,.6f);
            errors+=invariant(6,phase,color,1,.6f);
        }
        for(int scene=0;scene<8;scene++)errors+=invariant(scene,0,0,1,1.f);
        for(int scene=0;scene<4;scene++){
            errors+=invariant(scene,0,0,1,0);
            errors+=invariant(scene,0,0,0,.6f);
        }
        if(getenv("LAMP_TIMING")){timing(3);timing(7);}
        printf("Highlight findings %d\n",errors);return errors!=0;
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
