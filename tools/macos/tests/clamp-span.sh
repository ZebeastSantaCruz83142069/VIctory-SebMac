#!/bin/sh
# Check all six indirect command layouts against a CPU model. Supplying two
# trusted Metal bridge sources adds alternating GPU timing with logging off.
set -eu
case "$#" in
    0) src="$(dirname "$0")/../metal-bridge.sh"; set -- "$src" "$src"; timed=0 ;;
    2) timed=1 ;;
    *) echo "usage: sh $0 [BASELINE_BRIDGE CANDIDATE_BRIDGE]" >&2; exit 2 ;;
esac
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
typedef uint64_t u64;
OBJC
    sed -n '/^struct clamp_job {/,/^};/p' "$2"
    echo '#define CLAMP_SOURCE BASE_CLAMP'
    sed -n '/^static const char \*CLAMP_SOURCE =/,/^    ".*";$/p' "$1"
    echo '#undef CLAMP_SOURCE'
    sed -n '/^static const char \*CLAMP_SOURCE =/,/^    ".*";$/p' "$2"
    cat <<'OBJC'
_Static_assert(sizeof(struct clamp_job)==48,"clamp ABI");
enum { Cap=1<<27, MaxJobs=96, MaxRecords=129, Row=MaxRecords*8+8,
       Target=16+MaxJobs*48, Warm=4, Trials=12, Times=32 };
static id<MTLBuffer> scratch, args, cuts;
static id<MTLCommandQueue> queue;

static id<MTLComputePipelineState> build(id<MTLDevice> dev, const char *source, BOOL log) {
    MTLCompileOptions *opts=[MTLCompileOptions new];
    if (log) opts.preprocessorMacros=@{@"COUNT_CUTS":@1};
    NSError *e=nil;
    id<MTLLibrary> l=[dev newLibraryWithSource:[NSString stringWithUTF8String:source] options:opts error:&e];
    id<MTLFunction> f=[l newFunctionWithName:@"clamp_batch"];
    id<MTLComputePipelineState> p=f ? [dev newComputePipelineStateWithFunction:f error:&e] : nil;
    if (!p) { NSLog(@"clamp_batch failed %@",e); exit(1); }
    return p;
}

static uint32_t *out(unsigned row) {
    return (uint32_t *)scratch.contents+Target/4+Row*row;
}

static double run(id<MTLComputePipelineState> pipeline, unsigned n, unsigned kind,
                  unsigned records, int count, unsigned used, BOOL log, unsigned times) {
    @autoreleasepool {
        assert(n<=MaxJobs && records<=MaxRecords);
        memset(out(0),0xa5,n*Row*4);
        memset(cuts.contents,0,8);
        *(uint32_t *)scratch.contents=used;
        *(uint32_t *)args.contents=count<0 ? records : (unsigned)count;
        struct clamp_job *jobs=(void *)((uint8_t *)scratch.contents+16);
        for (unsigned j=0; j<n; ++j) {
            const unsigned k=(kind+j)%6;
            jobs[j]=(struct clamp_job){args.gpuAddress+16,args.gpuAddress,Target+4*Row*j,k,
                                       20,records,count>=0,65535,k>=4 ? 8 : 0,0};
        }
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
        [c setComputePipelineState:pipeline];
        [c setBuffer:scratch offset:16 atIndex:0];
        [c setBuffer:scratch offset:0 atIndex:1];
        [c setBuffer:scratch offset:0 atIndex:2];
        if (log) [c setBuffer:cuts offset:0 atIndex:3];
        [c useResource:args usage:MTLResourceUsageRead];
        for (unsigned i=0; i<times; ++i) {
            if (i) [c memoryBarrierWithScope:MTLBarrierScopeBuffers];
            [c dispatchThreadgroups:MTLSizeMake(n,1,1) threadsPerThreadgroup:MTLSizeMake(64,1,1)];
        }
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); exit(1); }
        return (cb.GPUEndTime-cb.GPUStartTime)*1e6/times;
    }
}

