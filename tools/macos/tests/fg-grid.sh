#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# sh tools/macos/tests/fg-grid.sh [path/to/metal-bridge.sh]
# Compare the actual unwarped resolver lookup against 64-bit integer floor.
# Each axis is independent, so a single scan covers every output coordinate.
set -eu
umask 077
src=${1:-"$(dirname "$0")/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
sed -n '/^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src" > "$tmp/mvfg"
src="$tmp/mvfg"
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
static const char *probe =
    "#include <metal_stdlib>\nusing namespace metal;\n"
OBJC
    sed -n '/^    "struct K {/,/^    "};/p; /^    "static inline int2 grid_cell(/,/^    "}/p' "$src"
    cat <<'OBJC'
    "kernel void scan(constant uint4 *rows [[buffer(0)]], device int4 *out [[buffer(1)]], uint2 id [[thread_position_in_grid]]) {\n"
    "    const uint4 sizes=rows[2*id.y], prev=rows[2*id.y+1];\n"
    "    if (id.x >= prev.w) return;\n"
    "    K k={}; k.rsz=sizes.xy; k.osz=sizes.zw; k.rszA=prev.xy;\n"
    "    const uint2 gid=min(uint2(id.x),k.osz-1u);\n"
    "    const int2 p=int2(gid);\n"
OBJC
    sed -n '/^    "static inline [[:alpha:]]* resolve_body(/,/^    "    float4 v = lvl0.read/ {
        /^    "    const float2 sc = /,/^    "    const int2 r = /p
    }' "$src"
    if grep -q '^    "    const int2 gridA = ' "$src"; then
        sed -n '/^    "    const int2 gridA = /p' "$src"
        echo '#define GRIDS 2'
    else
        echo '    "    const int2 gridA = int2(-1);"'
        echo '#define GRIDS 1'
    fi
    cat <<'OBJC'
    "    out[prev.z+id.x]=int4(r,gridA);\n}\n";
#define COUNT(x) (sizeof(x)/sizeof(*(x)))
int main(void) { @autoreleasepool {
    static const uint32_t sizes[][2] = {
        {144,144},{160,160},{180,180},{192,192},{1280,720},{1440,900},{1512,982},
        {1600,900},{1728,1117},{1920,1080},{1920,1200},{2048,1152},{2560,1440},
        {2560,1600},{2560,1664},{2880,1800},{3024,1964},{3440,1440},{3456,2234},
        {3840,2160},{5120,2880},{7680,4320},{1081,1921},{16384,16383}};
    // Render/output. Include 96/144, 96/160, 96/180 and 96/192 exactly.
    static const uint32_t ratios[][2] = {{1,1},{9,10},{5,6},{4,5},{10,13},{3,4},{7,10},
        {2,3},{5,8},{3,5},{10,17},{8,15},{1,2},{2,5},{1,3},{1,4},{1023,1024}};
    uint32_t rows[COUNT(sizes)*COUNT(ratios)*GRIDS][8], n=0, total=0, span=0;
    for (int i=0;i<COUNT(sizes);++i) for (int j=0;j<COUNT(ratios);++j)
    for (int change=0;change<GRIDS;++change) {
        uint32_t *r=rows[n++];
        const uint32_t *b=ratios[j], *a=ratios[(j+change)%COUNT(ratios)];
        for (int axis=0;axis<2;++axis) {
            const uint32_t o=r[axis+2]=sizes[i][axis];
            r[axis]=(o*b[0]+b[1]/2)/b[1]; r[axis+4]=(o*a[0]+a[1]/2)/a[1];
        }
        r[6]=total; r[7]=MAX(r[2],r[3]); total+=r[7]; span=MAX(span,r[7]);
    }
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    NSError *err=nil;
    id<MTLLibrary> lib=[dev newLibraryWithSource:[NSString stringWithUTF8String:probe] options:nil error:&err];
    if (!lib) { NSLog(@"Metal grid probe unavailable: %@",err); return 2; }
    id<MTLComputePipelineState> pipe=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"scan"] error:&err];
    if (!pipe) { NSLog(@"grid pipeline: %@",err); return 2; }
    id<MTLBuffer> input=[dev newBufferWithBytes:rows length:sizeof rows options:MTLResourceStorageModeShared];
    id<MTLBuffer> output=[dev newBufferWithLength:16*total options:MTLResourceStorageModeShared];
    id<MTLCommandQueue> queue=[dev newCommandQueue];
    id<MTLCommandBuffer> cb=[queue commandBuffer];
    id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
    if (!input || !output || !c) return 2;
    memset(output.contents,0xff,output.length);
    [c setComputePipelineState:pipe]; [c setBuffer:input offset:0 atIndex:0]; [c setBuffer:output offset:0 atIndex:1];
    [c dispatchThreadgroups:MTLSizeMake((span+63)/64,n,1) threadsPerThreadgroup:MTLSizeMake(64,1,1)];
    [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
    if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"grid dispatch: %@",cb.error); return 2; }
    const int32_t *got=output.contents;
    unsigned tested=0, bad=0;
    for (unsigned i=0;i<n;++i) for (int g=0;g<GRIDS;++g) for (int axis=0;axis<2;++axis) {
        const uint32_t *r=rows[i], size=r[axis+4*g], out=r[axis+2];
        for (unsigned p=0;p<out;++p) {
            const int want=(uint64_t)p*size/out, actual=got[4*(r[6]+p)+2*g+axis];
            ++tested;
            if (actual!=want && ++bad<=16)
                fprintf(stderr,"%c[%c] %u->%u p=%u got %d want %d\n",g?'A':'B',axis?'y':'x',size,out,p,actual,want);
        }
    }
    printf("resolve grid %s: %u sizes, %u ratios, %u mappings, %u wrong\n",
           GRIDS==2?"A+B":"B only",(unsigned)COUNT(sizes),(unsigned)COUNT(ratios),tested,bad);
    return bad!=0;
} }
OBJC
} > "$tmp/grid.m"
xcrun clang -fobjc-arc -framework Foundation -framework Metal "$tmp/grid.m" -o "$tmp/grid"
"$tmp/grid"
