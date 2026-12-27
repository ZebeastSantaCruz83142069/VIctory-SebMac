#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Only synthetic depth and light data. Use the real Metal kernels even on a
# software-capable Metal test device. Production also requires Apple family 9.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
static id<MTLDevice> device;
OBJC
sh "$here/metal-contact-rays.sh"
cat <<'OBJC'
enum { WALL, SKY, STEP, CORNER, BAD, CORNER_GAP, SAMPLES = CR_W*CR_H };
static id<MTLCommandQueue> queue;
static id<MTLFence> full, geometry;
static id<MTLBuffer> depth, points, readback, stats;
static float saved[SAMPLES*12];
static struct contact_view eye;

static unsigned run_scene(int kind, int repeats)
{
    float *z = depth.contents;
    for (int i = 0; i < SAMPLES; ++i) {
        const float v = (360.f - (8*(i/CR_W)+4.5f))/800.f;
        z[i] = 4;
        if ((kind == CORNER || kind == CORNER_GAP) && v < 0) z[i] = fminf(4,-1.f/v);
        // One missing floor tap. Its four immediate neighbors must decline
        // tracing even though the next floor tap still sees the wall.
        if (kind == CORNER_GAP && i == 71*CR_W+79) z[i] = 1000;
        if (kind == SKY) z[i] = 1000;
        if (kind == STEP && i%CR_W > 80) z[i] = 7;
        if (kind == BAD && i%CR_W >= 75 && i%CR_W <= 83)
            z[i] = (i%3 == 0) ? NAN : (i%3 == 1) ? INFINITY : 0;
    }
    for (int i = 0; i < SAMPLES*12; ++i) saved[i] = (i%2 ? -1.f : 1.f) * (.5f + (i%13)*.03125f);
    memcpy(points.contents, saved, sizeof(saved));
    memset(stats.contents, 0, 8);
    id<MTLCommandBuffer> c = [queue commandBufferWithUnretainedReferences];
    id<MTLBlitCommandEncoder> prepare = [c blitCommandEncoder];
    [prepare updateFence:full]; [prepare endEncoding];
    for (int i=0; i<repeats; ++i)
        assert(contact_encode(c,full,geometry,depth,points,eye,stats));
    id<MTLBlitCommandEncoder> copy = [c blitCommandEncoder];
    [copy waitForFence:full];
    [copy copyFromBuffer:contact_lit sourceOffset:0 toBuffer:readback destinationOffset:0 size:sizeof(saved)];
    [copy endEncoding];
    [c commit]; [c waitUntilCompleted];
    if (c.status != MTLCommandBufferStatusCompleted)
        fprintf(stderr, "contact test command failed: %s\n", c.error.localizedDescription.UTF8String);
    assert(c.status == MTLCommandBufferStatusCompleted);
    assert(!memcmp(points.contents,saved,sizeof(saved)));
    const uint32_t *hits = stats.contents;
    const float *values = readback.contents;
    unsigned shaded = 0;
    for (int i=0; i<SAMPLES; ++i) {
        float scale = values[12*i]/saved[12*i];
        assert(isfinite(scale) && scale >= .87999f && scale <= 1.00001f);
        for (int k=1; k<12; ++k) assert(fabsf(values[i*12+k]/saved[i*12+k]-scale)<.00001f);
        if (scale < .99999f) ++shaded;
    }
    // Wall and corner cover the full interior. Exclude the two columns
    // straddling the step, or the nine invalid columns plus both flanks.
    unsigned lanes = (CR_W-2)*(CR_H-2);
    if (kind == SKY) lanes = 0;
    if (kind == STEP) lanes -= 2*(CR_H-2);
    if (kind == BAD) lanes -= 11*(CR_H-2);
    if (kind == CORNER_GAP) lanes -= 5;
    assert(hits[1] <= hits[0] && hits[0] == 8u*lanes*repeats);
    if (kind == CORNER || kind == CORNER_GAP) {
        int near = 12*(71*CR_W+80), far = 12*(80*CR_W+80);
        assert(hits[1] > 0 && shaded > 0 && values[far] == saved[far]);
        if (kind == CORNER_GAP) {
            assert(!memcmp(values+near, saved+near, 12*sizeof(float)));
            assert(values[near+12]/saved[near+12] < .9999f);
        } else assert(values[near]/saved[near] < .9999f);
    } else {
        assert(hits[1] == 0 && shaded == 0);
        assert(!memcmp(readback.contents,saved,sizeof(saved)));
    }
    printf("contact case %d x%d: %u rays, %u hits, %u shaded points\n",kind,repeats,hits[0],hits[1],shaded);
    return hits[1];
}

int main(void)
{
    @autoreleasepool {
        struct { float a,b,c,near_z,tan_y,d,e; uint32_t w,h,flat; } view = {0,0,0,.1f,.45f,0,0,1280,720,0};
        assert(!contact_camera(NULL,0,&eye));
        assert(!contact_camera(&view,39,&eye));
        view.flat=1; assert(!contact_camera(&view,sizeof(view),&eye));
        view.flat=0; view.tan_y=NAN; assert(!contact_camera(&view,sizeof(view),&eye));
        view.tan_y=.45f; view.w=CR_W-1; assert(!contact_camera(&view,sizeof(view),&eye));
        view.w=1280; view.h=CR_H-1; assert(!contact_camera(&view,sizeof(view),&eye));
        view.h=720; assert(contact_camera(&view,sizeof(view),&eye));
        assert(!contact_encode(nil,nil,nil,nil,nil,eye,nil));
        unsetenv("VICTORY_METAL_CONTACT_RAYS");
        contact_start();
        assert(!atomic_load(&contact_state));
        device = MTLCreateSystemDefaultDevice();
        if (!device || !device.supportsRaytracing) {
            fprintf(stderr, "SKIPPED: no Metal ray tracing device\n"); return 77;
        }
        printf("Production family gate on test device: %s\n", [device supportsFamily:MTLGPUFamilyApple9] ? "supported" : "off");
        assert(contact_setup());
        queue = [device newCommandQueue];
        full = [device newFence]; geometry = [device newFence];
        depth = [device newBufferWithLength:SAMPLES*4 options:MTLResourceStorageModeShared];
        points = [device newBufferWithLength:sizeof(saved) options:MTLResourceStorageModeShared];
        readback = [device newBufferWithLength:sizeof(saved) options:MTLResourceStorageModeShared];
        stats = [device newBufferWithLength:8 options:MTLResourceStorageModeShared];
        assert(queue && full && geometry && depth && points && readback && stats);
        run_scene(WALL,1); run_scene(BAD,1); run_scene(STEP,1);
        unsigned count = run_scene(CORNER,1);
        run_scene(CORNER_GAP,1);
        run_scene(SKY,1); assert(run_scene(CORNER,1) == count);
        assert(run_scene(CORNER,2) == count*2);
        run_scene(SKY,2);
        puts("Visible-surface contact ray tests passed");
    }
}
OBJC
} > "$tmp/check.m"
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -O2 -Wall -Wno-unused-function \
    -framework Foundation -framework Metal "$tmp/check.m" -o "$tmp/contact"
"$tmp/contact"
