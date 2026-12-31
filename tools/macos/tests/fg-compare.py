#!/usr/bin/env python3
"""Compare two FG shaders on the same synthetic Standard drive.

Use --base v0.1.9 --scene chase for the v0.2.0 comparison, or --self for
a timing control without Git. Both shaders use this checkout's R7 profile
and fixture. Only GPU compute time is measured. No game or presentation.
"""
import argparse
from hashlib import sha256
import os
from pathlib import Path
import re
import subprocess
import tempfile

args = argparse.ArgumentParser(description=__doc__)
args.add_argument("--base", default="v1.00", help="trusted local Git revision to compare")
args.add_argument("--self", action="store_true", help="compare this shader to itself")
args.add_argument("--scene", choices=("chase", "bridge", "shade", "slow", "idle"), default="chase",
                  help="synthetic drive (default: chase)")
args.add_argument("--check", action="store_true", help="only check source assembly")
a = args.parse_args()
root = Path(__file__).resolve().parents[3]
bridge = "tools/macos/metal-bridge.sh"
current = (root / bridge).read_text()
fixture = (root / "tools/macos/tests/fg-motion.sh").read_text()
profile = (root / "tools/macos/zver-r7.sh").read_text()
if a.self:
    base = current
else:
    local = dict(os.environ, GIT_NO_LAZY_FETCH="1")
    revision = subprocess.check_output(
        ["git", "-C", str(root), "rev-parse", "--verify", "--end-of-options", a.base + "^{commit}"],
        text=True, env=local).strip()
    base = subprocess.check_output(
        ["git", "-C", str(root), "cat-file", "blob", revision + ":" + bridge], text=True, env=local)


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


def require(condition, why):
    if not condition:
        raise ValueError(why)


def begins(older, newer, end):
    """An older shader may know fewer constants, if those are the first ones of the newer."""
    return newer.startswith(older[:older.rindex(end)])


def validate(bridge):
    old, new = layout(bridge).splitlines(), layout(current).splitlines()
    require(len(old) == len(new) == 2 and old[1] == new[1] and begins(old[0], new[0], " };"),
            "the shader constants do not match")
    program = shader(bridge)
    require(bridge.count("static const char *MVFG_SOURCE =") == 1 and
            program.startswith("static const char *MVFG_SOURCE =\n"), "missing or ambiguous shader")
    # Only shader string literals from the two selected files go to the host compiler.
    for row in program.splitlines()[1:]:
        require(re.fullmatch(r'\s*"(?:[^"\\]|\\.)*";?\s*(?://.*)?', row), "unexpected shader source layout")
    require(between(shader(current), '"struct K {', '"};').startswith(between(program, '"struct K {', '"};')),
            "Metal constant layout changed")
    found = sorted(re.findall(r"kernel void (mvfg_\w+)\(", program))
    require(found in (sorted(names), sorted(names + parts)), "unexpected FG kernel set")
    # Older tags through v0.1.7 stored fewer road-history planes. Each
    # shader owns its history. The larger allocation accommodates both.
    road = between(bridge, "#define FG_ROAD_BYTES ", "\n").split("//")[0].strip()
    require(road in {f"#define FG_ROAD_BYTES (4u * (1024u + 768u * 480u + 240u * 81u * {n}u))"
                     for n in (7, 12)}, "unknown FG history size")
    require("#define FG_PLANE_BIT 512u" in bridge and "#define F_DEPTH_INVERTED 1u" in program
            and "#define F_PLANE 512u" in program, "flags 513 no longer describe the Standard SDR pair")
    return len(found) == len(names) + len(parts)


def kernel_names(text):
    return re.findall(r'@"(mvfg_\w+)"', between(text, "static NSString *names[22] =", "};"))


names = kernel_names(between(fixture, "enum { DW = 1280,", "static uint8_t *make("))
require(len(names) == 22 and names == kernel_names(current), "fixture pipeline order drift")
parts = ["mvfg_resolve_quick", "mvfg_resolve_above", "mvfg_resolve_below"]
split = [validate(base), validate(current)]
require(split[1], "expected the Standard split resolve kernels in the working tree")
step = {"slow": "0.30f", "idle": "0.0f", "shade": "0.75f"}.get(a.scene, "2.6f")
shadow = {"bridge": "147.0f", "shade": "115.0f"}.get(a.scene, "0.0f")

# Read literal exports only. Do not source a launcher or inherit the caller's tuning.
r7 = dict(re.findall(r"^export VICTORY_FRAMEGEN(?:_([A-Z_]+))?=(\w+)(?=\s|$)", profile, re.M))
require(r7.get("") == "mvfg", "R7 generator changed")
options = {}
for setting in ("STABLE FILL RIM EDGES CAMERA CABIN TRAFFIC PLANE LIGHT ROAD UNCOVER "
                "TRACK COALESCE DETAIL SHADE LAMP TRAIL").split():
    value = 2 if setting in ("TRAFFIC", "SHADE", "LAMP") else 1
    require(r7.get(setting) == str(value), "unexpected Standard setting " + setting)
    options[("EDGE" if setting == "EDGES" else setting) + "_FG"] = value
for name in ("LEFT_FG", "HALO_FG", "SLOPE_FG"):
    options[name] = options["ROAD_FG"]
for name, parent in (("GLASS", "CABIN"), ("MIRROR", "GLASS")):
    require(r7.get(name, "1") == "1" and
            'return fg_' + parent.lower() + '() && (!s || strcmp(s, "0") != 0);' in current,
            "check R7 default for " + name)
    options[name + "_FG"] = options[parent + "_FG"]
