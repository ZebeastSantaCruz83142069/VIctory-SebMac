#!/bin/sh
# A refusal of the linear limiter must preserve the ordinary tile and
# existing tone-space limit in both the packed and float paths.
set -eu
src=${1:-"$(dirname "$0")/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdint.h>
#include <string.h>
#include <stdlib.h>
#include <assert.h>
static id<MTLDevice> device;
typedef unsigned long long u64;
static u64 now_ns(void){return 0;}
static int fg_times(void){return 0;}
OBJC
    sed -n '/^#define PACK_RGB9E5 /,/^$/p; /^static id<MTLLibrary> rgb9_library(/,/^}/p; /^static const char \*UPSCALE_SOURCE =/,/^    ".*";$/p' "$src"
    cat <<'OBJC'
static int expectLinear, seen, mode, attempted, advertised, basic;
static id<MTLLibrary> watch(const char *src,const char *flag,MTLCompileOptions *co,NSError **e){
    assert(co && co.preprocessorMacros[@"SHARPEN_TILE"]);
    assert((co.preprocessorMacros[@"SHARPEN_LIMIT"]!=nil)==(mode!=4));
    seen++;
    if(co.preprocessorMacros[@"SHARPEN_LINEAR"]){
        assert(seen==1 && mode!=4 && mode!=5);attempted++;
        if(mode==2)return nil;
        if(mode==3){
            NSString *p=[NSString stringWithUTF8String:src];
            p=[p stringByReplacingOccurrencesOfString:@"void upscale_sharpen_packed(" withString:@"void unavailable("];
            return rgb9_library(p.UTF8String,flag,co,e);
        }
    }else basic++;
    return rgb9_library(src,flag,co,e);
}
#define rgb9_library watch
static void upscale_edge_prepare(MTLCompileOptions *co) {
    assert(!!co.preprocessorMacros[@"SHARPEN_LINEAR"]==expectLinear);
    assert(co.preprocessorMacros[@"SHARPEN_TILE"]);
    advertised++;
}
OBJC
    sed -n '/^struct upscale_programs {/,/^};/p; /^static const struct upscale_programs \*upscale_compile(int attempt)$/,/^}/p' "$src"
    cat <<'OBJC'
int main(int argc,char **argv){
    @autoreleasepool {
        assert(argc==2);
        mode=atoi(argv[1]);expectLinear=mode==1;
        device=MTLCreateSystemDefaultDevice();assert(device);
        const struct upscale_programs *p=upscale_compile(0);
        for(int i=0;i<4;i++)assert(p->made[i]);
        assert(seen==1+(mode==2||mode==3));
        assert(attempted==(mode<4)&&basic==(mode!=1)&&advertised==1);
        assert(upscale_compile(0)==p&&advertised==1);
        printf("HDR selector %d passed, attempts %d, linear %d, ordinary %d\n",mode,seen,attempted,basic);
    }
    return 0;
}
OBJC
} > "$tmp/test.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Werror \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
export VICTORY_METALFX_FAST_PACK=1 VICTORY_METAL_SHARPEN_TILE=1
export VICTORY_METAL_SHARPEN_LINEAR=1 VICTORY_METAL_SHARPEN_LIMIT=1
for mode in 1 2 3; do "$tmp/test" "$mode"; done
VICTORY_METAL_SHARPEN_LIMIT=0 "$tmp/test" 4
VICTORY_METAL_SHARPEN_LINEAR=0 "$tmp/test" 5
