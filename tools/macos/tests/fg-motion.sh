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
// nine moves by itself: mvfg_steps must find the step, and its half. The same with half of the picture hidden by what goes
// along with the camera, as seen from a driver's seat: the cabin says that nothing moved, and is not to be believed.
enum { CW = 320, CH = 180 };
struct cam { float m[12]; };
static void carry(const struct cam *c, float x, float y, float iz, float out[3]) {
    for (int i = 0; i < 3; ++i) out[i] = c->m[4*i]*x + c->m[4*i+1]*y + c->m[4*i+2] + c->m[4*i+3]*iz;
}
static BOOL camera_step(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLLibrary> lib, BOOL reset_a, float cabin) {
    // cabin: 0, or how far the camera goes ahead with a dashboard and two pillars half a metre to 1.1 m away around it.
    const float lens = 1.2f, turn = (cabin > 0 ? 1.0f : 12.0f) * (float)M_PI / 180.0f, ahead = cabin > 0 ? cabin : 0.4f; // half a width = lens of the distance
    // (x, y, 1, 1/z) of B in half widths to (x, y, 1) z'/z of A.
    const float C = cosf(turn), S = sinf(turn);
    const struct cam step = {{ C,0,S*lens,0,  0,1,0,0,  -S/lens,0,C,ahead }};
    float (*depth)[4] = calloc(CW*CH, sizeof *depth), (*move)[4] = calloc(CW*CH, sizeof *move);
    assert(depth && move);
    const float nearp = 0.1f, farp = 10000.0f;
    for (int i = 0; i < CW*CH; ++i) {
        const float px = i%CW + 0.5f, py = i/CW + 0.5f, x = (px-0.5f*CW)/(0.5f*CW), y = (py-0.5f*CH)/(0.5f*CW);
        const BOOL inside = cabin > 0 && (y > 0.12f || fabsf(fabsf(x) - 0.86f) < 0.08f);
        const float z = inside ? 0.5f + 0.1f*(i%7) : 2.0f + 58.0f * (float)((i*7919u) % 1000u) / 1000.0f;
        float to[3]; carry(&step, x, y, 1.0f/z, to);
        depth[i][0] = nearp * (farp - z) / (z * (farp - nearp)); // 1 at the near plane, 0 at the far one
        move[i][0] = to[0]/to[2]*(0.5f*CW) + 0.5f*CW - px;
        move[i][1] = to[1]/to[2]*(0.5f*CW) + 0.5f*CH - py;
        if ((i/8 + i/CW/8*5) % 9 == 0) { move[i][0] += 25; move[i][1] -= 9; }
        if (inside) move[i][0] = move[i][1] = 0;
    }
    id<MTLTexture> d = texture(dev,CW,CH,MTLPixelFormatRGBA32Float,depth,16), m = texture(dev,CW,CH,MTLPixelFormatRGBA32Float,move,16);
    free(depth); free(move);
    NSError *err = nil;
    id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"mvfg_steps"] error:&err];
    if (!pipe) { NSLog(@"%@", err); return NO; }
    struct fg_k k = { .rsz={CW,CH}, .rsz_a={CW,CH}, .osz={2*CW,2*CH}, .vscale={1,1}, .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=nearp, .farp=farp };
    // The first pair after a reset keeps B's full turn, even with the same
    // coherent but stale step in A. A cannot describe the preceding scene.
    if (reset_a) k.flags |= 1024u;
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
    if (w[36] != 2 || w[38] != (uint32_t)!reset_a || fabsf(seen - turn) > 0.002f) { NSLog(@"camera step: good %u and %u, turn %g instead of %g", w[36], w[38], seen, turn); return NO; }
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
// At 1.5x, the half rotation has cos=12/13 and sin=+/-5/13.
// A point 26 output pixels below the moving center at the midpoint
// is (+/-10,24) at the real taps. The straight chord misses by two
// pixels. Only the two correct taps together make gray 246.
static BOOL rolling_detail(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLComputePipelineState> sdr,
                           id<MTLComputePipelineState> plain, BOOL full) {
    enum { rw=128, rh=240, ow=3*rw/2, oh=3*rh/2, n=rw*rh, px=90, py=245 };
    enum { turn, generic, slide, unrelated, reset, disagree,
           shorter, longer, reverseTurn, stopped, changedAxis, wrongCenter, badNeighbor,
           occluded, slip, stale, modes };
    static uint32_t image[2][ow*oh];
    static float motion[2][n][2];
    const uint32_t from=py, zero=0;
    const int count=4*n+4+64+32*18*8+ow*(oh/2)/4;
    id<MTLBuffer> keys=[dev newBufferWithLength:4*count options:MTLResourceStorageModeShared];
    id<MTLTexture> z=field(dev,rw,rh,.02f,0,0);
    if (!keys) return NO;
    for (int sign=-1; sign<=1; sign+=2) for (int mode=0; mode<modes; ++mode) @autoreleasepool {
        const int bx=84+sign*10, ax=96-sign*10, src=(2*240+1)/3*rw+(2*bx+1)/3;
        const int priorLeft=(2*246+1)/3*rw+(2*ax+1)/3-1;
        id<MTLTexture> za=z;
        if (mode==occluded) {
            za=field(dev,rw,rh,.02f,0,0);
            float closer[4]={.04f,0,0,1};
            [za replaceRegion:MTLRegionMake2D(priorLeft%rw,priorLeft/rw,1,1) mipmapLevel:0
                    withBytes:closer bytesPerRow:sizeof closer];
        }
        for (int h=0; h<2; h++) {
            for (int i=0; i<ow*oh; ++i) image[h][i]=0xff000000u;
            for (int i=0; i<n; ++i) {
                const float x=i%rw+.5f-(h?84.5f:96.5f)/1.5f, y=i/rw+.5f-(h?216.5f:222.5f)/1.5f;
                // The carrier above the wheel is translating. For the negative
                // control only its previous step disagrees with the wheel.
                float u=h?8:-4, v=h?4:2;
                // Keep B and both colors fixed. Change only the interval
                // measured by A, or break one independent witness in A.
                if (!h && y>=0 && mode>=shorter) {
                    const float angle=mode==stopped?0:mode==reverseTurn?-.51f:mode==longer?1.2f:.41f;
                    const float cs=cosf(angle)-1, sn=sign*sinf(angle);
                    const float aspect=mode==changedAxis?1.3f:1, px0=x-(mode==wrongCenter?4:0);
                    u+=cs*px0-aspect*sn*y;
                    v+=sn*px0/aspect+cs*y;
                    if (i==priorLeft && mode==badNeighbor) u=10000.f;
                } else if (y>=0 && mode!=slide) {
                    u+=(-50*x-sign*120*y)/169;
                    v+=(sign*120*x-50*y)/169;
                } else if (!h && mode==unrelated) u+=3;
                // Anchor shifted by (8,4), sampled 2 pixels to the right.
                if (!h && mode==slip && i==src-(rh/12-4)*rw+8+2) u+=1.5f;
                motion[h][i][0]=u; motion[h][i][1]=v;
            }
        }
        image[0][246*ow+ax]=mode==disagree?0xff808080u:0xfff0f0f0u;
        image[1][240*ow+bx]=0xfffcfcfcu;
        uint32_t *words=keys.contents;
        memset(words,0,4*count);
        for (int i=0; i<n; i++) { words[i]=1; words[n+i]=0xf0000000u|src; }
        struct fg_k k={.rsz={rw,rh},.rsz_a={rw,rh},.osz={ow,oh},.vscale={1,1},.vscale_a={1,1},
                       .t=.5f,.flags=(mode==reset || mode==stale)?1537u:513u,.nearp=.1f,.farp=100};
        id<MTLTexture> level=field(dev,rw,rh,motion[1][src][0],motion[1][src][1],.02f);
        id<MTLTexture> tex[]={texture(dev,ow,oh,MTLPixelFormatRGBA8Unorm,image[0],4),
                             texture(dev,ow,oh,MTLPixelFormatRGBA8Unorm,image[1],4),
                             z,texture(dev,rw,rh,MTLPixelFormatRG32Float,motion[1],8),
                             za,texture(dev,rw,rh,MTLPixelFormatRG32Float,motion[0],8),
                             level,level,texture(dev,ow,oh,MTLPixelFormatRGBA8Unorm,NULL,4)};
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
        [c setComputePipelineState:mode==generic || mode==reset || mode==longer || mode==stale ? plain : sdr];
        [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:keys offset:0 atIndex:1];
        [c setBytes:&zero length:4 atIndex:2]; [c setBytes:&from length:4 atIndex:4];
        for (int i=0; i<9; i++) [c setTexture:tex[i] atIndex:i];
        [c setTexture:tex[0] atIndex:9];
        [c dispatchThreadgroups:MTLSizeMake(ow/8,1,1) threadsPerThreadgroup:MTLSizeMake(8,1,1)];
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status!=MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return NO; }
        uint8_t p[4];
        [tex[8] getBytes:p bytesPerRow:4 fromRegion:MTLRegionMake2D(px,py,1,1) mipmapLevel:0];
        int want=full && (mode==turn || mode==generic || mode==shorter || mode==longer) ? 246 : 0;
        if (abs(p[0]-want)>1 || p[1]!=p[0] || p[2]!=p[0] || p[3]!=255) {
            NSLog(@"rolling detail full=%d sign=%d mode=%d expected %d, got %d,%d,%d,%d",
                  full,sign,mode,want,p[0],p[1],p[2],p[3]);
            return NO;
        }
    }
    return YES;
}
// The dilated vector points to foreground, but both of its color taps land on a wall.
// Probe the wall's true midpoint. A and B are identical green at the center in case 1,
// so an endpoint or a screen-space crossfade cannot return the required 85 there.
static BOOL moving_wall(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLComputePipelineState> sdr,
                        id<MTLComputePipelineState> plain) {
    enum { COUNT = 4*R*R+4+64+8*32*18+W*W/4 };
    id<MTLBuffer> keys = [dev newBufferWithLength:COUNT*4 options:MTLResourceStorageModeShared];
    assert(keys);
    // Case 11 repeats 6 with an A reset. A's old motion cannot justify its lone wall tap.
    // Case 12 repeats 1 with that reset. Both taps still confirm B's measured pan.
    // A nearby wall survives the broad A depth test (13). Keep reset A (14),
    // fine detail (15), text (16), occlusions (17/18), and similar depths (19) distinct.
    const int expected[] = {85,85,0,255,0,170,85,85,0,0,0,0,85, 85,0,255,170,85,85,0,255};
    for (int s = 0; s < 2; ++s) for (int vert = 0; vert < 2; ++vert)
    for (unsigned i = 0; i < sizeof expected/sizeof expected[0]; ++i) @autoreleasepool {
        const int side = s ? W : 3*R/2, x = vert ? side/4 : side/2, y = side/4;
        int dx = vert ? 0 : 8, dy = vert ? 8 : 0, hx = dx*side/(2*R), hy = dy*side/(2*R);
        const int center = y*side+x, a_tap = center+hy*side+hx, b_tap = center-hy*side-hx;
        const int pan = i ? -1 : 0;
        uint32_t a[W*W], b[W*W];
        for (int n = 0; n < side*side; ++n) a[n] = b[n] = 0xff00ff00u;
        a[a_tap] = 0xffffffffu;
        if (i == 0) a[center] = b[center] = 0xff55ff55u; // still wall
        else a[b_tap] = b[a_tap] = 0xff55ff55u; // moving wall
        if (i == 3 || i == 15 || i == 20) b[b_tap] = a[a_tap]; // agreeing detail without its own depth
        if (i == 4) a[b_tap] = 0xff00ff00u; // conflicting background colors
        if (i == 5 || i == 16) a[center] = b[center] = 0xffaaffaau; // stationary text
        const float wall = i == 19 ? 0.0255f : i >= 13 ? 0.0225f : 0.003f;
        id<MTLTexture> zA = field(dev,R,R,wall,0,0), zB = field(dev,R,R,wall,0,0);
        float near_[4] = {0.03f,0,0,1};
        if (i == 6 || i == 8 || i == 9 || i == 11 || i == 17) [zB replaceRegion:MTLRegionMake2D((x+hx)*R/side,(y+hy)*R/side,1,1)
            mipmapLevel:0 withBytes:near_ bytesPerRow:16];
        if (i == 7 || i == 8 || i == 18) [zA replaceRegion:MTLRegionMake2D((x-hx)*R/side,(y-hy)*R/side,1,1)
            mipmapLevel:0 withBytes:near_ bytesPerRow:16];
        struct fg_k k = { .rsz={R,R}, .rsz_a={R,R}, .osz={side,side}, .vscale={1,1},
            .vscale_a={1,1}, .t=0.5f, .flags=i==10 ? 0x80000201u : i==11 || i==12 || i==14 ? 1537u : 1u, .nearp=0.15f, .farp=10000 };
        id<MTLTexture> out = texture(dev,side,side,MTLPixelFormatRGBA8Unorm,NULL,4);
        id<MTLTexture> bound[] = {
            texture(dev,side,side,MTLPixelFormatRGBA8Unorm,a,4),texture(dev,side,side,MTLPixelFormatRGBA8Unorm,b,4),
            zB,field(dev,R,R,i==2 ? -10000 : dx*pan,dy*pan,0),
            zA,field(dev,R,R,i==9 ? dx : dx*pan,i==9 ? dy : dy*pan,0)
        };
        uint32_t *words = keys.contents;
        memset(words,0,COUNT*4);
        for (int n = 0; n < R*R; ++n) words[n] = 1;
        // A bright detail with matching raw taps must also survive the lighting pass.
        if (i == 20) {
            const float gain = 0.5f;
            for (int j = 0; j < 32*18; ++j)
                memcpy(words + 4*R*R+4+64 + 8*j + (vert ? 6 : 5), &gain, sizeof gain);
        }
        words[2*R*R] = words[2*R*R+2] = 100;
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        [c setComputePipelineState:(i == 5 || (i >= 10 && i <= 12) || i == 14 || i == 16) ? plain : sdr];
        [c setBytes:&k length:sizeof k atIndex:0];
        const uint32_t from = 0;
        [c setBytes:&from length:4 atIndex:4]; [c setBuffer:keys offset:0 atIndex:1];
        for (int n = 0; n < 6; ++n) [c setTexture:bound[n] atIndex:n];
        id<MTLTexture> directField = field(dev,R,R,dx,dy,0.03f);
        [c setTexture:directField atIndex:6]; [c setTexture:directField atIndex:7]; [c setTexture:out atIndex:8];
        [c setTexture:bound[0] atIndex:9]; [c setBytes:&from length:4 atIndex:2];
        [c dispatchThreadgroups:MTLSizeMake(side/8,side/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return NO; }
        uint8_t p[4];
        [out getBytes:p bytesPerRow:4 fromRegion:MTLRegionMake2D(x,y,1,1) mipmapLevel:0];
        if (abs(p[0]-expected[i]) > 1 || p[1] != 255 || abs(p[2]-expected[i]) > 1 || p[3] != 255) {
            NSLog(@"moving wall case %u side %d vertical %d expected %d got %d %d %d %d",
                  i,side,vert,expected[i],p[0],p[1],p[2],p[3]);
            return NO;
        }
    }
    return YES;
}
// The left or top strip of a pan has left through B's edge. The white stroke in A
// lands at the queried midpoint. Missing A motion is different from a valid stop.
static BOOL pan_edge(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLComputePipelineState> plain) {
    enum { COUNT = 4*R*R+4+64+8*32*18+W*W/4 };
    id<MTLBuffer> keys = [dev newBufferWithLength:COUNT*4 options:MTLResourceStorageModeShared];
    assert(keys);
    // Reset A, missing A, measured zero, HUD, normal pan, reversing B, occluder, cut.
    const int expected[] = {255,255,0,85,255,0,0,0};
    for (int scale = 3; scale <= 4; ++scale) for (int vert = 0; vert < 2; ++vert)
    for (unsigned i = 0; i < sizeof expected/sizeof expected[0]; ++i) @autoreleasepool {
        const int side = scale*R/2, x = vert ? side/4 : 4, y = vert ? 4 : side/4;
        const int dx = vert ? 0 : 16, dy = vert ? 16 : 0;
        const int rx = x*R/side, ry = y*R/side;
        struct fg_k k = { .rsz={R,R}, .rsz_a={R,R}, .osz={side,side}, .vscale={1,1},
            .vscale_a={1,1}, .t=0.5f, .flags=i==3 ? 1025u : i==1 || i==2 || i==4 ? 513u : 1537u,
            .nearp=0.15f, .farp=10000 };
        uint32_t a[W*W], b[W*W];
        for (int j = 0; j < side*side; ++j) a[j] = b[j] = 0xff00ff00u;
        a[(y+dy*scale/4)*side+x+dx*scale/4] = 0xffffffffu;
        if (i==3) a[y*side+x] = b[y*side+x] = 0xff55ff55u;
        id<MTLTexture> z = field(dev,R,R,0.03f,0,0), mv = field(dev,R,R,dx,dy,0);
        float other[4] = {i==5 ? -dx : 0.05f, i==5 ? -dy : 0, 0, 1};
        if (i==5 || i==6) [(i==5 ? mv : z) replaceRegion:MTLRegionMake2D(rx,ry,1,1)
            mipmapLevel:0 withBytes:other bytesPerRow:16];
        id<MTLTexture> bound[] = {
            texture(dev,side,side,MTLPixelFormatRGBA8Unorm,a,4), texture(dev,side,side,MTLPixelFormatRGBA8Unorm,b,4),
            z, mv, field(dev,R,R,0.03f,0,0), field(dev,R,R,i==1 ? -10000 : i==2 ? 0 : dx, i==2 ? 0 : dy,0)
        };
        id<MTLTexture> out = texture(dev,side,side,MTLPixelFormatRGBA8Unorm,NULL,4);
        uint32_t *words = keys.contents;
        memset(words,0,COUNT*4);
        for (int j = 0; j < R*R; ++j) words[j] = (vert ? j/R : j%R) >= 8;
        words[2*R*R] = 100;
        words[2*R*R+2] = i==7 ? 0 : 80;
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        [c setComputePipelineState:plain];
        [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:keys offset:0 atIndex:1];
        const uint32_t from = 0;
        [c setBytes:&from length:4 atIndex:4];
        for (int j = 0; j < 6; ++j) [c setTexture:bound[j] atIndex:j];
        id<MTLTexture> directField = field(dev,R,R,dx,dy,0.03f);
        [c setTexture:directField atIndex:6]; [c setTexture:directField atIndex:7]; [c setTexture:out atIndex:8];
        [c setTexture:bound[0] atIndex:9]; [c setBytes:&from length:4 atIndex:2];
        [c dispatchThreadgroups:MTLSizeMake(side/8,side/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return NO; }
        uint8_t p[4];
        [out getBytes:p bytesPerRow:4 fromRegion:MTLRegionMake2D(x,y,1,1) mipmapLevel:0];
        if (abs(p[0]-expected[i]) > 1 || p[1] != 255 || abs(p[2]-expected[i]) > 1 || p[3] != 255) {
            NSLog(@"pan edge case %u side %d vertical %d expected %d got %d %d %d %d",
                  i,side,vert,expected[i],p[0],p[1],p[2],p[3]);
            return NO;
        }
    }
    return YES;
}
// Compare the whole key buffer before color resolve. Exercise groups with
// overlapping footprints, descending and ascending keys, holes and edges.
static BOOL same_keys(id<MTLDevice> dev, id<MTLCommandQueue> queue,
                      MTLCompileOptions *opts, id<MTLLibrary> combined) {
    enum { W = 37, H = 61, COUNT = 6*W*H + 512 };
    MTLCompileOptions *plain = [MTLCompileOptions new];
    NSMutableDictionary *macros = [opts.preprocessorMacros mutableCopy];
    macros[@"COALESCE_FG"] = @0;
    plain.preprocessorMacros = macros;
    NSError *err = nil;
    id<MTLLibrary> separate = [dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE]
                                                 options:plain error:&err];
    if (!separate) { NSLog(@"%@", err); return NO; }
    id<MTLBuffer> keys[2];
    for (int side = 0; side < 2; ++side) {
        id<MTLLibrary> lib = side ? combined : separate;
        id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:
            [lib newFunctionWithName:@"mvfg_keys"] error:&err];
        if (!pipe) { NSLog(@"%@",err); return NO; }
        float vectors[H][W][4];
        for (int y = 0; y < H; ++y) for (int x = 0; x < W; ++x) {
            float *v = vectors[y][x];
            v[0] = y < 16 ? 2 : (x < 16 ? 10 : -8);
            v[1] = y < 16 ? 0 : 2;
            v[2] = 0.002f * (1 + (y & 1 ? x : W-1-x));
            v[3] = y < 16 || (x + y) % 7 != 0;
            if (y >= 32) {
                // A full group has four rows. Put the highest key at the top left
                // so carrying it past the next row or column changes the result.
                // Then try folded columns, staggered overlaps and reversed rows.
                const int col = x & 7, row = y & 3;
                v[0] = y < 40 ? 0 : y < 48 ? -2*(col & 1) : y < 56 ? 2*((x+y)%3 == 0) : 2*(7-2*col);
                v[1] = y < 48 ? 0 : y < 56 ? 2*(col & 1) : 2*(3-2*row);
                v[2] = 0.001f * (32 - 8*row - col);
                v[3] = 1;
            }
        }
        id<MTLTexture> dil = texture(dev,W,H,MTLPixelFormatRGBA32Float,vectors,16);
        keys[side] = [dev newBufferWithLength:COUNT*4 options:MTLResourceStorageModeShared];
        if (!keys[side] || !dil) return NO;
        memset(keys[side].contents, 0, COUNT*4);
        struct fg_k k = { .rsz={W,H}, .rsz_a={W,H}, .osz={W*2,H*2}, .vscale={1,1},
            .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=0.15f, .farp=10000 };
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        [c setComputePipelineState:pipe];
        [c setBytes:&k length:sizeof k atIndex:0];
        [c setBuffer:keys[side] offset:0 atIndex:1];
        [c setTexture:dil atIndex:6];
        [c dispatchThreadgroups:MTLSizeMake((W+7)/8,(H+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return NO; }
    }
    const uint32_t *a = keys[0].contents, *b = keys[1].contents;
    unsigned written = 0;
    for (int i = 0; i < COUNT; ++i) {
        if (a[i] != b[i]) { NSLog(@"motion key %d differs: %u vs %u", i, a[i], b[i]); return NO; }
        if (a[i]) ++written;
    }
    printf("Matching motion keys, %u nonzero words\n", written);
    return written >= W*H/2;
}

// A fast foreground limb and a slower torso cross at the same pixel. Compare the actual
// stable scatter winner, before the color resolve can hide a wrong motion field.
static BOOL crossing(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLLibrary> lib) {
    enum { N = 32, X = 16, Y = 8, COUNT = 4*N*N + 4 + 64 };
    NSError *err = nil;
    id<MTLComputePipelineState> key = [dev newComputePipelineStateWithFunction:
        [lib newFunctionWithName:@"mvfg_keys"] error:&err];
    id<MTLComputePipelineState> scatter = [dev newComputePipelineStateWithFunction:
        [lib newFunctionWithName:@"mvfg_scatter"] error:&err];
    if (!key || !scatter) { NSLog(@"%@", err); return NO; }
    id<MTLBuffer> keys = [dev newBufferWithLength:COUNT*4 options:MTLResourceStorageModeShared];
    assert(keys);
    uint32_t *words = keys.contents;
    // A has the first vector and depth 0.030. B has the second vector and the given depth.
    const struct { int a, b; float depth; int winner; } cases[] = {
        {8,-4,0.026f,8}, {-8,4,0.026f,-8}, {8,0,0.026f,8}, {8,-8,0.026f,8},
        {8,-4,0.030f,-4}, {8,-4,0.035f,-4}, {8,0,0.030f,0}
    };
    for (unsigned i = 0; i < sizeof cases/sizeof cases[0]; ++i) {
        float v[N*N][4] = {{0}};
        const int a = Y*N + X - cases[i].a/2, b = Y*N + X - cases[i].b/2;
        v[a][0] = cases[i].a; v[a][2] = 0.030f; v[a][3] = 1;
        v[b][0] = cases[i].b; v[b][2] = cases[i].depth; v[b][3] = 1;
        id<MTLTexture> dil = texture(dev,N,N,MTLPixelFormatRGBA32Float,v,16);
        struct fg_k k = { .rsz={N,N}, .rsz_a={N,N}, .osz={2*N,2*N}, .vscale={1,1},
            .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=0.15f, .farp=10000 };
        memset(words, 0, COUNT*4);
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        [c setBytes:&k length:sizeof k atIndex:0];
        [c setBuffer:keys offset:0 atIndex:1]; [c setTexture:dil atIndex:6];
        [c setComputePipelineState:key];
        [c dispatchThreadgroups:MTLSizeMake(N/8,N/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c memoryBarrierWithScope:MTLBarrierScopeBuffers];
        [c setComputePipelineState:scatter];
        [c dispatchThreadgroups:MTLSizeMake(N/8,N/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return NO; }
        const uint32_t got = words[N*N + Y*N + X] & 0x0fffffffu;
        if (got != (uint32_t)(Y*N + X - cases[i].winner/2)) {
            NSLog(@"crossing %u expected motion %d, got source %u", i, cases[i].winner, got);
            return NO;
        }
    }
    return YES;
}
// Older groups must not write B's per-tile notes when the grids differ.
// Pad with a sentinel so the old code fails the assertion safely. With no
// camera fit even empty groups write their two zero flags on identical grids.
static BOOL tile_notes(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLLibrary> lib) {
    NSError *err = nil;
    id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:
        [lib newFunctionWithName:@"mvfg_keys_a"] error:&err];
    if (!pipe) { NSLog(@"%@", err); return NO; }
    enum { N = 16, O = 24, TILE = 4*N*N + 4 + 64 + 8*32*18 + O*(O/2)/4, PAD = 8*4*4 };
    const uint32_t mark = 0x51474d56u;
    id<MTLBuffer> keys = [dev newBufferWithLength:(TILE + PAD)*4 options:MTLResourceStorageModeShared];
    assert(keys);
    uint32_t *words = keys.contents;
    const int sizes[][2] = {{N,N}, {2*N,N}, {N,2*N}, {N+1,N+1}, {N/2,N}, {N,N/2}};
    for (unsigned i = 0; i < sizeof sizes/sizeof sizes[0]; ++i) {
        const int aw = sizes[i][0], ah = sizes[i][1];
        struct fg_k k = { .rsz={N,N}, .rsz_a={aw,ah}, .osz={O,O}, .vscale={1,1},
            .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=0.1f, .farp=100 };
        memset(words, 0, TILE*4);
        for (int j = 0; j < PAD; ++j) words[TILE+j] = mark;
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        [c setComputePipelineState:pipe];
        [c setBytes:&k length:sizeof k atIndex:0];
        [c setBuffer:keys offset:0 atIndex:1];
        [c setTexture:field(dev,N,N,0.003f,0,0) atIndex:2];
        [c setTexture:field(dev,aw,ah,0.03f,0,0) atIndex:4];
        [c setTexture:field(dev,aw,ah,4,0,0) atIndex:5];
        [c dispatchThreadgroups:MTLSizeMake((aw+7)/8,(ah+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return NO; }
        for (int j = 0; j < PAD; ++j) {
            const BOOL note = aw == N && ah == N && j < 8*4 && (j%8 == 4 || j%8 == 5);
            if (words[TILE+j] != (note ? 0u : mark)) {
                NSLog(@"tile note %d for A %dx%d B %dx%d changed unexpectedly", j, aw, ah, N, N);
                return NO;
            }
        }
    }
    // A stationary camera is compatible with a measured zero. It cannot verify
    // a point whose motion is absent. Only the valid field should fill B's gaps.
    id<MTLComputePipelineState> cut = [dev newComputePipelineStateWithFunction:
        [lib newFunctionWithName:@"mvfg_cut"] error:&err];
    if (!cut) { NSLog(@"%@", err); return NO; }
    id<MTLTexture> flat = field(dev,N,N,0.03f,0,0), color = field(dev,O,O,0.5f,0.5f,0.5f);
    const float raw[][2] = {{0,0}, {-10000,0}, {0,5000}, {NAN,0}, {0,INFINITY}, {8,0}};
    enum { CAM = 4*N*N+4, AKEY = 2*N*N+4 };
    for (unsigned i = 0; i < sizeof raw/sizeof raw[0]; ++i) {
        struct fg_k k = { .rsz={N,N}, .rsz_a={N,N}, .osz={O,O}, .vscale={1,1},
            .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=0.15f, .farp=10000 };
        memset(words,0,TILE*4);
        // Identity transforms A to B, A to the preceding frame, and A to the midpoint.
        const struct cam same = {{1,0,0,0, 0,1,0,0, 0,0,1,0}};
        memcpy(words+CAM+12,&same,sizeof same);
        memcpy(words+CAM+24,&same,sizeof same);
        memcpy(words+CAM+52,&same,sizeof same);
        words[CAM+36]=2; words[CAM+38]=1;
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        [c setComputePipelineState:pipe];
        [c setBytes:&k length:sizeof k atIndex:0];
        [c setBuffer:keys offset:0 atIndex:1];
        [c setTexture:field(dev,N,N,0.003f,0,0) atIndex:2];
        [c setTexture:field(dev,N,N,0.03f,0,0) atIndex:4];
        [c setTexture:field(dev,N,N,raw[i][0],raw[i][1],0) atIndex:5];
        [c dispatchThreadgroups:MTLSizeMake(N/8,N/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return NO; }
        for (int j = 0; j < N*N; ++j) if ((words[AKEY+j] != 0u) != (i == 0)) {
            NSLog(@"A carried unexpected motion, case %u pixel %d",i,j);
            return NO;
        }
        // Same depths and flat colors. Only measured in-frame motion can vote for a match.
        cb = [queue commandBuffer];
        c = [cb computeCommandEncoder];
        [c setComputePipelineState:cut];
        [c setBytes:&k length:sizeof k atIndex:0];
        [c setBuffer:keys offset:0 atIndex:1];
        [c setTexture:color atIndex:0]; [c setTexture:color atIndex:1];
        [c setTexture:flat atIndex:2]; [c setTexture:flat atIndex:4];
        [c setTexture:field(dev,N,N,raw[i][0],raw[i][1],0) atIndex:3];
        [c dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return NO; }
        const uint32_t *tally = words + 2*N*N;
        const uint32_t matches = i == 0 ? 4 : i == 5 ? 2 : 0;
        if (tally[0] != 4 || tally[2] != matches) {
            NSLog(@"B motion case %u gave %u of %u matches, expected %u of 4",i,tally[2],tally[0],matches);
            return NO;
        }
    }
    return YES;
}
// Probe the preparation pass at a joint and a silhouette. A faster adjacent
// part must keep its own motion and still cover the first background texel.
static BOOL moving_edge(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLLibrary> lib) {
    enum { S = 8 };
    struct fg_k k = { .rsz={S,S}, .rsz_a={S,S}, .osz={S,S}, .vscale={1,1},
        .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=0.1f, .farp=100 };
    float depth[S*S], mv[S*S][2] = {{0}};
    for (int y = 0; y < S; ++y) for (int x = 0; x < S; ++x) {
        const BOOL back = y >= 4 && x >= 5;
        depth[y*S+x] = back ? 0.003f : 0.03f;
        mv[y*S+x][0] = back ? 0 : 4;
    }
    // The center and its first equal-depth neighbor are both missing. The two
    // opposite flanks agree at (2,1) and (0,4). At (2,2) the other axis conflicts.
    // The zero at (2,3) is real.
    mv[0*S+1][0] = -10000;
    mv[1*S+1][1] = 5000;
    mv[1*S+2][1] = INFINITY;
    mv[2*S+2][0] = NAN;
    mv[3*S+2][0] = 0;
    mv[3*S+0][0] = -10000;
    mv[4*S+0][0] = -10000;
    mv[0*S+2][0] = 8;   // Same depth, different motion above and left of (3,1).
    mv[3*S+4][0] = 0;   // Camera follows a still point two texels above the moving arm.
    mv[4*S+5][0] = -8;  // The backdrop pans behind it.
    mv[5*S+4][0] = 16;  // A swinging arm beside the slower torso at (3,5).
    depth[4*S+3] = 0.028f;  // The arm in front still covers the first deeper sample.
    depth[6*S+3] = 0.0297f; // A slight slope of the same joint keeps its motion.
    mv[6*S+4][0] = 9999; // Invalid motion still borrows the arm's vector.
    mv[0*S+5][0] = 6;
    mv[1*S+6][0] = 9999; // At equal depth, use the valid neighbor above and left.
    mv[1*S+7][0] = 0;    // A real zero keeps its place.
    mv[7*S+4][0] = 9999;
    mv[7*S+5][0] = 12;   // A sentinel mapped to zero would win against this moving background.
    NSError *err = nil;
    id<MTLComputePipelineState> prep = [dev newComputePipelineStateWithFunction:
        [lib newFunctionWithName:@"mvfg_prep"] error:&err];
    if (!prep) { NSLog(@"%@", err); return NO; }
    id<MTLTexture> dil = texture(dev,S,S,MTLPixelFormatRGBA32Float,NULL,16);
    id<MTLBuffer> keys = [dev newBufferWithLength:(2*S*S+4)*sizeof(uint32_t) options:MTLResourceStorageModeShared];
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
    [c setComputePipelineState:prep];
    [c setBytes:&k length:sizeof k atIndex:0];
    [c setBuffer:keys offset:0 atIndex:1];
    [c setTexture:texture(dev,S,S,MTLPixelFormatR32Float,depth,4) atIndex:2];
    [c setTexture:texture(dev,S,S,MTLPixelFormatRG32Float,mv,8) atIndex:3];
    [c setTexture:dil atIndex:6];
    [c dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(S,S,1)];
    [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return NO; }
    const int cases[][3] = {{3,1,4}, {3,5,4}, {4,5,16}, {5,5,16}, {4,6,16},
                            {6,1,6}, {7,1,0}, {4,7,4}, {3,4,16}, {3,6,4}, {4,3,0},
                            {2,1,4}, {2,2,0}, {2,3,0}, {0,4,4}};
    for (unsigned i = 0; i < sizeof cases / sizeof cases[0]; ++i) {
        float v[4];
        const int x = cases[i][0], y = cases[i][1];
        [dil getBytes:v bytesPerRow:sizeof v fromRegion:MTLRegionMake2D(x,y,1,1) mipmapLevel:0];
        if (v[0] != cases[i][2] || v[1] != 0 || v[2] != 0.03f || v[3] != 1) {
            NSLog(@"moving edge at %d,%d expected %d,0,0.03,1 got %g,%g,%g,%g",
                  x,y,cases[i][2],v[0],v[1],v[2],v[3]);
            return NO;
        }
    }
    return YES;
}
// Three real pictures of a stripe moving over a sloped wall. Its next
// position is also the start of the next pair. The nearest depth comes
// from a diagonal with missing motion. A spurious zero wins the scatter
// there and leaves a second stripe at the real rather than half position.
static BOOL sloping_motion(id<MTLDevice> dev, id<MTLCommandQueue> queue, id<MTLLibrary> lib) {
    enum { clean, missing, both, stopped, seam, disagree, cases };
    enum { tiles = (R+7)/8, count = 4*R*R+4+64+8*32*18+W*W/4+8*tiles*tiles };
    NSString *names[] = { @"mvfg_prep", @"mvfg_cut", @"mvfg_keys", @"mvfg_scatter", @"mvfg_tiled", @"mvfg_resolve_sdr" };
    id<MTLComputePipelineState> pipe[6];
    for (int i = 0; i < 6; ++i) {
        NSError *err = nil;
        pipe[i] = [dev newComputePipelineStateWithFunction:[lib newFunctionWithName:names[i]] error:&err];
        if (!pipe[i]) { NSLog(@"%@ %@",names[i],err); return NO; }
    }
    id<MTLBuffer> keys = [dev newBufferWithLength:count*4 options:MTLResourceStorageModeShared];
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                                                   width:R height:R mipmapped:NO];
    desc.storageMode = MTLStorageModeShared;
    desc.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    id<MTLTexture> dil = [dev newTextureWithDescriptor:desc], level = [dev newTextureWithDescriptor:desc];
    if (!keys || !dil || !level) return NO;
    int wrong = 0, missed = 0, sampled = 0, frames = 0;
    for (int scale = 3; scale <= 4; ++scale) for (int vert = 0; vert < 2; ++vert)
    for (int speed = -16; speed <= 16; speed += 32) for (int phase = 0; phase < 2; ++phase)
    for (int kind = 0; kind < cases; ++kind) @autoreleasepool {
        const int side = scale*R/2, at = 34-phase*speed, cross = 22;
        const int x = vert ? cross : at, y = vert ? at : cross;
        const int dx = vert ? 0 : speed, dy = vert ? speed : 0;
        const int mid = at*scale/2 + speed*scale/4, shift = speed*scale/2;
        struct fg_k k = { .rsz={R,R}, .rsz_a={R,R}, .osz={side,side}, .vscale={1,1}, .vscale_a={1,1},
            .t=0.5f, .flags=513u, .nearp=0.15f, .farp=10000 };
        float depth[R*R];
        __fp16 move[R*R][2];
        uint32_t a[W*W], b[W*W];
        for (int j = 0; j < R*R; ++j) {
            depth[j] = .005f + .00001f * (vert ? j%R : j/R);
            move[j][0] = dx;
            move[j][1] = dy;
        }
        const int here = x+y*R, near = here+(vert ? 1-R : R-1);
        if (kind != clean) move[near][vert] = -10000;
        if (kind == both || kind == disagree) move[here][!vert] = 5000;
        if (kind == stopped) move[here][vert] = 0;
        if (kind == seam) depth[here] *= .995f;
        if (kind == disagree) move[here+2][vert] = -speed;
        const uint32_t ink = speed < 0 ? 0xff000000u : 0xffffffffu, base = ink ^ 0x00ffffffu;
        for (int j = 0; j < side*side; ++j) {
            const int pos = (vert ? j/side : j%side) - at*scale/2;
            a[j] = abs(pos-shift) <= 1 ? ink : base;
            b[j] = abs(pos) <= 1 ? ink : base;
        }
        id<MTLTexture> z = texture(dev,R,R,MTLPixelFormatR32Float,depth,4);
        id<MTLTexture> img[] = {
            texture(dev,side,side,MTLPixelFormatRGBA8Unorm,a,4), texture(dev,side,side,MTLPixelFormatRGBA8Unorm,b,4),
            z, texture(dev,R,R,MTLPixelFormatRG16Float,move,4), z, field(dev,R,R,dx,dy,0), dil, level,
            texture(dev,side,side,MTLPixelFormatRGBA8Unorm,NULL,4)
        };
        memset(keys.contents,0,count*4);
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
        const uint32_t zero = 0;
        [c setBytes:&k length:sizeof k atIndex:0];
        [c setBuffer:keys offset:0 atIndex:1];
        [c setBytes:&zero length:4 atIndex:2];
        [c setBytes:&zero length:4 atIndex:4];
        for (int j = 0; j < 9; ++j) [c setTexture:img[j] atIndex:j];
        [c setTexture:img[0] atIndex:9];
        for (int i = 0; i < (kind < stopped ? 6 : 1); ++i) {
            const int groups = i == 1 || i == 4 ? (R+63)/64 : i == 5 ? side/8 : tiles, group = i == 4 ? 16 : 8;
            [c setComputePipelineState:pipe[i]];
            [c dispatchThreadgroups:MTLSizeMake(groups,groups,1) threadsPerThreadgroup:MTLSizeMake(group,group,1)];
        }
        [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@",cb.error); return NO; }
        __fp16 v[4];
        [dil getBytes:v bytesPerRow:sizeof v fromRegion:MTLRegionMake2D(x,y,1,1) mipmapLevel:0];
        if (v[vert] != (kind < stopped ? speed : 0) || v[!vert] != 0) {
            if (!wrong) NSLog(@"slope case %d at %d,%d speed %d got %g,%g",kind,x,y,speed,(double)v[0],(double)v[1]);
            ++wrong;
        }
        if (kind >= stopped) continue;
        ++frames;
        [img[8] getBytes:a bytesPerRow:4*side fromRegion:MTLRegionMake2D(0,0,side,side) mipmapLevel:0];
        for (int h = -2; h <= 2; ++h) for (int d = -abs(shift)/2-2; d <= abs(shift)/2+2; ++d) {
            const int across = cross*scale/2+h;
            const int p = vert ? (mid+d)*side + across : across*side + mid+d;
            const uint32_t want = abs(d) <= 1 ? ink : base;
            ++sampled;
            if (a[p] != want) {
                if (!missed) NSLog(@"stripe case %d at %d,%d speed %d offset %d,%d expected %08x got %08x",
                                   kind,x,y,speed,d,h,want,a[p]);
                ++missed;
            }
        }
    }
    printf("sloping motion: %d frames, %d incorrect vectors, %d wrong of %d stripe and background pixels\n",frames,wrong,missed,sampled);
    return !wrong && !missed;
}
int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [dev newCommandQueue];
        assert(queue);
        enum { usual, crossingMotion, fasterMotion, modestTurn };
        int conflicts = 0, missed = 0;
        // Exercise base, camera, camera with moving edges, and the R7 resolve with road lighting.
        for (int variant = 0; variant < 4; ++variant) {
        const int camera = variant != 0, halo = variant >= 2, full = variant == 3;
        MTLCompileOptions *opts = [MTLCompileOptions new];
        opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT),
            @"CAMERA_FG": @(camera), @"PLANE_FG": @(camera), @"HALO_FG": @(halo),
            @"RIM_FG": @(full), @"EDGE_FG": @(full), @"LIGHT_FG": @(full), @"SLOPE_FG": @(full),
            @"ROAD_FG": @(full), @"LEFT_FG": @(full), @"DETAIL_FG": @(full), @"SHADE_FG": @(full ? 2 : 0), @"LAMP_FG": @(full), @"TRAFFIC_FG": @(full ? 2 : 0)};
        NSError *err = nil;
        id<MTLLibrary> lib = [dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE]
                                            options:opts error:&err];
        if (!lib) { NSLog(@"%@", err); return 1; }
        if (!camera && !moving_edge(dev, queue, lib)) return 1;
        if (halo && !crossing(dev, queue, lib)) return 1;
        if (full && !same_keys(dev, queue, opts, lib)) return 1;
        if (full && !sloping_motion(dev, queue, lib)) return 1;
        if (camera && !full && !tile_notes(dev, queue, lib)) return 1;
        id<MTLComputePipelineState> pipe = [dev newComputePipelineStateWithFunction:
            [lib newFunctionWithName:@"mvfg_resolve_sdr"] error:&err];
        if (!pipe) { NSLog(@"%@", err); return 1; }
        id<MTLComputePipelineState> plain = halo ? [dev newComputePipelineStateWithFunction:
            [lib newFunctionWithName:@"mvfg_resolve"] error:&err] : nil;
        if (halo && !plain) { NSLog(@"%@", err); return 1; }
        if (halo && !moving_wall(dev, queue, pipe, plain)) return 1;
        if (halo && !rolling_detail(dev, queue, pipe, plain, full)) return 1;
        if (halo && !pan_edge(dev, queue, plain)) return 1;
        for (int standard = 0; standard <= 1; ++standard)
        for (int edge = 0; edge <= 22*halo; ++edge)
        for (int vertical = 0; vertical <= 1; ++vertical)
        // When both endpoints see the moving part, vary the estimated light
        // in each direction. Keep flat, letter and equal-depth controls.
        for (int shine = 0; shine <= (full && edge >= 10 && edge <= 14 ? 4 : 0); ++shine)
        // A still background, with or without a static glyph, can hide a moving detail.
        // Try a reset A, a missing A vector, and a reset with contradictory B motion.
        for (int history = 0; history <= (full && (edge == 10 || edge == 11) && (shine == 0 || shine == 4) ? 3 : 0); ++history)
        // Extend the opposing edge (17) and stationary glyphs (21,22) around corners.
        // With one aligned neighbor the edge must still survive the other votes.
        for (int flanks = 1; flanks <= (full && (edge == 17 || edge == 21 || edge == 22) ? 4 : 1); ++flanks)
        for (int mixed = 0; mixed <= (edge == 17 && flanks > 1); ++mixed)
        // All three project forward. Only a modest turn belongs to this edge.
        for (int motion = usual; motion <= (edge == 17 ? modestTurn : edge >= 21 ? fasterMotion : usual); ++motion)
        // At four render pixels the motion tolerance alone includes a full extra step.
        for (int slow = 0; slow <= (edge == 17 && motion != usual && !mixed); ++slow)
        for (int doubled = 0; doubled <= 1; ++doubled) @autoreleasepool {
            // Eight render pixels travel 12 output pixels at Standard and 16 at 2x.
            const int side = standard ? 3*R/2 : W;
            int aw = doubled && !vertical ? W : R, ah = doubled && vertical ? W : R;
            const BOOL lone = edge >= 15, glyph = edge >= 21, road = edge >= 12 && !lone;
            int x = vertical ? side/4 : side/2, y = vertical ? side/2 : side/4;
            if (road) { y = 3*side/4; if (vertical) x = side/8; }
            // At four render pixels the confidence tolerance accepts a zero vector.
            const int speed = slow || (edge >= 3 && edge <= 5) ? 4 : road ? 12 : glyph ? -16 : lone ? 16 : 8;
            const BOOL backdrop = glyph || edge == 6 || edge == 7 || (edge >= 10 && !lone); // Same stationary color in A and B.
            const BOOL wall = edge >= 10 && !lone, letter = edge == 7 || edge == 11 || edge == 14;
            int dx = vertical ? 0 : speed, dy = vertical ? speed : 0;
            const int hx = dx*side/(2*R), hy = dy*side/(2*R);
            struct fg_k k = { .rsz={R,R}, .rsz_a={aw,ah}, .osz={side,side}, .vscale={1,1},
                .vscale_a={1,1}, .t=0.5f, .flags=1, .nearp=0.1f, .farp=100 };
            uint32_t a[W*W], b[W*W];
            for (int i = 0; i < side*side; ++i) { a[i] = 0xff000000u; b[i] = 0xff00ff00u; }
            if (backdrop) {
                memcpy(a, b, side*side*sizeof *a);
                if (wall) b[(y-hy)*side+x-hx] = 0xffffffffu; // also visible in B
                if (letter) a[y*side+x] = b[y*side+x] = 0xff55ff55u; // static lettering
                if (glyph) {
                    // Opposing motion on a distant wall under a fixed white or black
                    // mark. A change eight pixels out defeats the broad stillness test.
                    a[y*side+x] = b[y*side+x] = edge == 21 ? 0xffffffffu : 0xff000000u;
                    a[(y+8)*side+x+8] = 0xff0000ffu;
                }
            }
            a[(y+hy)*side+x+hx] = 0xffffffffu; // white only at the correct half-step
            id<MTLTexture> out = texture(dev,side,side,MTLPixelFormatRGBA8Unorm,NULL,4);
            const float surface = edge == 13 ? 0.012f : edge ? 0.03f : 0.5f;
            const float depth0 = wall ? 0.012f : edge >= 6 ? 0.003f : surface;
            const float speedA = edge == 2 ? 3 : edge == 4 ? 0 : edge == 5 ? -0.0625f : 1;
            id<MTLTexture> inputs[] = {
                texture(dev,side,side,MTLPixelFormatRGBA8Unorm,a,4), texture(dev,side,side,MTLPixelFormatRGBA8Unorm,b,4),
                field(dev,R,R,depth0,0,0), field(dev,R,R,dx,dy,0),
                field(dev,aw,ah,depth0,0,0), field(dev,aw,ah,edge == 3 ? 9999 : speedA*dx*aw/R,speedA*dy*ah/R,0)
            };
            if (edge) {
                // In the wall cases both frames show the part. In the others only A does.
                const int bx = (2*(x-hx)+1)*R/(2*side), by = (2*(y-hy)+1)*R/(2*side);
                if (edge >= 6) {
                    const int ax = (2*(x+hx)+1)*aw/(2*side), ay = (2*(y+hy)+1)*ah/(2*side);
                    float near_[4] = {surface,0,0,1};
                    if (edge != 8) [inputs[4] replaceRegion:MTLRegionMake2D(ax,ay,1,1) mipmapLevel:0 withBytes:near_ bytesPerRow:16];
                    if (lone) {
                        // At least one adjacent near sample must move with the selected part.
                        // The velocity carried from two texels away can belong to another limb.
                        const int ux = vertical ? 0 : doubled ? -1 : 1, uy = vertical ? (doubled ? -1 : 1) : 0;
                        const float amount[] = {1,0.75f,-0.5f,0,0,0,-0.5f,-0.5f};
                        float m[4] = {dx*amount[edge-15],dy*amount[edge-15],0,1};
                        if (edge == 19) m[0] = -10000;
                        if (edge == 20) { m[0] = -dy/2; m[1] = dx/2; }
                        // For (16,0), try (8,24), (48,0) and (12,8). Rotate with the fixture.
                        if (motion == crossingMotion) { m[0] = (dx-3*dy)/2; m[1] = (dy+3*dx)/2; }
                        if (motion == fasterMotion) { m[0] = 3*dx; m[1] = 3*dy; }
                        if (motion == modestTurn) { m[0] = 3*dx/4-dy/2; m[1] = 3*dy/4+dx/2; }
                        // For (4,0), both (2,4) and (8,0) are within 4.5 pixels.
                        // Neither agrees more closely than a stop. Keep (3,2).
                        if (slow && motion == crossingMotion) { m[0] = dx/2-dy; m[1] = dy/2+dx; }
                        if (slow && motion == fasterMotion) { m[0] = 2*dx; m[1] = 2*dy; }
                        for (int step = 1; step <= 2; ++step)
                            [inputs[2] replaceRegion:MTLRegionMake2D(bx+ux*step,by+uy*step,1,1) mipmapLevel:0 withBytes:near_ bytesPerRow:16];
                        [inputs[3] replaceRegion:MTLRegionMake2D(bx+ux,by+uy,1,1) mipmapLevel:0 withBytes:m bytesPerRow:16];
                        const int sx[] = {ux,-uy,-ux,uy}, sy[] = {uy,ux,-uy,-ux};
                        for (int i = 1; i < flanks; ++i) {
                            const MTLRegion tap = MTLRegionMake2D(bx+sx[i],by+sy[i],1,1);
                            if (mixed && i == flanks-1) { m[0] = dx; m[1] = dy; }
                            [inputs[2] replaceRegion:tap mipmapLevel:0 withBytes:near_ bytesPerRow:16];
                            [inputs[3] replaceRegion:tap mipmapLevel:0 withBytes:m bytesPerRow:16];
                        }
                    } else if (edge != 9) [inputs[2] replaceRegion:MTLRegionMake2D(bx+1,by,1,1) mipmapLevel:0 withBytes:near_ bytesPerRow:16];
                }
                float landed[4] = {wall ? surface : 0.003f,0,0,1};
                [inputs[2] replaceRegion:MTLRegionMake2D(bx,by,1,1) mipmapLevel:0
                               withBytes:landed bytesPerRow:sizeof landed];
            }
            if (history) {
                if (history == 2) inputs[5] = field(dev,aw,ah,-10000,0,0);
                else k.flags |= 1024u;
                if (history == 3) inputs[3] = field(dev,R,R,-dx,-dy,0);
            }
            if (road) {
                // Smooth ground under a passing wheel. Its half-step stays clear of both +/-4 samples.
                int rx = x*R/side, ry = y*R/side;
                float up[4] = {0.96f*depth0,0,0,1}, down[4] = {1.04f*depth0,0,0,1};
                [inputs[2] replaceRegion:MTLRegionMake2D(rx,ry-4,1,1) mipmapLevel:0 withBytes:up bytesPerRow:16];
                [inputs[2] replaceRegion:MTLRegionMake2D(rx,ry+4,1,1) mipmapLevel:0 withBytes:down bytesPerRow:16];
            }
            id<MTLTexture> level = field(dev,R,R,dx,dy,surface);
            // Slope occupies 32x18 eight-word slots, followed by the lower-half road mask.
            enum { slopeBase = 4*R*R+4+64, cells = 32*18 };
            const size_t count = slopeBase + 8*cells + (side*(side-side/2)+3)/4;
            id<MTLBuffer> keys = [dev newBufferWithLength:count*sizeof(uint32_t) options:MTLResourceStorageModeShared];
            assert(keys);
            uint32_t *words = keys.contents;
            memset(words, 0, count*sizeof *words);
            if (full && backdrop && (!wall || shine)) {
                // Opposite gains can make identical unlit white taps disagree by 13–85 codes.
                const float slope = !shine ? -0.1f : (shine & 1 ? -1.0f : 1.0f) * (shine <= 2 ? 0.1f : 0.5f);
                for (int i = 0; i < cells; ++i)
                    memcpy(&words[slopeBase + 8*i + (vertical ? 6 : 5)], &slope, sizeof slope);
            }
            for (int hole = 0; hole <= !edge; ++hole)
            for (int cut = 0; cut <= 1; ++cut) {
                for (int i = 0; i < R*R; ++i) words[i] = !hole;
                // Inject counts at and just below the strict cut boundary.
                words[2*R*R] = words[2*R*R+1] = 100;
                words[2*R*R+2] = FG_CUT_PCT - cut;
                id<MTLCommandBuffer> cb = [queue commandBuffer];
                id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
                [c setComputePipelineState:backdrop && !road ? plain : pipe];
                [c setBytes:&k length:sizeof k atIndex:0]; { const uint32_t from = 0; [c setBytes:&from length:4 atIndex:4]; }
                [c setBuffer:keys offset:0 atIndex:1];
                for (int i = 0; i < 6; ++i) [c setTexture:inputs[i] atIndex:i];
                [c setTexture:level atIndex:6]; [c setTexture:level atIndex:7]; [c setTexture:out atIndex:8];
                [c setTexture:inputs[0] atIndex:9]; { const uint32_t none=0; [c setBytes:&none length:4 atIndex:2]; }
                [c dispatchThreadgroups:MTLSizeMake(side/8,side/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
                [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
                if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return 1; }
                uint8_t p[4];
                [out getBytes:p bytesPerRow:4 fromRegion:MTLRegionMake2D(x,y,1,1) mipmapLevel:0];
                // A cut or contradictory A motion takes B. A hole or a confirmed moving edge takes A.
                // Missing, stationary and slightly opposing motion keep the usual blend.
                // -0.25 against +4 gives softA=0.875, so A contributes 7/15, or 119 codes.
                // A flat background must not erase a moving part. A static letter must stay.
                // Stale depth at A (8) takes B. Without a foreground neighbor in B (9), blend normally.
                // Over a road with a separate HUD, keep the moving part (12), protect the ground
                // at matching depth (13), and preserve a distinct static marking (14).
                int expected = glyph ? (edge == 21 ? 255 : 0) : letter ? 85 : cut || edge == 2 || edge == 8 || edge == 13 ? 0 : hole || edge == 1 || backdrop || edge == 15 || edge == 16 ? 255
                    : edge == 5 ? 119 : 128;
                if ((mixed || motion == modestTurn) && !cut) expected = 255;
                const BOOL conflict = !cut && !mixed && (motion == crossingMotion || motion == fasterMotion);
                if (conflict) ++conflicts;
                if (history == 3 && !letter) expected = 0;
                int tolerance = cut ? 0 : 1;
                if (abs(p[0]-expected) > tolerance || p[1] != (glyph ? expected : 255) ||
                    abs(p[2]-expected) > tolerance || p[3] != 255) {
                    if (conflict && ++missed > 1) continue;
                    if (motion || flanks > 1) NSLog(@"near neighbors %d mixed %d motion %d speed %d expected %d", flanks, mixed, motion, speed, expected);
                    NSLog(@"A %dx%d output %d vertical %d hole %d cut %d variant %d edge %d light %d history %d got %d %d %d %d",
                        aw,ah,side,vertical,hole,cut,variant,edge,shine,history,p[0],p[1],p[2],p[3]);
                    if (!conflict) return 1;
                }
            }
        }
        if (camera && !full && (!camera_step(dev, queue, lib, NO, 0) || !camera_step(dev, queue, lib, YES, 0) ||
                                !camera_step(dev, queue, lib, NO, 2.0f) || !camera_step(dev, queue, lib, YES, 0.6f))) return 1;
        }
        NSLog(@"Crossing or fast foreground neighbors: %d of %d midpoint and fixed glyph checks passed", conflicts-missed, conflicts);
        if (!conflicts || missed) return 1;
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
enum { DW = 1280, DH = 720, OW = 1920, OH = 1080, KEYW = 4*DW*DH + 4 + 64, ROADW = 32*18*8 + OW*(OH - OH/2)/4, HELD = 1024 + 768*480 + 240*81*12 };
// fg-night.sh also uses 960 x 540. Extra groups in mvfg_edges and mvfg_keys_a
// would write tile notes into the next row, even if the pixel passes clip.
enum { GX = (DW+7)/8, GY = (DH+7)/8, TX = (DW+63)/64, TY = (DH+63)/64 };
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
struct maker { id<MTLDevice> dev; id<MTLTexture> prior[2], latest[2]; id<MTLCommandQueue> queue; id<MTLLibrary> lib; id<MTLBuffer> keys, held[2]; int now; BOOL road; __strong id<MTLComputePipelineState> pipe[22];
    BOOL basicOnly;
    id<MTLBuffer> coverage;
    __strong id<MTLComputePipelineState> parts[3];
};
static int lamp = 2; // (fg-night.sh runs the drive without it as well)
static BOOL cabin = YES; // (and fg-seat.sh without this one and with the values v0.1.7 had for these)
static int shade = 2, traffic = 2;
static int mirror_enabled = 1;
static int glass_enabled = -1;
static BOOL ready(struct maker *m, id<MTLDevice> dev, id<MTLCommandQueue> queue, BOOL road) {
    static NSString *names[22] = { @"mvfg_prep", @"mvfg_keys", @"mvfg_scatter", @"mvfg_tiled", @"mvfg_resolve_sdr", @"mvfg_resolve", @"mvfg_cut", @"mvfg_steps", @"mvfg_keys_a", @"mvfg_scatter_a",
        @"mvfg_light_sdr", @"mvfg_light", @"mvfg_slope", @"mvfg_slope_fill", @"mvfg_ground", @"mvfg_lit", @"mvfg_tones", @"mvfg_calm", @"mvfg_memory", @"mvfg_road", @"mvfg_long", @"mvfg_edges" };
    NSError *err = nil; MTLCompileOptions *opts = [MTLCompileOptions new];
    opts.preprocessorMacros = @{@"STABLE_FG": @1, @"FILL_FG": @1, @"CUT_PCT": @(FG_CUT_PCT), @"CUT_LOG_FG": @0, @"RIM_FG": @1, @"EDGE_FG": @1, @"CAMERA_FG": @1, @"PLANE_FG": @1, @"LIGHT_FG": @1,
                                @"SLOPE_FG": @(road), @"ROAD_FG": @(road), @"LEFT_FG": @(road), @"HALO_FG": @(road), @"DETAIL_FG": @(road), @"SHADE_FG": @(road ? shade : 0), @"LAMP_FG": @(road ? lamp : 0), @"GLASS_FG": @(glass_enabled < 0 ? cabin : glass_enabled), @"MIRROR_FG": @(mirror_enabled), @"CABIN_FG": @(cabin), @"TRAFFIC_FG": @(traffic)};
    if (m->basicOnly) {
        NSMutableDictionary *defs = [opts.preprocessorMacros mutableCopy];
        defs[@"MVFG_BASIC_ONLY"] = @1;
        opts.preprocessorMacros = defs;
    }
    for (int h=0; h<2; ++h) { m->prior[h]=nil; m->latest[h]=nil; }
    m->dev = dev; m->queue = queue; m->road = road; m->now = 0; m->lib = [dev newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE] options:opts error:&err];
    if (!m->lib) { NSLog(@"%@", err); return NO; }
    if (!road && [m->lib newFunctionWithName:@"mvfg_road"]) { NSLog(@"the source turns its own switches on: VICTORY_FRAMEGEN_ROAD=0 would not be the generator without them"); return NO; }
    for (int i = 0; i < (road ? 22 : 12); ++i) if (!(m->pipe[i] = [dev newComputePipelineStateWithFunction:[m->lib newFunctionWithName:names[i]] error:&err])) { NSLog(@"%@: %@", names[i], err); return NO; }
    m->keys = [dev newBufferWithLength:(KEYW + ROADW + GX*GY*8)*4 options:MTLResourceStorageModePrivate];
    for (int i = 0; i < 2; ++i) {
        m->held[i] = [dev newBufferWithLength:HELD*4 options:MTLResourceStorageModeShared];
        if (!m->held[i]) return NO;
        memset(m->held[i].contents, 0, 4);
    }
    return m->keys != nil;
}
static uint8_t *make(struct maker *m, struct shot a, struct shot b, uint32_t flags) {
    // (4: the picture in three parts, by rows of groups, as the bridge makes it.)
    static const int ROAD[13][3] = { {7,0,-1}, {1,6,21}, {14,2,8}, {3,12,9}, {13,-1,-1}, {15,4,-1}, {16,4,-1}, {17,-1,-1}, {18,-1,-1}, {19,-1,-1}, {20,-1,-1}, {10,-1,-1}, {4,-1,-1} };
    static const int PART[13][2] = { [5] = {0,30}, [6] = {30,37}, [12] = {67,68} };
    static const int PLAIN[10][3] = { {0,-1,-1}, {6,-1,-1}, {7,-1,-1}, {1,-1,-1}, {2,-1,-1}, {8,-1,-1}, {9,-1,-1}, {3,-1,-1}, {4,-1,-1}, {10,-1,-1} };
    static const int GROUPS[22][3] = { {GX,GY,8}, {GX,GY,8}, {GX,GY,8}, {TX,TY,16}, {240,135,8}, {240,135,8}, {TX,TY,8}, {2,1,16}, {GX,GY,8}, {GX,GY,8}, {240,68,8}, {240,68,8},
                                       {32,18,8}, {1,1,16}, {1,1,16}, {30,11,8}, {1,1,16}, {30,11,8}, {96,60,8}, {240,68,8}, {240,68,8}, {GX,GY,8} };
    struct fg_k k = { .rsz={DW,DH}, .rsz_a={DW,DH}, .osz={OW,OH}, .vscale={1,1}, .vscale_a={1,1}, .t=0.5f, .flags=flags, .nearp=NEARP, .farp=FARP };
    id<MTLTexture> prev = m->prior[m->now];
    if (prev && m->latest[m->now] == a.picture && prev != a.picture && prev != b.picture &&
        m->road && (flags & (512u|1024u)) == 512u && prev.width == a.picture.width &&
        prev.height == a.picture.height && prev.pixelFormat == a.picture.pixelFormat) k.pad = 1;
    id<MTLTexture> (^scratch)(int, int, MTLPixelFormat) = ^(int w, int h, MTLPixelFormat f) {
        MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
        d.storageMode = MTLStorageModeShared; d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite; return [m->dev newTextureWithDescriptor:d]; };
    id<MTLTexture> out = scratch(OW, OH, MTLPixelFormatRGBA8Unorm);
    id<MTLCommandBuffer> cb = [m->queue commandBuffer];
    id<MTLComputeCommandEncoder> c = [cb computeCommandEncoderWithDispatchType:m->road ? MTLDispatchTypeConcurrent : MTLDispatchTypeSerial];
    [c setBytes:&k length:sizeof k atIndex:0]; [c setBuffer:m->keys offset:0 atIndex:1]; [c setBuffer:m->held[m->now] offset:0 atIndex:2]; m->now ^= 1; [c setBuffer:m->held[m->now] offset:0 atIndex:3];
    id<MTLTexture> bound[9] = { a.picture, b.picture, b.depth, b.move, a.depth, a.move, scratch(DW, DH, MTLPixelFormatRGBA16Float), scratch(DW, DH, MTLPixelFormatRGBA16Float), out };
    for (int i = 0; i < 9; ++i) [c setTexture:bound[i] atIndex:i];
    [c setTexture:k.pad ? prev : a.picture atIndex:9];
    for (int s = 0; s < (m->road ? 13 : 10); ++s) {
        if (s) [c memoryBarrierWithScope:MTLBarrierScopeTextures | MTLBarrierScopeBuffers];
        for (int i = 0; i < 3; ++i) {
            int pass = (m->road ? ROAD : PLAIN)[s][i];
            if (pass < 0 || (pass == 10 && !(flags & 512))) continue;
            // As in fg_generate, both specialized SDR kernels overwrite flags.
            if (pass == 10 && flags != 513) pass = 11;
            // Two upper passes use the same rows, separated by the existing
            // barrier. The lower pass starts at the exact midpoint, row 540.
            if (pass == 4 && m->coverage && flags == 513) {
                const uint32_t from = s == 12 ? OH/2 : 0;
                [c setBytes:&from length:sizeof from atIndex:4];
                if (s != 12) [c setBuffer:m->coverage offset:0 atIndex:5];
                [c setComputePipelineState:m->parts[s == 5 ? 0 : s == 6 ? 1 : 2]];
                [c dispatchThreadgroups:MTLSizeMake((OW+7)/8, (OH/2+7)/8, 1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
                continue;
            }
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
    m->prior[m->now] = (flags & 512u) && cb.status == MTLCommandBufferStatusCompleted ? a.picture : nil;
    m->latest[m->now] = b.picture;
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
// Is the moving post really between A and B? Compare against the exact CPU raster
// at a sparse grid. Where the target lies outside the range of both endpoints,
// neither repeating a picture nor a screen-space blend can pass.
static int post_red(const struct scene *s, float at, int x, int y) {
    float red = 0;
    for (int i = 0; i < 9; ++i) {
        float c[3], z;
        look(s, at, (x+(i%3+0.5f)/3-0.5f*OW)/(0.5f*OW), (y+(i/3+0.5f)/3-0.5f*OH)/(0.5f*OW), c, &z);
        red += c[0]/9;
    }
    return (int)(255*fminf(red*s->light,1)+0.5f);
}
static void score_midpoint(const struct scene *s, int n, const uint8_t *p, const uint8_t *want, int *eligible, int *hit) {
    for (int y = 8; y < 860; y += 16) for (int x = 8; x < OW; x += 16) {
        if (!post_at(s,(n+0.5f)*STEP,x,y)) continue;
        const int a = post_red(s,n*STEP,x,y), b = post_red(s,(n+1)*STEP,x,y);
        const int i = 4*(y*OW+x), target = want[i];
        if (a < target+40 || b < target+40) continue;
        ++*eligible;
        if (abs(p[i]-target) <= 16) ++*hit;
    }
}
// The lower camera and the second wall give the cut detector a different depth field.
static const struct scene cut_scene = { {0.16f, 0.17f, 0.20f}, 731, 0.8f, 0.9f, 2.9f, 2.9f, 0 };
static BOOL drive(id<MTLDevice> dev, id<MTLCommandQueue> queue) {
    int eligible = 0, hit = 0;
    static const struct scene plain = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 0 }, text = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 1 },
                              bridge = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 0, 100 + 15.5f*STEP + 4 };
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
                if (road) score_midpoint(&plain, n, p, want, &eligible, &hit);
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
    struct shot b = take(dev, &cut_scene, 0), c = take(dev, &cut_scene, STEP), e = take(dev, &text, 0), f = take(dev, &text, STEP);
    uint8_t *newer = paint(&cut_scene, 0), *want = paint(&text, 0.5f*STEP);
    for (int road = 0; road <= 1; ++road) {
        // Poison the old light history. A later pair may otherwise re-use the peak
        // and the shade counters even though the cut itself displayed B exactly.
        enum { BOUNDS = 816 + 2*81, SUNNY = 1022, CELLS = 240*81, RAW = 1024 + 768*480 + 3*CELLS };
        if (road) {
            // Poison the destination too. Its car bounds may still describe
            // two frames ago when the first unlinked pair reuses it.
            uint32_t *next = m[road].held[m[road].now ^ 1].contents;
            next[BOUNDS] = next[BOUNDS+1] = next[BOUNDS+2] = 0xfeedu;
            uint32_t *old = m[road].held[m[road].now].contents;
            if (!old[0]) { NSLog(@"no prior ground for cut test"); return NO; }
            const float peak = 5.5f;
            memcpy(old + SUNNY,&peak,sizeof peak);
            for (int j = 0; j < CELLS; ++j) old[RAW+3*j] |= 15u << 8;
        }
        uint8_t *at_cut = make(&m[road], a, b, 513);
        if (road && at_cut) {
            const uint32_t *now = m[road].held[m[road].now].contents;
            unsigned stale = 0;
            for (int j = 0; j < CELLS; ++j) stale += (now[RAW+3*j] & 0xf00u) != 0;
            if (now[BOUNDS] > 240 || now[BOUNDS+1] > 240 || now[BOUNDS+2] >= 81) {
                NSLog(@"road cut kept stale car bounds %u/%u/%u",now[BOUNDS],now[BOUNDS+1],now[BOUNDS+2]);
                ok = NO;
            }
            if (now[1] || now[SUNNY] || stale) {
                NSLog(@"road cut kept age %u, peak bits %x, shade in %u cells",now[1],now[SUNNY],stale);
                ok = NO;
            }
        }
        uint8_t *after = make(&m[road], b, c, 513), *first = make(&fresh[road], e, b, 513), *alone = make(&fresh[road], b, c, 513);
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
    NSLog(@"Moving post within 16 levels of midpoint at %d of %d samples where both endpoints miss by at least 40",hit,eligible);
    if (eligible < 100 || 2*hit < eligible) { NSLog(@"Missing intermediate post positions"); ok = NO; }
    NSLog(@"drive, mean levels off without the road's memory and with it: behind the bumper %.1f, %.1f; with the shadow of a bridge across it %.1f, %.1f; beside it %.1f, %.1f; near posts %.1f, %.1f; the wall they uncover %.1f, %.1f; text %.1f, %.1f",
          strip[0], strip[1], under[0], under[1], side[0], side[1], post[0], post[1], open_[0], open_[1], words[0], words[1]);
    if (!(strip[0] > 12 && strip[1] < 11 && side[0] > 5.8 && side[1] < 5.3)) { NSLog(@"the road the car hides is not better with its memory than without"); ok = NO; }
    if (!(under[0] > 9.5 && under[1] < 7)) { NSLog(@"a shadow across the road stops at the edge of the strip behind the car"); ok = NO; }
    // (A post that passes in front of the road stays whole: 3.4 with the road's memory before that was asked for.)
    if (!(post[0] > 7 && post[1] < 1 && open_[1] < 1 && words[1] < 0.5)) { NSLog(@"posts, what they uncover or text are off"); ok = NO; }
    return ok;
}
// Exercise the compiler fallback and the optimized dispatch on identical
// pictures and history. A reset and missing HUD must leave the mask alone.
static BOOL quick_resolve(id<MTLDevice> dev, id<MTLCommandQueue> queue) {
    struct maker base = {0}, split = {0};
    base.basicOnly = YES;
    if (!ready(&base, dev, queue, YES) || !ready(&split, dev, queue, YES)) return NO;
    NSString *names[] = {@"mvfg_resolve_quick", @"mvfg_resolve_above", @"mvfg_resolve_below"};
    for (int i=0; i<3; ++i) {
        id<MTLFunction> f = [split.lib newFunctionWithName:names[i]];
        NSError *err = nil;
        if (!f || [base.lib newFunctionWithName:names[i]] ||
            !(split.parts[i] = [dev newComputePipelineStateWithFunction:f error:&err])) {
            NSLog(@"unexpected resolve pipeline %@: %@", names[i], err); return NO;
        }
    }
    // Poison each byte and the four excess rows of the last threadgroup.
    enum { ACTIVE = OW*(OH/2), BYTES = OW*((OH/2+7)/8)*8 };
    split.coverage = [dev newBufferWithLength:BYTES options:MTLResourceStorageModeShared];
    if (!split.coverage) return NO;
    uint8_t *mask = split.coverage.contents;
    const struct scene road = {{0.42f,0.40f,0.37f}, 100,1,2.1f,6,0,0};
    struct shot a = take(dev, &road, 0);
    int quick = 0, full = 0;
    for (int n=0; n<22; ++n) @autoreleasepool {
        struct shot b = take(dev, n < 18 ? &road : &cut_scene, (n+1)*STEP);
        const uint32_t flags = n == 19 ? 513u|1024u : n == 20 ? 1u : 513u;
        const int prevQuick = quick, prevFull = full;
        memset(mask, 0xcd, BYTES);
        uint8_t *p = make(&base,a,b,flags), *q = make(&split,a,b,flags);
        if (!p || !q) { free(p); free(q); return NO; }
        for (int i=0; i<BYTES; ++i) {
            if (flags == 513 && i < ACTIVE) {
                if (mask[i] == 1) { ++quick; continue; }
                if (mask[i] == 0) { ++full; continue; }
            } else if (mask[i] == 0xcd) continue;
            NSLog(@"resolve pair %d mask byte %d = %u", n,i,mask[i]); free(p); free(q); return NO;
        }
        // Every ordinary moving pair must exercise both paths. A cut
        // can be wholly handled by the quick pass.
        if (n < 18 && (prevQuick == quick || prevFull == full)) {
            NSLog(@"resolve pair %d missed one upper path", n);
            free(p); free(q); return NO;
        }
        if (memcmp(p,q,OW*OH*4)) {
            int i=0; while (p[i] == q[i]) ++i;
            NSLog(@"resolve pair %d RGBA byte %d differs (%u, %u)", n,i,p[i],q[i]);
            free(p); free(q); return NO;
        }
        free(p); free(q); a=b;
    }
    printf("Resolve matched 22 pairs, upper pixels %d quick and %d full\n",quick,full);
    return quick > 0 && full > 0;
}
int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [dev newCommandQueue];
        return queue && drive(dev,queue) && quick_resolve(dev,queue) ? 0 : 1;
    }
}
OBJC
} | xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/fg-drive"
"$tmp/fg-drive"
echo 'FG motion checks passed'
