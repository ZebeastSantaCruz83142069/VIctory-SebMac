#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Sweep a warm probe through a cold floor and vice versa. Compile the
# production profile as-is and with its color correction disabled. Share
# the textures, packing conventions and dispatch with lamp-grid.sh.
umask 077
set -eu
src=${1:-"$(dirname "$0")/../metal-bridge.sh"}
grid=${2:-"$(dirname "$0")/lamp-grid.sh"}
[ -r "$src" ] && [ -r "$grid" ] || { echo "Expected metal-bridge.sh and lamp-grid.sh" >&2; exit 2; }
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
    sed -n '/^enum { N=160\*90,/,/^static uint32_t pixels\[/p; /^static void arrange(void)/,/^}/p; /^static double run(int variant,int readback)/,/^}/p' "$grid"
    cat <<'OBJC'
static void init(void) {
    device=MTLCreateSystemDefaultDevice(); assert(device);
    queue=[device newCommandQueue]; assert(queue);
    for(int i=0;i<2;i++){
        MTLCompileOptions *co=[MTLCompileOptions new];
        NSMutableDictionary *macros=[@{@"AMBIENT_AREA":@1,@"AMBIENT_LAYERS":@1,@"AMBIENT_POINTS":@1,
            @"AMBIENT_DEPTH_CACHE":@1,@"AMBIENT_LIGHT_GRID":@1,@"AMBIENT_ROWS":@1,
            @"SEB_LAMP_CONTACT":@1,@"AMBIENT_POSTS":@1,@"AMBIENT_BULBS":@1,@"AMBIENT_COVERAGE":@1} mutableCopy];
        if(!i)macros[@"SEB_LAMP_HUE"]=@0;
        co.preprocessorMacros=macros;
        NSError *error=nil;
        id<MTLLibrary> lib=[device newLibraryWithSource:[NSString stringWithUTF8String:AMBIENT_SOURCE] options:co error:&error];
        if(!lib){NSLog(@"%@",error);exit(2);}
        ps[i]=kernel(lib,@"ambient_hold");
    }
    cells=buf((F+1)*16);
    points=buf(N*112);
    light=target(MTLPixelFormatR32Uint,W,H,1);
}
static double yof(uint32_t pixel) {
    return .2126*channel(pixel,0)+.7152*channel(pixel,1)+.0722*channel(pixel,2);
}
static uint32_t packed(double *v,double power) {
    double peak=fmax(v[0],fmax(v[1],v[2]))*power;
    if(peak==0) return 0;
    int e;
    frexp(peak,&e);
    int shared=e+15;
    if(lround(ldexp(peak,24-shared))>=512) shared++;
    assert(shared>0 && shared<31);
    uint32_t out=(uint32_t)shared<<27;
    for(int k=0;k<3;k++) {
        long n=lround(ldexp(power*v[k],24-shared));
        assert(n>=0 && n<512);
        out|=(uint32_t)n<<(9*k);
    }
    return out;
}
enum { PROBE, MIRROR, REVERSE, BOTH, DUSK, DAY, NOFLOOR, CUSTOM, CAP, ZERO, DEEP, CASES };
static const char *names[]={"probe","mirror","reverse","both","dusk","day","off","custom","cap","blank","dim"};
static double field(int test,double u) {
    switch(test){
        case MIRROR:case REVERSE:case DEEP: return .25;
        case ZERO: return 0;
        default: return .15+1.7*u;
    }
}
static double reflection(int test,double u){
    switch(test){
        case PROBE:case ZERO:return 0;
        case CAP:return 6;
        case DEEP:return .2;
        case BOTH:return .15+1.7*(1-u);
        default:return .15+1.7*u;
    }
}
static const double sky[3]={.03,.0375,.05};
static const double base=.2126*.03+.7152*.0375+.0722*.05;
static void scene(int test) {
    s.held=.5f;s.reflect_least=test==NOFLOOR?0:test==CUSTOM?.17f:.15f;
    float *co=cells.contents,*pt=points.contents;
    double warm[3]={1,.27,.05},cool[3]={.09,.52,1};
    double *local=test==REVERSE?cool:warm;
    double *ref=test==BOTH?cool:local;
    double yl=.2126*local[0]+.7152*local[1]+.0722*local[2];
    double yr=.2126*ref[0]+.7152*ref[1]+.0722*ref[2];
    for(int k=0;k<3;k++) {
        local[k]/=yl;
        if(local!=ref) ref[k]/=yr;
        co[4*F+k]=sky[k];
        co[4*C+k]=base*local[k]*field(test,.5);
        for(int i=0;i<N;i++) {
            double u=((i%160)+.5)/160.;
            pt[12*i+4*k+3]=base*local[k]*field(test,u);
        }
    }
    co[4*F+3]=test==DAY?1:test==DUSK?.5:0;
    arrange();
    for(int x=0;x<W;x++)
        initial[x]=packed(ref,base*.15*reflection(test,(x+.5)/W));
    for(int y=1;y<H;y++)memcpy(initial+y*W,initial,W*sizeof(*initial));
}
// The analytic luminance bound is independent of the shader. A hard hue
// switch still obeys that bound, so also measure the largest RGB step.
static int measure(int test){
    static uint32_t a[W*H];double jump[2]={0},lum=0,worst=0,drift=0;
    int diff=0,outside=0;
    scene(test);
    for(int i=0;i<2;i++){
        run(i,1);
        if(!i)memcpy(a,pixels,sizeof a);
        else if(test>=DAY&&memcmp(a,pixels,sizeof a))outside++;
        for(int x=16;x<W-16;x++){
            double u=(x+.5)/W, y=yof(pixels[x]);
            double room=base*(s.mean_part*field(test,.5)+(1-s.mean_part)*field(test,u));
            double want=fmax(room,base)*s.reflect_least;
            double maxy=fmax(room,base)*s.held;
            double ref=fmin(maxy,fmax(want,yof(initial[x])));
            worst=fmax(worst,fabs(y-ref)/fmax(ref,base*.1));
            for(int k=0;k<3;k++)jump[i]=fmax(jump[i],fabs(channel(pixels[x],k)-channel(pixels[x-1],k))/(base*.15));
            if(!i)continue;
            if(a[x]!=pixels[x]){
                diff++;
                if(yof(initial[x])>1.02*want || test>=DAY)outside++;
            }
            drift+=y-yof(a[x]);lum+=yof(a[x]);
        }
    }
    printf("%-8s edges %.6f -> %.6f changed %d unexpected %d max-y-err %.6f flux-delta %.6f\n",
            names[test],jump[0],jump[1],diff,outside,worst,drift/fmax(lum,1e-6));
    int fail=outside||worst>.012||fabs(drift)>.003*lum;
    if(test==PROBE||test==MIRROR||test==REVERSE||test==BOTH)
        fail|=jump[0]<.35||jump[1]>.12*jump[0]||diff<50;
    if(test==DUSK)fail|=jump[1]>.62*jump[0];
    return fail;
}
static int cost(int test){
    enum { R=32 };
    double t[2][R],delta[R],order[2][R/2];
    scene(test);
    for(int k=-4;k<R;k++){
        double v[2];
        for(int j=0;j<2;j++) {
            int i=j^((k+4)&1);v[i]=run(i,0);
            if(!isfinite(v[i])||v[i]<=0)return 1;
        }
        if(k<0)continue;
        t[0][k]=v[0];t[1][k]=v[1];order[k&1][k/2]=delta[k]=v[1]-v[0];
    }
    for(int j=0;j<2;j++){qsort(t[j],R,sizeof(double),cmp);qsort(order[j],R/2,sizeof(double),cmp);}
    qsort(delta,R,sizeof(double),cmp);
    printf("hold-%s median %.1f -> %.1f us, paired %+.1f us, orders %+.1f %+.1f us\n",
            names[test],t[0][R/2],t[1][R/2],delta[R/2],order[0][R/4],order[1][R/4]);
    return 0;
}
int main(void){@autoreleasepool{
    init();
    int errors=0;
    for(int t=0;t<CASES;t++)errors+=measure(t);
    for(int t=0;t<CASES;t++)if(t==ZERO||t==BOTH||t==CAP||t==DAY)errors+=cost(t);
    printf("Chromatic reflection sweeps: %d failed.\n",errors);
    return errors?1:0;
}}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
