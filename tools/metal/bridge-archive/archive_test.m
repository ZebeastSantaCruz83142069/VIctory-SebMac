// The bridge's pipeline archive (VICTORY_METAL_CACHE), without the game: loads victory_metal.so in this
// process, calls its init (0) and make_pipeline (6) for each DXIL compute program given, and exits, so the
// bridge's save at exit runs. Run it twice on one cache folder: the first run builds, adds and saves; the
// second finds every pipeline in the archive. The bridge's own "pipeline archive" line says so (stderr).
// Usage: archive_test <victory_metal.so> <abi> <program>...
// A program is <cs.dxil>, a compute pipeline; <vs.dxil>,<ps.dxil>, a render pipeline (12, make_graphics); or
// mesh:<ms.dxil>,<ps.dxil>, a mesh one. "+" between programs waits 10 s before those after it, so that the
// bridge has saved those before (8 s after an add): the next save is one of an archive saved before.
#import <Foundation/Foundation.h>
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <stdatomic.h>

typedef uint64_t u64;
typedef long (*call)(void *);
enum { GRAPHICS = 12 }; // make_graphics in the bridge's table
struct init_args { u64 abi, ok, completion, errors, gpu_ns, max_buffer, working_set, unified, max_samplers; char name[64]; char err[128]; };
struct pipeline_args { u64 kind, dxil, len, ok, handle, threads_x, threads_y, threads_z, convert_us, build_us; char err[256]; };

struct vertex_input { char name[40]; u64 format, offset, slot, instanced, step_rate; };
struct graphics_args {
    u64 kind, first, first_len, geometry, geometry_len, fragment, fragment_len;
    u64 colors[8], depth, stencil, samples, alpha_to_coverage, topology, blend[8];
    u64 inputs;
    struct vertex_input input[16];
    u64 ok, handle, threads[3], convert_us, build_us;
    char err[256];
};

// The pipeline `what` names, made; whether it was.
static int make(const call *funcs, const char *what, int quiet)
{
    const int mesh = strncmp(what, "mesh:", 5) == 0;
    NSArray<NSString *> *files = [@(what + (mesh ? 5 : 0)) componentsSeparatedByString:@","];
    NSData *d = [NSData dataWithContentsOfFile:files[0]], *f = files.count > 1 ? [NSData dataWithContentsOfFile:files[1]] : nil;
    if (!d || (files.count > 1 && !f)) { fprintf(stderr, "%s: not read\n", what); return 0; }
    u64 handle, convert_us, build_us;
    char err[256];
    if (f) {
        // One RGBA8Unorm target written whole, no depth, triangles.
        struct graphics_args ga = {.kind = mesh ? 2 : 1, .first = (u64)d.bytes, .first_len = d.length, .fragment = (u64)f.bytes,
                                   .fragment_len = f.length, .colors = {70}, .samples = 1, .topology = 3, .blend = {15ull << 27}};
        funcs[GRAPHICS](&ga);
        handle = ga.handle; convert_us = ga.convert_us; build_us = ga.build_us;
        memcpy(err, ga.err, sizeof err);
    } else {
        struct pipeline_args pa = {.kind = 0, .dxil = (u64)d.bytes, .len = d.length};
        funcs[6](&pa);
        handle = pa.handle; convert_us = pa.convert_us; build_us = pa.build_us;
        memcpy(err, pa.err, sizeof err);
    }
    if (!handle || !quiet)
        printf("%s: %s, convert %llu us, build %llu us%s%s\n", what, handle ? "made" : "FAILED", convert_us, build_us, err[0] ? ": " : "", err);
    return handle != 0;
}

int main(int argc, char **argv)
{
    if (argc < 4) { fprintf(stderr, "usage: archive_test <victory_metal.so> <abi> <program.dxil>...\n"); return 2; }
    void *so = dlopen(argv[1], RTLD_NOW);
    if (!so) { fprintf(stderr, "dlopen: %s\n", dlerror()); return 1; }
    const call *funcs = dlsym(so, "__wine_unix_call_funcs");
    if (!funcs) { fprintf(stderr, "no __wine_unix_call_funcs\n"); return 1; }
    static u64 completion, errors, gpu_ns;
    struct init_args ia = {.abi = strtoull(argv[2], NULL, 0), .completion = (u64)&completion, .errors = (u64)&errors, .gpu_ns = (u64)&gpu_ns};
    funcs[0](&ia);
    if (!ia.ok) { fprintf(stderr, "init: %s\n", ia.err); return 1; }
    printf("device %s\n", ia.name);
    // ARCHIVE_TEST_THREADS=<n>: the programs made from n threads at once, as the game's pipeline workers do.
    int threads = getenv("ARCHIVE_TEST_THREADS") ? atoi(getenv("ARCHIVE_TEST_THREADS")) : 1;
    __block _Atomic int made = 0;
    int asked = 0;
    for (int from = 3; from < argc;) {
        int to = from;
        while (to < argc && strcmp(argv[to], "+") != 0) to++;
        __block _Atomic int next = from;
        dispatch_apply((size_t)(threads > 0 ? threads : 1), dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^(size_t t) {
            (void)t;
            for (int i; (i = atomic_fetch_add(&next, 1)) < to;)
                @autoreleasepool { atomic_fetch_add(&made, make(funcs, argv[i], argc >= 40)); }
        });
        asked += to - from;
        from = to + 1;
        if (to < argc) sleep(10);
    }
    printf("made %d of %d\n", made, asked);
    // ARCHIVE_TEST_SLEEP=<s>: stays that long before exiting (the bridge's own saves, 8 s after an add).
    if (getenv("ARCHIVE_TEST_SLEEP")) sleep((unsigned)atoi(getenv("ARCHIVE_TEST_SLEEP")));
    return made == asked ? 0 : 1;
}
