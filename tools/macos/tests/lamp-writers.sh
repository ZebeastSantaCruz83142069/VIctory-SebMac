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
#include <errno.h>
#include <unistd.h>
typedef unsigned long long u64;
static id<MTLDevice> device;
static id<MTLComputePipelineState> bm_pipe[4];
static dispatch_queue_t bm_queue;
""" + part('static const char *BLINK_SOURCE =','static int blink_on(void)\n{') + part('enum { LC_PIPES', 'static os_unfair_lock lc_lock') + 'static int lc_role(u64 h) {return h==1 ? 1 : (h==2 || h==3) ? 2 : 0;}\n' + part('struct lc_report {','struct lc_draw') + part('static int lc_line(', '    return buffer.contents;\n}') + r"""
    return buffer.contents;
}
int main(int argc, char **argv) { @autoreleasepool {
  const unsigned starts=argc>1, swap=argc>2;
  // Cover the capacity check, a full-size record and the terminal newline.
  char line[192 + LC_BINDS*40];
  memset(line,'a',sizeof line);
  FILE *f = tmpfile();
  if (!f || lc_line(fileno(f),line,sizeof line,sizeof line) || lc_line(fileno(f),line,sizeof line,-1)) return 12;
  if (!lc_line(fileno(f),line,sizeof line,sizeof line-1)) return 13;
  if (lseek(fileno(f),0,SEEK_END)!=sizeof line || line[sizeof line-1]!='\n') return 14;
  fclose(f);
  device=MTLCreateSystemDefaultDevice(); NSError *e=nil;
  bm_queue=dispatch_queue_create("counter",DISPATCH_QUEUE_SERIAL);
  NSString *src=[[NSString stringWithUTF8String:BLINK_SOURCE] stringByAppendingString:
    @"vertex float4 toScreen(uint i [[vertex_id]]) {return float4(float2((i<<1)&2,i&2)*2.0-1.0,0,1);} fragment float4 four() {return float4(0,0,0,4.0/255.0);}"
     "fragment float4 shifted(float4 p [[position]]) {return float4(0,0,0,p.x>=640.0f ? 4.0f/255.0f : 0.0f);}"];
  id<MTLLibrary> l=[device newLibraryWithSource:src options:nil error:&e];
  if(!l){NSLog(@"%@",e); return 3;}
  bm_pipe[3]=[device newComputePipelineStateWithFunction:[l newFunctionWithName:@"blink_surface"] error:&e];
  MTLRenderPipelineDescriptor *desc=[MTLRenderPipelineDescriptor new];
  desc.vertexFunction=[l newFunctionWithName:@"toScreen"];
  desc.fragmentFunction=[l newFunctionWithName:@"four"];
  desc.colorAttachments[0].pixelFormat=MTLPixelFormatRGBA8Unorm;
  id<MTLRenderPipelineState> pipe=[device newRenderPipelineStateWithDescriptor:desc error:&e];
  desc.fragmentFunction=[l newFunctionWithName:@"shifted"];
  id<MTLRenderPipelineState> move=[device newRenderPipelineStateWithDescriptor:desc error:&e];
  if (!pipe || !move || !bm_pipe[3]){NSLog(@"%@",e);return 4;}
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
  if (!report || !holder) return 18;
  __attribute__((objc_precise_lifetime)) NSArray *resources = @[holder, depth, pipe, fence, tex, move];
  if (resources.count!=6) return 19;
  struct lc_probe test={0};
  test.pipe=lc_program(pass);
  if(!test.pipe || !depth) return 7;
  lc_sample(commands,fence,tex,holder,0);
  r=[commands renderCommandEncoderWithDescriptor:pass];
  [r waitForFence:fence beforeStages:MTLRenderStageVertex]; [r setRenderPipelineState:pipe];
  if (lc_checkpoint(r,&test,report,holder,depth,1+starts)!=(int)starts || report->probes) return 21;
  for (int b=0;b<2;b++){
    const int replace=swap && b==1;
    [r setRenderPipelineState:(replace ? move : pipe)]; [r setDepthStencilState:depth];
    lc_begin(r,report,b+1+starts);
    [r setScissorRect:(MTLScissorRect){replace ? 0 : b*640u,0,replace ? 1280u : 640u,720}];
    [r drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    if(!lc_checkpoint(r,&test,report,holder,depth,b==0 ? 2+starts : 0)) return 8;
  }
  [r updateFence:fence afterStages:MTLRenderStageFragment];[r endEncoding];
  lc_sample(commands,fence,tex,holder,1);
  [commands commit]; [commands waitUntilCompleted];dispatch_sync(bm_queue,^{});
  if(commands.status!=MTLCommandBufferStatusCompleted){NSLog(@"%@",commands.error);return 5;}
  printf("samples %llu %llu material %u -> %u, binds %u\n",report->results[0],report->results[1],report->count[0],report->count[1],report->n);
  if (swap) {
    // Same crop histogram, same four parity counts and same whole-screen
    // M4 population. Only the spatial measurement detects the replacement.
    const uint32_t *a=lc_histogram(report,0), *b=lc_histogram(report,1);
    if (!a || !b || a[4]!=101376 || memcmp(a,b,256*sizeof(*a)) ||
        memcmp(report->bins[0],report->bins[1],4*sizeof(*a)) ||
        report->results[1]!=921600 || report->count[1]!=101376) return 23;
    return 0;
  }
  if(report->probes!=2 || report->through[0]!=1 || report->through[1]!=2) return 9;
  for(unsigned j=0;j<2;j++)for(unsigned i=0;i<4;i++)
    if(report->bins[j][i]!=25344u*(j+1)){printf("bad bin %u %u %u\n",j,i,report->bins[j][i]);return 10;}
  const uint32_t *before=lc_histogram(report,0), *after=lc_histogram(report,1);
  const uint32_t *initial=lc_histogram(report,LC_BINDS);
  if (starts ? (!initial || initial[0]!=202752 || initial[4]!=0) : initial!=NULL) return 22;
  if (!before || !after || report->overflow || report->used!=2+starts) return 15;
  if (before[0]!=101376 || before[4]!=101376 || after[4]!=202752) return 16;
  if (lc_histogram(report,2)) return 17;
  printf("alpha delta 0/-101376 4/101376, both grids complete\n");
  uint32_t *pixels=calloc(1280*720,4);
  [tex getBytes:pixels bytesPerRow:1280*4 fromRegion:MTLRegionMake2D(0,0,1280,720) mipmapLevel:0];
  for(unsigned i=0;i<1280*720;i++) if(pixels[i]!=0x04000000) return 11;
  free(pixels);
  printf("all 921600 pixels exact, 4 bins each 25344 -> 50688\n");
  if (report->count[0] || report->count[1]!=202752 || report->n!=2 || report->results[0]!=460800 || report->results[1]!=460800 || report->pipeline[0]!=1+starts || report->pipeline[1]!=2+starts) return 6;
  return 0;
} }
"""
Path(sys.argv[2]).write_text(m)
PYTHON
xcrun clang -O2 -fobjc-arc -framework Metal -framework Foundation "$tmp/test.m" -o "$tmp/test"
VICTORY_LAMP_WRITERS=1 "$tmp/test"
VICTORY_LAMP_WRITERS=1 "$tmp/test" first
VICTORY_LAMP_WRITERS=1 "$tmp/test" first swap 2>"$tmp/swap"
python3 -B - "$tmp/swap" <<'PYTHON'
from pathlib import Path
import sys
records = [line for line in Path(sys.argv[1]).read_text().splitlines() if line.startswith('victory_metal: material cells ')]
if len(records) != 2:
    raise SystemExit('missing before/after coverage grid')
header, body = records[-1].split(': ', 1)[1].split(':')
if header != 'material cells 8 1 1-2 3 921600 crop 101376 101376 outer 359424 359424':
    raise SystemExit('incorrect coverage totals')
if body.split() != [f'{i}/{2304 if i % 20 >= 10 else -2304}' for i in range(400)]:
    raise SystemExit('incorrect movement across the grid')
print('all 400 cells detected the equal-population swap')
PYTHON
