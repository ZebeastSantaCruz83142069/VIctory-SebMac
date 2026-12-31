#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Generated frames around the camera's own car, as a drive at night shows them. Requires macOS with Metal; no game.
# Usage: sh tools/macos/tests/fg-night.sh
set -eu
here=$(dirname "$0")
src="$here/../metal-bridge.sh"
# --reference reads only the original bridge's embedded shader and matching ABI.
reference=
ramps=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --reference) [ "$#" -ge 2 ] && [ -f "$2" ] || exit 2; reference=$2; shift ;;
        --ramps) ramps=1 ;;
        *) echo 'usage: sh fg-night.sh [--reference ORIGINAL_BRIDGE] [--ramps]' >&2; exit 2 ;;
    esac
    shift
done
if [ -n "$reference" ]; then
    # (How far off the title draws the depth came last. A bridge from before that is compared all the same.)
    layout_() { sed -n '/^struct fg_k {/{ s/ float jitter_b\[2\];//; p; }; /^#define FG_CUT_PCT /p' "$1"; }
    [ "$(layout_ "$src")" = "$(layout_ "$reference")" ] || { echo 'FG layout mismatch' >&2; exit 2; }
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
head_() {
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>
OBJC
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src"
    sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$here/fg-motion.sh"
}
# Road that something nearer hid in the older frame gets the newer frame's own picture of its place only if that was the
# camera's own car, which stands still on the screen (hold_at). What has no motion vector is not known to.
{
    head_
    cat <<'OBJC'
static const char *PROBE =
"\nkernel void hold_probe(uint i [[thread_position_in_grid]], constant K &k [[buffer(0)]], constant uint *none [[buffer(2)]],\n"
"    device uint *held [[buffer(4)]], constant float4 *at [[buffer(5)]], T frame [[texture(0)]], T depthA [[texture(4)]], T mvA [[texture(5)]])\n"
"{ float3 o; const float2 c = at[i].xy + 0.5f, own = plain_at(none, c, float2(k.osz));\n"
"    held[i] = hold_at(k, int2(at[i].xy), none, none, frame, frame, depthA, mvA, true, c, c + float2(0.0f, at[i].w), at[i].z, at[i].w, float2(0.0f), own, own, o) ? 1u : 0u; }\n"
"kernel void turn_probe(constant K &k [[buffer(0)]], const device uint *keys [[buffer(1)]], constant uint *now [[buffer(2)]],\n"
"    device float4 *result [[buffer(3)]], T a [[texture(0)]], T b [[texture(1)]], T depth [[texture(2)]], T dil [[texture(3)]]) {\n"
"    const float3 x(0,2,8); const float2 u = x.xy / x.z;\n"
"    const float4 way = float4(half4(car_near(k, keys, dil, float3(0,0.5f,0), u)));\n"
"    float3 light = float3(0);\n"
"    const bool ok = way.w > 0 && goes_along(k, now, a, b, depth, depth, to_pixel(u, float2(k.osz)), x, way.xyz, light);\n"
"    result[0] = way; result[1] = float4(light, ok ? 1.0f : 0.0f);\n"
"}\n"
"kernel void paint_probe(uint lane [[thread_position_in_grid]], constant K &k [[buffer(0)]], constant uint *now [[buffer(2)]],\n"
"    device float4 *result [[buffer(3)]], T a [[texture(0)]], T b [[texture(1)]], T depthA [[texture(2)]], T depthB [[texture(3)]]) {\n"
"    const float3 X(0,2,8), way(lane ? .24f : -.24f,0,3);\n"
"    float2 qa,qb; float ratio=99, ignored=0; float3 value(0);\n"
"    const bool va=IN_A(X,qa), vb=IN_B(X,qb);\n"
"    const bool support=va!=vb && (va ? half_on(k,now,WAY_B_HALF,a,depthA,k.rszA,X,-way,ratio,ignored)\n"
"                                    : half_on(k,now,WAY_A_HALF,b,depthB,k.rsz,X,way,ratio,ignored));\n"
"    const bool ok=goes_along(k,now,a,b,depthA,depthB,to_pixel(X.xy/X.z,float2(k.osz)),X,way,value);\n"
"    result[2*lane]=float4(value,ok?1.0f:0.0f); result[2*lane+1]=float4(va?1.0f:0.0f,vb?1.0f:0.0f,support?1.0f:0.0f,ratio);\n"
"}\n";
// A moving beam with a hard edge crosses a flat road during a turn. The
// caster travels mostly forward. Its small sideways movement reverses
// sign between B's axes and the halfway axes. Moving the samples in B's
// axes therefore selects the other lighting state at the midpoint.
static BOOL turn_light(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLLibrary> lib) {
    enum { R=512, W=1024, CAMERA=4*R*R+4, WAY=816+2*81+4 };
    const struct fg_k k = { .rsz={R,R}, .rsz_a={R,R}, .osz={W,W}, .vscale={1,1}, .vscale_a={1,1}, .t=.5f, .flags=513, .nearp=.1f, .farp=1e8f };
    NSError *error=nil;
    id<MTLComputePipelineState> pipe=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"turn_probe"] error:&error];
    if (!pipe) { NSLog(@"%@",error); return NO; }
    id<MTLBuffer> keys=[dev newBufferWithLength:(CAMERA+64)*4 options:MTLResourceStorageModeShared];
    id<MTLBuffer> now=[dev newBufferWithLength:1024*4 options:MTLResourceStorageModeShared];
    id<MTLBuffer> out=[dev newBufferWithLength:32 options:MTLResourceStorageModeShared];
    assert(keys && now && out);
    float *z=malloc(R*R*sizeof *z);
    assert(z);
    for (int i=0;i<R*R;i++) z[i]=.05f*fmaxf((i/R+.5f-R/2)/(R/2),0); // y=2 metres
    id<MTLTexture> depth=texture(dev,R,R,MTLPixelFormatR32Float,z,4);
    free(z);
    int bad=0;
    for (int n=0;n<8;n++) @autoreleasepool {
        const int sign=n<2 ? -1 : 1;
        const float edge=(n&1) ? -.0625f : .0625f;
        const float angle=n==4 || n==5 ? 0 : sign*6.0f*(float)M_PI/180;
        const float l=1.2f, h=.4f, c=cosf(angle), s=sinf(angle), C=cosf(2*angle), S=sinf(2*angle);
        // Two copies of H carry B to the midpoint and the midpoint to A.
        const float H[12]={c,0,s*l,0, 0,1,0,0, -s/l,0,c,h};
        const float inv[12]={c,0,-s*l,s*l*h, 0,1,0,0, s/l,0,c,-c*h};
        const float ba[12]={C,0,S*l,s*l*h, 0,1,0,0, -S/l,0,C,(1+c)*h};
        const float ab[12]={C,0,-S*l,s*l*h*(1+2*c), 0,1,0,0, S/l,0,C,-(c+C)*h};
        uint32_t *cam=(uint32_t *)keys.contents+CAMERA, *way=(uint32_t *)now.contents+WAY;
        memcpy(cam,ba,48); memcpy(cam+12,ab,48); memcpy(cam+40,H,48); cam[36]=n==7 ? 0 : 2;
        memcpy(way+12,H,48); memcpy(way+24,inv,48);
        // One tracked bumper beside the tested ground point. Control
        // cases use a world-fixed bumper and a missing camera estimate.
        const float dx=n==6 ? 0 : -sign*.25f, dz=n==6 ? 0 : 4;
        const float mx=c*dx+s*l*dz, mz=-s*dx/l+c*dz;
        const int ix=(int)((1+sign*.15f)*(R/2)), iy=(int)(1.15f*(R/2));
        const float x=8*(ix+.5f-R/2)/(R/2), y=8*(iy+.5f-R/2)/(R/2);
        const float xa=C*(x-dx)+S*l*(8-dz)+ba[3], za=-S/l*(x-dx)+C*(8-dz)+ba[11];
        float (*v)[4]=calloc(R*R,sizeof *v); assert(v);
        float *m=v[iy*R+ix];
        m[0]=(xa/za-x/8)*(R/2); m[1]=(y/za-y/8)*(R/2); m[2]=.1f/8; m[3]=4+za/8;
        id<MTLTexture> dil=texture(dev,R,R,MTLPixelFormatRGBA32Float,v,16);
        free(v);
        // Inverse-project each pixel onto the road, then light it using
        // the physical beam position at that endpoint, independently of FG.
        id<MTLTexture> frame[2];
        for (int j=0;j<2;j++) {
            uint8_t (*p)[4]=malloc(W*W*sizeof *p); assert(p);
            for (int i=0;i<W*W;i++) {
                const float a=(i%W+.5f-W/2)/(W/2), b=(i/W+.5f-W/2)/(W/2), z0=2/fmaxf(.001f,b);
                const float X=c*a*z0+(j ? s*l*z0 : -s*l*(z0-h));
                const int level=sign*(X-(j ? .5f : -.5f)*mx)>edge ? 204 : 32;
                p[i][0]=p[i][1]=p[i][2]=level; p[i][3]=255;
            }
            frame[j]=texture(dev,W,W,MTLPixelFormatRGBA8Unorm,p,4); free(p);
        }
        id<MTLCommandBuffer> cb=[queue commandBuffer]; id<MTLComputeCommandEncoder> enc=[cb computeCommandEncoder];
        [enc setComputePipelineState:pipe]; [enc setBytes:&k length:sizeof k atIndex:0];
        [enc setBuffer:keys offset:0 atIndex:1]; [enc setBuffer:now offset:0 atIndex:2]; [enc setBuffer:out offset:0 atIndex:3];
        [enc setTexture:frame[0] atIndex:0]; [enc setTexture:frame[1] atIndex:1]; [enc setTexture:depth atIndex:2]; [enc setTexture:dil atIndex:3];
        [enc dispatchThreads:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];
        [enc endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return NO; }
        const float *r=out.contents;
        const float want=edge<0 ? 204 : 32;
        BOOL ok=n>=6 ? r[3]==0 && r[7]==0 : r[3]==1 && r[7]==1 && fabsf(r[0]-mx)<.004f && fabsf(r[1])<.004f && fabsf(r[2]-mz)<.004f;
        if (n<6) for (int j=4;j<7;j++) ok &= fabsf(r[j]-want)<1;
        if (!ok) printf("turn case %d way %.4f/%.4f expected %.4f/%.4f, light %.1f expected %.1f, valid %.0f/%.0f\n",n,r[0],r[2],mx,mz,r[4],want,r[3],r[7]);
        bad+=!ok;
    }
    printf("moving light in turns and controls %d/8\n",8-bad);
    return !bad;
}
enum { N = 128, HELD = 1024 + 768*480 + 240*81*12 };
// One real view contains a closer vehicle. The other sees a road
// point whose painted color or bridge shadow is fixed in world space.
// The vehicle moves, but casts no shadow here. Check that the intended
// low-contrast, single-view branch was reached in every case.
static BOOL fixed_paint(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLLibrary> lib) {
    enum { R=512, W=768, WAY=816+2*81+4 };
    enum { solid, yellow, dash, bar, bridge, under, ramp };
    const struct fg_k k={.rsz={R,R},.rsz_a={R,R},.osz={W,W},.vscale={1,1},.vscale_a={1,1},
                         .t=.5f,.flags=513,.nearp=.1f,.farp=1e8f};
    NSError *err=nil;
    id<MTLComputePipelineState> pipe=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"paint_probe"] error:&err];
    if (!pipe) { NSLog(@"%@",err); return NO; }
    id<MTLBuffer> now=[dev newBufferWithLength:4*HELD options:MTLResourceStorageModeShared];
    id<MTLBuffer> out=[dev newBufferWithLength:64 options:MTLResourceStorageModeShared];
    assert(now && out);
    float *m=now.contents;
    memset(m,0,4*HELD); m[5]=.5f;
    const float matrices[]={1,0,0,0,0,1,0,0,0,0,1,1.5f, 1,0,0,0,0,1,0,0,0,0,1,-1.5f};
    memcpy(m+WAY+12,matrices,sizeof matrices);
    float *z=malloc(R*R*sizeof *z);
    uint8_t (*p)[4]=malloc(W*W*sizeof *p);
    assert(z && p);
    for (int i=0;i<R*R;i++) z[i]=.05f*fmaxf((i/R+.5f-R/2)/(R/2),0);
    id<MTLTexture> floorZ=texture(dev,R,R,MTLPixelFormatR32Float,z,4);
    for (int i=0;i<R*R;i++) z[i]=.03f;
    id<MTLTexture> blocker=texture(dev,R,R,MTLPixelFormatR32Float,z,4);
    free(z);
    for (int i=0;i<W*W;i++) { p[i][0]=192; p[i][1]=24; p[i][2]=12; p[i][3]=255; }
    id<MTLTexture> hidden=texture(dev,W,W,MTLPixelFormatRGBA8Unorm,p,4);
    int bad=0,total=0;
    for (int j=0;j<2;j++) for (int test=solid;test<=ramp;test++) @autoreleasepool {
        // Independently intersect the ray with the y=2 plane and shade
        // the world point. Both traversals meet X=0, Z=8 at the midpoint.
        for (int i=0;i<W*W;i++) {
            const float d=2/fmaxf(.01f,(i/W+.5f-W/2)/(W/2));
            const float x=d*(i%W+.5f-W/2)/(W/2), z=d+(j?1.5f:-1.5f)-8;
            const BOOL lane=fabsf(x)<.09f, shade=(j?z:-z)>-.45f && (j?z:-z)<3.55f;
            int gray=test==solid?144:test==bar && fabsf(z)<.11f?224:test==dash && lane && fabsf(z)<1.5f?224:
                     test==ramp?150+(int)roundf(fmaxf(-24,fminf(24,12*z))):96;
            int dim=(test==bridge || test==under) && shade ? 2 : 1;
            const BOOL stripe=(test==yellow || test==under) && lane;
            p[i][0]=(stripe?224:gray)/dim; p[i][1]=(stripe?176:gray)/dim; p[i][2]=(stripe?32:gray)/dim; p[i][3]=255;
        }
        id<MTLTexture> visible=texture(dev,W,W,MTLPixelFormatRGBA8Unorm,p,4);
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> e=[cb computeCommandEncoder];
        [e setComputePipelineState:pipe]; [e setBytes:&k length:sizeof k atIndex:0];
        [e setBuffer:now offset:0 atIndex:2]; [e setBuffer:out offset:0 atIndex:3];
        [e setTexture:j?hidden:visible atIndex:0]; [e setTexture:j?visible:hidden atIndex:1];
        [e setTexture:j?blocker:floorZ atIndex:2]; [e setTexture:j?floorZ:blocker atIndex:3];
        [e dispatchThreads:MTLSizeMake(2,1,1) threadsPerThreadgroup:MTLSizeMake(2,1,1)];
        [e endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); free(p); return NO; }
        const int expected[][3]={{144,144,144},{224,176,32},{224,224,224},{224,224,224},{48,48,48},{112,88,16},{150,150,150}};
        for (int lane=0;lane<2;lane++) {
            const float *v=(const float *)out.contents+lane*8;
            BOOL ok=v[3]==1 && v[4]==1-j && v[5]==j && v[6]==1 && fabsf(v[7])<.30f;
            for (int c=0;c<3;c++) ok &= fabsf(v[c]-expected[test-solid][c])<=(test==ramp?2:1);
            if (!ok) printf("fixed road case %d view %d direction %d rgb %.1f %.1f %.1f valid %.0f/%.0f/%.0f/%.0f r=%.3f\n",
                            test-solid,j,lane,v[0],v[1],v[2],v[3],v[4],v[5],v[6],v[7]);
            bad+=!ok; ++total;
        }
    }
    free(p);
    printf("fixed lane paint and bridge shadows %d/%d\n",total-bad,total);
    return bad==0;
}
int main(void) { @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice(); id<MTLCommandQueue> queue = [dev newCommandQueue]; NSError *err = nil;
    MTLCompileOptions *opts = [MTLCompileOptions new];
    opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT), @"CUT_LOG_FG": @0, @"RIM_FG": @1, @"EDGE_FG": @1, @"CAMERA_FG": @1, @"PLANE_FG": @1,
                                @"LIGHT_FG": @1, @"SLOPE_FG": @1, @"ROAD_FG": @1, @"LEFT_FG": @1, @"HALO_FG": @1, @"DETAIL_FG": @1, @"SHADE_FG": @2, @"TRAFFIC_FG": @2, @"LAMP_FG": @2};
    id<MTLLibrary> lib = [dev newLibraryWithSource:[[NSString stringWithUTF8String:MVFG_SOURCE] stringByAppendingString:[NSString stringWithUTF8String:PROBE]] options:opts error:&err];
    if (!lib) { NSLog(@"%@", err); return 1; }
    id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"hold_probe"] error:&err]; assert(pipe);
    id<MTLBuffer> none = [dev newBufferWithLength:HELD*4 options:MTLResourceStorageModeShared]; memset(none.contents, 0, HELD*4);
    static const struct { const char *what; float x, y; int hold; uint32_t flags; } cases[] = {
        {"measured, stands still", 0, 0, 1, 0}, {"measured, nearly still", 1.5f, -1, 1, 0}, {"measured, runs with the road", 0, 36, 0, 0}, {"measured, crosses", -28, 4, 0, 0},
        {"no vector (not a number)", NAN, NAN, 0, 0}, {"no vector (infinite)", INFINITY, 0, 0, 0}, {"no vector (65504)", 65504, 65504, 0, 0}, {"no vector (one half of it)", 0, -6000, 0, 0},
        {"the first pair after a reset", 0, 0, 0, 1024} };
    int bad = 0, all = 0;
    for (unsigned i = 0; i < sizeof cases/sizeof *cases; ++i) for (int scale = 2; scale <= 4; ++scale) @autoreleasepool { // rendered at 1, 1/1.5 and 1/2 of the output
        const int R = N*2/scale; float (*d)[1] = malloc(R*R*sizeof *d), (*m)[2] = malloc(R*R*sizeof *m); assert(d && m);
        for (int j = 0; j < R*R; ++j) {
            const BOOL hider = j%R > R/4 && j%R < R*3/4 && j/R > R/4 && j/R < R*3/4;
            d[j][0] = hider ? 0.03f : 0.02f; m[j][0] = hider ? cases[i].x : 0; m[j][1] = hider ? cases[i].y : 36;
        }
        uint8_t *px = calloc(N*N, 4); assert(px);
        id<MTLTexture> depth = texture(dev, R, R, MTLPixelFormatR32Float, d, 4), move = texture(dev, R, R, MTLPixelFormatRG32Float, m, 8), frame = texture(dev, N, N, MTLPixelFormatRGBA8Unorm, px, 4);
        free(d); free(m); free(px);
        const struct fg_k k = { .rsz={R,R}, .rsz_a={R,R}, .osz={N,N}, .vscale={1,1}, .vscale_a={1,1}, .t=0.5f, .flags=1|512|cases[i].flags, .nearp=0.1f, .farp=10000 };
        static const float at[4][4] = { {60,60,0.02f,36}, {70,50,0.02f,36}, {50,70,0.02f,36}, {64,64,0.02f,36} };
        id<MTLBuffer> held = [dev newBufferWithLength:16 options:MTLResourceStorageModeShared];
        id<MTLCommandBuffer> cb = [queue commandBuffer]; id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        [c setComputePipelineState:pipe]; [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:none offset:0 atIndex:2]; [c setBuffer:held offset:0 atIndex:4]; [c setBytes:at length:sizeof at atIndex:5];
        [c setTexture:frame atIndex:0]; [c setTexture:depth atIndex:4]; [c setTexture:move atIndex:5];
        [c dispatchThreads:MTLSizeMake(4,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)]; [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return 1; }
        const uint32_t *h = held.contents; int wrong = 0;
        for (int j = 0; j < 4; ++j) wrong += h[j] != (uint32_t)cases[i].hold;
        if (wrong) printf("%s, output %.1f times the render size: %d of 4 places %s\n", cases[i].what, scale/2.0, wrong, cases[i].hold ? "not held" : "held as if the camera's car had hidden them");
        all += 4; bad += wrong;
    }
    printf("what hid the road: %d of %d right\n", all - bad, all);
    bad += !turn_light(dev,queue,lib);
    bad += !fixed_paint(dev,queue,lib);
    return bad != 0;
} }
OBJC
} > "$tmp/hold.m"
xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/hold.m" -o "$tmp/hold"
"$tmp/hold"
# The drive of fg-motion.sh in light that stands still on the screen, as the car drives in it at night: a generated frame has
# to show the road brighter where it has come into the light. Without VICTORY_FRAMEGEN_LAMP=1 and with it, against the frame
# drawn for that very moment. What lies on the road, or changes all at once, must come out as before.
drive_() {
    head_
    printf '#define NIGHT_RAMPS %s\n' "$ramps"
    if [ -n "$reference" ]; then
        sed -n '/^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$reference" |
            sed 's/^\(static const char \*\)MVFG_SOURCE =/\1NIGHT_REFERENCE =/'
    else
        echo 'static const char *NIGHT_REFERENCE = NULL;'
    fi
    sed -n '/^\/\/ A drive drawn by the CPU/,/^static BOOL drive(/p' "$here/fg-motion.sh" | sed '$d' | sed "$1"
    cat <<'OBJC'
enum { FRAMES = 23, SCORES = 5 };
static float ease(float a, float b, float x) { const float t = fminf(fmaxf((x-a)/(b-a),0),1); return t*t*(3-2*t); }
// What is on the screen (x, y in pixels), and what is on the road (X to the side, W along it, in metres).
static float on_screen(int l, float x, float y) {
    const float dim = 0.18f;
    if (l == 1) return dim + (1-dim)*ease(898, 902, y);
    if (l == 2) return dim + (1-dim)*ease(860, 940, y);
    if (l == 3) { const float u = (x-960)/560, v = (y-900)/260; return dim + (1-dim)*(1-ease(0.98f, 1.02f, sqrtf(u*u+v*v))); }
    if (l == 4) return dim + (1-dim)*(1-ease(818, 822, y));
    if (l == 5) return dim + (1-dim)*ease(598, 602, x);
    return 1;
}
static float on_road(int l, float X, float W) {
    if (l == 6) { const float u = X/2.6f, v = (fmodf(W, 26) - 13)/5; return 0.18f + 0.82f*expf(-(u*u+v*v)*1.2f); }
    if (l == 7) return fmodf(W, 13) < 5 && fmodf(W, 1.0f) < 0.5f && fabsf(X) < 2 ? 2.0f : 1;
    return l == 8 && fmodf(W, STEP) < 0.5f*STEP ? 0.45f : 1;
}
static float light(int l, const struct scene *s, float at, int px, int py) {
    if (l < 6) return on_screen(l, px+0.5f, py+0.5f);
    if (l == 9) return fmodf(at/STEP, 3) < 0.9f ? 1.0f : 0.6f;
    const float x = (px+0.5f-0.5f*OW)/(0.5f*OW), y = (py+0.5f-0.5f*OH)/(0.5f*OW); float c[3], z, d[3];
    if (look(s, at, x, y, c, &z)) return 1;
    ray(x, y, d); const float t = d[1] > 1e-3f ? s->high/d[1] : 1e9f;
    return fabsf(z - t) < 1e-3f*t && t < 60 ? on_road(l, d[0]*t, d[2]*t + at + s->from) : l == 6 ? 0.18f : 1;
}
static uint8_t *lit(const uint8_t *p, int l, const struct scene *s, float at) {
    uint8_t *o = malloc(OW*OH*4); assert(o);
    dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^(size_t y) { for (int x = 0; x < OW; ++x) { const float v = light(l, s, at, x, (int)y);
        for (int j = 0; j < 3; ++j) o[(y*OW+x)*4+j] = (uint8_t)fminf(p[(y*OW+x)*4+j]*v + 0.5f, 255); o[(y*OW+x)*4+3] = 255; } });
    return o;
}
// An exposure change affects the whole SDR image, including the car and sky.
// Scale the cached CPU renders, never a generated picture. Keep alpha opaque.
static uint8_t *exposed(const uint8_t *p, float gain) {
    uint8_t *out = malloc(OW*OH*4); assert(out);
    for (int i = 0; i < OW*OH*4; i += 4) {
        for (int j = 0; j < 3; ++j) out[i+j] = (uint8_t)(p[i+j]*gain + 0.5f);
        out[i+3] = 255;
    }
    return out;
}
static int luma(const uint8_t *p) { return (p[0] + 2*p[1] + p[2] + 2)/4; }
// Pair 18 -> 19. The nearest left post leaves the picture in B, but still
// crosses the wall at 18.5. Only the existing CPU renders define support.
enum { NX_FLAT, NX_GAP, NX_POST, NX_RIM, NX_LINE, NX_COUNT };
typedef struct { int n, miss, prior, fixed, lost; double error, before; } ExitStat;
static void exit_count(ExitStat *s, int bad, int old, float error, float before) {
    ++s->n; s->miss+=bad; s->prior+=old; s->fixed+=old && !bad; s->lost+=!old && bad;
    s->error+=error; s->before+=before;
}
// Within the flat mask a wall point is genuinely hidden if A sees the
// nearer post on that ray and its B projection falls outside the image.
static BOOL exit_hidden(const struct scene *s, int x, int y) {
    const float hw=OW*.5f, u=x+.5f-hw, v=y+.5f-OH*.5f;
    float d[3]; ray(u/hw,v/hw,d);
    const float z=-s->left/d[0], step=.5f*STEP/(1+DOWN*DOWN);
    if (z<=step || d[1]*z<=-3 || d[1]*z>=s->high) return NO;
    const float bx=hw+u*z/(z-step), by=OH*.5f+(v*z+hw*DOWN*step/LENS)/(z-step);
    if (bx>=0 && bx<OW && by>=0 && by<OH) return NO;
    const float ax=hw+u*z/(z+step), ay=OH*.5f+(v*z-hw*DOWN*step/LENS)/(z+step);
    return ax>=0 && ax<OW && ay>=0 && ay<OH && post_at(s,18*STEP,(int)ax,(int)ay);
}
static float exit_rgb(const uint8_t *p, const uint8_t *mid, float gain) {
    float e=0;
    for (int c=0;c<3;++c) e=fmaxf(e,fabsf(p[c]-gain*mid[c]));
    return e;
}
static BOOL exit_score(const struct scene *s, const uint8_t *q, const uint8_t *base,
                       const uint8_t *a, const uint8_t *b, const uint8_t *mid, float ga, float gb) {
    static const char *ids[]={"stable","hidden_wall","pole","pole_edge","wall_line"};
    ExitStat stat[NX_COUNT]={0};
    const float g=.5f*(ga+gb);
    int alpha=0, confirmed=0, confirmedGap=0;
    for (int y=0;y<OH/2;++y) for (int x=0;x<OW/8;++x) {
        const int i=4*(y*OW+x), av=luma(a+i), bv=luma(b+i), mv=luma(mid+i);
        const uint8_t *prior=(base?base:q)+i;
        const int got=luma(q+i), was=luma(prior);
        alpha+=(q[i+3]!=255 || prior[3]!=255);
        const float e=fabsf(got-mv*g), old=fabsf(was-mv*g);
        if (x>=2 && y>=2 && mv>=80 && abs(av-mv)<=2 && abs(bv-mv)<=2 &&
            abs(luma(mid+i-8)-mv)<=3 && abs(luma(mid+i+8)-mv)<=3 &&
            abs(luma(mid+i-8*OW)-mv)<=3 && abs(luma(mid+i+8*OW)-mv)<=3) {
            const float lo=fminf(ga*av,gb*bv)-6, hi=fmaxf(ga*av,gb*bv)+6;
            exit_count(stat+NX_FLAT,got<lo || got>hi,was<lo || was>hi,e,old);
            const BOOL recovered=(was<lo || was>hi) && got>=lo && got<=hi &&
                                 exit_rgb(q+i,mid+i,g)<=6;
            confirmed+=recovered;
            if (exit_hidden(s,x,y)) {
                confirmedGap+=recovered;
                const float rgb=exit_rgb(q+i,mid+i,g), ref=exit_rgb(prior,mid+i,g);
                exit_count(stat+NX_GAP,rgb>6,ref>6,rgb,ref);
            }
        } else if (mv<=55) {
            if (post_at(s,18.5f*STEP,x,y)) {
                // Both endpoints miss for every gain pair. Freeze support
                // across variants and reject a featureless black substitute.
                if (0.5f*fminf(av,bv)-0.75f*mv<24) continue;
                const float miss=fminf(ga*av,gb*bv)-g*mv;
                const int k=luma(mid+i+4*6)>=mv+48 ? NX_RIM : NX_POST;
                exit_count(stat+k,2*e>=miss || e>16*g,2*old>=miss || old>16*g,e,old);
            } else if (abs(mid[i]-mid[i+2])<=2) {
                const float rgb=exit_rgb(q+i,mid+i,g), ref=exit_rgb(prior,mid+i,g);
                exit_count(stat+NX_LINE,rgb>6,ref>6,rgb,ref);
            }
        }
    }
    BOOL ok=!alpha;
    for (int k=0;k<NX_COUNT;++k) {
        const ExitStat r=stat[k];
        const BOOL pole=k==NX_POST || k==NX_RIM;
        BOOL pass=r.n>=100 && (!pole || 2*r.miss<r.n);
        // Even without a reference, protect the newly visible wall at
        // both scales and exposures. Score the moving post separately.
        if (k==NX_GAP && ga==gb) pass &= 20*r.miss<r.n && r.error<5*r.n;
        // Across a lighting transition the revealed surface should take
        // the intermediate exposure. Keep markings and post edges intact.
        if (k==NX_GAP && ga!=gb) pass &= 5*r.miss<r.n && r.error<9*r.n;
        if (base && (pole || (ga!=gb && k==NX_LINE))) pass &= r.lost==0;
        if (base && ga==gb) {
            if (k==NX_FLAT || k==NX_LINE) pass &= (k==NX_FLAT && r.prior ? confirmed>r.lost : r.miss<=r.prior);
            if (k==NX_GAP) pass &= (r.prior ? r.fixed>r.lost && r.error<r.before : !r.miss);
        }
        printf("exit_probe render=%d pair=18 gain=%.2f/%.2f id=%s n=%d miss=%d mae=%.4f "
               "ref_miss=%d ref_mae=%.4f fixed=%d lost=%d alpha=%d confirmed=%d status=%s\n",
               DW,ga,gb,ids[k],r.n,r.miss,r.n?r.error/r.n:-1,base?r.prior:-1,
               base && r.n?r.before/r.n:-1,base?r.fixed:-1,base?r.lost:-1,alpha,
               base && k==NX_FLAT ? confirmed : base && k==NX_GAP ? confirmedGap : -1,
               pass && !alpha?"ok":"FAIL");
        ok &= pass;
    }
    return ok;
}
// make() has finished and flipped now. The opposite slot still holds the
// history immediately before 18 -> 19. Replay only this pair, never the drive.
static uint8_t *exit_replay(struct maker *other, const struct maker *live, struct shot a, struct shot b) {
    const uint32_t *old=live->held[live->now ^ 1].contents;
    if (!(old[0]&1u) || (old[0]&4u) || !old[1]) return NULL;
    memcpy(other->held[other->now].contents,old,HELD*4);
    other->prior[other->now]=live->prior[live->now ^ 1];
    other->latest[other->now]=live->latest[live->now ^ 1];
    uint8_t *q=make(other,a,b,513);
    const uint32_t *now=other->held[other->now].contents;
    if (!(now[0]&1u) || (now[0]&4u) || !now[1]) { free(q); return NULL; }
    return q;
}
static BOOL exit_pair(const struct scene *s, const struct maker *live, struct maker *ref,
                      struct shot a, struct shot b, const uint8_t *q, float gain,
                      uint8_t *const pic[], const uint8_t *mid) {
    BOOL ok=YES;
    for (int ramp=0;ramp<=NIGHT_RAMPS;++ramp) @autoreleasepool {
        const float gb=ramp?1.5f-gain:gain;
        struct shot end=b;
        uint8_t *extra=NULL;
        if (ramp) {
            // Change B alone. Leave the tested drive's keys and both history slots untouched.
            uint8_t *p=exposed(pic[19],gb);
            end.picture=texture(live->dev,OW,OH,MTLPixelFormatRGBA8Unorm,p,4);
            free(p);
            struct maker branch=*live;
            branch.keys=[live->dev newBufferWithLength:live->keys.length options:MTLResourceStorageModePrivate];
            for (int j=0;j<2;++j)
                branch.held[j]=[live->dev newBufferWithLength:HELD*4 options:MTLResourceStorageModeShared];
            if (!branch.keys || !branch.held[0] || !branch.held[1]) return NO;
            extra=exit_replay(&branch,live,a,end);
            if (!extra) return NO;
        }
        uint8_t *base=ref?exit_replay(ref,live,a,end):NULL;
        if (ref && !base) { free(extra); return NO; }
        ok &= exit_score(s,extra?extra:q,base,pic[18],pic[19],mid,gain,gb);
        free(base); free(extra);
    }
    return ok;
}
// The ramp is linear in SDR codes between samples. Its midpoint is a useful
// reference, not an exact blend requirement for moving or newly revealed pixels.
static BOOL exposure_score(const uint8_t *q, const uint8_t *a, const uint8_t *b, const uint8_t *mid,
                           float ga, float gb, int *moving, int *found) {
    const float halfGain = (ga+gb)*0.5f;
    double total = 0, steady = 0, span = 0, edge = 0, road = 0;
    int fixed = 0, outside = 0, edges = 0, bright = 0, crushed = 0, ground = 0, alpha = 0;
    for (int y = 0; y < OH; ++y) for (int x = 0; x < OW; ++x) {
        const int i = 4*(y*OW+x), av = luma(a+i), bv = luma(b+i), mv = luma(mid+i);
        const int got = luma(q+i);
        const float want = mv*halfGain, error = fabsf(got-want);
        total += error; alpha += q[i+3] != 255;
        if (y >= 885 && x >= 480 && x < 1440) { road += error; ++ground; }
        // Only a surface that agrees at all three times has a screen-space
        // endpoint bound. A moving post can legitimately be darker than both.
        // Exclude thin markings and antialiased boundaries from the flat test.
        if (mv >= 80 && abs(av-mv) <= 2 && abs(bv-mv) <= 2 &&
            x >= 2 && x < OW-2 && y >= 2 && y < OH-2 &&
            abs(luma(mid+i-8)-mv) <= 3 && abs(luma(mid+i+8)-mv) <= 3 &&
            abs(luma(mid+i-8*OW)-mv) <= 3 && abs(luma(mid+i+8*OW)-mv) <= 3) {
            const float lo = fminf(av*ga,bv*gb), hi = fmaxf(av*ga,bv*gb);
            outside += got < lo-6 || got > hi+6;
            steady += error; span += hi-lo; ++fixed;
        }
        // Choose the dark side from the unexposed CPU midpoint so a blown-out
        // edge cannot remove itself from the measurement. Include both axes.
        if (mv > 55 || x < 4 || y < 4 || x >= OW-4 || y >= OH-4) continue;
        const int dx = 4*4, dy = dx*OW;
        if (luma(mid+i-dx) < mv+48 && luma(mid+i+dx) < mv+48 &&
            luma(mid+i-dy) < mv+48 && luma(mid+i+dy) < mv+48) continue;
        ++edges; edge += error;
        bright += got > mv*fmaxf(ga,gb) + 40;
        crushed += got <= 3 && mv*fminf(ga,gb) >= 12;
        const float miss = fminf(ga*av,gb*bv) - want;
        if (ga != gb && y < 860 && miss >= 24) {
            ++*moving;
            if (error < 0.5f*miss) ++*found;
        }
    }
    // Broad budgets in 8-bit levels. On stable surfaces a copied endpoint
    // misses by half the step. Require a clear improvement in either direction.
    const BOOL ok = fixed > OW*OH/10 && edges > 1000 && ground && !alpha &&
        total < 15.0*OW*OH && steady < 3.0*fixed + 0.25*span && outside*50 < fixed &&
        road < 25.0*ground && edge < 30.0*edges && bright*5 < edges && crushed*20 < edges;
    printf("  exposure %.2f -> %.2f  luma MAE %.2f  road %.2f  stable %.2f (%d/%d outside)  dark edge %.2f (%d bright, %d crushed of %d)  alpha errors %d  %s\n",
           ga,gb,total/(OW*OH),road/(ground?ground:1),steady/(fixed?fixed:1),outside,fixed,
           edge/(edges?edges:1),bright,crushed,edges,alpha,ok?"ok":"WRONG");
    return ok;
}
// fg_generate invalidates a disconnected road buffer by clearing its first
// word only. A reset also discards A's motion, but keeps both pictures and B's
// measured step. Compare stale data against a completely empty history.
static BOOL exposure_reset(struct maker *m, struct shot a, struct shot b, const void *warm, const uint8_t *newer) {
    float (*wrong)[2] = malloc(DW*DH*sizeof *wrong); assert(wrong);
    for (int i = 0; i < DW*DH; ++i) { wrong[i][0] = 48; wrong[i][1] = -24; }
    struct shot stale = a;
    stale.move = texture(m->dev,DW,DH,MTLPixelFormatRG32Float,wrong,sizeof *wrong);
    // With no valid B vectors the cut pass has zero depth votes, even for
    // matching geometry. A global brightness change must not override that.
    struct shot missing = b;
    for (int i = 0; i < DW*DH; ++i) { wrong[i][0] = (i/8)&1 ? NAN : -65504.0f; wrong[i][1] = 0; }
    missing.move = texture(m->dev,DW,DH,MTLPixelFormatRG32Float,wrong,sizeof *wrong);
    free(wrong);
    memcpy(m->held[m->now].contents,warm,HELD*4);
    uint8_t *fallback = make(m,a,missing,513);
    if (!fallback) return NO;
    const uint32_t *held = m->held[m->now].contents;
    BOOL ok = !memcmp(fallback,newer,OW*OH*4) && !held[1];
    printf("  exposure missing B motion, exact B and cleared age  %s\n",ok?"ok":"WRONG");
    free(fallback);
    for (int reset = 0; reset <= 1; ++reset) {
        const uint32_t flags = 513u | (reset ? 1024u : 0u);
        memset(m->held[m->now].contents,0,HELD*4);
        m->prior[m->now]=m->latest[m->now]=nil;
        uint8_t *clean = make(m,a,b,flags);
        if (!clean) return NO;
        uint32_t *old = m->held[m->now].contents;
        memcpy(old,warm,HELD*4); old[0] = 0;
        uint8_t *test = make(m,reset ? stale : a,b,flags);
        if (!test) { free(clean); return NO; }
        const uint32_t *now = m->held[m->now].contents;
        const double diff = off_by(clean,test,0,0,OW,OH,NULL);
        const BOOL same = (now[0]&1u) && !(now[0]&4u) && !now[1] && (!reset || !(now[0]&2u)) &&
                          diff < 0.01 && off_by(test,newer,0,0,OW,OH,NULL) > 5;
        printf("  exposure invalid history, reset %d  RGB delta %.5f  ground %u age %u  %s\n",reset,diff,now[0],now[1],same?"ok":"WRONG");
        ok &= same;
        free(clean); free(test);
    }
    return ok;
}
static BOOL exposure_cut(struct maker *m, struct shot a) {
    struct scene other = cut_scene; other.light = 0.5f;
    const struct shot b = take(m->dev,&other,0), c = take(m->dev,&other,STEP);
    uint8_t *newer = malloc(OW*OH*4); assert(newer);
    [b.picture getBytes:newer bytesPerRow:OW*4 fromRegion:MTLRegionMake2D(0,0,OW,OH) mipmapLevel:0];
    uint8_t *cut = make(m,a,b,513);
    const uint32_t *now = m->held[m->now].contents;
    const BOOL ok = cut && !memcmp(cut,newer,OW*OH*4) && !now[1] && (!now[0] || (now[0]&4u));
    free(cut); free(newer);
    if (!ok) { printf("  exposure cut did not show B exactly or retained history\n"); return NO; }
    uint8_t *after = make(m,b,c,513);
    if (!after) return NO;
    // Replay the same cut cold. The first post-cut pair may use B's new road.
    for (int j = 0; j < 2; ++j) memset(m->held[j].contents,0,HELD*4);
    m->prior[m->now]=m->latest[m->now]=nil;
    cut = make(m,a,b,513);
    uint8_t *cold = cut ? make(m,b,c,513) : NULL;
    const double diff = cold ? off_by(after,cold,0,0,OW,OH,NULL) : INFINITY;
    free(cut); free(after); free(cold);
    printf("  exposure cut exact B, post-cut RGB delta %.5f  %s\n",diff,diff < 0.01?"ok":"WRONG");
    return diff < 0.01;
}
// Branch from the warmed daylight drive. Reuse its pipelines and CPU truth,
// with separate history and scratch storage so the original scores stay independent.
static BOOL exposure_steps(const struct maker *day, struct shot a, uint8_t *const pic[], uint8_t *const want[],
                           float (*const depth[])[1], float (*const move[])[2],
                           const struct scene *s, struct maker *ref) {
    const uint32_t *warm = day->held[day->now].contents;
    if (!warm[0] || !warm[1]) { printf("  exposure missing warm road history\n"); return NO; }
    struct maker m = *day;
    m.keys = [m.dev newBufferWithLength:day->keys.length options:MTLResourceStorageModePrivate];
    for (int j = 0; j < 2; ++j)
        m.held[j] = [m.dev newBufferWithLength:HELD*4 options:MTLResourceStorageModeShared];
    if (!m.keys || !m.held[0] || !m.held[1]) return NO;
    int moving = 0, found = 0;
    float ga = 1;
    BOOL ok = YES;
    for (int j = 0; j < SCORES; ++j) @autoreleasepool {
        const int n = FRAMES-SCORES+j;
        const float gb = j < SCORES-2 ? 0.5f : 1.0f; // down, hold, up, hold
        uint8_t *p = exposed(pic[n],gb);
        struct shot b = { texture(m.dev,OW,OH,MTLPixelFormatRGBA8Unorm,p,4),
                          texture(m.dev,DW,DH,MTLPixelFormatR32Float,depth[n],4),
                          texture(m.dev,DW,DH,MTLPixelFormatRG32Float,move[n],8) };
        if (!j && !exposure_reset(&m,a,b,warm,p)) ok = NO;
        free(p);
        if (!j) {
            memcpy(m.held[m.now].contents,warm,HELD*4);
            m.prior[m.now]=day->prior[day->now];
            m.latest[m.now]=day->latest[day->now];
        }
        uint8_t *q = make(&m,a,b,513);
        if (!q) return NO;
        const uint32_t *now = m.held[m.now].contents;
        if (!(now[0]&1u) || (now[0]&4u) || !now[1]) {
            printf("  exposure-only change lost ground or triggered a cut at frame %d\n",n); ok = NO;
        }
        ok &= exposure_score(q,pic[n-1],pic[n],want[n-1],ga,gb,&moving,&found);
        if (n==19) ok &= (ga==0.5f && gb==ga && exit_pair(s,&m,ref,a,b,q,ga,pic,want[n-1]));
        free(q); a = b; ga = gb;
    }
    // These dark details are absent at the same pixel in BOTH real pictures.
    // Neither selecting one endpoint nor crossfading the screen can recover them.
    const BOOL tracked = moving >= 100 && 3*found >= moving;
    printf("  exposure moving dark edges with under half the better endpoint error: %d/%d  %s\n",
           found,moving,tracked?"ok":"WRONG");
    ok &= tracked;
    return exposure_cut(&m,a) && ok;
}
int main(void) { @autoreleasepool {
    // most: how far off it may be beside the car, behind it and along the light's edge; or 0: no farther than before, but for "more".
    // With both the first holds for either column: the remembered road once turned dark there, where the lamps' light covered it up.
    static const struct { const char *what; float most[3], more; } cases[] = {
        {"day", {0}, 0.3f}, {"out of the dark into light", {10,20,10}, 0}, {"the same, softer", {10,20,8}, 0}, {"a round pool of light", {6,14,12}, 0},
        {"out of the light into the dark", {4,4,9}, 0.3f}, {"half the road in the dark", {0}, 0.3f}, {"street lamps", {0}, 0.3f}, {"a crossing's bars", {0}, 0.3f},
        // (Bands as far apart as a step look the same in every frame: nobody could tell them from a light that stands still. Wrong before as well.)
        {"bands a step apart", {0}, 4}, {"flashes", {0}, 0.3f} };
    enum { CASES = sizeof cases/sizeof *cases };
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice(); id<MTLCommandQueue> queue = [dev newCommandQueue];
    // Compile the optional reference once, synchronously before any candidate dispatch.
    struct maker baseline={0}, *ref=NULL;
    if (NIGHT_REFERENCE) {
        const char *candidate=MVFG_SOURCE;
        MVFG_SOURCE=NIGHT_REFERENCE;
        const BOOL built=ready(&baseline,dev,queue,YES);
        MVFG_SOURCE=candidate;
        if (!built) return 1;
        ref=&baseline;
    }
    static const struct scene plain = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 0 };
    uint8_t *pic[FRAMES], *want[FRAMES]; float (*depth[FRAMES])[1], (*move[FRAMES])[2]; int bad = 0;
    for (int n = 0; n < FRAMES; ++n) {
        pic[n] = paint(&plain, n*STEP); want[n] = n >= FRAMES-1-SCORES && n < FRAMES-1 ? paint(&plain, (n+0.5f)*STEP) : NULL;
        depth[n] = malloc(DW*DH*4); move[n] = malloc(DW*DH*8); assert(depth[n] && move[n]); measure(&plain, n*STEP, depth[n], move[n]);
    }
    printf("%d x %d to %d x %d, mean levels off beside the car, behind it, along the light's edge: without and with the lamp's light\n", DW, DH, OW, OH);
    for (int l = 0; l < CASES; ++l) {
        double off[2][3] = {{0}};
        for (int on = 0; on < 2; ++on) @autoreleasepool {
            struct maker m = {0}; lamp = on ? 2 : 0; if (!ready(&m, dev, queue, YES)) return 1;
            struct shot prior = {0};
            for (int n = 0; n < FRAMES; ++n) @autoreleasepool {
                uint8_t *p = lit(pic[n], l, &plain, n*STEP);
                const struct shot now = { texture(dev, OW, OH, MTLPixelFormatRGBA8Unorm, p, 4), texture(dev, DW, DH, MTLPixelFormatR32Float, depth[n], 4), texture(dev, DW, DH, MTLPixelFormatRG32Float, move[n], 8) };
                free(p);
                if (n) {
                    uint8_t *q = make(&m, prior, now, 513); if (!q) return 1;
                    if (l==0 && on && n==19)
                        bad += !exit_pair(&plain,&m,ref,prior,now,q,1.0f,pic,want[n-1]);
                    if (want[n-1]) {
                        uint8_t *w = lit(want[n-1], l == 9 ? 0 : l, &plain, (n-0.5f)*STEP);
                        off[on][0] += (off_by(q, w, 480, 800, 720, 1075, NULL) + off_by(q, w, 1200, 800, 1440, 1075, NULL))/2/SCORES;
                        off[on][1] += off_by(q, w, 768, 885, 1152, 1075, NULL)/SCORES;
                        if (l > 0 && l < 6) off[on][2] += off_by(q, w, 300, 700, 1620, 1075, ^BOOL(int x, int y) {
                            return fabsf(on_screen(l,x+8.5f,y+0.5f)-on_screen(l,x-7.5f,y+0.5f)) > 0.2f || fabsf(on_screen(l,x+0.5f,y+8.5f)-on_screen(l,x+0.5f,y-7.5f)) > 0.2f; })/SCORES;
                        free(w);
                    }
                    free(q);
                }
                if (l == 0 && on && n == FRAMES-1-SCORES)
                    bad += !exposure_steps(&m,now,pic,want,depth,move,&plain,ref);
                prior = now;
            }
        }
        BOOL ok = YES;
        for (int i = 0; i < 3; ++i) {
            const float most = cases[l].most[0] > 0 ? cases[l].most[i] : 1e9f, more = cases[l].more;
            ok &= off[1][i] <= most && (more <= 0 || (off[0][i] <= most && off[1][i] <= off[0][i] + more));
        }
        printf("  %-32s %5.1f %5.1f %5.1f   %5.1f %5.1f %5.1f   %s\n", cases[l].what, off[0][0], off[0][1], off[0][2], off[1][0], off[1][1], off[1][2], ok ? "ok" : "WRONG");
        bad += !ok;
    }
    return bad != 0;
} }
OBJC
}
drive_ 's/^//' > "$tmp/night-15.m"
drive_ 's/DW = 1280, DH = 720/DW = 960, DH = 540/' > "$tmp/night-20.m"
grep -q 'DW = 960, DH = 540' "$tmp/night-20.m"
for n in 15 20; do
    xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/night-$n.m" -o "$tmp/night-$n"
done
# Each drive keeps full-resolution CPU references and GPU history. Run the
# render sizes separately while still reporting both sets of results.
ok=0
for n in 15 20; do
    "$tmp/night-$n" || ok=1
done
[ "$ok" = 0 ] || exit 1
echo 'FG night checks passed'
