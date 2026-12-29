#!/bin/sh
# Synthetic moving light phases in the real Metal ambient_keep kernel. No game input.
set -eu
src=${1:-"$(dirname "$0")/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
typedef uint64_t u64;
static id<MTLDevice> device;
static int light_every(void) { return 0; }
OBJC
    # Use the real library, selection, cached variant and dispatch layout.
    sed -n '/^static id<MTLBuffer> ambient_cells/,/^static NSUInteger ambient_area_width/p
            /^#define PACK_RGB9E5 /,/^enum { AO_RECIP/p' "$src"
    cat <<'OBJC'
// Simulate a refused library, a missing sampler or a missing contact reader.
// These controls are compiled only into this fixture.
static int scenario, refusals, attempts, cached = -1;
static id<MTLLibrary> fixture_library(const char *source, const char *flag, MTLCompileOptions *co, NSError **error) {
    int area = [(NSNumber *)co.preprocessorMacros[@"AMBIENT_AREA"] intValue];
    int contact = [(NSNumber *)co.preprocessorMacros[@"SEB_LAMP_CONTACT"] intValue];
    if ([(NSNumber *)co.preprocessorMacros[@"AMBIENT_DEPTH_CACHE"] intValue]) {
        cached = 2 * area + contact;
    } else {
        assert(++attempts <= 4);
    }
    // This pass is required independently of sampler and contact choice.
    // The first speculative set must fail as a whole and retry on demand.
    if (scenario == 5 && attempts == 1 && cached < 0) {
        refusals++;
        NSString *patched = [NSString stringWithFormat:@"#define ambient_hold unavailable_pass\n%s", source];
        return rgb9_library(patched.UTF8String, flag, co, error);
    }
    if (scenario == 2 && area) { refusals++; return nil; }
    if ((scenario == 3 && area) || (scenario == 4 && contact)) {
        refusals++;
        const char *omit = scenario == 3 ? "ambient_keep" : "ambient_raise";
        NSString *patched = [NSString stringWithFormat:@"#define %s unavailable_pass\n%s", omit, source];
        return rgb9_library(patched.UTF8String, flag, co, error);
    }
    return rgb9_library(source, flag, co, error);
}
#define rgb9_library fixture_library
OBJC
    sed -n '/^static int light_every(void);$/,/^    return pass < 7 ? made/p' "$src"
    cat <<'OBJC'
}
#undef rgb9_library
enum { CX = 64, CY = 36, N = CX * CY };
// Packed RG11B10Float powers of two with zero mantissas.
static uint32_t rgb(unsigned r, unsigned g, unsigned b) {
    return (r << 6) | (g << 17) | (b << 27);
}
static int phases(id<MTLDevice> device, id<MTLCommandQueue> queue, id<MTLComputePipelineState> pipe,
                  int area, int w, int h, bool dense, int repeats) {
    uint32_t *pix = calloc((size_t)w * h, sizeof(*pix));
    float expected[N][3] = {};
    assert(pix);
    for (int i = 0; i < N; ++i) {
        int x0 = (i % CX) * w / CX, x1 = (i % CX + 1) * w / CX;
        int y0 = (i / CX) * h / CY, y1 = (i / CX + 1) * h / CY;
        int dx = x1 - x0, dy = y1 - y0;
        assert(dx > 0 && dy > 0);
        if (dense && i >= 768 && i < N - 3) {
            // Dense mixed HDR powers. Independent double-precision mean of
            // the centred taps, each limited to luma 20 before reduction.
            for (int y = y0; y < y1; ++y) for (int x = x0; x < x1; ++x) {
                uint32_t m = (uint32_t)(y*w+x+13) * UINT32_C(0x9e3779b1);
                pix[y*w+x] = rgb(1+m%30,1+(m>>10)%30,1+(m>>20)%30);
            }
            int nx = dx < 24 ? dx : 24, ny = dy < 24 ? dy : 24;
            double accum[3] = {};
            for (int j = 0; j < ny; ++j) for (int k = 0; k < nx; ++k) {
                int x = x0 + (int)((k + 0.5) * dx / nx);
                int y = y0 + (int)((j + 0.5) * dy / ny);
                uint32_t v = pix[y*w+x];
                double r = ldexp(1, (int)((v >> 6) & 31) - 15);
                double g = ldexp(1, (int)((v >> 17) & 31) - 15);
                double b = ldexp(1, (int)(v >> 27) - 15);
                double scale = fmax(1, (0.2126*r + 0.7152*g + 0.0722*b) / 20);
                accum[0] += r / scale;
                accum[1] += g / scale;
                accum[2] += b / scale;
            }
            for (int c = 0; c < 3; ++c) expected[i][c] = (float)(accum[c] / (nx*ny));
        } else if (i >= N - 3 || dx > 24 || dy > 24) {
            // Black, uniform colour and a white highlight limited to luma 20.
            int type = i % 3;
            uint32_t fill = type == 0 ? 0 : type == 1 ? rgb(14,13,12) : rgb(30,30,30);
            for (int y = y0; y < y1; ++y)
                for (int x = x0; x < x1; ++x) pix[y*w+x] = fill;
            for (int c = 0; c < 3; ++c)
                expected[i][c] = type == 0 ? 0 : type == 1 ? (0.5f / (1 << c)) : 20;
        } else {
            // One equal-energy light per cell. Exercise every subcell phase.
            pix[(y0 + i / dx % dy) * w + x0 + i % dx] = rgb(17,16,15);
            for (int c = 0; c < 3; ++c) expected[i][c] = (float)(4 >> c) / (dx * dy);
        }
    }
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRG11B10Float
        width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> tex = [device newTextureWithDescriptor:d];
    id<MTLBuffer> cells = [device newBufferWithLength:N * 4 * sizeof(float) options:MTLResourceStorageModeShared];
    assert(tex && cells);
    [tex replaceRegion:MTLRegionMake2D(0,0,w,h) mipmapLevel:0 withBytes:pix bytesPerRow:w * sizeof(*pix)];
    free(pix);
    uint32_t args[29] = {};
    args[7] = w;
    args[8] = h;
    double avg = 0;
    for (int run = 0; run < (repeats > 1 ? 2 : 1); ++run) {
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
        [enc setComputePipelineState:pipe];
        [enc setBuffer:cells offset:0 atIndex:0];
        [enc setTexture:tex atIndex:1];
        [enc setBytes:args length:sizeof(args) atIndex:2];
        MTLSize groups = MTLSizeMake(8,9,1), threads = MTLSizeMake(8,4,1);
        ambient_keep_grid(&groups, &threads);
        assert(groups.width == (area ? CX : 8) && groups.height == (area ? CY : 9));
        assert(threads.width == (area ? pipe.threadExecutionWidth : 8) && threads.height == (area ? 1 : 4));
        for (int r = 0; r < (run ? repeats : 1); ++r)
            [enc dispatchThreadgroups:groups threadsPerThreadgroup:threads];
        [enc endEncoding];
        [cb commit];
        [cb waitUntilCompleted];
        assert(cb.status == MTLCommandBufferStatusCompleted);
        if (run) avg = (cb.GPUEndTime - cb.GPUStartTime) * 1e6 / repeats;
    }
    const float *out = cells.contents;
    int wrong = 0, missed = 0;
    for (int i = 0; i < N; ++i) {
        bool bad = out[4*i+3] != 1;
        for (int c = 0; c < 3; ++c)
            bad |= !(fabsf(out[4*i+c] - expected[i][c]) <= 1e-5f + expected[i][c] * 1e-4f);
        wrong += bad;
        missed += out[4*i] == 0 && expected[i][0] > 0;
        // At 720p the scalar taps are 2,6,10,14,18 in each 20-pixel span.
        // Check every output, including the three non-point controls.
        if (!area && w == 1280 && h == 720) {
            bool hit = i%20%4 == 2 && i/20%20%4 == 2;
            assert(out[4*i+3] == 1);
            for (int c = 0; c < 3; ++c) {
                float target = i >= N-3 ? expected[i][c] : hit ? (4 >> c)/25.f : 0.f;
                assert(fabsf(out[4*i+c] - target) <= 1e-5f + target*1e-4f);
            }
        }
    }
    printf("area=%d %dx%d mismatches=%d/%d missed=%d",area,w,h,wrong,N,missed);
    if (repeats > 1) printf(" kernel_us=%.2f",avg);
    printf(" input=%s\n",dense ? "mixed-HDR" : "isolated");
    if (!dense && w == 1280 && h == 720) {
        // 2,301 single-pixel lights plus the same three controls on both paths.
        // The 5x5 sampler sees 145 lights. The full-cell sampler sees them all.
        if (missed != (area ? 0 : 2156)) return 1;
    }
    return area ? wrong : !(missed > 0 && missed < wrong);
}
int main(int argc, char **argv) {
    @autoreleasepool {
        assert(argc == 2);
        scenario = atoi(argv[1]);
        device = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [device newCommandQueue];
        assert(queue);
        int area = scenario == 1 || scenario == 4 || scenario == 5;
        if (getenv("LAMP_PREPARE")) {
            const unsigned options = ambient_opt();
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                (void)ambient_compile(options);
                dispatch_semaphore_signal(done);
            });
            assert(!dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 60000000000ull)));
            assert(attempts > 0);
            if (scenario == 5) {
                assert(attempts == 1 && refusals == 1);
                assert(!ambient_complete(ambient_compile(options)));
            }
            // No history, resources or dispatch settings until the first
            // real call. The meter must observe no sky beforehand.
            assert(!ambient_cells && !ambient_points && !ambient_depth);
            assert(!ambient_cached_gather && !ambient_cached_raise);
            assert(!ambient_area_width && !ambient_large_groups);
        }
        id<MTLComputePipelineState> pipe = ambient_pipeline(0);
        for (int i = 0; i < 7; i++) assert(ambient_pipeline(i));
        assert(refusals == (scenario == 2 ? 2 : scenario >= 3 ? 1 : 0));
        assert(attempts == 1 + refusals);
        assert(ambient_depth && cached == 2*area + (scenario != 4));
        printf("scenario=%d attempts=%d refused=%d\n",scenario,attempts,refusals);
        int repeats = getenv("LAMP_TIMING") && scenario < 2 ? 32 : 1;
        // Timings use identical sparse inputs. Check the independent dense
        // HDR oracle separately, including partial and capped sampling grids.
        int failures = phases(device,queue,pipe,area,1280,720,false,repeats);
        if (scenario < 2) failures += phases(device,queue,pipe,area,640,360,false,repeats);
        if (area) failures += phases(device,queue,pipe,area,1280,720,true,1);
        if (scenario == 1) {
            // One independent light at each tap. The largest 24x24 cell
            // has 576 offsets. The 2301 point cells exercise every one
            // with each possible width, including all shorter row counts.
            for (int nx=1; nx<=24; ++nx) @autoreleasepool {
                failures += phases(device,queue,pipe,area,64*nx,36*24,false,1);
            }
            failures += phases(device,queue,pipe,area,640,360,true,1);
            failures += phases(device,queue,pipe,area,1109,623,true,1);
            failures += phases(device,queue,pipe,area,1920,1080,true,1);
        }
        return failures != 0;
    }
}
OBJC
} | xcrun clang -fobjc-arc -framework Foundation -framework Metal -x objective-c - -o "$tmp/lamp-area"
# dispatch_once builds each variant once per process.
export VICTORY_METAL_NIGHT_CONTACT=1
VICTORY_METAL_AMBIENT_OPT=depth,g84 "$tmp/lamp-area" 0
for scenario in 1 2 3 4; do
    VICTORY_METAL_AMBIENT_OPT=depth,g84,area "$tmp/lamp-area" "$scenario"
done
# Area success, missing sampler and a transient missing hold pass.
for scenario in 1 3 5; do
    LAMP_PREPARE=1 VICTORY_METAL_AMBIENT_OPT=depth,g84,area "$tmp/lamp-area" "$scenario"
done
