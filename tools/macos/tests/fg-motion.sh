#!/bin/sh
# Run the embedded SDR resolve on synthetic textures. Requires macOS with Metal.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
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
    cat <<'OBJC'
enum { R = 80, W = 2 * R };
static id<MTLTexture> texture(id<MTLDevice> dev, int w, int h, MTLPixelFormat format,
                              const void *data, int bytes) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
        width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = data ? MTLTextureUsageShaderRead : MTLTextureUsageShaderWrite;
    id<MTLTexture> t = [dev newTextureWithDescriptor:d];
    assert(t);
    if (data) [t replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:data bytesPerRow:w*bytes];
    return t;
}
static id<MTLTexture> field(id<MTLDevice> dev, int w, int h, float x, float y, float z) {
    float (*data)[4] = calloc(w*h, sizeof *data);
    assert(data);
    for (int i = 0; i < w*h; ++i) {
        data[i][0] = x; data[i][1] = y; data[i][2] = z; data[i][3] = 1;
    }
    id<MTLTexture> t = texture(dev, w, h, MTLPixelFormatRGBA32Float, data, sizeof *data);
    free(data);
    return t;
}
// A camera that turns by 12 degrees and goes 0.4 m ahead between two frames, among points 2 to 60 m away of which one in
// nine moves by itself: mvfg_steps must find the step, and its half.
enum { CW = 320, CH = 180 };
struct cam { float m[12]; };
static void carry(const struct cam *c, float x, float y, float iz, float out[3]) {
    for (int i = 0; i < 3; ++i) out[i] = c->m[4*i]*x + c->m[4*i+1]*y + c->m[4*i+2] + c->m[4*i+3]*iz;
}
static BOOL camera_step(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLLibrary> lib) {
    const float lens = 1.2f, turn = 12.0f * (float)M_PI / 180.0f, ahead = 0.4f; // half a width = lens of the distance
    // (x, y, 1, 1/z) of B in half widths to (x, y, 1) z'/z of A.
    const float C = cosf(turn), S = sinf(turn);
    const struct cam step = {{ C,0,S*lens,0,  0,1,0,0,  -S/lens,0,C,ahead }};
    float (*depth)[4] = calloc(CW*CH, sizeof *depth), (*move)[4] = calloc(CW*CH, sizeof *move);
    assert(depth && move);
    const float nearp = 0.1f, farp = 10000.0f;
    for (int i = 0; i < CW*CH; ++i) {
        const float px = i%CW + 0.5f, py = i/CW + 0.5f, x = (px-0.5f*CW)/(0.5f*CW), y = (py-0.5f*CH)/(0.5f*CW);
        const float z = 2.0f + 58.0f * (float)((i*7919u) % 1000u) / 1000.0f;
        float to[3]; carry(&step, x, y, 1.0f/z, to);
        depth[i][0] = nearp * (farp - z) / (z * (farp - nearp)); // 1 at the near plane, 0 at the far one
        move[i][0] = to[0]/to[2]*(0.5f*CW) + 0.5f*CW - px;
        move[i][1] = to[1]/to[2]*(0.5f*CW) + 0.5f*CH - py;
        if ((i/8 + i/CW/8*5) % 9 == 0) { move[i][0] += 25; move[i][1] -= 9; }
    }
    id<MTLTexture> d = texture(dev,CW,CH,MTLPixelFormatRGBA32Float,depth,16), m = texture(dev,CW,CH,MTLPixelFormatRGBA32Float,move,16);
    free(depth); free(move);
    NSError *err = nil;
    id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"mvfg_steps"] error:&err];
    if (!pipe) { NSLog(@"%@", err); return NO; }
    struct fg_k k = { .rsz={CW,CH}, .rsz_a={CW,CH}, .osz={2*CW,2*CH}, .vscale={1,1}, .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=nearp, .farp=farp };
    const int at = 4*CW*CH + 4;
    id<MTLBuffer> keys = [dev newBufferWithLength:(at+64)*sizeof(uint32_t) options:MTLResourceStorageModeShared];
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
    [c setComputePipelineState:pipe];
    [c setBytes:&k length:sizeof k atIndex:0];
    [c setBuffer:keys offset:0 atIndex:1];
    [c setTexture:d atIndex:2]; [c setTexture:m atIndex:3]; [c setTexture:d atIndex:4]; [c setTexture:m atIndex:5];
    [c dispatchThreadgroups:MTLSizeMake(2,1,1) threadsPerThreadgroup:MTLSizeMake(16,16,1)]; // (one group for each of the two steps)
    [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return NO; }
    const uint32_t *w = (const uint32_t *)keys.contents + at;
    const struct cam *found = (const void *)w, *half = (const void *)(w + 40);
    const float seen = ((const float *)w)[37];
    if (w[36] != 2 || w[38] != 1 || fabsf(seen - turn) > 0.002f) { NSLog(@"camera step: good %u and %u, turn %g instead of %g", w[36], w[38], seen, turn); return NO; }
    for (int i = 0; i < 200; ++i) {
        const float x = -0.95f + 0.1f*(i%20), y = -0.5f + 0.1f*(i/20), iz = 1.0f/(2.0f + 6.0f*(i%10));
        float a[3], b[3], h[3], t[3];
        carry(&step, x, y, iz, a); carry(found, x, y, iz, b); carry(half, x, y, iz, h);
        carry(half, h[0]/h[2], h[1]/h[2], iz/h[2], t); // half the step, twice
        const float off = hypotf(a[0]/a[2]-b[0]/b[2], a[1]/a[2]-b[1]/b[2])*0.5f*CW, twice = hypotf(a[0]/a[2]-t[0]/t[2], a[1]/a[2]-t[1]/t[2])*0.5f*CW;
        if (off > 0.1f || twice > 0.2f) { NSLog(@"camera step: off by %g texels, its half twice by %g, at %g %g %g m", off, twice, x, y, 1/iz); return NO; }
    }
    return YES;
}
int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [dev newCommandQueue];
        assert(queue);
        // The passes as they were, and with the camera's step and the HUD's own plane.
        for (int camera = 0; camera <= 1; ++camera) {
        MTLCompileOptions *opts = [MTLCompileOptions new];
        opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT), @"CAMERA_FG": @(camera), @"PLANE_FG": @(camera)};
        NSError *err = nil;
        id<MTLLibrary> lib = [dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE]
                                            options:opts error:&err];
        if (!lib) { NSLog(@"%@", err); return 1; }
        id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:
            [lib newFunctionWithName:@"mvfg_resolve_sdr"] error:&err];
        if (!pipe) { NSLog(@"%@", err); return 1; }
        for (int vertical = 0; vertical <= 1; ++vertical)
        for (int doubled = 0; doubled <= 1; ++doubled) {
            int aw = doubled && !vertical ? W : R, ah = doubled && vertical ? W : R;
            int x = vertical ? 40 : 80, y = vertical ? 80 : 40;
            int dx = vertical ? 0 : 8, dy = vertical ? 8 : 0;
            // Same 16 output pixels of motion on both grids. Only A's width or height changes.
            struct fg_k k = { .rsz={R,R}, .rsz_a={aw,ah}, .osz={W,W}, .vscale={1,1},
                .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=0.1f, .farp=100 };
            uint32_t a[W*W], b[W*W];
            for (int i = 0; i < W*W; ++i) { a[i] = 0xff000000u; b[i] = 0xff00ff00u; }
            a[(y+dy)*W+x+dx] = 0xffffffffu; // white only at the correct half-step
            id<MTLTexture> out = texture(dev,W,W,MTLPixelFormatRGBA8Unorm,NULL,4);
            id<MTLTexture> inputs[] = {
                texture(dev,W,W,MTLPixelFormatRGBA8Unorm,a,4), texture(dev,W,W,MTLPixelFormatRGBA8Unorm,b,4),
                field(dev,R,R,0.5f,0,0), field(dev,R,R,dx,dy,0),
                field(dev,aw,ah,0.5f,0,0), field(dev,aw,ah,dx*aw/R,dy*ah/R,0)
            };
            id<MTLTexture> level = field(dev,R,R,dx,dy,0.5f);
            id<MTLBuffer> keys = [dev newBufferWithLength:(4*R*R+4+64)*sizeof(uint32_t) options:MTLResourceStorageModeShared];
            assert(keys);
            uint32_t *words = keys.contents;
            for (int hole = 0; hole <= 1; ++hole)
            for (int cut = 0; cut <= 1; ++cut) {
                for (int i = 0; i < R*R; ++i) words[i] = !hole;
                // Inject counts at and just below the strict cut boundary.
                words[2*R*R] = words[2*R*R+1] = 100;
                words[2*R*R+2] = FG_CUT_PCT - cut;
                id<MTLCommandBuffer> cb = [queue commandBuffer];
                id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
                [c setComputePipelineState:pipe];
                [c setBytes:&k length:sizeof k atIndex:0]; { const uint32_t from = 0; [c setBytes:&from length:4 atIndex:4]; }
                [c setBuffer:keys offset:0 atIndex:1];
                for (int i = 0; i < 6; ++i) [c setTexture:inputs[i] atIndex:i];
                [c setTexture:level atIndex:7]; [c setTexture:out atIndex:8];
                [c dispatchThreadgroups:MTLSizeMake(W/8,W/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
                [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
                if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return 1; }
                uint8_t p[4];
                [out getBytes:p bytesPerRow:4 fromRegion:MTLRegionMake2D(x,y,1,1) mipmapLevel:0];
                // Cut copies green B. A hole takes white A. Otherwise both have equal weight.
                int expected = cut ? 0 : hole ? 255 : 128;
                int tolerance = cut ? 0 : 1;
                if (abs(p[0]-expected) > tolerance || p[1] != 255 ||
                    abs(p[2]-expected) > tolerance || p[3] != 255) {
                    NSLog(@"A %dx%d vertical %d hole %d cut %d camera %d got %d %d %d %d",
                        aw,ah,vertical,hole,cut,camera,p[0],p[1],p[2],p[3]);
                    return 1;
                }
            }
        }
        if (camera && !camera_step(dev, queue, lib)) return 1;
        }
    }
    return 0;
}
OBJC
} | xcrun clang -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/fg-motion"
"$tmp/fg-motion"
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdlib.h>
OBJC
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src"
    sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$0"
    cat <<'OBJC'