// One group near the budget boundary. Other groups cannot race this
// budget decision. All records request (2,1,1), with one draw instance.
static void check(id<MTLComputePipelineState> pipe, unsigned kind, unsigned records,
                  int count, unsigned used) {
    run(pipe,1,kind,records,count,used,YES,1);
    const unsigned walked=count<0 ? records : MIN(records,(unsigned)count);
    const unsigned cost=kind==2 ? 128 : kind==3 ? 256 : 2;
    const unsigned width=kind>=4 ? 8 : 5;
    const unsigned left=used>=Cap ? 0 : Cap-used;
    const unsigned live=MIN(walked,left/cost);
    const uint32_t *totals=cuts.contents;
    assert(totals[kind==2]==walked-live && totals[kind!=2]==0);
    assert(*(uint32_t *)scratch.contents==used+cost*live);
    uint32_t expected[Row];
    memset(expected,0xa5,sizeof expected);
    for (unsigned i=0; i<records; ++i) {
        uint32_t *d=expected+i*width;
        memset(d,0,width*4);
        if (i>=walked) continue;
        d[0]=i<live ? 2 : 0;
        d[1]=d[2]=1;
        if (kind!=2 && kind!=3) {
            d[3]=3;
            d[4]=kind==1 || kind==5 ? 4 : 0;
        }
        if (kind>=4 && i<live) d[5]=d[6]=d[7]=1;
    }
    for (unsigned j=0; j<Row; ++j) if (out(0)[j]!=expected[j]) {
        fprintf(stderr,"kind=%u records=%u count=%d used=%u word=%u got=%u want=%u\n",
                kind,records,count,used,j,out(0)[j],expected[j]);
        exit(1);
    }
}

// Large and uneven jobs exercise inter-half carry, a full 2^32 cost,
// exact fits, zeros, and smaller jobs after the first miss. The next
// tile sees the amount actually spent, including after a partial cut.
static void check_order(id<MTLComputePipelineState> pipe,unsigned kind,unsigned mode) {
    const BOOL draw=kind<2 || kind>=4;
    const unsigned unit=kind==2 ? 64 : kind==3 ? 128 : 1;
    const unsigned peak=kind==3 ? 65535*128 : 1u<<26;
    const unsigned n=mode<=2 ? 64 : mode==3 ? 65 : 129;
    const unsigned width=kind>=4 ? 8 : 5;
    const int count=mode==4 ? 95 : -1;
    const unsigned used=mode==2 || mode==3 ? Cap-peak-64*unit : mode==4 ? Cap-peak+1 : mode==5 ? Cap-8192 : 0;
    unsigned budget=used, remaining=0, dropped=0;
    uint32_t expected[Row];
    memset(expected,0xa5,sizeof expected);
    for (unsigned i=0; i<n; ++i) {
        if (!(i%64)) remaining=Cap-budget;
        const BOOL high=mode==0 || (mode==1 && (i==31 || i==32)) ||
                        ((mode==2 || mode==3) && (i==0 || i==32)) || (mode==4 && i%17==6);
        const unsigned small=mode==1 ? 0 : mode<4 ? 1 : (i*7+3)%13;
        const uint32_t x=high ? (kind==2 ? 16384 : kind==3 ? 65535 : 1u<<24) : small;
        const uint32_t y=high ? (kind==2 ? 64 : kind==3 ? 1 : 4) : 1;
        const uint32_t z=draw ? 17+i : 1;
        const uint32_t input[5]={x,y,z,i+2,3*i+5};
        memcpy((uint32_t *)args.contents+4+5*i,input,sizeof input);
        uint32_t *d=expected+i*width;
        memset(d,0,width*4);
        if (count>=0 && i>=(unsigned)count) continue;
        const uint32_t cost=x*y*unit;
        const BOOL cut=cost>remaining;
        if (cut) { ++dropped; remaining=0; }
        else { remaining-=cost; budget+=cost; }
        d[0]=cut ? 0 : x;
        d[1]=y; d[2]=z;
        if (draw) d[3]=input[3];
        if (kind==1 || kind==5) d[4]=input[4];
        if (kind>=4 && d[0]) { d[5]=(x+7)/8; d[6]=y; d[7]=1; }
    }
    run(pipe,1,kind,n,count,used,YES,1);
    const uint32_t *totals=cuts.contents;
    assert(totals[kind==2]==dropped && totals[kind!=2]==0);
    assert(*(uint32_t *)scratch.contents==budget);
    for (unsigned j=0; j<Row; ++j) if (out(0)[j]!=expected[j]) {
        fprintf(stderr,"clamp order kind=%u mode=%u word=%u got=%u want=%u\n",
                kind,mode,j,out(0)[j],expected[j]);
        exit(1);
    }
}

