#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Two scissored draws with checkpoints between them. Check visibility
# independently from the crop and compare every stored byte.
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
python3 -B - "$(dirname "$0")/../metal-bridge.sh" "$tmp/test.m" <<'PYTHON'
from pathlib import Path
import sys
s=Path(sys.argv[1]).read_text()
def part(a,b):return s[s.index(a):s.index(b,s.index(a))]
m="""#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stddef.h>
typedef unsigned long long u64;
static id<MTLDevice> device;
static id<MTLComputePipelineState> bm_pipe[4];
static dispatch_queue_t bm_queue;
""" + part('static const char *BLINK_SOURCE =','static int blink_on(void)\n{') + part('enum { LC_PIPES', 'static os_unfair_lock lc_lock') + 'static int lc_has(u64 h) {return h==1;}\n' + part('struct lc_report {','struct lc_draw') + part('static void lc_sample(', '    return buffer.contents;\n}') + r"""
    return buffer.contents;
}
int main(void) { @autoreleasepool {
  device=MTLCreateSystemDefaultDevice(); NSError *e=nil;
  bm_queue=dispatch_queue_create("counter",DISPATCH_QUEUE_SERIAL);
  NSString *src=[[NSString stringWithUTF8String:BLINK_SOURCE] stringByAppendingString:
    @"vertex float4 toScreen(uint i [[vertex_id]]) {return float4(float2((i<<1)&2,i&2)*2.0-1.0,0,1);} fragment float4 four() {return float4(0,0,0,4.0/255.0);}"];
  id<MTLLibrary> l=[device newLibraryWithSource:src options:nil error:&e];
  if(!l){NSLog(@"%@",e); return 3;}
  bm_pipe[3]=[device newComputePipelineStateWithFunction:[l newFunctionWithName:@"blink_surface"] error:&e];
  MTLRenderPipelineDescriptor *desc=[MTLRenderPipelineDescriptor new];
  desc.vertexFunction=[l newFunctionWithName:@"toScreen"];
  desc.fragmentFunction=[l newFunctionWithName:@"four"];
  desc.colorAttachments[0].pixelFormat=MTLPixelFormatRGBA8Unorm;
  id<MTLRenderPipelineState> pipe=[device newRenderPipelineStateWithDescriptor:desc error:&e];
  if (!pipe || !bm_pipe[3]){NSLog(@"%@",e);return 4;}
  MTLDepthStencilDescriptor *ds=[MTLDepthStencilDescriptor new];
  ds.depthCompareFunction=MTLCompareFunctionAlways;ds.depthWriteEnabled=NO;
  id<MTLDepthStencilState> depth=[device newDepthStencilStateWithDescriptor:ds];
  id<MTLCommandQueue> queue=[device newCommandQueue];
  id<MTLCommandBuffer> commands=[queue commandBufferWithUnretainedReferences];
  id<MTLFence> fence=[device newFence];
  MTLTextureDescriptor *t=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:1280 height:720 mipmapped:NO];
  t.storageMode=MTLStorageModeShared;
  t.usage=MTLTextureUsageShaderRead|MTLTextureUsageRenderTarget;
  id<MTLTexture> tex=[device newTextureWithDescriptor:t];
  MTLRenderPassDescriptor *pass=[MTLRenderPassDescriptor renderPassDescriptor];
  pass.colorAttachments[0].texture=tex; pass.colorAttachments[0].loadAction=MTLLoadActionClear;
  pass.colorAttachments[0].clearColor=MTLClearColorMake(0,0,0,0); pass.colorAttachments[0].storeAction=MTLStoreActionStore;
  id<MTLRenderCommandEncoder> r=[commands renderCommandEncoderWithDescriptor:pass];
  [r updateFence:fence afterStages:MTLRenderStageFragment];[r endEncoding];
  pass.colorAttachments[0].loadAction=MTLLoadActionLoad;
  id<MTLBuffer> holder=nil;
  struct lc_report *report=lc_attach(pass,commands,8,&holder);
  struct lc_probe test={0};
  test.pipe=lc_program(pass);
  if(!test.pipe || !depth) return 7;
  lc_sample(commands,fence,tex,holder,0);
  r=[commands renderCommandEncoderWithDescriptor:pass];
  [r waitForFence:fence beforeStages:MTLRenderStageVertex]; [r setRenderPipelineState:pipe];
  for (int b=0;b<2;b++){
    [r setRenderPipelineState:pipe]; [r setDepthStencilState:depth];
    lc_begin(r,report,b+1);
    [r setScissorRect:(MTLScissorRect){b*640u,0,640,720}];
    [r drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    if(!lc_checkpoint(r,&test,report,holder,depth)) return 8;
  }
  [r updateFence:fence afterStages:MTLRenderStageFragment];[r endEncoding];
  lc_sample(commands,fence,tex,holder,1);
  [commands commit]; [commands waitUntilCompleted];dispatch_sync(bm_queue,^{});
  if(commands.status!=MTLCommandBufferStatusCompleted){NSLog(@"%@",commands.error);return 5;}
  printf("samples %llu %llu material %u -> %u, binds %u\n",report->results[0],report->results[1],report->count[0],report->count[1],report->n);
  if(report->probes!=2 || report->through[0]!=1 || report->through[1]!=2) return 9;
  for(unsigned j=0;j<2;j++)for(unsigned i=0;i<4;i++)
    if(report->bins[j][i]!=25344u*(j+1)){printf("bad bin %u %u %u\n",j,i,report->bins[j][i]);return 10;}
  uint32_t *pixels=calloc(1280*720,4);
  [tex getBytes:pixels bytesPerRow:1280*4 fromRegion:MTLRegionMake2D(0,0,1280,720) mipmapLevel:0];
  for(unsigned i=0;i<1280*720;i++) if(pixels[i]!=0x04000000) return 11;
  free(pixels);
  printf("all 921600 pixels exact, 4 bins each 25344 -> 50688\n");
  if (report->count[0] || report->count[1]!=202752 || report->n!=2 || report->results[0]!=460800 || report->results[1]!=460800 || report->pipeline[1]!=2) return 6;
  return 0;
} }
"""
Path(sys.argv[2]).write_text(m)
PYTHON
xcrun clang -O2 -fobjc-arc -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
VICTORY_LAMP_WRITERS=1 "$tmp/test"