// A drive drawn by the CPU, every frame and the one half way between two of them exactly known: a road with paint and
// joints under the camera's own car and its shadow (which stand still on the screen), a wall with thin lines, posts that
// sweep out of the picture. All passes run as fg_generate records them, pair after pair, 2.6 m a step: 130 km/h at 14 frames.
enum { DW = 1280, DH = 720, OW = 1920, OH = 1080, KEYW = 4*DW*DH + 4 + 64, ROADW = 32*18*8 + OW*(OH - OH/2)/4, HELD = 1024 + 768*480 + 240*81*7 };
#define LENS 0.7f   // half the picture's width at one metre
#define DOWN 0.0875f // how far it looks down (a tangent)
#define STEP 2.6f
struct scene { float road[3], from, light, high, left, right; int text; float bridge; }; // high: the camera over the road; left, right: the walls beside it; bridge: where its shadow, four metres of it, begins
static uint32_t mixed(uint32_t h) { h ^= h >> 15; h *= 0x2c1b3c6du; h ^= h >> 12; h *= 0x297a2d39u; return h ^ (h >> 15); }
static float grain(float x, float z) { // smooth noise, 8 cm wide
    x *= 12; z *= 5;
    const int ix = (int)floorf(x), iz = (int)floorf(z); const float fx = x-ix, fz = z-iz; float v[4];
    for (int i = 0; i < 4; ++i) v[i] = (float)(mixed((uint32_t)(ix+(i&1))*73856093u ^ (uint32_t)(iz+(i>>1))*19349663u) & 1023u)/1023.0f;
    return (v[0]*(1-fx)+v[1]*fx)*(1-fz) + (v[2]*(1-fx)+v[3]*fx)*fz;
}
// The camera's own car, wider towards the bumper; (x, y) in half widths of the picture.
static BOOL own_car(float x, float y) { return y > -0.045f && y < 0.345f && fabsf(x) < fminf(0.11f + (y + 0.045f)*0.6f, 0.225f); }
// The ray through (x, y): right, down, ahead, one metre deep.
static void ray(float x, float y, float d[3]) { d[0] = x*LENS; d[1] = y*LENS + DOWN; d[2] = 1 - y*LENS*DOWN; }
// What it meets when the camera stands at `at`: colour, depth; 1 where it is the own car.
static int look(const struct scene *s, float at, float x, float y, float c[3], float *z) {
    if (own_car(x, y)) {
        const float w = y > 0.30f ? 0.75f : 0.30f + 0.12f*sinf(60*x)*sinf(50*y);
        c[0] = 0.35f*w; c[1] = 0.5f*w; c[2] = 0.7f*w; *z = y > 0.1f ? 5.2f : 7.5f; return 1;
    }
    float best = 1e9f, d[3]; ray(x, y, d);
    c[0] = 0.45f; c[1] = 0.55f; c[2] = 0.75f; // sky
    if (d[1] > 1e-3f) { // the road
        const float t = s->high/d[1], X = d[0]*t, Z = d[2]*t, W = Z + at + s->from;
        if (Z < 300) {
            best = t;
            const float g = Z < 60 ? 0.85f + 0.3f*grain(X, W) : 1.0f;
            for (int i = 0; i < 3; ++i) c[i] = s->road[i]*g;
            if (fabsf(X - 0.75f) < 0.07f) { c[0] = 0.85f; c[1] = 0.6f; c[2] = 0.1f; }           // a solid line under the car's right half
            if (fabsf(X + 0.55f) < 0.07f && fmodf(W, 6) < 3) c[0] = c[1] = c[2] = 0.9f;         // dashes under its left
            if (fmodf(W, 7.3f) < 0.4f) for (int i = 0; i < 3; ++i) c[i] *= 0.45f;                   // dark bands across
            const float in_ = fminf(1.25f - fabsf(X), fminf(Z - 5.0f, 9.5f - Z)), dark = in_ > 0 ? fminf(in_/0.15f, 1) : 0; // its shadow
            const float under = s->bridge > 0 ? fmaxf(fminf(fminf(W - s->bridge, s->bridge + 4 - W)/0.15f, 1), 0) : 0; // (one shadow in another is not darker)
            for (int i = 0; i < 3; ++i) c[i] *= 1 - 0.65f*fmaxf(dark, under);
        }
    }
    if (d[0] < 0 || s->right > 0) { // a wall to the left, or on both sides, thin lines along it
        const float t = d[0] < 0 ? -s->left/d[0] : s->right/fmaxf(d[0], 1e-6f), Y = d[1]*t;
        if (t < best && Y > -3 && Y < s->high) {
            best = t; const BOOL line = fabsf(fmodf(Y + 10, 0.8f) - 0.4f) < 0.02f;
            for (int i = 0; i < 3; ++i) c[i] = line ? 0.1f : 0.62f - 0.06f*i;
        }
    }
    for (int side = -1; side <= 1; side += 2) // posts on both sides, one every 8 m
        for (int n = 0; n < 6; ++n) {
            const float t = (8.0f*n + 8.0f - fmodf(at + s->from + (side > 0 ? 4 : 0), 8.0f))/d[2], X = d[0]*t, Y = d[1]*t;
            if (t > 0.3f && t < best && fabsf(X - side*2.6f) < 0.22f && Y > -4 && Y < s->high) { best = t; c[0] = 0.16f; c[1] = 0.13f; c[2] = 0.11f; }
        }
    *z = best; return 0;
}
static BOOL letters(int x, int y) { return x >= 700 && x < 1220 && y >= 930 && y < 990 && (x/10 + y/12*3) % 4 < 2; } // text over the road
static uint8_t *paint(const struct scene *s, float at) {
    uint8_t *p = malloc(OW*OH*4); assert(p);
    dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^(size_t py) {
        for (int px = 0; px < OW; ++px) {
            float sum[3] = {0}, c[3], z;
            for (int i = 0; i < 9; ++i) {
                look(s, at, (px + (i%3+0.5f)/3 - 0.5f*OW)/(0.5f*OW), ((float)py + (i/3+0.5f)/3 - 0.5f*OH)/(0.5f*OW), c, &z);
                for (int j = 0; j < 3; ++j) sum[j] += c[j]/9;
            }
            for (int j = 0; j < 3; ++j) p[(py*OW+px)*4+j] = (uint8_t)(255*fminf(sum[j]*s->light, 1) + 0.5f);
            if (s->text && letters(px, (int)py)) memset(p + (py*OW+px)*4, 250, 3);
            p[(py*OW+px)*4+3] = 255;
        }
    });
    return p;
}
static const float NEARP = 0.1f, FARP = 10000.0f;
static void measure(const struct scene *s, float at, float (*depth)[1], float (*move)[2]) {
    dispatch_apply(DH, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^(size_t py) {
        for (int px = 0; px < DW; ++px) {
            const float x = (px + 0.5f - 0.5f*DW)/(0.5f*DW), y = ((float)py + 0.5f - 0.5f*DH)/(0.5f*DW); float c[3], z, d[3];
            const int own = look(s, at, x, y, c, &z), i = (int)py*DW + px;
            z = fminf(z, FARP*0.9f);
            depth[i][0] = NEARP*(FARP - z)/(z*(FARP - NEARP));
            // Into the frame before: the camera stood one step back (ray's three axes are not of length one: back through them).
            ray(x, y, d);
            const float Y = d[1]*z, Z = d[2]*z + STEP, n = 1 + DOWN*DOWN, w = (Z + DOWN*Y)/n, v = (Y - DOWN*Z)/n;
            move[i][0] = own ? 0 : (d[0]*z/(w*LENS) - x)*0.5f*DW; move[i][1] = own ? 0 : (v/(w*LENS) - y)*0.5f*DW;
        }
    });
}
struct shot { id<MTLTexture> picture, depth, move; };
static struct shot take(id<MTLDevice> dev, const struct scene *s, float at) {
    struct shot o; float (*d)[1] = malloc(DW*DH*sizeof *d), (*m)[2] = malloc(DW*DH*sizeof *m); assert(d && m);
    uint8_t *p = paint(s, at); measure(s, at, d, m);
    o.picture = texture(dev, OW, OH, MTLPixelFormatRGBA8Unorm, p, 4); o.depth = texture(dev, DW, DH, MTLPixelFormatR32Float, d, 4); o.move = texture(dev, DW, DH, MTLPixelFormatRG32Float, m, 8);
    free(p); free(d); free(m); return o;
}
struct maker { id<MTLDevice> dev; id<MTLCommandQueue> queue; id<MTLLibrary> lib; id<MTLBuffer> keys, held[2]; int now; BOOL road; __strong id<MTLComputePipelineState> pipe[22]; };
static BOOL ready(struct maker *m, id<MTLDevice> dev, id<MTLCommandQueue> queue, BOOL road) {
    static NSString *names[22] = { @"mvfg_prep", @"mvfg_keys", @"mvfg_scatter", @"mvfg_tiled", @"mvfg_resolve_sdr", @"mvfg_resolve", @"mvfg_cut", @"mvfg_steps", @"mvfg_keys_a", @"mvfg_scatter_a",
        @"mvfg_light_sdr", @"mvfg_light", @"mvfg_slope", @"mvfg_slope_fill", @"mvfg_ground", @"mvfg_lit", @"mvfg_tones", @"mvfg_calm", @"mvfg_memory", @"mvfg_road", @"mvfg_long", @"mvfg_edges" };
    NSError *err = nil; MTLCompileOptions *opts = [MTLCompileOptions new];
    opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT), @"CUT_LOG_FG": @0, @"RIM_FG": @1, @"EDGE_FG": @1, @"CAMERA_FG": @1, @"PLANE_FG": @1, @"LIGHT_FG": @1,
                                @"SLOPE_FG": @(road), @"ROAD_FG": @(road), @"LEFT_FG": @(road), @"HALO_FG": @(road), @"DETAIL_FG": @(road), @"SHADE_FG": @(road)};
    m->dev = dev; m->queue = queue; m->road = road; m->now = 0; m->lib = [dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE] options:opts error:&err];
    if (!m->lib) { NSLog(@"%@", err); return NO; }
    if (!road && [m->lib newFunctionWithName:@"mvfg_road"]) { NSLog(@"the source turns its own switches on: VICTORY_FRAMEGEN_ROAD=0 would not be the generator without them"); return NO; }
    for (int i = 0; i < (road ? 22 : 12); ++i) if (!(m->pipe[i] = [dev newComputePipelineStateWithFunction:[m->lib newFunctionWithName:names[i]] error:&err])) { NSLog(@"%@: %@", names[i], err); return NO; }
    m->keys = [dev newBufferWithLength:(KEYW + ROADW + 160*90*8)*4 options:MTLResourceStorageModePrivate];
    for (int i = 0; i < 2; ++i) { m->held[i] = [dev newBufferWithLength:HELD*4 options:MTLResourceStorageModeShared]; memset(m->held[i].contents, 0, 4); }
    return m->keys && m->held[0] && m->held[1];
}
static uint8_t *make(struct maker *m, struct shot a, struct shot b, uint32_t flags) {
    // (4: the picture in three parts, by rows of groups, as the bridge makes it.)
    static const int ROAD[13][3] = { {7,0,-1}, {1,6,21}, {14,2,8}, {3,12,9}, {13,-1,-1}, {15,4,-1}, {16,4,-1}, {17,-1,-1}, {18,-1,-1}, {19,-1,-1}, {20,-1,-1}, {10,-1,-1}, {4,-1,-1} };
    static const int PART[13][2] = { [5] = {0,30}, [6] = {30,37}, [12] = {67,68} };
    static const int PLAIN[10][3] = { {0,-1,-1}, {6,-1,-1}, {7,-1,-1}, {1,-1,-1}, {2,-1,-1}, {8,-1,-1}, {9,-1,-1}, {3,-1,-1}, {4,-1,-1}, {10,-1,-1} };
    static const int GROUPS[22][3] = { {160,90,8}, {160,90,8}, {160,90,8}, {20,12,16}, {240,135,8}, {240,135,8}, {20,12,8}, {2,1,16}, {160,90,8}, {160,90,8}, {240,68,8}, {240,68,8},
                                       {32,18,8}, {1,1,16}, {1,1,16}, {30,11,8}, {1,1,16}, {30,11,8}, {96,60,8}, {240,68,8}, {240,68,8}, {160,90,8} };
    struct fg_k k = { .rsz={DW,DH}, .rsz_a={DW,DH}, .osz={OW,OH}, .vscale={1,1}, .vscale_a={1,1}, .t=0.5f, .flags=flags, .nearp=NEARP, .farp=FARP };
    id<MTLTexture> (^scratch)(int, int, MTLPixelFormat) = ^(int w, int h, MTLPixelFormat f) {
        MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
        d.storageMode = MTLStorageModeShared; d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite; return [m->dev newTextureWithDescriptor:d]; };
    id<MTLTexture> out = scratch(OW, OH, MTLPixelFormatRGBA8Unorm);
    id<MTLCommandBuffer> cb = [m->queue commandBuffer];
    id<MTLComputeCommandEncoder> c = [cb computeCommandEncoderWithDispatchType:m->road ? MTLDispatchTypeConcurrent : MTLDispatchTypeSerial];
    [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:m->keys offset:0 atIndex:1]; [c setBuffer:m->held[m->now] offset:0 atIndex:2]; m->now ^= 1; [c setBuffer:m->held[m->now] offset:0 atIndex:3];
    id<MTLTexture> bound[9] = { a.picture, b.picture, b.depth, b.move, a.depth, a.move, scratch(DW, DH, MTLPixelFormatRGBA16Float), scratch(DW, DH, MTLPixelFormatRGBA16Float), out };
    for (int i = 0; i < 9; ++i) [c setTexture:bound[i] atIndex:i];
    for (int s = 0; s < (m->road ? 13 : 10); ++s) {
        if (s) [c memoryBarrierWithScope:MTLBarrierScopeTextures | MTLBarrierScopeBuffers];
        for (int i = 0; i < 3; ++i) {
            int pass = (m->road ? ROAD : PLAIN)[s][i];
            if (pass < 0 || (pass == 10 && !(flags & 512))) continue;
            int rows = GROUPS[pass][1];
            if (pass == 4) {
                const uint32_t from = m->road ? PART[s][0]*8 : 0; [c setBytes:&from length:4 atIndex:4];
                if (m->road) rows = PART[s][1];
                if (flags != 513) pass = 5;
            }
            [c setComputePipelineState:m->pipe[pass]];
            [c dispatchThreadgroups:MTLSizeMake(GROUPS[pass][0],rows,1) threadsPerThreadgroup:pass == 21 ? MTLSizeMake(32,1,1) : MTLSizeMake(GROUPS[pass][2],GROUPS[pass][2],1)];
        }
    }
    [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return NULL; }
    uint8_t *p = malloc(OW*OH*4); assert(p);
    [out getBytes:p bytesPerRow:OW*4 fromRegion:MTLRegionMake2D(0,0,OW,OH) mipmapLevel:0];
    return p;
}
// Mean difference to the picture that belongs there, in a box, only where `which` says.
static double off_by(const uint8_t *p, const uint8_t *want, int x0, int y0, int x1, int y1, BOOL (^which)(int, int)) {
    double sum = 0; long n = 0;
    for (int y = y0; y < y1; ++y) for (int x = x0; x < x1; ++x) {
        if (which && !which(x, y)) continue;
        for (int j = 0; j < 3; ++j) sum += abs(p[(y*OW+x)*4+j] - want[(y*OW+x)*4+j]);
        n += 3;
    }
    return n ? sum/n : 0;
}
static BOOL post_at(const struct scene *s, float at, int x, int y) { // a post closer than 6 m
    float c[3], z; const int own = look(s, at, (x + 0.5f - 0.5f*OW)/(0.5f*OW), (y + 0.5f - 0.5f*OH)/(0.5f*OW), c, &z);
    return !own && z < 6 && c[0] == 0.16f;
}
static BOOL drive(id<MTLDevice> dev, id<MTLCommandQueue> queue) {
    static const struct scene plain = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 0 }, text = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 1 },
                              other = { {0.16f, 0.17f, 0.20f}, 731, 0.8f, 0.9f, 2.9f, 2.9f, 0 }, bridge = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 0, 100 + 15.5f*STEP + 4 };
    enum { PAIRS = 22, SCORED = 5 }; // (a band, a dash and a post come by in one of five)
    double strip[2] = {0}, under[2] = {0}, side[2] = {0}, post[2] = {0}, open_[2] = {0}, words[2] = {0}; BOOL ok = YES;
    struct maker m[2] = {{0}}, fresh[2] = {{0}}, still[2] = {{0}}, below[2] = {{0}};
    for (int road = 0; road <= 1; ++road) if (!ready(&m[road], dev, queue, road) || !ready(&fresh[road], dev, queue, road) || !ready(&still[road], dev, queue, road) || !ready(&below[road], dev, queue, road)) return NO;
    struct shot a = take(dev, &plain, 0);
    for (int n = 0; n < PAIRS; ++n) @autoreleasepool {
        struct shot b = take(dev, &plain, (n+1)*STEP);
        const float at = (n+0.5f)*STEP; const BOOL scored = n >= PAIRS - SCORED; uint8_t *want = scored ? paint(&plain, at) : NULL;
        for (int road = 0; road <= 1; ++road) {
            uint8_t *p = make(&m[road], a, b, 513); if (!p) return NO;
            if (scored) {
                strip[road] += off_by(p, want, 768, 885, 1152, 1075, NULL)/SCORED; // behind the bumper: paint and bands
                side[road] += (off_by(p, want, 480, 885, 720, 1075, NULL) + off_by(p, want, 1200, 885, 1440, 1075, NULL))/2/SCORED; // beside it: the bands go on there
                post[road] += off_by(p, want, 0, 0, OW, 860, ^BOOL(int x, int y) { return post_at(&plain, at, x, y); })/SCORED; // the posts nearest to the camera
                open_[road] += off_by(p, want, 0, 0, OW/2, 860, ^BOOL(int x, int y) { // the wall and its thin lines, where one of them stood in either frame
                    return !post_at(&plain, at, x, y) && (post_at(&plain, at - 0.5f*STEP, x, y) || post_at(&plain, at + 0.5f*STEP, x, y)); })/SCORED;
                if (getenv("DRIVE_OUT")) { char f[200]; snprintf(f, sizeof f, "%s/%02d.%d.rgba", getenv("DRIVE_OUT"), n, road); FILE *o = fopen(f, "wb"); fwrite(p, 4, OW*OH, o); fclose(o);
                    snprintf(f, sizeof f, "%s/%02d.want.rgba", getenv("DRIVE_OUT"), n); o = fopen(f, "wb"); fwrite(want, 4, OW*OH, o); fclose(o); }
            }
            free(p);
        }
        free(want); a = b;
    }
    // The shadow of a bridge runs across the strip behind the bumper: in three pictures of the last four.
    a = take(dev, &bridge, 0);
    for (int n = 0; n < 18; ++n) @autoreleasepool {
        struct shot b = take(dev, &bridge, (n+1)*STEP);
        uint8_t *want = n >= 14 ? paint(&bridge, (n+0.5f)*STEP) : NULL;
        for (int road = 0; road <= 1; ++road) {
            uint8_t *p = make(&below[road], a, b, 513); if (!p) return NO;
            if (want) under[road] += off_by(p, want, 700, 885, 1220, 1075, NULL)/4;
            if (want && getenv("DRIVE_OUT")) { char f[200]; snprintf(f, sizeof f, "%s/b%02d.%d.rgba", getenv("DRIVE_OUT"), n, road); FILE *o = fopen(f, "wb"); fwrite(p, 4, OW*OH, o); fclose(o);
                snprintf(f, sizeof f, "%s/b%02d.want.rgba", getenv("DRIVE_OUT"), n); o = fopen(f, "wb"); fwrite(want, 4, OW*OH, o); fclose(o); }
            free(p);
        }
        free(want); a = b;
    }
    // A cut the title does not name: the newer frame is shown, and nothing of the road before it comes after.
    struct shot b = take(dev, &other, 0), c = take(dev, &other, STEP), e = take(dev, &text, 0), f = take(dev, &text, STEP);
    uint8_t *newer = paint(&other, 0), *want = paint(&text, 0.5f*STEP);
    for (int road = 0; road <= 1; ++road) {
        uint8_t *at_cut = make(&m[road], a, b, 513), *after = make(&m[road], b, c, 513), *first = make(&fresh[road], e, b, 513), *alone = make(&fresh[road], b, c, 513);
        if (!at_cut || !after || !first || !alone) return NO;
        if (off_by(at_cut, newer, 0, 0, OW, OH, NULL) != 0) { NSLog(@"road %d: at a cut something else than the newer frame is shown", road); ok = NO; }
        if (memcmp(after, alone, OW*OH*4)) { NSLog(@"road %d: something from before a cut is left after it", road); ok = NO; }
        free(at_cut); free(after); free(first); free(alone);
        // Text in the picture itself (no plane of its own) stands still while the road runs under it.
        uint8_t *q = make(&still[road], e, f, 1); if (!q) return NO;
        words[road] = off_by(q, want, 700, 930, 1220, 990, ^BOOL(int x, int y) { return letters(x, y); });
        free(q);
    }
    free(newer); free(want);
    NSLog(@"drive, mean levels off without the road's memory and with it: behind the bumper %.1f, %.1f; with the shadow of a bridge across it %.1f, %.1f; beside it %.1f, %.1f; near posts %.1f, %.1f; the wall they uncover %.1f, %.1f; text %.1f, %.1f",
          strip[0], strip[1], under[0], under[1], side[0], side[1], post[0], post[1], open_[0], open_[1], words[0], words[1]);
    if (!(strip[0] > 12 && strip[1] < 11 && side[0] > 5.8 && side[1] < 5.3)) { NSLog(@"the road the car hides is not better with its memory than without"); ok = NO; }
    if (!(under[0] > 9.5 && under[1] < 7)) { NSLog(@"a shadow across the road stops at the edge of the strip behind the car"); ok = NO; }
    if (!(post[0] > 9 && post[1] < 8 && open_[1] < 1 && words[1] < 0.5)) { NSLog(@"posts, what they uncover or text are off"); ok = NO; }
    return ok;
}
int main(void) {
    @autoreleasepool { id<MTLDevice> dev = MTLCreateSystemDefaultDevice(); return dev && drive(dev, [dev newCommandQueue]) ? 0 : 1; }
}
OBJC
} | xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/fg-drive"
"$tmp/fg-drive"
echo 'FG motion checks passed'