static int order(const void *a,const void *b) {
    const double x=*(const double *)a, y=*(const double *)b;
    return (x>y)-(x<y);
}
static double median(double *v) {
    qsort(v,Trials,sizeof *v,order);
    return 0.5*(v[Trials/2-1]+v[Trials/2]);
}

int main(int argc,char **argv) {
    @autoreleasepool {
        id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
        queue=[dev newCommandQueue];
        scratch=[dev newBufferWithLength:Target+4*Row*MaxJobs options:MTLResourceStorageModeShared];
        args=[dev newBufferWithLength:16+20*MaxRecords options:MTLResourceStorageModeShared];
        cuts=[dev newBufferWithLength:8 options:MTLResourceStorageModeShared];
        assert(queue && scratch && args && cuts);
        const uint32_t a[5]={2,1,1,3,4};
        for (unsigned j=0; j<MaxRecords; ++j) memcpy((uint32_t *)args.contents+4+5*j,a,sizeof a);
        id<MTLComputePipelineState> test=build(dev,CLAMP_SOURCE,YES);
        const unsigned sizes[]={1,3,31,32,63,64,65,129};
        for (unsigned k=0; k<6; ++k) for (unsigned j=0; j<sizeof sizes/sizeof *sizes; ++j) {
            const unsigned n=sizes[j], cost=k==2 ? 128 : k==3 ? 256 : 2;
            check(test,k,n,-1,0);
            check(test,k,n,0,Cap);
            check(test,k,n,1,Cap-cost);
            check(test,k,n,n+1,Cap-cost*(n/2)-1);
            check(test,k,n,n-1,Cap);
            check(test,k,n,65,Cap-64*cost);
        }
        for (unsigned k=0; k<6; ++k) for (unsigned m=0; m<6; ++m) check_order(test,k,m);
        puts("clamp matched 324 cases including overflow, first cut, counted tails and output guards");
        for (unsigned j=0; j<MaxRecords; ++j) memcpy((uint32_t *)args.contents+4+5*j,a,sizeof a);
        if (argc<2 || !atoi(argv[1])) return 0;
        id<MTLComputePipelineState> before=build(dev,BASE_CLAMP,NO), after=build(dev,CLAMP_SOURCE,NO);
        const unsigned cases[][2]={{1,1},{4,4},{32,4},{32,32},{64,64},{65,65},{129,81},{129,129}};
        for (unsigned c=0; c<sizeof cases/sizeof *cases; ++c) {
            const unsigned n=cases[c][0], walked=cases[c][1];
            const unsigned want=Times*(MaxJobs/6)*walked*(4*2+128+256);
            assert(want<Cap);
            double us[2][Trials],delta[Trials];
            int wins=0;
            for (unsigned j=0; j<Warm+Trials; ++j) for (int p=0; p<2; ++p) {
                const int side=p^(j&1);
                const double t=run(side ? after : before,MaxJobs,0,n,n==walked ? -1 : (int)walked,0,NO,Times);
                assert(*(uint32_t *)scratch.contents==want);
                if (!(t>0 && isfinite(t))) { fprintf(stderr,"invalid GPU timing\n"); return 1; }
                if (j>=Warm) us[side][j-Warm]=t;
            }
            for (int j=0; j<Trials; ++j) {
                delta[j]=us[0][j]-us[1][j];
                wins+=delta[j]>0;
            }
            printf("clamp jobs=%d active=%u/%u median_us=%.3f->%.3f paired_saved_us=%.3f wins=%d/%d\n",
                   MaxJobs,walked,n,median(us[0]),median(us[1]),median(delta),wins,Trials);
        }
    }
    return 0;
}
OBJC
} > "$tmp/check.m"
xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/check.m" -o "$tmp/check"
"$tmp/check" "$timed"
