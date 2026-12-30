#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Exercise ambient_mean under a moving HDR source and malformed sky samples.
# Compare with a CPU model and the same shader with night contact disabled.
umask 077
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
#include <stdio.h>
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
static id<MTLBuffer> cells;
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

static id<MTLTexture> sky;
static Settings s={.level=1,.width=640,.height=360,.dt=.025f,.follow=.1f,
                  .sky_gain=.108f,.sky_least=.05f,.sky_power=.4f,.sky_width=64,.sky_height=64,
                  .floor_r=.048f,.floor_g=.043f,.floor_b=.056f};
enum { SK_PLAIN, SK_GUARDED };
enum { SK_DARK, SK_SUN, SK_BADGREEN, SK_BADALL, SK_NEGATIVE, SK_NANONE, SK_HOT, SK_STEADY, SK_OVERCAST, SK_DAWN, SK_FLASH, SK_CUSTOM, SK_MISSING, SK_PAIR, SK_STRONG, SK_TOTAL };
static const char *names[]={"night","day","green+inf","all+inf","-inf","nan","moving","broad","cloudy","dawn","flash","custom","missing","pair","strong"};
static float texels[64*64*4];
static void init(void){
    device=MTLCreateSystemDefaultDevice();assert(device);queue=[device newCommandQueue];assert(queue);
    cells=buf((COUNT_AT+577)*16+C*576);
    sky=target(MTLPixelFormatRGBA32Float,64,64,0);
    NSString *src=[NSString stringWithUTF8String:AMBIENT_SOURCE];
    for(int i=0;i<2;i++){
        MTLCompileOptions *co=[MTLCompileOptions new];
        co.preprocessorMacros=@{@"AMBIENT_LAYERS":@1,@"AMBIENT_AREA":@1,@"AMBIENT_COVERAGE":@1,@"SEB_LAMP_CONTACT":@(i)};
        NSError *error=nil;
        id<MTLLibrary> lib=[device newLibraryWithSource:src options:co error:&error];
        if(!lib){NSLog(@"%@",error);exit(2);}
        ps[i]=kernel(lib,@"ambient_mean");
        assert(ps[i].threadExecutionWidth==32);
    }
}
static double yof(const double *v){return .2126*v[0]+.7152*v[1]+.0722*v[2];}
static const float spectrum[][3]={{8,8,8},{8,3,0.28f},{0.28f,1,8},{8,0,0},{0,8,0},{0,0,8}};
static int spectral;
static double dawn=.027;
static void scene(int test,int phase){
    s.sky_least=test==SK_CUSTOM?.015f:.05f;
    s.sky_width=test==SK_MISSING?0:64;
    for(int j=0;j<64*64;j++){
        double level=test==SK_SUN?.21:test==SK_DAWN?dawn:test==SK_OVERCAST?.10:test==SK_FLASH?3:.0008;
        int hot=(j/64==4 && j%64==phase);
        if(test==SK_STEADY&&j%8==4&&j/64==4)level=2;
        // Two moderate lights keep the sky dark enough that the isolated
        // peak test must use the runner-up. Also move a pair of HDR lights.
        if((test==SK_PAIR||test==SK_STRONG) && j/64==4 && (j%64==phase || j%64==phase+8))
            level=test==SK_PAIR?.3:6;
        for(int k=0;k<3;k++){
            float v=level*(.8+.16*k);
            if(hot){
                if(test==SK_BADALL||(test==SK_BADGREEN&&k==1))v=INFINITY;
                if(test==SK_NEGATIVE)v=-INFINITY;
                if(test==SK_NANONE&&k==2)v=NAN;
                if(test==SK_HOT||test==SK_CUSTOM||test==SK_DAWN||test==SK_OVERCAST||test==SK_MISSING)v=100;
                if(test==SK_DAWN)v=spectrum[spectral][k];
            }
            texels[4*j+k]=v;
        }
        texels[4*j+3]=1;
    }
    [sky replaceRegion:MTLRegionMake2D(0,0,64,64) mipmapLevel:0 withBytes:texels bytesPerRow:64*16];
}
static double run(int i,int count,int lanes,float *got){
    @autoreleasepool{
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        for(int j=0;j<count;j++){
            id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
            [e setComputePipelineState:ps[i]];[e setBuffer:cells offset:0 atIndex:0];
            [e setBytes:&s length:sizeof s atIndex:2];[e setTexture:sky atIndex:2];
            [e dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(lanes,1,1)];
            [e endEncoding];
        }
        [cb commit];[cb waitUntilCompleted];
        assert(cb.status==MTLCommandBufferStatusCompleted);
        if(got)memcpy(got,(float *)cells.contents+4*F,16);
        return (cb.GPUEndTime-cb.GPUStartTime)*1e6/count;
    }
}
static double smooth(double t){t=fmax(0,fmin(1,t));return t*t*(3-2*t);}
static void reference(double dest[4],int trim){
    if(!s.sky_width){dest[0]=s.floor_r;dest[1]=s.floor_g;dest[2]=s.floor_b;dest[3]=1;return;}
    double total[3]={0},sorted[64],maxvalue[3]={0},best=-1;
    int n=0;
    for(int y=4;y<64;y+=8)for(int x=4;x<64;x+=8){
        double rgb[3];
        for(int k=0;k<3;k++){
            float v=texels[4*(y*64+x)+k];
            rgb[k]=isfinite(v)?fmax(0,fmin(8,v)):0;
            total[k]+=rgb[k];
        }
        sorted[n++]=yof(rgb);
        if(yof(rgb)>best){best=yof(rgb);memcpy(maxvalue,rgb,sizeof rgb);}
    }
    qsort(sorted,64,sizeof(double),cmp);
    double night[3]={.6,.75,1};
    int stock=s.sky_least==.05f;
    if(trim&&stock&&best>0){
        double avg=(yof(total)-best)/63,limit=fmax(.05,sorted[62]*4);
        double day=smooth((avg-.0125)/.0375);
        double high=fmax(maxvalue[0],fmax(maxvalue[1],maxvalue[2]));
        double cap=best/(1.0+high/best*(best/fmin(limit,best)-1.0));
        double effective=1.0/((1-day)/cap+day/best);
        double cut=1-effective/best;
        for(int k=0;k<3;k++)total[k]-=cut*maxvalue[k];
    }
    double mean=yof(total)/64,t=fmin(1,mean/.05);
    for(int k=0;k<3;k++){
        double hue=(1-t)*night[k]+t*.5*(1+total[k]/(64*fmax(mean,1e-6)));
        dest[k]=hue*(s.sky_least+s.sky_gain*pow(mean,s.sky_power));
    }
    // The gate is initialized to daytime (1) and written only when
    // SEB_LAMP_CONTACT and the stock profile are both active.
    dest[3]=trim&&stock?smooth(mean/.05):1;
}
static int check(int test){
    float prev[4]={0};
    double jump=0,flip=0,worst=0,scalar=0,untrimmed=0,baseline=0;
    int bad=0;
    for(int phase=1;phase<=(test==SK_HOT?18:6);phase++){
        scene(test,phase);
        double ref[4],plain[4];
        reference(ref,1);reference(plain,0);
        float guard[4],old[4],one[4];
        run(SK_GUARDED,1,32,guard);run(SK_PLAIN,1,32,old);run(SK_GUARDED,1,1,one);
        for(int k=0;k<4;k++){
            bad+=!isfinite(guard[k])||!isfinite(one[k])||!isfinite(old[k]);
            worst=fmax(worst,fabs(guard[k]-ref[k]));
            scalar=fmax(scalar,fabs(guard[k]-one[k]));
            if(k<3){
                baseline=fmax(baseline,fabs(old[k]-plain[k]));
                untrimmed=fmax(untrimmed,fabs(old[k]-guard[k]));
                if(phase>1)jump=fmax(jump,fabs(guard[k]-prev[k]));
            }
        }
        if(phase>1)flip=fmax(flip,fabs(guard[3]-prev[3]));
        memcpy(prev,guard,sizeof prev);
    }
    int fail=bad||baseline>.0001||worst>.0001||scalar>.0001;
    if(test==SK_DAWN)fail|=flip>.08||jump>.005;
    if(test==SK_HOT)fail|=flip>.01||jump>.004||untrimmed<.04;
    if(test==SK_BADGREEN||test==SK_BADALL||test==SK_NEGATIVE||test==SK_NANONE)fail|=flip>.001||jump>.001;
    if(test!=SK_HOT&&test!=SK_DAWN)fail|=untrimmed>.0001;
    if(test==SK_STRONG||test==SK_PAIR)fail|=jump<.005;
    printf("%-10s RGB step %.6f, gate step %.6f, corrected %.6f, CPU error %.6f, scalar %.6f%s\n",
           names[test],jump,flip,untrimmed,worst,scalar,fail?" FAIL":"");
    return fail;
}
// Cross dusk with a steady point, and also blink the point as it
// crosses the 8x8 grid. Distinguish clipping flicker from a fast change
// in exposure caused by the ambient sky itself.
static int sweep(void){
    int bad=0;
    double flip=0,jump=0,drift=0,peak=0,change=0;
    float last[4]={0};
    for(int i=0;i<=60;i++){
        dawn=i*.001;
        float v[2][4];
        for(int j=0;j<2;j++){
            scene(SK_DAWN,3+j);
            run(SK_GUARDED,1,32,v[j]);
            double ref[4];reference(ref,1);
            for(int k=0;k<4;k++){
                bad+=!isfinite(v[j][k]);
                peak=fmax(peak,fabs(ref[k]-v[j][k]));
            }
        }
        double step=fabs(v[1][3]-v[0][3]);
        if(step>flip){flip=step;change=dawn;}
        for(int k=0;k<3;k++){
            jump=fmax(jump,fabs(v[1][k]-v[0][k]));
            if(i)drift=fmax(drift,fabs(v[1][k]-last[k]));
        }
        memcpy(last,v[1],sizeof last);
    }
    int fail=bad||peak>.0001||flip>.16||drift>.005;
    printf("dusk range gate %.6f at %.3f RGB pulse %.6f brightness step %.6f CPU error %.6f%s\n",
        flip,change,jump,drift,peak,fail?" FAIL":"");
    return fail;
}
static int colors(void){
    const double levels[]={.0008,.0125,.027,.038,.049,.080};
    int bad=0;
    for(spectral=0;spectral<6;spectral++)for(int env=0;env<6;env++){
        dawn=levels[env];
        float out[2][2][4];
        for(int phase=0;phase<2;phase++){
            scene(SK_DAWN,3+phase);
            for(int mode=0;mode<2;mode++){
                run(mode,1,32,out[mode][phase]);
                double ref[4];reference(ref,mode);
                for(int k=0;k<4;k++)if(!isfinite(out[mode][phase][k]) || fabs(out[mode][phase][k]-ref[k])>.0001) {
                    if(bad<6)printf("mismatch spectrum %d env %d phase %d guard %d component %d expected %.7f got %.7f\n",spectral,env,phase,mode,k,ref[k],out[mode][phase][k]);
                    ++bad;
                }
            }
        }
        double mx[2]={0};
        for(int mode=0;mode<2;mode++)for(int k=0;k<3;k++)
            mx[mode]=fmax(mx[mode],fabs(out[mode][1][k]-out[mode][0][k]));
        if(env<=1 && mx[1]>.004) ++bad;
        if(env==5 && fabs(mx[1]-mx[0])>.0001) ++bad;
        printf("spectral %d environment %.4f plain %.6f guarded %.6f gate %.6f\n",spectral,dawn,mx[0],mx[1],fabs(out[1][1][3]-out[1][0][3]));
    }
    return bad;
}
int main(void){@autoreleasepool{
    init();int failed=0;
    for(int i=0;i<SK_TOTAL;i++)failed+=check(i);
    failed+=sweep();
    failed+=colors();
    printf("Sky sweep failures %d\n",failed);
    return failed?1:0;
}}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
