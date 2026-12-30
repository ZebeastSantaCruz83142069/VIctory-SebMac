#!/bin/sh
# Exercise both active depth layers, stale stamps and cached edge points.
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
#include <float.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
typedef uint64_t u64;
static id<MTLDevice> device;
static int light_every(void) { return getenv("TEST_STAGGERED") != NULL; }
OBJC
    # Use the real library, selection, cached variant and dispatch layout.
    sed -n '/^static id<MTLBuffer> ambient_cells/,/^static NSUInteger ambient_area_width/p
            /^#define PACK_RGB9E5 /,/^enum { AO_RECIP/p' "$src"
    cat <<'OBJC'
// Refuse only the new probe library. The retry must keep edge points
// and the depth cache, without the failed macro.
static int postsRequested, retried;
static id<MTLLibrary> intercept(const char *src, const char *flag, MTLCompileOptions *opt, NSError **e) {
    if (getenv("REFUSE_COVERAGE") && !opt.preprocessorMacros[@"AMBIENT_DEPTH_CACHE"]) {
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_LAYERS"] intValue]==1);
        if (!postsRequested) {
            assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_COVERAGE"] intValue]==1);
            postsRequested++;
            return nil;
        }
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_COVERAGE"] intValue]==0);
        retried++;
    }
    if (getenv("REFUSE_BULBS") && [(NSNumber *)opt.preprocessorMacros[@"AMBIENT_DEPTH_CACHE"] intValue]) {
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_POSTS"] intValue]==1);
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_LIGHT_GRID"] intValue]==1);
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_ROWS"] intValue]==1);
        if (!postsRequested) {
            assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_BULBS"] intValue]==1);
            postsRequested++;
            return nil;
        }
        assert(!opt.preprocessorMacros[@"AMBIENT_BULBS"]);
        retried++;
    }
    if (getenv("REFUSE_FOUR") && [(NSNumber *)opt.preprocessorMacros[@"AMBIENT_DEPTH_CACHE"] intValue]) {
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_LIGHT_GRID"] intValue]==1);
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_ROWS"] intValue]==1);
        if (!postsRequested) {
            assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_UNROLL"] intValue]==4);
            postsRequested++;
            return nil;
        }
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_UNROLL"] intValue]==0);
        retried++;
    }
    if (getenv("REFUSE_GRID") && [(NSNumber *)opt.preprocessorMacros[@"AMBIENT_DEPTH_CACHE"] intValue]) {
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_POINTS"] intValue]==1);
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_POSTS"] intValue]==1);
        if (!postsRequested) {
            assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_LIGHT_GRID"] intValue]==1);
            postsRequested++;
            return nil;
        }
        assert(!opt.preprocessorMacros[@"AMBIENT_LIGHT_GRID"]);
        assert(!opt.preprocessorMacros[@"AMBIENT_ROWS"]);
        retried++;
    }
    if (getenv("REFUSE_POSTS") && [(NSNumber *)opt.preprocessorMacros[@"AMBIENT_DEPTH_CACHE"] intValue]) {
        assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_POINTS"] intValue]==1);
        if (!postsRequested) {
            assert([(NSNumber *)opt.preprocessorMacros[@"AMBIENT_POSTS"] intValue]==1);
            postsRequested++;
            return nil;
        }
        assert(!opt.preprocessorMacros[@"AMBIENT_POSTS"]);
        retried++;
    }
    return rgb9_library(src,flag,opt,e);
}
#define rgb9_library intercept
OBJC
    # Simulate refusal of just the gather in one or both compiled sets.
    sed -n '/^static int light_every(void);$/,/^    return pass < 7 ? made/p' "$src" |
        sed 's/ambient_points = \[device newBufferWithLength:160 \* 90 \* 112/ambient_points = getenv("REFUSE_EXTRA") ? nil : [device newBufferWithLength:160 * 90 * 112/' |
        sed 's/ambient_points = \[device newBufferWithLength:160 \* 90 \* 64/ambient_points = getenv("REFUSE_ROWS") ? nil : [device newBufferWithLength:160 * 90 * 64/; s/result->opt = opt;/result->opt = opt; if (getenv("REFUSE_GATHER") \&\& attempt < atoi(getenv("REFUSE_GATHER"))) made[3] = nil;/'
    cat <<'OBJC'
}
enum { C = 2304, FAR_AT = 2*C + 4, NEXT_AT = 4*C + 4, COUNT_AT = 8*C + 4 };
static id<MTLTexture> field(MTLPixelFormat f, int w, int h, void *data, int stride) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared; d.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> t = [device newTextureWithDescriptor:d]; assert(t);
    [t replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:data bytesPerRow:stride];
    return t;
}
// Metal can implement division by a reciprocal and multiply. Allow two
// float rounding steps, still far below a half-float ULP. Keep counters,
// tag validity and the packed list of indices exact.
static int near_value(float x, float y) {
    return y == 0 ? x == 0 : fabsf(x-y) <= 2 * FLT_EPSILON * fabsf(y);
}
static void grids(id<MTLCommandQueue> q, int nx, int ny, int side, int stale) {
    const int w=nx*side, h=ny*side;
    float *depth=calloc((size_t)w*h*4,sizeof(float));
    __fp16 *light=calloc((size_t)w*h*4,sizeof(__fp16));
    assert(depth && light);
    // Every 2x2 of depth maps to one radiance texel. Both layers occupy
    // half a cell. Their colours are intentionally distinct.
    const float share = .5f;
    for(int y=0;y<2*h;y++) for(int x=0;x<2*w;x++) {
        const int front=(x/2 % side)<(side/2);
        depth[y*2*w+x]=front ? 1 : .125f;
        if (!((x|y)&1)) {
            int i=(y/2*w+x/2)*4;
            light[i]=front?1:3; light[i+1]=front?3:1; light[i+2]=2; light[i+3]=1;
        }
    }
    id<MTLTexture> z=field(MTLPixelFormatR32Float,w*2,h*2,depth,w*8);
    id<MTLTexture> t=field(MTLPixelFormatRGBA16Float,w,h,light,w*8);
    free(depth); free(light);
    memset(ambient_cells.contents,0,ambient_cells.length);
    id<MTLCommandBuffer> cb=[q commandBuffer];
    id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
    for(int pass=0;pass<3;pass++) {
        const int which=(pass+2)%3; // partition, sample, reduce
        if (pass) [e memoryBarrierWithScope:MTLBarrierScopeBuffers];
        [e setComputePipelineState:ambient_pipeline(which)];
        uint32_t args[29]={0};
        args[3]=0x3f800000; args[4]=0x3f800000;
        args[7]=which==2?w*2:w; args[8]=which==2?h*2:h;
        if (which==2 && stale==2) args[7]-=2;
        if (which==2 && stale==3) args[8]-=2;
        args[11]=which==2 ? 4096 : stale==1 ? 7 : 1;
        [e setBuffer:ambient_cells offset:0 atIndex:0];
        [e setBytes:args length:sizeof(args) atIndex:2];
        if (which!=1) [e setTexture:(which==2?z:t) atIndex:1];
        MTLSize group=MTLSizeMake(1,1,1),threads=group;
        if (which!=1) {
            group=MTLSizeMake(8,9,1);
            threads=MTLSizeMake(8,4,1);
            ambient_keep_grid(&group,&threads);
        } else ambient_mean_grid(ambient_pipeline(1),group,&threads);
        [e dispatchThreadgroups:group threadsPerThreadgroup:threads];
    }
    [e endEncoding];
    [cb commit]; [cb waitUntilCompleted];
    if (cb.error) NSLog(@"%@",cb.error);
    assert(cb.status==MTLCommandBufferStatusCompleted);
    const float (*v)[4]=ambient_cells.contents;
    assert(v[COUNT_AT][0]==(stale?0:nx*ny) && v[COUNT_AT][1]==(stale?nx*ny:0));
    for(int i=0;i<nx*ny;i++) {
        assert(near_value(v[i][0],stale?3-2*share:1) && near_value(v[i][1],stale?1+2*share:3));
        assert(near_value(v[i][2],2));
        assert(near_value(v[i][3],stale?1:share));
        assert(near_value(v[FAR_AT+i][3],stale?0:1-share));
        if (!stale) {
            assert(near_value(v[FAR_AT+i][0],3) && near_value(v[FAR_AT+i][1],1));
            assert(near_value(v[C+1+i][2],1) && near_value(v[FAR_AT+C+i][2],8));
            assert(v[COUNT_AT+1+i/4][i%4]==i);
        }
        assert(v[NEXT_AT+4*i+3][0]==(stale?-1:0));
    }
    for(int j=0;j<3;j++) assert(near_value(v[C][j],2));
}
// Sparse lists span SIMD batches and end in a partial float4. The 1-thread
// path is the reference for accumulation order, stale counters and padding.
static void sparse_mean(id<MTLCommandQueue> q, int cells) {
    id<MTLComputePipelineState> ps=ambient_pipeline(1);
    const MTLSize one=MTLSizeMake(1,1,1);
    MTLSize threads=one;
    ambient_mean_grid(ps,one,&threads);
    const int wide=ambient_layers_active==1 && ambient_area_width==32 &&
        ps.threadExecutionWidth==32 && ps.maxTotalThreadsPerThreadgroup>=32;
    assert(threads.width==(wide?32u:1u) && threads.height==1 && threads.depth==1);
    if (!wide) return;
    float (*v)[4]=ambient_cells.contents;
    memset(v,0,ambient_cells.length);
    int n=0, list[C], stale=0;
    for(int i=0;i<cells;i++) {
        float row[]={i%17?-1:0,(i*17%109)*.007f,(i*43%131)*.003f,(i*73%251)*.019f};
        memcpy(v[NEXT_AT+i*4+3],row,sizeof row);
        stale+=row[0]<0;
        if (i%9==0 || i==cells-1) { v[FAR_AT+C+i][3]=1; list[n++]=i; }
    }
    assert(n%4==1);
    id<MTLBuffer> ref=[device newBufferWithBytes:v length:ambient_cells.length options:MTLResourceStorageModeShared];
    assert(ref);
    id<MTLCommandBuffer> cb=[q commandBuffer];
    id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
    const float args[29]={0};
    [e setComputePipelineState:ps];
    [e setBytes:args length:sizeof args atIndex:2];
    [e setBuffer:ref offset:0 atIndex:0];
    [e dispatchThreadgroups:one threadsPerThreadgroup:one];
    [e setBuffer:ambient_cells offset:0 atIndex:0];
    [e dispatchThreadgroups:one threadsPerThreadgroup:threads];
    [e endEncoding];
    [cb commit]; [cb waitUntilCompleted];
    assert(cb.status==MTLCommandBufferStatusCompleted);
    assert(!memcmp(v,ref.contents,ambient_cells.length));
    assert(v[COUNT_AT][0]==n && v[COUNT_AT][1]==stale && v[COUNT_AT][2]==1 && v[COUNT_AT][3]==1);
    for (int i=0;i<((n+3)&~3);i++) assert(v[COUNT_AT+1+i/4][i%4]==list[i<n?i:n-1]);
}
int main(void) {
    @autoreleasepool {
        device=MTLCreateSystemDefaultDevice(); assert(device);
        id<MTLCommandQueue> q=[device newCommandQueue]; assert(q);
        if (getenv("REFUSE_GATHER")) {
            const int attempts=atoi(getenv("REFUSE_GATHER"));
            const struct ambient_programs *first=ambient_compile(ambient_opt());
            assert(first->made[4] && !first->made[3]);
            for(int p=0;p<7;p++) assert(!!ambient_pipeline(p)==(attempts==1));
            assert(!!ambient_cached_raise==(attempts==1));
            printf("Partial ambient family refused on %d attempt(s), no stale gather.\n",attempts);
            return 0;
        }
        for(int p=0;p<7;p++) assert(ambient_pipeline(p));
        if (getenv("REFUSE_COVERAGE")) {
            assert(postsRequested==1 && retried==1 && ambient_depth && ambient_layers_active==1);
            assert(!ambient_compile(ambient_opt())->separate);
            puts("Refused mixed samples recovered with both depth layers.");
            return 0;
        }
        if (getenv("TEST_BULBS")) {
            const struct ambient_programs *first=ambient_compile(ambient_opt()), *actual=first;
            const int compile=getenv("REFUSE_BULBS")!=NULL, memory=getenv("REFUSE_EXTRA")!=NULL;
            const int rows=getenv("REFUSE_ROWS")!=NULL, alternate=getenv("TEST_OTHER")!=NULL;
            assert(first->bulbs==(!compile&&!alternate));
            if(compile) assert(postsRequested==1 && retried==1);
            if(memory) actual=ambient_compile_set(ambient_opt(),rows?2:3);
            assert(actual->bulbs==(!memory&&!compile&&!alternate));
            assert(actual->grid==!rows && actual->posts && ambient_depth);
            assert(ambient_points.length==160*90*(actual->bulbs?112:rows?48:64));
            assert(ambient_cached_gather==actual->gather && ambient_cached_raise==actual->raise);
            assert(ambient_cached_air==actual->air && ambient_cached_hold==actual->hold);
            printf("Secondary probes compile=%d allocation=%d rows=%d alternative=%d bytes=%lu\n",
                    compile,memory,rows,alternate,(unsigned long)ambient_points.length);
            return 0;
        }
        if (getenv("REFUSE_FOUR")) {
            assert(postsRequested==1 && retried==1 && ambient_depth);
            assert(!ambient_compile(ambient_opt())->unroll4 && ambient_compile(ambient_opt())->grid);
            assert(ambient_points.length==160*90*64 && ambient_cached_air && ambient_cached_hold);
            puts("Four-cell gather rejection retained continuous light grid.");
            return 0;
        }
        if (getenv("REFUSE_ROWS")) {
            assert(ambient_compile(ambient_opt())->grid);
            const struct ambient_programs *smaller = ambient_compile_set(ambient_opt(),2);
            assert(!smaller->grid && smaller->posts && ambient_points.length==160*90*48);
            assert(ambient_cached_gather==smaller->gather && ambient_cached_raise==smaller->raise);
            assert(ambient_cached_air==smaller->air && ambient_cached_hold==smaller->hold);
            puts("Extended point allocation refusal retained ordinary point buffer and readers.");
            return 0;
        }
        if (getenv("REFUSE_GRID")) {
            assert(ambient_points.length==160*90*48);
            assert(!ambient_compile(ambient_opt())->grid && ambient_compile(ambient_opt())->posts);
            assert(postsRequested==1 && retried==1 && ambient_depth);
            assert(ambient_cached_gather && ambient_cached_raise && ambient_cached_air && ambient_cached_hold);
            puts("Refused continuous light grid recovered with all four thin-post readers.");
            return 0;
        }
        if (getenv("REFUSE_POSTS")) {
            assert(!ambient_compile(ambient_opt())->posts);
            assert(postsRequested==1 && retried==1 && ambient_depth);
            assert(ambient_cached_gather && ambient_cached_raise && ambient_cached_air && ambient_cached_hold);
            puts("Refused thin-post sampler recovered with all four ordinary edge readers.");
            return 0;
        }
        const int scalar = getenv("TEST_SCALAR") != NULL;
        assert(ambient_layers_active==ambient_layers() && ambient_layers_active);
        assert(scalar ? !ambient_area_width : !!ambient_area_width);
        assert(ambient_depth && ambient_cached_gather && ambient_cached_raise && ambient_cached_air && ambient_cached_hold);
        assert(ambient_cells.length>=(8*C+5+576)*16+C*576);
        const int nx=ambient_layers_active==48?48:64,ny=nx*9/16;
        sparse_mean(q,nx*ny);
        for(int stale=0;stale<4;stale++) for(int size=2;size<=24;size+=2) @autoreleasepool {
            grids(q,nx,ny,size,stale);
        }
        // 3840 x 2160 depth and 1920 x 1080 radiance. The area of
        // every cell is larger than the bounded 24 x 24 sampling grid.
        @autoreleasepool { grids(q,nx,ny,1920/nx,0); }
        printf("Depth layers and edge points verified in %d cells with matching, stale and resized frames.\n",nx*ny*49);
    }
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror -Wno-unused-function -Wno-unused-variable \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
export VICTORY_METAL_AMBIENT_OPT=depth,g84,area VICTORY_AMBIENT_POINTS=1 VICTORY_METAL_NIGHT_CONTACT=1
VICTORY_AMBIENT_LAYERS=1 "$tmp/test"
VICTORY_AMBIENT_LAYERS=48 "$tmp/test"
REFUSE_GATHER=1 VICTORY_AMBIENT_LAYERS=1 "$tmp/test"
REFUSE_GATHER=2 VICTORY_AMBIENT_LAYERS=1 "$tmp/test"
REFUSE_POSTS=1 VICTORY_AMBIENT_GATHER4=0 VICTORY_AMBIENT_GRID=0 VICTORY_AMBIENT_POSTS=1 VICTORY_AMBIENT_LAYERS=1 "$tmp/test"
REFUSE_FOUR=1 VICTORY_AMBIENT_BULBS=0 VICTORY_AMBIENT_GATHER4=1 VICTORY_AMBIENT_GRID=1 VICTORY_AMBIENT_LAYERS=1 "$tmp/test"
REFUSE_ROWS=1 VICTORY_AMBIENT_BULBS=0 VICTORY_AMBIENT_GRID=1 VICTORY_AMBIENT_POSTS=1 VICTORY_AMBIENT_LAYERS=1 "$tmp/test"
REFUSE_GRID=1 VICTORY_AMBIENT_BULBS=0 VICTORY_AMBIENT_GATHER4=0 VICTORY_AMBIENT_GRID=1 VICTORY_AMBIENT_POSTS=1 VICTORY_AMBIENT_LAYERS=1 "$tmp/test"
REFUSE_COVERAGE=1 VICTORY_AMBIENT_COVERAGE=1 VICTORY_AMBIENT_LAYERS=1 "$tmp/test"
export VICTORY_METAL_AMBIENT_OPT=depth,g84 TEST_SCALAR=1
VICTORY_AMBIENT_LAYERS=1 "$tmp/test"
VICTORY_AMBIENT_LAYERS=48 "$tmp/test"

# Exercise each fallback with the active Standard selectors.
export TEST_BULBS=1 VICTORY_AMBIENT_BULBS=1 VICTORY_AMBIENT_GRID=1 VICTORY_AMBIENT_POSTS=1
export VICTORY_METAL_AMBIENT_OPT=depth,g84,area VICTORY_AMBIENT_LAYERS=1 VICTORY_AMBIENT_COVERAGE=1
"$tmp/test"
REFUSE_BULBS=1 "$tmp/test"
REFUSE_EXTRA=1 "$tmp/test"
REFUSE_EXTRA=1 REFUSE_ROWS=1 "$tmp/test"
TEST_OTHER=1 VICTORY_AMBIENT_LAYERS=48 "$tmp/test"
TEST_OTHER=1 VICTORY_AMBIENT_COVERAGE=0 "$tmp/test"
TEST_OTHER=1 VICTORY_METAL_AMBIENT_OPT=depth,area "$tmp/test"
TEST_OTHER=1 TEST_STAGGERED=1 "$tmp/test"
