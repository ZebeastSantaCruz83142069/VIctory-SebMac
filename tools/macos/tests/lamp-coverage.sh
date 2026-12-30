#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# A half-size sample averages four source texels. Sweep the phase of a
# narrow emitting strip and of a dark strip, including seams. Require
# the same far list and cell data for ambiguous and stale inputs.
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
        co.preprocessorMacros=@{@"AMBIENT_AREA":@1,@"AMBIENT_LAYERS":@1,@"AMBIENT_COVERAGE":@(j),@"SEB_LAMP_CONTACT":@1};
        NSError *err=nil;
        id<MTLLibrary> lib=[device newLibraryWithSource:[NSString stringWithUTF8String:AMBIENT_SOURCE] options:co error:&err];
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
// Keep the actual R11G11B10 texels for a second, format-aware oracle.
// A 25% dark emitter over blue 1.0 mixes to 0.7578125, exactly between
// adjacent B10 values. The shader can only reconstruct the stored light.
// BULB_GRID separately checks exact ideal colors at every alignment.
static uint32_t bulbInput[W*H];
static float stored(uint32_t value,int k) {
    uint32_t mantissa=k==2?5u:6u;
    uint32_t component=(value>>(11*k))&((1u<<(mantissa+5u))-1u);
    assert(component>0u && (component>>mantissa)<31u);
    return ldexpf(1.0f+(float)(component&((1u<<mantissa)-1u))/(1u<<mantissa),
                  (int)(component>>mantissa)-15);
}
static void setup(int axis,int invert,int lit,int width,int mode,int density) {
    float *z=calloc(4*W*H,sizeof(float)); uint32_t *l=calloc(W*H,sizeof(uint32_t)); assert(l&&z);
    for(int y=0;y<H;y++) for(int x=0;x<W;x++) {
        int n=0;
        for(int k=0;k<4;k++) {
            int xx=x*2+(k&1),yy=y*2+(k>>1),p=axis?yy:xx;
            int phase=(p/20)%20;
            int mark=(p%20+20-phase)%20<width;
            if (mode==SINGLE) mark=xx%20==7 && yy%20==7;
            if (mode==CHECKER) mark=(xx+yy)&1;
            if (mode>=BULB) {
                // Keep the entire emitter in a cell. Exercise all four
                // alignments of the 2x2 source against the radiance grid.
                int u=xx%20,v=yy%20;
                int ox=8+(xx/20%2),oy=8+(yy/20%2);
                mark=u>=ox&&u<ox+2&&v>=oy&&v<oy+2;
                if(mode!=BULB&&mode!=BULB_GRID)mark=(u==7||u==8)&&(v==8||v==9);
                if(mode==PAIR_GAP)mark=(u==6||u==12)&&(v==8||v==9);
                if(mode==PAIR_FRACTIONS)
                    mark=(u==7&&v==8)||((u==8||u==9)&&(v==8||v==9)&&!(u==9&&v==9));
            }
            if (density>1 && (p/20)%density!=1) mark=0;
            if(mode>=JOIN) {
                // One column of the source on either side of the boundary.
                int q=axis?xx:yy, along=8+(q/20%2);
                mark=(p%40==19||(mode!=JOIN_SOLO&&p%40==20))&&(q%20==along||q%20==along+1);
            }
            int near=mark!=invert;
            z[yy*W*2+xx]=near?.1f/(mode==PAIR_SHALLOW?36:5):.1f/40;
            n+=near;
        }
        float a=(lit?n:4-n)*.25f;
        float r=a*4+(1-a)*(mode==BULB_GRID||mode>=JOIN?.25f:.125f);
        if(mode==JOIN_SPIKE && n>0 && n<4 && (axis?y:x)%20==10)r*=1.5f;
        if (mode==EQUAL||mode==PAIR_EQUAL) r=.25f;
        if (mode==PAIR_SPIKE && n==2 && x%10==4) r*=1.5f;
        if (mode==CONTRAST) r*=x%2==0 ? 2 : 1;
        if (mode==SPIKE && n>0 && n<4 && (axis?x:y)%10==2) r*=3;
        if (mode==CLIPPED && n>0 && n<4) r=128;
        l[y*W+x]=part(r,6)|(part(r*.5f,6)<<11)|(part(r*.25f,5)<<22);
    }
    if(mode==BULB)memcpy(bulbInput,l,sizeof bulbInput);
    [depth replaceRegion:MTLRegionMake2D(0,0,2*W,2*H) mipmapLevel:0 withBytes:z bytesPerRow:2*W*4];
    [light replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:l bytesPerRow:W*4];
    free(l); free(z);
}
static double render(int j,int mode,int count) {
    @autoreleasepool {
        memset(cells[j].contents,0,BYTES);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
        [e setBuffer:cells[j] offset:0 atIndex:0];
        for(int run=0;run<count;run++) for(int i=0;i<3;i++) {
            if (i||run) [e memoryBarrierWithScope:MTLBarrierScopeBuffers];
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
        return (cb.GPUEndTime-cb.GPUStartTime)*1e6/count;
    }
}
static int check(int axis,int invert,int lit,int width,int mode) {
    setup(axis,invert,lit,width,mode,1);
    render(0,mode,1); render(1,mode,1);
    const float (*old)[4]=cells[0].contents,(*now)[4]=cells[1].contents;
    int tiny=mode==BULB||mode==BULB_GRID||mode==JOIN;
    if ((mode!=STRIPE && !tiny) || width==4) {
        int bad=memcmp(old,now,BYTES)!=0;
        if (bad) fprintf(stderr,"control mismatch, axis %d invert %d lit %d width %d mode %d\n",axis,invert,lit,width,mode);
        return bad;
    }
    int missed[2]={0}; double energy[2]={0},maximum=0;
    for(int m=0;m<2;m++) for(int i=0;i<C;i++) {
        const float (*v)[4]=m?now:old;
        float area=mode==JOIN?.005f:tiny?.01f:width*.05f;
        float near=invert?1-area:area;
        int lost=fabsf(v[i][3]-near)>.0001f || fabsf(v[FAR_AT+i][3]-(1-near))>.0001f;
        for(int k=0;k<3;k++) {
            float dark=mode==BULB_GRID||mode==JOIN?.25f:.125f;
            float a=(lit?4:dark)/(1<<k),b=(lit?dark:4)/(1<<k);
            double expected=near*a+(1-near)*b;
            if(mode==BULB) {
                const int x=i%64,y=i/64;
                const uint32_t *base=bulbInput+10*y*W+10*x;
                // The spot starts at (8+phaseX, 8+phaseY) in its 20x20 cell.
                // Thus (4,4) has weight 1, 1/2 or 1/4 for that spot.
                const float known=stored(base[0],k);
                const float mix=stored(base[4*W+4],k);
                const float spot=known+ldexpf(mix-known,(x&1)+(y&1));
                float ideal=invert?b:a;
                if(spot!=ideal){
                    assert(k==2&&(x&1)&&(y&1)&&ideal==.03125f);
                    assert(spot==.0625f);
                }
                if(invert)b=spot;else a=spot;
                // Sum all 100 actual input samples independently of the
                // geometry, the layer reconstruction and the shader.
                expected=0;
                for(int row=0;row<10;row++)for(int col=0;col<10;col++)
                    expected+=stored(base[row*W+col],k);
                expected/=100.0;
            }
            lost|=fabsf(v[i][k]-a)>.0005f || fabsf(v[FAR_AT+i][k]-b)>.0005f;
            double diff=fabs(v[i][k]*v[i][3]+v[FAR_AT+i][k]*v[FAR_AT+i][3]-expected);
            if (!isfinite(diff)) return 1;
            energy[m]+=diff;
            if (m) maximum=fmax(maximum,diff);
        }
        missed[m]+=lost;
    }
    printf("%s axis=%d gap=%d bright-near=%d width=%d wrong cells %d/%d of %d, mean absolute energy error %.6f/%.6f peak %.6f\n",
       mode==BULB?"bulb-stored":mode==BULB_GRID?"bulb-exact":mode==JOIN?"bulb-join":"stripe",axis,invert,lit,width,missed[0],missed[1],C,energy[0]/(3*C),energy[1]/(3*C),maximum);
    return missed[0]<C/4 || missed[1] || now[COUNT_AT][0]!=C || maximum>.0001;
}
static int cmp(const void *a,const void *b) {
    double x=*(const double*)a,y=*(const double*)b;
    return (x>y)-(x<y);
}
static void cost(int density) {
    setup(0,0,1,1,STRIPE,density);
    enum { R=16, B=24 };
    double t[2][R],pair[R];
    for(int i=-2;i<R;i++) {
        for(int j=0;j<2;j++) {
            int v=j^(i&1); double us=render(v,STRIPE,B);
            if(i>=0) t[v][i]=us;
        }
        if(i>=0) pair[i]=t[1][i]-t[0][i];
    }
    qsort(pair,R,sizeof(double),cmp);
    for(int v=0;v<2;v++) qsort(t[v],R,sizeof(double),cmp);
    printf("place+keep+mean, affected columns 1/%d, median us %.3f/%.3f paired delta %.3f\n",
           density,(t[0][7]+t[0][8])*.5,(t[1][7]+t[1][8])*.5,(pair[7]+pair[8])*.5);
}
int main(void) {
    @autoreleasepool {
        init();
        int failures=0;
        for(int axis=0;axis<=1;axis++) for(int invert=0;invert<=1;invert++) for(int lit=0;lit<=1;lit++) {
            for(int w=1;w<=4;w*=2) failures+=check(axis,invert,lit,w,STRIPE);
            for(int m=1;m<SCENES;m++) failures+=check(axis,invert,lit,1,m);
        }
        if(getenv("LAMP_TIMING")) {cost(8);cost(1);}
        printf("Coverage failures %d\n",failures);
        return failures!=0;
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
