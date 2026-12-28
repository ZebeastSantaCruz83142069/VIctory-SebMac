#!/usr/bin/env python3
"""Compare two FG shaders on the synthetic Standard drive. No game or presentation."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

args = argparse.ArgumentParser(description=__doc__)
args.add_argument("--base", default="v1.00", help="trusted local Git revision to compare")
args.add_argument("--self", action="store_true", help="compare this shader to itself")
args.add_argument("--check", action="store_true", help="only check source assembly")
a = args.parse_args()
root = Path(__file__).resolve().parents[3]
bridge = "tools/macos/metal-bridge.sh"
current = (root / bridge).read_text()
fixture = (root / "tools/macos/tests/fg-motion.sh").read_text()
if a.self:
    base = current
else:
    revision = subprocess.check_output(
        ["git", "-C", str(root), "rev-parse", "--verify", "--end-of-options", a.base + "^{commit}"],
        text=True).strip()
    base = subprocess.check_output(
        ["git", "-C", str(root), "show", revision + ":" + bridge], text=True)


def between(s, begin, end):
    i = s.index(begin)
    return s[i:s.index(end, i + len(begin))]


def change(s, before, after):
    if s.count(before) != 1:
        raise ValueError("unexpected fixture around " + before)
    return s.replace(before, after)


def shader(s):
    return between(s, "static const char *MVFG_SOURCE =", '";\n') + '";\n'


def layout(s):
    return "".join(line + "\n" for line in s.splitlines()
                   if line.startswith(("struct fg_k {", "#define FG_CUT_PCT ")))


if not layout(current) or layout(base) != layout(current):
    raise ValueError("the shader constants do not match")
src = r"""
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdlib.h>
#include <math.h>
#include <stdio.h>
#include <string.h>
""" + layout(current) + change(shader(base), "*MVFG_SOURCE =", "*MVFG_BASE =") + shader(current)
src += between(fixture, "static id<MTLTexture> texture(", "static id<MTLTexture> field(")
scene = between(fixture, "enum { DW = 1280,", "static uint8_t *make(")
scene = change(scene, "queue, BOOL road) {", "queue, BOOL road, const char *program) {")
scene = change(scene, "stringWithUTF8String:MVFG_SOURCE", "stringWithUTF8String:program")
scene = change(scene, "struct maker { ", "struct maker { id<MTLTexture> dil, level, out; ")
src += scene

# Take only the compute stages from the fixture. Keep private work textures for each
# variant throughout and omit all output readback, file writing and presentation.
body = between(fixture, "static uint8_t *make(", "    if (cb.status != MTLCommandBufferStatusCompleted)")
body = change(body, "static uint8_t *make(", "static double timed(")
body = change(body, "d.storageMode = MTLStorageModeShared;", "d.storageMode = MTLStorageModePrivate;")
body = change(body, "    id<MTLTexture> out = scratch(OW, OH, MTLPixelFormatRGBA8Unorm);", """
    if (!m->out) {
        m->dil = scratch(DW, DH, MTLPixelFormatRGBA16Float);
        m->level = scratch(DW, DH, MTLPixelFormatRGBA16Float);
        m->out = scratch(OW, OH, MTLPixelFormatRGBA8Unorm);
        assert(m->dil && m->level && m->out);
    }""")
body = change(body, "scratch(DW, DH, MTLPixelFormatRGBA16Float), scratch(DW, DH, MTLPixelFormatRGBA16Float), out",
              "m->dil, m->level, m->out")
body = change(body, "[c setBytes:&k length:sizeof k atIndex:0];", "assert(cb && c); [c setBytes:&k length:sizeof k atIndex:0];")
src += body + r"""
    if (cb.status != MTLCommandBufferStatusCompleted ||
        !(cb.GPUEndTime > cb.GPUStartTime && cb.GPUStartTime > 0)) {
        NSLog(@"Failed command or unavailable GPU time %@", cb.error);
        exit(2);
    }
    return 1000.0 * (cb.GPUEndTime - cb.GPUStartTime);
}

