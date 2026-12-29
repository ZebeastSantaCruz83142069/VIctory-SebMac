#!/bin/sh
# Use the offscreen Metal scene from ZverDVD 098a8d38 (GPL-3.0-or-later).
# Two attachments, depth and overlapping geometry, including partial tiles.
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cat > "$tmp/t.m" <<'TEST'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
typedef unsigned long long u64;
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "tile-image: line %d: %s\n", __LINE__, #x); return 1; } } while (0)
int main(void)
{
    @autoreleasepool {
        id<MTLDevice> d = MTLCreateSystemDefaultDevice();
        CHECK(d);
        NSError *e = nil;
        id<MTLLibrary> l = [d newLibraryWithSource:@"#include <metal_stdlib>\nusing namespace metal; struct O{float4 p[[position]];uint i[[flat]];};"
            "vertex O v(uint v[[vertex_id]],uint i[[instance_id]]){uint h=i*2654435761u;float2 c=float2(h&1023,h>>10&1023)/512-1;O o;"
            "o.p=float4(c+float2(v&1,v>>1)*.05,float(h>>20&255)/256,1);o.i=i+1;return o;}"
            "struct T{uint2 a[[color(0)]];float4 b[[color(1)]];};"
            "fragment T f(O o[[stage_in]]){return T{uint2(o.i,uint(o.p.x)),float4(fract(o.p.xyz/64),.25)};}" options:nil error:&e];
        MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
        pd.vertexFunction = [l newFunctionWithName:@"v"]; pd.fragmentFunction = [l newFunctionWithName:@"f"];
        pd.colorAttachments[0].pixelFormat = MTLPixelFormatRG32Uint; pd.colorAttachments[1].pixelFormat = MTLPixelFormatRGBA16Float;
        pd.colorAttachments[1].blendingEnabled = YES; pd.colorAttachments[1].sourceRGBBlendFactor = MTLBlendFactorSourceAlpha;
        pd.colorAttachments[1].destinationRGBBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
        pd.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
        id<MTLRenderPipelineState> ps = [d newRenderPipelineStateWithDescriptor:pd error:&e];
        CHECK(ps);
        MTLDepthStencilDescriptor *dd = [MTLDepthStencilDescriptor new];
        dd.depthCompareFunction = MTLCompareFunctionLess; dd.depthWriteEnabled = YES;
        id<MTLDepthStencilState> ds = [d newDepthStencilStateWithDescriptor:dd];
        id<MTLCommandQueue> q = [d newCommandQueue];
        enum { W = 333, H = 190 };
        id<MTLBuffer> out[3][2];
        for (int s = 0; s < 3; s++) {
            MTLRenderPassDescriptor *p = [MTLRenderPassDescriptor new];
            id<MTLTexture> c[2];
            for (int i = 0; i < 3; i++) {
                MTLTextureDescriptor *t = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:i == 0 ? MTLPixelFormatRG32Uint : i == 1 ? MTLPixelFormatRGBA16Float : MTLPixelFormatDepth32Float
                                                                                             width:W height:H mipmapped:NO];
                t.usage = MTLTextureUsageRenderTarget; t.storageMode = MTLStorageModePrivate;
                id<MTLTexture> x = [d newTextureWithDescriptor:t];
                if (i < 2) { c[i] = x; p.colorAttachments[i].texture = x; p.colorAttachments[i].loadAction = MTLLoadActionClear; p.colorAttachments[i].storeAction = MTLStoreActionStore; }
                else { p.depthAttachment.texture = x; p.depthAttachment.loadAction = MTLLoadActionClear; p.depthAttachment.clearDepth = 1; }
            }
            if (s) { p.tileWidth = s == 1 ? 16 : 32; p.tileHeight = 16; }
            id<MTLCommandBuffer> b = [q commandBuffer];
            id<MTLRenderCommandEncoder> r = [b renderCommandEncoderWithDescriptor:p];
            [r setRenderPipelineState:ps]; [r setDepthStencilState:ds];
            [r drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4 instanceCount:5000];
            [r endEncoding];
            id<MTLBlitCommandEncoder> x = [b blitCommandEncoder];
            for (int i = 0; i < 2; i++) {
                out[s][i] = [d newBufferWithLength:W * H * 8 options:MTLResourceStorageModeShared];
                [x copyFromTexture:c[i] sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(W, H, 1)
                          toBuffer:out[s][i] destinationOffset:0 destinationBytesPerRow:W * 8 destinationBytesPerImage:W * H * 8];
            }
            [x endEncoding]; [b commit]; [b waitUntilCompleted];
            CHECK(b.status == MTLCommandBufferStatusCompleted && !b.error);
        }
        unsigned drawn = 0;
        for (int i = 0; i < W * H; i++) drawn += ((const u64 *)out[0][0].contents)[i] != 0;
        CHECK(drawn > W * H / 2);
        for (int s = 1; s < 3; s++) for (int i = 0; i < 2; i++) CHECK(!memcmp(out[0][i].contents, out[s][i].contents, W * H * 8));
        printf("tile-image: ok (%u pixels drawn, the same with every size)\n", drawn);
    }
    return 0;
}
TEST
clang -fobjc-arc -Wall -Werror -framework Foundation -framework Metal "$tmp/t.m" -o "$tmp/t"
"$tmp/t"
