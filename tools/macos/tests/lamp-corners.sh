#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Move a 2x2 light through every phase of the area grid, including
# seams and corners. The control changes just the quarter-area case.
# All other depth, color and coverage tests run on the same shaders.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src=${1:-"$here/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
before=$tmp/half.sh
[ "$(grep -c 'bool split = separate && area <= 0.5f' "$src")" -eq 1 ]
sed '/bool split = separate && area <= 0.5f/s/area <= 0.5f/area == 0.5f/' "$src" > "$before"
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdint.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
OBJC
    echo '#define AMBIENT_SOURCE BEFORE_LAYER'
    sed -n '/^#define PACK_RGB9E5 /,/^$/p; /^static const char \*AMBIENT_SOURCE =/,/^    ".*";$/p' "$before"
    echo '#undef AMBIENT_SOURCE'
    echo '#undef PACK_RGB9E5'
    sed -n '/^#define PACK_RGB9E5 /,/^$/p; /^static const char \*AMBIENT_SOURCE =/,/^    ".*";$/p' "$src"
    cat <<'OBJC'
enum { W=640,H=360,C=64*36,FAR_AT=2*C+4,NEXT_AT=4*C+4,COUNT_AT=8*C+4,BYTES=(COUNT_AT+577)*16+C*576 };
static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLComputePipelineState> ps[2][3];
static id<MTLBuffer> cells[2];
static id<MTLTexture> depth,light;

static id<MTLTexture> image(MTLPixelFormat fmt,int w,int h) {
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt width:w height:h mipmapped:NO];
    d.usage=MTLTextureUsageShaderRead; d.storageMode=MTLStorageModeShared;
    id<MTLTexture> t=[device newTextureWithDescriptor:d]; assert(t); return t;
}
static void init(void) {
    device=MTLCreateSystemDefaultDevice(); assert(device);
    queue=[device newCommandQueue]; assert(queue);
    for(int j=0;j<2;j++) {
        MTLCompileOptions *co=[MTLCompileOptions new];
        co.preprocessorMacros=@{@"AMBIENT_AREA":@1,@"AMBIENT_LAYERS":@1,@"AMBIENT_COVERAGE":@1,@"SEB_LAMP_CONTACT":@1};
        NSError *err=nil;
        id<MTLLibrary> lib=[device newLibraryWithSource:[NSString stringWithUTF8String:(j ? AMBIENT_SOURCE : BEFORE_LAYER)] options:co error:&err];
        if (!lib) { NSLog(@"%@",err); exit(2); }
        NSArray *names=@[@"ambient_place",@"ambient_keep",@"ambient_mean"];
        for (int i=0;i<3;i++) {
            id<MTLFunction> f=[lib newFunctionWithName:names[i]];
            ps[j][i]=[device newComputePipelineStateWithFunction:f error:&err];
            if (!ps[j][i]) { NSLog(@"%@",err); exit(2); }
            assert(ps[j][i].threadExecutionWidth==32);
        }
        cells[j]=[device newBufferWithLength:BYTES options:MTLResourceStorageModeShared];
        assert(cells[j]);
    }
    depth=image(MTLPixelFormatR32Float,2*W,2*H);
    light=image(MTLPixelFormatRG11B10Float,W,H);
}
enum Scene { STRIPE, CONTRAST, SINGLE, SPIKE, CLIPPED, EQUAL, STALE, RESIZED, CHECKER,
             BULB, BULB_GRID, PAIR_GAP, PAIR_FRACTIONS, PAIR_SPIKE, PAIR_EQUAL, PAIR_SHALLOW, JOIN, JOIN_SOLO, JOIN_SPIKE, SCENES };