enum { WARM = 14, SCORED = 8, PAIRS = WARM + SCORED, ROUNDS = 6, N = ROUNDS*SCORED };
static int compare(const void *a, const void *b) {
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}
static double median(double *x, int n) {
    qsort(x, n, sizeof *x, compare);
    return 0.5 * (x[(n-1)/2] + x[n/2]);
}
int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> q = [dev newCommandQueue];
        if (!q) return 2;
        struct maker m[2] = {{0}};
        if (!ready(&m[0], dev, q, YES, MVFG_BASE) || !ready(&m[1], dev, q, YES, MVFG_SOURCE)) return 2;
        const struct scene road = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 0 };
        struct shot data[PAIRS+1] = {{0}};
        for (int i = 0; i <= PAIRS; ++i) @autoreleasepool { data[i] = take(dev, &road, i*STEP); }
        double elapsed[2][N], relative[N], byFirst[2][N/2];
        int count = 0, counts[2] = {0};
        for (int r = 0; r < ROUNDS; ++r) {
            for (int v = 0; v < 2; ++v) {
                m[v].now = 0;
                for (int h = 0; h < 2; ++h) m[v].prior[h] = m[v].latest[h] = nil;
                for (int h = 0; h < 2; ++h) memset(m[v].held[h].contents, 0, HELD*4);
            }
            for (int i = 0; i < PAIRS; ++i) @autoreleasepool {
                const int first = (i+r)&1;
                double t[2];
                for (int j = 0; j < 2; ++j) {
                    int v = first ^ j;
                    t[v] = timed(&m[v], data[i], data[i+1], 513);
                }
                if (i < WARM) continue;
                elapsed[0][count] = t[0];
                elapsed[1][count] = t[1];
                relative[count] = (t[1]/t[0]-1.0)*100.0;
                byFirst[first][counts[first]++] = relative[count++];
            }
        }
        assert(count == N && counts[0] == N/2 && counts[1] == N/2);
        printf("Synthetic Standard FG, 1280x720 to 1920x1080, %d paired timings (%d views x %d repeats)\n", N, SCORED, ROUNDS);
        for (int v = 0; v < 2; ++v) {
            double med = median(elapsed[v], N);
            double sum = 0;
            for (int k = 0; k < N; k++) sum += elapsed[v][k];
            printf("%-9s median %.4f ms   p95 %.4f ms   max %.4f ms   mean %.4f ms\n",
                   v ? "candidate" : "baseline", med, elapsed[v][(95*N+99)/100-1], elapsed[v][N-1], sum / N);
        }
        double delta = median(relative, N);
        printf("Paired time change %+.2f%%   middle half [%+.2f%%, %+.2f%%]\n", delta, relative[N/4], relative[3*N/4-1]);
        printf("Paired medians with baseline first %+.2f%%   candidate first %+.2f%%\n",
               median(byFirst[0], N/2), median(byFirst[1], N/2));
    }
    return 0;
}
"""
for token in ("getBytes:", "fwrite(", "fopen(", "DRIVE_OUT", "presentDrawable:", "MTLCapture", "addCompletedHandler:"):
    if token in src:
        raise ValueError("unexpected non-compute code " + token)
print("Working tree versus", "itself" if a.self else revision, flush=True)
if not a.check:
    env = os.environ.copy()
    for k in ("DRIVE_OUT", "MTL_CAPTURE_ENABLED", "MTLCAPTURE_ENABLED"):
        env.pop(k, None)
    with tempfile.TemporaryDirectory(prefix="fg-check-") as tmp:
        out = str(Path(tmp) / "timing")
        subprocess.run(["xcrun", "clang", "-O2", "-fobjc-arc", "-framework", "Foundation",
                        "-framework", "Metal", "-x", "objective-c", "-", "-o", out],
                       input=src, text=True, env=env, check=True)
        subprocess.run([out], env=env, check=True)
