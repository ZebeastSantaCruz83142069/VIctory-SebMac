#!/bin/sh
# Compare all GPU-written bytes from both production mesh preparation paths.
set -eu
cd "$(dirname "$0")/../../.."
bin=$(mktemp -t zver-pull)
trap 'unlink "$bin"' EXIT
{
cat <<'HEAD'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
HEAD
sed -n '/^static const char \*PULL_SOURCE =/,/^    "}\\n";/p' tools/macos/metal-bridge.sh
cat <<'TEST'
typedef struct { uint64_t indirect; uint32_t groups, threads, stride, offset; } Job;
int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [dev newCommandQueue];
        assert(queue && sizeof(Job)==24);
        id<MTLComputePipelineState> pipes[2];
        enum { N=4096 };
        id<MTLBuffer> outputs[2], heads[2];
        for (int m=0; m<2; ++m) {
            NSError *err = nil;
            NSString *source = [NSString stringWithUTF8String:PULL_SOURCE];
            if (m) source = [@"#define PULL_SIMD 1\n" stringByAppendingString:source];
            id<MTLLibrary> lib = [dev newLibraryWithSource:source options:nil error:&err];
            if (!lib) { NSLog(@"%@",err); return 2; }
            pipes[m] = [dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"pull_prep"] error:&err];
            assert(pipes[m] && (!m || pipes[m].threadExecutionWidth==32));
            outputs[m]=[dev newBufferWithLength:N*64 options:MTLResourceStorageModeShared];
            heads[m]=[dev newBufferWithLength:48 options:MTLResourceStorageModeShared];
        }
        id<MTLBuffer> jobs=[dev newBufferWithLength:N*sizeof(Job) options:MTLResourceStorageModeShared];
        id<MTLBuffer> args=[dev newBufferWithLength:N*16 options:MTLResourceStorageModeShared];
        unsigned sizes[]={0,1,2,17,31,32,33,63,64,65,127,128,129,283,513,1025,4096};
        unsigned cases=0, seed=327;
        for (int config=0; config<12; config++) {
            for (int m=0;m<2;m++) {
                uint32_t *h=heads[m].contents;
                memset(h,0,48);
                // Compare modulo-32-bit accounting across counter wraps as well.
                h[3]=h[4]=h[5]=h[6]=h[10]=h[11]=UINT32_MAX-7u;
            }
            for (unsigned z=0;z<sizeof sizes/sizeof *sizes;z++) @autoreleasepool {
                uint32_t n=sizes[z];
                for (unsigned i=0;i<n;i++) {
                    seed=1664525u*seed+1013904223u;
                    uint32_t *a=(uint32_t*)args.contents+4*i;
                    a[0]=config>=6 ? 99999 : i%5 ? (seed>>16)%41 : 0;
                    a[1]=i%7?1:0; a[2]=i%11?2:0;
                    uint32_t threads=config>=6 ? 1024 : 64, stride=(seed%32+1)*4;
                    if (config>=8) {
                        // 256 threads and stride 4 cross the 27-bit bound at 32768 groups.
                        // Put a single larger job in lane 31 of alternating tiles.
                        threads=256; stride=4;
                        a[0]=32767u+(config>=10 && i%64==31); a[1]=a[2]=1;
                    }
                    ((Job*)jobs.contents)[i]=(Job){i%3 ? args.gpuAddress+16*i : 0,
                        MIN(a[0],65535),threads,stride|(i%7==0),64*i};
                }
                uint32_t params[]={n,config<8 && (config&2) ? 1048576 : 1073741824,config&1,(config&2)!=0};
                for (unsigned m=0;m<2;m++) {
                    memset(outputs[m].contents,0x55,N*64);
                    id<MTLCommandBuffer> cb=[queue commandBuffer];
                    id<MTLComputeCommandEncoder> enc=[cb computeCommandEncoder];
                    [enc setComputePipelineState:pipes[m]];
                    [enc setBuffer:jobs offset:0 atIndex:0];
                    [enc setBuffer:outputs[m] offset:0 atIndex:1];
                    [enc setBuffer:heads[m] offset:0 atIndex:2];
                    [enc setBytes:params length:sizeof params atIndex:3];
                    [enc useResource:args usage:MTLResourceUsageRead];
                    [enc dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(m?32:64,1,1)];
                    [enc endEncoding]; [cb commit]; [cb waitUntilCompleted];
                    assert(cb.status==MTLCommandBufferStatusCompleted);
                }
                if (memcmp(heads[0].contents,heads[1].contents,48) ||
                    memcmp(outputs[0].contents,outputs[1].contents,N*64)) {
                    fprintf(stderr,"Mismatch config %d n=%u\n",config,n);
                    return 3;
                }
                cases++;
            }
        }
        printf("%s: %u matching cases (all draw records, ring and counters)\n",dev.name.UTF8String,cases);
    }
    return 0;
}
TEST
} | /usr/bin/clang -O2 -Wall -fobjc-arc -x objective-c - -framework Metal -framework Foundation -o "$bin"
"$bin"
