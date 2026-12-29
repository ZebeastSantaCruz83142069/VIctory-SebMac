#!/bin/sh
# Compile the shipping coverage, compositor and small-pass programs. Render a
# narrow band and test every output channel against a scalar coverage oracle.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <math.h>
#include <stdint.h>
#include <string.h>
typedef uint64_t u64;
static id<MTLDevice> device;
OBJC
    sed -n '/^struct vertex_input {/,/^};/p
            /^static const char \*WIRE_TEMPORAL_SOURCE =/,/^    ".*";$/p
            /^\/\/ WIRE_TEMPORAL_BEGIN/,/^\/\/ WIRE_TEMPORAL_END/p
            /^#define WIRE_OVERLAY_KIND /,/^static NTSTATUS make_graphics(/{ /^static NTSTATUS make_graphics(/!p; }
            /^static const char \*SMALL_PASS_SOURCE =/,/^}$/p' "$src"
    cat <<'OBJC'
enum { W=70, H=37, L=13, R=19 };
static id<MTLTexture> make(MTLPixelFormat format, int samples, BOOL writable) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format width:W height:H mipmapped:NO];
    if (samples > 1) d.textureType = MTLTextureType2DMultisample;
    d.sampleCount = samples;
    d.storageMode = writable ? MTLStorageModeShared : MTLStorageModePrivate;
    d.usage = MTLTextureUsageShaderRead | (writable ? MTLTextureUsageShaderWrite : MTLTextureUsageRenderTarget);
    id<MTLTexture> t = [device newTextureWithDescriptor:d]; assert(t); return t;
}
static u64 pair(float a, float b) {
    float f[] = {a,b}; u64 result; memcpy(&result, f, 8); return result;
}
static struct fw_set tracked;
static int tracking;
enum Band { VISIBLE_BAND, HIDDEN_BAND, CROSSING_BANDS, EMPTY_BAND };
static void one(id<MTLCommandQueue> q, id<MTLRenderPipelineState> ps, int packed, int reversed, enum Band band, float shift, int padded, float z, float fade, float visibility) {
    const int behind = band == HIDDEN_BAND, mixed = band == CROSSING_BANDS;
    const int left = padded ? W-6 : L, right = padded ? W : R;
    id<MTLTexture> coverage = make(MTLPixelFormatR16Float,4,NO), wires = make(MTLPixelFormatR32Float,4,NO);
    id<MTLTexture> scene = make(MTLPixelFormatDepth32Float,1,NO);
    id<MTLTexture> dst = make(packed ? MTLPixelFormatR32Uint : MTLPixelFormatRGBA16Float,1,YES);
    const uint32_t white = (16u << 27) | (256u << 18) | (256u << 9) | 256u;
    uint32_t words[W*H]; __fp16 colors[W*H][4];
    for (int i=0; i<W*H; i++) {
        words[i] = white;
        for (int c=0; c<4; c++) colors[i][c] = c == 3 ? .25f : 1;
    }
    MTLRegion all = MTLRegionMake2D(0,0,W,H);
    void *data = packed ? (void *)words : (void *)colors;
    const int pitch = W * (packed ? 4 : 8);
    [dst replaceRegion:all mipmapLevel:0 withBytes:data bytesPerRow:pitch];
    id<MTLCommandBuffer> b = [q commandBuffer];
    MTLRenderPassDescriptor *clear = [MTLRenderPassDescriptor new];
    clear.depthAttachment.texture = scene;
    clear.depthAttachment.loadAction = MTLLoadActionClear;
    clear.depthAttachment.storeAction = MTLStoreActionStore;
    clear.depthAttachment.clearDepth = mixed ? .5 : z == .5f ? ((behind == reversed) ? .9 : .1) : 0;
    [[b renderCommandEncoderWithDescriptor:clear] endEncoding];
    const int activeW = padded ? W-9 : W, activeH = padded ? H-5 : H;
    if (padded) {
        // Put the opposite depth in unused rows and columns. A padded
        // scene must give the same occlusion at its last valid texels.
        const int stride = 128;
        id<MTLBuffer> z = [device newBufferWithLength:stride*H*sizeof(float) options:MTLResourceStorageModeShared];
        assert(z);
        float *depths = z.contents;
        for (int y=0; y<H; ++y) for (int x=0; x<W; ++x)
            depths[y*stride+x] = mixed && x<activeW && y<activeH ? .5f : ((behind ^ (x>=activeW || y>=activeH)) == reversed) ? .9f : .1f;
        id<MTLBlitCommandEncoder> blit = [b blitCommandEncoder];
        [blit copyFromBuffer:z sourceOffset:0 sourceBytesPerRow:stride*4 sourceBytesPerImage:stride*H*4
                  sourceSize:MTLSizeMake(W,H,1) toTexture:scene destinationSlice:0 destinationLevel:0
           destinationOrigin:MTLOriginMake(0,0,0)];
        [blit endEncoding];
    }
    MTLRenderPassDescriptor *p = [MTLRenderPassDescriptor new];
    for (int i=0; i<2; i++) {
        p.colorAttachments[i].texture = i ? wires : coverage;
        p.colorAttachments[i].loadAction = MTLLoadActionClear;
        p.colorAttachments[i].storeAction = MTLStoreActionStore;
    }
    id<MTLRenderCommandEncoder> r = [b renderCommandEncoderWithDescriptor:p];
    [r setRenderPipelineState:ps];
    [r setVertexBytes:&z length:sizeof z atIndex:0];
    [r setScissorRect:(MTLScissorRect){left,0,right-left,H}];
    struct { float near, fade, weight, opacity; uint32_t reversed, pad[3]; } args = {.near=.1f, .fade=fade, .weight=.75f, .opacity=1, .reversed=reversed};
    [r setFragmentBytes:&args length:sizeof args atIndex:2];
    float visible[W] = {0};
    if (band != EMPTY_BAND) [r drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    if (band == VISIBLE_BAND) for (int x=left; x<right; ++x) visible[x] = visibility;
    if (mixed) {
        // The first band is behind the scene. A front band begins halfway
        // into one pixel and ends on an integer edge. Only its samples
        // may contribute, even when the resolve spans multiple pixels.
        const float front = 1.0f-z;
        const double start = left+1.5;
        [r setViewport:(MTLViewport){start,0,W-start,H,0,1}];
        [r setScissorRect:(MTLScissorRect){left+1,0,3,H}];
        [r setVertexBytes:&front length:sizeof front atIndex:0];
        [r drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        MTLSamplePosition pos[4];
        [device getDefaultSamplePositions:pos count:4];
        for (int i=0; i<4; ++i) visible[left+1] += pos[i].x >= .5f ? .25f : 0.0f;
        assert(visible[left+1] > 0 && visible[left+1] < 1);
        visible[left+2] = visible[left+3] = 1;
    }
    [r endEncoding];
    id<MTLComputeCommandEncoder> c = [b computeCommandEncoder];
    [c useResource:scene usage:MTLResourceUsageRead];
    const u64 size = W | (u64)H<<32;
    u64 o[] = {0,0,0,size,pair(1,reversed ? 1 : 0),pair(.25f,.25f),pair(.25f,0)|((u64)reversed<<32),
               pair(shift+.25f,0),pair((float)activeW/W,(float)activeH/H),0,0};
    wires_moved = pair(.25f,0);
    struct wire_sink sink = {tracked.start,tracked.capture[packed],tracked.active,tracked.layer[0]};
    const struct wire_sink *tap = tracking ? &sink : NULL;
    if (tracking) {
        memset(sink.layer.contents,0xfe,sink.layer.length);
        memset(sink.active.contents,0xfe,sink.active.length);
    }
    assert(!wire_resolve(c,coverage,wires,dst,o,tap)); // no scene depth
    o[9] = scene.gpuResourceID._impl;
    assert(!wire_resolve(nil,coverage,wires,dst,o,tap)); // an unwritten layer must not receive a serial
    o[3]++; assert(!wire_resolve(c,coverage,wires,dst,o,tap)); o[3]--;
    assert(wire_resolve(c,coverage,wires,dst,o,tap));
    [c endEncoding]; [b commit]; [b waitUntilCompleted];
    assert(!b.error && b.status == MTLCommandBufferStatusCompleted);
    [dst getBytes:data bytesPerRow:pitch fromRegion:all mipmapLevel:0];
    unsigned char seen[W*H] = {0};
    int partial = 0;
    if (tracking) {
        uint32_t *active = sink.active.contents;
        assert(active[0] <= W*H);
        for (unsigned j=1;j<=active[0];j++) {
            assert(active[j] < W*H && !seen[active[j]]);
            seen[active[j]] = 1;
        }
        MTLSamplePosition pos[4];
        [device getDefaultSamplePositions:pos count:4];
        for (int j=0;j<4;j++) if (pos[j].x>=.5f) partial |= 1<<j;
    }
    for (int i=0; i<W*H; i++) {
        const int x = i%W;
        const int next = shift < 0 ? (x ? x-1 : 0) : (x+1<W ? x+1 : W-1);
        const float w = fabsf(shift);
        const float f = .75f*((1-w)*visible[x] + w*visible[next]);
        if (tracking) {
            struct Rec { __fp16 z; uint16_t c; };
            const struct Rec *r = (const struct Rec *)sink.layer.contents+i;
            const float raw = mixed ? 1-z : z;
            const float depth = f>0 ? (reversed ? raw : 1-raw) : 0;
            const int mask = f>0 && !shift ? (mixed && x==left+1 ? partial : 15) : 0;
            assert(fabsf((float)r->z-depth)<.001f);
            assert(fabsf((float)(r->c&4095)/4095-f)<.001f);
            assert((r->c>>12)==mask);
            assert(seen[i]==(depth>0 && f>.003f));
        }
        const float mapped = (1-f)*.5f + f*.2f, want = mapped/(1-mapped);
        if (packed && f==0) assert(words[i] == white);
        if (!packed) assert(colors[i][3] == .25f);
        for (unsigned channel=0; channel<3; channel++) {
            float got = packed ? ldexpf((words[i] >> (9*channel))&511, (int)(words[i]>>27)-24) : colors[i][channel];
            if (fabsf(got-want) > .002f) {
                fprintf(stderr, "wire mismatch at %d channel %u packed=%d reversed=%d band=%d shift=%.2f got %.6f want %.6f\n",
                        i, channel, packed, reversed, band, shift, got, want);
                abort();
            }
        }
    }
}
int main(void) {
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice(); assert(device);
        id<MTLCommandQueue> q = [device newCommandQueue]; assert(q);
        assert(small_pass_pipeline());
        assert(!wire_current(0,0,0));
        wires_drawn=11; wires_depth=15; wires_since=7;
        assert(wire_current(11,15,7));
        assert(!wire_current(12,15,7) && !wire_current(11,16,7) && !wire_current(11,15,8));
        assert(!wire_pass(11,15,8,pair(.25f,0)) && !wires_split);
        assert(wire_pass(11,15,8,pair(.25f,-0.f)) && !wires_split);
        assert(wire_pass(11,15,8,pair(-.25f,0)) && wires_split);
        assert(wire_pass(11,15,8,pair(.25f,0)) && wires_split);
        assert(!wire_pass(11,16,8,pair(.25f,0)) && !wires_split);
        assert(wire_pass(11,16,8,pair(.25f,.5f)) && wires_split);
        assert(!wire_pass(11,16,9,pair(.25f,.5f)) && !wires_split);
        NSError *err=nil;
        NSString *source=@"#include <metal_stdlib>\nusing namespace metal;\n"
        "struct Out { float4 pos [[position]]; float4 tex [[user(texcoord0)]]; };\n"
        "vertex Out band(uint i [[vertex_id]], constant float &z [[buffer(0)]]) { float2 p = float2(i==1 ? 3 : -1, i==2 ? 3 : -1);"
        " return {float4(p,z,1), float4(1)}; }\n";
        id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&err];
        if (!lib) fprintf(stderr,"%s\n",err.localizedDescription.UTF8String);
        assert(lib);
        struct graphics_args p = { .colors={MTLPixelFormatR16Float, MTLPixelFormatR32Float}, .samples=4,
                                   .blend={15ull<<27,15ull<<27}, .topology=MTLPrimitiveTopologyClassTriangle };
        id<MTLFunction> vs = [lib newFunctionWithName:@"band"]; assert(vs);
        id<MTLRenderPipelineState> ps = wire_overlay_pipeline_of(vs,1,0,&p,p.err,sizeof p.err);
        if (!ps) fprintf(stderr,"%s\n",p.err);
        assert(ps && wire_overlay_fragment(0,p.err,sizeof p.err));
        assert(fw_build(&tracked,device,WIRE_RESOLVE_SOURCE,WIRE_TEMPORAL_SOURCE));
        tracked.active=[device newBufferWithLength:65537*4 options:MTLResourceStorageModeShared];
        tracked.layer[0]=[device newBufferWithLength:W*H*4 options:MTLResourceStorageModeShared];
        assert(tracked.active && tracked.layer[0]);
        for (tracking=0;tracking<2;++tracking) {
        wires_steady=wires_shifted=0;
        for (int i=0; i<32; i++) @autoreleasepool { one(q,ps,i&1,(i>>1)&1,(i>>2)&1,((i>>3)&1)*.5f,i>>4,.5f,0,1); }
        assert(wires_steady==16 && wires_shifted==16);
        // Reversed depth over clear sky, including the far plane itself.
        for (int packed=0;packed<2;packed++) @autoreleasepool {
            one(q,ps,packed,1,0,0,0,0,0,1);
            one(q,ps,packed,1,0,0,0,0,250,0);
            one(q,ps,packed,1,0,0,0,.1f/300,250,0);
            one(q,ps,packed,1,0,0,0,.1f/187.5f,250,.5f);
            one(q,ps,packed,1,0,0,0,.1f/100,250,1);
        }
        const float shifts[] = {0,.25f,-.25f,.75f};
        for (int i=0; i<32; ++i) @autoreleasepool {
            const int rev = (i>>1)&1;
            one(q,ps,i&1,rev,CROSSING_BANDS,shifts[i>>3],(i>>2)&1,rev ? .2f : .8f,0,1);
        }
        for (int i=0; i<4; ++i) @autoreleasepool {
            one(q,ps,i&1,i>>1,EMPTY_BAND,i>>1 ? -.25f : 0,0,.5f,0,1);
        }
        assert(wires_steady==36 && wires_shifted==42);
        }
        printf("wire-overlay: %d pixels passed with and without tracking, both depth conventions and distance fade, packed and float, visible, hidden, empty and mixed coverage, signed fractional shifts, padded and exact depth\n", 2*78*W*H);
    }
}
OBJC
} > "$tmp/test.m"
clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -Wall -Werror -Wno-unused-function -Wno-unused-variable \
    -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
"$tmp/test"
