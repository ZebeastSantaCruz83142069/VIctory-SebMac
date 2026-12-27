#!/bin/sh
# Synthetic loading menu check. Read four scalar samples per case.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src="$here/../metal-bridge.sh"
support="$here/fg-motion.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdlib.h>
OBJC
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src"
    sed -n '/^static id<MTLTexture> texture(/,/^}/p; /^enum { DW = /p; /^enum { GX = /p; /^static const float NEARP =/p; /^struct shot {/p' "$support"
    # Same library, constants and stage schedule. Make the cut tally CPU-visible.
    sed -n '/^struct maker {/,/^static uint8_t \*make(/p' "$support" | sed '/^static uint8_t \*make(/d;s/MTLResourceStorageModePrivate/MTLResourceStorageModeShared/g'
    sed -n '/^static uint8_t \*make(/,/^    if (cb.status /p' "$support"
    cat <<'OBJC'
    uint8_t *p = malloc(16); assert(p);
    for (int i = 0; i < 4; ++i) {
        int x = (i & 1) ? 3*OW/4 : OW/4, y = (i < 2) ? OH/4 : 3*OH/4;
        [out getBytes:p + i*4 bytesPerRow:4 fromRegion:MTLRegionMake2D(x,y,1,1) mipmapLevel:0];
    }
    return p;
}
// A mathematical field with rising and falling intensities. The left half changes
// by 192 levels and the right half by 12. The two halves have independent motion.
static struct shot stimulus(id<MTLDevice> dev, int b, float z, int missing) {
    float *d = malloc(DW*DH*sizeof *d), (*v)[2] = calloc(DW*DH,sizeof *v);
    uint8_t *p = malloc(OW*OH*4);
    assert(d && v && p);
    for (int i=0; i<DW*DH; ++i) {
        d[i] = z;
        if (b && i%DW < missing) v[i][0] = v[i][1] = -10000;
    }
    for (int i=0; i<OW*OH; ++i) {
        const int high = b ^ (i/OW >= OH/2);
        const int value = high ? (i%OW < OW/2 ? 216 : 36) : 24;
        p[4*i] = p[4*i+1] = p[4*i+2] = value;
        p[4*i+3] = 255;
    }
    struct shot s;
    s.picture = texture(dev,OW,OH,MTLPixelFormatRGBA8Unorm,p,4);
    s.depth = texture(dev,DW,DH,MTLPixelFormatR32Float,d,4);
    s.move = texture(dev,DW,DH,MTLPixelFormatRG32Float,v,8);
    free(p); free(d); free(v);
    return s;
}
int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) return 2;
        struct maker m = {0};
        if (!ready(&m,dev,[dev newCommandQueue],YES)) return 2;
        enum { VALID, GLOBAL_CUT, LOCAL_CUT, OBSERVE };
        static const struct { const char *name; float za,zb; int invalid_width,want; } cases[] = {
            {"finite depth, valid zero", 0.03f,0.03f,0,VALID},
            {"unchanged clear, valid zero", 0,0,0,LOCAL_CUT},
            {"unchanged clear, half invalid", 0,0,DW/2,LOCAL_CUT},
            {"finite depth, half invalid", 0.03f,0.03f,DW/2,OBSERVE},
            {"finite depth, all invalid", 0.03f,0.03f,DW,GLOBAL_CUT},
            {"unchanged clear, all invalid", 0,0,DW,GLOBAL_CUT},
            {"global depth switch", 0.03f,0,0,GLOBAL_CUT}
        };
        int bad = 0;
        for (int plane=0; plane<2; ++plane) for (unsigned j=0; j<sizeof cases/sizeof cases[0]; ++j) @autoreleasepool {
            struct shot a = stimulus(dev,0,cases[j].za,0), b = stimulus(dev,1,cases[j].zb,cases[j].invalid_width);
            uint8_t *p = make(&m,a,b,plane?513:1);
            if (!p) return 2;
            const uint32_t *count = (const uint32_t *)m.keys.contents + 2*DW*DH;
            const int global = cases[j].want == GLOBAL_CUT, local = cases[j].want == LOCAL_CUT;
            int expected[] = {global || local ? 216 : 120, global ? 36 : 30, global || local ? 24 : 120, global ? 24 : 30};
            int miss = count[0] != DW*DH/64 || count[2] != (global ? 0 : (DW-cases[j].invalid_width)*DH/64);
            for (int i=0; i<4; ++i) {
                for (int c=0; c<3; ++c) if ((cases[j].want!=OBSERVE || (i&1)) && abs(p[4*i+c]-expected[i])>1) miss=1;
                if (p[4*i+3] != 255) miss=1;
            }
            fprintf(stderr,"plane=%d %s depth=%u/%u high=%d,%d low=%d,%d %s\n",plane,cases[j].name,
                    count[2],count[0],p[0],p[8],p[4],p[12],miss?"mismatch":"ok");
            bad += miss; free(p);
        }
        return bad ? 1 : 0;
    }
}
OBJC
} | xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/menu-switch"
"$tmp/menu-switch"
