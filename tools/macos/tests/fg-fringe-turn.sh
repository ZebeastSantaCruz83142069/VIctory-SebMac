#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# sh fg-fringe-turn.sh [path/to/metal-bridge.sh] [path/to/macos/tests]
# Calibrated camera steps isolate the edge resolve. Paint both views and
# the exact midpoint separately. No game files or captured frames.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
bridge=${1:-"$here/../metal-bridge.sh"}
tests=${2:-"$here"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'EOF'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
EOF
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$bridge"
    sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$tests/fg-motion.sh"
    sed -n '/^static int distance8(/,/^}/p' "$tests/fg-fringe.sh"
    cat <<'EOF'
enum { R=256, W=2*R, tiles=R/8, at=4*R*R+4, words=at+64+8*32*18+W*W/4+8*tiles*tiles };
static uint32_t a[W*W],b[W*W],truth[W*W],out[2][W*W];
static float za[R*R],zb[R*R];
static __fp16 va[R*R][2],vb[R*R][2];

// Exact horizontal projection and box coverage of the illuminated segment.
static double yaw(double x,double angle,double lens) {
    return (cos(angle)*x+sin(angle)*lens)/(cos(angle)-sin(angle)*x/lens);
}
static double cover(double x,double lo,double hi) {
    return fmax(0.,fmin(x+.5,hi)-fmax(x-.5,lo));
}
// A world-space line x = intercept + slope*y is still a line in
// perspective. Project both boundaries independently. Integrate each
// clamped half-plane exactly across the unit pixel's vertical span.
struct line { double intercept,slope; };
static struct line edge(double intercept,double slope,double t,double lens){
    double z=cos(t)-sin(t)*intercept/lens;
    return (struct line){yaw(intercept,t,lens),slope/z};
}
static double integral(double x){ return x<=0 ? 0 : x<1 ? .5*x*x : x-.5; }
static double halfplane(struct line edge,double x,double y){
    const double q=edge.intercept+edge.slope*y-x+.5,d=fabs(edge.slope);
    if(q<=-.5*d)return 0;
    if(q>=1+.5*d)return 1;
    return (integral(q+.5*d)-integral(q-.5*d))/d;
}
static double coverage(const struct line *edge,double x,double y){
    return fmax(0.,fmin(1.,halfplane(edge[1],x,y)-halfplane(edge[0],x,y)));
}
static uint32_t paint(double light) {
    return 0xff000000u | (uint32_t)lround(12+214*light) |
           (uint32_t)lround(16+165*light)<<8 | (uint32_t)lround(29+75*light)<<16;
}
int main(void) { @autoreleasepool {
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[dev newCommandQueue];
    NSError *err=nil;
    if (!dev || !queue) return 2;
    MTLCompileOptions *opts=[MTLCompileOptions new];
    opts.preprocessorMacros=@{@"STABLE_FG":@1,@"FILL_FG":@1,@"CUT_PCT":@(FG_CUT_PCT),
        @"CAMERA_FG":@1,@"PLANE_FG":@1,@"HALO_FG":@1,@"RIM_FG":@1,@"EDGE_FG":@1,
        @"LIGHT_FG":@1,@"SLOPE_FG":@1,@"ROAD_FG":@1,@"LEFT_FG":@1,@"DETAIL_FG":@1,
        @"SHADE_FG":@2,@"LAMP_FG":@2,@"TRAFFIC_FG":@2};
    NSString *source=[NSString stringWithUTF8String:MVFG_SOURCE];
    id<MTLLibrary> lib=[dev newLibraryWithSource:source options:opts error:&err];
    if (!lib) { NSLog(@"%@",err); return 2; }
    NSMutableDictionary *control=[opts.preprocessorMacros mutableCopy];
    control[@"TRAIL_FG"]=@0; opts.preprocessorMacros=control;
    id<MTLLibrary> old=[dev newLibraryWithSource:source options:opts error:&err];
    if (!old) { NSLog(@"%@",err); return 2; }
    NSString *names[]={@"mvfg_prep",@"mvfg_cut",@"mvfg_keys",@"mvfg_scatter",@"mvfg_tiled",@"mvfg_resolve_sdr",@"mvfg_resolve_sdr"};
    id<MTLComputePipelineState> pipe[7];
    for (int i=0;i<7;i++) {
        id<MTLFunction> fn=[(i==5?old:lib) newFunctionWithName:names[i]];
        pipe[i]=[dev newComputePipelineStateWithFunction:fn error:&err];
        if (!pipe[i]) { NSLog(@"%@ %@",names[i],err); return 2; }
    }
    id<MTLBuffer> keys=[dev newBufferWithLength:words*4 options:MTLResourceStorageModeShared];
    MTLTextureDescriptor *desc=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                                                width:R height:R mipmapped:NO];
    desc.storageMode=MTLStorageModeShared; desc.usage=MTLTextureUsageShaderRead|MTLTextureUsageShaderWrite;
    id<MTLTexture> dil=[dev newTextureWithDescriptor:desc],level=[dev newTextureWithDescriptor:desc];
    if (!keys || !dil || !level) return 2;
    // A passing vehicle behind a stationary silhouette, then a world-fixed
    // stripe through five camera turns. The second set includes slanted
    // edges, with exact projected box coverage evaluated per pixel.
    const double angles[]={0,0,.018,.036,.062,.092,.121,.0114,.0261,.0493,.0915,.1189};
    enum { parked,passing,firstTurn,firstSlope=7,views=sizeof angles/sizeof angles[0] };
    enum { stripe,twins,controlCase,modes };
    int scenes=0,failed=0;
    for (int view=0;view<views;view++) {
        int gain[2]={0},repeat=0,fresh=0,worse=0,protectedChanges=0,oldBad=0;
        long long before=0,after=0;
        const int turn=view>=firstTurn,sloped=view>=firstSlope;
        for (int res=0;res<2;res++) for (int flip=0;flip<2;flip++)
        for (int sign=-1;sign<=1;sign+=2) for (int ofs=-1;ofs<=1;ofs++)
        for (int tilt=0;tilt<(sloped?2:1);tilt++) for (int mode=0;mode<modes;mode++) @autoreleasepool {
            const int side=res?2*R:3*R/2,mid=side/2;
            const double scale=(double)side/R,f=1.175,t=sign*angles[view];
            const double h=turn?0:sign*12*scale,cam=view==passing?-.25*2*h/scale:0;
            const double center=turn?.187*mid*ofs+.335:ofs?ofs*(mid-2*fabs(h)-4.5):.5;
            const double radius=turn?(flip?1.45:3.2):1.5;
            for (int j=0;j<R*R;j++) {
                const int row=flip?R-1-j/R:j/R,body=row<R/2;
                const double u=(j%R+.5)/(.5*R)-1,v=(j/R+.5)/(.5*R)-1;
                const double az=30/(cos(t)+sin(t)*u/f),bz=30/(cos(t)-sin(t)*u/f);
                za[j]=body?.03:.15*(10000-az)/(az*(10000-.15));
                zb[j]=body?.03:.15*(10000-bz)/(bz*(10000-.15));
                double dx=turn?.5*(yaw(u,2*t,f)-u):(row<R/2+8?2*h/scale:cam)/R;
                double dy=-.5*(v/(cos(2*t)-sin(2*t)*u/f)-v);
                va[j][0]=vb[j][0]=body?0:dx; va[j][1]=vb[j][1]=body?0:dy;
                if (turn && mode==controlCase && !body) {
                    va[j][0]=flip?-10000:-dx; va[j][1]=-dy;
                }
            }
            if (sloped) {
                const double slope=(tilt?.811:.253)*(ofs==1?-1:1);
                struct line edgeAt[3][2];
                for(int pose=-1;pose<=1;pose++)for(int side_=0;side_<2;side_++){
                    double intercept=center+(side_?radius:-radius);
                    edgeAt[pose+1][side_]=edge(intercept,slope,pose*t,f*mid);
                }
                for(int y=0;y<side;y++){
                    int row=flip?side-1-y:y;
                    double v=y+.5-mid;
                    for(int x=0;x<side;x++){
                        int j=y*side+x;
                        if(row<mid){ a[j]=b[j]=truth[j]=0xff216554u;continue; }
                        double u=x+.5-mid;
                        double aa=coverage(edgeAt[2],u,v),bb=coverage(edgeAt[0],u,v),tt=coverage(edgeAt[1],u,v);
                        if(mode==twins)aa=bb=tt=fmax(aa,bb);
                        a[j]=paint(flip?1-aa:aa);b[j]=paint(flip?1-bb:bb);truth[j]=paint(flip?1-tt:tt);
                    }
                }
            } else for (int pose=-1;pose<=1;pose++) {
                const double lo=yaw(center-radius,pose*t,f*mid)+pose*h;
                const double hi=yaw(center+radius,pose*t,f*mid)+pose*h;
                const double left=yaw(center,-t,f*mid)-h,right=yaw(center,t,f*mid)+h;
                for (int i=0;i<side;i++) {
                    const double x=i+.5-mid;
                    double q=cover(x,lo,hi);
                    if (mode==twins) q=fmax(cover(x,left-radius,left+radius),cover(x,right-radius,right+radius));
                    if (mode==controlCase && !turn) // Real continuing marks must survive the fixed-pair guard.
                        q=fmax(q,fmax(cover(x-2*h,lo,hi),cover(x+2*h,lo,hi)));
                    uint32_t color=paint(flip?1-q:q);
                    for (int y=0;y<side;y++) {
                        int row=flip?side-1-y:y;
                        (pose>0?a:pose<0?b:truth)[y*side+i]=row<mid?0xff216554u:
                            !turn && row>=mid+8*scale?paint(flip):color;
                    }
                }
            }
            struct fg_k k={.rsz={R,R},.rsz_a={R,R},.osz={side,side},.vscale={R,-R},.vscale_a={R,-R},
                           .t=.5f,.flags=513,.nearp=.15f,.farp=10000};
            memset(keys.contents,0,words*4);
            uint32_t *record=(uint32_t *)keys.contents+at;
            const int slots[]={0,12,24,40,52};
            const double steps[]={1,-1,1,.5,-.5};
            for (int i=0;i<5;i++) {
                double c=cos(2*t*steps[i]),s=sin(2*t*steps[i]);
                const float matrix[]={c,0,s*f,steps[i]*cam*60/R, 0,1,0,0, -s/f,0,c,0};
                memcpy(record+slots[i],matrix,sizeof matrix);
            }
            record[36]=2;record[38]=1;
            const float full=fabs(2*t);memcpy(record+37,&full,sizeof full);
            id<MTLTexture> img[]={
                texture(dev,side,side,MTLPixelFormatRGBA8Unorm,a,4),texture(dev,side,side,MTLPixelFormatRGBA8Unorm,b,4),
                texture(dev,R,R,MTLPixelFormatR32Float,zb,4),texture(dev,R,R,MTLPixelFormatRG16Float,vb,4),
                texture(dev,R,R,MTLPixelFormatR32Float,za,4),texture(dev,R,R,MTLPixelFormatRG16Float,va,4),dil,level,
                texture(dev,side,side,MTLPixelFormatRGBA8Unorm,NULL,4),texture(dev,side,side,MTLPixelFormatRGBA8Unorm,NULL,4)
            };
            id<MTLCommandBuffer> cb=[queue commandBuffer];
            id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
            const uint32_t zero=0;
            [e setBytes:&k length:sizeof k atIndex:0];[e setBuffer:keys offset:0 atIndex:1];
            [e setBytes:&zero length:4 atIndex:2];[e setBytes:&zero length:4 atIndex:4];
            for (int j=0;j<8;j++) [e setTexture:img[j] atIndex:j];
            [e setTexture:img[0] atIndex:9];
            for (int i=0;i<7;i++) {
                int groups=i==1||i==4?(R+63)/64:i>=5?side/8:tiles,block=i==4?16:8;
                if (i>=5) [e setTexture:img[8+i-5] atIndex:8];
                [e setComputePipelineState:pipe[i]];
                [e dispatchThreadgroups:MTLSizeMake(groups,groups,1) threadsPerThreadgroup:MTLSizeMake(block,block,1)];
                if (i<5) [e memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
            }
            [e endEncoding];[cb commit];[cb waitUntilCompleted];
            if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return 2; }
            for (int i=0;i<2;i++) [img[8+i] getBytes:out[i] bytesPerRow:4*side fromRegion:MTLRegionMake2D(0,0,side,side) mipmapLevel:0];
            ++scenes;
            const int first=mid+1;
            for (int row=first-4;row<=first+3;row++) for (int x=0;x<side;x++) {
                int j=(flip?side-1-row:row)*side+x;
                if (row<first || (turn && mode==controlCase)) {
                    protectedChanges+=out[0][j]!=out[1][j];continue;
                }
                int p=distance8(out[0][j],truth[j]),q=distance8(out[1][j],truth[j]);
                if (p<=12 && q>12) fresh++;
                worse+=q>p+1;
                if (mode==stripe) {
                    oldBad+=p>12;gain[res]+=p>12&&q<=12;before+=p;after+=q;
                } else if (mode==controlCase) repeat+=p>12&&q<=12;
                else protectedChanges+=out[0][j]!=out[1][j];
            }
        }
        printf("fringe view %d: baseline misses %d, recovered 1.5x %d 2x %d train %d, new %d, worse %d, "
               "protected changes %d, error %lld -> %lld\n",view,oldBad,gain[0],gain[1],repeat,fresh,worse,protectedChanges,before,after);
        // Do not let disabling corrections pass. A half-precision sample
        // can round by one code. Never introduce a new visible miss.
        failed+=fresh||worse||protectedChanges||gain[0]<12||gain[1]<12||(!turn&&repeat<24)||after>=before;
    }
    printf("fringe turns: %d scenes, failed groups %d\n",scenes,failed);
    return scenes==(views+views-firstSlope)*24*modes && !failed?0:1;
}}
EOF
} | xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/turn"
"$tmp/turn"