options["CUT_LOG_FG"] = int(r7.get("CUT_LOG", "0"))
require(options["CUT_LOG_FG"] == 0, "timed profile cannot include cut diagnostics")
options["CUT_PCT"] = int(re.search(r"#define FG_CUT_PCT (\d+)", layout(current))[1])
runtime = between(current, "static BOOL fg_pipelines(void)\n{", "if (fg_camera()) fprintf")
require(set(re.findall(r'@"([A-Z_]+)"\s*:', runtime)) == set(options),
        "production FG macro set differs from this fixture")
print("Standard from tools/macos/zver-r7.sh", " ".join(f"{k}={v}" for k, v in options.items()), flush=True)
print("Scene", a.scene, "metres per pair", step, "bridge shadow start", shadow, flush=True)
for label, program, use_parts in zip(("baseline", "candidate"), (base, current), split):
    print(label, "split" if use_parts else "general", "MVFG_SOURCE SHA256 prefix",
          sha256(shader(program).encode()).hexdigest()[:16], flush=True)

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
scene = change(scene, "queue, BOOL road) {", "queue, BOOL road, const char *program, BOOL split) {")
scene = change(scene, "stringWithUTF8String:MVFG_SOURCE", "stringWithUTF8String:program")
scene = change(scene, "struct maker { ", "struct maker { id<MTLTexture> dil, level, out; ")
scene = change(scene, "#define STEP 2.6f", "#define STEP " + step)
old_options = between(scene, "    opts.preprocessorMacros = @{", "    for (int h=0; h<2; ++h)")
values = ", ".join(f'@"{name}": @{value}' for name, value in options.items())
scene = change(scene, old_options, "    opts.preprocessorMacros = @{" + values + "};\n")
# fg-motion.sh uses coverage to select both upper passes and the lower
# pass. Choose by kernel set for each arm, including both arms of --self.
scene = change(scene, "    return m->keys != nil;", """
    if (split) {
        NSString *extra[] = {EXTRA_KERNELS};
        for (int i = 0; i < 3; ++i) {
            id<MTLFunction> f = [m->lib newFunctionWithName:extra[i]];
            if (!f || !(m->parts[i] = [dev newComputePipelineStateWithFunction:f error:&err])) {
                NSLog(@"%@: %@", extra[i], err);
                return NO;
            }
        }
        m->coverage = [dev newBufferWithLength:OW*(OH/2) options:MTLResourceStorageModePrivate];
        if (!m->coverage) return NO;
    }
    return m->keys != nil;""".replace("EXTRA_KERNELS", ", ".join(f'@"{name}"' for name in parts)))
src += scene + """
_Static_assert(sizeof(struct fg_k) == 72 && DW == 1280 && DH == 720 &&
               OW == 1920 && OH == 1080 && HELD == 602944, "Unexpected Standard ABI");
"""

# Take only the compute stages from the fixture. Keep private work textures for each
# variant throughout and omit all output readback, file writing and presentation.
body = between(fixture, "static uint8_t *make(", "    if (cb.status != MTLCommandBufferStatusCompleted)")
for required in ("static const int ROAD[13][3]", "[5] = {0,30}, [6] = {30,37}, [12] = {67,68}",
                 "static const int GROUPS[22][3]", "if (flags != 513) pass = 5;",
                 "[c setTexture:k.pad ? prev : a.picture atIndex:9];", "MTLDispatchTypeConcurrent",
                 "if (pass == 4 && m->coverage && flags == 513)", "s == 12 ? OH/2 : 0",
                 "m->parts[s == 5 ? 0 : s == 6 ? 1 : 2]", "[c setBuffer:m->coverage offset:0 atIndex:5]"):
    require(body.count(required) == 1, "unexpected fixture around " + required)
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
        if (!ready(&m[0], dev, q, YES, MVFG_BASE, BASE_SPLIT) ||
            !ready(&m[1], dev, q, YES, MVFG_SOURCE, YES)) return 2;
        const struct scene road = { {0.42f, 0.40f, 0.37f}, 100, 1, 2.1f, 6, 0, 0, SHADOW_START };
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
src = change(src, "BASE_SPLIT", "YES" if split[0] else "NO")
src = change(src, "SHADOW_START", shadow)
for token in ("getBytes:", "fwrite(", "fopen(", "DRIVE_OUT", "presentDrawable:", "MTLCapture", "addCompletedHandler:"):
    if token in src:
        raise ValueError("unexpected non-compute code " + token)
print("Working tree versus", "itself" if a.self else revision, flush=True)
if not a.check:
    env = os.environ.copy()
    for k in ("DRIVE_OUT", "MTL_CAPTURE_ENABLED", "MTLCAPTURE_ENABLED"):
        env.pop(k, None)
    with tempfile.TemporaryDirectory(prefix="fg-check-") as tmp:
        env.update(TMPDIR=tmp, CLANG_MODULE_CACHE_PATH=str(Path(tmp) / "modules"))
        out = str(Path(tmp) / "timing")
        subprocess.run(["xcrun", "clang", "-O2", "-fobjc-arc", "-framework", "Foundation",
                        "-framework", "Metal", "-x", "objective-c", "-", "-o", out],
                       input=src, text=True, env=env, check=True)
        subprocess.run([out], env=env, check=True)
