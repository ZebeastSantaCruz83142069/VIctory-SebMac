#!/bin/sh
# Compare the SIMD mesh preparation kernel with the original 64-lane one.
# Optional two trusted bridge sources also time the SIMD versions, alternating
# their order. Times include dispatch and barriers, not the mesh kernels or draws.
set -eu
case "$#" in
    0) src="$(dirname "$0")/../metal-bridge.sh"; set -- "$src" "$src"; timing=0 ;;
    2) timing=1 ;;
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
    sed -n '/^struct pull_job {/p; /^struct pull_params {/p; /^enum { PH_CURSOR,/,/^[[:space:]]*PH_WORDS/p' "$2"
    echo '#define PULL_SOURCE ORIGINAL'
    sed -n '/^static const char \*PULL_SOURCE =/,/^    ".*";$/p' "$1"
    echo '#undef PULL_SOURCE'
    sed -n '/^static const char \*PULL_SOURCE =/,/^    ".*";$/p' "$2"
    cat <<'OBJC'
_Static_assert(sizeof(struct pull_job)==24 && sizeof(struct pull_params)==16 && PH_WORDS==16, "pull ABI");
enum { Max=4096, Trials=12, Warm=4, Dispatches=40 };
static id<MTLBuffer> scratch, inputs, head;
static id<MTLCommandQueue> queue;
static const NSUInteger jobsAt=(Max+2)*64;
static uint32_t seed[PH_WORDS], record[Max+2][16], tally[PH_WORDS];

static id<MTLComputePipelineState> build(id<MTLDevice> dev, const char *source, BOOL simd) {
    MTLCompileOptions *opts = [MTLCompileOptions new];
    if (simd) opts.preprocessorMacros = @{@"PULL_SIMD": @1};
    NSError *error = nil;
    id<MTLLibrary> lib = [dev newLibraryWithSource:[NSString stringWithUTF8String:source]
                                            options:opts error:&error];
    id<MTLFunction> fn = [lib newFunctionWithName:@"pull_prep"];
    id<MTLComputePipelineState> p = fn ? [dev newComputePipelineStateWithFunction:fn error:&error] : nil;
    if (!p || (simd && p.threadExecutionWidth != 32)) {
        NSLog(@"pull_prep unavailable %@",error);
        exit(1);
    }
    return p;
}

static struct pull_params scene(unsigned n, int mode) {
    assert(n<=Max);
    struct pull_job *jobs=(void *)((uint8_t *)scratch.contents+jobsAt);
    uint32_t (*args)[4]=inputs.contents;
    const uint32_t ring=mode==1 || mode==4 ? 1u<<18 : 1u<<30;
    memset(seed,0,sizeof seed);
    if (mode==1 || mode==4) {
        seed[PH_CURSOR]=ring-256;
        seed[PH_PREV_START]=ring/4;
        seed[PH_PREV_END]=ring/2;
    }
    for (unsigned i=0; i<n; ++i) {
        const BOOL direct=mode==5 || (mode!=2 && mode!=3 && i%5==2);
        const BOOL huge=mode==2 && (i==0 || i==31 || i==32 || i==63);
        const unsigned stride=huge ? 4096 : 4*(1+(i*11)%32);
        const unsigned threads=huge ? 1024 : 32*(1+i%2);
        const uint32_t x=huge ? 80000 : i%13==9 ? 0 : 1+(i*7)%9;
        args[i][0]=x; args[i][1]=mode!=3 && i%11!=1; args[i][2]=i%7==6 ? 0 : 2;
        jobs[i]=(struct pull_job){direct ? 0 : inputs.gpuAddress+16*i, direct ? x : 0, threads,
                                  stride | (i%3==1), 64*(i+1)};
    }
    return (struct pull_params){n,ring,mode!=4,mode!=0};
}

// The records and the GPU's count sources occupy separate ranges. Indirect
// paths always read actual GPU addresses, including zero-dimension records.
static double execute(id<MTLComputePipelineState> pipeline, unsigned width, struct pull_params params,
                      unsigned times) {
    @autoreleasepool {
        memset(scratch.contents,0xa5,(params.jobs+2)*64);
        memcpy(head.contents,seed,sizeof seed);
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        [c setComputePipelineState:pipeline];
        [c setBuffer:scratch offset:jobsAt atIndex:0];
        [c setBuffer:scratch offset:0 atIndex:1];
        [c setBuffer:head offset:0 atIndex:2];
        [c setBytes:&params length:sizeof params atIndex:3];
        [c useResource:inputs usage:MTLResourceUsageRead];
        for (unsigned i=0; i<times; ++i) {
            if (i) [c memoryBarrierWithScope:MTLBarrierScopeBuffers];
            [c dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(width,1,1)];
        }
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); exit(1); }
        return (cb.GPUEndTime-cb.GPUStartTime)*1e6/times;
    }
}

static void remember(unsigned n) {
    memcpy(record,scratch.contents,(n+2)*64);
    memcpy(tally,head.contents,sizeof tally);
}

static void identical(unsigned n, int mode, const char *tag) {
    const uint32_t *got=head.contents;
    const uint32_t (*draw)[16]=scratch.contents;
    for (unsigned j=0; j<PH_WORDS; ++j) if (got[j]!=tally[j]) {
        fprintf(stderr,"%s n=%u mode=%d counter=%u got=%u expected=%u\n",tag,n,mode,j,got[j],tally[j]);
        exit(1);
    }
    for (unsigned i=0; i<n+2; ++i) for (unsigned j=0; j<16; ++j) if (draw[i][j]!=record[i][j]) {
        fprintf(stderr,"%s n=%u mode=%d record=%u word=%u got=%u expected=%u\n",
                tag,n,mode,i,j,draw[i][j],record[i][j]);
        exit(1);
    }
}

