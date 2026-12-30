#!/bin/sh
# Real R7 ambient passes through a set of compact lights and openings.
# The CPU integrates both visible surfaces of each cell in double precision,
# with no subsampled depth points, averaged light texels or camera noise.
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
static id<MTLComputePipelineState> ps[4][5];
static id<MTLBuffer> cells, points, zbuf;
static id<MTLTexture> previous, present, energy, light, sky;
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
static uint32_t part(float c,int bits) {
    if (c==0) return 0;
    int e=0;
    float m=frexpf(c,&e);
    assert(e>-14 && e<17);
    return ((e+14)<<bits)+(uint32_t)lroundf((2*m-1)*(1<<bits));
}
static double channel(uint32_t v,int k) {
    return ldexp((v>>(k*9))&511,(int)(v>>27)-24);
}
static int cmp(const void *a,const void *b) {
    double x=*(const double*)a,y=*(const double*)b;
    return (x>y)-(x<y);
}
static void init(void) {
    device=MTLCreateSystemDefaultDevice(); assert(device);
    queue=[device newCommandQueue];assert(queue);
    for (int i=0;i<4;i++) {
        MTLCompileOptions *co=[MTLCompileOptions new];
        co.preprocessorMacros=@{@"AMBIENT_AREA":@1,@"AMBIENT_LAYERS":@1,@"AMBIENT_COVERAGE":@1, @"AMBIENT_ROWS":@1, @"AMBIENT_LIGHT_GRID":@1, @"AMBIENT_BULBS":@((i>>1)&1),
                                    @"AMBIENT_POINTS":@1,@"AMBIENT_POSTS":@(i&1),@"AMBIENT_DEPTH_CACHE":@1,@"SEB_LAMP_CONTACT":@1};
        NSError *err=nil;
        id<MTLLibrary> lib=[device newLibraryWithSource:[NSString stringWithUTF8String:AMBIENT_SOURCE] options:co error:&err];
        if(!lib) {NSLog(@"%@",err);exit(2);}
        NSArray *names=@[@"ambient_place",@"ambient_keep",@"ambient_mean",@"ambient_gather",@"ambient_raise"];
        for (int k=0;k<5;k++) {
            ps[i][k]=kernel(lib,names[k]);
            assert(ps[i][k].threadExecutionWidth==32);
        }
    }
    cells=buf((COUNT_AT+577)*16+C*576); points=buf(N*112+64); zbuf=buf(N*4);
    previous=target(MTLPixelFormatR32Float,W,H,0); present=target(MTLPixelFormatR32Float,W,H,0);
    energy=target(MTLPixelFormatRG11B10Float,W/2,H/2,0); light=target(MTLPixelFormatR32Uint,W,H,1);
    sky=target(MTLPixelFormatRGBA32Float,8,8,0);
    float dark[8*8*4]={0}; [sky replaceRegion:MTLRegionMake2D(0,0,8,8) mipmapLevel:0 withBytes:dark bytesPerRow:8*16];
}
typedef struct { int width,slit,bright,shift,height,top,rise,tilt; } Scene;
static int stripe(Scene p,int x,int y,int left) {
    left+=p.tilt*(y-p.top);
    return x>=left && x<left+p.width && y>=p.top && y<p.top+p.height;
}
static int advanced(Scene p,int x,int y,int left) {
    p.top+=p.rise;
    return stripe(p,x,y,left+p.shift);
}
static double distanceTo(Scene p,int mark) {return mark!=p.slit?5.:40.;}
// A warm lamp on a cool wall. Red channel suffices for the independent
// luminance comparison, with all wavelengths well clear of the floor.
static double red(Scene p,int mark,int x,int y) {
    if (mark) return p.bright ? 4. : .125;
    if (p.bright) return .125;
    int dx=abs(x/20-32),dy=abs(y/20-18);
    return dx<=3 && dy<=11 ? 4. : dx<=8 && dy<=14 ? 1. : .125;
}
static void scene(Scene p,int left) {
    float *z=malloc(W*H*4), *now=malloc(W*H*4);
    uint32_t *r=malloc(W*H); assert(z&&now&&r);
    for(int y=0;y<H;y++) for(int x=0;x<W;x++) {
        int mark=stripe(p,x,y,left),next=advanced(p,x,y,left);
        z[y*W+x]=.1/distanceTo(p,mark);now[y*W+x]=.1/distanceTo(p,next);
        if (!((x|y)&1)) {
            double v=0;
            for (int dy=0;dy<2;dy++)for(int dx=0;dx<2;dx++)
                v+=.25*red(p,stripe(p,x+dx,y+dy,left),x+dx,y+dy);
            r[(y/2)*(W/2)+x/2]=part(v,6)|(part(v*.5f,6)<<11)|(part(v*.25f,5)<<22);
        }
    }
    [previous replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:z bytesPerRow:W*4];
    [present replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:now bytesPerRow:W*4];
    [energy replaceRegion:MTLRegionMake2D(0,0,W/2,H/2) mipmapLevel:0 withBytes:r bytesPerRow:W*2];
    free(z);free(now);free(r);
}
static int changed;
static void exact(const float *a,const float *b,int n,int stride,int cols,const char *what) {
    int mismatch=0,first=-1;
    double largest=0;
    for (int i=0;i<n;i++)for(int c=0;c<cols;c++) {
        int j=i*stride+c;
        if(memcmp(a+j,b+j,sizeof(float))){
            mismatch++;
            if(first<0)first=j;
            largest=fmax(largest,fabs((double)a[j]-b[j]));
        }
    }
    if(mismatch&&changed<6)
        printf("Primary %s mismatch count%d first%d original %.10g new %.10g max %.10g\n",
            what,mismatch,first,a[first],b[first],largest);
    changed+=!!mismatch;
}
static double render(int variant,int count,uint32_t *rgb) {
    @autoreleasepool {
        memset(cells.contents,0,cells.length);
        if(rgb)memset(points.contents,0xa5,points.length);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
        [e setBuffer:cells offset:0 atIndex:0]; [e setBuffer:points offset:0 atIndex:1]; [e setBuffer:zbuf offset:0 atIndex:3];
        [e setTexture:light atIndex:0]; [e setTexture:sky atIndex:2];
        for(int turn=0;turn<count;turn++) for(int k=0;k<5;k++) {
            if (turn||k) [e memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
            [e setComputePipelineState:ps[variant][k]];
            Settings current=s;
            if(k==1||k==2) {current.width=W/2; current.height=H/2;}
            [e setBytes:&current length:sizeof current atIndex:2];
            [e setTexture:(k==0?previous:k==1?energy:present) atIndex:1];
            MTLSize grid[]={MTLSizeMake(64,36,1),MTLSizeMake(64,36,1),MTLSizeMake(1,1,1),MTLSizeMake(20,23,1),MTLSizeMake(W/8,H/8,1)};
            MTLSize group=k<3?MTLSizeMake(32,1,1):MTLSizeMake(8,k==3?4:8,1);
            [e dispatchThreadgroups:grid[k] threadsPerThreadgroup:group];
        }
        [e endEncoding];[cb commit];[cb waitUntilCompleted];
        if(cb.status!=MTLCommandBufferStatusCompleted) {NSLog(@"%@",cb.error);exit(2);}
        if(rgb){
            static float primary[N*12],row[N*4],zp[N];
            const float *q=points.contents;
            const uint32_t *guard=points.contents;
            for(int i=0;i<16;i++) assert(guard[N*28+i]==0xa5a5a5a5);
            if(variant==1){
                memcpy(primary,q,sizeof primary);memcpy(row,q+12*N,sizeof row);
                memcpy(zp,zbuf.contents,sizeof zp);
            }
            if(variant==3){
                exact(primary,q,N,12,12,"coefficients");
                exact(zp,zbuf.contents,N,1,1,"z");
                exact(row,q+12*N,N,4,3,"rows");
            }
        }
        if(rgb) [light getBytes:rgb bytesPerRow:W*4 fromRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0];
        return (cb.GPUEndTime-cb.GPUStartTime)*1.e6/count;
    }
}
typedef struct {double x,y,z,area,lum;} Tile;
static Tile tiles[C*2];
static double mean;
static int n;
static void grid(Scene p,int left) {
    n=0;mean=0;
    for(int i=0;i<C;i++) {
        int x0=(i%64)*20,y0=(i/64)*20;
        for(int mark=0;mark<2;mark++) {
            int hit=0,sx=0,sy=0;
            for(int y=y0;y<y0+20;y++)for(int x=x0;x<x0+20;x++)
                if(stripe(p,x,y,left)==mark) {hit++;sx+=x;sy+=y;}
            if(!hit) continue;
            double z=distanceTo(p,mark);
            Tile q={((double)sx/hit+.5-W*.5)*z/800., (H*.5-(double)sy/hit-.5)*z/800.,
                    z,hit*z*z/400.,red(p,mark,x0,y0)};
            mean+=hit*q.lum/(400.*C);
            tiles[n++]=q;
        }
    }
}
static double reference(Scene p,int left,int x,int y) {
    double z=distanceTo(p,advanced(p,x,y,left));
    double xx=(x+.5-W*.5)*z/800.,yy=(H*.5-y-.5)*z/800.;
    double r2=.25+.0025*z*z;
    double w=0,L=0,toward=0,dir=0;
    for(int i=0;i<n;i++) {
        Tile q=tiles[i];
        double dx=q.x-xx,dy=q.y-yy,dz=q.z-z;
        double d2=dx*dx+dy*dy+dz*dz;
        double a=q.area/(d2+r2), nd=-dz/sqrt(d2+r2*.25);
        w+=a; L+=a*q.lum; toward+=a*nd; dir+=a*q.lum*nd;
    }
    L/=w;
    double directional=L+s.turn*(dir/w-L*toward/w);
    directional=fmin(L*2.5,fmax(L*.2,directional));
    return fmax(.03,directional*.8+.2*mean);
}
static int check(Scene p,int phases) {
    uint32_t *rgb=malloc(W*H*4);assert(rgb);
    enum { NY=3 };
    double totals[2][4]={{0}},maxerr[2][4]={{0}},jumps[2][4]={{0}},prior[NY][3][4]={{{0}}};
    int count[2]={0},bad[2][4]={{0}},newbad[2]={0};
    int errors=0;
    static uint32_t original[W*H];
    for(int j=0;j<phases;j++) {
        int left=619+j;
        if(p.rise)p.top=343+(7*j)/8+(p.bright?1:0)+(p.slit?3:0);
        scene(p,left);grid(p,left);
        double truth[NY][3],before[NY][3];
        for(int k=0;k<NY;k++) for(int side=0;side<3;side++) {
            int x=left+p.shift+(side==0?(p.width-1)/2:side==1?-1:p.width);
            int y=p.top+p.rise+(p.height-1)*k/(NY-1); x+=p.tilt*(y-p.top-p.rise);
            truth[k][side]=reference(p,left,x,y);
            count[side!=0]++;
        }
        for(int m=0;m<4;m++) {
            render(m,1,rgb);
            if(m==1)memcpy(original,rgb,sizeof original);
            if(m==3) for(int y=0;y<H;y++)for(int x=0;x<W;x++)
                if(rgb[y*W+x]!=original[y*W+x]&&!advanced(p,x,y,left)) errors++;
            for(int k=0;k<NY;k++) for(int side=0;side<3;side++) {
                int x=left+p.shift+(side==0?(p.width-1)/2:side==1?-1:p.width);
                int y=p.top+p.rise+(p.height-1)*k/(NY-1); x+=p.tilt*(y-p.top-p.rise);
                double val=channel(rgb[y*W+x],0);
                int t=side!=0;
                double diff=val-truth[k][side],e=fabs(diff);
                totals[t][m]+=e; maxerr[t][m]=fmax(maxerr[t][m],e); bad[t][m]+=e>.05;
                if (j) jumps[t][m]=fmax(jumps[t][m],fabs(diff-prior[k][side][m]));
                prior[k][side][m]=diff;
                if(m==1) before[k][side]=e;
                if(m==3 && before[k][side]<=.05 && e>.05) {
                    if (newbad[t]<5) printf("new %s w%d gap%d x%d y%d k%d expected=%.5f actual=%.5f original_error=%.5f\n",t?"adj":"on",p.width,p.slit,x,y,side,truth[k][side],val,before[k][side]);
                    newbad[t]++;
                }
                errors+=!isfinite(val);
            }
        }
    }
    for(int t=0;t<2;t++) {
        printf("%s %s size%dx%d shift%d,%d y%d tilt%d %s n%d new>.05=%d\n",
               p.slit?"gap":"post",p.bright?"bright":"dark",p.width,p.height,p.shift,p.rise,p.top,p.tilt,t?"adj":"on",count[t],newbad[t]);
        for(int m=0;m<4;m++) {
            printf("  %-8s mae %.6f max %.6f peakjump %.6f >.05=%d\n",
              (const char*[]){"edges","current","bulbs","full"}[m],totals[t][m]/count[t],maxerr[t][m],jumps[t][m],bad[t][m]);
        }
        // On this deterministic set, every target and both immediate
        // neighbors should be within 0.05 of the independent integral.
        errors+=totals[t][3]>totals[t][1]+.002*count[t] || newbad[t]>0 || bad[t][3]>0;
    }
    free(rgb);
    return errors;
}
static void cost(Scene p,int left) {
    enum { R=20, B=6 };
    scene(p,left);
    double t[2][R],paired[R];
    for (int i=-2;i<R;i++) {
        for(int j=0;j<2;j++) {
            int v=j^(i&1); double us=render(1+2*v,B,NULL);
            if(i>=0) t[v][i]=us;
        }
        if(i>=0) paired[i]=t[1][i]-t[0][i];
    }
    qsort(paired,R,sizeof(double),cmp);
    for(int v=0;v<2;v++) qsort(t[v],R,sizeof(double),cmp);
    printf("All five passes, width %d height %d, %d pairs x %d, median us %.2f/%.2f paired delta %.2f, p10 %.2f p90 %.2f\n",
           p.width,p.height,R,B,.5*(t[0][9]+t[0][10]),.5*(t[1][9]+t[1][10]),.5*(paired[9]+paired[10]),paired[1],paired[17]);
}
int main(void) {
    @autoreleasepool {
        init();int issues=0;
        const Scene cases[]={
            {4,0,0,0,4,362},{4,0,1,0,4,362},{4,1,0,0,4,362},{4,1,1,0,4,362},
            {2,0,0,1,4,362},{2,0,1,1,4,362},{2,1,0,-1,4,362},{2,1,1,-1,4,362},
            {1,0,0,0,6,361},{1,0,1,0,6,361},{1,1,0,0,6,361},{1,1,1,0,6,361},
            {5,0,0,2,7,357},{5,0,1,2,7,357},{5,1,0,-1,7,357},{5,1,1,-1,7,357},
            {16,0,0,-1,12,359},{16,0,1,-1,12,359},{16,1,0,1,12,359},{16,1,1,1,12,359}
        };
        for(unsigned k=0;k<sizeof cases/sizeof cases[0];k++) issues+=check(cases[k],32);
        // A diagonal camera path crosses both tile axes and the
        // boundaries of the independent 20×20 radiance cells.
        const int sizes[][2]={{4,4},{2,4},{4,2},{1,6},{6,1},{3,3}};
        for(int k=0;k<6;k++)for(int gap=0;gap<2;gap++)for(int bright=0;bright<2;bright++){
            Scene p={sizes[k][0],gap,bright,gap?-1:1,sizes[k][1],355,bright?1:-1};
            issues+=check(p,32);
        }
        // A one-pixel arm can be connected only at the corners.
        for(int width=1;width<=2;width++)for(int tilt=-1;tilt<=1;tilt+=2)
        for(int gap=0;gap<2;gap++)for(int bright=0;bright<2;bright++)
            issues+=check((Scene){width,gap,bright,gap?-1:1,6,355,bright?1:-1,tilt},32);
        if(getenv("LAMP_TIMING")) {
            cost(cases[0],641);
            cost(cases[12],641);
        }
        printf("Primary mismatches %d\n",changed);issues+=changed;
        printf("Holdout findings %d\n",issues);
        return issues!=0;
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
