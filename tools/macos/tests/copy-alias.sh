#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Check copy ordering and real concurrent Metal dispatches through two views of the same pages.
# No game or Wine required. Run on a Mac with Metal.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'M'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <assert.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
typedef unsigned long long u64;
static id<MTLDevice> device;
#define OBJ(h) ((__bridge id)(void *)(uintptr_t)(h))
#define H(b) ((u64)(uintptr_t)(__bridge void *)(b))
enum { K_COPY=3, P=65536 };
M
    sed -n '/^static char copy_origin_key;/,/^}$/p; /^static const char \*const COPY_SOURCE =/,/^}$/p; /^struct copy_origin {/,/^\/\/ The K_COPYs/p' "$src"
    cat <<'M'
static unsigned copies(id<MTLComputeCommandEncoder> compute, const u64 *w, u64 end, u64 run) {
    const u64 at=0;
    unsigned sent=0;
M
    # Count the production loop's buffer barriers without changing their conditions.
    # A nil encoder tests the scheduler without issuing unordered GPU work.
    awk '
        /const int policy = run > 1 \? copy_overlap\(\)/ { active=1; starts++ }
        active && /memoryBarrierWithScope:MTLBarrierScopeBuffers \| MTLBarrierScopeTextures/ { active=0; ends++ }
        active {
            barriers+=gsub(/\[compute memoryBarrierWithScope:MTLBarrierScopeBuffers\]/,"(sent++, &)")
            print
        }
        END { if (starts!=1 || ends!=1 || barriers!=2) exit 1 }
    ' "$src"
    cat <<'M'
    return sent;
}
#define OP(a,x,b,y,n) ((6u<<16)|K_COPY),H(a),(x),H(b),(y),(n)
#define BARRIER ((1u<<16)|2u)
#define CHECK(n,base,extra,...) do { const u64 w[]={__VA_ARGS__}; \
    atomic_store(&copy_cross_hits,0); \
    assert(copies(nil,w,sizeof w/sizeof *w,n)==(unsigned)((base)+(mode==1?(extra):0))); \
    assert(atomic_load(&copy_cross_hits)==(u64)(mode?(extra):0)); ++checks; } while(0)

static void verify(unsigned char *pages, int mode) {
    const MTLResourceOptions opt=MTLResourceStorageModeShared|MTLResourceHazardTrackingModeUntracked;
    id<MTLBuffer> a=[device newBufferWithBytesNoCopy:pages length:2*P options:opt deallocator:nil];
    id<MTLBuffer> b=[device newBufferWithBytesNoCopy:pages+2*P length:2*P options:opt deallocator:nil];
    id<MTLBuffer> s=[device newBufferWithBytesNoCopy:pages length:4*P options:opt deallocator:nil];
    id<MTLBuffer> o=[device newBufferWithLength:3*P options:opt];
    id<MTLBuffer> p=[device newBufferWithLength:P options:MTLResourceStorageModePrivate];
    id<MTLBuffer> alias=[device newBufferWithLength:P options:opt];
    assert(a && b && s && o && p && alias && a!=s && b!=s);
    __attribute__((objc_precise_lifetime)) NSArray *keep=@[a,b,s,o,p,alias];
    (void)keep;
    // Distinct CPU address with a matching original address, as for a writable alias.
    // Used only by the scheduler checks. GPU trials below use actual overlapping pages.
    objc_setAssociatedObject(alias,&copy_origin_key,@((u64)(uintptr_t)pages),OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    unsigned checks=0;
    CHECK(1,0,0,OP(o,0,a,0,64));
    CHECK(2,1,0,OP(o,0,a,0,64),OP(a,60,o,128,4));
    CHECK(2,0,1,OP(o,0,a,0,64),OP(s,60,o,128,4));
    CHECK(2,0,1,OP(o,0,a,0,64),OP(o,64,s,60,16));
    CHECK(2,0,1,OP(a,0,o,0,64),OP(o,128,s,60,16));
    CHECK(2,0,0,OP(a,0,o,0,64),OP(s,0,o,64,64));
    CHECK(2,0,0,OP(o,0,a,0,64),OP(s,64,o,128,4));
    CHECK(2,0,1,OP(o,0,b,8,64),OP(s,2*P+8,o,128,64));
    CHECK(2,0,0,OP(o,0,b,8,64),OP(s,8,o,128,64));
    CHECK(2,0,1,OP(o,0,alias,0,64),OP(s,4,p,128,8));
    CHECK(2,0,0,OP(o,0,p,0,64),OP(s,4,o,128,8));
    CHECK(2,1,0,OP(o,0,a,0,64),BARRIER,OP(s,60,o,128,4));
    CHECK(3,1,1,OP(o,0,a,0,64),OP(s,60,o,128,4),OP(a,60,o,132,4));
    printf("copy overlap mode %d: %u ordering checks passed\n",mode,checks);
    if(mode!=1) return;

    id<MTLCommandQueue> queue=[device newCommandQueue];
    id<MTLComputePipelineState> pipe=copy_pipeline();
    assert(queue && pipe && pipe.maxTotalThreadsPerThreadgroup>=64);
    unsigned char *reference=malloc(7*P);
    assert(reference);
    unsigned char *other=reference+4*P;
    for(unsigned round=0;round<12;round++) @autoreleasepool {
        unsigned n=((unsigned[]){4,256,260,P})[round/3];
        const u64 ops[][12]={
            {OP(o,0,a,P,n), OP(s,P,o,2*P,n)}, // read after write
            {OP(a,P,o,2*P,n), OP(o,0,s,P,n)}, // write after read
            {OP(o,0,a,P,n), OP(o,P,s,P,n)}    // write after write
        };
        for(unsigned i=0;i<7*P;i++) reference[i]=(unsigned char)(i*31+17*(i/P)+round);
        memcpy(pages,reference,4*P);
        memcpy(o.contents,other,3*P);
        if(round%3==0) memcpy(other+2*P,other,n);
        if(round%3==1) memcpy(other+2*P,reference+P,n);
        memcpy(reference+P,other+(round%3==2?P:0),n);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> enc=[cb computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent];
        assert(enc);
        [enc setComputePipelineState:pipe];
        assert(copies(enc,ops[round%3],12,2)==1);
        [enc endEncoding]; [cb commit]; [cb waitUntilCompleted];
        assert(cb.status==MTLCommandBufferStatusCompleted);
        assert(!memcmp(pages,reference,4*P) && !memcmp(o.contents,other,3*P));
    }
    free(reference);
    puts("copy overlap: 12 shared-memory GPU checks passed");
}
int main(int argc,char **argv) {
    unsigned char *pages=mmap(NULL,4*P,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANON,-1,0);
    assert(pages!=MAP_FAILED && argc==2 && copy_overlap()==atoi(argv[1]));
    @autoreleasepool {
        device=MTLCreateSystemDefaultDevice();
        assert(device);
        verify(pages,copy_overlap());
    }
    assert(munmap(pages,4*P)==0);
    return 0;
}
M
} > "$tmp/copy.m"
xcrun clang -O2 -Wall -Wextra -Werror -fobjc-arc -mmacosx-version-min=15.0 \
    -framework Foundation -framework Metal "$tmp/copy.m" -o "$tmp/copy"
export VICTORY_METAL_COPIES_IN_COMPUTE=1
VICTORY_METAL_COPY_OVERLAP=0 "$tmp/copy" 0
VICTORY_METAL_COPY_OVERLAP=count "$tmp/copy" 2
VICTORY_METAL_COPY_OVERLAP=1 "$tmp/copy" 1
