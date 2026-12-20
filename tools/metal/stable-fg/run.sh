#!/bin/sh
# Use the production passes on a deliberately colliding field. All motion
# samples have equal depth and speed. At pixel (4,4), sources 3 and 5
# land exactly on it. Source 5 wins, regardless of scheduling.
set -eu
cd "$(dirname "$0")/../../.."
bin=$(mktemp -t stable-fg)
trap 'unlink "$bin"' EXIT
{
echo '#import <Foundation/Foundation.h>'
echo '#import <Metal/Metal.h>'
echo '#include <assert.h>'
sed -n '/^static const char \*MVFG_SOURCE =/,/^    "}\\n";/p' tools/macos/metal-bridge.sh
cat <<'TEST'
int main(void) { @autoreleasepool {
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[dev newCommandQueue];
    NSError *err=nil;
    MTLCompileOptions *opts=[MTLCompileOptions new];
    for (int stable=0; stable<=1; stable++) {
        opts.preprocessorMacros=@{@"STABLE_FG":@(stable)};
        id<MTLLibrary> lib=[dev newLibraryWithSource:@(MVFG_SOURCE) options:opts error:&err];
        if (!lib) { NSLog(@"%@",err); return 1; }
        if (!stable) continue;
        NSArray *names=@[@"mvfg_keys",@"mvfg_scatter",@"mvfg_tiled"];
        id<MTLComputePipelineState> ps[3];
        for(int i=0;i<3;i++){
            ps[i]=[dev newComputePipelineStateWithFunction:[lib newFunctionWithName:names[i]] error:&err];
            if(!ps[i]) { NSLog(@"%@",err); return 1; }
        }
        enum {W=72,H=72};
        MTLTextureDescriptor *td=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float width:W height:H mipmapped:NO];
        td.usage=MTLTextureUsageShaderRead|MTLTextureUsageShaderWrite;
        td.storageMode=MTLStorageModeShared;
        id<MTLTexture> dil=[dev newTextureWithDescriptor:td], lvl=[dev newTextureWithDescriptor:td];
        __fp16 data[H][W][4]={0};
        for(int y=0;y<H;y++)for(int x=0;x<W;x++){
            data[y][x][0]=x==5?-2:2; data[y][x][2]=0.5; data[y][x][3]=1;
        }
        [dil replaceRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0 withBytes:data bytesPerRow:W*8];
        id<MTLBuffer> keys=[dev newBufferWithLength:W*H*8 options:MTLResourceStorageModeShared];
        uint32_t k[16]={W,H,W,H,W,H,0,0,0,0,0x3f000000};
        for(int n=0;n<32;n++){
            memset(keys.contents,0,W*H*8);
            id<MTLCommandBuffer> cb=[queue commandBuffer];
            id<MTLComputeCommandEncoder> c=[cb computeCommandEncoder];
            [c setBytes:k length:sizeof(k) atIndex:0]; [c setBuffer:keys offset:0 atIndex:1];
            [c setTexture:dil atIndex:6]; [c setTexture:lvl atIndex:7];
            for(int i=0;i<3;i++){
                int g=i==2?2:9, t=i==2?16:8;
                [c setComputePipelineState:ps[i]];
                [c dispatchThreadgroups:MTLSizeMake(g,g,1) threadsPerThreadgroup:MTLSizeMake(t,t,1)];
                [c memoryBarrierWithScope:MTLBarrierScopeTextures|MTLBarrierScopeBuffers];
            }
            [c endEncoding]; [cb commit]; [cb waitUntilCompleted];
            assert(cb.status==MTLCommandBufferStatusCompleted);
            [lvl getBytes:data bytesPerRow:W*8 fromRegion:MTLRegionMake2D(0,0,W,H) mipmapLevel:0];
            for(int y=0;y<H;y++) {
                assert(data[y][4][0]==-2 && data[y][4][2]==0.5);
                assert(data[y][3][0]==2 && data[y][70][0]==2);
            }
        }
    }
    puts("PASS: both shader variants compiled, 32 repeat runs including partial tiles");
} }
TEST
} | clang -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$bin"
"$bin"
