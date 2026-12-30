#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Compare the real generated-frame detail filter to analytic pixel coverage.
# Requires macOS with Metal. No game images, caches or installed build.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
bridge=${1:-"$here/../metal-bridge.sh"}
helper=${2:-"$here/fg-motion.sh"}
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
{
cat <<'C'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <math.h>
#include <assert.h>
C
sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$helper"
printf '%s\n' 'const char *source="#include <metal_stdlib>\nusing namespace metal;\n"'
sed -n '/^    "struct K {\\n"$/,/^    "constexpr sampler nearClamp/p; /^    "static inline float3 pq_encode(/,/^    "static inline float4 bilinear(/p; /^    "static inline float3 crisp(/,/^    "}\\n"$/p' "$bridge"
# Keep the same sampler and original low-contrast filter as controls.
sed -n '/^    "static inline float3 crisp(/,/^    "}\\n"$/p' "$bridge" | sed '/^    "    if (steps.g > [0-9]/,/^    "    }\\n"$/d; s/ crisp(/ prior(/'
cat <<'C'
"kernel void test(T a[[texture(0)]],T b[[texture(1)]],constant float2 *offset[[buffer(0)]],device float2 *out[[buffer(1)]],uint2 p[[thread_position_in_grid]]){\n"
" K k={}; k.flags=513u; k.osz=uint2(a.get_width(),a.get_height());\n"
" uint m=p.y/192; float2 q=float2(p)+0.5f,s=offset[(p.x/32u)%8u],x=q+s,y=q-s;\n"
" float g=m==10?1.2f:1.0f,w=m==11?0.0f:0.5f;\n"
" float3 l=bilinear(k,a,x).rgb*g,r=bilinear(k,b,y).rgb;\n"
" out[p.y*k.osz.x+p.x]=float2(prior(k,a,b,x,y,l,r,g,1.0f,w).r,crisp(k,a,b,x,y,l,r,g,1.0f,w).r); }\n";
// Each 32x32 tile holds one combination of image, direction, phase and
// displacement. The central 12x12 pixels leave room for every filter tap.
enum{ W=2048,H=192*16 };
static const float delta[8][2]={{0,0},{.125f,-.25f},{.5f,0},{1.375f,.75f},{2,-1.5f},{3.5f,2.5f},{-5.25f,1.75f},{-7.55f,3.9f}};
static unsigned A[W*H],B[W*H],C[W*H];
// Exact integral of a half-plane over the unit pixel, a>=b>=0.
static double edge(double u,double a,double b){
 double t=(a+b)*.5-fabs(u);
 double v=t<=0 ? 0 : t>=b ? (t-b*.5)/a : t*t/(2*a*b);
 return u<0?v:1-v;
}
// Hard and soft edges, thin and wide stripes, grille, glint, low contrast,
// ramp, two repeated patterns, changed exposure and one-sided sampling.
static unsigned shade(int m,double x,double y,double c,double s,double f){
 double u=x*c+y*s+f,v=y*c-x*s-f,a=fmax(fabs(c),fabs(s)),b=fmin(fabs(c),fabs(s));
 double z=edge(u,a,b);
 if(m==1) z=.5+.5*erf(u/.97);
 if(m==2||m==3){double h=m==2?.55:1.6;z=edge(u+h,a,b)-edge(u-h,a,b);}
 if(m==4) z=.5+.5*cos(1.57*u)*cos(1.57*v);
 if(m==5) z=exp(-2.8*(u*u+v*v));
 if(m==6) z=.46+.08*z;
 if(m==7) z=.5+.068*u;
 if(m==8) z=.5+.5*sin(2.92*u);
 if(m==9) z=.5+.5*sin(2.02*u);
 unsigned code=lround(22+211*fmax(0,fmin(1,z)));
 return 0xff000000u|code*0x10101;
}
int main(void){@autoreleasepool {
 for(int j=0;j<H;j++)for(int i=0;i<W;i++){
  int k=j*W+i,h=(i/32)%8,m=j/192,opposed=m>=12;
  if(opposed)m-=12;
  double x=i%32-15.5,y=j%32-15.5,dx=delta[h][0],dy=delta[h][1];
  double angle=(i/256)*M_PI/8,c=cos(angle),s=sin(angle),f=((j/32)%6-2.5)/6;
  A[k]=shade(m,x-dx,y-dy,c,s,f);B[k]=shade(m,x+dx,y+dy,c,s,f);C[k]=shade(m,x,y,c,s,f);
  // On some crossings two different edges agree exactly at the middle.
  if(opposed){if(i/256%2==0) A[k]^=0x00ffffff; else A[k]=0xff808080u;}
 }
 id<MTLDevice>d=MTLCreateSystemDefaultDevice();
 id<MTLCommandQueue>q=[d newCommandQueue];
 if(!d||!q)return 2;
 NSError *err=nil;
 id<MTLLibrary>lib=[d newLibraryWithSource:[NSString stringWithUTF8String:source] options:nil error:&err];
 if(!lib){NSLog(@"%@",err);return 2;}
 id<MTLComputePipelineState>pipe=[d newComputePipelineStateWithFunction:[lib newFunctionWithName:@"test"] error:&err];
 if(!pipe){NSLog(@"%@",err);return 2;}
 id<MTLBuffer> buf=[d newBufferWithLength:W*H*8 options:MTLResourceStorageModeShared];
 if(!buf)return 2;
 id<MTLCommandBuffer>cb=[q commandBuffer];
 id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
 [e setComputePipelineState:pipe];
 [e setBytes:delta length:sizeof delta atIndex:0]; [e setBuffer:buf offset:0 atIndex:1];
 [e setTexture:texture(d,W,H,MTLPixelFormatRGBA8Unorm,A,4) atIndex:0];
 [e setTexture:texture(d,W,H,MTLPixelFormatRGBA8Unorm,B,4) atIndex:1];
 [e dispatchThreads:MTLSizeMake(W,H,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
 [e endEncoding];[cb commit];[cb waitUntilCompleted];assert(cb.status==MTLCommandBufferStatusCompleted);
 float(*p)[2]=buf.contents;
 // Hold each midpoint fixed while the endpoint offsets change. A filter
 // that improves a still but increases this variation can shimmer in motion.
 int fail=0;
 for(int m=0;m<16;m++){
  int n=0,changed=0,best=0,worst=0,stable=0,major=0,pk=0,u=0,v=0,w=0,z=0;
  for(int j=m*192;j<(m+1)*192;j++)for(int i=0;i<W;i++){
   if(i%32<10||i%32>=22||j%32<10||j%32>=22)continue;
   int k=j*W+i,h=i/32%8,t=C[k]&255;
   if(!isfinite(p[k][0])||!isfinite(p[k][1]))return 1;
   int l=lround(p[k][0]),r=lround(p[k][1]),a=abs(l-t),b=abs(r-t);
   n++;changed+=l!=r;best+=b<a;worst+=b>a;stable+=!h&&l!=r;major+=a<=1&&b>2;pk=fmax(pk,b-a);u+=a;v+=b;
   if(h){w+=labs(l-lround(p[k-32][0]));z+=labs(r-lround(p[k-32][1]));}
   if((m==6||m==7||m>=10)&&l!=r)fail++;
  }
  if(m<12)printf("detail %02d n=%d better=%d worse=%d peak=%d static=%d outliers=%d MAE %.4f -> %.4f phase %d -> %d\n",
                 m,n,best,worst,pk,stable,major,(double)u/n,(double)v/n,w,z);
  else printf("opposed %d n=%d changed=%d\n", m-12,n,changed);
  fail+=stable+major;
  if(m<10 && (v>u || z>w || pk>5))fail++;
  if((m==0||m==1||m==3) && v*100>95*u)fail++;
 }
 return fail?1:0;
}}
C
} | xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$d/q"
"$d/q"