// Independently check both layouts, draw order, accounting and the guard records.
static void check(struct pull_params p) {
    const struct pull_job *jobs=(void *)((uint8_t *)scratch.contents+jobsAt);
    const uint32_t (*args)[4]=inputs.contents;
    uint32_t placed=0, empty=0, spills=0, groups=0, n00=0, n00x=0;
    uint64_t at=p.ahead ? tally[PH_PREV_START] : 0;
    for (unsigned j=0; j<16; ++j)
        assert(record[0][j]==0xa5a5a5a5u && record[p.jobs+1][j]==0xa5a5a5a5u);
    for (unsigned i=0; i<p.jobs; ++i) {
        const struct pull_job job=jobs[i];
        const uint32_t *r=record[i+1], x=MIN(args[i][0],65535u);
        const BOOL wide=(job.vertex_bytes & 1u)!=0;
        const uint32_t want=job.args_gpu ? (args[i][1] && args[i][2] ? x : 0) : job.groups;
        if (p.n00 && job.args_gpu && x && !want) { n00++; n00x+=x; }
        if (!want) empty++;
        else if (!r[4]) spills++;
        else { placed++; groups+=want; }
        const unsigned stride=job.vertex_bytes & ~3u, slots=r[4]*job.threads;
        if (r[4]) {
            assert(!spills && r[4]==want && r[5]==1 && r[6]==1);
            if (p.ahead) assert(r[2]==(at+stride-1)/stride);
            assert(r[0]==r[2]*stride && r[1]==r[0]+slots*stride);
            assert((uint64_t)r[1]+(uint64_t)slots*12<=p.ring_bytes);
            at+=(uint64_t)slots*(stride+12)+stride;
        } else assert(!(r[0]|r[1]|r[2]|r[5]|r[6]));
        assert(r[8]==(wide ? 4 : 3*slots));
        assert(r[9]==(wide ? slots : r[5]) && r[10]==(wide ? 0 : r[1]/4));
        assert(!(r[3]|r[7]|r[11]|r[12]));
        for (unsigned j=13; j<16; ++j) assert(r[j]==0xa5a5a5a5u);
    }
    assert(tally[PH_EMPTY]==empty && tally[PH_DRAWS]==placed && tally[PH_GROUPS]==groups);
    assert(tally[PH_OVERFLOWS]==spills && tally[PH_N00]==n00 && tally[PH_N00_X]==n00x);
    assert(tally[PH_CURSOR]<=p.ring_bytes);
    if (p.ahead) assert(at<=tally[PH_PREV_END] && tally[PH_PREV_END]==tally[PH_CURSOR]);
}

static int compare(const void *x, const void *y) {
    double a=*(const double *)x, b=*(const double *)y;
    return (a>b)-(a<b);
}
static double median(double *v) {
    qsort(v,Trials,sizeof *v,compare);
    return 0.5*(v[Trials/2-1]+v[Trials/2]);
}

int main(int argc, char **argv) {
    @autoreleasepool {
        id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
        queue=[dev newCommandQueue];
        scratch=[dev newBufferWithLength:jobsAt+Max*sizeof(struct pull_job) options:MTLResourceStorageModeShared];
        inputs=[dev newBufferWithLength:16*Max options:MTLResourceStorageModeShared];
        head=[dev newBufferWithLength:sizeof seed options:MTLResourceStorageModeShared];
        assert(queue && scratch && inputs && head);
        id<MTLComputePipelineState> ref=build(dev,ORIGINAL,NO);
        id<MTLComputePipelineState> before=build(dev,ORIGINAL,YES), after=build(dev,PULL_SOURCE,YES);
        const unsigned sizes[]={0,1,2,15,16,31,32,33,63,64,65,128,257,512,1025,Max};
        for (unsigned i=0; i<sizeof sizes/sizeof *sizes; ++i) for (int mode=0; mode<6; ++mode) {
            struct pull_params p=scene(sizes[i],mode);
            execute(ref,64,p,1); remember(p.jobs); check(p);
            execute(before,32,p,1); identical(p.jobs,mode,"baseline SIMD");
            execute(after,32,p,1); identical(p.jobs,mode,"candidate SIMD");
        }
        puts("pull prep matched all 96 cases, including records, counters, partial groups and ring wrap");
        if (argc<2 || !atoi(argv[1])) return 0;
        const unsigned times[]={8,16,32,33,128,512,1024};
        for (unsigned i=0; i<sizeof times/sizeof *times; ++i) {
            struct pull_params p=scene(times[i],0);
            double us[2][Trials], saved[Trials];
            int wins=0;
            for (unsigned j=0; j<Warm+Trials; ++j) {
                for (unsigned k=0; k<2; ++k) {
                    const int side=k^(j&1);
                    double t=execute(side ? after : before,32,p,Dispatches);
                    if (!(t>0 && isfinite(t))) { fprintf(stderr,"invalid GPU time\n"); return 1; }
                    if (!k) remember(p.jobs); else identical(p.jobs,0,"timing");
                    if (j>=Warm) us[side][j-Warm]=t;
                }
            }
            for (int j=0; j<Trials; ++j) {
                saved[j]=us[0][j]-us[1][j];
                wins+=saved[j]>0;
            }
            printf("pull jobs=%u median_us=%.3f->%.3f paired_saved_us=%.3f wins=%d/%d\n",
                   p.jobs,median(us[0]),median(us[1]),median(saved),wins,Trials);
        }
    }
    return 0;
}
OBJC
} > "$tmp/pull.m"
xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/pull.m" -o "$tmp/pull"
"$tmp/pull" "$timing"