// Positive, normal powers and their sums, packed as R11G11B10.
static uint32_t part(float c,int bits) {
    if (c==0) return 0;
    int e=0;
    float m=frexpf(c,&e);
    assert(e>-14 && e<17);
    return ((e+14)<<bits)+(uint32_t)lroundf((2*m-1)*(1<<bits));
}
static void render(int j,int mode) {
    @autoreleasepool {
        memset(cells[j].contents,0,BYTES);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
        [e setBuffer:cells[j] offset:0 atIndex:0];
        [e setTexture:light atIndex:2];
        for(int i=0;i<3;i++) {
            if (i) [e memoryBarrierWithScope:MTLBarrierScopeBuffers];
            [e setComputePipelineState:ps[j][i]];
            uint32_t args[29]={0};
            args[3]=0x3dcccccd; args[4]=0x3ee66666;
            args[7]=i ? W : 2*W-(mode==RESIZED?2:0); args[8]=i ? H : 2*H;
            args[11]=i || mode!=STALE ? 10 : 4;
            [e setBytes:args length:sizeof args atIndex:2];
            if (i<2) [e setTexture:(i?light:depth) atIndex:1];
            MTLSize grid=i==2?MTLSizeMake(1,1,1):MTLSizeMake(64,36,1);
            [e dispatchThreadgroups:grid threadsPerThreadgroup:MTLSizeMake(32,1,1)];
        }
        [e endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); exit(2); }
    }
}

enum Fault { CLEAN=0,MISSING,WRONG_MASK,WRONG_DEPTH,WRONG_TINT,WRONG_PLAIN,DIM,CLOSE,
             FLAT,TOO_BRIGHT,EXTRA,REJECT_STALE,REJECT_SIZE,DIAGONAL,OFFSET,NF };
static int block[32*18],hits[C];
static const char *faults[]={"clean","three","nonadjacent","depth","tint","background","dim","shallow",
           "flat","clipped","extra","stale","size","diagonal","offset"};
// A 40x40 block is sufficient for every phase of a 2x2 source moving
// across a 20x20 cell. Shuffle positions to expose indexing errors.
static void prepare(int gap,int lit,int fault,int shift){
    float *z=calloc(4*W*H,sizeof(float));uint32_t *l=calloc(W*H,sizeof(uint32_t));assert(z&&l);
    memset(hits,0,sizeof hits);
    for(int i=0;i<32*18;i++)block[i]=i<400?(137*i+shift)%400:-1;
    for(int y=0;y<H;y++)for(int x=0;x<W;x++){
        int slot=(y/20)*32+x/20,ph=block[slot];
        int left=fault?19:ph%20,top=fault?19:ph/20;
        int se=x%20>=10&&y%20>=10,n=0;
        for(int k=0;k<4;k++){
            int u=2*(x%20)+(k&1),v=2*(y%20)+(k>>1);
            int mark=ph>=0&&u>=left&&u<left+2&&v>=top&&v<top+2;
            if(fault==MISSING&&se)mark=0;
            if(fault==DIAGONAL&&((u>=20)!=(v>=20)))mark=0;
            if(fault==WRONG_MASK&&se)mark=ph>=0&&u==24&&v==24;
            if(fault==EXTRA&&ph>=0&&u==20&&v==21)mark=1;
            if(fault==OFFSET&&ph>=0&&se)mark=u==22&&v==20;
            int near=mark!=gap;
            float d=near?(fault==CLOSE?36.f:5.f):40.f;
            if(fault==WRONG_DEPTH&&mark&&se)d*=1.40f;
            z[(2*y+(k>>1))*2*W+2*x+(k&1)]=.1f/d;
            hits[(y/10)*64+x/10]+=mark;
            n+=near;
        }
        float p=(lit?n:4-n)*.25f,r=.25f+p*(4-.25f);
        if(fault==WRONG_TINT&&se&&n>0&&n<4)r*=1.5f;
        if(fault==WRONG_PLAIN&&x%20==11&&y%20==11)r*=1.5f;
        if(fault==DIM)r=.25f+p*.015625f;
        if(fault==FLAT)r=.25f;
        if(fault==TOO_BRIGHT&&n>0&&n<4)r=128.f;
        l[y*W+x]=part(r,6)|(part(r*.5f,6)<<11)|(part(r*.25f,5)<<22);
    }
    [depth replaceRegion:MTLRegionMake2D(0,0,2*W,2*H) mipmapLevel:0 withBytes:z bytesPerRow:8*W];
    [light replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:l bytesPerRow:4*W];
    free(z);free(l);
}
static int category(int phase){
    int x=phase%20,y=phase/20;
    if(x==19&&y==19)return 3;
    if(x==19||y==19)return 2;
    return (x^y)&1;
}
// R11G11B10 represents these colors and all quarter mixtures exactly.
static int verify(int variant,int gap,int lit,int shift){
    const float (*v)[4]=cells[variant].contents,(*orig)[4]=cells[0].contents;
    int problem[400]={0},covered[400]={0},counts[4]={0},bad=0,other=0,wrong=0;
    double errs[400]={0},peak=0;
    for(int i=0;i<C;i++){
        int bx=(i%64)/2,by=(i/64)/2,phase=block[by*32+bx];
        if(variant&&phase!=399)for(int f=0;f<4;f++){
            int base=(int[]){0,C+1,FAR_AT,FAR_AT+C}[f];
            other+=!!memcmp(orig[base+i],v[base+i],16);
        }
        int h=hits[i]; if(!h)continue;
        assert(phase>=0);covered[phase]+=h;
        double nf=gap?1.-h/400.:h/400.;
        int fail=fabs(v[i][3]-nf)>.0001||fabs(v[FAR_AT+i][3]-(1.-nf))>.0001;
        for(int k=0;k<3;k++){
            double a=(lit?4.:.25)/(1<<k),b=(lit?.25:4.)/(1<<k);
            double observed=v[i][k]*v[i][3]+v[FAR_AT+i][k]*v[FAR_AT+i][3];
            double delta=observed-(nf*a+(1.-nf)*b);
            if(!k)errs[phase]+=delta;
            peak=fmax(peak,fabs(delta));
            fail|=!isfinite(delta)||fabs(v[i][k]-a)>.0005||fabs(v[FAR_AT+i][k]-b)>.0005||fabs(delta)>.0001;
        }
        if(fail){problem[phase]++;wrong++;}
    }
    for(int ph=0;ph<400;ph++){
        if(covered[ph]!=4){fprintf(stderr,"fixture missed phase %d\n",ph);exit(2);}
        counts[category(ph)]+=!problem[ph];
        bad+=problem[ph]!=(ph==399&&!variant?4:0);
    }
    double jump=0;
    const int adjacent[]={398,380,379,19,0,18,360,378};
    for(size_t i=0;i<sizeof adjacent/sizeof *adjacent;i++)
        jump=fmax(jump,fabs(errs[399]-errs[adjacent[i]]));
    printf("%s gap=%d lit-near=%d order=%d ordinary=%d/181 pair=%d/180 seam=%d/38 corner=%d/1 wrong-cells=%d changed-elsewhere=%d max-rgb-energy=%.7g corner-red-jump=%.7g far=%.0f\n",
        variant?"candidate":"baseline",gap,lit,shift,counts[0],counts[1],counts[2],counts[3],wrong,other,peak,jump,v[COUNT_AT][0]);
    if(variant)bad+=peak>.0001||jump>.0001||v[COUNT_AT][0]!=441.f;
    else bad+=jump<.03;
    return bad+!!other;
}
int main(void){@autoreleasepool{
    init();
    int issues=0,controls=0,changed=0;
    if(!strcmp(BEFORE_LAYER,AMBIENT_SOURCE)){fprintf(stderr,"Expected distinct A/B sources\n");return 2;}
    for(int gap=0;gap<2;gap++)for(int lit=0;lit<2;lit++){
        for(int j=0;j<3;j++){
            int shift=j*113;
            prepare(gap,lit,CLEAN,shift);
            render(0,BULB_GRID);issues+=verify(0,gap,lit,shift);
            render(1,BULB_GRID);issues+=verify(1,gap,lit,shift);
        }
        for(int f=1;f<NF;f++){
            prepare(gap,lit,f,0);
            int mode=f==REJECT_STALE?STALE:f==REJECT_SIZE?RESIZED:BULB_GRID;
            render(0,mode);render(1,mode);controls++;
            if(memcmp(cells[0].contents,cells[1].contents,BYTES)){
                printf("CONTROL changed gap=%d lit-near=%d %s\n",gap,lit,faults[f]);changed++;
            }
        }
    }
    printf("400 lamp positions %s, controls %d changed %d, unexpected findings %d\n","candidate",controls,changed,issues+changed);
    return issues+changed!=0;
}}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
