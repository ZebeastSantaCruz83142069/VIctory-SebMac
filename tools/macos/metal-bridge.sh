#!/bin/sh
# Builds the bridge to Metal for VICTORY_GPU=metal (crates/victory-gpu/src/metal):
#   tools/macos/metal-bridge.sh OUTPUT_DIR WINDOWS_CC
# It writes OUTPUT_DIR/x86_64-unix/victory_metal.so, an x86_64 macOS library
# that calls Metal, and OUTPUT_DIR/x86_64-windows/victory_metal.dll, a PE stub
# marked as a Wine builtin DLL. Wine loads the stub with the library as its
# unix side when OUTPUT_DIR is on WINEDLLPATH. VIctory loads the stub by its
# full path (VICTORY_METAL_DLL) or from beside victory.exe; Wine then loads
# the WINEDLLPATH copy and binds the library to it.
#
# WINDOWS_CC is the llvm-mingw clang for x86_64-w64-mingw32. The sources are
# kept here because the repository's asset policy allows shell scripts but
# not C or Objective-C files. The library is x86_64 because victory.exe runs
# under Rosetta: one process, one architecture. macOS 15 is the floor: the
# backend keeps all its memory resident through one MTLResidencySet.
set -e
out="$1"
cc="$2"
[ -n "$out" ] && [ -n "$cc" ] || { echo "usage: $0 OUTPUT_DIR WINDOWS_CC" >&2; exit 2; }
mkdir -p "$out/x86_64-unix" "$out/x86_64-windows"
so="$out/x86_64-unix/victory_metal.so"
dll="$out/x86_64-windows/victory_metal.dll"

# The Objective-C source goes to clang in parts, in order, as one text: the
# profiler's Mach looks (VICTORY_PROFILE_MACH) are kept in
# metal-bridge-mach.sh so that each script stays under the asset policy's
# size limit; what clang reads is the same, byte for byte.
here=$(dirname "$0")
{
cat <<'OBJC'
// The unix side of VIctory's Metal backend. Wine calls these entries from
// victory.exe through ntdll's __wine_unix_call with one argument pointer, on
// the calling thread's unix stack (1 MiB). Every argument struct holds only
// 64-bit words and byte arrays, so Win64 and SysV lay it out alike; the Rust
// side (crates/victory-gpu/src/metal/bridge.rs) declares the same structs.
//
// Objects are handed to the PE side as handles: a retained pointer as a
// 64-bit word, released by the release entry. Both halves share one address
// space, so the PE side's memory (command streams, argument bytes, uploads)
// is read here in place.
#import <Metal/Metal.h>
#import <MetalFX/MetalFX.h>
#import <QuartzCore/QuartzCore.h>
#import <QuartzCore/CAMetalLayer.h>
#import <AppKit/AppKit.h>
#import <ImageIO/ImageIO.h>
#include <CommonCrypto/CommonDigest.h>
#include <errno.h>
#include <dlfcn.h>
#include <math.h>
#include <stdlib.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <mach/mach_vm.h>
#include <os/lock.h>
#include <pthread.h>
#include <pthread/qos.h>

#include <stddef.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

// VICTORY_METAL_QOS=1: a thread that submits or presents is raised to the user-interactive class once, so macOS
// keeps it on the performance cores (Wine gives the title's threads Mach priorities that let them drift to the
// efficiency cores). Off by default.
static void fast_cores(void)
{
    static int on = -1;
    static __thread int done;
    if (on < 0) { const char *e = getenv("VICTORY_METAL_QOS"); on = e && strcmp(e, "0") != 0; }
    if (!on || done) return;
    done = 1;
    int r = pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    static _Atomic int told;
    if (atomic_fetch_add(&told, 1) < 4) fprintf(stderr, "victory_metal: thread raised to user-interactive (VICTORY_METAL_QOS): %s\n", r ? strerror(r) : "ok");
}
#include <unistd.h>
#include <time.h>

typedef uint32_t NTSTATUS;
typedef uint64_t u64;

// Raised whenever an entry, an argument struct or a stream command changes.
#define ABI 51

static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLSharedEvent> event;
// Every resource is untracked, so Metal orders nothing by itself: every
// encoder waits for this fence when it starts and updates it when it ends,
// which keeps all work on the queue in order (to be relaxed later).
static id<MTLFence> fence;
// VICTORY_METAL_RR_FRAG_WAIT=3: a second fence that only compute and blit encoders update (never a render pass), so
// a pass prep encoder after a render pass can wait for the compute and blit work before that pass, not for the pass.
static id<MTLFence> gfence;
// VICTORY_METAL_MESH_PULL: a third fence, which a render pass with pulled draws updates after its vertex stage and the
// next pulled draws' kernels wait for: what they write to the scratch ring may take the place of what that pass's
// vertex stage read (its fragment stage reads none of it, so that still overlaps). Made with the ring.
// Two of them, for VICTORY_METAL_MESH_PULL_AHEAD=1: pulled pass i (counted by `pull_seq`) has fence i & 1, so its
// kernels wait for the vertex stage of pulled pass i - 2 and run beside that of pass i - 1, whose place in the ring
// the prep keeps theirs out of: two passes' places are live at most, however many command buffers are in flight.
// Without the switch every pass has fence 0 (the kernels wait for the pass before, as they did).
// `pfence_armed`: a pass updated the fence since a kernels' encoder last waited for it (or since it was made); an
// encoder waits only for an armed one. All of it under the submit lock.
static id<MTLFence> pfence[2];
static int pfence_armed[2];
static u64 pull_seq;
static id<MTLResidencySet> residency;
static os_unfair_lock residency_lock = OS_UNFAIR_LOCK_INIT;
static int residency_dirty;
// Whether an allocation was added since the set was last asked for residency (`requestResidency`), under the
// residency lock. A commit does not clear it: the background commit (VICTORY_METAL_ASYNC_RESIDENCY) used to
// clear `residency_dirty` alone, and the next submit, finding the set clean, then never asked for the new
// allocations (submit asked only with its own commit). With VICTORY_METAL_RESIDENCY_BATCH=1 whoever commits
// asks too, and submit asks whenever this is still set.
static int residency_unrequested;
// VICTORY_METAL_RESIDENCY_BATCH=1: released allocations leave the residency set in batches (at most
// twice a second, kept alive until then) instead of each forcing a commit of the whole set at the next
// submit, and a commit asks for residency at once rather than at the GPU's first use.
static NSMutableArray *res_pending_remove;
static u64 res_last_flush;
static _Atomic u64 res_commits, res_commit_ns;
static int res_batch(void) { static int on = -1; if (on < 0) { const char *v = getenv("VICTORY_METAL_RESIDENCY_BATCH"); on = v && strcmp(v, "1") == 0; } return on; }
// Metal IR (converted MTLLibrary + reflection) and MTLBinaryArchive disk cache.
static NSString *ir_cache_dir;
static NSString *archive_path;
static NSMutableDictionary<NSString *, NSArray *> *ir_cache;
static os_unfair_lock ir_cache_lock = OS_UNFAIR_LOCK_INIT;
// Builds look only in archives nothing is added to any more (`arc_all`: earlier runs' and this run's finished
// segments; the lock is for that pointer alone). What they build is added and saved on `archive_save_queue`, one
// after the other, and no build waits for it. With one lock for all of it, every build waited while a save wrote
// its segment: 1.45 s for one of 98 MB on an M1 Max, and one first run made 37 saves of up to 84 MB (24 December).
static id<MTLBinaryArchive> binary_archive;
static pthread_rwlock_t archive_lock = PTHREAD_RWLOCK_INITIALIZER;
static dispatch_queue_t archive_save_queue;
static _Atomic u64 archive_dirty_count, archive_save_scheduled, archive_save_soon;
static int gpu_family;
static id<MTLBuffer> ambient_cells, ambient_points;
// VICTORY_METAL_AMBIENT_OPT (`ambient_opt`): the depth cache's pipelines and buffer, the shading pass's groups 32x32.
static id<MTLBuffer> ambient_depth;
static id<MTLComputePipelineState> ambient_cached_gather, ambient_cached_raise;
static int ambient_large_groups;
static NSUInteger ambient_area_width; // zero for scalar sampling, including fallback

// VICTORY_METAL_MSC_APPLE10_FLAGS=1 (a probe, off by default): the converter's compatibility
// flags below Apple 10 (LOD bias 8, sample NaN to zero 32, 0x100) are left out, as on an
// M5, whose picture is right where an M2 Pro's world arrives black. Its own cache folder.
static int apple10_flags(void) { static int on = -1; if (on < 0) { const char *v = getenv("VICTORY_METAL_MSC_APPLE10_FLAGS"); on = v && strcmp(v, "1") == 0; } return on; }
// VICTORY_METAL_MSC_COHERENT=0 (a probe, default 1): the converter leaves `globallycoherent` UAVs as ordinary
// ones (IRCompilerSupportGloballyCoherent false), to measure what device coherence costs. Not exact: groups that
// hand data to each other through device memory may read stale values. Its own cache folder (`-c0`) and its own
// IR cache keys, so programs converted either way never mix; the default keeps today's folder.
static int msc_coherent(void) { static int on = -1; if (on < 0) { const char *v = getenv("VICTORY_METAL_MSC_COHERENT"); on = !(v && strcmp(v, "0") == 0); } return on; }
// VICTORY_METAL_MSC_FLAGS=<value> (strtoull base 0) sets the whole mask, over VICTORY_METAL_MSC_APPLE10_FLAGS: its
// own cache folder (`-m<mask>`) and IR cache keys; without it, the mask and keys are today's.
static int msc_flags_set(uint64_t *mask)
{
    static int set = -1;
    static uint64_t value;
    if (set < 0) {
        const char *v = getenv("VICTORY_METAL_MSC_FLAGS");
        char *end = NULL;
        set = 0;
        if (v && v[0]) {
            value = strtoull(v, &end, 0);
            set = end && *end == 0;
        }
    }
    if (set && mask) *mask = value;
    return set;
}
static int msc_flags_custom(void) { return msc_flags_set(NULL); }
// VICTORY_MSC_STAGE_FLAGS=1 (off by default until it is measured; from the macbox-gdk fork: 4f37e27, 69f8ec3,
// 7bf7c24 and the converter part of a7b3583): the converter is set up for the program's stage, read from its
// DXIL container (`configure`), not the same for every program. A compute program: no float-to-unorm patch,
// no payload read workaround, and without the mask's bits that act on positions and screen derivatives
// (positions inf to NaN 2, LOD bias 8, position invariance 16). A vertex program converted by itself: the
// same two off, and no LOD bias 8. A pixel program: no payload read workaround, and without 2 and 16. Any
// program: FP64 emulation only where its feature flags name doubles. Mesh and object programs and the halves
// of the converter's geometry emulation keep every setting. Its own cache folder (`-s1`) and IR cache keys, so
// programs converted either way never mix; without it the folder, the keys and the conversions are today's.
static int msc_stage_flags(void) { static int on = -1; if (on < 0) { const char *v = getenv("VICTORY_MSC_STAGE_FLAGS"); on = v && strcmp(v, "1") == 0; } return on; }
// The converter's compatibility flags (needs gpu_family): bounds check 1, positions inf to NaN 2, minimum LOD
// clamp 4, LOD bias 8 (below Apple 10), position invariance 16, sample NaN to zero 32 (below Apple 10),
// D3DMetal's 0x80 and 0x100 (below Apple 10), and 0x600. Logged once.
static uint64_t msc_compat_flags(void)
{
    uint64_t flags = 1 | 2 | 4 | 16 | 0x80 | 0x600;
    if (gpu_family < 1010 && !apple10_flags()) flags |= 8 | 32 | 0x100;
    msc_flags_set(&flags);
    static _Atomic int told;
    if (!atomic_exchange(&told, 1))
        fprintf(stderr, "victory_metal: msc_flags=0x%llx (family %d, VICTORY_METAL_MSC_FLAGS %s)\n",
                (unsigned long long)flags, gpu_family, msc_flags_set(NULL) ? "set" : "unset");
    return flags;
}

static u64 arc_loaded, arc_size, arc_run_done;
static int arc_segs, arc_loaded_n, arc_kept, arc_seg_adds;
static int arc_seg_draws; // whether a render or mesh pipeline was added to this segment
static NSArray *arc_all;
static u64 arc_add_ns, arc_save_ns; // spent on the queue
static NSString *arc_root;
static NSMutableArray *arc_pending, *arc_seg_list;
static int arc_new_segment(void);
static void arc_say(int now);
static void save_archive_at_exit(void);
static int archive_saved_at_exit; // that is asked for (`process_exit` runs no atexit function)
static void init_cache(void)
{
    for (gpu_family = 1010; gpu_family > 1001 && ![device supportsFamily:(MTLGPUFamily)gpu_family]; gpu_family--) {}
    ir_cache = [NSMutableDictionary new];
    if (getenv("VICTORY_METAL_NO_CACHE")) return;
    const char *raw = getenv("VICTORY_METAL_CACHE");
    if (!raw || !raw[0]) raw = getenv("VICTORY_CACHE_DIR");
    if (!raw || !raw[0]) return;
    // Convert Wine Z:\... paths to POSIX /...
    char buf[1024];
    size_t i = 0, o = 0;
    if ((raw[0] == 'Z' || raw[0] == 'z') && raw[1] == ':') i = 2;
    for (; raw[i] && o + 1 < sizeof(buf); i++) buf[o++] = raw[i] == '\\' ? '/' : raw[i];
    buf[o] = 0;
    if (buf[0] != '/') return;
    NSString *base = [NSString stringWithUTF8String:buf];
    NSString *tag = [NSString stringWithFormat:@"metal-cache-v1-f%d%s%s", gpu_family, apple10_flags() ? "-a10" : "",
                     msc_coherent() ? "" : "-c0"];
    if (msc_flags_custom()) tag = [tag stringByAppendingFormat:@"-m%llx", (unsigned long long)msc_compat_flags()];
    if (msc_stage_flags()) tag = [tag stringByAppendingString:@"-s1"];
    // The same DXIL can produce different libraries and reflection after
    // an Apple converter update. Fingerprint once per process, independent
    // of the runtime's staging path. Leave older cache directories intact.
    const char *converter = getenv("VICTORY_MSC_LIB");
    if (converter && *converter) {
        NSData *image = [NSData dataWithContentsOfFile:[NSString stringWithUTF8String:converter]
                                              options:NSDataReadingMappedIfSafe error:NULL];
        if (!image.length || image.length > UINT32_MAX) return;
        unsigned char digest[CC_SHA256_DIGEST_LENGTH];
        CC_SHA256(image.bytes, (CC_LONG)image.length, digest);
        char hex[33];
        for (unsigned i = 0; i < 16; ++i) snprintf(hex + i * 2, 3, "%02x", digest[i]);
        tag = [tag stringByAppendingFormat:@"-ir%s", hex];
    }
    NSString *root = [base stringByAppendingPathComponent:tag];
    ir_cache_dir = [root stringByAppendingPathComponent:@"ir"];
    NSError *err = nil;
    if (![[NSFileManager defaultManager] createDirectoryAtPath:ir_cache_dir withIntermediateDirectories:YES attributes:nil error:&err]) {
        ir_cache_dir = nil;
        return;
    }
    fprintf(stderr, "victory_metal: archive directory %s\n", tag.UTF8String);
    archive_save_queue = dispatch_queue_create("victory.metal.archive_save", DISPATCH_QUEUE_SERIAL);
    // Segments: every pipelines*.metallib of the folder is looked in, none is written again; this run's adds
    // go to new ones (arc_new_segment). One archive saved over and over lost all it held at a failed save
    // ("cannot pack", 15 December) and the next save wrote a small file over the large one.
    NSMutableArray *all = [NSMutableArray new];
    for (NSString *f in [[[NSFileManager defaultManager] contentsOfDirectoryAtPath:root error:nil] sortedArrayUsingSelector:@selector(compare:)]) {
        // A save that was cut off (the launcher's Skip, a crash) left its part, up to 128 MB: gone once its process is.
        NSRange part = [f rangeOfString:@".metallib.tmp."];
        if ([f hasPrefix:@"pipelines"] && part.location != NSNotFound) {
            int pid = [f substringFromIndex:NSMaxRange(part)].intValue;
            if (pid > 0 && kill(pid, 0) && errno == ESRCH) unlink([root stringByAppendingPathComponent:f].fileSystemRepresentation);
            continue;
        }
        if (![f hasPrefix:@"pipelines"] || ![f hasSuffix:@".metallib"]) continue;
        MTLBinaryArchiveDescriptor *bd = [MTLBinaryArchiveDescriptor new];
        bd.url = [NSURL fileURLWithPath:[root stringByAppendingPathComponent:f]];
        id<MTLBinaryArchive> a = [device newBinaryArchiveWithDescriptor:bd error:&err];
        if (!a) {
            fprintf(stderr, "victory_metal: pipeline archive %s not loaded (%s)\n", f.UTF8String, err.localizedDescription.UTF8String ?: "?");
            continue;
        }
        [all addObject:a];
        arc_loaded_n++;
        arc_loaded += [[[NSFileManager defaultManager] attributesOfItemAtPath:bd.url.path error:nil] fileSize];
    }
    arc_all = all;
    arc_root = root;
    arc_pending = [NSMutableArray new];
    if (arc_new_segment()) {
        atexit(save_archive_at_exit); archive_saved_at_exit = 1;
        arc_say(1);
    }
}

// The archive's line (VICTORY_METAL_CACHE, the archive only): lookups found or not, adds and the first
// failed add's NSError, saves and the first failed one's, the file's size; at most every 5 s, at a save, at exit.
static u64 now_ns(void);
static _Atomic u64 arc_n[7], arc_said; // hits, misses, added, add failed, saved, save failed, no fragment stage
static char arc_add_err[400], arc_save_err[400];
static os_unfair_lock arc_err_lock = OS_UNFAIR_LOCK_INIT;
// The archives a build looks in; nil while there are none. Given an empty list, Metal builds the pipeline although it
// is asked to fail on a miss: it would count as found, and never be added.
static NSArray *arc_lookup(void)
{
    pthread_rwlock_rdlock(&archive_lock);
    NSArray *all = arc_all;
    pthread_rwlock_unlock(&archive_lock);
    return all.count ? all : nil;
}
// A new archive for the adds from here on (on the queue, or at the start), with a file of its own.
static int arc_new_segment(void)
{
    id<MTLBinaryArchive> a = [device newBinaryArchiveWithDescriptor:[MTLBinaryArchiveDescriptor new] error:nil];
    if (!a) return 0;
    binary_archive = a;
    archive_path = [arc_root stringByAppendingPathComponent:[NSString stringWithFormat:@"pipelines-%llx-%d-%d.metallib",
                    (unsigned long long)time(NULL), (int)getpid(), arc_segs++]];
    arc_size = 0;
    arc_seg_adds = 0;
    arc_seg_draws = 0;
    arc_seg_list = [NSMutableArray new];
    return 1;
}
static void arc_say(int now)
{
    u64 t = now_ns(), l = atomic_load(&arc_said);
    if (!now && (t - l < 5000000000ull || !atomic_compare_exchange_strong(&arc_said, &l, t))) return;
    if (now) atomic_store(&arc_said, t);
    os_unfair_lock_lock(&arc_err_lock);
    fprintf(stderr, "victory_metal: pipeline archive: loaded %d (%.1f MB), this run's %d; hits %llu, misses %llu; added %llu, add failed %llu (first: %s); "
            "saves %llu, failed %llu (first: %s), smaller than the file %d; %.1f MB saved in this run's; depth only, not in it %llu; "
            "beside the builds: adds %.1f s, saves %.1f s\n",
            arc_loaded_n, arc_loaded / 1e6, arc_segs, atomic_load(&arc_n[0]), atomic_load(&arc_n[1]), atomic_load(&arc_n[2]), atomic_load(&arc_n[3]),
            arc_add_err[0] ? arc_add_err : "-", atomic_load(&arc_n[4]), atomic_load(&arc_n[5]), arc_save_err[0] ? arc_save_err : "-", arc_kept,
            (arc_run_done + arc_size) / 1e6, atomic_load(&arc_n[6]), arc_add_ns / 1e9, arc_save_ns / 1e9);
    os_unfair_lock_unlock(&arc_err_lock);
}
static void arc_note(int i, NSError *e)
{
    atomic_fetch_add(&arc_n[i], 1);
    char *to = i == 3 ? arc_add_err : i == 5 ? arc_save_err : NULL;
    if (to && e) {
        os_unfair_lock_lock(&arc_err_lock);
        if (!to[0]) snprintf(to, 400, "%s (%s %ld)", e.localizedDescription.UTF8String ?: "?", e.domain.UTF8String ?: "?", (long)e.code);
        os_unfair_lock_unlock(&arc_err_lock);
    }
    if (i < 4) arc_say(0);
}

// On the queue.
static void save_archive_now(void)
{
    if (!binary_archive || !archive_path) return;
    u64 dirty = atomic_exchange(&archive_dirty_count, 0);
    if (!dirty) return;
    u64 began = now_ns();
    static _Atomic u64 seq;
    NSString *tmp = [NSString stringWithFormat:@"%@.tmp.%d.%llu", archive_path, (int)getpid(), atomic_fetch_add(&seq, 1)];
    NSError *err = nil;
    BOOL ok = [binary_archive serializeToURL:[NSURL fileURLWithPath:tmp] error:&err];
    // VICTORY_METAL_ARCHIVE_FAIL=<n>: the n-th save taken as failed (tools/metal/bridge-archive).
    static int fails, failn = -1;
    if (failn < 0) failn = getenv("VICTORY_METAL_ARCHIVE_FAIL") ? atoi(getenv("VICTORY_METAL_ARCHIVE_FAIL")) : 0;
    if (failn && ++fails == failn) ok = 0;
    u64 size = ok ? [[[NSFileManager defaultManager] attributesOfItemAtPath:tmp error:nil] fileSize] : 0;
    // Smaller than the segment's file: the archive lost what it held; that file stays as it is.
    if (ok && (!size || size < arc_size)) {
        ok = NO;
        arc_kept++;
        err = [NSError errorWithDomain:NSPOSIXErrorDomain code:EIO userInfo:nil];
    }
    // Keep the pending descriptors until the new segment is on disk.
    // A failed promotion (full disk, interrupted cleanup) needs the same
    // recovery as a failed serialization.
    if (ok && rename(tmp.UTF8String, archive_path.UTF8String) != 0) {
        int code = errno;
        ok = NO;
        err = [NSError errorWithDomain:NSPOSIXErrorDomain code:code userInfo:nil];
    }
    if (ok) {
        arc_size = size;
        [arc_pending removeAllObjects];
        // 512 adds (about 120 MB of the game's) or 128 MB a segment: a save writes the whole segment again, and builds
        // look in it only once it is finished. And one save a segment that holds a render or mesh pipeline: one added
        // after a save that shares a program with those saved fails the next save ("missing 'vertex' stage in
        // pipeline no. ...", "expecting 'fragment' stage ..."; tools/metal/bridge-archive, 17 December: 180 of
        // the 347 later saves of a segment in the game's logs failed, none of the 227 first ones). Compute
        // pipelines do not.
        if (arc_seg_draws || arc_seg_adds >= 512 || size >= 128000000ull) {
            arc_run_done += size;
            pthread_rwlock_wrlock(&archive_lock);
            arc_all = [arc_all arrayByAddingObject:binary_archive];
            pthread_rwlock_unlock(&archive_lock);
            arc_new_segment();
        }
    } else {
        unlink(tmp.UTF8String);
        // The pipeline the error names ("pipeline no. 'N'"), as added to this segment (N and N + 1, which of
        // them it counts from is not known).
        NSRange at = [err.localizedDescription rangeOfString:@"pipeline no. '"];
        for (int j = 0; at.location != NSNotFound && j < 2; j++) {
            NSUInteger n = (NSUInteger)[[err.localizedDescription substringFromIndex:NSMaxRange(at)] integerValue] + j;
            if (n >= arc_seg_list.count) break;
            NSString *t = [[arc_seg_list[n] description] stringByReplacingOccurrencesOfString:@"\n" withString:@" "];
            fprintf(stderr, "victory_metal: pipeline archive: add %lu of the segment of %lu: %.1500s\n", (unsigned long)n,
                    (unsigned long)arc_seg_list.count, t.UTF8String);
        }
        // A failed save leaves the archive without what it held: the adds since the last good save go
        // again into a new segment, to be saved at the next save.
        arc_run_done += arc_size;
        if (arc_new_segment() && arc_pending.count) {
            for (id d in arc_pending) {
                if ([d isKindOfClass:[MTLComputePipelineDescriptor class]]) [binary_archive addComputePipelineFunctionsWithDescriptor:d error:nil];
                else if ([d isKindOfClass:[MTLRenderPipelineDescriptor class]]) [binary_archive addRenderPipelineFunctionsWithDescriptor:d error:nil];
                else [binary_archive addMeshRenderPipelineFunctionsWithDescriptor:d error:nil];
                arc_seg_draws |= ![d isKindOfClass:[MTLComputePipelineDescriptor class]];
            }
            atomic_fetch_add(&archive_dirty_count, arc_pending.count);
            arc_seg_adds = (int)arc_pending.count;
            [arc_seg_list addObjectsFromArray:arc_pending];
        }
    }
    arc_save_ns += now_ns() - began;
    arc_note(ok ? 4 : 5, err);
    arc_say(1);
}
// At exit: what is not saved yet (an add less than 8 s before, or fewer than 128 since the last save); twice,
// for the adds a failed save moved to a new segment. After what the queue has to do; 10 s at most, should Metal
// not come back from it.
static void save_archive_at_exit(void)
{
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    dispatch_async(archive_save_queue, ^{
        save_archive_now();
        save_archive_now();
        dispatch_semaphore_signal(done);
    });
    if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 10LL * NSEC_PER_SEC))) {
        // The writer still owns the segment state. Do not sample it or
        // let the launcher record a successful preparation.
        fprintf(stderr, "victory_metal: pipeline archive: saves 0, failed 1 (writer timed out)\n");
        return;
    }
    arc_say(1);
}
// After an add, on the queue (`ok` its result, `e` its error, `d` its descriptor): counted, kept
// until the next good save, and the archive to be saved.
static void mark_archive_dirty(void);
static void arc_added(BOOL ok, NSError *e, id d)
{
    arc_note(ok ? 2 : 3, e);
    if (!ok) return;
    [arc_pending addObject:d];
    [arc_seg_list addObject:d];
    arc_seg_adds++;
    arc_seg_draws |= ![d isKindOfClass:[MTLComputePipelineDescriptor class]];
    mark_archive_dirty();
}
// The descriptor of a pipeline just built, which nothing changes from here on, for the archive.
static void arc_add(id d)
{
    dispatch_async(archive_save_queue, ^{
        @autoreleasepool {
            NSError *e = nil;
            u64 t = now_ns();
            BOOL ok = [d isKindOfClass:[MTLComputePipelineDescriptor class]] ? [binary_archive addComputePipelineFunctionsWithDescriptor:d error:&e]
                    : [d isKindOfClass:[MTLRenderPipelineDescriptor class]] ? [binary_archive addRenderPipelineFunctionsWithDescriptor:d error:&e]
                    : [binary_archive addMeshRenderPipelineFunctionsWithDescriptor:d error:&e];
            arc_add_ns += now_ns() - t;
            arc_added(ok, e, d);
        }
    });
}

static void mark_archive_dirty(void)
{
    u64 n = atomic_fetch_add(&archive_dirty_count, 1) + 1;
    // 128 adds since the last save: one now, even while the one 8 s after an add waits (it held 2422 adds back,
    // 538 MB in one save, 15 December); the queue runs them one after the other.
    if (n >= 128 && atomic_exchange(&archive_save_soon, 1) == 0) {
        dispatch_async(archive_save_queue, ^{
            save_archive_now();
            atomic_store(&archive_save_soon, 0);
        });
    } else if (atomic_exchange(&archive_save_scheduled, 1) == 0) {
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 8LL * NSEC_PER_SEC), archive_save_queue, ^{
            save_archive_now();
            atomic_store(&archive_save_scheduled, 0);
        });
    }
}
// Serials are taken and committed under this lock, so they rise in the
// queue's order.
static pthread_mutex_t submit_lock = PTHREAD_MUTEX_INITIALIZER;
// Serial writers hold submit_lock. Release callbacks read from other threads.
static _Atomic u64 last_serial;
static void retire(id object);
// VICTORY_METAL_ERROR_DETAIL=1 (off by default): a submission's command buffer is made with the encoder execution
// status kept (still without retained references), its encoders are labelled (kind, number in the buffer, why a
// compute encoder was opened, a pass's size) and get a signpost at each pipeline they set, and a failed buffer's
// report names the encoders that faulted or were affected (`report_error`). For finding what a GPU address fault
// came from in one run; the labels and signposts cost a string each, so only with the switch.
static int error_detail(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_METAL_ERROR_DETAIL");
        on = v && strcmp(v, "1") == 0;
        if (on) fprintf(stderr, "victory_metal: VICTORY_METAL_ERROR_DETAIL=1: a failed command buffer names its faulted and affected encoders\n");
    }
    return on;
}
// VICTORY_METAL_LABELS=1 (off by default): names for a GPU trace (Instruments, xctrace), which otherwise shows
// "main" for every shader and "Compute Command N" for every encoder. A compute pipeline is labelled "c <fnv>" (its
// container's FNV-1a, as VICTORY_METAL_GPU_TIMES logs it) and a compute encoder "e <fnv>" after the first title
// pipeline it sets. A string per encoder, so only with the switch.
static int metal_labels(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_METAL_LABELS");
        on = v && strcmp(v, "1") == 0;
        if (on) fprintf(stderr, "victory_metal: VICTORY_METAL_LABELS=1: compute pipelines labelled \"c <fnv>\", compute encoders \"e <fnv>\" of their first title pipeline\n");
    }
    return on;
}
// A queue the system has stopped taking submissions from (code 4, "Ignored (for causing prior/excessive GPU
// errors)": after four address faults in one frame every later buffer came back so until the run ended). A
// completed handler notes it (`note_revoked`), only for a buffer of the live queue: `queue_raw` is that queue's
// address, compared and never retained or released, so a handler's thread touches no reference of `queue`
// itself (buffers of a queue already replaced still come back ignored, and must not ask again). The next
// command buffer made under the submit lock makes a new queue and new fences first (`recover_queue_locked`).
static _Atomic int queue_dead;
static _Atomic(void *) queue_raw;
static void recover_queue_locked(void);
static void note_revoked(id<MTLCommandBuffer> done)
{
    if (done.error.code != MTLCommandBufferErrorAccessRevoked) return;
    void *live = atomic_load(&queue_raw);
    if (live && (__bridge void *)done.commandQueue == live) atomic_store(&queue_dead, 1);
}
// PE memory: the last serial the GPU finished, and how many command buffers
// ended in an error.
static _Atomic u64 *completion_word;
// VICTORY_METAL_CPU_TIMES=1: GPU busy time and the idle gaps between one command buffer's end and the next one's start.
static os_unfair_lock gap_lock = OS_UNFAIR_LOCK_INIT;
static double gap_last_end;
static _Atomic u64 gap_busy_ns, gap_idle_ns, gap_big_ns, gap_big_n, gap_cbs;
// The present command buffers' GPU time (not in the PE side's gpu_ns, which sums the title's command buffers).
static _Atomic u64 present_gpu_ns;
// VICTORY_METAL_GPU_BY_PASS (with its table, further on): presents since its last lines, and a command buffer's note.
static _Atomic u64 bp_presents;
static void bp_cb_note(id<MTLCommandBuffer> done);
// What a hole of the GPU, over 1 ms with nothing of ours to run, was spent on: until the title's call that the next
// command buffer is of; from there until it was handed on (its heaps synced, its textures uploaded); until the thread
// that encodes took it; until a present had its drawable (no other has one to wait for); until it was committed; until
// the GPU began. (Where the first two are not known, for work that
// waited for a value or is our own: with the title's.) Every 5 s a line, "gpu holes" (VICTORY_METAL_CPU_TIMES, log only;
// G2 of the 17 December gap review).
enum { HOLE_TITLE, HOLE_PREPARED, HOLE_QUEUED, HOLE_DRAWABLE, HOLE_ENCODED, HOLE_DRIVER, HOLE_PARTS };
static const char *const hole_name[HOLE_PARTS] = {"nothing sent by the title", "preparing the submission", "waiting to be encoded",
                                                  "a present waiting for its drawable", "encoding", "committed, not begun"};
static double hole_ms[HOLE_PARTS], hole_all_ms, hole_longest[1 + HOLE_PARTS], hole_said;
static u64 hole_n, hole_most[HOLE_PARTS];
static double tl_now(void);
// The hole from `from` to `to` (s), before a command buffer of those times (`prepared` 0: not known); under gap_lock.
// Writes the line if it is due.
// `shown`: when a present had its drawable, else 0.
static int hole_note(double from, double to, double prepared, double queued, double encoded, double shown, double committed, char *line, size_t size)
{
    if (queued <= 0 || queued > encoded) queued = encoded;
    if (prepared <= 0 || prepared > queued) prepared = queued;
    const double ends[HOLE_PARTS] = {prepared, queued, encoded, shown > encoded ? shown : encoded, committed, to};
    double at = from, part[HOLE_PARTS];
    int most = 0;
    for (int k = 0; k < HOLE_PARTS; k++) {
        const double end = ends[k] < to ? ends[k] : to;
        part[k] = end > at ? (end - at) * 1e3 : 0;
        if (end > at) at = end;
        if (part[k] > part[most]) most = k;
        hole_ms[k] += part[k];
    }
    hole_most[most]++;
    hole_n++;
    hole_all_ms += (to - from) * 1e3;
    if ((to - from) * 1e3 > hole_longest[0]) {
        hole_longest[0] = (to - from) * 1e3;
        memcpy(hole_longest + 1, part, sizeof part);
    }
    if (hole_said <= 0) hole_said = to;
    if (to - hole_said < 5.0) return 0;
    int n = snprintf(line, size, "victory_metal: gpu holes over 1 ms (%.1f s): %llu, %.1f ms; by what it waited for (ms, the holes it was most of):",
                     to - hole_said, hole_n, hole_all_ms);
    for (int k = 0; k < HOLE_PARTS; k++)
        n += snprintf(line + n, size - (size_t)n, "%s %s %.1f/%llu", k ? "," : "", hole_name[k], hole_ms[k], hole_most[k]);
    n += snprintf(line + n, size - (size_t)n, "; the longest %.1f ms (", hole_longest[0]);
    for (int k = 0; k < HOLE_PARTS; k++) n += snprintf(line + n, size - (size_t)n, "%s%.1f", k ? " + " : "", hole_longest[1 + k]);
    snprintf(line + n, size - (size_t)n, ")\n");
    memset(hole_ms, 0, sizeof hole_ms); memset(hole_most, 0, sizeof hole_most); memset(hole_longest, 0, sizeof hole_longest);
    hole_n = 0; hole_all_ms = 0; hole_said = to;
    return 1;
}
static _Atomic u64 cp_idle_ns[2], cp_hole_ns[2]; // by half of a VICTORY_METAL_AB by frames: the idle before its command buffers, that in holes
// Notes command buffer `done` in the busy and idle sums above (VICTORY_METAL_CPU_TIMES=1); `half` 1 or 2, or 0.
static void gap_note(id<MTLCommandBuffer> done, double prepared, double queued, double encoded, double shown, double committed, int half)
{
    if (done.status != MTLCommandBufferStatusCompleted || done.GPUEndTime <= done.GPUStartTime) return;
    os_unfair_lock_lock(&gap_lock);
    double gap = gap_last_end > 0 ? done.GPUStartTime - gap_last_end : 0;
    char line[900];
    const int due = gap > 0.001 && gap < 1.0 && encoded > 0
        && hole_note(gap_last_end, done.GPUStartTime, prepared, queued, encoded, shown, committed, line, sizeof line);
    if (done.GPUEndTime > gap_last_end) gap_last_end = done.GPUEndTime;
    os_unfair_lock_unlock(&gap_lock);
    if (due) fputs(line, stderr);
    atomic_fetch_add(&gap_busy_ns, (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9));
    atomic_fetch_add(&gap_cbs, 1);
    if (gap > 0 && gap < 1.0) {
        atomic_fetch_add(&gap_idle_ns, (u64)(gap * 1e9));
        if (half == 1 || half == 2) {
            atomic_fetch_add(&cp_idle_ns[half - 1], (u64)(gap * 1e9));
            if (gap > 0.001) atomic_fetch_add(&cp_hole_ns[half - 1], (u64)(gap * 1e9));
        }
        if (gap > 0.001) { atomic_fetch_add(&gap_big_ns, (u64)(gap * 1e9)); atomic_fetch_add(&gap_big_n, 1); }
    }
}
// Barriers the title asked for inside compute encoders: sent / left out (VICTORY_METAL_SERIAL_NO_BARRIER), and dispatches.
static _Atomic u64 bar_sent, bar_skipped, disp_n;
// Log only (the statistics line): barriers met in a compute encoder with writes not yet behind one, by the next
// command that is no barrier: the buffer's end, a blit, a render pass (each ends the encoder anyway: where
// macbox-gdk 34b7ff1's fence runs would end it at the barrier and send no memory barrier), or more compute.
static _Atomic u64 fr_end, fr_blit, fr_pass, fr_compute;
// And of the barriers with hints (K_BARRIER_*, VICTORY_METAL_ENHANCED_BARRIERS on the PE side): compute barriers of
// one scope, for resources, left out (none in compute, or nothing unsynced in their scope); render barriers left out.
static _Atomic u64 bar_narrow, bar_res, bar_no_compute, bar_no_render;
// Indirect dispatches (K_INDIRECT of kind 2), for the VICTORY_METAL_CPU_TIMES line: runs of them clamped by one
// dispatch of ours (IC_RUNS) and the records clamped in those (IC_JOBS are the commands); the memory barriers put
// before a clamp (work since the last barrier) and after it (VICTORY_METAL_CLAMP_NO_SPLIT=1), and the encoders ended
// and begun anew after it instead (without that switch); commands and records run from the clamped copy, and
// commands and records run straight from the title's buffer (VICTORY_METAL_INDIRECT_NO_CLAMP=1).
enum { IC_RUNS, IC_JOBS, IC_BAR_BEFORE, IC_BAR_AFTER, IC_SPLITS, IC_CLAMPED, IC_CLAMPED_RECORDS, IC_DIRECT, IC_DIRECT_RECORDS, IC_COUNTERS };
static _Atomic u64 ic_n[IC_COUNTERS];
// VICTORY_METAL_INDIRECT_NO_CLAMP=1 (a measurement, off by default): an indirect dispatch with no count buffer,
// whose records lie at multiples of 4 bytes, reads its groups straight from the title's buffer (x, y, z first in
// each record, as Metal reads them): no clamp dispatch of ours and no barrier or encoder split after it. Nothing
// bounds the groups then: arguments a dropped or wrong pass left can run the GPU until the system ends the
// command buffer, and a list's budget is not kept. One with a count buffer is clamped as before (only the clamp
// reads the count).
static int indirect_no_clamp(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_METAL_INDIRECT_NO_CLAMP");
        on = v && strcmp(v, "1") == 0;
        if (on) fprintf(stderr, "victory_metal: VICTORY_METAL_INDIRECT_NO_CLAMP=1: indirect dispatches without a count buffer read the title's arguments unclamped (a measurement)\n");
    }
    return on;
}
// Whether the K_INDIRECT command with operands `c` (kind 2) runs straight from the title's buffer.
static inline int indirect_direct(const u64 *c)
{
    return indirect_no_clamp() && c[1] && !c[5] && ((c[2] | c[3]) & 3) == 0;
}
// VICTORY_METAL_RR_FRAG_WAIT=1: render passes that waited for the fence only before their fragment stage.
static _Atomic u64 rr_frag_waits;
// VICTORY_METAL_RR_FRAG_WAIT as a level: unset or 0 off; 1 a pass right after a pass with no barrier since the one
// before began waits for the fence only before its fragment stage; 2 also with barriers between; 3 also a pass whose
// pass prep encoder came right after a render pass (that encoder waits and updates `gfence` only, the pass waits for
// `gfence` before its object, mesh and vertex stages and for `fence` before its fragment stage). A value that is not
// a number (but not "0") is 1, as before.
static int rr_frag_level(void)
{
    static int level = -1;
    if (level < 0) {
        const char *e = getenv("VICTORY_METAL_RR_FRAG_WAIT");
        level = 0;
        if (e && strcmp(e, "0") != 0) { level = atoi(e); if (level < 1) level = 1; if (level > 3) level = 3; }
        if (level >= 3 && !gfence) level = 2;
    }
    return level;
}
// Render passes that follow one another with nothing between: all / same targets / same targets and no clear (one pass would do).
static _Atomic u64 bp_pairs, bp_same, bp_merge, bp_bar, bp_passes;
// The same question past what the stream holds between two passes (the census above sees only passes with
// nothing between, and every list's passes are parted from the next list's by a barrier at least): each pass
// against the one before it, by what lay between them: nothing, barriers only, compute work (dispatches, depth
// syncs, UAV clears, the ambient passes), copies only, or several of these. Per kind: pairs, pairs with the same
// targets, and of those the ones with no clear (one pass would do, were the encoder kept). `bpx_one`: passes that
// continue the one before (same targets, no clear, nothing or barriers between); of them with pass prep jobs
// (their indirect clamps and merged runs would have to run before the pass they continue), and of 0.3 megapixels
// or more. `bpx_aba`: passes with other targets than the one before but those of the pass before that (two
// target sets taking turns). The state is kept across submissions (all under the submit lock); a present starts
// it anew. Log only: the VICTORY_METAL_CPU_TIMES line, and with VICTORY_METAL_GPU_TIMES the continuing passes'
// GPU time and the gaps before them.
enum { BPB_NONE, BPB_BARRIER, BPB_COMPUTE, BPB_BLIT, BPB_MIXED, BPB_KINDS };
static const char *const bpb_name[BPB_KINDS] = {"nothing", "barriers", "compute", "copies", "mixed"};
static _Atomic u64 bpx_pairs[BPB_KINDS], bpx_same[BPB_KINDS], bpx_merge[BPB_KINDS];
static _Atomic u64 bpx_one, bpx_one_prep, bpx_one_big, bpx_aba;
static u64 bpx_prev[52], bpx_prev2[52];
static int bpx_have, bpx_have2, bpx_open;
static unsigned bpx_between;
// Mesh draws by how they reach Metal, with VICTORY_METAL_GPU_TIMES set and nothing else (the read-back below adds
// a blit encoder and a buffer to each command buffer with mesh draws, which a run that measures frame rate with
// VICTORY_METAL_CPU_TIMES or VICTORY_METAL_QUEUE_STATS alone must not pay). Log only, a line every 5 s:
// commands, their mesh thread groups (x * y * z of the
// arguments Metal runs), the commands with no group at all (draws the title's culling emptied still cost a
// command), and threads (groups times the threads of a group: the vertex and primitive slots a group's mesh
// function has, which the translation fills to the declared maximum, `victory-shader`'s `mesh_prologue`).
// MQ_INDIRECT: a record of an indirect mesh draw, its clamped arguments; MQ_MERGED: a merged run's one draw
// (VICTORY_MERGE_DRAWS), its summed arguments; MQ_GEOMETRY: a record through the geometry emulation; MQ_DIRECT:
// draws whose groups the stream gives (counted as encoded). The first three are written by the GPU into the
// command buffer's scratch: the scratch is copied once after the buffer's work (it may be reused before the
// completed handler runs) and read there, as VICTORY_METAL_SPLIT_FNV reads its dispatches' groups.
enum { MQ_INDIRECT, MQ_MERGED, MQ_GEOMETRY, MQ_DIRECT, MQ_KINDS };
static const char *const mq_name[MQ_KINDS] = {"indirect", "merged runs", "geometry emulation", "direct"};
static _Atomic u64 mq_cmds[MQ_KINDS], mq_groups[MQ_KINDS], mq_none[MQ_KINDS], mq_threads[MQ_KINDS], mq_most, mq_presents, mq_said_ns;
static _Atomic u64 pull_presents; // VICTORY_METAL_MESH_PULL: presents since its last line (`pull_say`)
// VICTORY_METAL_GPU_TIMES, log only: what the passes' attachments load and store (a tile GPU reads a loaded attachment
// from memory before the pass and writes a stored one after it), by whether Apple GPUs may keep the texture compressed
// without loss: a colour texture not with pixel format views or shader write in its usage (its root's: a view has its
// texture's). Depth is compressed with format views too (measured on an M1 Max, depthview3.m, 17 Dec 2026: the same
// time a pass and the same allocated size with the flag and without, where a texture with allowGPUOptimizedContents off
// takes twice the time and has no room for the metadata; a colour texture loses that room with either flag). Bytes
// are those of the pass's size as if not compressed; a pass merged into the one before loads and stores nothing. PA_*:
// depth and stencil; colour that may be compressed, that may not for format views alone, and that may not for shader
// write.
enum { PA_DEPTH, PA_COLOUR, PA_COLOUR_VIEWS, PA_COLOUR_WRITE, PA_KINDS };
static const char *const pa_name[PA_KINDS] = {"depth", "colour compressible",
                                              "colour with format views", "colour with shader write"};
// The kinds not compressible, by size, format and usage (under pa_lock; what does not fit is in the sums alone).
enum { PA_SHAPES = 64 };
static struct pa_shape { uint32_t w, h, format, usage; u64 bytes, times; } pa_shapes[PA_SHAPES];
static int pa_shape_n;
static u64 pa_load[PA_KINDS], pa_store[PA_KINDS], pa_loads[PA_KINDS], pa_stores[PA_KINDS];
static os_unfair_lock pa_lock = OS_UNFAIR_LOCK_INIT;
static _Atomic u64 pa_presents, pa_said_ns;
// VICTORY_METAL_AB=clearpass (`ab_clearpass`): the half of the last command buffer submitted with a pass (1 A, 2 B;
// 0 none yet), and the presents after one of each.
static _Atomic int cp_last;
static _Atomic int ab_b; // VICTORY_METAL_AB: this window is B (the switch on)
enum { AB_FRAMES = 64 }; // presents a half lasts at a time (`ab_by_frames`)
static int ab_by_frames(void);
static void present_half(void);
static _Atomic u64 present_no; // presents asked for so far, with a window or without (VICTORY_METAL_LIGHT_EVERY)
static _Atomic u64 cp_presents[2];
// Bytes a texel of the formats attachments have (MTLPixelFormat's numbers); `stencil`: the stencil plane alone.
static u64 pa_texel(MTLPixelFormat f, int stencil)
{
    if (stencil) return 1;
    if (f == MTLPixelFormatDepth16Unorm) return 2;
    if (f >= 250 && f < 270) return 4; // the depth plane
    return f < 20 ? 1 : f < 50 ? 2 : f < 100 ? 4 : f < 120 ? 8 : f < 130 ? 16 : 4;
}
static void pa_note(id<MTLTexture> t, MTLLoadAction load, MTLStoreAction store, u64 w, u64 h, u64 layers, int depth, int stencil)
{
    int loads = load == MTLLoadActionLoad, stores = store == MTLStoreActionStore;
    if (!t || (!loads && !stores)) return;
    __unsafe_unretained id<MTLTexture> root = t.parentTexture ? t.parentTexture : t;
    MTLTextureUsage usage = root.usage;
    int write = usage == MTLTextureUsageUnknown || (usage & (MTLTextureUsageShaderWrite | 0x20)) != 0; // (0x20: shader atomics)
    int views = (usage & MTLTextureUsagePixelFormatView) != 0;
    int kind = depth ? PA_DEPTH : write ? PA_COLOUR_WRITE : views ? PA_COLOUR_VIEWS : PA_COLOUR;
    u64 bytes = w * h * (layers ? layers : 1) * (root.sampleCount ? root.sampleCount : 1) * pa_texel(root.pixelFormat, stencil);
    os_unfair_lock_lock(&pa_lock);
    if (loads) { pa_load[kind] += bytes; pa_loads[kind]++; }
    if (stores) { pa_store[kind] += bytes; pa_stores[kind]++; }
    if (kind != PA_DEPTH && kind != PA_COLOUR) {
        uint32_t f = (uint32_t)root.pixelFormat, u = (uint32_t)usage;
        int i = 0;
        while (i < pa_shape_n && !(pa_shapes[i].w == w && pa_shapes[i].h == h && pa_shapes[i].format == f && pa_shapes[i].usage == u)) i++;
        if (i == pa_shape_n && i < PA_SHAPES)
            pa_shapes[pa_shape_n++] = (struct pa_shape){(uint32_t)w, (uint32_t)h, f, u, 0, 0};
        if (i < pa_shape_n) { pa_shapes[i].bytes += bytes * (u64)(loads + stores); pa_shapes[i].times++; }
    }
    os_unfair_lock_unlock(&pa_lock);
}
static u64 now_ns(void);
// Every 5 s, from a completed handler: MiB a present loaded and stored of each kind, and the six shapes with the most.
static void pa_say(void)
{
    u64 now = now_ns(), last = atomic_load(&pa_said_ns);
    if (now - last < 5000000000ull || !atomic_compare_exchange_strong(&pa_said_ns, &last, now)) return;
    u64 presents = atomic_exchange(&pa_presents, 0);
    u64 load[PA_KINDS], store[PA_KINDS], loads[PA_KINDS], stores[PA_KINDS];
    struct pa_shape top[PA_SHAPES];
    os_unfair_lock_lock(&pa_lock);
    memcpy(load, pa_load, sizeof load); memcpy(store, pa_store, sizeof store);
    memcpy(loads, pa_loads, sizeof loads); memcpy(stores, pa_stores, sizeof stores);
    memset(pa_load, 0, sizeof pa_load); memset(pa_store, 0, sizeof pa_store);
    memset(pa_loads, 0, sizeof pa_loads); memset(pa_stores, 0, sizeof pa_stores);
    int n = pa_shape_n;
    memcpy(top, pa_shapes, sizeof top[0] * (size_t)n);
    pa_shape_n = 0;
    os_unfair_lock_unlock(&pa_lock);
    u64 any = 0;
    for (int k = 0; k < PA_KINDS; k++) any += loads[k] + stores[k];
    if (!last || !any) return; // the first window starts here
    double per = 1.0 / (double)(presents ? presents : 1), mib = per / 1048576.0;
    char line[1800];
    int at = snprintf(line, sizeof line, "victory_metal: pass attachments (5 s, %llu presents), MiB (passes) a present loaded + stored:", presents);
    for (int k = 0; k < PA_KINDS && at < (int)sizeof line; k++)
        at += snprintf(line + at, sizeof line - (size_t)at, "%s %s %.1f (%.1f) + %.1f (%.1f)", k ? "," : "", pa_name[k],
                       (double)load[k] * mib, (double)loads[k] * per, (double)store[k] * mib, (double)stores[k] * per);
    if (n && at < (int)sizeof line) at += snprintf(line + at, sizeof line - (size_t)at, "; not compressible, the most:");
    for (int i = 0; i < 6 && i < n; i++) {
        int m = i;
        for (int j = i + 1; j < n; j++) if (top[j].bytes > top[m].bytes) m = j;
        struct pa_shape s = top[m]; top[m] = top[i]; top[i] = s;
        if (at < (int)sizeof line)
            at += snprintf(line + at, sizeof line - (size_t)at, "%s %ux%u format %u usage %#x %.1f (%.1f)", i ? "," : "", s.w, s.h, s.format, s.usage,
                           (double)s.bytes * mib, (double)s.times * per);
    }
    fprintf(stderr, "%s\n", line);
}
struct mq_job { u64 off; uint32_t kind, threads; };
static int mesh_count_on(void)
{
    static int on = -1;
    if (on < 0) on = getenv("VICTORY_METAL_GPU_TIMES") != NULL;
    return on;
}
static void mq_note(int kind, u64 groups, u64 threads)
{
    atomic_fetch_add(&mq_cmds[kind], 1);
    atomic_fetch_add(&mq_groups[kind], groups);
    atomic_fetch_add(&mq_threads[kind], groups * threads);
    if (!groups) atomic_fetch_add(&mq_none[kind], 1);
    u64 most = atomic_load(&mq_most);
    while (groups > most && !atomic_compare_exchange_weak(&mq_most, &most, groups)) {}
}
// Every 5 s, from a completed handler.
static u64 now_ns(void);
static void mq_say(void)
{
    u64 now = now_ns(), last = atomic_load(&mq_said_ns);
    if (now - last < 5000000000ull || !atomic_compare_exchange_strong(&mq_said_ns, &last, now)) return;
    if (!last) return; // the first window starts here
    char line[700];
    int n = snprintf(line, sizeof line, "victory_metal: mesh draws (5 s, %llu presents; commands/groups/commands with no group/threads):",
                     atomic_exchange(&mq_presents, 0));
    for (int k = 0; k < MQ_KINDS; k++)
        n += snprintf(line + n, sizeof line - n, " %s %llu/%llu/%llu/%llu%s", mq_name[k], atomic_exchange(&mq_cmds[k], 0),
                      atomic_exchange(&mq_groups[k], 0), atomic_exchange(&mq_none[k], 0), atomic_exchange(&mq_threads[k], 0),
                      k + 1 < MQ_KINDS ? "," : "");
    snprintf(line + n, sizeof line - n, "; most groups in one command %llu", atomic_exchange(&mq_most, 0));
    fprintf(stderr, "%s\n", line);
}
// Whether pass `o` has the targets of pass `p` (K_PASS operands); `clear`: whether `o` clears any of them.
static int bpx_same_targets(const u64 *o, const u64 *p, int *clear)
{
    int same = 1;
    *clear = 0;
    for (int q = 0; q < 8; q++) {
        if (o[5 * q] != p[5 * q] || o[5 * q + 1] != p[5 * q + 1]) same = 0;
        if (o[5 * q] && (o[5 * q + 2] & 0xff) % 3 == 1) *clear = 1;
    }
    if (o[40] != p[40] || o[41] != p[41] || o[44] != p[44] || o[45] != p[45]) same = 0;
    if (o[48] != p[48] || o[49] != p[49] || o[50] != p[50] || o[51] != p[51]) same = 0;
    if (o[40] && (o[42] & 0xff) % 3 == 1) *clear = 1;
    if (o[44] && (o[46] & 0xff) % 3 == 1) *clear = 1;
    return same;
}
// VICTORY_MERGE_DRAWS=1: a run of indirect mesh draws of one pipeline with only their user data changing between
// them runs as one indirect draw of the merged pipeline (victory-shader `Options::merged_draws`), which finds each
// thread group's draw in a draw table: dwords 0 the draws, 1 and 2 the mesh stage's user-data stride and first row,
// 3 and 4 the pixel stage's, from 8 each draw's first group in the merged grid and then the grid's end. A compute
// pass before the render pass sums the draws' groups (`merge_runs`). Counters per 5 s with
// VICTORY_METAL_GPU_TIMES (`merge_n`).
static int merge_draws_on(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("VICTORY_MERGE_DRAWS");
        on = e && !strcmp(e, "1");
        if (on) fprintf(stderr, "victory_metal: VICTORY_MERGE_DRAWS=1: runs of indirect mesh draws run as one draw each\n");
    }
    return on;
}
enum { MERGE_IN, MERGE_OUT, MERGE_RUNS, MERGE_MERGED, MERGE_NOT_ARGS_ONLY, MERGE_OUTSIDE, MERGE_COUNTED,
       MERGE_NO_VARIANT, MERGE_SPLIT, MERGE_NO_SPACE, MERGE_COUNTERS };
static _Atomic u64 merge_n[MERGE_COUNTERS];
// MERGE_NOT_ARGS_ONLY by the kind (K_*, 31 for any above) of the first command other than arguments after
// the run's last draw: what breaks runs (VICTORY_METAL_GPU_TIMES prints it with the merge line).
static _Atomic u64 merge_break[32];
static const char *const k_name[32] = {
    "?", "dispatch", "barrier", "copy", "fill", "pass", "end pass", "render pipeline", "raster", "viewports",
    "scissors", "blend color", "stencil ref", "args", "draw", "draw indexed", "draw mesh", "upload", "download",
    "draw geometry", "copy texture", "indirect", "vertex buffers", "sync depth", "ambient", "clear uav",
    "expand rects indirect", "margs", "pargs", "?", "?", "other"};
// At most 128 draws a run (the merged program's search takes seven steps), 512 runs a pass.
#define MERGE_MAX_RUN 128
struct merge_run {
    u64 pipeline;         // the merged pipeline
    u64 table_off;        // the draw table, in scratch
    u64 args_off;         // the merged draw's arguments {groups, 1, 1}, in scratch
    const u64 *margs[4];  // the run's first draw's K_MARGS operands by stage (fragment 1, mesh 2)
    u64 groups;           // a run of direct draws (K_DRAW_MESH): its groups in all, known here (`args_off` unused)
};
// A run of direct mesh draws (K_DRAW_MESH, each with its K_MARGS, `victory-gpu`'s VICTORY_MERGE_DIRECT) of one
// pipeline, with only their arguments between them and groups in x alone, runs as one draw of the merged pipeline
// too: their groups are in the stream, so the draw table is written here and no compute pass sums anything.
// `dmm_*`: such runs and the draws they took, per 5 s with VICTORY_METAL_GPU_TIMES.
static _Atomic u64 dmm_runs, dmm_draws;
struct merge_job {
    uint32_t table_off, addrs_off, args_off, n;
};
static const char *MERGE_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct MergeJob { uint table_off, addrs_off, args_off, n; };\n"
    "kernel void merge_runs(device const MergeJob *jobs [[buffer(0)]], device uchar *base [[buffer(1)]],\n"
    "                       uint tg [[threadgroup_position_in_grid]], uint lane [[thread_index_in_threadgroup]]) {\n"
    "    threadgroup uint sums[128];\n"
    "    MergeJob j = jobs[tg];\n"
    "    device uint *table = (device uint *)(base + j.table_off);\n"
    "    device const ulong *addrs = (device const ulong *)(base + j.addrs_off);\n"
    "    uint groups = 0;\n"
    "    if (lane < j.n) {\n"
    "        device const uint *a = (device const uint *)addrs[lane];\n"
    "        groups = min(a[0], 65535u) * min(a[1], 1u) * min(a[2], 1u);\n"
    "    }\n"
    "    sums[lane] = groups;\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    for (uint step = 1; step < 128; step <<= 1) {\n"
    "        uint add = lane >= step ? sums[lane - step] : 0u;\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        sums[lane] += add;\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    }\n"
    "    if (lane < j.n) table[8 + lane] = sums[lane] - groups;\n"
    "    if (lane == 0) {\n"
    "        uint end = sums[j.n - 1];\n"
    "        table[8 + j.n] = end;\n"
    "        uint total = min(end, 65535u);\n"
    "        device uint *g = (device uint *)(base + j.args_off);\n"
    "        g[0] = total; g[1] = total ? 1u : 0u; g[2] = total ? 1u : 0u;\n"
    "    }\n"
    "}\n";
static id<MTLComputePipelineState> merge_runs_pipeline(void)
{
    static id<MTLComputePipelineState> made;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:MERGE_SOURCE] options:nil error:&e];
        id<MTLFunction> f = [l newFunctionWithName:@"merge_runs"];
        made = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
        if (!made) fprintf(stderr, "victory_metal: the draw merge's compute did not build: %s\n", e.localizedDescription.UTF8String ?: "?");
    });
    return made;
}
// Whether two draws' K_MARGS operands (`a`, `b`, either may be NULL) agree everywhere but in their user data and the
// draw-table address: one merged draw can take both.
static int margs_alike(const u64 *a, const u64 *b)
{
    if (!a || !b) return a == b;
    for (int i = 0; i < 9; i++) if (i != 1 && a[i] != b[i]) return 0;
    const uint8_t *x = (const uint8_t *)(uintptr_t)a[1], *y = (const uint8_t *)(uintptr_t)b[1];
    u64 len = a[2], u0 = a[5], u1 = a[5] + 4 * a[6], t0 = a[7], t1 = a[7] == ~0ull ? a[7] : a[7] + 8;
    if (!x || !y) return 0;
    for (u64 at = 0; at < len;) {
        if (at >= u0 && at < u1) { at = u1; continue; }
        if (t0 != ~0ull && at >= t0 && at < t1) { at = t1; continue; }
        u64 end = len;
        if (u0 > at && u0 < end) end = u0;
        if (t0 != ~0ull && t0 > at && t0 < end) end = t0;
        if (memcmp(x + at, y + at, end - at)) return 0;
        at = end;
    }
    return 1;
}
// (OBJ is defined further down the file.)
#define MERGE_OBJ(handle) ((__bridge id)(void *)(uintptr_t)(handle))
// One stage's root arguments `bytes` (with a GPU address written at `patch` if not ~0) at buffer 2 and its heaps at
// 0 and 1, as K_ARGS binds them; through the argument ring when it has room.
static void merge_bind(id<MTLRenderCommandEncoder> render, int stage, id<MTLBuffer> tlab, uint8_t *tlab_ptr, u64 *tlab_used,
                       u64 tlab_cap, int *cur_rtlab, u64 (*cur_rh)[2], const void *bytes, u64 len, u64 h0, u64 h1,
                       u64 patch, u64 value)
{
    uint8_t local[4096];
    const void *src = bytes;
    int use_tlab = tlab_ptr && len && *tlab_used + len <= tlab_cap;
    u64 toff = 0;
    if (use_tlab) {
        toff = *tlab_used;
        memcpy(tlab_ptr + toff, bytes, len);
        if (patch != ~0ull && patch + 8 <= len) memcpy(tlab_ptr + toff + patch, &value, 8);
        *tlab_used += (len + 15) & ~15ull;
    } else if (patch != ~0ull && len <= sizeof local && patch + 8 <= len) {
        memcpy(local, bytes, len);
        memcpy(local + patch, &value, 8);
        src = local;
    }
    if (stage == 1) {
        if (h0 && cur_rh[1][0] != h0) { [render setFragmentBuffer:MERGE_OBJ(h0) offset:0 atIndex:0]; cur_rh[1][0] = h0; }
        if (h1 && cur_rh[1][1] != h1) { [render setFragmentBuffer:MERGE_OBJ(h1) offset:0 atIndex:1]; cur_rh[1][1] = h1; }
        if (use_tlab) {
            if (!cur_rtlab[1]) { [render setFragmentBuffer:tlab offset:toff atIndex:2]; cur_rtlab[1] = 1; }
            else [render setFragmentBufferOffset:toff atIndex:2];
        } else if (len) { [render setFragmentBytes:src length:len atIndex:2]; cur_rtlab[1] = 0; }
    } else if (stage == 2) {
        if (h0 && cur_rh[2][0] != h0) { [render setMeshBuffer:MERGE_OBJ(h0) offset:0 atIndex:0]; cur_rh[2][0] = h0; }
        if (h1 && cur_rh[2][1] != h1) { [render setMeshBuffer:MERGE_OBJ(h1) offset:0 atIndex:1]; cur_rh[2][1] = h1; }
        if (use_tlab) {
            if (!cur_rtlab[2]) { [render setMeshBuffer:tlab offset:toff atIndex:2]; cur_rtlab[2] = 1; }
            else [render setMeshBufferOffset:toff atIndex:2];
        } else if (len) { [render setMeshBytes:src length:len atIndex:2]; cur_rtlab[2] = 0; }
    }
}
// Encoders made, and the blit-type commands behind the blit ones.
static _Atomic u64 enc_compute, enc_blit, cmd_copy, cmd_fill, cmd_upload, cmd_copytex, cmd_download, cmd_clearuav;
// VICTORY_METAL_CPU_TIMES=1: compute encoders by why they were opened (ENC_*), and depth twin syncs by mode
// (K_SYNC_DEPTH: 0 u16->d, 1 d->u16, 2 u32->d, 3 d->u32, 4 u8->s, 5 s->u8) with the texels' bytes they move.
enum { ENC_TITLE, ENC_PASS_PREP, ENC_INDIRECT_SPLIT, ENC_DEPTH_SYNC, ENC_CLEAR_UAV, ENC_MESH_PULL, ENC_CAUSES };
static _Atomic u64 enc_cause[ENC_CAUSES], sync_depth_n[6], sync_depth_bytes;
// VICTORY_METAL_TIMELINE=1: every 20 s the last 40 command buffers (commit, GPU start and end, completed handler) and the
// presents between them, in ms from the first commit: where a frame waits.
struct tl_ev { u64 serial; double commit, gs, ge, hdl; unsigned ne_c, nd, ne_r, ndraw; };
static struct tl_ev tl_ring[64];
static unsigned tl_head;
static double tl_pres[32];
static unsigned tl_phead;
static os_unfair_lock tl_lock = OS_UNFAIR_LOCK_INIT;
static double tl_last_dump;
static int tl_slow;      // a present came more than tl_limit ms after the one before: dump at the next completed buffer
static double tl_slow_at, tl_slow_gap, tl_slow_before[3];
static double tl_now(void)
{
    static mach_timebase_info_data_t base;
    if (!base.denom) mach_timebase_info(&base);
    return (double)mach_absolute_time() * base.numer / base.denom / 1e9;
}
static int tl_on(void)
{
    static int on = -1;
    if (on < 0) on = getenv("VICTORY_METAL_TIMELINE") != NULL;
    return on;
}
// VICTORY_METAL_TIMELINE=<ms>[,<s>] (ms 10 or more): a slow frame is a present more than <ms> after the one before
// (else 45 ms), a dump comes at most once in <s> seconds (else 6), and only for slow frames (no dump every 60 s).
static double tl_limit_s = 0.045, tl_space_s = 6.0;
static int tl_slow_only;
static void tl_setup(void)
{
    static int done;
    if (done) return;
    done = 1;
    const char *v = getenv("VICTORY_METAL_TIMELINE");
    double ms = v ? atof(v) : 0;
    if (ms < 10) return;
    tl_limit_s = ms / 1e3; tl_slow_only = 1;
    const char *c = strchr(v, ',');
    if (c && atof(c + 1) > 0) tl_space_s = atof(c + 1);
    fprintf(stderr, "victory_metal: VICTORY_METAL_TIMELINE=%s: the command buffers around a present more than %.0f ms after the one before, at most once in %.1f s\n", v, ms, tl_space_s);
}
static void tl_dump(void)
{
    unsigned n = tl_head < 40 ? tl_head : 40, first = tl_head - n;
    double t0 = tl_ring[first % 64].commit;
    for (unsigned i = 0; i < n; i++) {
        struct tl_ev *e = &tl_ring[(first + i) % 64];
        double prev = i ? tl_ring[(first + i - 1) % 64].commit : t0 - 1;
        for (unsigned k = 0; k < 32 && k < tl_phead; k++) {
            double pt = tl_pres[k];
            if (pt > prev && pt <= e->commit) fprintf(stderr, "victory_metal: timeline PRESENT +%.2f\n", (pt - t0) * 1e3);
        }
        fprintf(stderr, "victory_metal: timeline s%llu commit +%.2f gpu +%.2f..+%.2f (%.2f ms) handler +%.2f | %u compute enc %u dispatches, %u passes %u draws\n", e->serial,
                (e->commit - t0) * 1e3, (e->gs - t0) * 1e3, (e->ge - t0) * 1e3, (e->ge - e->gs) * 1e3, (e->hdl - t0) * 1e3, e->ne_c, e->nd, e->ne_r, e->ndraw);
    }
}
static _Atomic u64 *error_word;
// Nanoseconds the GPU spent running command buffers, summed.
static _Atomic u64 *gpu_word;

static u64 now_ns(void)
{
    static mach_timebase_info_data_t base;
    if (!base.denom) mach_timebase_info(&base);
    return mach_absolute_time() * base.numer / base.denom;
}

#define SAY(field, ...) snprintf(field, sizeof(field), __VA_ARGS__)
#define OBJ(handle) ((__bridge id)(void *)(uintptr_t)(handle))

static u64 hand_out(id object) { return (u64)(uintptr_t)(__bridge_retained void *)object; }

// Textures promoted to one with more usage (`promote_texture`): the old texture's handle and each of its
// views' handles name the new texture or its view of the same place wherever a stream or a present names
// them, so that commands recorded before the promotion and submitted after it use the new one. Each entry
// holds its new object and goes when release_handle lets go of its old handle (VIctory releases a handle
// only once no recorded or in-flight stream names it), never earlier, and never later: a released handle's
// address may come back as another object's.
static os_unfair_lock remap_lock = OS_UNFAIR_LOCK_INIT;
static NSMutableDictionary<NSNumber *, id> *remap_map;
static _Atomic u64 remap_n;
static u64 remap_slow(u64 handle)
{
    os_unfair_lock_lock(&remap_lock);
    id to = remap_map[@(handle)];
    os_unfair_lock_unlock(&remap_lock);
    return to ? (u64)(uintptr_t)(__bridge void *)to : handle;
}
static inline u64 remap(u64 handle)
{
    return handle && atomic_load_explicit(&remap_n, memory_order_acquire) ? remap_slow(handle) : handle;
}
// A texture a stream or a present names: its promoted twin, if it has one.
#define TOBJ(handle) OBJ(remap(handle))
static void remap_drop(u64 handle)
{
    if (!atomic_load_explicit(&remap_n, memory_order_acquire)) return;
    @autoreleasepool {
        id gone = nil;
        os_unfair_lock_lock(&remap_lock);
        NSNumber *k = @(handle);
        gone = remap_map[k];
        if (gone) { [remap_map removeObjectForKey:k]; atomic_fetch_sub(&remap_n, 1); }
        os_unfair_lock_unlock(&remap_lock);
        gone = nil;
    }
}

// Bytes held outside the heap pools, by kind: wrapped title memory, standalone
// buffers and standalone textures. Printed by say_memory.
static _Atomic long long mem_wrap, mem_buf, mem_tex;
// make_buffer's buffers (the title's physical-page sections, mostly): made in the buffer heaps and let go from them
// (count, bytes), and made standalone; with the released objects still held for the GPU (VICTORY_METAL_HOLD_RELEASE),
// printed by say_memory as a "section buffers" line: whether the "buf heaps" use that grows in play is sections the
// title keeps or ones that never come back. Counting only, always on (a few atomic adds a section).
static _Atomic u64 sb_made_n, sb_made_b, sb_solo_n, sb_solo_b, sb_gone_n, sb_gone_b;
static unsigned long held_count(void);
static NSMutableArray<id<MTLHeap>> *tex_heaps, *rt_heaps, *buf_heaps;
// Guard the pools: tex_heap_lock for tex_heaps and rt_heaps, buf_heap_lock for buf_heaps.
static os_unfair_lock tex_heap_lock = OS_UNFAIR_LOCK_INIT;
static os_unfair_lock buf_heap_lock = OS_UNFAIR_LOCK_INIT;
static double pool_used;
static double pool_gib(NSMutableArray<id<MTLHeap>> *pool, int *n)
{
    double t = 0, u = 0;
    *n = (int)pool.count;
    for (id<MTLHeap> h in pool) { t += h.size; u += h.usedSize; }
    pool_used = u / 1073741824.0;
    return t / 1073741824.0;
}

// GPU memory and residency summary, reported on GPU errors and refused wraps.
static void say_memory(const char *when)
{
    int nt = 0, nr = 0, nb = 0;
    // Other threads add and prune heaps meanwhile: enumerating a pool unlocked threw NSGenericException.
    os_unfair_lock_lock(&tex_heap_lock);
    double gt = pool_gib(tex_heaps, &nt), ut = pool_used, gr = pool_gib(rt_heaps, &nr), ur = pool_used;
    os_unfair_lock_unlock(&tex_heap_lock);
    os_unfair_lock_lock(&buf_heap_lock);
    double gb = pool_gib(buf_heaps, &nb), ub = pool_used;
    os_unfair_lock_unlock(&buf_heap_lock);
    fprintf(stderr, "victory_metal: by kind: wraps %.2f GiB, buffers %.2f GiB, textures %.2f GiB, tex heaps %d (%.2f GiB, %.2f used), rt heaps %d (%.2f GiB, %.2f used), buf heaps %d (%.2f GiB, %.2f used)\n",
            mem_wrap / 1073741824.0, mem_buf / 1073741824.0, mem_tex / 1073741824.0, nt, gt, ut, nr, gr, ur, nb, gb, ub);
    os_unfair_lock_lock(&residency_lock);
    u64 resident = residency.allocatedSize, count = residency.allocationCount;
    os_unfair_lock_unlock(&residency_lock);
    fprintf(stderr, "victory_metal: memory at %s: device %.1f GiB allocated of %.1f GiB working set; residency set %.1f GiB in %llu allocations\n",
            when, device.currentAllocatedSize / 1073741824.0, device.recommendedMaxWorkingSetSize / 1073741824.0,
            resident / 1073741824.0, count);
    {
        static u64 p_made_n, p_made_b, p_gone_n, p_gone_b;
        const u64 mn = atomic_load(&sb_made_n), mb = atomic_load(&sb_made_b), gn = atomic_load(&sb_gone_n), gb2 = atomic_load(&sb_gone_b);
        fprintf(stderr, "victory_metal: section buffers: in heaps made %llu (%.1f MiB) and let go %llu (%.1f MiB) since the line before; "
                "live %lld (%.1f MiB); made %llu (%.1f MiB) and let go %llu (%.1f MiB) in all; standalone made %llu (%.1f MiB); "
                "released objects held for the GPU %lu\n",
                mn - p_made_n, (mb - p_made_b) / 1048576.0, gn - p_gone_n, (gb2 - p_gone_b) / 1048576.0,
                (long long)(mn - gn), ((double)mb - (double)gb2) / 1048576.0, mn, mb / 1048576.0, gn, gb2 / 1048576.0,
                atomic_load(&sb_solo_n), atomic_load(&sb_solo_b) / 1048576.0, held_count());
        p_made_n = mn; p_made_b = mb; p_gone_n = gn; p_gone_b = gb2;
    }
}

// VICTORY_METAL_CPU_TIMES=1: time spent waiting for the residency lock and adding in make_resident, and committing the set in submit.
static _Atomic u64 rs_ns[4], rs_n[4];
static int rs_on(void)
{
    static int on = -1;
    if (on < 0) on = getenv("VICTORY_METAL_CPU_TIMES") != NULL;
    return on;
}
// VICTORY_METAL_RESIDENCY_KEEP is opt-in. Adapted from ZverDVD 0.4.0,
// 938704c5b08f8b4c2027bbd01e8141ed2cb0e301 (WinMac). The residency set
// stays attached to every command queue. No wired-memory polling.
// RES_KEEP_BEGIN
// Accept 100..60000 ms. Reject malformed and excessive wake rates.
static u64 res_keep_interval(const char *value)
{
    unsigned ms = 0;
    if (!value) return 0;
    for (const char *p = value; *p; ++p) {
        if (*p < '0' || *p > '9') return 0;
        ms = ms * 10 + (unsigned)(*p - '0');
        if (ms > 60000) return 0;
    }
    return ms >= 100 ? ms * 1000000ull : 0;
}

// Wait the remaining interval after a regular request. A pending commit
// retains ownership of its request. Never catch up with a burst of calls.
static int res_keep_due(u64 interval, u64 now, u64 last, int dirty, u64 *delay)
{
    *delay = interval;
    if (!interval || dirty || now < last) return 0;
    if (now - last >= interval) return 1;
    *delay = interval - (now - last);
    return 0;
}
// RES_KEEP_END

static u64 res_keep_ns; // immutable after device initialization
static u64 res_requested_at; // under residency_lock
static void res_request_locked(void)
{
    [residency requestResidency];
    if (res_keep_ns) res_requested_at = now_ns();
}
static void *res_keep_worker(void *arg)
{
    (void)arg;
    pthread_setname_np("victory-residency-keep");
    u64 delay = res_keep_ns;
    while (delay) {
        struct timespec nap = { (time_t)(delay / 1000000000ull), (long)(delay % 1000000000ull) };
        struct timespec remaining;
        while (nanosleep(&nap, &remaining) != 0) {
            if (errno != EINTR) return NULL;
            nap = remaining;
        }
        // Never queue behind an allocation, commit or submission.
        delay = res_keep_ns;
        @autoreleasepool {
            if (os_unfair_lock_trylock(&residency_lock)) {
                if (res_keep_due(res_keep_ns, now_ns(), res_requested_at, residency_dirty, &delay))
                    res_request_locked();
                os_unfair_lock_unlock(&residency_lock);
            }
        }
    }
    return NULL;
}

// VICTORY_METAL_ASYNC_RESIDENCY=1: new allocations are committed to the residency set by a background thread about 2 ms after
// they were added (several adds share one commit), so submit usually finds the set committed. A commit costs per added
// allocation (about 0.35 ms for wrapped memory in the 160-185 s scene change of the boat run) and ran on the submit
// thread with the residency lock held. Off by default.
static dispatch_semaphore_t res_sem;
static _Atomic int res_pending;
static void *res_worker(void *arg)
{
    (void)arg;
    pthread_setname_np("victory-residency");
    for (;;) {
        dispatch_semaphore_wait(res_sem, DISPATCH_TIME_FOREVER);
        usleep(2000);
        atomic_store(&res_pending, 0);
        @autoreleasepool {
            os_unfair_lock_lock(&residency_lock);
            if (residency_dirty) {
                u64 rc0 = rs_on() ? now_ns() : 0;
                [residency commit];
                residency_dirty = 0;
                // As submit's own commit does: asked for at once, not left to the GPU's first use.
                if (res_batch() && residency_unrequested) { res_request_locked(); residency_unrequested = 0; }
                if (rc0) { atomic_fetch_add(&rs_ns[3], now_ns() - rc0); atomic_fetch_add(&rs_n[3], 1); }
            }
            os_unfair_lock_unlock(&residency_lock);
        }
    }
    return NULL;
}
static int res_spawn(void *(*worker)(void *))
{
    pthread_attr_t attr;
    if (pthread_attr_init(&attr) != 0) return 0;
    pthread_t thread;
    int rc = pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    if (rc == 0) rc = pthread_create(&thread, &attr, worker, NULL);
    pthread_attr_destroy(&attr);
    return rc == 0;
}
// Start only after successful initialization. If the async worker cannot
// start, the existing submit path still commits every pending change.
static void res_start_workers(void)
{
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        res_keep_ns = res_keep_interval(getenv("VICTORY_METAL_RESIDENCY_KEEP"));
        if (res_keep_ns) {
            res_requested_at = now_ns();
            if (!res_spawn(res_keep_worker)) {
                res_keep_ns = 0;
                fprintf(stderr, "victory_metal: residency refresh unavailable\n");
            }
        }
        const char *async = getenv("VICTORY_METAL_ASYNC_RESIDENCY");
        if (async && strcmp(async, "0") != 0) {
            res_sem = dispatch_semaphore_create(0);
            if (!res_sem || !res_spawn(res_worker)) {
                res_sem = NULL;
                fprintf(stderr, "victory_metal: committing residency on submit\n");
            }
        }
    });
}
static void res_kick(void)
{
    if (res_sem && !atomic_exchange(&res_pending, 1)) dispatch_semaphore_signal(res_sem);
}
static void make_resident(id<MTLAllocation> allocation)
{
    u64 t0 = rs_on() ? now_ns() : 0;
    os_unfair_lock_lock(&residency_lock);
    u64 t1 = t0 ? now_ns() : 0;
    [residency addAllocation:allocation];
    residency_dirty = 1;
    residency_unrequested = 1;
    os_unfair_lock_unlock(&residency_lock);
    if (t0) {
        atomic_fetch_add(&rs_ns[0], t1 - t0); atomic_fetch_add(&rs_n[0], 1);
        atomic_fetch_add(&rs_ns[1], now_ns() - t1); atomic_fetch_add(&rs_n[1], 1);
    }
    res_kick();
}
// A new buffer heap: added, committed and asked for at once, on the calling thread, before any buffer of it is
// handed out. Its buffers back title memory (physical-page sections, named in the page tables as soon as they
// are mapped) and upload staging, so the GPU can reach one within the same frame, from a command buffer being
// encoded or one already in flight; left to the background commit, a 256 MiB heap took 93 ms to commit in the
// run of 2026-12-09 (1080p), and the one GPU address fault of that run fell in those seconds, with the new heap
// in the memory snapshot of the error. Whatever the residency switches: a heap is made a few times a run.
static void make_resident_now(id<MTLAllocation> allocation)
{
    os_unfair_lock_lock(&residency_lock);
    u64 rc0 = now_ns();
    [residency addAllocation:allocation];
    [residency commit];
    res_request_locked();
    residency_dirty = 0;
    residency_unrequested = 0;
    atomic_fetch_add(&res_commits, 1);
    atomic_fetch_add(&res_commit_ns, now_ns() - rc0);
    if (rs_on()) { atomic_fetch_add(&rs_ns[2], now_ns() - rc0); atomic_fetch_add(&rs_n[2], 1); }
    os_unfair_lock_unlock(&residency_lock);
}

// fault priority: begin (tools/macos/tests/fault-priority.sh compiles what is between these two lines)
// VICTORY_FAULT_PRIORITY=1 (off by default; from WinMac's #625, mattvicemusic, GPL-3.0): under Rosetta macOS hands
// every page fault of the process to one thread of Apple's runtime, com.apple.rosetta.exceptionserver, and only then
// does Wine's handler run in the thread that made it. That thread has macOS's ordinary priority, 31, below the title's
// recording threads (40) and its frame thread (63): while those fill the cores, a write to a page we guard
// (crates/victory-gpu/src/watch.rs) waits for one of them to give its core up. With the switch it runs at 63, the
// highest that is not real-time, and fixed; it sleeps between faults. `log`: only says what priority it has.
// The priority of that thread (0: there is none, no Rosetta), and with `raise` the one it had before; `now`: after it.
static int fault_thread_priority(int raise, int *now)
{
    thread_act_array_t list = NULL;
    mach_msg_type_number_t n = 0;
    int was = 0;
    if (task_threads(mach_task_self(), &list, &n) != KERN_SUCCESS) return 0;
    for (mach_msg_type_number_t i = 0; i < n; i++) {
        thread_extended_info_data_t who;
        mach_msg_type_number_t size = THREAD_EXTENDED_INFO_COUNT;
        if (thread_info(list[i], THREAD_EXTENDED_INFO, (thread_info_t)&who, &size) == KERN_SUCCESS
            && !strncmp(who.pth_name, "com.apple.rosetta.exceptionserver", sizeof who.pth_name)) {
            was = *now = who.pth_priority;
            if (raise) {
                thread_extended_policy_data_t fixed = { .timeshare = 0 };
                thread_precedence_policy_data_t ahead = { .importance = 63 }; // from 31: macOS stops at 63
                thread_policy_set(list[i], THREAD_EXTENDED_POLICY, (thread_policy_t)&fixed, THREAD_EXTENDED_POLICY_COUNT);
                thread_policy_set(list[i], THREAD_PRECEDENCE_POLICY, (thread_policy_t)&ahead, THREAD_PRECEDENCE_POLICY_COUNT);
                // (What macOS made of it, not what was asked for.)
                size = THREAD_EXTENDED_INFO_COUNT;
                if (thread_info(list[i], THREAD_EXTENDED_INFO, (thread_info_t)&who, &size) == KERN_SUCCESS) *now = who.pth_priority;
            }
        }
        mach_port_deallocate(mach_task_self(), list[i]);
    }
    vm_deallocate(mach_task_self(), (vm_address_t)list, n * sizeof *list);
    return was;
}

static void fault_priority(void)
{
    const char *asked = getenv("VICTORY_FAULT_PRIORITY");
    if (!asked || !*asked || !strcmp(asked, "0")) return;
    const int raise = !strcmp(asked, "1");
    if (!raise && strcmp(asked, "log")) {
        fprintf(stderr, "victory_metal: VICTORY_FAULT_PRIORITY=%s: neither 1 nor log: off\n", asked);
        return;
    }
    int now = 0;
    const int was = fault_thread_priority(raise, &now);
    if (!was) fprintf(stderr, "victory_metal: VICTORY_FAULT_PRIORITY=%s: no thread of Rosetta's for page faults found: nothing changed\n", asked);
    else fprintf(stderr, "victory_metal: VICTORY_FAULT_PRIORITY=%s: Rosetta's page-fault thread had priority %d, has %d\n", asked, was, now);
}
// fault priority: end

// 0: the device, its queue, the completion event and the residency set,
// made once. `completion` and `errors` are PE words this library writes.
static _Atomic u64 *mod_menu_word;
struct init_args { u64 abi, ok, completion, errors, gpu_ns, max_buffer, working_set, unified, max_samplers; char name[64]; char err[128]; u64 mod_menu; };
_Static_assert(offsetof(struct init_args, mod_menu) == 264 && sizeof(struct init_args) == 272, "Metal init ABI");
static NTSTATUS init(void *p)
{
    struct init_args *a = p;
    @autoreleasepool {
        if (a->abi != ABI) {
            SAY(a->err, "the library has ABI %d and the caller %llu: rebuild both", ABI, a->abi);
            a->abi = ABI;
            return 0;
        }
        if (!device) {
            device = MTLCreateSystemDefaultDevice();
            fault_priority();
            queue = [device newCommandQueueWithMaxCommandBufferCount:256];
            atomic_store(&queue_raw, (__bridge void *)queue);
            event = [device newSharedEvent];
            fence = [device newFence];
            gfence = [device newFence];
            MTLResidencySetDescriptor *rd = [MTLResidencySetDescriptor new];
            rd.label = @"victory";
            rd.initialCapacity = 4096;
            NSError *e = nil;
            residency = [device newResidencySetWithDescriptor:rd error:&e];
            if (residency) {
                [residency requestResidency];
                [queue addResidencySet:residency];
            }
            init_cache();
        }
        if (!device || !queue || !event || !fence || !residency) {
            SAY(a->err, "no Metal device, queue, event or residency set");
            return 0;
        }
        res_start_workers();
        completion_word = (_Atomic u64 *)(uintptr_t)a->completion;
        error_word = (_Atomic u64 *)(uintptr_t)a->errors;
        gpu_word = (_Atomic u64 *)(uintptr_t)a->gpu_ns;
        mod_menu_word = (_Atomic u64 *)(uintptr_t)a->mod_menu;
        a->max_buffer = device.maxBufferLength;
        a->working_set = device.recommendedMaxWorkingSetSize;
        a->unified = device.hasUnifiedMemory;
        a->max_samplers = device.maxArgumentBufferSamplerCount;
        strncpy(a->name, device.name.UTF8String, sizeof(a->name) - 1);
        a->ok = 1;
    }
    return 0;
}

// 1: nothing; the cost of a call.
static NTSTATUS nop(void *p)
{
    (void)p;
    return 0;
}

// winemac's table for D3DMetal (winemac.drv/d3dmetal.c): its first ten
// entries. client_cocoa_view is at offset 24 of the window data.
struct macdrv_functions {
    void (*init_display_devices)(int);
    void *(*get_win_data)(void *hwnd);
    void (*release_win_data)(void *data);
    void *(*get_cocoa_window)(void *hwnd, int require_on_screen);
    void *(*create_metal_device)(void);
    void (*release_metal_device)(void *device);
    void *(*view_create_metal_view)(void *view, void *device);
    void *(*view_get_metal_layer)(void *metal_view);
    void (*view_release_metal_view)(void *metal_view);
    void (*on_main_thread)(dispatch_block_t block);
};
static struct macdrv_functions *macdrv;
static CAMetalLayer *layer;
static void *metal_view;
// mac: the window's client view (winemac's), for VICTORY_METAL_FULLSCREEN.
static void *client_view;

// mac: VICTORY_METAL_FULLSCREEN=1 (off unless set): the title's window enters macOS full screen (a Space of its own,
// the menu bar and the Dock hidden) once, the first time a picture is shown while it is on screen. The green button
// or Control-Command-F leaves it, and it stays left. On a display that is not 16:9, set
// VICTORY_METAL_PRESENT_ASPECT=fit as well, or the picture is stretched. Runs on the main thread (fit_layer).
static void fullscreen_once(void)
{
    static int on = -1;
    static int done;
    if (on < 0) { const char *v = getenv("VICTORY_METAL_FULLSCREEN"); on = v && strcmp(v, "1") == 0; }
    if (!on || done || !client_view) return;
    NSWindow *w = [(__bridge NSView *)client_view window];
    if (!w || !w.visible) return;
    done = 1;
    if (w.styleMask & NSWindowStyleMaskFullScreen) return;
    w.collectionBehavior = (w.collectionBehavior | NSWindowCollectionBehaviorFullScreenPrimary) &
        ~(NSWindowCollectionBehavior)NSWindowCollectionBehaviorFullScreenAuxiliary;
    fprintf(stderr, "victory_metal: VICTORY_METAL_FULLSCREEN=1: the window (style mask 0x%lx) enters full screen\n",
            (unsigned long)w.styleMask);
    [w toggleFullScreen:nil];
}

// mac: VICTORY_METAL_RETINA=1 (off unless set): the drawable has the window's own pixels, two a point in each direction
// on a Retina display. winemac leaves the layer at one pixel a point, so the picture was scaled to the window's points
// and that by the system a second time, which costs it fine detail. The switch, and that it is the window's backing
// scale the layer needs, are WinMac's (sahib453, `WINMAC_METAL_RETINA`). On the main thread.
static _Atomic int layer_scale = 1; // the pixels a point, for what is drawn in points (the FPS pill)
static CGFloat window_scale(void)
{
    static int on = -1;
    if (on < 0) { const char *v = getenv("VICTORY_METAL_RETINA"); on = v && strcmp(v, "1") == 0; }
    if (!on) return layer.contentsScale;
    NSWindow *w = client_view ? [(__bridge NSView *)client_view window] : nil;
    const CGFloat scale = w ? w.backingScaleFactor : 0;
    return scale >= 1 ? scale : layer.contentsScale;
}

// The layer's size in pixels from its bounds, on the main thread; set as
// its drawable size when it differs (the window was resized).
static CGSize fit_layer(void)
{
    __block CGSize size;
    macdrv->on_main_thread(^{
        CGSize points = layer.bounds.size;
        CGFloat scale = window_scale();
        if (layer.contentsScale != scale) {
            fprintf(stderr, "victory_metal: VICTORY_METAL_RETINA=1: %.0f pixels a point in the window's %.0fx%.0f points\n", scale, points.width, points.height);
            layer.contentsScale = scale;
        }
        atomic_store(&layer_scale, scale >= 1 ? (int)(scale + 0.5) : 1);
        CGSize pixels = CGSizeMake(points.width * scale, points.height * scale);
        if (pixels.width >= 1 && pixels.height >= 1 && !CGSizeEqualToSize(pixels, layer.drawableSize))
            layer.drawableSize = pixels;
        size = layer.drawableSize;
        fullscreen_once();
    });
    return size;
}

// mac: VICTORY_METAL_PRESENT_ASPECT=fit: the title's picture keeps its own aspect ratio (16:9) in a window or
// screen of another one (fullscreen on a 16:10 Mac display, below the notch): scaled to fit, centred, the rest of
// the drawable black. Unset (or stretch): stretched over the whole drawable, as before.
static int present_fit(void)
{
    static int on = -1;
    if (on < 0) { const char *v = getenv("VICTORY_METAL_PRESENT_ASPECT"); on = v && strcmp(v, "fit") == 0; }
    return on;
}
// The viewport a picture of pw x ph takes in a drawable of dw x dh: all of it, unless present_fit() and the two
// aspect ratios differ by more than half a percent. YES when it is smaller than the drawable (bars to clear).
static BOOL present_viewport(NSUInteger pw, NSUInteger ph, NSUInteger dw, NSUInteger dh, MTLViewport *vp)
{
    *vp = (MTLViewport){0.0, 0.0, (double)dw, (double)dh, 0.0, 1.0};
    if (!present_fit() || !pw || !ph || !dw || !dh) return NO;
    double pa = (double)pw / (double)ph, da = (double)dw / (double)dh;
    if (fabs(pa / da - 1.0) < 0.005) return NO;
    double s = fmin((double)dw / (double)pw, (double)dh / (double)ph);
    double w = fmin(round((double)pw * s), (double)dw), h = fmin(round((double)ph * s), (double)dh);
    *vp = (MTLViewport){floor(((double)dw - w) * 0.5), floor(((double)dh - h) * 0.5), w, h, 0.0, 1.0};
    // Said for each new drawable size (the window resized, fullscreen entered or left), 32 times at most.
    static _Atomic u64 said_size, said_n;
    u64 size = (u64)dw << 32 | (u64)dh;
    if (atomic_exchange(&said_size, size) != size && atomic_fetch_add(&said_n, 1) < 32)
        fprintf(stderr, "victory_metal: VICTORY_METAL_PRESENT_ASPECT=fit: the %lux%lu picture shown %.0fx%.0f at %.0f,%.0f "
                "in the %lux%lu drawable, black around it\n", (unsigned long)pw, (unsigned long)ph, w, h,
                vp->originX, vp->originY, (unsigned long)dw, (unsigned long)dh);
    return YES;
}

// 2: a Metal layer on window `hwnd`'s client area, through winemac.
struct layer_args { u64 hwnd, ok, width, height; char err[128]; };
static NTSTATUS make_layer(void *p)
{
    struct layer_args *a = p;
    @autoreleasepool {
        if (!device) {
            SAY(a->err, "no device yet");
            return 0;
        }
        if (!macdrv) macdrv = dlsym(RTLD_DEFAULT, "macdrv_functions");
        if (!macdrv) {
            SAY(a->err, "winemac's macdrv_functions not found");
            return 0;
        }
        if (!layer) {
            void *data = macdrv->get_win_data((void *)a->hwnd);
            if (!data) {
                SAY(a->err, "no winemac data for the window");
                return 0;
            }
            void *view = *(void **)((char *)data + 24);
            metal_view = view ? macdrv->view_create_metal_view(view, (__bridge void *)device) : NULL;
            client_view = view;
            layer = metal_view ? (__bridge CAMetalLayer *)macdrv->view_get_metal_layer(metal_view) : nil;
            macdrv->release_win_data(data);
            if (!layer) {
                SAY(a->err, view ? "no Metal layer on the window's view" : "the window has no view yet");
                return 0;
            }
            macdrv->on_main_thread(^{
                layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
                // VICTORY_METAL_SHOT reads the drawable back.
                if (getenv("VICTORY_METAL_SHOT")) layer.framebufferOnly = NO;
                // `VICTORY_METAL_DISPLAY_SYNC=0` presents without waiting for the display's refresh,
                // lifting the cap at the display rate (tearing possible). Default: on, as before.
                const char *ds = getenv("VICTORY_METAL_DISPLAY_SYNC");
                if (ds && strcmp(ds, "0") == 0) layer.displaySyncEnabled = NO;
            });
        }
        CGSize size = fit_layer();
        a->width = size.width;
        a->height = size.height;
        a->ok = 1;
    }
    return 0;
}

// The present pass: a full-screen triangle that samples the plane at the
// nearest texel centre for each drawable pixel (composite.rs's rule), plus
// an optional live FPS HUD pill (disable with VICTORY_METAL_FPS_OVERLAY=0).
static id<MTLRenderPipelineState> present_pipeline, overlay_pipeline, fps_hud_pipeline, blend_pipeline;
struct fps_hud_uniform {
    float rect[4];
    float inv_target[4];
    float color[4];
    uint32_t count, fps_chars, pad0, pad1;
    uint8_t chars[32];
};
static NSString *const PRESENT_SOURCE = @
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct V { float4 position [[position]]; float2 uv; };\n"
    "vertex V present_vertex(uint id [[vertex_id]]) {\n"
    "    float2 uv = float2((id << 1) & 2, id & 2);\n"
    "    V v; v.position = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1); v.uv = uv; return v;\n"
    "}\n"
    "fragment float4 present_fragment(V v [[stage_in]], texture2d<float> plane [[texture(0)]]) {\n"
    "    uint2 size = uint2(plane.get_width(), plane.get_height());\n"
    "    uint2 at = min(uint2(v.uv * float2(size)), size - 1);\n"
    "    return float4(plane.read(at).rgb, 1);\n"
    "}\n"
    // The picture scaled to the drawable with a filter (VICTORY_METAL_PRESENT_SHARP, on unless 0): bilinear,
    // then sharpened against its four neighbours and held within their range so edges do not ring.
    "fragment float4 present_sharp_fragment(V v [[stage_in]], texture2d<float> plane [[texture(0)]]) {\n"
    "    constexpr sampler lin(filter::linear, address::clamp_to_edge);\n"
    "    float2 t = 1.0 / float2(plane.get_width(), plane.get_height());\n"
    "    float3 c = plane.sample(lin, v.uv).rgb;\n"
    "    float3 n = plane.sample(lin, v.uv + float2(0, -t.y)).rgb, s = plane.sample(lin, v.uv + float2(0, t.y)).rgb;\n"
    "    float3 w = plane.sample(lin, v.uv + float2(-t.x, 0)).rgb, e = plane.sample(lin, v.uv + float2(t.x, 0)).rgb;\n"
    "    float3 lo = min(c, min(min(n, s), min(w, e))), hi = max(c, max(max(n, s), max(w, e)));\n"
    "    float3 r = clamp(c + 0.4 * (4.0 * c - n - s - w - e) * 0.25, lo, hi);\n"
    "    return float4(r, 1);\n"
    "}\n"
    "fragment float4 overlay_linear_fragment(V v [[stage_in]], texture2d<float> plane [[texture(0)]]) {\n"
    "    constexpr sampler lin(filter::linear, address::clamp_to_edge);\n"
    "    // Interpolate coverage and covered colour together. Filtering straight RGB\n"
    "    // first lets the colour of invisible texels leak into lettering.\n"
    "    const float4 c = plane.sample(lin, v.uv);\n"
    "    if (c.a <= 0.0f || c.a >= 1.0f) return c;\n"
    "    const uint2 size = uint2(plane.get_width(), plane.get_height());\n"
    "    const float2 q = clamp(v.uv * float2(size) - 0.5f, float2(0.0f), float2(size - 1u));\n"
    "    const uint2 lo = uint2(q), hi = min(lo + 1u, size - 1u);\n"
    "    const float2 f = q - float2(lo);\n"
    "    // Keep the 1:1 path, allowing for interpolation rounding at pixel centres.\n"
    "    if (all(min(f, 1.0f - f) < 1.0f / 1024.0f)) return c;\n"
    "    float4 a = plane.read(lo), b = plane.read(uint2(hi.x, lo.y));\n"
    "    float4 d = plane.read(uint2(lo.x, hi.y)), e = plane.read(hi);\n"
    "    a.rgb *= a.a; b.rgb *= b.a; d.rgb *= d.a; e.rgb *= e.a;\n"
    "    const float4 p = mix(mix(a, b, f.x), mix(d, e, f.x), f.y);\n"
    "    // The existing blend state takes straight alpha.\n"
    "    return float4(p.rgb / max(p.a, 1e-8f), p.a);\n"
    "}\n"
    "fragment float4 blend_fragment(V v [[stage_in]], texture2d<float> a [[texture(0)]], texture2d<float> b [[texture(1)]]) {\n"
    "    uint2 size = uint2(a.get_width(), a.get_height());\n"
    "    uint2 at = min(uint2(v.uv * float2(size)), size - 1);\n"
    "    return float4(mix(a.read(at).rgb, b.read(at).rgb, 0.5), 1);\n"
    "}\n"
    "fragment float4 overlay_fragment(V v [[stage_in]], texture2d<float> plane [[texture(0)]]) {\n"
    "    uint2 size = uint2(plane.get_width(), plane.get_height());\n"
    "    uint2 at = min(uint2(v.uv * float2(size)), size - 1);\n"
    "    return plane.read(at);\n"
    "}\n"
    "struct FpsHud {\n"
    "    float4 rect;\n"
    "    float4 inv_target;\n"
    "    float4 color;\n"
    "    uint count, fps_chars, pad0, pad1;\n"
    "    uchar chars[32];\n"
    "};\n"
    "constant uchar kHudGlyphs[20][7] = {\n"
    "    {0x0E,0x11,0x13,0x15,0x19,0x11,0x0E},\n" // 0
    "    {0x04,0x0C,0x04,0x04,0x04,0x04,0x0E},\n" // 1
    "    {0x0E,0x11,0x01,0x06,0x08,0x10,0x1F},\n" // 2
    "    {0x0E,0x11,0x01,0x06,0x01,0x11,0x0E},\n" // 3
    "    {0x02,0x06,0x0A,0x12,0x1F,0x02,0x02},\n" // 4
    "    {0x1F,0x10,0x1E,0x01,0x01,0x11,0x0E},\n" // 5
    "    {0x0E,0x10,0x1E,0x11,0x11,0x11,0x0E},\n" // 6
    "    {0x1F,0x01,0x02,0x04,0x08,0x08,0x08},\n" // 7
    "    {0x0E,0x11,0x11,0x0E,0x11,0x11,0x0E},\n" // 8
    "    {0x0E,0x11,0x11,0x0F,0x01,0x01,0x0E},\n" // 9
    "    {0x00,0x00,0x00,0x00,0x00,0x0C,0x0C},\n" // 10: .
    "    {0x00,0x00,0x00,0x00,0x00,0x00,0x00},\n" // 11: space
    "    {0x1F,0x10,0x10,0x1E,0x10,0x10,0x10},\n" // 12: F
    "    {0x1E,0x11,0x11,0x1E,0x10,0x10,0x10},\n" // 13: P
    "    {0x0F,0x10,0x10,0x0E,0x01,0x01,0x1E},\n" // 14: S
    "    {0x00,0x00,0x1A,0x15,0x15,0x11,0x11},\n" // 15: m
    "    {0x00,0x00,0x0F,0x10,0x0E,0x01,0x1E},\n" // 16: s
    "    {0x00,0x00,0x00,0x1F,0x00,0x00,0x00},\n" // 17: -
    "    {0x00,0x00,0x00,0x04,0x00,0x00,0x00},\n" // 18: dot sep
    "    {0x0E,0x11,0x10,0x17,0x11,0x11,0x0F},\n" // 19: G
    "};\n"
    "static inline bool hud_hit(int2 gp, constant FpsHud &h, thread uint &ci_out) {\n"
    "    if (gp.x < 0 || gp.y < 0 || gp.y >= 7) return false;\n"
    "    uint ci = uint(gp.x) / 6u;\n"
    "    uint gx = uint(gp.x) % 6u;\n"
    "    if (ci >= h.count || gx >= 5u) return false;\n"
    "    uchar g = h.chars[ci];\n"
    "    if (g >= 20u) return false;\n"
    "    ci_out = ci;\n"
    "    return ((kHudGlyphs[g][gp.y] >> (4u - gx)) & 1u) != 0u;\n"
    "}\n"
    "vertex V fps_hud_vertex(uint id [[vertex_id]], constant FpsHud &h [[buffer(0)]]) {\n"
    "    const float2 c[6] = { float2(0,0), float2(1,0), float2(0,1), float2(1,0), float2(1,1), float2(0,1) };\n"
    "    float2 k = c[id];\n"
    "    float2 px = h.rect.xy + k * h.rect.zw;\n"
    "    float2 ndc = float2(px.x * h.inv_target.x * 2.0 - 1.0, 1.0 - px.y * h.inv_target.y * 2.0);\n"
    "    V o; o.position = float4(ndc, 0.0, 1.0); o.uv = k * h.rect.zw; return o;\n"
    "}\n"
    "fragment float4 fps_hud_fragment(V v [[stage_in]], constant FpsHud &h [[buffer(0)]]) {\n"
    "    float sc = h.inv_target.z;\n"
    "    float radius = 3.5 * sc;\n"
    "    float2 half_sz = h.rect.zw * 0.5;\n"
    "    float2 q = abs(v.uv - half_sz) - (half_sz - radius);\n"
    "    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;\n"
    "    if (d > 0.5) discard_fragment();\n"
    "    float edge_a = clamp(0.5 - d, 0.0, 1.0);\n"
    "    float border = smoothstep(-1.5, -0.5, d);\n"
    "    float4 bg = mix(float4(0.05, 0.07, 0.10, 0.76), float4(1.0, 1.0, 1.0, 0.24), border);\n"
    "    bg.a *= edge_a;\n"
    "    int2 gp = int2(floor((v.uv - float2(5.0 * sc, 3.0 * sc)) / sc));\n"
    "    uint ci = 0;\n"
    "    if (hud_hit(gp, h, ci)) {\n"
    "        float3 fg = (ci < h.fps_chars) ? h.color.rgb : float3(0.86, 0.90, 0.94);\n"
    "        return float4(fg, 0.98 * edge_a);\n"
    "    }\n"
    "    uint sci = 0;\n"
    "    if (hud_hit(gp - int2(1, 1), h, sci)) {\n"
    "        return float4(0.0, 0.0, 0.0, 0.85 * edge_a);\n"
    "    }\n"
    "    return bg;\n"
    "}\n";

static int fps_overlay_enabled(u64 state)
{
    unsigned mode = (state >> 20) & 15u;
    if (mode == 1 || mode == 2) return mode == 1;
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("VICTORY_METAL_FPS_OVERLAY");
        on = (!e || strcmp(e, "0") != 0) ? 1 : 0;
    }
    return on;
}

static uint8_t hud_char_code(char ch)
{
    if (ch >= '0' && ch <= '9') return (uint8_t)(ch - '0');
    switch (ch) {
    case '.': return 10;
    case ' ': return 11;
    case 'F': return 12;
    case 'P': return 13;
    case 'S': return 14;
    case 'm': return 15;
    case 's': return 16;
    case '-': return 17;
    case '|': return 18;
    case 'G': return 19;
    default:  return 11;
    }
}

static int fg_on(void);
static double fg_real_fps(void);
static BOOL prepare_fps_hud(struct fps_hud_uniform *hud, u64 state, float target_w, float target_h, int generated_path)
{
    // Plain presents can move between the main and submit threads on a
    // resize. They serialize under submit_lock. The display queue has its
    // own history so it can submit without touching the plain present path.
    struct history { u64 ts[64], last_update; int head, count; double disp_fps, disp_ms; };
    static struct history histories[2] = { { .disp_fps = -1.0 }, { .disp_fps = -1.0 } };
    struct history *h = &histories[generated_path];
    if (!fps_overlay_enabled(state) || !fps_hud_pipeline) {
        // A hidden interval is not a frame duration. Reset once per transition.
        if (h->count) *h = (struct history){ .disp_fps = -1.0 };
        return NO;
    }

    u64 now = now_ns();
    h->ts[h->head] = now;
    h->head = (h->head + 1) & 63;
    if (h->count < 64) h->count++;

    if (h->count >= 2 && (h->last_update == 0 || now - h->last_update >= 200000000ull)) {
        // Walk back up to ~500 ms (at least 2 samples) for a smooth live reading.
        int n = 1;
        u64 oldest = now;
        for (int i = 1; i < h->count; i++) {
            u64 t = h->ts[(h->head - 1 - i) & 63];
            if (now - t > 500000000ull && n >= 2) break;
            oldest = t;
            n++;
        }
        if (n >= 2 && now > oldest) {
            double dt = (double)(now - oldest) * 1e-9;
            h->disp_fps = (double)(n - 1) / dt;
            h->disp_ms = (h->disp_fps > 0.01) ? (1000.0 / h->disp_fps) : 999.9;
            h->last_update = now;
        }
    }

    char buf[32];
    int fps_len = 8;
    const double rendered = generated_path ? fg_real_fps() : h->disp_fps;
    if (h->disp_fps >= 0.0 && rendered >= 0.0) {
        double f = h->disp_fps > 999.9 ? 999.9 : h->disp_fps;
        double m = h->disp_ms > 999.9 ? 999.9 : h->disp_ms;
        if (generated_path) { snprintf(buf, sizeof(buf), "%4.1f FPS | FG %4.1f FPS", fmin(999.9, rendered), f); }
        else snprintf(buf, sizeof(buf), "%4.1f FPS | %4.1f ms", f, m);
    } else {
        snprintf(buf, sizeof(buf), "--.- FPS | --.- ms");
    }

    memset(hud, 0, sizeof(*hud));
    uint32_t len = (uint32_t)strlen(buf);
    if (len > 32) len = 32;
    for (uint32_t i = 0; i < len; i++) hud->chars[i] = hud_char_code(buf[i]);
    hud->count = len;
    hud->fps_chars = (uint32_t)fps_len;

    // (As large on the screen whatever the pixels a point.)
    const float per_point = (float)atomic_load(&layer_scale), points_h = target_h / per_point;
    float sc = ((points_h >= 1200.0f) ? 4.0f : ((points_h >= 800.0f) ? 3.0f : 2.0f)) * per_point;
    float box_w = ((float)(len * 6u - 1u) + 10.0f) * sc;
    float box_h = (7.0f + 6.0f) * sc;
    float margin = 6.0f * sc;
    hud->rect[0] = margin;
    hud->rect[1] = margin;
    hud->rect[2] = box_w;
    hud->rect[3] = box_h;
    hud->inv_target[0] = target_w > 0.0f ? (1.0f / target_w) : 0.0f;
    hud->inv_target[1] = target_h > 0.0f ? (1.0f / target_h) : 0.0f;
    hud->inv_target[2] = sc;
    hud->inv_target[3] = 0.0f;

    // With FG the colour follows the game's own rate, not the shown one.
    double col = h->disp_fps >= 0.0 ? rendered : h->disp_fps;
    if (col < 0.0 || col >= 28.0) {
        hud->color[0] = 0.35f; hud->color[1] = 0.96f; hud->color[2] = 0.55f; hud->color[3] = 1.0f;
    } else if (col >= 20.0) {
        hud->color[0] = 1.00f; hud->color[1] = 0.82f; hud->color[2] = 0.25f; hud->color[3] = 1.0f;
    } else {
        hud->color[0] = 1.00f; hud->color[1] = 0.38f; hud->color[2] = 0.35f; hud->color[3] = 1.0f;
    }
    return YES;
}

static id<MTLRenderPipelineState> make_present_pipeline(void)
{
    if (present_pipeline) return present_pipeline;
    NSError *e = nil;
    id<MTLLibrary> library = [device newLibraryWithSource:PRESENT_SOURCE options:nil error:&e];
    if (!library) {
        fprintf(stderr, "victory_metal: present shader failed: %s\n", e.localizedDescription.UTF8String ?: "?");
        return nil;
    }
    MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
    d.vertexFunction = [library newFunctionWithName:@"present_vertex"];
    const char *sharp_env = getenv("VICTORY_METAL_PRESENT_SHARP");
    int sharp = !(sharp_env && strcmp(sharp_env, "0") == 0);
    d.fragmentFunction = [library newFunctionWithName:sharp ? @"present_sharp_fragment" : @"present_fragment"];
    d.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
    present_pipeline = [device newRenderPipelineStateWithDescriptor:d error:&e];
    if (!present_pipeline && sharp) {
        d.fragmentFunction = [library newFunctionWithName:@"present_fragment"];
        present_pipeline = [device newRenderPipelineStateWithDescriptor:d error:&e];
    }
    // The overlay plane over it: lerp by the overlay's alpha (composite.rs).
    d.fragmentFunction = [library newFunctionWithName:sharp ? @"overlay_linear_fragment" : @"overlay_fragment"];
    d.colorAttachments[0].blendingEnabled = YES;
    d.colorAttachments[0].sourceRGBBlendFactor = MTLBlendFactorSourceAlpha;
    d.colorAttachments[0].destinationRGBBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
    d.colorAttachments[0].sourceAlphaBlendFactor = MTLBlendFactorZero;
    d.colorAttachments[0].destinationAlphaBlendFactor = MTLBlendFactorOne;
    overlay_pipeline = [device newRenderPipelineStateWithDescriptor:d error:&e];
    if (!overlay_pipeline && sharp) {
        d.fragmentFunction = [library newFunctionWithName:@"overlay_fragment"];
        overlay_pipeline = [device newRenderPipelineStateWithDescriptor:d error:&e];
    }
    d.fragmentFunction = [library newFunctionWithName:@"blend_fragment"];
    d.colorAttachments[0].blendingEnabled = NO;
    blend_pipeline = [device newRenderPipelineStateWithDescriptor:d error:&e];
    d.colorAttachments[0].blendingEnabled = YES;
    // Live FPS HUD overlay (drawn on top of game & UI overlay).
    d.vertexFunction = [library newFunctionWithName:@"fps_hud_vertex"];
    d.fragmentFunction = [library newFunctionWithName:@"fps_hud_fragment"];
    fps_hud_pipeline = [device newRenderPipelineStateWithDescriptor:d error:&e];
    return present_pipeline;
}

// MOD_MENU_BEGIN
// GameInput publishes an entire session state in one aligned word. It owns all input,
// including focus changes. The presentation thread only consumes snapshots.
static u64 mod_snapshot(void)
{
    return mod_menu_word ? atomic_load_explicit(mod_menu_word, memory_order_relaxed) : 0;
}

// Order by submission, not callback arrival. Failures revoke capture immediately.
// Only a later positive presentation may re-enable it, including after a resize.
static u64 mod_ticket(void)
{
    static _Atomic u64 serial;
    return mod_menu_word ? atomic_fetch_add_explicit(&serial, 2, memory_order_relaxed) + 2 : 0;
}
static void mod_feedback(u64 ticket, BOOL visible)
{
    if (!ticket) return;
    _Atomic u64 *word = mod_menu_word + 1;
    u64 last = atomic_load_explicit(word, memory_order_relaxed);
    while (last < ticket && !atomic_compare_exchange_weak_explicit(
        word, &last, ticket | (visible ? 1 : 0), memory_order_relaxed, memory_order_relaxed)) {}
}
static u64 mod_encoded(BOOL valid)
{
    u64 ticket = mod_ticket();
    if (!valid) { mod_feedback(ticket, NO); return 0; }
    return ticket;
}
// Keep R7's 1080p allocations. Reconstruct directly at the fitted drawable's
// actual pixel count. No extra texture, resized layer or additional present.
static BOOL qhd_requested(void)
{
    static dispatch_once_t once;
    static BOOL enabled;
    dispatch_once(&once, ^{
        const char *q = getenv("VICTORY_METAL_UPSCALE_QHD");
        const char *s = getenv("VICTORY_METAL_PRESENT_SHARP");
        enabled = q && !strcmp(q, "1") && (!s || strcmp(s, "0"));
    });
    return enabled;
}

static BOOL qhd_fit(NSUInteger w, NSUInteger h, MTLViewport view)
{
    return w == 1920 && h == 1080 && view.width >= 2560 && view.height >= 1440;
}

// The Pixel art lens deliberately uses point sampling, even on a large screen.
static BOOL qhd_for_look(u64 state) { return ((state >> 4) & 15) != 5; }

struct mod_look { uint32_t settings, blend, sharp, qhd; float output[2]; };
static NSString *const MOD_SOURCE =
    @"#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct V { float4 position [[position]]; float2 uv; };\n"
    "vertex V mod_vertex(uint id [[vertex_id]]) {\n"
    "    float2 uv = float2((id << 1) & 2, id & 2);\n"
    "    return V{float4(uv * float2(2, -2) + float2(-1, 1), 0, 1), uv};\n"
    "}\n"
    "struct Look { uint settings, blend, sharp, qhd; float2 output; };\n"
    "// A bounded cubic reconstruction. Four center samples provide exact\n"
    "// channel limits. Pair the two positive weights for each outer tap.\n"
    "// Omit the four very small corner lobes, then restore the DC gain.\n"
    "float3 qhd_image(texture2d<float> image, float2 uv) {\n"
    "    constexpr sampler lin(filter::linear, address::clamp_to_edge);\n"
    "    float2 size(image.get_width(), image.get_height());\n"
    "    float2 at = saturate(uv) * size - 0.5f, cell = floor(at), f = at - cell;\n"
    "    uint2 a = uint2(clamp(cell, float2(0), size - 1.0f));\n"
    "    uint2 b = uint2(clamp(cell + 1.0f, float2(0), size - 1.0f));\n"
    "    float3 c00 = image.read(a).rgb, c11 = image.read(b).rgb;\n"
    "    float3 c10 = image.read(uint2(b.x, a.y)).rgb, c01 = image.read(uint2(a.x, b.y)).rgb;\n"
    "    float3 low = min(min(c00, c10), min(c01, c11));\n"
    "    float3 high = max(max(c00, c10), max(c01, c11));\n"
    "    float2 side = 0.5f * f * (1.0f - f), core = 1.0f + side;\n"
    "    float2 l = -side * (1.0f - f), r = -side * f;\n"
    "    float2 z = f * (0.5f + f * (2.0f - 1.5f * f)) / core;\n"
    "    float2 pos = cell + 0.5f, mid = pos + z;\n"
    "    float3 sum = mix(mix(c00, c10, z.x), mix(c01, c11, z.x), z.y) * (core.x * core.y);\n"
    "    float3 west = image.sample(lin, float2(pos.x - 1, mid.y) / size).rgb;\n"
    "    float3 east = image.sample(lin, float2(pos.x + 2, mid.y) / size).rgb;\n"
    "    float3 north = image.sample(lin, float2(mid.x, pos.y - 1) / size).rgb;\n"
    "    float3 south = image.sample(lin, float2(mid.x, pos.y + 2) / size).rgb;\n"
    "    sum += (west * l.x + east * r.x) * core.y + (north * l.y + south * r.y) * core.x;\n"
    "    float3 base = clamp(sum / (1.0f - side.x * side.y), low, high);\n"
    "    // Steepen only a single high-contrast step between two nearly level\n"
    "    // surfaces. Preserve fine repeating lines and use one weight for RGB.\n"
    "    constexpr float3 lum(0.2126f,0.7152f,0.0722f);\n"
    "    float3 dx = ((c10-c00) + (c11-c01)) * 0.5f, dy = ((c01-c00) + (c11-c10)) * 0.5f;\n"
    "    float gx = abs(dot(dx,lum)), gy = abs(dot(dy,lum));\n"
    "    float vx = max(abs(dot(c10-c00,lum)),abs(dot(c11-c01,lum)));\n"
    "    float vy = max(abs(dot(c01-c00,lum)),abs(dot(c11-c10,lum)));\n"
    "    float plateau = gx > gy ?\n"
    "        abs(dot(west-mix(c00,c01,z.y),lum)) + abs(dot(east-mix(c10,c11,z.y),lum)) :\n"
    "        abs(dot(north-mix(c00,c10,z.x),lum)) + abs(dot(south-mix(c01,c11,z.x),lum));\n"
    "    float gain = smoothstep(0.22f,0.54f,max(gx,gy)) * (1.0f-smoothstep(0.0f,0.085f,min(vx,vy)))\n"
    "                 * (1.0f-smoothstep(0.0f,0.16f,plateau));\n"
    "    float phase = gx > gy ? f.x : f.y;\n"
    "    return clamp(base + (gx > gy ? dx : dy) * (gain * 0.55f * (smoothstep(0.0f,1.0f,phase)-phase)), low, high);\n"
    "}\n"
    "float3 sample_image(texture2d<float> p, float2 uv, bool sharp) {\n"
    "    constexpr sampler linearClamp(filter::linear, address::clamp_to_edge);\n"
    "    float2 size(p.get_width(), p.get_height());\n"
    "    if (!sharp) return p.read(min(uint2(saturate(uv) * size), uint2(size) - 1)).rgb;\n"
    "    float2 t = 1.0f / size;\n"
    "    float3 c = p.sample(linearClamp, uv).rgb;\n"
    "    float3 n = p.sample(linearClamp, uv - float2(0, t.y)).rgb;\n"
    "    float3 s = p.sample(linearClamp, uv + float2(0, t.y)).rgb;\n"
    "    float3 w = p.sample(linearClamp, uv - float2(t.x, 0)).rgb;\n"
    "    float3 e = p.sample(linearClamp, uv + float2(t.x, 0)).rgb;\n"
    "    return clamp(c + 0.1f * (4 * c - n - s - w - e),\n"
    "                 min(c, min(min(n,s), min(w,e))), max(c, max(max(n,s), max(w,e))));\n"
    "}\n"
    "fragment float4 mod_fragment(V v [[stage_in]], texture2d<float> a [[texture(0)]],\n"
    "                             texture2d<float> b [[texture(1)]], constant Look &h [[buffer(0)]]) {\n"
    "    if (h.qhd && h.settings == 0) return float4(qhd_image(a, v.uv), 1);\n"
    "    uint mode = h.settings & 15, lens = (h.settings >> 4) & 15, zoom = (h.settings >> 8) & 15;\n"
    "    uint aim = (h.settings >> 12) & 15, guide = (h.settings >> 16) & 15;\n"
    "    float aspect = h.output.x / h.output.y;\n"
    "    float2 uv = v.uv - 0.5f;\n"
    "    uv /= (zoom == 1 ? 1.25f : zoom == 2 ? 1.5f : zoom == 3 ? 2.0f : zoom == 4 ? 3.0f : 1.0f);\n"
    "    if (lens == 1) uv.x = -uv.x;\n"
    "    else if (lens == 2) uv *= (0.62f + 0.76f * dot(uv, uv));\n"
    "    else if (lens == 3) {\n"
    "        float2 q = uv * float2(aspect, 1);\n"
    "        float r = length(q);\n"
    "        float angle = r < 1e-6f ? 0 : atan2(q.y, q.x);\n"
    "        angle = abs(fract(angle * 0.95492966f + 0.5f) - 0.5f) * 1.04719755f;\n"
    "        uv = float2(cos(angle) / aspect, sin(angle)) * r;\n"
    "        uv = 0.5f - abs(0.5f - uv);\n"
    "    } else if (lens == 4) {\n"
    "        float2 q = uv * float2(aspect, 1);\n"
    "        float t = 2.8f * max(0.0f, 1 - length(q) * 2.0f);\n"
    "        uv = float2(cos(t)*q.x - sin(t)*q.y, sin(t)*q.x + cos(t)*q.y) / float2(aspect, 1);\n"
    "    } else if (lens == 5) {\n"
    "        float2 grid = round(float2(180 * aspect, 180));\n"
    "        uv = (floor((uv + 0.5f) * grid) + 0.5f) / grid - 0.5f;\n"
    "    }\n"
    "    uv += 0.5f;\n"
    "    float3 c = (h.qhd && lens != 5) ? qhd_image(a, uv) : sample_image(a, uv, h.sharp != 0 && h.blend == 0 && lens != 5);\n"
    "    if (h.blend) c = mix(c, sample_image(b, uv, false), 0.5f);\n"
    "    float l = saturate(dot(c, float3(0.2126f, 0.7152f, 0.0722f)));\n"
    "    if (mode == 1) c = mix(c, float3(1.12f*c.r + 0.14f*l, 0.94f*c.g + 0.02f, 0.76f*c.b + 0.04f), 0.8f);\n"
    "    else if (mode == 2) c = float3(smoothstep(0.05f, 0.95f, l));\n"
    "    else if (mode == 3) c = float3(0.06f, 1.0f, 0.34f) * sqrt(l) * 1.25f;\n"
    "    else if (mode == 4) {\n"
    "        float3 low = mix(float3(0.025f,0.01f,0.13f), float3(0.49f,0.03f,0.62f), smoothstep(0.0f,0.35f,l));\n"
    "        float3 high = mix(float3(1,0.18f,0.04f), float3(1,0.96f,0.53f), smoothstep(0.60f,0.92f,l));\n"
    "        c = mix(low, high, smoothstep(0.32f,0.65f,l));\n"
    "    } else if (mode == 5) {\n"
    "        float3 edge = abs(dfdx(c)) + abs(dfdy(c));\n"
    "        c = 0.2f*c + (float3(0.07f,0.6f,1) + float3(1,0.07f,0.34f) * c.r) * saturate(length(edge)*10);\n"
    "    } else if (mode == 6) c = floor(c * 5.0f + 0.5f) / 5.0f;\n"
    "    else if (mode == 7) c = mix(float3(0.02f,0.08f,0.16f), float3(0.7f,1,0.94f), sqrt(l));\n"
    "    else if (mode == 8) c = 1 - c;\n"
    "    float2 pixel = abs(v.uv - 0.5f) * h.output;\n"
    "    float scale = max(1.0f, h.output.y / 1080.0f);\n"
    "    if (guide == 1 && min(abs(pixel.x - h.output.x/6), abs(pixel.y - h.output.y/6)) < scale)\n"
    "        c = mix(c, float3(1), 0.48f);\n"
    "    if (guide == 2 && pixel.y > 0.5f * h.output.x / 2.39f) c = 0;\n"
    "    if (guide == 3 && pixel.x > h.output.y * (2.0f/3.0f)) c = 0;\n"
    "    if (aim) {\n"
    "        float2 u = pixel / scale;\n"
    "        float r = length(u);\n"
    "        float d = aim == 1 ? r - 2.0f : aim == 2 ? max(min(u.x,u.y) - 1.0f, abs(max(u.x,u.y)-8.0f)-4.0f) : abs(r-9.5f)-1;\n"
    "        if (d < 1.6f) c = d > 0 ? float3(0.04f) : (aim == 3 ? float3(1,0.7f,0.22f) : float3(0.45f,1,0.91f));\n"
    "    }\n"
    "    return float4(saturate(c), 1);\n"
    "}\n";

// Warm this optional pipeline when the user opens the menu. The original pipelines,
// including the plain present path, remain unchanged when effects are off.
static id<MTLRenderPipelineState> mod_pipeline(void)
{
    static dispatch_once_t once;
    static id<MTLRenderPipelineState> result;
    dispatch_once(&once, ^{
        NSError *err = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:MOD_SOURCE options:nil error:&err];
        if (lib) {
            MTLRenderPipelineDescriptor *p = [MTLRenderPipelineDescriptor new];
            p.vertexFunction = [lib newFunctionWithName:@"mod_vertex"];
            p.fragmentFunction = [lib newFunctionWithName:@"mod_fragment"];
            p.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
            result = [device newRenderPipelineStateWithDescriptor:p error:&err];
        }
        if (!result) fprintf(stderr, "victory_metal: optional display effects unavailable: %s\n", err.localizedDescription.UTF8String ?: "pipeline");
    });
    return result;
}
static BOOL mod_effects(id<MTLRenderCommandEncoder> e, id<MTLTexture> picture, id<MTLTexture> blend,
                        MTLViewport view, u64 state, BOOL qhd)
{
    uint32_t flags = state & 0xfffffu;
    if (!e || !picture || (!flags && !qhd)) return NO;
    qhd = qhd && qhd_for_look(flags);
    id<MTLRenderPipelineState> pipe = mod_pipeline();
    if (!pipe) return NO;
    const char *sharp = getenv("VICTORY_METAL_PRESENT_SHARP");
    struct mod_look arg = { flags, blend != nil, !sharp || strcmp(sharp, "0") != 0, qhd, { (float)view.width, (float)view.height } };
    [e setRenderPipelineState:pipe];
    [e setFragmentTexture:picture atIndex:0];
    [e setFragmentTexture:blend ?: picture atIndex:1];
    [e setFragmentBytes:&arg length:sizeof(arg) atIndex:0];
    [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    if (qhd) {
        static dispatch_once_t once;
        dispatch_once(&once, ^{
            fprintf(stderr, "victory_metal: VICTORY_METAL_UPSCALE_QHD=1: bounded cubic 1920x1080 to %.0fx%.0f before the overlay (encoded)\n", view.width, view.height);
        });
    }
    return YES;
}

// Repaint only when the selection, a value or the panel layout changes.
// A new texture lets previously submitted frames finish reading their own menu.
#import <CoreText/CoreText.h>
enum { MOD_W = 484, MOD_H = 684, MOD_WIDE_W = 680, MOD_WIDE_H = 350, MOD_ROWS = 14, MOD_SCALE = 2 };
struct mod_layout { BOOL wide; double x, y, w, h; };

// Prefer one column. On short windows choose the larger readable fit.
// Reserve the longest FPS pill (24 characters with FG) even while hidden
// so the counter row never moves under the user when cycling its value.
static struct mod_layout mod_fit(double width, double height, double density)
{
    const double unit = (height >= 1200 * density ? 4 : height >= 800 * density ? 3 : 2) * density;
    const double hudRight = (24 * 6 + 15) * unit + 6 * density;
    const double hudBottom = fmin(19 * unit + 6 * density, floor(height / 3));
    struct mod_layout best = {0};
    double bestScale = 0;
    for (int wide = 0; wide <= 1; ++wide) {
        const double pw = wide ? MOD_WIDE_W : MOD_W, ph = wide ? MOD_WIDE_H : MOD_H;
        const double pad = wide ? 12 : 18;
        double scale = fmin(density, fmin(width / (pw + 2 * pad), height / (ph + 2 * pad)));
        const double top = width - ceil((pw + pad) * scale) < hudRight ? hudBottom : 0;
        scale = fmin(scale, (height - top) / (ph + pad));
        if (scale <= bestScale) continue;
        const double w = round(pw * scale), h = round(ph * scale);
        best = (struct mod_layout){(BOOL)wide, width - w - round(pad * scale),
            fmax(top, floor((height - h) * 0.5)), w, h};
        bestScale = scale;
        if (scale >= 0.875 * density) break;
    }
    return best;
}
static void mod_box(CGContextRef ctx, double x, double y, double w, double h, double radius, unsigned rgb, double alpha)
{
    CGPathRef path = CGPathCreateWithRoundedRect(CGRectMake(x, -y - h, w, h), radius, radius, NULL);
    CGContextSetRGBFillColor(ctx, (rgb >> 16) / 255., ((rgb >> 8) & 255) / 255., (rgb & 255) / 255., alpha);
    CGContextAddPath(ctx, path);
    CGContextFillPath(ctx);
    CGPathRelease(path);
}
static void mod_label(CGContextRef ctx, NSString *s, double x, double baseline, double size, BOOL bold, BOOL right, unsigned rgb)
{
    CTFontRef font = CTFontCreateUIFontForLanguage(bold ? kCTFontUIFontEmphasizedSystem : kCTFontUIFontSystem, size, NULL);
    if (!font) return;
    NSDictionary *attributes = @{ (__bridge NSString *)kCTFontAttributeName: (__bridge id)font,
        (__bridge NSString *)kCTForegroundColorFromContextAttributeName: @YES };
    NSAttributedString *text = [[NSAttributedString alloc] initWithString:s attributes:attributes];
    CTLineRef line = CTLineCreateWithAttributedString((__bridge CFAttributedStringRef)text);
    if (right) x -= CTLineGetTypographicBounds(line, NULL, NULL, NULL);
    CGContextSetRGBFillColor(ctx, (rgb >> 16) / 255., ((rgb >> 8) & 255) / 255., (rgb & 255) / 255., 1);
    CGContextSetTextPosition(ctx, x, -baseline);
    CTLineDraw(line, ctx);
    CFRelease(line);
    CFRelease(font);
}
static id<MTLTexture> mod_panel(u64 state, BOOL effects, BOOL wide)
{
    NSString *const labels[] = { @"Color", @"Lens", @"Zoom", @"Aim marker", @"Framing", @"FPS counter",
        @"Camera speed", @"Invert vertical look", @"Sprint forward", @"Repeat jump", @"Steering", @"Throttle limit",
        @"Swap sticks", @"Reset all mods" };
    NSArray *toggle = @[@"Off", @"On"];
    NSArray *const options[] = {
        @[@"Original", @"Sunset", @"Noir", @"Night vision", @"Heat map", @"Neon edges", @"Poster", @"Cyanotype", @"Negative"],
        @[@"Normal", @"Mirror", @"Fisheye", @"Kaleidoscope", @"Vortex", @"Pixel art"],
        @[@"1×", @"1.25×", @"1.5×", @"2×", @"3×"], @[@"Off", @"Dot", @"Cross", @"Ring"],
        @[@"Full", @"Thirds", @"Cinema", @"4:3"], @[@"Profile", @"Show", @"Hide"],
        @[@"Normal", @"0.4×", @"0.7×", @"1.5×", @"2×"], toggle, toggle, toggle,
        @[@"Normal", @"Fine", @"Quick", @"Reverse"], @[@"Off", @"35%", @"60%", @"85%"], toggle, @[@"Enter"]
    };
    NSString *const hints[] = {
        @"Heat map colors show picture brightness.", @"Distort the picture. A separate HUD stays in place.",
        @"Zoom in around the center of the picture.", @"Add a fixed marker at the center of the picture.",
        @"Show thirds or add black bars.", @"Override the profile’s FPS counter for this session.",
        @"Adjust look speed after any stick swap.", @"Reverse vertical camera movement.",
        @"On foot, push forward at least 80% to sprint.", @"On foot, hold jump for repeated presses.",
        @"Driving only. Fine halves steering. Quick adds 50%.", @"Cap accelerator input while driving.",
        @"Swap the two sticks before applying other changes.", @"Reset all mods and restore the profile FPS setting."
    };
    _Static_assert(sizeof(labels) / sizeof(*labels) == MOD_ROWS && sizeof(options) / sizeof(*options) == MOD_ROWS &&
                   sizeof(hints) / sizeof(*hints) == MOD_ROWS, "mod menu items");
    const unsigned row = (unsigned)(state >> 56) & 15u;
    const unsigned pw = wide ? MOD_WIDE_W : MOD_W, ph = wide ? MOD_WIDE_H : MOD_H;
    const unsigned width = pw * MOD_SCALE, height = ph * MOD_SCALE;
    CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
    CGContextRef ctx = CGBitmapContextCreate(NULL, width, height, 8, width * 4, cs, kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
    CGColorSpaceRelease(cs);
    if (!ctx) return nil;
    CGContextClearRect(ctx, CGRectMake(0, 0, width, height));
    CGContextScaleCTM(ctx, MOD_SCALE, MOD_SCALE);
    // Anchor both layouts at the top without flipping Core Text glyphs.
    CGContextTranslateCTM(ctx, 0, ph);
    CGContextSetTextMatrix(ctx, CGAffineTransformIdentity);
    // Opaque behind text. Only antialiased corners need straight-alpha conversion.
    mod_box(ctx, 0, 0, pw, ph, wide ? 16 : 22, 0x0b1523, 1);
    if (!wide) {
        mod_box(ctx, 22, 22, 42, 5, 2.5, 0x5ee2c2, 1);
        mod_box(ctx, 68, 22, 13, 5, 2.5, 0xffba73, 1);
    }
    mod_label(ctx, @"Victory-SebMac Mod Menu", wide ? 18 : 22, wide ? 28 : 60, wide ? 21 : 26, YES, NO, 0xf5fafc);
    mod_label(ctx, @"Session only   ·   The game keeps running", wide ? pw - 18 : 23, wide ? 27 : 84, 15, NO, wide, 0xffcd93);
    const double col = wide ? pw / 2 : pw;
    const double inset = wide ? 18 : 24;
    for (unsigned i = 0; i < MOD_ROWS; i++) {
        const BOOL controls = i >= 6;
        const double left = wide && controls ? col : 0;
        if (i == 0 || i == 6) {
            const double y = wide ? 52 : (controls ? 325 : 111);
            mod_label(ctx, controls ? @"CONTROLS" : @"PICTURE", left + inset, y, 14, YES, NO, 0x98bace);
            mod_box(ctx, left + inset + 98, y - 5, col - 2 * inset - 98, 1, 0, 0x30485c, 1);
        }
        const double top = wide ? (controls ? 60 + (i - 6) * 26 : 61 + i * 36)
                                : 118 + i * 30 + (controls ? 34 : 0);
        const double baseline = top + (wide ? 19 : 21);
        BOOL focus = i == row;
        unsigned value = (state >> (4*i)) & 15;
        if (value >= options[i].count) value = 0;
        if (focus) mod_box(ctx, left + inset - 10, top, col - 2 * inset + 20, wide ? 26 : 30, 8, 0x5ee2c2, 1);
        const BOOL missing = !effects && i < 5;
        unsigned ink = focus ? 0x071c22 : missing ? 0xffcd93 : value ? 0x65e7c7 : 0xc2d5e0;
        mod_label(ctx, labels[i], left + inset, baseline, 16, focus || i == 13, NO, focus ? 0x071c22 : 0xf2f6fa);
        NSString *choice = options[i][value];
        if (missing) choice = @"Unavailable";
        else if (focus && i != 13) choice = [NSString stringWithFormat:@"‹    %@    ›", choice];
        mod_label(ctx, choice, left + col - inset, baseline, 16, focus || value, YES, ink);
    }
    const BOOL unavailable = !effects && row < 5;
    NSString *hint = unavailable ? @"Picture effects are unavailable this session." : hints[row < MOD_ROWS ? row : 0];
    mod_label(ctx, hint, inset, wide ? 295 : 600, 15, NO, NO, unavailable ? 0xffcd93 : 0xc2d5e0);
    mod_box(ctx, 0, wide ? 310 : 618, pw, 1, 0, 0x30485c, 1);
    NSString *keys = @"↑ ↓  Select     ← →  Change     Enter  Next value";
    if (row == 13) keys = @"↑ ↓  Select     Enter  Reset all";
    if (unavailable) keys = @"↑ ↓  Select";
    mod_label(ctx, keys, inset, wide ? 335 : 643, 15, YES, NO, 0xe1ecf2);
    mod_label(ctx, @"R  Reset all     Esc or F7  Close", wide ? pw - inset : inset, wide ? 335 : 666, 15, YES, wide, 0xe1ecf2);
    uint8_t *pixel = CGBitmapContextGetData(ctx);
    // The existing overlay pipeline takes straight alpha.
    for (size_t i = 0; i < width * height; i++, pixel += 4)
        if (pixel[3] && pixel[3] != 255) for (int k = 0; k < 3; k++) pixel[k] = (uint8_t)((pixel[k]*255u + pixel[3]/2u) / pixel[3]);
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:width height:height mipmapped:NO];
    desc.storageMode = MTLStorageModeShared;
    desc.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> panel = [device newTextureWithDescriptor:desc];
    [panel replaceRegion:MTLRegionMake2D(0,0,width,height) mipmapLevel:0 withBytes:CGBitmapContextGetData(ctx) bytesPerRow:width*4];
    CGContextRelease(ctx);
    return panel;
}

// PRESENT_PLANES_BEGIN
static BOOL same_plane(id<MTLTexture> a, id<MTLTexture> b)
{
    return a == b || (a && b && a.width == b.width && a.height == b.height && a.pixelFormat == b.pixelFormat);
}
// A plane appearing or disappearing moves the UI into or out of the picture.
// Never interpolate across that change, even if both upscales supplied motion.
static BOOL pair_planes(id<MTLTexture> a, id<MTLTexture> oa, id<MTLTexture> b, id<MTLTexture> ob)
{
    return a && b && same_plane(a, b) && same_plane(oa, ob);
}
static BOOL prepare_planes(MTLRenderPassDescriptor *pass, id<MTLTexture> picture, id<MTLTexture> overlay, MTLViewport *view)
{
    id<MTLTexture> fit = picture ?: overlay, target = pass.colorAttachments[0].texture;
    BOOL bars = present_viewport(fit.width, fit.height, target.width, target.height, view);
    pass.colorAttachments[0].loadAction = (bars || !picture) ? MTLLoadActionClear : MTLLoadActionDontCare;
    if (bars || !picture) pass.colorAttachments[0].clearColor = MTLClearColorMake(0.0, 0.0, 0.0, 1.0);
    return bars;
}
static void draw_planes(id<MTLRenderCommandEncoder> e, id<MTLTexture> target, id<MTLTexture> picture,
                        id<MTLTexture> blend, id<MTLTexture> overlay, BOOL bars, MTLViewport view)
{
    if (bars) [e setViewport:view];
    if (picture) {
        [e setRenderPipelineState:blend ? blend_pipeline : present_pipeline];
        [e setFragmentTexture:picture atIndex:0];
        if (blend) [e setFragmentTexture:blend atIndex:1];
        [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    }
    if (overlay && overlay_pipeline) {
        [e setRenderPipelineState:overlay_pipeline];
        [e setFragmentTexture:overlay atIndex:0];
        [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    }
    if (bars) [e setViewport:(MTLViewport){0.0, 0.0, (double)target.width, (double)target.height, 0.0, 1.0}];
}
// PRESENT_PLANES_END

// The frame-generator and direct paths each take one snapshot per presented
// picture. Keep the unmodified path exact, including when the menu is visible.
static u64 mod_draw_planes(id<MTLRenderCommandEncoder> e, id<MTLTexture> target, id<MTLTexture> picture,
                           id<MTLTexture> blend, id<MTLTexture> overlay, BOOL bars, MTLViewport view)
{
    const u64 state = mod_snapshot();
    const BOOL qhd = qhd_requested() && picture && !blend && qhd_fit(picture.width, picture.height, view);
    if (picture && (qhd || (state & 0xfffffu))) {
        if (bars) [e setViewport:view];
        if (mod_effects(e, picture, blend, view, state, qhd)) picture = nil;
    }
    draw_planes(e, target, picture, blend, overlay, bars, view);
    return state;
}

// The command buffers used for presentation retain the textures they read.
// Publish a new one whenever text changes. Never rewrite an in-flight texture.
static BOOL mod_draw_panel(id<MTLRenderCommandEncoder> e, id<MTLTexture> target, u64 state)
{
    if (!e || !target || !overlay_pipeline) return NO;
    if (!(state >> 63)) return YES;
    static os_unfair_lock lock = OS_UNFAIR_LOCK_INIT;
    const struct mod_layout fit = mod_fit(target.width, target.height, atomic_load(&layer_scale));
    static BOOL cachedWide;
    static u64 key;
    static id<MTLTexture> cached;
    os_unfair_lock_lock(&lock);
    id<MTLTexture> panel = key == state && cachedWide == fit.wide ? cached : nil;
    os_unfair_lock_unlock(&lock);
    if (!panel) {
        panel = mod_panel(state, mod_pipeline() != nil, fit.wide);
        if (!panel) return NO;
        os_unfair_lock_lock(&lock);
        key = state;
        cachedWide = fit.wide;
        cached = panel;
        os_unfair_lock_unlock(&lock);
    }
    if (fit.w < 1.0 || fit.h < 1.0) return NO;
    [e setViewport:(MTLViewport){fit.x, fit.y, fit.w, fit.h, 0.0, 1.0}];
    [e setRenderPipelineState:overlay_pipeline];
    [e setFragmentTexture:panel atIndex:0];
    [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    return YES;
}
// MOD_MENU_END


// 3: present a picture and optional overlay. A missing picture leaves
// the overlay on black. With no planes the whole viewport is black. The
// present is committed behind everything submitted before it. `cpu_ns` is
// the time in this call, `waited_ns` the part of it spent waiting for a
// drawable. Every `refit` frames the drawable size follows the window.
struct present_args { u64 frame, refit, texture, overlay, ok, width, height, cpu_ns, waited_ns; };

// Diagnostics, off unless VICTORY_METAL_SHOT=<macOS folder> is set: when the
// file <folder>/go exists, the next frame's large render targets (in pass
// order), the presented plane, the overlay plane and the window's picture
// are written as PNGs into the folder, each with a log line (size, format,
// RGB min/max/mean, and whether the plane was a render target that frame).
static const char *shot_dir(void) { static const char *d; static int once; if (!once) { d = getenv("VICTORY_METAL_SHOT"); once = 1; } return d; }
static _Atomic int shot_state; // 0 idle, 1 recording passes, 2 dump at this present
static NSMutableArray<id<MTLTexture>> *shot_rts;
static os_unfair_lock shot_lock = OS_UNFAIR_LOCK_INIT;
static u64 shot_frame;

static void shot_note_pass(MTLRenderPassDescriptor *pass)
{
    if (atomic_load(&shot_state) != 1) return;
    os_unfair_lock_lock(&shot_lock);
    for (int i = 0; i < 8; i++) {
        id<MTLTexture> t = pass.colorAttachments[i].texture;
        if (t && t.width >= 640 && shot_rts.count < 32 && ![shot_rts containsObject:t]) [shot_rts addObject:t];
    }
    os_unfair_lock_unlock(&shot_lock);
}

static float shot_half(uint16_t h)
{
    uint32_t e = h >> 10 & 31, m = h & 1023; float v;
    if (e == 0) v = ldexpf((float)m, -24); else if (e == 31) v = m ? NAN : INFINITY; else v = ldexpf((float)(m | 1024), (int)e - 25);
    return h & 0x8000 ? -v : v;
}
static float shot_f11(uint32_t x, int mb) { uint32_t e = x >> mb & 31, m = x & ((1u << mb) - 1); return e == 0 ? ldexpf((float)m, -14 - mb) : ldexpf((float)(m | (1u << mb)), (int)e - 15 - mb); }

// Bytes per texel of the formats it can write; 0 for the rest.
static int shot_bpp(MTLPixelFormat f)
{
    switch (f) {
    case MTLPixelFormatR8Unorm: return 1;
    case MTLPixelFormatR16Float: return 2;
    case MTLPixelFormatRGBA8Unorm: case MTLPixelFormatRGBA8Unorm_sRGB: case MTLPixelFormatBGRA8Unorm: case MTLPixelFormatBGRA8Unorm_sRGB:
    case MTLPixelFormatRGB10A2Unorm: case MTLPixelFormatBGR10A2Unorm: case MTLPixelFormatRG11B10Float: case MTLPixelFormatR32Float: case MTLPixelFormatRG16Float: return 4;
    case MTLPixelFormatRGBA16Float: return 8;
    case MTLPixelFormatRGBA32Float: return 16;
    default: return 0;
    }
}

static void shot_texel(MTLPixelFormat f, const uint8_t *p, float c[4])
{
    uint32_t w = 0; if (shot_bpp(f) == 4) memcpy(&w, p, 4);
    const uint16_t *h = (const uint16_t *)p; const float *fl = (const float *)p;
    c[0] = c[1] = c[2] = 0; c[3] = 1;
    switch (f) {
    case MTLPixelFormatR8Unorm: c[0] = c[1] = c[2] = p[0] / 255.f; break;
    case MTLPixelFormatR16Float: c[0] = c[1] = c[2] = shot_half(h[0]); break;
    case MTLPixelFormatR32Float: c[0] = c[1] = c[2] = fl[0]; break;
    case MTLPixelFormatRG16Float: c[0] = shot_half(h[0]); c[1] = shot_half(h[1]); break;
    case MTLPixelFormatRGBA8Unorm: case MTLPixelFormatRGBA8Unorm_sRGB: for (int i = 0; i < 4; i++) c[i] = p[i] / 255.f; break;
    case MTLPixelFormatBGRA8Unorm: case MTLPixelFormatBGRA8Unorm_sRGB: c[0] = p[2] / 255.f; c[1] = p[1] / 255.f; c[2] = p[0] / 255.f; c[3] = p[3] / 255.f; break;
    case MTLPixelFormatRGB10A2Unorm: c[0] = (w & 1023) / 1023.f; c[1] = (w >> 10 & 1023) / 1023.f; c[2] = (w >> 20 & 1023) / 1023.f; c[3] = (w >> 30) / 3.f; break;
    case MTLPixelFormatBGR10A2Unorm: c[2] = (w & 1023) / 1023.f; c[1] = (w >> 10 & 1023) / 1023.f; c[0] = (w >> 20 & 1023) / 1023.f; c[3] = (w >> 30) / 3.f; break;
    case MTLPixelFormatRG11B10Float: c[0] = shot_f11(w & 2047, 6); c[1] = shot_f11(w >> 11 & 2047, 6); c[2] = shot_f11(w >> 22, 5); break;
    case MTLPixelFormatRGBA16Float: for (int i = 0; i < 4; i++) c[i] = shot_half(h[i]); break;
    case MTLPixelFormatRGBA32Float: for (int i = 0; i < 4; i++) c[i] = fl[i]; break;
    default: break;
    }
}

struct shot_item { char name[64]; id<MTLTexture> tex; id<MTLBuffer> buf; u64 row; };

// Encodes the copy of level 0, slice 0 of `t` into a shared buffer; NO if its format is not handled.
static BOOL shot_copy(id<MTLBlitCommandEncoder> blit, id<MTLTexture> t, struct shot_item *it)
{
    int bpp = shot_bpp(t.pixelFormat);
    if (!bpp || t.sampleCount > 1 || t.textureType == MTLTextureType3D) {
        fprintf(stderr, "victory_metal: shot %s: %lux%lu format %lu type %lu samples %lu not written\n", it->name,
                (unsigned long)t.width, (unsigned long)t.height, (unsigned long)t.pixelFormat, (unsigned long)t.textureType, (unsigned long)t.sampleCount);
        return NO;
    }
    it->row = (u64)t.width * bpp;
    it->buf = [device newBufferWithLength:it->row * t.height options:MTLResourceStorageModeShared];
    if (!it->buf) return NO;
    it->tex = t;
    [blit copyFromTexture:t sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(t.width, t.height, 1)
                 toBuffer:it->buf destinationOffset:0 destinationBytesPerRow:it->row destinationBytesPerImage:it->row * t.height];
    return YES;
}

static void shot_write(const struct shot_item *it, const char *note)
{
    id<MTLTexture> t = it->tex; size_t w = t.width, h = t.height; int bpp = shot_bpp(t.pixelFormat);
    uint8_t *rgba = malloc(w * h * 4); const uint8_t *src = it->buf.contents;
    float mn[3] = {INFINITY, INFINITY, INFINITY}, mx[3] = {-INFINITY, -INFINITY, -INFINITY}; double sum[3] = {0}, asum = 0;
    for (size_t y = 0; y < h; y++) for (size_t x = 0; x < w; x++) {
        float c[4]; shot_texel(t.pixelFormat, src + y * it->row + x * bpp, c);
        for (int k = 0; k < 3; k++) { if (c[k] < mn[k]) mn[k] = c[k]; if (c[k] > mx[k]) mx[k] = c[k]; sum[k] += c[k]; }
        asum += c[3];
        uint8_t *d = rgba + (y * w + x) * 4;
        for (int k = 0; k < 3; k++) { float v = c[k] != c[k] ? 0 : c[k] < 0 ? 0 : c[k] > 1 ? 1 : c[k]; d[k] = (uint8_t)(v * 255.f + .5f); }
        d[3] = 255; // alpha shown opaque; its mean is logged
    }
    double n = (double)(w * h);
    fprintf(stderr, "victory_metal: shot frame %llu %s: %zux%zu format %lu%s rgb min %.3g %.3g %.3g max %.3g %.3g %.3g mean %.3g %.3g %.3g alpha mean %.3g\n",
            shot_frame, it->name, w, h, (unsigned long)t.pixelFormat, note, mn[0], mn[1], mn[2], mx[0], mx[1], mx[2], sum[0] / n, sum[1] / n, sum[2] / n, asum / n);
    char path[1024]; snprintf(path, sizeof path, "%s/frame%llu-%s.png", shot_dir(), shot_frame, it->name);
    CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef ctx = CGBitmapContextCreate(rgba, w, h, 8, w * 4, cs, kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big);
    CGImageRef img = ctx ? CGBitmapContextCreateImage(ctx) : NULL;
    CFURLRef url = CFURLCreateFromFileSystemRepresentation(NULL, (const UInt8 *)path, (CFIndex)strlen(path), false);
    CGImageDestinationRef dst = url && img ? CGImageDestinationCreateWithURL(url, CFSTR("public.png"), 1, NULL) : NULL;
    if (dst) { CGImageDestinationAddImage(dst, img, NULL); if (!CGImageDestinationFinalize(dst)) fprintf(stderr, "victory_metal: shot: %s not written\n", path); CFRelease(dst); }
    else fprintf(stderr, "victory_metal: shot: cannot write %s\n", path);
    if (url) CFRelease(url); if (img) CGImageRelease(img); if (ctx) CGContextRelease(ctx); CGColorSpaceRelease(cs); free(rgba);
}

// VICTORY_FRAMEGEN=1: a simple frame generator. Between two frames of the title's it
// shows one more, the half-way mix of both, then the newer frame half a frame later.
// Moving things ghost; it adds about half a frame of latency.
// VICTORY_FRAMEGEN=mvfg: the frame shown between is made from the title's motion vectors and depth instead
// (fg_generate below); it needs VICTORY_METAL_UPSCALER=metalfx, whose upscaling command brings both.
// VICTORY_FRAMEGEN=metalfx: the same, the frame made by MetalFX's frame interpolator (fg_interpolate; macOS 26).
static int fg_mode(void) { static int m = -1; if (m < 0) { const char *v = getenv("VICTORY_FRAMEGEN"); m = !v ? 0 : strcmp(v, "1") == 0 ? 1 : strcmp(v, "mvfg") == 0 ? 2 : strcmp(v, "metalfx") == 0 ? 3 : 0; } return m; }
static int fg_on(void) { return fg_mode() != 0; }
static int fg_mvfg(void) { return fg_mode() >= 2; } // a frame made from the title's motion vectors and depth, by either
// The title's thread only copies its frame (and UI plane) into a ring of three (more slots are made only with
// VICTORY_FRAMEGEN_QUEUE=1, where one is still being shown) and
// goes on; a thread of the FG's own shows the mix, waits half a frame, then the frame,
// so waiting for the display never holds the title up.
#define FG_SLOTS 6
static id<MTLTexture> fg_ring[FG_SLOTS], fg_oring[FG_SLOTS];
static int fg_ohas[FG_SLOTS], fg_latest = -1, fg_prevslot = -1;
// VICTORY_FRAMEGEN_QUEUE=1 (off by default; with a generator): the two pictures of a frame go to the display by a
// command queue of their own. On the title's queue the title's frame is handed over only once a drawable is free, which
// is when the picture before it reaches the display, and by then the title has committed much of its next frame: the
// picture waits behind that work, and is shown late by as much. On its own queue it waits for its pictures alone (a
// shared event the title's queue signals after the copy, and after the generation), and the GPU takes it between two
// encoders of the title's. A slot being shown is not written until its last picture is drawn (`fg_reading`).
static id<MTLCommandQueue> fg_queue;
static id<MTLSharedEvent> fg_event;
static u64 fg_event_value;                                           // under submit_lock
static _Atomic u64 fg_title_at[FG_SLOTS], fg_made_at[FG_SLOTS]; // set under submit_lock, before the slot is told of (fg_mu)
static _Atomic int fg_reading[FG_SLOTS];
static _Atomic u64 fg_n_crowded; // frames that found no slot free of a reader
// FG_SLOT_BEGIN
// fg_mu holds the display thread at its current slot while we decide. Only
// completed GPU readers can release their references without that mutex.
static int fg_write_slot(int latest, int previous, const _Atomic int *reading)
{
    for (int w = 0; w < FG_SLOTS; w++) {
        if (w != latest && w != previous && !atomic_load(&reading[w])) return w;
    }
    return -1;
}
// FG_SLOT_END
static int fg_own_queue(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_FRAMEGEN_QUEUE");
        int want = v && strcmp(v, "1") == 0 && fg_mvfg();
        if (want) {
            fg_queue = [device newCommandQueueWithMaxCommandBufferCount:16];
            fg_event = [device newSharedEvent];
            fg_queue.label = @"victory display";
            if (!fg_queue || !fg_event) want = 0;
            fprintf(stderr, "victory_metal: framegen: VICTORY_FRAMEGEN_QUEUE=1: pictures go to the display by %s\n", want ? "a queue of their own" : "the title's queue (no second queue or event could be made)");
        }
        on = want;
    }
    return on;
}
// VICTORY_FRAMEGEN_QUEUE_AB=<n> (a measurement, with VICTORY_FRAMEGEN_QUEUE=1): the queue of their own only in every
// other stretch of n frames of the title's (the VICTORY_FRAMEGEN_TIMES lines say which: own 0 or 1).
static int fg_own_for(u64 frame)
{
    static int n = -1;
    if (n < 0) { const char *v = getenv("VICTORY_FRAMEGEN_QUEUE_AB"); n = v ? atoi(v) : 0; if (n < 0) n = 0; }
    return !n || frame / (u64)n % 2;
}
static int fg_show_own = 1; // the display thread's alone
// What the display thread waits for that no picture needs (both off by default; by halves with VICTORY_METAL_AB=
// display_free, =display_first, or =display for the two).
// VICTORY_FRAMEGEN_FREE=1 (with VICTORY_FRAMEGEN_QUEUE=1): it hands its pictures over without the submit lock. Its own
// queue needs no order with the title's: the event says when a picture is there. The thread that encodes the title's work
// holds that lock for a batch at a time and takes it again at once while more are waiting, and a finished picture waited
// for the last of them.
// VICTORY_FRAMEGEN_FIRST=1: it runs in the user-interactive class. It was made like any thread (31), under the title's
// recording threads (40 with VICTORY_THREAD_PRIORITY=record_high), our streaming workers and the pool (36).
static int ab_for(const char *name);
static int fg_display_on(const char *switched, const char *half)
{
    const char *v = getenv(switched);
    return v && strcmp(v, "1") == 0 && ab_for(half) && ab_for("display");
}
static void fg_rank(void) // the display thread's alone, before a frame
{
    static int first = 0, told;
    const int want = fg_display_on("VICTORY_FRAMEGEN_FIRST", "display_first");
    if (want == first) return;
    first = want;
    int r = pthread_set_qos_class_self_np(want ? QOS_CLASS_USER_INTERACTIVE : QOS_CLASS_DEFAULT, 0), policy = 0;
    struct sched_param rank = {0};
    pthread_getschedparam(pthread_self(), &policy, &rank);
    if (told++ < 4) fprintf(stderr, "victory_metal: framegen: VICTORY_FRAMEGEN_FIRST=1: the display thread in the %s class: %s (priority %d)\n",
                            want ? "user-interactive" : "default", r ? strerror(r) : "ok", rank.sched_priority);
}
// With submit_lock held: `commands` (the title's queue) says when what it wrote is there. A buffer that ends in an
// error never signals: its handler does, so no picture waits for it for good.
static u64 fg_signal(id<MTLCommandBuffer> commands)
{
    u64 at = ++fg_event_value;
    [commands encodeSignalEvent:fg_event value:at];
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status == MTLCommandBufferStatusError && fg_event.signaledValue < at) fg_event.signaledValue = at;
    }];
    return at;
}
static u64 fg_seq;
static double fg_put_at; // when the newest frame was told of (under fg_mu)
static pthread_mutex_t fg_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t fg_cv = PTHREAD_COND_INITIALIZER;
static u64 fg_last;
static double fg_dt = 0.1;
static _Atomic double fg_fps = -1.0;
// The title's last five frame times: the middle one of them is what half a frame is taken from where one long frame
// (a load, a new place) must not move it (VICTORY_FRAMEGEN_PACE=seen).
static double fg_five[5] = { 0.1, 0.1, 0.1, 0.1, 0.1 };
static double fg_middle(void)
{
    double v[5]; memcpy(v, fg_five, sizeof v);
    for (int i = 1; i < 5; i++) for (int j = i; j > 0 && v[j - 1] > v[j]; j--) { double t = v[j]; v[j] = v[j - 1]; v[j - 1] = t; }
    return v[2];
}
static double fg_real_fps(void) { return atomic_load_explicit(&fg_fps, memory_order_relaxed); }
static void fg_tick(void)
{
    u64 now = now_ns();
    if (fg_last) { double dt = (double)(now - fg_last) * 1e-9; if (dt > 0.5) dt = 0.5; memmove(fg_five, fg_five + 1, 4 * sizeof *fg_five); fg_five[4] = dt; fg_dt = fg_fps < 0 ? dt : fg_dt * 0.85 + dt * 0.15; fg_fps = 1.0 / fg_dt; }
    fg_last = now;
}
static id<MTLTexture> fg_fit(id<MTLTexture> have, id<MTLTexture> like)
{
    if (have && have.width == like.width && have.height == like.height && have.pixelFormat == like.pixelFormat) return have;
    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:like.pixelFormat width:like.width height:like.height mipmapped:NO];
    td.usage = MTLTextureUsageShaderRead; td.storageMode = MTLStorageModePrivate;
    return [device newTextureWithDescriptor:td];
}
// With a generator: when each picture reached the display (the drawable's presented time), as how far the title's
// frame stood from the middle between the generated frames before and after it; 0 is an even rhythm, half the pair's
// length is the two pictures of a pair shown one right after the other. Counted over whole generated -> title's ->
// generated runs, on the "framegen: shown" line.
static os_unfair_lock fg_pace_lock = OS_UNFAIR_LOCK_INIT;
static double fg_at_gen, fg_at_real, fg_off_sum, fg_off_worst, fg_pair_sum;
static u64 fg_off_n;
// Count completed displays, not just generated work. Some drawables
// never reach the display (presentedTime == 0).
static u64 fg_delivered[2], fg_unshown, fg_gap90;
static double fg_previous_time;
static void fg_delivery_report(void)
{
    static u64 last;
    u64 now = now_ns();
    if (!last) last = now;
    if (now - last < 5000000000ull) return;
    double seconds = (double)(now-last) * 1e-9;
    last = now;
    os_unfair_lock_lock(&fg_pace_lock);
    u64 real = fg_delivered[0], gen = fg_delivered[1], zero = fg_unshown, gaps = fg_gap90;
    fg_delivered[0] = fg_delivered[1] = fg_unshown = fg_gap90 = 0;
    os_unfair_lock_unlock(&fg_pace_lock);
    fprintf(stderr, "victory_metal: delivery %.3f s: real %llu generated %llu unshown %llu gaps90 %llu visible_fps %.2f\n",
            seconds, real, gen, zero, gaps, (real + gen)/seconds);
}
// VICTORY_FRAMEGEN_TIMES=1 (a diagnostic, off by default): a line for every picture: when it was handed over, when the
// GPU ran it (start and end) and when it reached the display, in seconds of one clock; and what came before: when the
// title's present had told of the frame, when the display thread began with it, had a drawable, and was past the submit
// lock (`side`: the half of VICTORY_METAL_AB).
static int fg_times(void) { static int on = -1; if (on < 0) { const char *v = getenv("VICTORY_FRAMEGEN_TIMES"); on = v && strcmp(v, "1") == 0; } return on; }
static void fg_presented(int generated, double at)
{
    os_unfair_lock_lock(&fg_pace_lock);
    if (!isfinite(at) || at <= 0.0) { fg_unshown++; os_unfair_lock_unlock(&fg_pace_lock); return; }
    fg_delivered[!!generated]++;
    // Count delayed callbacks but never rewind the display-phase estimator.
    if (at <= fg_previous_time) { os_unfair_lock_unlock(&fg_pace_lock); return; }
    if (fg_previous_time && at - fg_previous_time >= 0.09) fg_gap90++;
    fg_previous_time = at;
    if (!generated) fg_at_real = fg_at_gen > 0.0 && fg_at_real == 0.0 ? at : -1.0;
    else {
        if (fg_at_gen > 0.0 && fg_at_real > fg_at_gen && at > fg_at_real && at - fg_at_gen < 0.5) {
            double off = fabs((fg_at_real - fg_at_gen) - (at - fg_at_real)) * 0.5;
            fg_off_sum += off; fg_pair_sum += at - fg_at_gen; fg_off_n++;
            if (off > fg_off_worst) fg_off_worst = off;
        }
        fg_at_gen = at; fg_at_real = 0.0;
    }
    os_unfair_lock_unlock(&fg_pace_lock);
}
// VICTORY_FRAMEGEN_PACE=<0.1-1>: with a generator each picture is given to the display to hold for at least that
// share of half the title's frame time before the next takes its place (presentDrawable:afterMinimumDuration:), so
// two pictures the GPU finished together are not shown one right after the other. Off without it.
static double fg_pace(void)
{
    static double share = -1.0;
    if (share < 0.0) { const char *v = getenv("VICTORY_FRAMEGEN_PACE"); double x = v ? !strcmp(v, "even") || !strcmp(v, "seen") ? 0.8 : atof(v) : 0.0; share = x >= 0.1 && x <= 1.0 ? x : 0.0; }
    return share;
}
// 0: a share as above, 1: `even`, 2: `seen`. VICTORY_FRAMEGEN_PACE_AB=<n> (a measurement): the three by turns, each for
// n frames of the title's (the VICTORY_FRAMEGEN_TIMES lines say which).
static int fg_rhythm(u64 frame)
{
    static int mode = -1, n;
    if (mode < 0) {
        const char *v = getenv("VICTORY_FRAMEGEN_PACE"), *ab = getenv("VICTORY_FRAMEGEN_PACE_AB");
        n = ab ? atoi(ab) : 0; if (n < 0) n = 0;
        mode = v && !strcmp(v, "even") ? 1 : v && !strcmp(v, "seen") ? 2 : 0;
        if (mode == 2 || n) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_PACE=seen: the title's frame goes to the display half a frame after the generated one was seen there%s\n", n ? " (by turns with 0.80 and even)" : "");
    }
    return n ? (int)(frame / (u64)n % 3) : mode;
}
// VICTORY_FRAMEGEN_PACE=seen: the title's frame of a pair is drawn at once, but given to the display only when the
// generated one before it is on the screen (its presented handler), for the time half a frame after that. A hold
// (afterMinimumDuration) counts in whole steps of 1/120 s and ends up to two steps of 1/240 s early, wherever the
// picture before came, and has to be asked for before anyone knows that. `lead` is how much later than asked such
// pictures have been coming, on average, and is asked for less. One title's frame waits at a time.
// FG_TURN_BEGIN
static os_unfair_lock fg_turn_lock = OS_UNFAIR_LOCK_INIT;
static struct { id<CAMetalDrawable> drawable; double half; u64 pair, frame; } fg_turn; // its drawing is already scheduled
static _Atomic int fg_turn_going; // it is being handed over
static u64 fg_seen_pair, fg_pair;           // the newest pair whose generated picture was on the screen; the pair being shown
static double fg_seen_at, fg_lead;          // when (0: the display dropped it)
static u64 fg_timed_pair;                   // the newest pair whose title's frame was handed over with a time
static _Atomic u64 fg_n_lost, fg_n_hurried, fg_n_early; // frames of the title's never shown (the display thread was behind); those not waited for; those shown early
static _Atomic u64 fg_newest; // the newest frame handed to the display thread (fg_seq)
static u64 fg_at_work;       // the one it shows
// With FRAMEGEN_QUEUE=1 and FRAMEGEN_PACE=seen, VICTORY_FRAMEGEN_HAND=1 bounds the wait for a generated
// picture. On the reference display, some completed pictures did not appear until the next present. Waiting
// for their callbacks could leave the screen unchanged for 100 to 180 ms. Start the timer after the GPU
// finishes and the hold expires. A new timestamp for the preceding frame can extend the timer once.
// Core Animation can hold its layer lock in a presented handler. Dispatch the next present outside it.
// VICTORY_METAL_AB=hand enables this behavior in alternating blocks of AB_FRAMES presents.
static double fg_due;        // when the title's frame handed over last is, or was, to be on the screen (0: not known)
static u64 fg_shown_pair;    // ignore duplicate or older title timestamps, including unpaired frames
static u64 fg_gone_pair;     // the newest pair whose title's frame was handed over
static u64 fg_late_pair;     // the newest pair whose title's frame waits for its generated picture no longer
static _Atomic u64 fg_n_unseen; // generated pictures the display was given and did not show in time
enum { FG_LAGS = 15 };
static double fg_made_when, fg_made_hold;  // when the generated picture of `fg_made_pair` is due, and how long after the title's frame before it
static double fg_lags[FG_LAGS];            // how long after its time each of the last ones was heard of
static u64 fg_made_pair, fg_lag_n;
static double fg_clock(void);
// The one that waits goes to the display if all it waits for is there, or (`now`) as it is.
static void fg_turn_go(int now)
{
    os_unfair_lock_lock(&fg_turn_lock);
    // The callback can claim the pending drawable between an unlocked
    // test and taking this lock. Preserve presentation order in that race.
    while (now && atomic_load(&fg_turn_going)) {
        os_unfair_lock_unlock(&fg_turn_lock);
        usleep(20);
        os_unfair_lock_lock(&fg_turn_lock);
    }
    id<CAMetalDrawable> d = fg_turn.drawable;
    const int seen = fg_seen_pair >= fg_turn.pair, late = !seen && !now && fg_late_pair >= fg_turn.pair;
    double at = seen && fg_seen_at > 0.0 ? fg_seen_at + fg_turn.half - fg_lead : 0.0;
    if (!d || !(seen || now || late)) { os_unfair_lock_unlock(&fg_turn_lock); return; }
    if (!seen) atomic_fetch_add(&fg_n_hurried, 1);
    // Two newer frames are here already: with a third the display thread would skip one. This one goes at once.
    if (at > 0.0 && atomic_load(&fg_newest) >= fg_turn.frame + 2) { at = 0.0; atomic_fetch_add(&fg_n_early, 1); }
    fg_turn.drawable = nil;
    if (at > 0.0) fg_timed_pair = fg_turn.pair;
    fg_gone_pair = fg_turn.pair;
    fg_due = at > 0.0 ? at + fg_lead : fg_clock();
    atomic_store(&fg_turn_going, 1);
    os_unfair_lock_unlock(&fg_turn_lock);
    if (at > 0.0) [d presentAtTime:at]; else [d present];
    atomic_store(&fg_turn_going, 0);
}
static dispatch_queue_t fg_hand_queue; // what is handed over after an answer of the display's (VICTORY_FRAMEGEN_HAND)
static void fg_turn_seen(u64 pair, double at, int hand)
{
    os_unfair_lock_lock(&fg_turn_lock);
    if (pair <= fg_seen_pair) { os_unfair_lock_unlock(&fg_turn_lock); return; }
    fg_seen_pair = pair;
    fg_seen_at = at;
    if (hand && at > 0.0 && pair == fg_made_pair) fg_lags[fg_lag_n++ % FG_LAGS] = fmax(fg_clock() - fg_made_when, 0.0);
    os_unfair_lock_unlock(&fg_turn_lock);
    if (hand) dispatch_async(fg_hand_queue, ^{ fg_turn_go(0); }); else fg_turn_go(0);
}
// Before another picture is handed over: the one that waits goes first. The next frame of the title's is here before
// the generated picture of this one is on the screen (at 18 frames a second 55 ms against 61), so this is not asked
// when that frame comes but when its picture has a drawable: the layer has three, and one is free again when the
// generated picture has replaced what was on the screen. Its handler runs under a millisecond later.
static void fg_turn_first(void)
{
    for (int i = 0; i < 100; i++) { // 25 ms at most
        os_unfair_lock_lock(&fg_turn_lock);
        const int waits = fg_turn.drawable != nil;
        os_unfair_lock_unlock(&fg_turn_lock);
        if (!waits) break;
        usleep(250);
    }
    fg_turn_go(1);
}
// The title's frame of `pair` was shown at `at`: how much later than half a frame after the generated one.
static void fg_turn_shown(u64 pair, double at, double half)
{
    os_unfair_lock_lock(&fg_turn_lock);
    if (!(at > 0.0) || pair <= fg_shown_pair || pair < fg_gone_pair) { os_unfair_lock_unlock(&fg_turn_lock); return; }
    fg_shown_pair = pair;
    if (half > 0.0 && pair == fg_seen_pair && pair == fg_timed_pair && fg_seen_at > 0.0) {
        double late = at - fg_seen_at - half;
        if (fabs(late) < 0.025) fg_lead = fmax(-0.0085, fmin(0.0085, fg_lead + 0.1 * late));
    }
    fg_due = at; // (one without a generated picture, `half` 0, too)
    os_unfair_lock_unlock(&fg_turn_lock);
}
// When a generated picture is due: `hold` after the title's frame before it, or 0 if that has passed (or is not known).
// A hold is at most two steps of a 60 Hz display; a time further away is a clock gone wrong. Under fg_turn_lock.
static double fg_made_due(double hold, double now)
{
    const double at = fg_due > 0.0 ? fg_due + hold - fg_lead : 0.0;
    return at <= now + 0.0005 || at > now + 0.1 ? 0.0 : at;
}
// How long past its time a generated picture is waited for: twice what the middle one of the last 15 took to be heard of, so
// that none is given up on that is only on its way to a display with longer steps (60 Hz; a ProMotion display in Low Power
// Mode). 14 ms at least, which is what it comes to at 120 Hz (the usual there is 6 ms), and 35 ms at most. Under fg_turn_lock.
static double fg_seen_wait(void)
{
    double v[FG_LAGS];
    if (fg_lag_n < FG_LAGS) return 0.014;
    memcpy(v, fg_lags, sizeof v);
    for (int i = 1; i < FG_LAGS; i++) for (int k = i; k > 0 && v[k] < v[k - 1]; k--) { const double t = v[k]; v[k] = v[k - 1]; v[k - 1] = t; }
    return fmin(fmax(2.0 * v[FG_LAGS / 2], 0.014), 0.035);
}
// The GPU has finished the generated picture of `pair`, which is to be shown `hold` after the title's frame before it (one that
// ended in an error is waited for as long). In how many seconds fg_made_late is to look for it.
static double fg_made_done(u64 pair, double hold)
{
    os_unfair_lock_lock(&fg_turn_lock);
    // Completion notifications can race with presentation or arrive after a newer pair.
    if (pair <= fg_made_pair || pair <= fg_gone_pair || pair <= fg_seen_pair) {
        os_unfair_lock_unlock(&fg_turn_lock);
        return 0.0;
    }
    const double now = fg_clock();
    fg_made_pair = pair; fg_made_hold = hold;
    fg_made_when = fmax(fg_made_due(hold, now), now);
    const double wait = fg_made_when - now + fg_seen_wait();
    os_unfair_lock_unlock(&fg_turn_lock);
    return wait;
}
// The wait for the generated picture of `pair` is over: if the display has not said that it showed it, its title's frame waits
// no longer. Handing that over is what brings the picture before it to the screen. But the picture is due later than was known
// when the GPU had finished it if the title's frame before it came to the screen late: then in how many seconds to look again.
static double fg_made_late(u64 pair)
{
    os_unfair_lock_lock(&fg_turn_lock);
    const int unseen = fg_seen_pair < pair && fg_gone_pair < pair && fg_late_pair < pair;
    double more = 0.0;
    if (unseen && pair == fg_made_pair && fg_made_hold >= 0.0) {
        const double now = fg_clock(), due = fg_due > 0.0 ? fg_due + fg_made_hold - fg_lead : 0.0;
        if (due > fg_made_when + 0.0005 && due < now + 0.1) { fg_made_when = due; more = due + fg_seen_wait() - now; }
        if (more < 0.0005) more = 0.0;
        fg_made_hold = -1.0; // Only one correction per pair, even if the display sends extra timestamps.
    }
    const int late = unseen && more == 0.0;
    if (late) { fg_late_pair = pair; atomic_fetch_add(&fg_n_unseen, 1); }
    os_unfair_lock_unlock(&fg_turn_lock);
    if (late) fg_turn_go(0);
    return more;
}
// FG_TURN_END
static double fg_clock(void) { return (double)now_ns() * 1e-9; }
static void fg_watch(u64 pair, double wait) // looks for the generated picture of `pair` in `wait` seconds
{
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(wait * 1e9)), fg_hand_queue, ^{
        const double more = fg_made_late(pair);
        if (more > 0.0) fg_watch(pair, more);
    });
}
static int fg_hand_now; // for the frame at work (the display thread's alone)
static int fg_hand(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_FRAMEGEN_HAND");
        on = v && !strcmp(v, "1") && fg_own_queue();
        if (on) {
            fg_hand_queue = dispatch_queue_create("victory hand over", dispatch_queue_attr_make_with_qos_class(DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INTERACTIVE, 0));
            fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_HAND=1: a title's frame waits 14 ms for a generated picture that is due, or twice the display's usual delay, up to 35 ms\n");
        }
    }
    return on && ab_for("hand");
}
// VICTORY_FRAMEGEN_PACE=even: the generated picture is held as with 0.80, the title's frame until the display's step
// nearest to the middle of the pair. The display takes a wait that ends within one of its steps as over when the step
// begins: of 21 to 23 ms it made 16.7 at 120 Hz, so the title's frame came 9 ms before the middle of a pair of 58 ms.
static double fg_even_hold(double dt, double hold)
{
    static int even = -1; static double step;
    if (even < 0) {
        const char *v = getenv("VICTORY_FRAMEGEN_PACE");
        even = v && (!strcmp(v, "even") || getenv("VICTORY_FRAMEGEN_PACE_AB"));
        CGDisplayModeRef mode = even ? CGDisplayCopyDisplayMode(CGMainDisplayID()) : NULL;
        double hz = mode ? CGDisplayModeGetRefreshRate(mode) : 0.0;
        if (mode) CGDisplayModeRelease(mode);
        step = 1.0 / (hz >= 30.0 && hz <= 480.0 ? hz : 60.0);
        if (even) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_PACE=even: the title's frame is held to the display's step nearest to the middle, steps of %.2f ms\n", step * 1e3);
    }
    if (!even || hold <= 0.0) return hold;
    double n = floor(fmin(dt * 0.5, 0.05) / step + 0.5);
    return fmax(n, 1.0) * step + 0.001;
}
// Adaptive MVFG threshold based on ZverDVD 5ff6e3aed5e19916f74fd5b8cf6e289f4aea9136.
// FG_LIMIT_BEGIN
static double fg_least(double hz, double cap)
{
    if (!(hz >= 24.0 && hz <= 480.0)) hz = 60.0;
    if (cap >= 24.0 && cap < hz) hz = cap;
    return 2.4 / hz;
}
static int fg_short(double dt, double least, int was)
{
    // A sustained recovery must clear the boundary by ten percent.
    return dt <= (was ? least * 1.1 : least);
}
// FG_LIMIT_END
// Called only by the submitter under submit_lock. Apple interpolation and
// the plain blend path keep their original thresholds.
static int fg_too_fast(double dt)
{
    static int brief;
    static double least;
    if (fg_mode() != 2) return dt <= 0.04;
    if (least == 0.0) {
        CGDisplayModeRef display = CGDisplayCopyDisplayMode(CGMainDisplayID());
        double hz = display ? CGDisplayModeGetRefreshRate(display) : 0.0;
        if (display) CGDisplayModeRelease(display);
        const char *v = getenv("VICTORY_FRAMEGEN_MAX");
        char *end = NULL;
        const double cap = v ? strtod(v, &end) : 0.0;
        least = fg_least(hz, end && !*end ? cap : 0.0);
        fprintf(stderr, "victory_metal: MVFG minimum frame time %.2f ms at reported %.2f Hz\n", least * 1e3, hz);
    }
    brief = fg_short(dt, least, brief);
    return brief;
}
// VICTORY_FRAMEGEN=mvfg. The generator is vodka-macos's (mathiash98/vodka-macos e64c6ae, GPL-3.0-or-later,
// crates/larp-gpu/src/mvfg.hlsl and mvfg.rs; there "adapted from larp-macos c97f36cc", a port of the frame generator
// written for the PS5 version of the same title, ps5-mvfg fork, native/m3b3/mvfg.comp): its passes 9, 2, 3, 7 and 6/8
// in the Metal shading language, the rules and their numbers as they are there. The newer frame's (B's) motion is
// dilated by the nearest depth (mvfg_prep); B's texels are carried to the time being generated and the nearest wins a
// place (mvfg_keys, mvfg_scatter); the gaps take their motion from a pyramid kept in one 64x64 tile's threadgroup
// memory (mvfg_tiled); and each pixel is taken from the older frame (A) and B where both see it, from the one that
// does where one does, and from the same place in both where the motion does not describe what is shown
// (mvfg_resolve; mvfg_resolve_sdr is the same with the flags fixed at "inverted depth", and at the HUD's own plane with
// VICTORY_FRAMEGEN_PLANE=1). The passes mvfg_camera, mvfg_keys_a, mvfg_scatter_a and mvfg_light are ours. Motion vectors are in
// render pixels after the title's scale and point from B to A; depth is kept as 1 at the near plane, 0 at the far one.
// One rule is ours: where the title drew nothing (the bars of a cutscene) its motion vectors hold -10000 in both, and
// a vector of 5000 pixels or more is taken as none.
//
// A frame's depth and motion vectors are copied where its upscaling command stands (K_UPSCALE: fg_pdepth, fg_pmotion;
// the title may write them again before it presents) and go with the frame into its slot of the ring at the present.
// All of it is touched under submit_lock alone. VICTORY_FRAMEGEN_OFF=<names, comma separated> turns single rules off
// for comparing (nogap, noedge, noshade, nocore, noboth, nofringe; mvflip: the vectors point the other way), and
// nogen takes the copies and generates nothing.
struct fg_k { uint32_t rsz[2], rsz_a[2], osz[2]; float vscale[2], vscale_a[2], t; uint32_t level, flags; float nearp, farp; uint32_t pad; };
struct fg_inputs { int valid, reset; uint32_t rsz[2], inverted; float vscale[2], planes[2], jitter[2], fov; };
static id<MTLTexture> fg_depth[FG_SLOTS], fg_motion[FG_SLOTS], fg_gen[FG_SLOTS], fg_pdepth, fg_pmotion, fg_dil, fg_lvl;
static id<MTLBuffer> fg_pbuf, fg_keys;
static struct fg_inputs fg_in[FG_SLOTS], fg_pin;
static int fg_latest_gen;
static u64 fg_context = ~0ull;
static _Atomic u64 fg_n_real, fg_n_gen, fg_n_reset, fg_n_noin, fg_n_fast, fg_n_wait, fg_n_skipped, fg_gpu_ns, fg_gpu_n;

// R4: among candidates with equal depth and motion keys, take the closest
// projected source, then its row-major index. No racing texture stores.
// Keep the second word separate from the first key until the next dispatch.
static int fg_stable(void) {
    const char *s = getenv("VICTORY_FRAMEGEN_STABLE");
    return s && strcmp(s, "1") == 0;
}
// VICTORY_FRAMEGEN_FILL=1 (R7): a pixel seen in neither frame where its motion points (the gap a fast near object
// leaves) took the mean of both samples, which are then mostly that object: dark streaks and second trunks beside
// trees and poles, in every other picture shown. It now takes the motion of the nearest background around the gap
// whose own depth is what that frame holds there; with none, the farther of the two samples, never their mean.
static int fg_fill(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_FILL");
    return s && strcmp(s, "1") == 0;
}
// VICTORY_FRAMEGEN_RIM=1 (off by default; with VICTORY_FRAMEGEN_FILL=1): a shadow fixed to the camera at the bottom edge
// of the picture is no longer carried along by the ground's motion where one of the two samples lies below the edge.
static int fg_rim(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_RIM");
    return s && strcmp(s, "1") == 0;
}
// VICTORY_FRAMEGEN_EDGES=1 (off by default; with VICTORY_FRAMEGEN_FILL=1): parts of a generated frame uncovered by a fast near
// object no longer show a checkerboard of two surfaces, and the rules for still parts blend in over a band.
static int fg_edges(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_EDGES");
    return s && strcmp(s, "1") == 0;
}
// VICTORY_FRAMEGEN_CAMERA=1 (off by default; with _STABLE=1 and _FILL=1): the camera's own step between two frames, found
// from their motion and depth (mvfg_camera). What stands still in the world is then carried over the picture in the bend
// a turn gives it, not in a straight line, and what the older frame alone shows of it goes to its own place, where the
// search along the motion found something else: garbage at the picture's edge and in uncovered strips while turning.
static int fg_camera(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_CAMERA");
    return s && strcmp(s, "1") == 0 && fg_fill() && fg_stable();
}
// VICTORY_FRAMEGEN_PLANE=1 (off by default): where the title gave its HUD as a plane of its own with both frames, no text
// stands still in them, and the rules for parts that stand still are left to the shadow of the camera's own car. In a
// turn they fired wherever two parts of the scenery happened to be alike: patches of noise, dark chips.
static int fg_plane(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_PLANE");
    return s && strcmp(s, "1") == 0;
}
#define FG_PLANE_BIT 512u // F_PLANE
#define FG_RESET_A_BIT 1024u // F_RESET_A
// VICTORY_FRAMEGEN_LIGHT=1 (off by default; with VICTORY_FRAMEGEN_CAMERA=1 and _PLANE=1): the shadow of the camera's own car, and the car
// itself, are no longer torn over the road that runs under them (mvfg_light). A point of the road took its picture from
// where that point stood in either frame, and so the light of another place; and it was compared with the car at its
// depth in the newer frame, not at its depth between the two, so that the road was drawn over the bumper.
static int fg_light(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_LIGHT");
    return s && strcmp(s, "1") == 0 && fg_camera() && fg_plane();
}
// VICTORY_FRAMEGEN_ROAD=1 (off by default; with VICTORY_FRAMEGEN_LIGHT=1): the road the camera's own car hides is remembered. A strip behind the
// bumper and beside the wheels is shown by neither of the two frames; it was filled with a mix of both at the same place of the
// screen, a patch with hard edges around the car in every generated picture at speed. That road was seen some ten metres
// before, ahead of the car: mvfg_memory keeps the bare road of every frame in cells that stand still in the world, some six
// metres to either side and sixty ahead (mvfg_ground: the road's plane, how it rises ahead, and where the camera's step has moved those cells to), and the light
// that stands still on the screen, the car's shadow above all, is kept apart from it (mvfg_lit, mvfg_tones, mvfg_calm). mvfg_road makes those
// pixels first, the passes after it leave them out. mvfg_slope: how the same ground gets lighter or darker over the picture, so that no
// line is left where one of the two frames ends. Starts anew at a cut, a reset, a frame that nothing was generated to and
// below a slow roll. Until the car has driven past the road it hid then (34 metres; turns take away from them), and where
// nothing of the road is known, the place behind the car shows the newer frame's own picture of it: its shadow stays whole.
// So does the strip behind the bumper while the shadow of a bridge or a gantry runs across it, with that shadow taken from the
// road to the left and right of the car (beside, strip_at).
// mvfg_road makes the open road, where both frames show the ground and its light is known; what takes longer (beside and behind the
// car, and where its shadow lies) is left to mvfg_long: one pass with both had so much in hand that every pixel of the road paid for it.
// HALO_FG: what runs past the camera is blurred beyond its own edge; of two samples of what lies behind it the one that blur does
// not touch counts (halo_out, in mvfg_scatter_a). No thin pale line stays beside a sign or a pole.
static _Atomic int fg_road_refused; // its passes did not build: the generator goes on without them
static int fg_road(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_ROAD");
    return s && strcmp(s, "1") == 0 && fg_light() && !atomic_load(&fg_road_refused);
}
// VICTORY_FRAMEGEN_UNCOVER=1 enables the correction only with the R7 road passes.
static int fg_uncover(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_UNCOVER");
    return s && strcmp(s, "1") == 0 && fg_road();
}
// Share the maximum of neighboring projections on complete 32-lane groups.
// Partial groups and older shading language versions use the individual writes.
static int fg_coalesce(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_COALESCE");
    return s && strcmp(s, "1") == 0 && fg_road();
}
// VICTORY_FRAMEGEN_TRACK=1 enables the correction only with the R7 road passes.
static int fg_track(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_TRACK");
    return s && strcmp(s, "1") == 0 && fg_road();
}
// VICTORY_FRAMEGEN_DETAIL=1 (off by default; with VICTORY_FRAMEGEN_ROAD=1): a generated frame gets back the fine detail that sampling two
// pictures between their pixels takes from it, within the colours around each pixel. Every other picture shown was softer than its neighbours.
static int fg_detail(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_DETAIL");
    return s && strcmp(s, "1") == 0 && fg_road();
}
// VICTORY_FRAMEGEN_SHADE=1 (off by default; with VICTORY_FRAMEGEN_ROAD=1): road in the spotted shade of trees keeps its spots as the title
// drew them. They were taken for a change of the car's own shadow and left marbled patches behind the car in every generated frame.
static int fg_shade(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_SHADE");
    return s && strcmp(s, "1") == 0 && fg_road();
}
// VICTORY_FRAMEGEN_LAMP=1 (off by default; with VICTORY_FRAMEGEN_ROAD=1): light that stands still on the screen, a pool of it the
// camera's own car drives in at night, stays where it is. Road that came out of the dark into it was drawn as dark as it was
// remembered, a black strip behind and beside the car in every generated frame (lamp_at).
static int fg_lamp(void)
{
    const char *s = getenv("VICTORY_FRAMEGEN_LAMP");
    return s && strcmp(s, "1") == 0 && fg_road();
}
#define FG_ROAD_BYTES (4u * (1024u + 768u * 480u + 240u * 81u * 7u)) // MVFG_SOURCE: MEM_HEAD, the road, LIT, LIE, RAW, NEAR
static id<MTLBuffer> fg_road_mem[2]; // of the pair before and of this one, in turn
static int fg_road_now, fg_road_slot = -1; // the one written last; the slot of the frame it is of (-1: none)
// With VICTORY_FRAMEGEN_FILL=1, a cut the title does not mark as one (its camera jumping behind a pillar): too few of the newer frame's
// points are in the older one where their motion says, so the frame shown between is the newer one, not a mix of
// two views. FG_CUT_PCT: the share of points (of all, every 8th each way) whose depth must agree.
// VICTORY_FRAMEGEN_CUT_LOG=1 names every cut, =2 every generated frame: points, in the older frame, depth agrees, colour too.
// The most aggressive two-frame pan control still agrees at 33.26%.
// Reserve the substitution for larger depth discontinuities.
#define FG_CUT_PCT 30
static _Atomic u64 fg_n_cut;
static u64 fg_frame;
static int fg_cut_log(void) { static int n = -1; if (n < 0) { const char *v = getenv("VICTORY_FRAMEGEN_CUT_LOG"); n = v ? atoi(v) : 0; } return n; }
static const char *MVFG_SOURCE =
    "// SIDE mvfg_steps+mvfg_prep|mvfg_keys+mvfg_cut+mvfg_edges|mvfg_ground+mvfg_scatter+mvfg_keys_a|mvfg_tiled+mvfg_slope+mvfg_scatter_a|mvfg_slope_fill|mvfg_lit+mvfg_resolve_sdr@0-30+mvfg_resolve@0-30|mvfg_tones+mvfg_resolve_sdr@30-37+mvfg_resolve@30-37|mvfg_calm|mvfg_memory|mvfg_road|mvfg_long|mvfg_light_sdr+mvfg_light|mvfg_resolve_sdr@67-68+mvfg_resolve@67-68\n"
    "#include <metal_stdlib>\n"
    "#ifndef SLOPE_FG\n"
    "#define SLOPE_FG 0\n"
    "#endif\n"
    "#ifndef ROAD_FG\n"
    "#define ROAD_FG 0\n"
    "#endif\n"
    "#ifndef ROAD_ROOM\n"
    "#define ROAD_ROOM 0.05f\n"
    "#endif\n"
    "#ifndef ROAD_BACK\n"
    "#define ROAD_BACK 0.4f\n"
    "#endif\n"
    "#ifndef ROAD_FAINT\n"
    "#define ROAD_FAINT 0.07f\n"
    "#endif\n"
    "#ifndef LEFT_FG\n"
    "#define LEFT_FG 0\n"
    "#endif\n"
    "// The blurred edges of what runs past the camera. 1: of two samples the one such an edge does not touch; 2: and its edge\n"
    "// beside the thing at the time made.\n"
    "#ifndef SHADE_FG\n"
    "#define SHADE_FG 0\n"
    "#endif\n"
    "#ifndef LAMP_FG\n"
    "#define LAMP_FG 0\n"
    "#endif\n"
    "#ifndef UNCOVER_FG\n"
    "#define UNCOVER_FG ROAD_FG\n"
    "#endif\n"
    "#ifndef TRACK_FG\n"
    "#define TRACK_FG ROAD_FG\n"
    "#endif\n"
    "#ifndef DETAIL_FG\n"
    "#define DETAIL_FG 0\n"
    "#endif\n"
    "#ifndef HALO_FG\n"
    "#define HALO_FG 0\n"
    "#endif\n"
    "#ifndef FILL_FG\n"
    "#define FILL_FG 1\n"
    "#endif\n"
    "#ifndef CAMERA_FG\n"
    "#define CAMERA_FG 0\n"
    "#endif\n"
    "#ifndef PLANE_FG\n"
    "#define PLANE_FG 0\n"
    "#endif\n"
    "#ifndef LIGHT_FG\n"
    "#define LIGHT_FG 0\n"
    "#endif\n"
    "#ifndef CUT_LOG_FG\n"
    "#define CUT_LOG_FG 1\n"
    "#endif\n"
    "#ifndef CUT_PCT\n"
    "#define CUT_PCT 0\n"
    "#endif\n"
    "using namespace metal;\n"
    "struct K {\n"
    "    uint2 rsz;\n"
    "    uint2 rszA;\n"
    "    uint2 osz;\n"
    "    float2 vscale;\n"
    "    float2 vscaleA;\n"
    "    float t;\n"
    "    uint level;\n"
    "    uint flags;\n"
    "    float nearp;\n"
    "    float farp;\n"
    "    uint pad0;\n"
    "};\n"
    "#define F_DEPTH_INVERTED 1u\n"
    "#define F_HDR 2u\n"
    "#define F_NOGAP 8u\n"
    "#define F_NOEDGE 16u\n"
    "#define F_NOSHADE 32u\n"
    "#define F_NOCORE 64u\n"
    "#define F_NOBOTH 128u\n"
    "#define F_MVFLIP 256u\n"
    "#define F_PLANE 512u\n"
    "#define F_RESET_A 1024u\n"
    "#define F_NOFRINGE 0x80000000u\n"
    "typedef texture2d<float> T;\n"
    "constexpr sampler linearClamp(filter::linear, mip_filter::none, address::clamp_to_edge);\n"
    "constexpr sampler nearClamp(filter::nearest, mip_filter::none, address::clamp_to_edge);\n"
    "static inline float4 rz_of4(const K k, float4 d) { return (k.flags & F_DEPTH_INVERTED) != 0u ? d : 1.0f - d; }\n"
    "static inline float rz_of(const K k, float d) { return (k.flags & F_DEPTH_INVERTED) != 0u ? d : 1.0f - d; }\n"
    "static inline float meters(const K k, float rz)\n"
    "{\n"
    "    const float n = min(k.nearp, k.farp), f = max(k.nearp, k.farp);\n"
    "    const float far_inf = n / max(rz, 1e-9f);\n"
    "    const float finite = n * f / (n + max(rz, 0.0f) * (f - n));\n"
    "    return rz <= 0.0f ? 1e5f : ((f > 1e6f || f <= n) ? far_inf : finite);\n"
    "}\n"
    "static inline float rzT(const K k, T depth, int2 q, uint2 size)\n"
    "{\n"
    "    return rz_of(k, depth.read(uint2(clamp(q, int2(0, 0), int2(size) - 1))).x);\n"
    "}\n"
    "static inline float2 mT(const K k, T mv, int2 q, uint2 size, float2 s, thread bool &valid)\n"
    "{\n"
    "    const float2 raw = mv.read(uint2(clamp(q, int2(0, 0), int2(size) - 1))).xy;\n"
    "#if STABLE_FG\n"
    "    valid = all((as_type<uint2>(raw) & 0x7fffffffu) < as_type<uint>(5000.0f));\n"
    "#else\n"
    "    valid = all(abs(raw) < float2(5000.0f));\n"
    "#endif\n"
    "    const float2 m = valid ? raw * s : float2(0.0f);\n"
    "    return (k.flags & F_MVFLIP) != 0u ? -m : m;\n"
    "}\n"
    "static inline float2 mT(const K k, T mv, int2 q, uint2 size, float2 s)\n"
    "{\n"
    "    bool valid;\n"
    "    return mT(k, mv, q, size, s, valid);\n"
    "}\n"
    "#define rzB(q) rzT(k, depthB, (q), k.rsz)\n"
    "#define rzA(q) rzT(k, depthA, (q), k.rszA)\n"
    "#define mB(q) mT(k, mvB, (q), k.rsz, k.vscale)\n"
    "// On the first pair after a reset, A is a usable picture. Its motion points\n"
    "// into the previous scene. B still measures the step into A.\n"
    "static inline float2 older_motion(const K k, T mvA, int2 q, thread bool &valid)\n"
    "{\n"
    "    if ((k.flags & F_RESET_A) != 0u) { valid = false; return float2(0.0f); }\n"
    "    return mT(k, mvA, q, k.rszA, k.vscaleA, valid);\n"
    "}\n"
    "static inline float2 older_motion(const K k, T mvA, int2 q)\n"
    "{\n"
    "    bool valid;\n"
    "    return older_motion(k, mvA, q, valid);\n"
    "}\n"
    "#define mA(q) older_motion(k, mvA, (q))\n"
    "#define CUT_AT(k) ((STABLE_FG ? 2u : 1u) * (k).rsz.x * (k).rsz.y)\n"
    "#if CAMERA_FG\n"
    "// What stands still in the world moves by the camera's step alone, and one 3x4 matrix gives it for every\n"
    "// depth: (x, y, 1, 1/z) of a frame to (x, y, 1) z'/z of the other, x and y in half widths from the middle.\n"
    "#define KEYS_A(k) (CUT_AT(k) + 4u)\n"
    "#define CAM_AT(k) (KEYS_A(k) + 2u * (k).rsz.x * (k).rsz.y)\n"
    "#define CAM_B_A 0u\n"
    "#define CAM_A_B 12u\n"
    "#define CAM_A_BEFORE 24u\n"
    "#define CAM_GOOD 36u // 2 where the step from B to A is known\n"
    "#define CAM_BOTH 38u // 1 where the one from A to the frame before is\n"
    "#define CAMERA_OF(k, keys) ((keys)[CAM_AT(k) + CAM_GOOD] | ((keys)[CAM_AT(k) + CAM_GOOD] >> 1 & (keys)[CAM_AT(k) + CAM_BOTH])) // 0, 2, or 3: both\n"
    "#define CAM_TURN 37u\n"
    "#define CAM_B_HALF 40u\n"
    "#define CAM_A_HALF 52u\n"
    "// Eight words for each 8 x 8 texels of the render size, behind all else (see SLOPE_AT, MADE_AT): 0, 1: whether anything there in B\n"
    "// has something a quarter farther away right beside it (a word for each half of the tile); 2: the same for A, for the tile as a\n"
    "// whole; 4, 5: whether A carried a point into a gap.\n"
    "#define TILES_AT(k) (CAM_AT(k) + 64u + 8u * 32u * 18u + ((k).osz.x * ((k).osz.y - (k).osz.y / 2u) + 3u) / 4u)\n"
    "#define TILE_OF(k, o) (TILES_AT(k) + 8u * (uint((o).y) / 8u * (((k).rsz.x + 7u) / 8u) + uint((o).x) / 8u))\n"
    "struct Cam { float4 x, y, w; };\n"
    "static inline float2 to_unit(float2 p, float2 size) { return (p - 0.5f * size) / (0.5f * size.x); }\n"
    "static inline float2 to_pixel(float2 u, float2 size) { return u * (0.5f * size.x) + 0.5f * size; }\n"
    "static inline float3 carried(Cam c, float4 q) { return float3(dot(c.x, q), dot(c.y, q), dot(c.w, q)); }\n"
    "static inline Cam cam_of(const K k, const device uint *keys, uint which)\n"
    "{\n"
    "    const device packed_uint4 *w = (const device packed_uint4 *)(keys + CAM_AT(k) + which);\n"
    "    return Cam{ as_type<float4>(uint4(w[0])), as_type<float4>(uint4(w[1])), as_type<float4>(uint4(w[2])) };\n"
    "}\n"
    "static inline void cam_to(const K k, device uint *keys, uint which, Cam c)\n"
    "{\n"
    "    device packed_uint4 *w = (device packed_uint4 *)(keys + CAM_AT(k) + which);\n"
    "    w[0] = as_type<uint4>(c.x); w[1] = as_type<uint4>(c.y); w[2] = as_type<uint4>(c.w);\n"
    "}\n"
    "// A turn or a step forward carries what stands still over the picture in a bend. How far from the middle of the\n"
    "// straight line it is at half time: at: its place in B, v: its motion from B to A. What moves by itself takes\n"
    "// part as far as it moves with the picture; the camera's own car does not.\n"
    "static inline float2 bend(const K k, const device uint *keys, float2 at, float rz, float2 v, thread float &then)\n"
    "{\n"
    "    then = rz;\n"
    "    if ((keys[CAM_AT(k) + CAM_GOOD] & 2u) == 0u)\n"
    "        return float2(0.0f);\n"
    "    const float2 s = float2(k.rsz);\n"
    "    const float4 q = float4(to_unit(at, s), 1.0f, 1.0f / meters(k, rz));\n"
    "    const float3 a = carried(cam_of(k, keys, CAM_B_A), q), h = carried(cam_of(k, keys, CAM_B_HALF), q);\n"
    "    if (a.z < 0.1f || h.z < 0.1f)\n"
    "        return float2(0.0f);\n"
    "    const float2 pa = to_pixel(a.xy / a.z, s), step = pa - at;\n"
    "    const float with = saturate(1.5f - 2.0f * length(v - step) / max(length(step), 1.0f));\n"
    "    // (Its depth at the time made: what stands still in the world was farther away than it is in B, or nearer. Beside\n"
    "    // the camera's own car that decides which of the two is in front.)\n"
    "    then = rz / mix(1.0f, h.z, with);\n"
    "    return (to_pixel(h.xy / h.z, s) - 0.5f * (at + pa)) * (with * 4.0f * k.t * (1.0f - k.t));\n"
    "}\n"
    "static inline float2 bend(const K k, const device uint *keys, float2 at, float rz, float2 v) { float then; return bend(k, keys, at, rz, v, then); }\n"
    "// Where a texel of A stands at the time made, if it stands still in the world: what it moved into A is what the\n"
    "// camera's step into A gives its place and depth. v: its motion as B's points have it (from B to A), and B's\n"
    "// depth; off: its bend.\n"
    "static inline bool still_in_a(const K k, const device uint *keys, T depthA, T mvA, int2 o, thread float4 &v, thread float2 &pos, thread float2 &off, thread float &then, thread bool &left)\n"
    "{\n"
    "    const float2 sA = float2(k.rszA), sB = float2(k.rsz), at = float2(o) + 0.5f;\n"
    "    // Zero is a valid measurement. Missing motion cannot confirm a stationary world point.\n"
    "    bool measured;\n"
    "    const float2 own = older_motion(k, mvA, o, measured);\n"
    "    const float rz = rzA(o);\n"
    "    const float4 q = float4(to_unit(at, sA), 1.0f, 1.0f / meters(k, rz));\n"
    "    const float3 before = carried(cam_of(k, keys, CAM_A_BEFORE), q), now = carried(cam_of(k, keys, CAM_A_B), q), half_ = carried(cam_of(k, keys, CAM_A_HALF), q);\n"
    "    left = false;\n"
    "    if (!measured || before.z <= 0.0f || half_.z < 0.1f || (now.z < 0.1f && !LEFT_FG))\n"
    "        return false;\n"
    "    if (length(to_pixel(before.xy / before.z, sA) - at - own) > max(3.0f, 0.04f * length(own)))\n"
    "        return false;\n"
    "    then = max(rz, 0.0f) / half_.z;\n"
    "    const float2 pa = at * sB / sA;\n"
    "#if LEFT_FG\n"
    "    if (now.z < 0.1f) { // (the camera has passed it: only where it stood half way counts)\n"
    "        const float2 there = to_pixel(half_.xy / half_.z, sB);\n"
    "        v = float4((pa - there) / k.t, then, 1.0f);\n"
    "        off = float2(0.0f);\n"
    "        pos = there - 0.5f;\n"
    "        left = true;\n"
    "        return true;\n"
    "    }\n"
    "#endif\n"
    "    const float2 pb = to_pixel(now.xy / now.z, sB);\n"
    "    v = float4(pa - pb, max(rz, 0.0f) / now.z, 1.0f);\n"
    "    off = (to_pixel(half_.xy / half_.z, sB) - 0.5f * (pa + pb)) * (4.0f * k.t * (1.0f - k.t));\n"
    "    pos = pb + (1.0f - k.t) * v.xy + off - 0.5f;\n"
    "    left = any(pb < 0.0f) || any(pb >= sB);\n"
    "    return true;\n"
    "}\n"
    "static inline bool still_in_a(const K k, const device uint *keys, T depthA, T mvA, int2 o, thread float4 &v, thread float2 &pos, thread float2 &off)\n"
    "{\n"
    "    float then; bool left;\n"
    "    return still_in_a(k, keys, depthA, mvA, o, v, pos, off, then, left);\n"
    "}\n"
    "#endif\n"
    "kernel void mvfg_prep(uint3 id [[thread_position_in_grid]], uint lane [[thread_index_in_threadgroup]], uint gang [[simdgroup_index_in_threadgroup]],\n"
    "                      constant K &kc [[buffer(0)]], device uint *keys [[buffer(1)]],\n"
    "                      T depthB [[texture(2)]], T mvB [[texture(3)]],\n"
    "                      texture2d<float, access::write> dil [[texture(6)]],\n"
    "                      texture2d<float, access::write> lvl0 [[texture(7)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    threadgroup float depths[12 * 12];\n"
    "    const int2 o = int2(id.xy);\n"
    "    const int2 origin = (o & ~7) - 2;\n"
    "    if (lane < 36u) {\n"
    "        const int2 c = int2(lane % 6u, lane / 6u) * 2;\n"
    "        const float4 g = depthB.gather(nearClamp, (float2(origin + c) + 1.0f) / float2(k.rsz));\n"
    "        const int i = c.y * 12 + c.x;\n"
    "        depths[i] = rz_of(k, g.w); depths[i + 1] = rz_of(k, g.z); depths[i + 12] = rz_of(k, g.x); depths[i + 13] = rz_of(k, g.y);\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "#define prepDepth(q) depths[((q) - origin).y * 12 + ((q) - origin).x]\n"
    "    if (o.x >= int(k.rsz.x) || o.y >= int(k.rsz.y))\n"
    "        return;\n"
    "    keys[uint(o.y) * k.rsz.x + uint(o.x)] = 0u;\n"
    "#if STABLE_FG\n"
    "    keys[k.rsz.x * k.rsz.y + uint(o.y) * k.rsz.x + uint(o.x)] = 0u;\n"
    "#endif\n"
    "#if CAMERA_FG\n"
    "    keys[KEYS_A(k) + uint(o.y) * k.rsz.x + uint(o.x)] = 0u;\n"
    "    keys[KEYS_A(k) + k.rsz.x * k.rsz.y + uint(o.y) * k.rsz.x + uint(o.x)] = 0u;\n"
    "#endif\n"
    "#if FILL_FG\n"
    "    if (all(o == int2(0)))\n"
    "        for (uint n = 0; n < 4; ++n)\n"
    "            keys[CUT_AT(k) + n] = 0u;\n"
    "#endif\n"
    "#if !STABLE_FG\n"
    "    lvl0.write(float4(0.0f), uint2(o));\n"
    "#endif\n"
    "    float bd = -1.0f;\n"
    "    int2 nearest = o;\n"
    "    for (int dy = -1; dy <= 1; ++dy)\n"
    "        for (int dx = -1; dx <= 1; ++dx) {\n"
    "            const int2 q = o + int2(dx, dy);\n"
    "            const float d = prepDepth(q);\n"
    "            if (d > bd) {\n"
    "                bd = d;\n"
    "                nearest = q;\n"
    "            }\n"
    "        }\n"
    "    // An equal-depth joint keeps its own motion, including a true zero. If the title\n"
    "    // supplied a sentinel here, retain the nearest neighbor as the fallback.\n"
    "    float2 bm = float2(0.0f);\n"
    "    bool measured = false;\n"
    "    if (bd > -1.0f) {\n"
    "        const bool own = bd > 0.0f && prepDepth(o) == bd;\n"
    "        bm = mT(k, mvB, own ? o : nearest, k.rsz, k.vscale, measured);\n"
    "        if (own && !measured && any(nearest != o)) bm = mT(k, mvB, nearest, k.rsz, k.vscale, measured);\n"
    "    }\n"
    "    bool edge = false;\n"
    "    if (bd > 0.0f && (k.flags & F_NOEDGE) == 0u) {\n"
    "        const int2 DIRS[8] = { int2(1, 0), int2(1, 1), int2(0, 1), int2(-1, 1), int2(-1, 0), int2(-1, -1), int2(0, -1), int2(1, -1) };\n"
    "        float fd = 1e30f;\n"
    "        int2 farthest = o;\n"
    "        for (int i = 0; i < 16; ++i) {\n"
    "            const int2 q = o + DIRS[i & 7] * (1 + (i >> 3));\n"
    "            const float d = max(prepDepth(q), 0.0f);\n"
    "            if (d < fd) {\n"
    "                fd = d;\n"
    "                farthest = q;\n"
    "            }\n"
    "        }\n"
    "        const float zn = meters(k, bd), zf = meters(k, fd);\n"
    "        edge = zf > (meters(k, prepDepth(o)) + 0.1f) * 1.24f;\n"
    "        if (zf > zn * 1.2f + 0.1f) {\n"
    "            const float2 fm = mB(farthest);\n"
    "            float best = -1.0f;\n"
    "            for (int j = 0; j < 17; ++j) {\n"
    "                const int2 q = o + (j == 0 ? int2(0, 0) : DIRS[(j - 1) & 7] * (1 + ((j - 1) >> 3)));\n"
    "                const float localDepth = prepDepth(q);\n"
    "                if (localDepth > bd * 0.9f) {\n"
    "                    bool valid;\n"
    "                    const float2 candidate = mT(k, mvB, q, k.rsz, k.vscale, valid);\n"
    "                    if (!valid) continue;\n"
    "                    const float e = length(candidate - fm);\n"
    "                    if (e > best) {\n"
    "                        best = e;\n"
    "                        bm = candidate;\n"
    "                        // Keep distinct motion on the front surface. When a nearer limb crosses\n"
    "                        // this point, still search for its motion to match the dilated depth.\n"
    "                        // A valid zero is distinct when the camera follows a subject over a moving backdrop.\n"
    "                        if (j == 0 && edge && localDepth > bd * 0.97f && zn < 12.0f && e > 3.0f)\n"
    "                            break;\n"
    "                    }\n"
    "                }\n"
    "            }\n"
    "        }\n"
    "#if STABLE_FG\n"
    "        // Two missing samples on one smooth surface would win the scatter as a\n"
    "        // stationary point. Bridge a short break only between agreeing measurements.\n"
    "        else if (!measured && fd > 0.97f * bd && prepDepth(o) == bd) {\n"
    "            bool paired = false;\n"
    "            for (int axis = 0; axis < 2; ++axis) {\n"
    "                const int2 d = axis == 0 ? int2(2, 0) : int2(0, 2);\n"
    "                if (any(o - d < 0) || any(o + d >= int2(k.rsz))) continue;\n"
    "                if (max(prepDepth(o - d), prepDepth(o + d)) > 1.03f * bd) continue;\n"
    "                bool a, b;\n"
    "                const float2 p = mT(k, mvB, o - d, k.rsz, k.vscale, a);\n"
    "                const float2 q = mT(k, mvB, o + d, k.rsz, k.vscale, b);\n"
    "                if (!a || !b) continue;\n"
    "                const float2 mid = 0.5f * (p + q);\n"
    "                if (dot(p - q, p - q) >= 1.0f || any(abs(mid) >= float2(k.rsz)) ||\n"
    "                    (paired && dot(mid - bm, mid - bm) >= 1.0f)) {\n"
    "                    bm = float2(0.0f);\n"
    "                    break;\n"
    "                }\n"
    "                bm = mid;\n"
    "                paired = true;\n"
    "            }\n"
    "        }\n"
    "#endif\n"
    "    }\n"
    "    dil.write(float4(bm, max(bd, 0.0f), 1.0f), uint2(o));\n"
    "#if CAMERA_FG\n"
    "    const bool any_ = simd_any(edge);\n"
    "    if (simd_is_first())\n"
    "        keys[TILE_OF(k, o) + (gang & 1u)] = any_ ? 1u : 0u;\n"
    "#endif\n"
    "#undef prepDepth\n"
    "}\n"
    "#if FILL_FG\n"
    "kernel void mvfg_cut(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], device atomic_uint *keys [[buffer(1)]],\n"
    "                     T frameA [[texture(0)]], T frameB [[texture(1)]], T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    const int2 p = int2(id.xy) * 8 + 4;\n"
    "    if (p.x >= int(k.rsz.x) || p.y >= int(k.rsz.y))\n"
    "        return;\n"
    "    device atomic_uint *n = keys + CUT_AT(k);\n"
    "    atomic_fetch_add_explicit(n, 1u, memory_order_relaxed);\n"
    "    // Missing motion cannot confirm a depth match at the same screen position.\n"
    "    bool measured;\n"
    "    const float2 q = float2(p) + 0.5f + mT(k, mvB, p, k.rsz, k.vscale, measured), lim = float2(k.rsz);\n"
    "    if (!measured || !(all(q >= float2(0.0f)) && all(q < lim)))\n"
    "        return;\n"
    "#if CUT_LOG_FG\n"
    "    atomic_fetch_add_explicit(n + 1, 1u, memory_order_relaxed);\n"
    "#endif\n"
    "    const float da = rzA(int2(q / lim * float2(k.rszA))), db = rzB(p);\n"
    "    // Reserve the top bit of the colour count for evidence of geometry\n"
    "    // or movement. A blank menu plane has neither. One vote per wave.\n"
    "    const float2 move = q - (float2(p) + 0.5f);\n"
    "    const bool scene = da != 0.0f || db != 0.0f || any(move != 0.0f);\n"
    "    if (simd_any(scene) && simd_is_first())\n"
    "        atomic_fetch_or_explicit(n + 3, 0x80000000u, memory_order_relaxed);\n"
    "    const float za = meters(k, da), zb = meters(k, db);\n"
    "    if (max(za, zb) > min(za, zb) * 1.25f + 0.5f)\n"
    "        return;\n"
    "    atomic_fetch_add_explicit(n + 2, 1u, memory_order_relaxed);\n"
    "#if CUT_LOG_FG\n"
    "    const float3 d = abs(frameA.sample(linearClamp, q / lim, level(0.0f)).rgb - frameB.sample(linearClamp, (float2(p) + 0.5f) / lim, level(0.0f)).rgb);\n"
    "    if (max(d.r, max(d.g, d.b)) < 0.15f)\n"
    "        atomic_fetch_add_explicit(n + 3, 1u, memory_order_relaxed);\n"
    "#endif\n"
    "}\n"
    "#endif\n"
    "// HALO_FG=1 uses only bits 28..31 for flags. Borrow two free bits to subdivide each\n"
    "// depth bucket before comparing speed. Keep the old bucket scale for carry_a and halo_out.\n"
    "#if HALO_FG == 1 && STABLE_FG\n"
    "#define KEY_EXTRA 2u\n"
    "#else\n"
    "#define KEY_EXTRA 0u\n"
    "#endif\n"
    "#define KEY_DEPTH(w) ((w) >> (8u + KEY_EXTRA))\n"
    "#if HALO_FG\n"
    "#define KEY_OF(w) ((w) & ((1u << (16u + KEY_EXTRA)) - 1u))\n"
    "#else\n"
    "#define KEY_OF(w) (w)\n"
    "#endif\n"
    "static inline uint scatter_key(float4 v)\n"
    "{\n"
    "    uint key = 1u;\n"
    "    if (v.z > 0.0f) {\n"
    "#if KEY_EXTRA\n"
    "        const uint q = uint(max(floor((log2(v.z) + 40.0f) * (3.8018f * float(1u << KEY_EXTRA))), 0.0f));\n"
    "        // Preserve both reserved keys without letting zero speed carry into the next depth bucket.\n"
    "        key = max(2u, (q << 8) | uint(255 - min(int(length(v.xy)), 255)));\n"
    "#else\n"
    "        const int q = max(int(floor((log2(v.z) + 40.0f) * 3.8018f)), 0);\n"
    "        key = ((uint(q) << 8) | uint(255 - min(int(length(v.xy)), 255))) + 1u;\n"
    "#endif\n"
    "    }\n"
    "    return key;\n"
    "}\n"
    "#ifndef COALESCE_FG\n"
    "#define COALESCE_FG 1\n"
    "#endif\n"
    "kernel void mvfg_keys(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]],\n"
    "#if COALESCE_FG == 1 && STABLE_FG && ROAD_FG && __METAL_VERSION__ >= 300\n"
    "                      uint lane [[thread_index_in_simdgroup]], uint groupWidth [[threads_per_simdgroup]],\n"
    "#endif\n"
    "                      device atomic_uint *keys [[buffer(1)]], T dil [[texture(6)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    const int2 o = int2(id.xy);\n"
    "    if (o.x >= int(k.rsz.x) || o.y >= int(k.rsz.y))\n"
    "        return;\n"
    "    const float4 v = dil.read(uint2(o));\n"
    "    if (v.w < 0.5f)\n"
    "        return;\n"
    "    float2 pos = float2(o) + (1.0f - k.t) * v.xy;\n"
    "    float then = v.z;\n"
    "#if CAMERA_FG\n"
    "    pos += bend(k, (const device uint *)keys, float2(o) + 0.5f, v.z, v.xy, then);\n"
    "#endif\n"
    "#if !LIGHT_FG\n"
    "    then = v.z;\n"
    "#endif\n"
    "    const uint key = scatter_key(float4(v.xy, then, v.w));\n"
    "    const int2 f = int2(floor(pos));\n"
    "#if COALESCE_FG == 1 && STABLE_FG && ROAD_FG && __METAL_VERSION__ >= 300\n"
    "    // Count live interior footprints after the returns above. Never shuffle from an inactive lane.\n"
    "    const bool inside = all(f >= int2(0)) && all(f < int2(k.rsz) - int2(1));\n"
    "    const uint participating = simd_sum(inside ? 1u : 0u);\n"
    "    if (groupWidth == 32u && participating == 32u) {\n"
    "        const uint w = k.rsz.x, d = uint(f.y) * w + uint(f.x);\n"
    "        const ushort prevLane = ushort(lane == 0u ? 0u : lane - 1u);\n"
    "        const ushort nextLane = ushort(min(lane + 1u, 31u));\n"
    "        const uint prevD = simd_shuffle(d, prevLane);\n"
    "        const uint prevKey = simd_shuffle(key, prevLane);\n"
    "        const uint nextD = simd_shuffle(d, nextLane);\n"
    "        // Interior origins cannot wrap rows. Each shared column has addresses d and d+w\n"
    "        // in its receiving lane. Pass the original key along a chain, never a prefix max.\n"
    "        const bool takeLeft = lane != 0u && prevD + 1u == d;\n"
    "        const bool giveRight = lane != 31u && d + 1u == nextD;\n"
    "        if (takeLeft || giveRight) {\n"
    "            const uint leftKey = takeLeft ? max(prevKey, key) : key;\n"
    "            atomic_fetch_max_explicit(keys + d, leftKey, memory_order_relaxed);\n"
    "            atomic_fetch_max_explicit(keys + d + w, leftKey, memory_order_relaxed);\n"
    "            if (!giveRight) {\n"
    "                atomic_fetch_max_explicit(keys + d + 1u, key, memory_order_relaxed);\n"
    "                atomic_fetch_max_explicit(keys + d + w + 1u, key, memory_order_relaxed);\n"
    "            }\n"
    "            return;\n"
    "        }\n"
    "    }\n"
    "#endif\n"
    "    for (int j = 0; j < 4; ++j) {\n"
    "        const int2 q = f + int2(j & 1, j >> 1);\n"
    "        if (q.x < 0 || q.y < 0 || q.x >= int(k.rsz.x) || q.y >= int(k.rsz.y))\n"
    "            continue;\n"
    "        atomic_fetch_max_explicit(&keys[uint(q.y) * k.rsz.x + uint(q.x)], key, memory_order_relaxed);\n"
    "    }\n"
    "}\n"
    "kernel void mvfg_scatter(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]],\n"
    "#if STABLE_FG\n"
    "                         device atomic_uint *keys [[buffer(1)]], T dil [[texture(6)]],\n"
    "#else\n"
    "                         const device uint *keys [[buffer(1)]], T dil [[texture(6)]],\n"
    "#endif\n"
    "                         texture2d<float, access::write> lvl0 [[texture(7)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    const int2 o = int2(id.xy);\n"
    "    if (o.x >= int(k.rsz.x) || o.y >= int(k.rsz.y))\n"
    "        return;\n"
    "    const float4 v = dil.read(uint2(o));\n"
    "    if (v.w < 0.5f)\n"
    "        return;\n"
    "    float2 pos = float2(o) + (1.0f - k.t) * v.xy;\n"
    "    float then = v.z;\n"
    "#if CAMERA_FG\n"
    "    pos += bend(k, (const device uint *)keys, float2(o) + 0.5f, v.z, v.xy, then);\n"
    "#endif\n"
    "#if !LIGHT_FG\n"
    "    then = v.z;\n"
    "#endif\n"
    "    const uint key = scatter_key(float4(v.xy, then, v.w));\n"
    "    const int2 f = int2(floor(pos));\n"
    "    for (int j = 0; j < 4; ++j) {\n"
    "        const int2 q = f + int2(j & 1, j >> 1);\n"
    "        if (q.x < 0 || q.y < 0 || q.x >= int(k.rsz.x) || q.y >= int(k.rsz.y))\n"
    "            continue;\n"
    "#if STABLE_FG\n"
    "        const uint dst = uint(q.y) * k.rsz.x + uint(q.x);\n"
    "        if (atomic_load_explicit(keys + dst, memory_order_relaxed) == key) {\n"
    "            const float2 d = float2(q) - pos;\n"
    "            const uint near = 15u - min(15u, uint(dot(d,d) * 8.0f));\n"
    "            const uint src = uint(o.y) * k.rsz.x + uint(o.x);\n"
    "            atomic_fetch_max_explicit(keys + k.rsz.x * k.rsz.y + dst, (near << 28) | src, memory_order_relaxed);\n"
    "        }\n"
    "#else\n"
    "        if (keys[uint(q.y) * k.rsz.x + uint(q.x)] == key)\n"
    "            lvl0.write(float4(v.xy, v.z, 1.0f), uint2(q));\n"
    "#endif\n"
    "    }\n"
    "}\n"
    "#if CAMERA_FG\n"
    "static inline Cam undone(Cam c)\n"
    "{\n"
    "    const float3 u = cross(c.y.xyz, c.w.xyz), v = cross(c.w.xyz, c.x.xyz), w = cross(c.x.xyz, c.y.xyz), e = float3(c.x.w, c.y.w, c.w.w);\n"
    "    const float f = 1.0f / dot(c.x.xyz, u);\n"
    "    const float3 x = float3(u.x, v.x, w.x) * f, y = float3(u.y, v.y, w.y) * f, z = float3(u.z, v.z, w.z) * f;\n"
    "    return Cam{ float4(x, -dot(x, e)), float4(y, -dot(y, e)), float4(z, -dot(z, e)) };\n"
    "}\n"
    "// Half of a step: the root of the turn (a turn seen through the lens, so a + b H + c H^-1 with the turn's angle),\n"
    "// and the move that twice taken gives the whole.\n"
    "static inline Cam halved(Cam c, Cam back, thread float &turn)\n"
    "{\n"
    "    const float whole = clamp(0.5f * (c.x.x + c.y.y + c.w.z - 1.0f), 0.0f, 1.0f), half_ = sqrt(0.5f * (1.0f + whole));\n"
    "    const float both = 0.5f / (1.0f + half_), apart = 0.5f / half_, b = 0.5f * (both + apart), g = 0.5f * (both - apart), a = 1.0f - both;\n"
    "    const float3 x = b * c.x.xyz + g * back.x.xyz + float3(a, 0, 0), y = b * c.y.xyz + g * back.y.xyz + float3(0, a, 0), z = b * c.w.xyz + g * back.w.xyz + float3(0, 0, a);\n"
    "    const float3 X = x + float3(1, 0, 0), Y = y + float3(0, 1, 0), Z = z + float3(0, 0, 1), u = cross(Y, Z);\n"
    "    const float3 e = (u * c.x.w + cross(Z, X) * c.y.w + cross(X, Y) * c.w.w) / dot(X, u);\n"
    "    turn = acos(whole);\n"
    "    return Cam{ float4(x, e.x), float4(y, e.y), float4(z, e.z) };\n"
    "}\n"
    "// The camera's step from B to A and from A to the frame before, each by weighted least squares over 1,800 points:\n"
    "// far points first, then those the last answer explains, ever more strictly. A group of threads for each.\n"
    "#define CAM_SUMS 15\n"
    "#define CAM_THREADS 256u\n"
    "#define CAM_POINTS 1800u\n"
    "#define CAM_LAST 5u\n"
    "kernel void mvfg_steps(uint which [[threadgroup_position_in_grid]], uint lane [[thread_index_in_threadgroup]], uint gang [[simdgroup_index_in_threadgroup]], uint gangs [[simdgroups_per_threadgroup]],\n"
    "                        constant K &kc [[buffer(0)]], device uint *keys [[buffer(1)]],\n"
    "                        T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]], T mvA [[texture(5)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    threadgroup packed_float3 point[CAM_POINTS]; // where it goes, and 1 / its distance; negative: no point\n"
    "    threadgroup float4 part[32][CAM_SUMS];\n"
    "    threadgroup Cam cam;\n"
    "    threadgroup float good;\n"
    "    const float LIMIT[CAM_LAST] = { 0.0f, 16.0f, 4.0f, 1.5f, 1.0f };\n"
    "    {\n"
    "        const uint2 size = which == 0u ? k.rsz : k.rszA;\n"
    "        const float2 s = float2(size);\n"
    "        // A chessboard of 60 x 30 points over the frame, whatever its size.\n"
    "#define CAM_PLACE(i) int2((float2(float((i) % 60u) + (((i) / 60u) % 2u == 0u ? 0.25f : 0.75f), float((i) / 60u) + 0.5f) / float2(60.0f, 30.0f)) * s)\n"
    "        for (uint i = lane; i < CAM_POINTS; i += CAM_THREADS) {\n"
    "            const int2 o = CAM_PLACE(i);\n"
    "            bool measured;\n"
    "            const float2 m = which == 0u ? mT(k, mvB, o, k.rsz, k.vscale, measured) : older_motion(k, mvA, o, measured);\n"
    "            point[i] = measured ? float3(to_unit(float2(o) + 0.5f + m, s), 1.0f / meters(k, which == 0u ? rzB(o) : rzA(o))) : float3(0.0f, 0.0f, -1.0f);\n"
    "        }\n"
    "        if (lane == 0u) cam = Cam{ float4(1, 0, 0, 0), float4(0, 1, 0, 0), float4(0, 0, 1, 0) };\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        for (uint it = 0u; it <= CAM_LAST; ++it) {\n"
    "            const Cam now = cam;\n"
    "            float4 a[CAM_SUMS];\n"
    "            for (int j = 0; j < CAM_SUMS; ++j) a[j] = float4(0.0f);\n"
    "            for (uint i = lane; i < CAM_POINTS; i += CAM_THREADS) {\n"
    "                const float3 to = point[i];\n"
    "                if (to.z < 0.0f) continue;\n"
    "                const float2 x = to_unit(float2(CAM_PLACE(i)) + 0.5f, s), X = to.xy, d = X - x;\n"
    "                const float iz = to.z;\n"
    "                const float4 q = float4(x, 1.0f, iz);\n"
    "                float w = 1.0f / (1.0f + 25.0f * iz * iz);\n"
    "                if (it > 0u) {\n"
    "                    const float3 h = carried(now, q);\n"
    "                    const float r = h.z > 0.0f ? length(h.xy / h.z - X) * 0.5f * s.x : 1e6f;\n"
    "                    if (it == CAM_LAST) { // the answer: how much of what is farther than 4 m it explains\n"
    "                        a[0] += float4(1.0f, r < 1.5f, iz < 0.25f, iz < 0.25f && r < 1.5f);\n"
    "                        continue;\n"
    "                    }\n"
    "                    const float e = r / LIMIT[it];\n"
    "                    w = 1.0f / (1.0f + e * e);\n"
    "                    w *= w;\n"
    "                }\n"
    "                const float3 v = float3(x, iz) * w;\n"
    "                a[0] += q * v.x; a[1] += q * v.y; a[2] += q * w; a[3] += q * v.z;\n"
    "                a[4] += q * (v.x * X.x); a[5] += q * (v.y * X.x); a[6] += q * (v.z * X.x);\n"
    "                a[7] += q * (v.x * X.y); a[8] += q * (v.y * X.y); a[9] += q * (v.z * X.y);\n"
    "                const float l = dot(X, X);\n"
    "                a[10] += float4(x.x * v.x, x.x * v.y, x.x * v.z, x.y * v.y) * l; a[11] += float4(x.y * v.z, iz * v.z, 0.0f, 0.0f) * l;\n"
    "                a[12] += q * (w * d.x); a[13] += q * (w * d.y); a[14] += float4(v * dot(X, d), w);\n"
    "            }\n"
    "            for (int j = 0; j < CAM_SUMS; ++j) {\n"
    "                const float4 sum = simd_sum(a[j]);\n"
    "                if (simd_is_first()) part[gang][j] = sum;\n"
    "            }\n"
    "            threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "            if (lane == 0u) {\n"
    "                for (int j = 0; j < CAM_SUMS; ++j) {\n"
    "                    a[j] = part[0][j];\n"
    "                    for (uint g = 1u; g < gangs; ++g) a[j] += part[g][j];\n"
    "                }\n"
    "                if (it == CAM_LAST) {\n"
    "                    good = a[0].x > 0.0f && a[0].y > 0.25f * a[0].x && a[0].w > 0.4f * a[0].z && a[0].z > 0.05f * a[0].x ? 1.0f : 0.0f;\n"
    "                } else if (a[14].w > 32.0f) {\n"
    "                    // Rows of: the sums of q q | those times X.x, and of the way in x | those times X.y, and of the way in y.\n"
    "                    float4 L[4], P[4], R[4];\n"
    "                    for (int r = 0; r < 4; ++r) {\n"
    "                        L[r] = float4(a[0][r], a[1][r], a[2][r], a[3][r]);\n"
    "                        P[r] = float4(a[4][r], a[5][r], a[6][r], a[12][r]);\n"
    "                        R[r] = float4(a[7][r], a[8][r], a[9][r], a[13][r]);\n"
    "                    }\n"
    "                    L[3].w += 1e-4f * a[3].w + 1e-7f * a[14].w;\n"
    "                    for (int i = 0; i < 4; ++i) {\n"
    "                        const float p = 1.0f / L[i][i];\n"
    "                        L[i] *= p; P[i] *= p; R[i] *= p;\n"
    "                        for (int r = 0; r < 4; ++r) {\n"
    "                            if (r == i) continue;\n"
    "                            const float f = L[r][i];\n"
    "                            L[r] -= f * L[i]; P[r] -= f * P[i]; R[r] -= f * R[i];\n"
    "                        }\n"
    "                    }\n"
    "                    float4 N[3] = { float4(a[10].x, a[10].y, a[10].z, -a[14].x), float4(a[10].y, a[10].w, a[11].x, -a[14].y), float4(a[10].z, a[11].x, a[11].y, -a[14].z) };\n"
    "                    for (int r = 0; r < 3; ++r) {\n"
    "                        const float own = N[r][r];\n"
    "                        for (int j = 0; j < 4; ++j) N[r] -= (a[4 + r][j] * P[j] + a[7 + r][j] * R[j]) * float4(1.0f, 1.0f, 1.0f, -1.0f);\n"
    "                        N[r][r] += 2e-5f * own + 1e-9f * a[14].w;\n"
    "                    }\n"
    "                    for (int i = 0; i < 3; ++i) {\n"
    "                        N[i] *= 1.0f / N[i][i];\n"
    "                        for (int r = 0; r < 3; ++r) if (r != i) N[r] -= N[r][i] * N[i];\n"
    "                    }\n"
    "                    const float3 c = float3(N[0].w, N[1].w, N[2].w);\n"
    "                    const float4 ax = float4(P[0].w + dot(P[0].xyz, c), P[1].w + dot(P[1].xyz, c), P[2].w + dot(P[2].xyz, c), P[3].w + dot(P[3].xyz, c));\n"
    "                    const float4 ay = float4(R[0].w + dot(R[0].xyz, c), R[1].w + dot(R[1].xyz, c), R[2].w + dot(R[2].xyz, c), R[3].w + dot(R[3].xyz, c));\n"
    "                    if (all(isfinite(ax)) && all(isfinite(ay)) && all(isfinite(c)))\n"
    "                        cam = Cam{ ax + float4(1, 0, 0, 0), ay + float4(0, 1, 0, 0), float4(c.xy, 1.0f, c.z) };\n"
    "                }\n"
    "            }\n"
    "            threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        }\n"
    "        if (lane == 0u) {\n"
    "            Cam c = cam; // scaled so that its third row gives z' / z\n"
    "            const float det = dot(c.x.xyz, cross(c.y.xyz, c.w.xyz)), f = det > 1e-6f ? pow(det, -1.0f / 3.0f) : 0.0f;\n"
    "            if (det <= 1e-6f) { good = 0.0f; c = Cam{ float4(1, 0, 0, 0), float4(0, 1, 0, 0), float4(0, 0, 1, 0) }; }\n"
    "            else { c.x *= f; c.y *= f; c.w *= f; }\n"
    "            if (which == 0u) {\n"
    "                float turn;\n"
    "                const Cam back = undone(c), half_ = halved(c, back, turn);\n"
    "                cam_to(k, keys, CAM_B_A, c);\n"
    "                cam_to(k, keys, CAM_A_B, back);\n"
    "                cam_to(k, keys, CAM_B_HALF, half_);\n"
    "                cam_to(k, keys, CAM_A_HALF, undone(half_));\n"
    "                keys[CAM_AT(k) + CAM_TURN] = as_type<uint>(good > 0.5f ? turn : 0.0f);\n"
    "                keys[CAM_AT(k) + CAM_GOOD] = good > 0.5f ? 2u : 0u;\n"
    "            } else {\n"
    "                cam_to(k, keys, CAM_A_BEFORE, c);\n"
    "                keys[CAM_AT(k) + CAM_BOTH] = good > 0.5f ? 1u : 0u;\n"
    "            }\n"
    "        }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup | mem_flags::mem_device);\n"
    "    }\n"
    "}\n"
    "// A's still points carried to the places no point of B reaches: the nearest wins, then the closest. With LEFT_FG also to\n"
    "// those where a farther point of B lands, if B cannot show this one: a post that has left the picture by then, or that\n"
    "// something hides there, still stood in front of the wall behind it half way.\n"
    "static inline bool carry_a(uint2 id, const K k, device atomic_uint *keys, T depthB, T depthA, T mvA, bool second)\n"
    "{\n"
    "    const int2 o = int2(id);\n"
    "    const device uint *plain = (const device uint *)keys;\n"
    "    if (o.x >= int(k.rszA.x) || o.y >= int(k.rszA.y) || (CAMERA_OF(k, plain) & 1u) == 0u)\n"
    "        return false;\n"
    "    float4 v; float2 pos, off; float then; bool left;\n"
    "    if (!still_in_a(k, plain, depthA, mvA, o, v, pos, off, then, left))\n"
    "        return false;\n"
    "    const uint key = scatter_key(v), all_ = k.rsz.x * k.rsz.y;\n"
    "#if LEFT_FG\n"
    "    if (!left) {\n"
    "        const float d = rzB(int2(pos + 0.5f - off - (1.0f - k.t) * v.xy));\n"
    "        left = d > 1.25f * v.z;\n"
    "    }\n"
    "    const uint front = KEY_DEPTH(scatter_key(float4(v.xy, then, 1.0f)));\n"
    "#endif\n"
    "    const int2 f = int2(floor(pos));\n"
    "    bool wrote = false;\n"
    "    for (int j = 0; j < 4; ++j) {\n"
    "        const int2 q = f + int2(j & 1, j >> 1);\n"
    "        if (q.x < 0 || q.y < 0 || q.x >= int(k.rsz.x) || q.y >= int(k.rsz.y))\n"
    "            continue;\n"
    "        const uint dst = uint(q.y) * k.rsz.x + uint(q.x);\n"
    "        const uint there = KEY_OF(atomic_load_explicit(keys + dst, memory_order_relaxed));\n"
    "#if LEFT_FG\n"
    "        if (there != 0u && (!left || front < (KEY_DEPTH(there)) + 2u))\n"
    "            continue;\n"
    "#else\n"
    "        if (there != 0u)\n"
    "            continue;\n"
    "#endif\n"
    "        if (!second) {\n"
    "            atomic_fetch_max_explicit(keys + KEYS_A(k) + dst, key, memory_order_relaxed);\n"
    "            wrote = true;\n"
    "        }\n"
    "        else if (atomic_load_explicit(keys + KEYS_A(k) + dst, memory_order_relaxed) == key) {\n"
    "            const float2 d = float2(q) - pos;\n"
    "            const uint near = 15u - min(15u, uint(dot(d, d) * 8.0f));\n"
    "            atomic_fetch_max_explicit(keys + KEYS_A(k) + all_ + dst, (near << 28) | (uint(o.y) * k.rszA.x + uint(o.x)), memory_order_relaxed);\n"
    "        }\n"
    "    }\n"
    "    return wrote;\n"
    "}\n"
    "#if HALO_FG\n"
    "// The depth value of what is z metres away.\n"
    "static inline float rz_at(const K k, float z)\n"
    "{\n"
    "    const float n = min(k.nearp, k.farp), f = max(k.nearp, k.farp);\n"
    "    return f > 1e6f || f <= n ? n / z : max(n * (f / z - 1.0f) / (f - n), 0.0f);\n"
    "}\n"
    "#endif\n"
    "#if HALO_FG\n"
    "// What runs past the camera is blurred over its own edge: the pictures show it some way beside the place where its depth\n"
    "// ends, about a sixteenth of its step (in render pixels). Two things follow. A sample of what lies behind that is taken\n"
    "// there holds that edge, and would leave a line beside the thing; the other frame's sample is the better one. And beside\n"
    "// the thing as it stands at the time made that edge belongs: without it the picture changes from the thing to what lies\n"
    "// behind in steps as large as the points of the depth. The points of an edge say both to the places concerned, in the\n"
    "// upper half of their keys: bits 16 to 21 a thing's edge one to six pixels away along its motion (from the newer frame to\n"
    "// the older one), 22 to 27 the same against it; 28 and 29 how much of such an\n"
    "// edge the older frame's sample holds, 30 and 31 the newer one's.\n"
    "#define HALO_OF(speed) (0.07f * min((speed), 110.0f))\n"
    "#define HALO_FAR 6\n"
    "// The way a thing close by moves at a place of the picture.\n"
    "static inline float2 rushing(const K k, const device uint *keys, float2 at)\n"
    "{\n"
    "    const float2 s = float2(k.rsz);\n"
    "    const float3 a = carried(cam_of(k, keys, CAM_B_A), float4(to_unit(at, s), 1.0f, 0.1f));\n"
    "    const float2 step = a.z > 0.1f ? to_pixel(a.xy / a.z, s) - at : float2(1.0f, 0.0f);\n"
    "    const float far = length(step);\n"
    "    return far > 1.0f ? step / far : float2(1.0f, 0.0f);\n"
    "}\n"
    "static inline void halo_out(uint2 id, const K k, device atomic_uint *keys, T depthB, T mvB, T depthA, T mvA, bool inA, bool inB)\n"
    "{\n"
    "    const device uint *plain = (const device uint *)keys;\n"
    "    const int2 o = int2(id);\n"
    "    for (int newer = 0; newer < 2; ++newer) {\n"
    "        const int2 size = int2(newer != 0 ? k.rsz : k.rszA);\n"
    "        if (any(o >= size) || !(newer != 0 ? inB : inA))\n"
    "            continue;\n"
    "        const float2 m = newer != 0 ? mB(o) : mA(o);\n"
    "        const float speed = length(m);\n"
    "        if (speed < 10.0f)\n"
    "            continue;\n"
    "        const float2 way = m / speed, seat = float2(o) + 0.5f;\n"
    "        const int2 ahead = int2(floor(seat + way)), back = int2(floor(seat - way));\n"
    "        const float rz = newer != 0 ? rzB(o) : rzA(o), behind = rz_at(k, (meters(k, rz) + 0.1f) * 1.25f); // (the depth of what is a quarter farther away)\n"
    "        const float2 there = newer != 0 ? float2(rzB(back), rzB(ahead)) : float2(rzA(back), rzA(ahead));\n"
    "        if (min(there.x, there.y) >= behind || CAMERA_OF(k, plain) != 3u)\n"
    "            continue;\n"
    "        const float reach = HALO_OF(speed);\n"
    "        for (int side = 0; side < 2; ++side) {\n"
    "            const int2 next = side == 0 ? back : ahead;\n"
    "            const float d = there[side];\n"
    "            if (d >= behind || any(next < 0) || any(next >= size))\n"
    "                continue;\n"
    "            const float apart = length((newer != 0 ? mB(next) : mA(next)) - m);\n"
    "            if (apart < 4.0f)\n"
    "                continue;\n"
    "            const float2 step = side == 0 ? -way : way;\n"
    "            // Where the points behind stand half way, if they stand still and nothing hides them there.\n"
    "            if (apart > 6.0f) {\n"
    "                const float2 s = float2(size), over = float2(-way.y, way.x) * 0.5f;\n"
    "                const Cam to = cam_of(k, plain, newer != 0 ? CAM_B_HALF : CAM_A_HALF);\n"
    "                const float part = newer != 0 ? 2.0f - 2.0f * k.t : 2.0f * k.t;\n"
    "                for (int i = 1; float(i) < reach + 3.0f; ++i) {\n"
    "                    const float2 from = floor(seat + step * float(i)) + 0.5f;\n"
    "                    const float d_ = newer != 0 ? rzB(int2(from)) : rzA(int2(from));\n"
    "                    const float3 h = carried(to, float4(to_unit(from, s), 1.0f, 1.0f / meters(k, d_)));\n"
    "                    if (d_ >= behind || h.z < 0.1f)\n"
    "                        continue;\n"
    "                    const float2 at = mix(from * float2(k.rsz) / s, to_pixel(h.xy / h.z, float2(k.rsz)), part);\n"
    "                    const float own = (log2(max(d_, 1e-12f) / h.z) + 40.0f) * 3.8018f; // (see scatter_key)\n"
    "                    const uint least = uint(max(own - 0.25f, 0.0f)), most = uint(max(own + 0.25f, 0.0f)), much = (reach + 3.0f - float(i) >= 1.0f ? 3u : 1u) << (28 + 2 * newer);\n"
    "                    for (int j = -1; j <= 1; j += 2) {\n"
    "                        const int2 c = int2(floor(at + over * float(j)));\n"
    "                        if (any(c < 0) || any(c >= int2(k.rsz)))\n"
    "                            continue;\n"
    "                        device atomic_uint *place = keys + uint(c.y) * k.rsz.x + uint(c.x);\n"
    "                        const uint there_ = KEY_OF(atomic_load_explicit(place, memory_order_relaxed)), deep = KEY_DEPTH(there_);\n"
    "                        if (there_ != 0u && deep >= least && deep <= most)\n"
    "                            atomic_fetch_or_explicit(place, much, memory_order_relaxed);\n"
    "                    }\n"
    "                }\n"
    "            }\n"
    "            if (HALO_FG > 1 && newer != 0 && speed > 14.0f && apart > 6.0f) {\n"
    "                float then;\n"
    "                const float2 pos = seat + (1.0f - k.t) * m + bend(k, plain, seat, rz, m, then);\n"
    "                const uint own = KEY_DEPTH(scatter_key(float4(m, then, 1.0f)));\n"
    "                for (int i = 1; i <= HALO_FAR && float(i) < reach + 1.5f; ++i) {\n"
    "                    const int2 c = int2(floor(pos + step * float(i)));\n"
    "                    if (any(c < 0) || any(c >= int2(k.rsz)))\n"
    "                        break;\n"
    "                    device atomic_uint *place = keys + uint(c.y) * k.rsz.x + uint(c.x);\n"
    "                    if ((KEY_DEPTH(KEY_OF(atomic_load_explicit(place, memory_order_relaxed)))) < own) // (what lies behind, or nothing)\n"
    "                        atomic_fetch_or_explicit(place, 1u << (15 + i + side * HALO_FAR), memory_order_relaxed);\n"
    "                }\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "}\n"
    "#endif\n"
    "kernel void mvfg_keys_a(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], device atomic_uint *keys [[buffer(1)]],\n"
    "                        T depthB [[texture(2)]], T depthA [[texture(4)]], T mvA [[texture(5)]], uint gang [[simdgroup_index_in_threadgroup]])\n"
    "{\n"
    "    const bool any_ = simd_any(carry_a(id.xy, kc, keys, depthB, depthA, mvA, false));\n"
    "    // Tile notes are sized for B. A's groups can extend past the end or overlap another row.\n"
    "    if (all(kc.rszA == kc.rsz) && simd_is_first())\n"
    "        atomic_store_explicit(keys + TILE_OF(kc, id) + 4u + (gang & 1u), any_ ? 1u : 0u, memory_order_relaxed);\n"
    "}\n"
    "// Whether anything of A in a tile has something a quarter farther away beside it: the nearest and the farthest of it and of the texels around it.\n"
    "kernel void mvfg_edges(uint3 group [[threadgroup_position_in_grid]], uint lane [[thread_index_in_threadgroup]], constant K &kc [[buffer(0)]],\n"
    "                       device uint *keys [[buffer(1)]], T depthA [[texture(4)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    float near_ = 0.0f, far_ = 1e30f;\n"
    "    if (lane < 25u) {\n"
    "        const float4 g = rz_of4(k, depthA.gather(nearClamp, float2(int2(group.xy) * 8 - 1 + int2(lane % 5u, lane / 5u) * 2 + 1) / float2(k.rszA)));\n"
    "        near_ = max(max(g.x, g.y), max(g.z, g.w));\n"
    "        far_ = min(min(g.x, g.y), min(g.z, g.w));\n"
    "    }\n"
    "    near_ = simd_max(near_); far_ = simd_min(far_);\n"
    "    if (simd_is_first())\n"
    "        keys[TILE_OF(k, group.xy * 8u) + 2u] = any(k.rszA != k.rsz) || meters(k, far_) > (meters(k, near_) + 0.1f) * 1.24f ? 1u : 0u;\n"
    "}\n"
    "kernel void mvfg_scatter_a(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], device atomic_uint *keys [[buffer(1)]],\n"
    "                           T depthB [[texture(2)]],\n"
    "#if HALO_FG\n"
    "                           T mvB [[texture(3)]],\n"
    "#endif\n"
    "                           T depthA [[texture(4)]], T mvA [[texture(5)]], uint gang [[simdgroup_index_in_threadgroup]])\n"
    "{\n"
    "    const bool other = any(kc.rszA != kc.rsz); // (tiles of another size: nothing is known of them)\n"
    "    const device uint *note = (const device uint *)keys + (other ? 0u : TILE_OF(kc, id));\n"
    "    if (other || note[4u + (gang & 1u)] != 0u)\n"
    "        carry_a(id.xy, kc, keys, depthB, depthA, mvA, true);\n"
    "#if HALO_FG\n"
    "    halo_out(id.xy, kc, keys, depthB, mvB, depthA, mvA, other || note[2] != 0u, other || note[gang & 1u] != 0u);\n"
    "#endif\n"
    "}\n"
    "#endif\n"
    "#define EMPTY 0xffffffffu\n"
    "static inline uint farther(uint a, uint b) { return (b >> 12) < (a >> 12) ? b : a; }\n"
    "#if STABLE_FG\n"
    "static inline float4 chosen(const device uint *keys, T dil, uint2 q, uint2 size) {\n"
    "    const uint at = q.y * size.x + q.x;\n"
    "    if (KEY_OF(keys[at]) == 0u) return float4(0);\n"
    "    const uint src = keys[size.x * size.y + at] & 0x0fffffffu;\n"
    "    return dil.read(uint2(src % size.x, src / size.x));\n"
    "}\n"
    "#endif\n"
    "kernel void mvfg_tiled(uint3 group [[threadgroup_position_in_grid]], uint lane [[thread_index_in_threadgroup]],\n"
    "#if STABLE_FG\n"
    "                       const device uint *keys [[buffer(1)]], T dil [[texture(6)]],\n"
    "#endif\n"
    "                       constant K &kc [[buffer(0)]], texture2d<float, access::read_write> lvl0 [[texture(7)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    threadgroup uint winners[1365];\n"
    "    const uint2 origin = group.xy * 64u;\n"
    "    uint gaps = 0u;\n"
    "    for (uint c = 0u; c < 4u; ++c) {\n"
    "        const uint cell = lane + c * 256u;\n"
    "        const uint2 top = uint2(cell & 31u, cell >> 5) * 2u;\n"
    "        uint best = EMPTY;\n"
    "        for (uint j = 0u; j < 4u; ++j) {\n"
    "            const uint2 q = top + uint2(j & 1u, j >> 1);\n"
    "            if (all(origin + q < k.rsz)) {\n"
    "#if STABLE_FG\n"
    "                const float4 v = chosen(keys, dil, origin + q, k.rsz);\n"
    "                if (v.w >= 0.5f) lvl0.write(v, origin + q);\n"
    "#else\n"
    "                const float4 v = lvl0.read(origin + q);\n"
    "#endif\n"
    "                if (v.w < 0.5f)\n"
    "                    gaps |= 1u << (4u * c + j);\n"
    "                else if (v.z < 1e30f)\n"
    "                    best = farther(best, as_type<uint>(max(v.z, 0.0f)) | (q.y << 6) | q.x);\n"
    "            }\n"
    "        }\n"
    "        winners[cell] = best;\n"
    "    }\n"
    "    uint start = 0u;\n"
    "    for (uint side = 32u; side > 1u; side >>= 1) {\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        const uint hside = side >> 1;\n"
    "        if (lane < hside * hside) {\n"
    "            const uint child = start + 2u * (lane % hside + (lane / hside) * side);\n"
    "            const uint a = farther(winners[child], winners[child + 1u]);\n"
    "            const uint b = farther(winners[child + side], winners[child + side + 1u]);\n"
    "            winners[start + side * side + lane] = farther(a, b);\n"
    "        }\n"
    "        start += side * side;\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (gaps == 0u) return;\n"
    "    for (uint n = 0u; n < 4u; ++n) {\n"
    "        const uint mask = (gaps >> (4u * n)) & 15u;\n"
    "        if (mask == 0u) continue;\n"
    "        const uint cell = lane + n * 256u;\n"
    "        const uint2 parent = uint2(cell & 31u, cell >> 5);\n"
    "        uint winner = winners[cell];\n"
    "        uint offset = 0u;\n"
    "        uint2 q = parent;\n"
    "        for (uint width = 32u; width > 1u; width >>= 1) {\n"
    "            offset += width * width;\n"
    "            q >>= 1;\n"
    "            if (winner == EMPTY)\n"
    "                winner = winners[offset + q.y * (width >> 1) + q.x];\n"
    "        }\n"
    "#if STABLE_FG\n"
    "        const float4 value = winner == EMPTY ? float4(0.0f) : chosen(keys, dil, origin + uint2(winner & 63u, (winner >> 6) & 63u), k.rsz);\n"
    "#else\n"
    "        if (winner == EMPTY) continue;\n"
    "        const float4 value = lvl0.read(origin + uint2(winner & 63u, (winner >> 6) & 63u));\n"
    "#endif\n"
    "        for (uint j = 0u; j < 4u; ++j)\n"
    "            if ((mask & (1u << j)) != 0u)\n"
    "                lvl0.write(value, origin + 2u * parent + uint2(j & 1u, j >> 1));\n"
    "    }\n"
    "}\n"
    "static inline float3 pq_encode(float3 lin)\n"
    "{\n"
    "    const float3 y = pow(max(lin * (80.0f / 10000.0f), 0.0f), 0.1593017578f);\n"
    "    return pow((0.8359375f + 18.8515625f * y) / (1.0f + 18.6875f * y), 78.84375f);\n"
    "}\n"
    "static inline float3 pq_decode(float3 e)\n"
    "{\n"
    "    const float3 p = pow(max(e, 0.0f), 1.0f / 78.84375f);\n"
    "    return pow(max(p - 0.8359375f, 0.0f) / (18.8515625f - 18.6875f * p), 1.0f / 0.1593017578f) * (10000.0f / 80.0f);\n"
    "}\n"
    "static inline float4 enc(const K k, float4 c) { return (k.flags & F_HDR) != 0u ? float4(pq_encode(c.rgb) * 255.0f, c.a) : c * 255.0f; }\n"
    "static inline float4 fetch(const K k, T s, int2 q) { return enc(k, s.read(uint2(clamp(q, int2(0, 0), int2(k.osz) - 1)))); }\n"
    "static inline float4 bilinear(const K k, T s, float2 q) { return enc(k, s.sample(linearClamp, q / float2(k.osz), level(0.0f))); }\n"
    "static inline float3 lp5(const K k, T s, float2 q)\n"
    "{\n"
    "    const int2 c = int2(q);\n"
    "    float3 a = float3(0.0f);\n"
    "    for (int i = 0; i < 5; ++i) {\n"
    "        const int2 off = i == 0 ? int2(0, 0) : int2((i & 1) != 0 ? 8 : -8, i > 2 ? 8 : -8);\n"
    "        a += fetch(k, s, c + off).rgb;\n"
    "    }\n"
    "    return a / 5.0f;\n"
    "}\n"
    "#if DETAIL_FG\n"
    "// Two pictures averaged, each sampled between its pixels, lose fine detail: every other picture shown was softer than its\n"
    "// neighbours. The one that counts more gives some of it back, more where it was sampled farther from its pixels' centres.\n"
    "static inline float3 crisp(const K k, T frameA, T frameB, float2 qA, float2 qB, float3 cA, float3 cB, float gA, float gB, float wA)\n"
    "{\n"
    "    const bool one = wA > 0.5f;\n"
    "    const float2 q = one ? qA : qB, f = fract(q - 0.5f), left = 1.0f - 1.5f * f * (1.0f - f);\n"
    "    const float3 own = one ? cA : cB;\n"
    "    const float shared = 1.0f - 2.0f * abs(wA - 0.5f);\n"
    "    const float much = min(rsqrt(left.x * left.y) * (1.0f + 0.35f * shared) - 1.0f, 1.2f);\n"
    "    float3 mixed = cA * wA + cB * (1.0f - wA);\n"
    "    if (much < 0.02f) return mixed;\n"
    "    float3 round_ = float3(0.0f), lo = own, hi = own;\n"
    "    for (int i = 0; i < 4; ++i) {\n"
    "        const float2 d = float2(i < 2 ? 1.0f - 2.0f * float(i) : 0.0f, i < 2 ? 0.0f : 5.0f - 2.0f * float(i));\n"
    "        const float3 x = bilinear(k, one ? frameA : frameB, q + d).rgb;\n"
    "        round_ += x; lo = min(lo, x); hi = max(hi, x);\n"
    "    }\n"
    "    const float3 steps = hi - lo;\n"
    "    const float calm = 1.0f - smoothstep(8.0f, 32.0f, max(steps.r, max(steps.g, steps.b))); // (sharpened, leaves before the sky are lone dots)\n"
    "    const float3 raw = own, fine = clamp(raw + (raw - 0.25f * round_) * 0.8f * much * calm, lo, hi) - raw;\n"
    "    return mixed + fine;\n"
    "}\n"
    "#endif\n"
    "static inline float4 out_of(const K k, float3 c, float a)\n"
    "{\n"
    "    if ((k.flags & F_HDR) != 0u)\n"
    "        return float4(pq_decode(c / 255.0f), a);\n"
    "    return float4(saturate(c / 255.0f), a / 255.0f);\n"
    "}\n"
    "// The depth at a place (z) and the nearest of the four beside it (w: its value), by two gathers.\n"
    "static inline float2 cross_of(const K k, T depth, uint2 size, int2 q, thread float4 &neighbors)\n"
    "{\n"
    "    const float2 s = float2(size), at = float2(clamp(q, int2(0), int2(size) - 1));\n"
    "    const float4 a = rz_of4(k, depth.gather(nearClamp, at / s)), b = rz_of4(k, depth.gather(nearClamp, (at + 1.0f) / s));\n"
    "    neighbors = float4(a.x, a.z, b.z, b.x); // left, up, right, down\n"
    "    return float2(a.y, max(max(a.z, a.x), max(b.z, b.x)));\n"
    "}\n"
    "#if !HALO_FG\n"
    "static inline bool near_edge(const K k, T depth, uint2 size, int2 q, float zP)\n"
    "{\n"
    "    for (int i = 0; i < 4; ++i) {\n"
    "        const int2 n = q + (i == 0 ? int2(1, 0) : i == 1 ? int2(-1, 0) : i == 2 ? int2(0, 1) : int2(0, -1));\n"
    "        if (meters(k, rzT(k, depth, n, size)) < zP * 0.8f - 0.1f)\n"
    "            return true;\n"
    "    }\n"
    "    return false;\n"
    "}\n"
    "#endif\n"
    "#if FILL_FG\n"
    "static inline float scene_moves(const K k, T frameA, T frameB, T mvB, T mvA, int2 p, float3 a0, float3 b0)\n"
    "{\n"
    "    const float2 sc = float2(k.osz) / float2(k.rsz), scA = float2(k.osz) / float2(k.rszA), c = float2(p) + 0.5f, lim = float2(k.osz);\n"
    "    const float2 mb = mB(int2(float2(p) / sc)) * sc, ma = mA(int2(float2(p) / scA)) * scA, u = c + mb, w = c - ma;\n"
    "    float e = 1e3f;\n"
    "    if (dot(mb, mb) > 4.0f && all(u >= float2(0.0f)) && all(u < lim)) {\n"
    "        const float3 x = abs(bilinear(k, frameA, u).rgb - b0);\n"
    "        e = max(x.r, max(x.g, x.b));\n"
    "    }\n"
    "    if (e > 8.0f && dot(ma, ma) > 4.0f && all(w >= float2(0.0f)) && all(w < lim)) {\n"
    "        const float3 x = abs(bilinear(k, frameB, w).rgb - a0);\n"
    "        e = min(e, max(x.r, max(x.g, x.b)));\n"
    "    }\n"
    "    return 1.0f - saturate((e - 8.0f) / 24.0f);\n"
    "}\n"
    "#endif\n"
    "#if LIGHT_FG\n"
    "// Plain ground of one place in the light of another: where the two are close it stays as it is.\n"
    "static inline float3 lit_as(float3 core, float3 lo, float3 hi)\n"
    "{\n"
    "    const float3 near_ = clamp(core, lo, hi), e = abs(near_ - core);\n"
    "    return mix(core, near_, smoothstep(8.0f, 28.0f, max(e.r, max(e.g, e.b))));\n"
    "}\n"
    "// 1 where two plain colours of ground are lit differently.\n"
    "static inline float on_road(float3 one, float3 other)\n"
    "{\n"
    "    const float3 w = float3(0.25f, 0.5f, 0.25f);\n"
    "    return smoothstep(0.9f, 1.4f, abs(log2((dot(one, w) + 4.0f) / (dot(other, w) + 4.0f))));\n"
    "}\n"
    "// Whether what a frame shows at a place stands still in the world: it moved as the camera's step gives its depth.\n"
    "static inline bool still_at(Cam c, float2 at, float2 size, float z, float2 own)\n"
    "{\n"
    "    const float3 a = carried(c, float4(to_unit(at, size), 1.0f, 1.0f / z));\n"
    "    if (a.z < 0.1f)\n"
    "        return false;\n"
    "    const float2 step = to_pixel(a.xy / a.z, size) - at;\n"
    "    return length(own - step) < 0.2f * length(step) + 1.0f;\n"
    "}\n"
    "// Whether a frame shows the ground of this depth at a place, and nothing nearer close to it: the edge of what\n"
    "// stands in front is blurred over a few pixels.\n"
    "static inline bool bare(const K k, T depth, uint2 size, int2 q, float rz)\n"
    "{\n"
    "    if (abs(rzT(k, depth, q, size) - rz) > 0.08f * rz)\n"
    "        return false;\n"
    "    for (int i = 0; i < 6; ++i) {\n"
    "        const int2 n = q + (i == 0 ? int2(6, 0) : i == 1 ? int2(-6, 0) : i == 2 ? int2(0, -6) : i == 3 ? int2(4, -4) : i == 4 ? int2(-4, -4) : int2(0, 5));\n"
    "        if (rzT(k, depth, n, size) > 1.12f * rz)\n"
    "            return false;\n"
    "    }\n"
    "    return true;\n"
    "}\n"
    "// Whether a frame shows a floor at a place, not a wall, a post or a leaf: its depth falls away towards the horizon. One\n"
    "// side is enough, the other may be what stands on it.\n"
    "static inline bool floor_at(const K k, T depth, uint2 size, int2 q, float rz)\n"
    "{\n"
    "    const int n = max(int(size.y) / 72, 4);\n"
    "    const float below = (float(q.y) + 0.5f - 0.5f * float(size.y)) / (float(n) * max(rz, 1e-9f));\n"
    "    const float up = (rz - rzT(k, depth, q - int2(0, n), size)) * below, down = (rzT(k, depth, q + int2(0, n), size) - rz) * below;\n"
    "    return (up > 0.6f && up < 1.5f) || (down > 0.6f && down < 1.5f);\n"
    "}\n"
    "// Whether it shows something upright there: as far above as below. (Grass is neither this nor a floor in every texel.)\n"
    "static inline bool upright_at(const K k, T depth, uint2 size, int2 q, float rz)\n"
    "{\n"
    "    const int n = max(int(size.y) / 72, 4);\n"
    "    const float below = (float(q.y) + 0.5f - 0.5f * float(size.y)) / (float(n) * max(rz, 1e-9f));\n"
    "    return abs(rz - rzT(k, depth, q - int2(0, n), size)) * below < 0.35f && abs(rzT(k, depth, q + int2(0, n), size) - rz) * below < 0.35f;\n"
    "}\n"
    "// The colour of plain ground at a place: the second to the fourth darkest of seven across the way it moves, so that a\n"
    "// line painted on it does not count.\n"
    "static inline float3 plain_of(const K k, T s, T depth, uint2 size, float2 q, float2 across, float rz, float3 own)\n"
    "{\n"
    "    const float2 to = float2(size) / float2(k.osz);\n"
    "    float3 c[7];\n"
    "    float y[7];\n"
    "    for (int i = 0; i < 7; ++i) {\n"
    "        const float2 at = q + across * float(i - 3);\n"
    "        // (What stands beside the road, the car itself above all, is no ground: the sample's own colour instead.)\n"
    "        c[i] = abs(rzT(k, depth, int2(at * to), size) - rz) < 0.1f * rz ? bilinear(k, s, at).rgb : own;\n"
    "        y[i] = dot(c[i], float3(0.25f, 0.5f, 0.25f)) + 1e-3f * float(i);\n"
    "    }\n"
    "    float3 sum = float3(0.0f);\n"
    "    for (int i = 0; i < 7; ++i) {\n"
    "        int below = 0;\n"
    "        for (int j = 0; j < 7; ++j)\n"
    "            below += y[j] < y[i] ? 1 : 0;\n"
    "        if (below >= 1 && below <= 3)\n"
    "            sum += c[i];\n"
    "    }\n"
    "    return sum / 3.0f;\n"
    "}\n"
    "#endif\n"
    "#if SLOPE_FG\n"
    "// The same ground is lighter or darker from place to place of the picture (the lens darkens its edges, a road shines\n"
    "// towards the sun). Where both frames show it, that is measured: the slope of the logarithm of its brightness over the\n"
    "// picture, by least squares in 32 x 18 cells, which take part in each other's answer. A sample carried over the\n"
    "// picture is brought to the light of where it goes, so no line is left where one of the two frames ends.\n"
    "#define SLOPE_W 32u\n"
    "#define SLOPE_H 18u\n"
    "#define SLOPE_AT(k) (CAM_AT(k) + 64u)\n"
    "// One byte a pixel of the lower half: 1 where the road pass made it.\n"
    "#define MADE_AT(k) (SLOPE_AT(k) + 8u * SLOPE_W * SLOPE_H)\n"
    "static inline bool made_at(const K k, const device uint *keys, int2 p)\n"
    "{\n"
    "    return ((const device uchar *)(keys + MADE_AT(k)))[uint(p.y - int(k.osz.y / 2u)) * k.osz.x + uint(p.x)] != 0;\n"
    "}\n"
    "static inline float3 soft_of(const K k, T s, float2 q)\n"
    "{\n"
    "    return 0.25f * (bilinear(k, s, q + float2(-1.5f, -1.5f)).rgb + bilinear(k, s, q + float2(1.5f, -1.5f)).rgb\n"
    "                  + bilinear(k, s, q + float2(-1.5f, 1.5f)).rgb + bilinear(k, s, q + float2(1.5f, 1.5f)).rgb);\n"
    "}\n"
    "kernel void mvfg_slope(uint3 group [[threadgroup_position_in_grid]], uint3 seat [[thread_position_in_threadgroup]],\n"
    "                       uint gang [[simdgroup_index_in_threadgroup]], uint gangs [[simdgroups_per_threadgroup]], uint lane [[thread_index_in_threadgroup]],\n"
    "                       constant K &kc [[buffer(0)]], device uint *keys [[buffer(1)]], T frameA [[texture(0)]], T frameB [[texture(1)]],\n"
    "                       T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]], T mvA [[texture(5)]], T dil [[texture(6)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    if (group.x >= SLOPE_W || group.y >= SLOPE_H)\n"
    "        return;\n"
    "    threadgroup float part[8][5];\n"
    "    const float2 cell = float2(k.rsz) / float2(SLOPE_W, SLOPE_H), sc = float2(k.osz) / float2(k.rsz), s = float2(k.rsz), sA = float2(k.rszA), lim = float2(k.osz);\n"
    "    const uint2 r = min(uint2((float2(group.xy) + (float2(seat.xy) + 0.5f) / 8.0f) * cell), k.rsz - 1u);\n"
    "    const float4 v = chosen(keys, dil, r, k.rsz);\n"
    "    float sum[5] = { 0.0f, 0.0f, 0.0f, 0.0f, 0.0f };\n"
    "    if ((keys[CAM_AT(k) + CAM_GOOD] & 2u) != 0u && (k.flags & F_HDR) == 0u && v.w >= 0.5f && KEY_OF(keys[r.y * k.rsz.x + r.x]) != 0u && dot(v.xy, v.xy) > 16.0f) {\n"
    "        const float2 mid = float2(r) + 0.5f, off = bend(k, keys, mid - (1.0f - k.t) * v.xy, v.z, v.xy);\n"
    "        const float2 pb = mid - (1.0f - k.t) * v.xy - off, qb = pb * sc;\n"
    "        const float3 a = carried(cam_of(k, keys, CAM_B_A), float4(to_unit(pb, s), 1.0f, 1.0f / meters(k, max(v.z, 1e-9f))));\n"
    "        if (a.z > 0.1f) {\n"
    "            const float2 pa = to_pixel(a.xy / a.z, s), qa = pa * sc;\n"
    "            // (What stands still in the world alone, seen in both frames.)\n"
    "            if (length(pa - pb - v.xy) < 0.05f * length(v.xy) + 0.75f && all(qa >= 2.0f) && all(qb >= 2.0f) && all(qa < lim - 2.0f) && all(qb < lim - 2.0f)\n"
    "                && abs(rzA(int2(pa * sA / s)) - v.z / a.z) < 0.05f * v.z / a.z) {\n"
    "                const float3 w3 = float3(0.25f, 0.5f, 0.25f);\n"
    "                const float ya = dot(soft_of(k, frameA, qa), w3), yb = dot(soft_of(k, frameB, qb), w3);\n"
    "                if (min(ya, yb) > 5.0f && max(ya, yb) < 248.0f) {\n"
    "                    const float2 d = (qb - qa) * (10.8f / lim.y);\n"
    "                    const float e = log((yb + 2.0f) / (ya + 2.0f)), far = e * e * (1.0f / 0.09f), w = 1.0f / (1.0f + far * far * far);\n"
    "                    sum[0] = w * d.x * d.x; sum[1] = w * d.x * d.y; sum[2] = w * d.y * d.y; sum[3] = w * d.x * e; sum[4] = w * d.y * e;\n"
    "                }\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "    for (int j = 0; j < 5; ++j) {\n"
    "        const float all_ = simd_sum(sum[j]);\n"
    "        if (simd_is_first()) part[gang][j] = all_;\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (lane == 0u)\n"
    "        for (uint j = 0u; j < 5u; ++j) {\n"
    "            float all_ = part[0][j];\n"
    "            for (uint g = 1u; g < gangs; ++g) all_ += part[g][j];\n"
    "            keys[SLOPE_AT(k) + (group.y * SLOPE_W + group.x) * 8u + j] = as_type<uint>(all_);\n"
    "        }\n"
    "}\n"
    "// What few cells know comes from farther away, weakly: each grid of cells is made from one twice as fine, and gives it\n"
    "// back what it knows. One group of threads.\n"
    "#define SLOPE_X 16u\n"
    "#define SLOPE_Y 9u\n"
    "kernel void mvfg_slope_fill(uint lane [[thread_index_in_threadgroup]], constant K &kc [[buffer(0)]], device uint *keys [[buffer(1)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    const int2 SIZE[5] = { int2(SLOPE_W, SLOPE_H), int2(SLOPE_X, SLOPE_Y), int2(8, 5), int2(4, 3), int2(2, 2) };\n"
    "    const int AT[5] = { 0, 0, 144, 184, 196 };\n"
    "    const float SHARE[4] = { 0.125f, 0.375f, 0.375f, 0.125f };\n"
    "    threadgroup float cell[200][5];\n"
    "    device uint *own = keys + SLOPE_AT(k);\n"
    "    for (int l = 1; l < 5; ++l) {\n"
    "        const int2 n = SIZE[l], fine = SIZE[l - 1];\n"
    "        if (int(lane) < n.x * n.y) {\n"
    "            const int2 o = int2(int(lane) % n.x, int(lane) / n.x);\n"
    "            float sum[5] = { 0.0f, 0.0f, 0.0f, 0.0f, 0.0f };\n"
    "            for (int i = 0; i < 16; ++i) {\n"
    "                const int2 q = clamp(2 * o + int2(i & 3, i >> 2) - 1, int2(0), fine - 1);\n"
    "                const int at = q.y * fine.x + q.x;\n"
    "                const float w = SHARE[i & 3] * SHARE[i >> 2];\n"
    "                for (int j = 0; j < 5; ++j) sum[j] += w * (l == 1 ? as_type<float>(own[at * 8 + j]) : cell[AT[l - 1] + at][j]);\n"
    "            }\n"
    "            for (int j = 0; j < 5; ++j) cell[AT[l] + int(lane)][j] = sum[j];\n"
    "        }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    }\n"
    "    for (int l = 3; l > 0; --l) {\n"
    "        const int2 n = SIZE[l], wide = SIZE[l + 1];\n"
    "        if (int(lane) < n.x * n.y) {\n"
    "            const float2 at = clamp(0.5f * (float2(int(lane) % n.x, int(lane) / n.x) + 0.5f) - 0.5f, float2(0.0f), float2(wide) - 1.001f);\n"
    "            const int2 i = int2(at);\n"
    "            const float2 f = at - float2(i);\n"
    "            const int c = AT[l + 1] + i.y * wide.x + i.x;\n"
    "            for (int j = 0; j < 5; ++j)\n"
    "                cell[AT[l] + int(lane)][j] += 0.02f * mix(mix(cell[c][j], cell[c + 1][j], f.x), mix(cell[c + wide.x][j], cell[c + wide.x + 1][j], f.x), f.y);\n"
    "        }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    }\n"
    "    if (lane < SLOPE_X * SLOPE_Y) {\n"
    "        const float xx = cell[lane][0], xy = cell[lane][1], yy = cell[lane][2], xe = cell[lane][3], ye = cell[lane][4], more = 0.02f * (xx + yy) + 1e-5f;\n"
    "        const float a = xx + more, b = yy + more, f = 1.0f / (a * b - xy * xy);\n"
    "        own[lane * 8u + 5u] = as_type<uint>(clamp((xe * b - ye * xy) * f, -0.5f, 0.5f));\n"
    "        own[lane * 8u + 6u] = as_type<uint>(clamp((ye * a - xe * xy) * f, -0.5f, 0.5f));\n"
    "    }\n"
    "}\n"
    "// The slope at a place of the picture, for a hundredth of its height.\n"
    "static inline float2 slope_at(const K k, const device uint *keys, float2 p)\n"
    "{\n"
    "    const float2 at = clamp(p / float2(k.osz) * float2(SLOPE_X, SLOPE_Y) - 0.5f, float2(0.0f), float2(SLOPE_X, SLOPE_Y) - 1.001f);\n"
    "    const uint2 i = uint2(at);\n"
    "    const float2 f = at - float2(i);\n"
    "    const device uint *c = keys + SLOPE_AT(k) + (i.y * SLOPE_X + i.x) * 8u + 5u;\n"
    "#define SLOPE_OF(n) float2(as_type<float>(c[(n)]), as_type<float>(c[(n) + 1u]))\n"
    "    return mix(mix(SLOPE_OF(0u), SLOPE_OF(8u), f.x), mix(SLOPE_OF(SLOPE_X * 8u), SLOPE_OF(SLOPE_X * 8u + 8u), f.x), f.y);\n"
    "}\n"
    "// What a sample taken at q is multiplied by at p.\n"
    "static inline float lit_by(const K k, float2 slope, float2 p, float2 q) { return clamp(dot(slope, p - q) * (10.8f / float(k.osz.y)), -0.6f, 0.6f); } // (its logarithm)\n"
    "static inline float lit_for(const K k, float2 slope, float2 p, float2 q) { return exp(lit_by(k, slope, p, q)); }\n"
    "#endif\n"
    "static inline void resolve_body(const K k, uint2 gid, const device uint *keys, T frameA, T frameB, T depthB, T mvB,\n"
    "                                T depthA, T mvA, T lvl0, texture2d<float, access::write> outImg)\n"
    "{\n"
    "    const float t = k.t;\n"
    "    const int2 p = int2(gid);\n"
    "    if (p.x >= int(k.osz.x) || p.y >= int(k.osz.y))\n"
    "        return;\n"
    "#if ROAD_FG\n"
    "    if (p.y >= int(k.osz.y / 2u) && made_at(k, keys, p)) // (the bare road is there)\n"
    "        return;\n"
    "#endif\n"
    "#if FILL_FG\n"
    "    if (keys[CUT_AT(k) + 2] * 100u < keys[CUT_AT(k)] * uint(CUT_PCT)) {\n"
    "        outImg.write(frameB.read(uint2(p)), uint2(p));\n"
    "        return;\n"
    "    }\n"
    "#endif\n"
    "    const float2 sc = float2(k.osz) / float2(k.rsz);\n"
    "    const float2 scA = float2(k.osz) / float2(k.rszA);\n"
    "    // Sample A on its own grid, but compare and iterate motion in B render pixels.\n"
    "    const float2 aToB = all(k.rszA == k.rsz) ? float2(1.0f) : scA / sc;\n"
    "    const int2 r = clamp(int2(float2(p) / sc), int2(0, 0), int2(k.rsz) - 1);\n"
    "    float4 v = lvl0.read(uint2(r));\n"
    "    if (v.w < 0.5f)\n"
    "        v = float4(mB(r), rzB(r), 1.0f);\n"
    "#if FILL_FG\n"
    "    // Identical clear depth can pass the cut test even when a new loading\n"
    "    // panel replaces the previous one. Only switch high-contrast pixels.\n"
    "    // Keep normal blends in fades, 3D scenes and moving backgrounds.\n"
    "    if (v.z == 0.0f && all(v.xy == 0.0f) && (k.flags & F_HDR) == 0u &&\n"
    "        keys[CUT_AT(k)] && (keys[CUT_AT(k) + 3] & 0x80000000u) == 0u) {\n"
    "        const float4 newer = frameB.read(gid);\n"
    "        if (any(abs(frameA.read(gid).rgb - newer.rgb) > 0.35f)) {\n"
    "            outImg.write(newer, gid);\n"
    "            return;\n"
    "        }\n"
    "    }\n"
    "#endif\n"
    "    bool hole = KEY_OF(keys[uint(r.y) * k.rsz.x + uint(r.x)]) == 0u;\n"
    "    bool offB = false, stood = false;\n"
    "    float2 off = float2(0.0f); // how far its bend takes the point from the middle of its straight way\n"
    "#if CAMERA_FG\n"
    "    // A gap that a still point of A reaches is that point: its place is known, nothing is searched for.\n"
    "    if (hole || (LEFT_FG && keys[KEYS_A(k) + uint(r.y) * k.rsz.x + uint(r.x)] != 0u)) {\n"
    "        const uint at = KEYS_A(k) + uint(r.y) * k.rsz.x + uint(r.x);\n"
    "        hole = true;\n"
    "        if (keys[at] != 0u) {\n"
    "            const uint src = keys[at + k.rsz.x * k.rsz.y] & 0x0fffffffu;\n"
    "            const int2 o = int2(src % k.rszA.x, src / k.rszA.x);\n"
    "            float4 va; float2 pos, bent;\n"
    "            if (still_in_a(k, keys, depthA, mvA, o, va, pos, bent)) {\n"
    "                v = va;\n"
    "                off = bent;\n"
    "                stood = true;\n"
    "            }\n"
    "        }\n"
    "    } else {\n"
    "        const float2 at = (float2(p) + 0.5f) / sc - (1.0f - t) * v.xy;\n"
    "        off = bend(k, keys, at, v.z, v.xy);\n"
    "        if (dot(off, off) > 4.0f)\n"
    "            off = bend(k, keys, at - off, v.z, v.xy);\n"
    "    }\n"
    "#endif\n"
    "    if (hole && !stood && (k.flags & F_NOCORE) == 0u) {\n"
    "        float2 M = v.xy;\n"
    "        const float2 pr = (float2(p) + 0.5f) / sc, rlim = float2(k.rsz);\n"
    "        for (int it = 0; it < 4 && !offB; ++it) {\n"
    "            const float2 d = (1.0f - t) * M;\n"
    "            float2 q = pr - d;\n"
    "            const bool out_ = !(all(q >= float2(0.0f, 0.0f)) && all(q < rlim));\n"
    "            if (out_) {\n"
    "                float s = 1.0f;\n"
    "                if (q.x < 0.5f)\n"
    "                    s = min(s, (pr.x - 0.5f) / max(d.x, 1e-3f));\n"
    "                if (q.x > rlim.x - 0.5f)\n"
    "                    s = min(s, (pr.x - (rlim.x - 0.5f)) / min(d.x, -1e-3f));\n"
    "                if (q.y < 0.5f)\n"
    "                    s = min(s, (pr.y - 0.5f) / max(d.y, 1e-3f));\n"
    "                if (q.y > rlim.y - 0.5f)\n"
    "                    s = min(s, (pr.y - (rlim.y - 0.5f)) / min(d.y, -1e-3f));\n"
    "                q = pr - max(s, 0.0f) * d;\n"
    "            }\n"
    "            const int2 iq = clamp(int2(q), int2(0, 0), int2(k.rsz) - 1);\n"
    "            const float2 n = mB(iq);\n"
    "            if (out_ && length(n - M) < 0.25f * length(M) + 2.0f) {\n"
    "                offB = true;\n"
    "                v.xyz = float3(n, rzB(iq));\n"
    "            }\n"
    "            M = n;\n"
    "        }\n"
    "    }\n"
    "    if (hole && !stood && !offB && (k.flags & (F_NOGAP | F_RESET_A)) == 0u) {\n"
    "        float2 cm = v.xy;\n"
    "        float3 best = v.xyz, near_ = v.xyz;\n"
    "        float best_z = -1.0f, near_r = 1e30f;\n"
    "#if EDGE_FG\n"
    "        float near_z = -1.0f;\n"
    "#endif\n"
    "        for (int it = 0; it < 5; ++it) {\n"
    "            const float2 q = ((float2(p) + 0.5f) / sc + t * cm) * (sc / scA);\n"
    "            const bool in_ = all(q >= float2(0.0f, 0.0f)) && all(q < float2(k.rszA));\n"
    "            const int2 iq = clamp(int2(q), int2(0, 0), int2(k.rszA) - 1);\n"
    "            const float2 am = mA(iq) * aToB;\n"
    "            const float ad = rzA(iq);\n"
    "            const float rr = length(am - cm);\n"
    "#if EDGE_FG\n"
    "            // Where nothing fits, the steps go to and fro between two answers that miss each\n"
    "            // other by the same length, and rounding chose between them from pixel to pixel: a\n"
    "            // checkerboard of both. Of two that fit about as badly the farther is taken: what\n"
    "            // is uncovered lies behind.\n"
    "            const float zn = meters(k, ad);\n"
    "            if (in_ && (rr < 0.667f * near_r || (rr < 1.5f * near_r && zn > near_z))) {\n"
    "                near_r = min(near_r, rr);\n"
    "                near_z = zn;\n"
    "                near_ = float3(cm, ad);\n"
    "            }\n"
    "#else\n"
    "            if (in_ && rr < near_r) {\n"
    "                near_r = rr;\n"
    "                near_ = float3(cm, ad);\n"
    "            }\n"
    "#endif\n"
    "            if (in_ && rr < max(2.0f, 0.25f * length(cm)) && meters(k, ad) > best_z) {\n"
    "                best_z = meters(k, ad);\n"
    "                best = float3(cm, ad);\n"
    "            }\n"
    "            cm = am;\n"
    "        }\n"
    "        v.xyz = best_z >= 0.0f ? best : near_;\n"
    "    }\n"
    "    const float2 m = v.xy * sc;\n"
    "    const float2 c = float2(p) + 0.5f;\n"
    "    const float2 qA = c + t * m - off * sc;\n"
    "    const float2 qB = c - (1.0f - t) * m - off * sc;\n"
    "    float4 cA = bilinear(k, frameA, qA), cB = bilinear(k, frameB, qB);\n"
    "    const float3 backdropB = cB.rgb;\n"
    "#if HALO_FG\n"
    "    // Matching strands and highlights can differ after the lighting adjustment.\n"
    "    const bool differentTaps = any(abs(cA.rgb - cB.rgb) > 8.0f);\n"
    "#endif\n"
    "#if SLOPE_FG\n"
    "    const float2 slope = dot(m, m) > 16.0f ? slope_at(k, keys, c) : float2(0.0f);\n"
    "    const float gainA = lit_for(k, slope, c, qA), gainB = lit_for(k, slope, c, qB);\n"
    "    cA.rgb = min(cA.rgb * gainA, 255.0f);\n"
    "    cB.rgb = min(cB.rgb * gainB, 255.0f);\n"
    "#endif\n"
    "    const float2 lim = float2(k.osz);\n"
    "    const bool inA = all(qA >= float2(0.0f, 0.0f)) && all(qA < lim);\n"
    "    const bool inB = all(qB >= float2(0.0f, 0.0f)) && all(qB < lim);\n"
    "    bool visA = inA;\n"
    "    float2 crossA = float2(0.0f);\n"
    "    float softA = 1.0f;\n"
    "    float2 mA_land = float2(1e4f, 1e4f);\n"
    "    bool validA = false;\n"
    "    const bool visB0 = !hole && inB;\n"
    "    if (visA) {\n"
    "        const int2 ra = clamp(int2(qA / scA), int2(0, 0), int2(k.rszA) - 1);\n"
    "        mA_land = older_motion(k, mvA, ra, validA) * aToB;\n"
    "        float4 discardA;\n"
    "        crossA = cross_of(k, depthA, k.rszA, ra, discardA);\n"
    "        const float zA = meters(k, crossA.x), zP = meters(k, v.z);\n"
    "        const float far_k = (k.flags & F_NOCORE) == 0u ? length(m) / 150.0f : 0.0f;\n"
    "        visA = stood || (zA > zP * 0.97f - 0.05f && zA < zP * (1.3f + far_k) + 1.0f);\n"
    "        if (visA && visB0) {\n"
    "            const float lim_m = max(4.0f, 0.6f * length(v.xy));\n"
    "            softA = 1.0f - saturate((length(mA_land - v.xy) - lim_m) / (0.5f * lim_m));\n"
    "        }\n"
    "    }\n"
    "    bool visB = visB0, silhouette = false, pair_depth = false, rejected_flank = false;\n"
    "    if (visA && visB && (k.flags & F_NOFRINGE) == 0u) {\n"
    "        const float zE = meters(k, v.z);\n"
    "#if HALO_FG\n"
    "        const float zN = zE * 0.8f - 0.1f, limit = zN > 0.0f ? rz_at(k, zN) : 1e30f;\n"
    "        float4 neighbors;\n"
    "        const float2 crossB = cross_of(k, depthB, k.rsz, int2(qB / sc), neighbors);\n"
    "        const bool eA = crossA.y > limit;\n"
    "        pair_depth = !eA && crossB.y <= limit && max(abs(crossA.x - v.z), abs(crossB.x - v.z)) < 0.1f * v.z;\n"
    "        // Dilation can carry a moving silhouette one texel into the background. Use A alone\n"
    "        // only where its motion and depth agree and a neighbor in B confirms the foreground.\n"
    "        // The four-pixel tolerance in softA can admit a stationary or opposing surface.\n"
    "        silhouette = !eA && validA && crossB.x < 0.65f * v.z && crossB.y > 0.9f * v.z && crossB.y <= limit &&\n"
    "            abs(crossA.x - v.z) < 0.1f * v.z && softA > 0.75f && zE < 12.0f && dot(v.xy, v.xy) > 4.0f &&\n"
    "            dot(mA_land, v.xy) > 0.25f * dot(v.xy, v.xy) && any(abs(cA.rgb - cB.rgb) > 24.0f);\n"
    "        // Motion dilation searches two texels away. A lone nearer neighbor may be\n"
    "        // a different limb crossing in the opposite direction. It cannot confirm A.\n"
    "        if (silhouette) {\n"
    "            const float nearZ = 0.9f * v.z;\n"
    "            const int dx = int(neighbors.z > nearZ) - int(neighbors.x > nearZ);\n"
    "            const int dy = int(neighbors.w > nearZ) - int(neighbors.y > nearZ);\n"
    "            const uint n = uint(neighbors.x > nearZ) + uint(neighbors.y > nearZ) +\n"
    "                           uint(neighbors.z > nearZ) + uint(neighbors.w > nearZ);\n"
    "            if (n == 1u) {\n"
    "                const float2 adjacent = mB((int2(qB / sc) + int2(dx, dy)));\n"
    "                silhouette = dot(adjacent, v.xy) > 0.25f * dot(v.xy, v.xy);\n"
    "                rejected_flank = !silhouette && (k.flags & F_PLANE) == 0u;\n"
    "            }\n"
    "        }\n"
    "        const bool eB = crossB.y > limit || silhouette;\n"
    "#else\n"
    "        const bool eA = near_edge(k, depthA, k.rszA, int2(qA / scA), zE);\n"
    "        const bool eB = near_edge(k, depthB, k.rsz, int2(qB / sc), zE);\n"
    "#endif\n"
    "        if (eA && !eB)\n"
    "            visA = false;\n"
    "        else if (eB && !eA)\n"
    "            visB = false;\n"
    "    }\n"
    "    // A motion confidence is relative to B. It cannot re-admit a rejected B edge.\n"
    "    if (visA && !visB) softA = 1.0f;\n"
    "    bool filled = false;\n"
    "    float4 fill = float4(0.0f);\n"
    "#if FILL_FG\n"
    "    if (!visA && !visB && !filled) {\n"
    "        // Prefer the nearest ring with a depth-consistent background sample.\n"
    "        const int2 D4[4] = { int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1) };\n"
    "        float bz = -1.0f;\n"
    "        float2 bm = float2(0.0f), bo = float2(0.0f);\n"
    "        bool bA = false, bB = false;\n"
    "        for (int rad = 2; rad <= 16 && bz < 0.0f; rad <<= 1)\n"
    "            for (int i = 0; i < 4; ++i) {\n"
    "                const int2 q = r + D4[i] * rad;\n"
    "                if (any(q < int2(0)) || any(q >= int2(k.rsz)) || KEY_OF(keys[uint(q.y) * k.rsz.x + uint(q.x)]) == 0u)\n"
    "                    continue;\n"
    "                const float4 n = lvl0.read(uint2(q));\n"
    "                const float zn = meters(k, n.z);\n"
    "                if (n.w < 0.5f || zn <= bz)\n"
    "                    continue;\n"
    "#if CAMERA_FG\n"
    "                const float2 no = bend(k, keys, (float2(p) + 0.5f) / sc - (1.0f - t) * n.xy, n.z, n.xy) * sc;\n"
    "#else\n"
    "                const float2 no = float2(0.0f);\n"
    "#endif\n"
    "                const float2 nm = n.xy * sc, nA = c + t * nm - no, nB = c - (1.0f - t) * nm - no;\n"
    "                bool okA = all(nA >= float2(0.0f)) && all(nA < lim), okB = all(nB >= float2(0.0f)) && all(nB < lim);\n"
    "                if (okA) {\n"
    "                    const float z = meters(k, rzA(int2(nA / scA)));\n"
    "                    okA = z > zn * 0.9f - 0.1f && z < zn * 1.3f + 1.0f;\n"
    "                }\n"
    "                if (okB) {\n"
    "                    const float z = meters(k, rzB(int2(nB / sc)));\n"
    "                    okB = z > zn * 0.9f - 0.1f && z < zn * 1.3f + 1.0f;\n"
    "                }\n"
    "                if (okA || okB) {\n"
    "                    bz = zn;\n"
    "                    bm = nm;\n"
    "                    bo = no;\n"
    "                    bA = okA;\n"
    "                    bB = okB;\n"
    "                }\n"
    "            }\n"
    "        if (bz >= 0.0f) {\n"
    "            const float4 fA = bA ? bilinear(k, frameA, c + t * bm - bo) : float4(0.0f);\n"
    "            const float4 fB = bB ? bilinear(k, frameB, c - (1.0f - t) * bm - bo) : float4(0.0f);\n"
    "            fill = bA && bB ? mix(fA, fB, t) : bA ? fA : fB;\n"
    "            filled = true;\n"
    "        } else if (inA || inB) {\n"
    "            const float za = inA ? meters(k, rzA(int2(qA / scA))) : -1.0f, zb = inB ? meters(k, rzB(int2(qB / sc))) : -1.0f;\n"
    "            fill = za >= zb ? cA : cB;\n"
    "            filled = true;\n"
    "        }\n"
    "    }\n"
    "#endif\n"
    "    const float few = (k.flags & F_NOCORE) == 0u ? 200.0f : 48.0f;\n"
    "    const float fA = saturate(min(min(qA.x, lim.x - qA.x), min(qA.y, lim.y - qA.y)) / few);\n"
    "    const float fB = saturate(min(min(qB.x, lim.x - qB.x), min(qB.y, lim.y - qB.y)) / few);\n"
    "    float glow = 0.0f;\n"
    "#if CAMERA_FG && !HALO_FG\n"
    "    // Beside a gap that A alone shows, B's picture holds the glow and the blur of what stood there. It would end in a\n"
    "    // line at the gap: the closer to it, the less B counts.\n"
    "    if (visA && visB && dot(v.xy, v.xy) > 16.0f && any(abs(cA.rgb - cB.rgb) > 4.0f)) {\n"
    "        const float2 way = normalize(v.xy);\n"
    "        for (int i = 0; i < 4 && glow == 0.0f; ++i) {\n"
    "            const int2 d = int2(round(way * (2.8f + 3.5f * float(i))));\n"
    "            for (int side = -1; side <= 1; side += 2) {\n"
    "                const int2 q = r + d * side;\n"
    "                if (any(q < int2(0)) || any(q >= int2(k.rsz)))\n"
    "                    continue;\n"
    "                const uint at = uint(q.y) * k.rsz.x + uint(q.x);\n"
    "                if (KEY_OF(keys[at]) == 0u && keys[KEYS_A(k) + at] != 0u)\n"
    "                    glow = 0.95f * (1.0f - 0.25f * float(i));\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "#endif\n"
    "    float shA = visA ? (1.0f - t) * softA * max(fA, 0.02f) : 0.0f;\n"
    "    float shB = visB ? t * max(fB, 0.02f) * (1.0f - glow) : 0.0f;\n"
    "#if HALO_FG\n"
    "    // (Of two samples the one that the edge of a fast thing does not touch.)\n"
    "    const uint edge = keys[uint(r.y) * k.rsz.x + uint(r.x)] >> 16;\n"
    "    if (edge >= 4096u && visA && visB) {\n"
    "        const float hA = 0.5f * float(popcount((edge >> 12) & 3u)), hB = 0.5f * float(popcount(edge >> 14));\n"
    "        shA *= 1.0f - saturate(hA - hB) * 0.999f;\n"
    "        shB *= 1.0f - saturate(hB - hA) * 0.999f;\n"
    "    }\n"
    "#endif\n"
    "    const float wNone = inA != inB ? (inA ? 1.0f : 0.0f) : 1.0f - t;\n"
    "    const float wA = (shA + shB) > 0.0f ? shA / (shA + shB) : wNone;\n"
    "    float4 o = filled ? fill : cA * wA + cB * (1.0f - wA);\n"
    "#if DETAIL_FG\n"
    "    if (!filled && (visA || visB))\n"
    "        o.rgb = clamp(crisp(k, frameA, frameB, qA, qB, cA.rgb, cB.rgb, gainA, gainB, wA), 0.0f, 255.0f);\n"
    "#endif\n"
    "#if CAMERA_FG\n"
    "    // A narrow gap between points of B, a hole in moving leaves say: what belongs there was hidden in both frames, or\n"
    "    // stood in the blur of an edge. It is kept within the colours on its two sides, or it is a chip in the picture.\n"
    "    // A place that A shows has colours of its own, unless its sides are so fast that their blur is wider than the gap.\n"
    "    if (hole) {\n"
    "        const int WIDE = 24;\n"
    "        int width = WIDE;\n"
    "        int2 along = int2(0), sides = int2(0);\n"
    "        for (int axis = 0; axis < 2; ++axis) {\n"
    "            if (stood && (axis == 0) != (abs(v.x) >= abs(v.y)))\n"
    "                continue;\n"
    "            const int2 d = axis == 0 ? int2(1, 0) : int2(0, 1);\n"
    "            int2 got = int2(0);\n"
    "            for (int side = 0; side < 2; ++side)\n"
    "                for (int far = 1; got[0] + far < width; far += far < 4 ? 1 : 2) {\n"
    "                    const int2 q = r + d * (side == 0 ? -far : far);\n"
    "                    if (any(q < int2(0)) || any(q >= int2(k.rsz)))\n"
    "                        break;\n"
    "                    if (KEY_OF(keys[uint(q.y) * k.rsz.x + uint(q.x)]) != 0u) {\n"
    "                        got[side] = far;\n"
    "                        break;\n"
    "                    }\n"
    "                }\n"
    "            if (got[0] > 0 && got[1] > 0) {\n"
    "                width = got[0] + got[1];\n"
    "                along = d;\n"
    "                sides = got;\n"
    "            }\n"
    "        }\n"
    "        if (width < WIDE) {\n"
    "            const int2 last = int2(k.rsz) - 1;\n"
    "            const float4 l = lvl0.read(uint2(clamp(r - along * sides[0], int2(0), last))), h = lvl0.read(uint2(clamp(r + along * sides[1], int2(0), last)));\n"
    "            bool within = !stood || 0.25f * min(length(l.xy), length(h.xy)) >= float(width);\n"
    "#if HALO_FG\n"
    "            // (A side that lies farther back than the place itself is no side of it.)\n"
    "            within = within && (!stood || max(meters(k, l.z), meters(k, h.z)) < 1.25f * meters(k, v.z) + 0.5f);\n"
    "#endif\n"
    "            if (within) {\n"
    "                const float4 back = meters(k, l.z) > meters(k, h.z) ? l : h;\n"
    "                const float2 way = stood ? off : bend(k, keys, (float2(p) + 0.5f) / sc - (1.0f - t) * back.xy, back.z, back.xy);\n"
    "                float3 lo = float3(1e6f), hi = float3(-1e6f);\n"
    "                for (int i = 0; i < 4; ++i) {\n"
    "                    const int2 q = clamp(r + along * (i < 2 ? -(sides[0] + 2 * i) : sides[1] + 2 * i - 4), int2(0), last);\n"
    "                    if (KEY_OF(keys[uint(q.y) * k.rsz.x + uint(q.x)]) == 0u)\n"
    "                        continue;\n"
    "                    const float4 n = lvl0.read(uint2(q));\n"
    "                    const float3 x = bilinear(k, frameB, (float2(q) + 0.5f - (1.0f - t) * n.xy - way) * sc).rgb;\n"
    "                    lo = min(lo, x);\n"
    "                    hi = max(hi, x);\n"
    "                }\n"
    "                o.rgb = clamp(o.rgb, lo - 8.0f, hi + 8.0f);\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "#endif\n"
    "#if HALO_FG > 1\n"
    "    // Beside such a thing at the time made its own edge belongs, as the two pictures show it there: without it the picture\n"
    "    // changes from the thing to what lies behind it in steps as large as the points of the depth.\n"
    "    if ((edge & 4095u) != 0u) {\n"
    "        const float2 at = (float2(p) + 0.5f) / sc, seat = float2(r) + 0.5f, way = rushing(k, keys, seat);\n"
    "        const float zP = meters(k, v.z) * 0.8f - 0.1f;\n"
    "        float4 thing = float4(0.0f);\n"
    "        float much = 0.0f;\n"
    "        for (int side = 0; side < 2; ++side) {\n"
    "            const uint far = (edge >> (HALO_FAR * side)) & 63u;\n"
    "            if (far == 0u)\n"
    "                continue;\n"
    "            for (int i = max(int(ctz(far)), 1); i <= int(ctz(far)) + 2; ++i) { // (give or take a pixel)\n"
    "                const int2 q = int2(floor(seat + way * float(side == 0 ? i : -i)));\n"
    "                if (any(q < int2(0)) || any(q >= int2(k.rsz)))\n"
    "                    break;\n"
    "                const float4 n = lvl0.read(uint2(q));\n"
    "                if (n.w >= 0.5f && meters(k, n.z) < zP) {\n"
    "                    const float away = abs(dot(at - float2(q) - 0.5f, way)) - 0.5f;\n"
    "                    const float w = length(n.xy - v.xy) > 4.0f ? 1.0f - smoothstep(0.0f, HALO_OF(length(n.xy)) + 0.5f, away) : 0.0f;\n"
    "                    if (w > much) { much = w; thing = n; }\n"
    "                    break;\n"
    "                }\n"
    "            }\n"
    "        }\n"
    "        if (much > 0.0f) {\n"
    "            const float2 no = bend(k, keys, at - (1.0f - t) * thing.xy, thing.z, thing.xy) * sc, tm = thing.xy * sc;\n"
    "            const float2 eA = c + t * tm - no, eB = c - (1.0f - t) * tm - no;\n"
    "            const float zt = meters(k, thing.z) * 0.95f - 0.05f;\n"
    "            float gA = saturate(min(min(eA.x, lim.x - eA.x), min(eA.y, lim.y - eA.y)) / few), gB = saturate(min(min(eB.x, lim.x - eB.x), min(eB.y, lim.y - eB.y)) / few);\n"
    "            gA = all(eA >= 0.0f) && all(eA < lim) && meters(k, rzA(int2(eA / scA))) > zt ? (1.0f - t) * max(gA, 0.02f) : 0.0f;\n"
    "            gB = all(eB >= 0.0f) && all(eB < lim) && meters(k, rzB(int2(eB / sc))) > zt ? t * max(gB, 0.02f) : 0.0f;\n"
    "            if (gA + gB > 0.0f) {\n"
    "                const float3 xA = min(bilinear(k, frameA, eA).rgb * lit_for(k, slope, c, eA), 255.0f), xB = min(bilinear(k, frameB, eB).rgb * lit_for(k, slope, c, eB), 255.0f);\n"
    "                o.rgb = mix(o.rgb, (xA * gA + xB * gB) / (gA + gB), much);\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "#endif\n"
    "#if HALO_FG\n"
    "    // A dilated foreground vector can land on the wall in both frames. Carry the wall by\n"
    "    // its own motion only with agreeing wall samples or motion and a single clear view.\n"
    "    // A nearby wall can pass A's speed-dependent depth tolerance. If A still\n"
    "    // counts, require both measured vectors to identify the same moving wall.\n"
    "    if (inA && visB && (k.flags & F_NOFRINGE) == 0u && crossA.x > 0.0f &&\n"
    "        crossA.x < 0.8f * v.z && meters(k, v.z) < 12.0f && dot(v.xy, v.xy) > 4.0f && differentTaps) {\n"
    "        const int2 rb = int2(qB / sc);\n"
    "        const float back = rzB(rb);\n"
    "        bool valid;\n"
    "        const float2 bg = mT(k, mvB, rb, k.rsz, k.vscale, valid);\n"
    "        const bool sameFlow = validA && dot(mA_land - bg, mA_land - bg) < 4.0f;\n"
    "        if (valid && back > 0.0f && back < 0.8f * v.z && abs(crossA.x - back) < 0.12f * back &&\n"
    "            (sameFlow || (!visA && max(crossA.x, back) < 0.65f * v.z)) && dot(bg - v.xy, bg - v.xy) > 4.0f) {\n"
    "            const float2 ax = c + t * bg * sc, bx = c - (1.0f - t) * bg * sc;\n"
    "            if (all(min(ax, bx) >= float2(0.0f)) && all(max(ax, bx) < lim)) {\n"
    "                const float za = rzA(int2(ax / scA)), zb = rzB(int2(bx / sc));\n"
    "                const bool seesA = abs(za - back) < 0.12f * back, seesB = abs(zb - back) < 0.12f * back;\n"
    "                if (seesA && seesB) {\n"
    "                    const float3 previous = bilinear(k, frameA, ax).rgb, current = bilinear(k, frameB, bx).rgb;\n"
    "                    if (all(abs(previous - current) < 8.0f)) o.rgb = current;\n"
    "                } else if (sameFlow) {\n"
    "                    if (seesA && zb > 0.9f * v.z) o.rgb = bilinear(k, frameA, ax).rgb;\n"
    "                    else if (seesB && za > 0.9f * v.z) o.rgb = bilinear(k, frameB, bx).rgb;\n"
    "                }\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "#endif\n"
    "    const float4 b0 = fetch(k, frameB, p);\n"
    "#if CAMERA_FG && HALO_FG && LEFT_FG && UNCOVER_FG\n"
    "    // A gap without a projected surface can borrow a post racing out of the frame.\n"
    "    // Discard this single tap when both local views and the far tap agree.\n"
    "    if (hole && !stood && !visB && inA && k.flags == (F_DEPTH_INVERTED | F_PLANE) && all(k.rszA == k.rsz) &&\n"
    "        dot(v.xy, v.xy) > 1024.0f && any(abs(o.rgb - b0.rgb) > 24.0f) && all(abs(cB.rgb - b0.rgb) < 6.0f)) {\n"
    "        const float d = rzB(r);\n"
    "        // Keep a one-texel margin along the motion axis on both projection grids.\n"
    "        const int2 axis = abs(v.x) >= abs(v.y) ? int2(1, 0) : int2(0, 1);\n"
    "        const int2 lo = max(int2(0), r - axis), hi = min(int2(k.rsz) - 1, r + axis);\n"
    "        const uint l = uint(lo.y) * k.rsz.x + uint(lo.x), h = uint(hi.y) * k.rsz.x + uint(hi.x);\n"
    "        if (crossA.x > 1.15f * d && d > 0.0f && abs(rzA(r) - d) < 0.05f * d &&\n"
    "            all(abs(fetch(k, frameA, p).rgb - b0.rgb) < 3.0f) &&\n"
    "            (KEY_OF(keys[l]) | KEY_OF(keys[h]) | keys[KEYS_A(k) + l] | keys[KEYS_A(k) + h]) == 0u)\n"
    "            o.rgb = b0.rgb;\n"
    "    }\n"
    "#endif\n"
    "    // Above the midpoint the separate HUD has no text in the picture, and\n"
    "    // neither ground probe applies. Keep edge pans on the full path.\n"
    "    if ((k.flags & F_PLANE) != 0u && r.y < int(k.rsz.y / 2u) && !offB) {\n"
    "#if STABLE_FG\n"
    "        if (!inA && !inB && !filled) o = b0;\n"
    "#endif\n"
    "        outImg.write(out_of(k, o.rgb, b0.a), uint2(p));\n"
    "        return;\n"
    "    }\n"
    "    const float dA0 = rzA(int2(float2(p) / scA)), dB0 = rzB(r);\n"
    "    const float4 a0 = fetch(k, frameA, p);\n"
    "    const float3 dd = abs(a0.rgb - b0.rgb);\n"
    "    const float du = max(dd.r, max(dd.g, dd.b));\n"
    "    const float z0 = min(meters(k, dA0), meters(k, dB0));\n"
    "#if FILL_FG\n"
    "    // Preserve the existing low-contrast shading and static text path.\n"
    "    const bool dynamic = du > 24.0f;\n"
    "#if EDGE_FG\n"
    "    // The rules for still parts blend in over a band instead of switching at one value: at a\n"
    "    // soft edge that value was crossed to and fro from pixel to pixel.\n"
    "    const float dynk = saturate((du - 18.0f) / 12.0f);\n"
    "#endif\n"
    "    const bool over = dynamic && !filled && !hole && (visA || visB) && meters(k, v.z) < z0 * 0.9f && scene_moves(k, frameA, frameB, mvB, mvA, p, a0.rgb, b0.rgb) > 0.8333f;\n"
    "#else\n"
    "    const bool dynamic = false;\n"
    "    const bool over = false;\n"
    "#endif\n"
    "    // Where both frames show the same at a place, that can be a still part of the picture (text of the HUD, the\n"
    "    // shadow of the camera's own car), or two parts of the scenery that are alike, and something between them that\n"
    "    // has just passed. With the HUD on a plane of its own only the shadow is left: on the road close to the camera,\n"
    "    // and not while the camera turns as fast as no car does.\n"
    "    bool rest = true;\n"
    "    if ((k.flags & F_PLANE) != 0u) {\n"
    "        rest = false;\n"
    "        if (r.y > int(k.rsz.y / 2u) && z0 < 15.0f) {\n"
    "            const float d = dB0, up = rzB(r - int2(0, 4)), down = rzB(r + int2(0, 4)), fall = (down - up) / (8.0f * max(d, 1e-9f));\n"
    "            rest = fall > 0.001f && fall < 0.04f && abs(up + down - 2.0f * d) < 0.02f * d;\n"
    "#if CAMERA_FG\n"
    "            rest = rest && as_type<float>(keys[CAM_AT(k) + CAM_TURN]) < 0.09f;\n"
    "#endif\n"
    "        }\n"
    "    }\n"
    "    if ((k.flags & F_NOSHADE) == 0u && rest && !filled && !over && !stood) {\n"
    "        bool want = false;\n"
    "        float kdis = 1.0f;\n"
    "        if (visA && visB && wA > 0.05f && wA < 0.95f && (k.flags & (F_NOCORE | F_NOBOTH)) == 0u) {\n"
    "            const float3 dw3 = abs(cA.rgb - cB.rgb);\n"
    "            kdis = saturate((max(dw3.r, max(dw3.g, dw3.b)) - 10.0f) / 10.0f);\n"
    "            if (min(fA, fB) < 1.0f)\n"
    "                kdis = max(kdis, saturate((abs(wA - 0.5f) * 2.0f - 0.1f) / 0.8f));\n"
    "            want = kdis > 0.0f;\n"
    "        } else if (wA <= 0.05f && !hole && inA && inB)\n"
    "#if FILL_FG && EDGE_FG\n"
    "        {\n"
    "            want = dynk < 1.0f && length(mA_land) * sc.x < 16.0f;\n"
    "            kdis = 1.0f - dynk;\n"
    "        }\n"
    "#else\n"
    "            want = !dynamic && length(mA_land) * sc.x < 16.0f;\n"
    "#endif\n"
    "        else if (wA >= 0.95f && hole && inA) {\n"
    "            want = !inB;\n"
    "            if (inB) {\n"
    "                const float2 mBq = mB(int2(qB / sc));\n"
    "                want = length(mBq - v.xy) < 0.35f * length(v.xy) + 2.0f;\n"
    "                if (!want && (k.flags & F_NOCORE) == 0u) {\n"
    "                    const float2 u = c - (1.0f - t) * mBq * sc;\n"
    "                    want = !(all(u >= float2(0.0f, 0.0f)) && all(u < lim));\n"
    "                }\n"
    "            }\n"
    "        }\n"
    "#if FILL_FG && EDGE_FG\n"
    "        if (want && dynk > 0.0f) {\n"
    "            kdis *= 1.0f - dynk * scene_moves(k, frameA, frameB, mvB, mvA, p, a0.rgb, b0.rgb);\n"
    "            want = kdis > 0.0f;\n"
    "        }\n"
    "#elif FILL_FG\n"
    "        if (want && dynamic) {\n"
    "            kdis *= 1.0f - scene_moves(k, frameA, frameB, mvB, mvA, p, a0.rgb, b0.rgb);\n"
    "            want = kdis > 0.0f;\n"
    "        }\n"
    "#endif\n"
    "        if (want) {\n"
    "            const float3 A0 = lp5(k, frameA, float2(p)), B0 = lp5(k, frameB, float2(p));\n"
    "            const float3 d0 = abs(A0 - B0);\n"
    "            const float kst = kdis * (1.0f - saturate((max(d0.r, max(d0.g, d0.b)) - 6.0f) / 6.0f));\n"
    "            if (kst > 0.0f && (k.flags & F_NOCORE) == 0u)\n"
    "                o.rgb = mix(o.rgb, a0.rgb * (1.0f - t) + b0.rgb * t, kst);\n"
    "            else if (kst > 0.0f) {\n"
    "                const float3 Aw = lp5(k, frameA, qA), Bw = lp5(k, frameB, qB);\n"
    "                o.rgb = clamp(o.rgb + kst * ((A0 * (1.0f - t) + B0 * t) - (Aw * wA + Bw * (1.0f - wA))), 0.0f, 255.0f);\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "    if (offB && inA && length(mA_land) * sc.x < 24.0f && length(mA_land - v.xy) > 0.6f * length(v.xy)) {\n"
    "        // Missing A motion is not a measured stop. A pan can move this surface\n"
    "        // out of B while A still gives the true midpoint near the screen edge.\n"
    "        bool pan = !validA && visA && (k.flags & F_PLANE) != 0u && abs(crossA.x - v.z) < 0.1f * v.z &&\n"
    "            abs(dB0 - v.z) < 0.1f * v.z;\n"
    "        if (pan) {\n"
    "            const float2 mv = mB(r);\n"
    "            pan = dot(mv - v.xy, mv - v.xy) < 0.04f * dot(v.xy, v.xy);\n"
    "        }\n"
    "        if (!pan) o = a0 * (1.0f - t) + b0 * t;\n"
    "    }\n"
    "    const bool thin = visA && visB && z0 > 15.0f && meters(k, v.z) < z0 * 0.9f;\n"
    "    bool text_here = false, unlit_part = false, trackedLine = false;\n"
    "    // A contradictory flank restores both blend taps. Keep testing a stationary\n"
    "    // high-contrast glyph in the picture even if the wall behind it is distant.\n"
    "    if (du < 2.5f && rest && length(m) > 2.0f && !over &&\n"
    "        (!thin || (rejected_flank && any(abs(b0.rgb - backdropB) > 24.0f)))) {\n"
    "        int ns = 0;\n"
    "        for (int i = 0; i < 4; ++i) {\n"
    "            const int2 n = p + (i == 0 ? int2(2, 0) : i == 1 ? int2(-2, 0) : i == 2 ? int2(0, 2) : int2(0, -2));\n"
    "            const float3 dn = abs(fetch(k, frameA, n).rgb - fetch(k, frameB, n).rgb);\n"
    "            ns += max(dn.r, max(dn.g, dn.b)) < 2.5f ? 1 : 0;\n"
    "        }\n"
    "        // A thin moving part can cross the same distant backdrop in both pictures.\n"
    "        // Compare two unlit B samples. Light compensation can otherwise turn flat scenery into text.\n"
    "        text_here = ns >= 3 && !(silhouette && z0 > 15.0f && all(abs(b0.rgb - backdropB) < 2.5f));\n"
    "#if HALO_FG\n"
    "        // A passing part can cross a nearby wall or the road under a separate HUD.\n"
    "        // Both warped samples must agree and both opposite samples must match the backdrop.\n"
    "        // Static-looking endpoints can hide the same moving detail at both warped taps.\n"
    "        // When A's motion is missing, require B's own measured velocity and unlit\n"
    "        // matching taps. Never infer motion from a dilated neighbor alone.\n"
    "        if (text_here && !validA && (k.flags & (F_PLANE | F_NOFRINGE)) == 0u && pair_depth && visA && visB &&\n"
    "            meters(k, v.z) * 2.0f < z0 && dot(v.xy, v.xy) > 4.0f && any(abs(backdropB - b0.rgb) > 24.0f) &&\n"
    "            all(abs(bilinear(k, frameA, qA).rgb - backdropB) < 2.5f) &&\n"
    "            all(abs(fetch(k, frameA, int2(qB)).rgb - a0.rgb) < 2.5f) && all(abs(fetch(k, frameB, int2(qA)).rgb - b0.rgb) < 2.5f)) {\n"
    "            bool measured;\n"
    "            const float2 own = mT(k, mvB, int2(qB / sc), k.rsz, k.vscale, measured);\n"
    "            unlit_part = measured && dot(own - v.xy, own - v.xy) < 0.04f * dot(v.xy, v.xy);\n"
    "        }\n"
    "        if (text_here && (k.flags & F_NOFRINGE) == 0u && pair_depth && visA && visB && validA && softA > 0.75f &&\n"
    "            meters(k, v.z) * 2.0f < z0 && dot(v.xy, v.xy) > 4.0f && dot(mA_land, v.xy) > 0.25f * dot(v.xy, v.xy) &&\n"
    "            any(abs(cA.rgb - a0.rgb) > 24.0f) && all(abs(fetch(k, frameA, int2(qB)).rgb - a0.rgb) < 2.5f) &&\n"
    "            all(abs(fetch(k, frameB, int2(qA)).rgb - b0.rgb) < 2.5f)) {\n"
    "            if (all(abs(cA.rgb - cB.rgb) < 2.5f)) text_here = false;\n"
    "#if SLOPE_FG\n"
    "            // The estimated lighting of the ground can disagree across a moving part.\n"
    "            // Use the observed colour only when both unlit taps confirm the same part.\n"
    "            else if (any(abs(backdropB - b0.rgb) > 24.0f) && all(abs(bilinear(k, frameA, qA).rgb - backdropB) < 2.5f))\n"
    "                unlit_part = true;\n"
    "#endif\n"
    "        }\n"
    "#endif\n"
    "    }\n"
    "#if CAMERA_FG && HALO_FG && TRACK_FG\n"
    "    // A fine moving line can match the text test. Follow only a narrow ridge or\n"
    "    // groove with two supporting taps. A broad reflection has its own motion.\n"
    "    if (k.flags == (F_DEPTH_INVERTED | F_PLANE) && !filled && !hole && !offB && !stood &&\n"
    "        visA && visB && pair_depth && validA && all(k.rsz == k.rszA) && dot(off, off) <= 4.0f &&\n"
    "        du < 2.5f && rest &&\n"
    "        length(mB(r) - v.xy) < 0.5f && dot(m, m) > 16.0f) {\n"
    "        const float2 uA = c + t * m, uB = c - (1.0f - t) * m;\n"
    "        const float2 dx = float2(3.0f, 0.0f), dy = dx.yx;\n"
    "        if (all(min(uA, uB) >= 3.0f) && all(max(uA, uB) < lim - 3.0f) &&\n"
    "            abs(rzA(int2(uA / scA)) - v.z) < 0.01f * v.z &&\n"
    "            abs(rzB(int2(uB / sc)) - v.z) < 0.01f * v.z &&\n"
    "            length(mB(int2(uB / sc)) - v.xy) < 0.5f) {\n"
    "            const float3 lineB = bilinear(k, frameB, uB).rgb, lineA = bilinear(k, frameA, uA).rgb;\n"
    "            // The same stripe can brighten between frames. Require the same\n"
    "            // contrast direction and a bounded change in magnitude.\n"
    "            const float3 da = lineA - a0.rgb, db = lineB - b0.rgb;\n"
    "            const float dotAB = dot(da, db), aa = dot(da, da), bb = dot(db, db);\n"
    "            const bool sameStripe = dotAB > 0.25f * max(aa, bb) && dotAB * dotAB > 0.98f * aa * bb;\n"
    "            if ((all(abs(lineA - lineB) < 8.0f) || sameStripe) && any(abs(db) > 12.0f)) {\n"
    "                bool thinLine = false;\n"
    "                #pragma clang loop unroll(disable)\n"
    "                for (int n = 0; n < 2 && !thinLine; ++n) {\n"
    "                    const float2 d = n == 0 ? dy : dx;\n"
    "                    thinLine = all(abs(fetch(k, frameB, int2(uB+d)).rgb - b0.rgb) < 10.0f) &&\n"
    "                               all(abs(fetch(k, frameB, int2(uB-d)).rgb - b0.rgb) < 10.0f) &&\n"
    "                               all(abs(fetch(k, frameA, int2(uA+d)).rgb - a0.rgb) < 10.0f) &&\n"
    "                               all(abs(fetch(k, frameA, int2(uA-d)).rgb - a0.rgb) < 10.0f);\n"
    "                    if (thinLine) {\n"
    "                        // One bright sample on the ground can coincide at both ends of the motion.\n"
    "                        // Require a neighbor along the line in the same direction in both frames.\n"
    "                        const int2 along = n == 0 ? int2(1, 0) : int2(0, 1);\n"
    "                        thinLine = (any(abs(fetch(k, frameA, int2(uA) + along).rgb - a0.rgb) > 10.0f) &&\n"
    "                                    any(abs(fetch(k, frameB, int2(uB) + along).rgb - b0.rgb) > 10.0f)) ||\n"
    "                                   (any(abs(fetch(k, frameA, int2(uA) - along).rgb - a0.rgb) > 10.0f) &&\n"
    "                                    any(abs(fetch(k, frameB, int2(uB) - along).rgb - b0.rgb) > 10.0f));\n"
    "                    }\n"
    "                }\n"
    "                if (thinLine) {\n"
    "                    trackedLine = true;\n"
    "                    o.rgb = mix(lineA, lineB, t);\n"
    "                }\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "#endif\n"
    "    // Keep the motion-compensated sample on a confirmed line. Blending it\n"
    "    // with stationary taps during a light change makes bright trim blink.\n"
    "    if (!trackedLine && unlit_part)\n"
    "        o.rgb = backdropB;\n"
    "    else if (!trackedLine && text_here)\n"
    "        o = (a0 + b0) * 0.5f;\n"
    "    else if (!trackedLine && visA && visB && rest && !thin && !over) {\n"
    "        const float3 dwv = abs(cA.rgb - cB.rgb);\n"
    "        const float dw = max(dwv.r, max(dwv.g, dwv.b));\n"
    "#if EDGE_FG\n"
    "        if (dw > 40.0f)\n"
    "            o = mix(o, a0 * (1.0f - t) + b0 * t, saturate((0.30f * dw - du) / (0.10f * dw)) * saturate((28.0f - du) / 8.0f) * saturate((dw - 40.0f) / 16.0f));\n"
    "#else\n"
    "        if (du < 0.25f * dw && du < 24.0f && dw > 48.0f)\n"
    "            o = a0 * (1.0f - t) + b0 * t;\n"
    "#endif\n"
    "    }\n"
    "#if STABLE_FG\n"
    "    if (!inA && !inB && !filled) o = b0;\n"
    "#endif\n"
    "#if FILL_FG\n"
    "    // A silhouette attached to the camera can be carried onto the plane\n"
    "    // below it by the plane's motion. Look for an occluder in both real\n"
    "    // frames, closer than the same plane extrapolated up the screen.\n"
    "    const float3 below = min(a0.rgb, b0.rgb) - o.rgb;\n"
    "    const float dark = min(below.r, min(below.g, below.b));\n"
    "    if (dark > 36.0f && du < 48.0f && dB0 > 0.0f && r.y > int(k.rsz.y / 2u)\n"
    "        && abs(dA0 - dB0) < 0.03f * dB0 && z0 < 8.0f) {\n"
    "        const float up = rzB(r - int2(0,4)), down = rzB(r + int2(0,4));\n"
    "        const float change = down - up;\n"
    "        const float slope = (float(r.y) - 0.5f * float(k.rsz.y)) * change / (8.0f * dB0);\n"
    "        const float curve = abs(up + down - 2.0f * dB0);\n"
    "        const float plane = saturate(2.0f - 4.0f * abs(slope - 1.0f)) * saturate(1.5f - 160.0f * curve / dB0);\n"
    "        const int reach = int(k.rsz.y / 8u);\n"
    "        const float occA = rzA(int2(float2(p) / scA) - int2(0,int(k.rszA.y/8u)));\n"
    "        const float occB = rzB(r - int2(0,reach));\n"
    "        const float predicted = dB0 - float(reach) * change / 8.0f;\n"
    "        const float cover = (predicted > 0.0f && occA > 0.0f && occB > 0.0f) ? saturate(12.0f * (min(occA,occB) - predicted) / dB0 - 1.0f)\n"
    "                          * saturate(2.0f - 100.0f * abs(occA-occB) / dB0) : 0.0f;\n"
    "        const float strength = plane * cover * saturate(1.5f - 50.0f * abs(dA0 - dB0) / dB0) *\n"
    "            saturate((48.0f - du) / 24.0f) * saturate((dark - 36.0f) / 24.0f);\n"
    "        o.rgb = mix(o.rgb, mix(a0.rgb, b0.rgb, t), strength);\n"
    "    }\n"
    "    // Residual after the short probe. Never touch a brightening or a cut.\n"
    "    const float3 excess = min(a0.rgb, b0.rgb) - o.rgb;\n"
    "    const float residual = dot(excess, float3(0.25f, 0.5f, 0.25f));\n"
    "    if (residual > max(36.0f, du * 0.75f) && du < 88.0f && min(excess.r, min(excess.g, excess.b)) > 8.0f && dB0 > 0.0f && r.y >= int(3u * k.rsz.y / 4u)\n"
    "        && abs(dA0 - dB0) < 0.03f * dB0 && z0 < 8.0f) {\n"
    "        // At the lower edge a clamped forward sample biases the plane slope.\n"
    "        // Shift the whole symmetric stencil back, preserving its baseline.\n"
    "        const int2 mid = r - int2(0, r.y + 16 >= int(k.rsz.y) ? 16 : 0);\n"
    "        const float up = rzB(mid - int2(0,16)), down = rzB(mid + int2(0,16));\n"
    "        const float change = down - up;\n"
    "        const float slope = (float(r.y) - 0.5f * float(k.rsz.y)) * change / (32.0f * dB0);\n"
    "        const float curve = abs(up + down - 2.0f * (mid.y == r.y ? dB0 : rzB(mid)));\n"
    "        const float plane = saturate(2.0f - 4.0f * abs(slope - 1.0f)) * saturate(2.0f - 60.0f * curve / dB0);\n"
    "        // A long cast shadow can separate the near plane from the caster.\n"
    "        // Look for a stable, wide surface beyond the near point but in\n"
    "        // front of the extrapolated plane. Distant scenery (more than twice\n"
    "        // the depth of the receiving surface) is not a nearby caster.\n"
    "        // A disocclusion can leave a smooth plane in B but an edge in A.\n"
    "        const int2 a = int2(float2(p) / scA);\n"
    "        const int2 dyA = int2(0,max(1,int(round(16.0f * float(k.rszA.y) / float(k.rsz.y)))));\n"
    "        const int2 midA = a.y + dyA.y >= int(k.rszA.y) ? a - dyA : a;\n"
    "        const float aUp = rzA(midA - dyA), aDown = rzA(midA + dyA);\n"
    "        if (plane > 0.0f && abs(aUp - up) < 0.03f * dB0 && abs(aDown - down) < 0.03f * dB0) {\n"
    "            float hold = 0.0f;\n"
    "#if RIM_FG\n"
    "            // One of the two samples has left through the bottom edge, so the rule for\n"
    "            // still parts, which needs both, never ran. Dark at this place of the picture\n"
    "            // in both real frames is fixed to the camera (its own car's shadow); a\n"
    "            // shadow fixed to the world is not there in the other one.\n"
    "            const bool lowB = visA && !visB && qB.y >= lim.y, lowA = visB && !visA && qA.y >= lim.y;\n"
    "            if (lowA || lowB) {\n"
    "                const float2 q = lowB ? qA : qB;\n"
    "                const float3 src = lowB ? lp5(k, frameA, q) : lp5(k, frameB, q), oth = lowB ? lp5(k, frameB, q) : lp5(k, frameA, q);\n"
    "                const float3 A5 = lp5(k, frameA, float2(p)), B5 = lp5(k, frameB, float2(p));\n"
    "                const float3 w3 = (A5 + B5) * 0.5f - src, ab = abs(A5 - B5), so = abs(oth - src);\n"
    "                const float w1 = min(w3.r, min(w3.g, w3.b));\n"
    "                if (w1 > 36.0f && max(ab.r, max(ab.g, ab.b)) < 0.5f * w1 && max(so.r, max(so.g, so.b)) < 0.5f * w1)\n"
    "                    hold = saturate(2.0f * plane) * saturate((residual - max(36.0f, du * 0.75f)) / 12.0f);\n"
    "            }\n"
    "#endif\n"
    "            const int span = int(k.rsz.y / 4u);\n"
    "            const float floorZ = dB0 - float(span) * change / 32.0f;\n"
    "            const int2 farB = r - int2(0,span);\n"
    "            const float aFar = rzA(a - int2(0,int(k.rszA.y/4u)));\n"
    "            const float bFar = rzB(farB);\n"
    "            if (floorZ > 0.0f && min(aFar, bFar) > max(floorZ, 0.5f * dB0) && max(aFar, bFar) < dB0) {\n"
    "                const int2 side = int2(max(1,span / 6),0);\n"
    "                const float spread = max(abs(rzB(farB - side) - bFar), abs(rzB(farB + side) - bFar));\n"
    "                const float caster = saturate(16.0f * (min(aFar, bFar) - floorZ) / dB0 - 1.0f)\n"
    "                                   * saturate(2.0f - 100.0f * abs(aFar - bFar) / dB0)\n"
    "                                   * saturate(2.0f - 25.0f * spread / dB0);\n"
    "                const float strength = plane * caster * saturate(1.5f - 50.0f * abs(dA0 - dB0) / dB0)\n"
    "                                     * saturate((88.0f - du) / 24.0f)\n"
    "                                     * saturate((residual - max(36.0f, du * 0.75f)) / 24.0f);\n"
    "                hold = max(hold, strength);\n"
    "            }\n"
    "            o.rgb = mix(o.rgb, mix(a0.rgb, b0.rgb, t), hold);\n"
    "        }\n"
    "    }\n"
    "#endif\n"
    "    outImg.write(out_of(k, o.rgb, b0.a), uint2(p));\n"
    "}\n"
    "kernel void mvfg_resolve(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]],\n"
    "                         const device uint *keys [[buffer(1)]], constant uint &from [[buffer(4)]], T frameA [[texture(0)]], T frameB [[texture(1)]],\n"
    "                         T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]], T mvA [[texture(5)]],\n"
    "                         T lvl0 [[texture(7)]], texture2d<float, access::write> outImg [[texture(8)]])\n"
    "{\n"
    "    resolve_body(kc, uint2(id.x, id.y + from), keys, frameA, frameB, depthB, mvB, depthA, mvA, lvl0, outImg);\n"
    "}\n"
    "kernel void mvfg_resolve_sdr(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]],\n"
    "                             const device uint *keys [[buffer(1)]], constant uint &from [[buffer(4)]], T frameA [[texture(0)]], T frameB [[texture(1)]],\n"
    "                             T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]], T mvA [[texture(5)]],\n"
    "                             T lvl0 [[texture(7)]], texture2d<float, access::write> outImg [[texture(8)]])\n"
    "{\n"
    "    K k = kc;\n"
    "    k.flags = F_DEPTH_INVERTED | (PLANE_FG ? F_PLANE : 0u);\n"
    "    resolve_body(k, uint2(id.x, id.y + from), keys, frameA, frameB, depthB, mvB, depthA, mvA, lvl0, outImg);\n"
    "}\n"
    "#if LIGHT_FG\n"
    "// The shadow of the camera's own car stands still on the screen while the road runs under it, so a sample carried\n"
    "// along with the road brings the light of another place. Close to the camera, on what stands still in the world and\n"
    "// lies at this place in a real frame, a sample keeps its detail, and its plain colour stays within what the real\n"
    "// frames show here.\n"
    "// (A pass of its own over the lower half of the picture: within mvfg_resolve it cost every pixel.)\n"
    "#if ROAD_FG\n"
    "// The road without what stands on it. What the camera's own car hides was seen ahead of it some ten metres before: the\n"
    "// lower part of every frame is kept as bare road, what shows it as it is, what is hidden from the frame before, carried\n"
    "// by the camera's step over the plane of the road. With it goes the light that stands still on the screen while the\n"
    "// road runs under it, the car's own shadow above all: how much lighter a place is than the bare road carried to it.\n"
    "// The road is kept in cells fixed to it, not to the picture: carried in the picture it would be blurred once a frame.\n"
    "// was: as the pair before left it for the older frame, now: for the newer one. Words: 1024 of head (whether it holds\n"
    "// anything; the plane; how the road changed since the frame before, by row and by how bright it is; the chart, which tells\n"
    "// what cell of the road lies at a place of the picture), the road (10 bits a colour, known or not), the light (a logarithm a colour and how sure, four halves), the lie of the ground against the plane (two), and\n"
    "// last the deepest shadow close by and how bright the frame itself is there (a logarithm; two).\n"
    "#define MEM_W 768u\n"
    "#define MEM_H 480u\n"
    "#define MEM_CELL float2(0.0156f, 0.125f)\n"
    "#define MEM_TOP 0.4f\n"
    "#define LIT_W 240u\n"
    "#define LIT_H 81u\n"
    "#define ROW_AT 16u\n"
    "#define ROWS 14u\n"
    "#define TONES 8u\n"
    "#define TONE 28.0f\n"
    "#define TONE_AT (ROW_AT + 4u * ROWS * TONES)\n"
    "#define CHART_AT (TONE_AT + 2u * ROWS * TONES)\n"
    "#define CHART_BACK (CHART_AT + 12u)\n"
    "#define CHART_WAS (CHART_AT + 24u)\n"
    "#define CHART_FIRST (CHART_AT + 36u)\n"
    "#define CHART_SAME (CHART_AT + 38u)\n"
    "#define RISE_AT 728u\n"
    "#define SIDE_AT 816u\n"
    "#define SPOTS_AT (SIDE_AT + 2u * LIT_H + 3u)\n"
    "#define WAY_AT (SPOTS_AT + 1u)\n"
    "#define WAY_B_A 0u\n"
    "#define WAY_B_HALF 3u\n"
    "#define WAY_A_HALF 6u\n"
    "#define SUNNY_AT 1022u // (how bright the brightest road close to the car was of late, a logarithm)\n"
    "#define MEM_HEAD 1024u\n"
    "#ifndef SPOT_WAY\n"
    "#define SPOT_WAY 1.3f // (metres a frame)\n"
    "#endif\n"
    "#ifndef SPOT_LEAST\n"
    "#define SPOT_LEAST 8.0f\n"
    "#define SPOT_SURE 12.0f\n"
    "#endif\n"
    "#ifndef SPOT_FULL\n"
    "#define SPOT_FULL 0.5f\n"
    "#endif\n"
    "#ifndef SPOT_AFTER\n"
    "#define SPOT_AFTER 13.0f // (frames)\n"
    "#endif\n"
    "#ifndef SPOT_EDGE\n"
    "#define SPOT_EDGE 0.25f\n"
    "#endif\n"
    "#define MEM_AT MEM_HEAD\n"
    "#define LIT_AT (MEM_AT + MEM_W * MEM_H)\n"
    "#define LIE_AT (LIT_AT + 2u * LIT_W * LIT_H)\n"
    "#define RAW_AT (LIE_AT + LIT_W * LIT_H)\n"
    "#define NEAR_AT (RAW_AT + 3u * LIT_W * LIT_H)\n"
    "#define LUM3 float3(0.25f, 0.5f, 0.25f)\n"
    "#ifndef LONG_WAY\n"
    "#define LONG_WAY static inline\n"
    "#endif\n"
    "#ifndef PLAIN_LIT\n"
    "#define PLAIN_LIT 0.035f\n"
    "#endif\n"
    "#define ROAD_FAR (1.0f / 60.0f)\n"
    "#define GROUND_X 48u\n"
    "#define GROUND_Y 32u\n"
    "#define GROUND_N (GROUND_X * GROUND_Y)\n"
    "#define GROUND_THREADS 256u\n"
    "// The chart: where a point seen by the newer frame's camera (to the side and down in the measure of the picture's half\n"
    "// width at one metre, ahead in metres) lies for the camera the chart began with, and back. It follows the camera's own\n"
    "// step, frame by frame, without a cell being touched: a cell of the road is a place to the side and ahead. When the\n"
    "// camera has turned too far for the cells, the chart begins anew and the road is brought over once.\n"
    "static inline float4 row_at(const device uint *m, uint at, uint r) { return float4(((const device packed_float4 *)(m + at))[r]); }\n"
    "static inline float4 row_at(constant uint *m, uint at, uint r) { return float4(((constant packed_float4 *)(m + at))[r]); }\n"
    "template <typename M> static inline float3 moved(const M m, uint at, float4 v) { return float3(dot(row_at(m, at, 0u), v), dot(row_at(m, at, 1u), v), dot(row_at(m, at, 2u), v)); }\n"
    "static inline void chart_next(const K k, Cam c, float3 P, bool linked, const device uint *was, device uint *now)\n"
    "{\n"
    "    float4 h[3] = { float4(1.0f, 0.0f, 0.0f, 0.0f), float4(0.0f, 1.0f, 0.0f, 0.0f), float4(0.0f, 0.0f, 1.0f, 0.0f) };\n"
    "    bool same = false;\n"
    "    if (linked) {\n"
    "        float4 n[3];\n"
    "        for (uint i = 0u; i < 3u; ++i) {\n"
    "            const float4 r = row_at(was, CHART_AT, i);\n"
    "            n[i] = r.x * c.x + r.y * c.y + r.z * c.w + float4(0.0f, 0.0f, 0.0f, r.w);\n"
    "            ((device packed_float4 *)(now + CHART_WAS))[i] = packed_float4(n[i]);\n"
    "        }\n"
    "        same = max(max(abs(n[0].x - 1.0f), abs(n[1].y - 1.0f)), abs(n[2].z - 1.0f)) < 0.05f && max(max(max(abs(n[0].y), abs(n[0].z)), max(abs(n[1].x), abs(n[1].z))), max(abs(n[2].x), abs(n[2].y))) < 0.08f\n"
    "            && max(abs(n[0].w), abs(n[2].w)) < 4000.0f;\n"
    "        if (same) for (uint i = 0u; i < 3u; ++i) h[i] = n[i];\n"
    "    }\n"
    "    const float3 x = cross(h[1].xyz, h[2].xyz), y = cross(h[2].xyz, h[0].xyz), z = cross(h[0].xyz, h[1].xyz), t = float3(h[0].w, h[1].w, h[2].w);\n"
    "    const float det = dot(h[0].xyz, x);\n"
    "    const float low = 0.9f / max(dot(P, float3(0.0f, float(k.osz.y) / float(k.osz.x), 1.0f)), 0.05f);\n"
    "    const float2 mid = float2(dot(h[0], float4(0.0f, (1.0f / 15.0f - P.z) / P.y * 15.0f, 15.0f, 1.0f)), dot(h[2], float4(0.0f, (1.0f / low - P.z) / P.y * low, low, 1.0f)));\n"
    "    const int2 first = int2(floor(mid / MEM_CELL)) - int2(MEM_W / 2u, 0);\n"
    "    for (uint i = 0u; i < 3u; ++i) {\n"
    "        const float3 r = float3(x[i], y[i], z[i]) / det;\n"
    "        ((device packed_float4 *)(now + CHART_AT))[i] = packed_float4(h[i]);\n"
    "        ((device packed_float4 *)(now + CHART_BACK))[i] = packed_float4(float4(r, -dot(r, t)));\n"
    "    }\n"
    "    now[CHART_FIRST] = as_type<uint>(first.x); now[CHART_FIRST + 1u] = as_type<uint>(first.y);\n"
    "    now[CHART_SAME] = same ? 1u : 0u;\n"
    "}\n"
    "static inline float row_of(uint j, float h) { return (MEM_TOP + (1.0f - MEM_TOP) * (float(j) + 0.5f) / float(LIT_H)) * h; } // the middle of a row of the light's cells, in the picture\n"
    "// How much nearer than the plane the road is that a row of the picture shows, a logarithm: a ramp ahead, or a dip.\n"
    "static inline float rise_at(const device uint *m, float y, float h)\n"
    "{\n"
    "    const float at = clamp((y / h - MEM_TOP) / (1.0f - MEM_TOP) * float(LIT_H) - 0.5f, 0.0f, float(LIT_H) - 1.001f);\n"
    "    const uint i = uint(at);\n"
    "    return mix(as_type<float>(m[RISE_AT + i]), as_type<float>(m[RISE_AT + i + 1u]), at - float(i));\n"
    "}\n"
    "static inline bool fresh_cut(const K k, const device uint *keys) { return keys[CUT_AT(k) + 2] * 100u < keys[CUT_AT(k)] * uint(CUT_PCT); }\n"
    "// The plane of the road: 1 / distance = plane . (x, y, 1). Three spots at a time, what most others agree with, then\n"
    "// least squares. One group of threads.\n"
    "kernel void mvfg_ground(uint lane [[thread_index_in_threadgroup]], uint gang [[simdgroup_index_in_threadgroup]], uint gangs [[simdgroups_per_threadgroup]],\n"
    "                        constant K &kc [[buffer(0)]], const device uint *keys [[buffer(1)]], const device uint *was [[buffer(2)]], device uint *now [[buffer(3)]],\n"
    "                        T depthB [[texture(2)]], T mvB [[texture(3)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    threadgroup packed_float3 spot[GROUND_N];\n"
    "    threadgroup packed_float3 guess[GROUND_THREADS];\n"
    "    threadgroup float good[GROUND_THREADS];\n"
    "    threadgroup float part[32][11];\n"
    "    const float2 s = float2(k.rsz);\n"
    "    const Cam c = cam_of(k, keys, CAM_B_A);\n"
    "    // (From a slow roll on: on foot and at a stand nothing here is used, and nothing after this costs time.)\n"
    "    const bool camera = (keys[CAM_AT(k) + CAM_GOOD] & 2u) != 0u && c.w.w > 0.12f;\n"
    "    for (uint i = lane; i < 4u * ROWS * TONES; i += GROUND_THREADS)\n"
    "        now[ROW_AT + i] = 0u;\n"
    "    for (uint i = lane; i < GROUND_N; i += GROUND_THREADS) {\n"
    "        const uint x = i % GROUND_X, y = i / GROUND_X;\n"
    "        const int2 o = int2(float2((float(x) + ((y & 1u) != 0u ? 0.75f : 0.25f)) / float(GROUND_X), 0.48f + 0.5f * (float(y) + 0.5f) / float(GROUND_Y)) * s);\n"
    "        const float rz = rzB(o), z = meters(k, rz);\n"
    "        const float2 at = float2(o) + 0.5f;\n"
    "        const bool ok = camera && rz > 0.0f && z < 16.0f && floor_at(k, depthB, k.rsz, o, rz) && still_at(c, at, s, z, mB(o));\n"
    "        spot[i] = packed_float3(float3(to_unit(at, s), ok ? 1.0f / z : -1.0f));\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    float3 q[3], P = float3(0.0f);\n"
    "    float iz[3];\n"
    "    uint seed = lane * 2654435761u + 12345u;\n"
    "    for (int j = 0; j < 3; ++j) {\n"
    "        seed = seed * 1664525u + 1013904223u;\n"
    "        uint i = (seed >> 8) % GROUND_N;\n"
    "        for (int n = 0; n < 64 && spot[i][2] < 0.0f; ++n) i = (i + 37u) % GROUND_N;\n"
    "        q[j] = float3(spot[i][0], spot[i][1], 1.0f);\n"
    "        iz[j] = spot[i][2];\n"
    "    }\n"
    "    const float3 u = cross(q[1], q[2]), v = cross(q[2], q[0]), w_ = cross(q[0], q[1]);\n"
    "    const float det = dot(q[0], u);\n"
    "    bool fine = abs(det) > 1e-5f && min(iz[0], min(iz[1], iz[2])) > 0.0f;\n"
    "    if (fine) P = (iz[0] * u + iz[1] * v + iz[2] * w_) / det;\n"
    "    const bool linked = was[0] != 0u && !fresh_cut(k, keys);\n"
    "    if (lane == 0u && linked) { // (the last one's plane is as good a guess)\n"
    "        P = float3(as_type<float>(was[4]), as_type<float>(was[5]), as_type<float>(was[6]));\n"
    "        fine = true;\n"
    "    }\n"
    "    float n = 0.0f;\n"
    "    if (fine)\n"
    "        for (uint i = lane % 3u; i < GROUND_N; i += 3u)\n"
    "            n += spot[i][2] > 0.0f && abs(dot(P, float3(spot[i][0], spot[i][1], 1.0f)) - spot[i][2]) < 0.03f * spot[i][2] ? 1.0f : 0.0f;\n"
    "    good[lane] = n;\n"
    "    guess[lane] = packed_float3(P);\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (lane == 0u) {\n"
    "        uint best = 0u;\n"
    "        for (uint i = 1u; i < GROUND_THREADS; ++i) best = good[i] > good[best] ? i : best;\n"
    "        guess[0] = guess[best];\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    const float LIMIT[4] = { 0.04f, 0.025f, 0.02f, 0.02f };\n"
    "    for (int it = 0; it < 4; ++it) {\n"
    "        const float3 G = float3(guess[0]);\n"
    "        float sum[11];\n"
    "        for (int j = 0; j < 11; ++j) sum[j] = 0.0f;\n"
    "        for (uint i = lane; i < GROUND_N; i += GROUND_THREADS) {\n"
    "            const float z = spot[i][2];\n"
    "            if (z <= 0.0f) continue;\n"
    "            const float3 r = float3(spot[i][0], spot[i][1], 1.0f);\n"
    "            const float e = (dot(G, r) / z - 1.0f) / LIMIT[it], w = 1.0f / (1.0f + e * e * e * e);\n"
    "            const float3 a = r / z;\n"
    "            sum[0] += w * a.x * a.x; sum[1] += w * a.x * a.y; sum[2] += w * a.x * a.z; sum[3] += w * a.y * a.y; sum[4] += w * a.y * a.z; sum[5] += w * a.z * a.z;\n"
    "            sum[6] += w * a.x; sum[7] += w * a.y; sum[8] += w * a.z; sum[9] += abs(e * LIMIT[it]) < 0.03f ? 1.0f : 0.0f; sum[10] += 1.0f;\n"
    "        }\n"
    "        for (int j = 0; j < 11; ++j) {\n"
    "            const float all_ = simd_sum(sum[j]);\n"
    "            if (simd_is_first()) part[gang][j] = all_;\n"
    "        }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        if (lane == 0u) {\n"
    "            float a[11];\n"
    "            for (int j = 0; j < 11; ++j) {\n"
    "                a[j] = part[0][j];\n"
    "                for (uint g = 1u; g < gangs; ++g) a[j] += part[g][j];\n"
    "            }\n"
    "            const float3 x = float3(a[0], a[1], a[2]), y = float3(a[1], a[3], a[4]), z = float3(a[2], a[4], a[5]), r = float3(a[6], a[7], a[8]), yz = cross(y, z);\n"
    "            const float f = dot(x, yz);\n"
    "            if (abs(f) > 1e-9f) guess[0] = packed_float3((r.x * yz + r.y * cross(z, x) + r.z * cross(x, y)) / f);\n"
    "            if (it == 3) {\n"
    "                const float3 G_ = float3(guess[0]);\n"
    "                const bool holds = camera && a[10] > 80.0f && a[9] > 0.3f * a[10] && G_.y > 0.0f;\n"
    "                // (Bit 1: the older frame's own step is known; bit 2: a cut. The pass that draws has all it needs of the whole\n"
    "                // picture from here, as constants: read again for every pixel they were a good part of its time.)\n"
    "                now[0] = holds ? 1u | ((CAMERA_OF(k, keys) & 1u) << 1) | (fresh_cut(k, keys) ? 4u : 0u) : 0u;\n"
    "                for (uint i = 0u; i < 12u; ++i) {\n"
    "                    now[WAY_AT + 4u * WAY_B_A + i] = keys[CAM_AT(k) + CAM_B_A + i];\n"
    "                    now[WAY_AT + 4u * WAY_B_HALF + i] = keys[CAM_AT(k) + CAM_B_HALF + i];\n"
    "                    now[WAY_AT + 4u * WAY_A_HALF + i] = keys[CAM_AT(k) + CAM_A_HALF + i];\n"
    "                    now[i < 8u ? 8u + i : WAY_AT + 28u + i] = keys[CAM_AT(k) + CAM_A_BEFORE + i];\n"
    "                }\n"
    "                now[1] = holds && linked ? min(was[1] + 1u, 1000u) : 0u;\n"
    "                now[2] = as_type<uint>(a[9]); now[3] = as_type<uint>(a[10]);\n"
    "                now[4] = as_type<uint>(G_.x); now[5] = as_type<uint>(G_.y); now[6] = as_type<uint>(G_.z);\n"
    "                // The way driven straight on: what the car hides now was seen ahead of it then. A turn takes back what it\n"
    "                // moved aside there, some thirty metres ahead.\n"
    "                now[7] = as_type<uint>(holds && linked ? clamp(as_type<float>(was[7]) + c.w.w - 14.0f * abs(c.x.z - c.w.x), 0.0f, 60.0f) : 0.0f);\n"
    "                if (holds) chart_next(k, c, G_, linked, was, now);\n"
    "            }\n"
    "        }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup | mem_flags::mem_device);\n"
    "    }\n"
    "    // The plane is that of the road close by. Farther on the road rises or falls away from it, for a bridge or a dip: what\n"
    "    // most of the floor in a row of the picture has. (The road there is hidden by the camera's own car soon after.)\n"
    "    const float3 G = float3(guess[0]);\n"
    "    const bool rows = now[0] != 0u;\n"
    "    for (uint i = lane; i < 32u * LIT_H; i += GROUND_THREADS) {\n"
    "        const uint j = i / 32u, x = i % 32u;\n"
    "        const float2 at = float2(0.25f + 0.5f * (float(x) + 0.5f) / 32.0f, row_of(j, 1.0f)) * s;\n"
    "        const float iz = dot(G, float3(to_unit(at, s), 1.0f));\n"
    "        float v = 9.0f;\n"
    "        if (rows && iz > 0.8f * ROAD_FAR && iz < 1.0f / 12.0f) {\n"
    "            const int2 o = int2(at);\n"
    "            const float rz = rzB(o), z = meters(k, rz);\n"
    "            const float2 p = float2(o) + 0.5f;\n"
    "            // (A floor by the plane's own slope: this close to the horizon the one of the picture's middle does not hold.)\n"
    "            const float lean = rz > 0.0f ? (1.0f / meters(k, max(rzB(o + int2(0, 4)), 1e-9f)) - 1.0f / meters(k, max(rzB(o - int2(0, 4)), 1e-9f))) * (0.0625f * s.x) / max(G.y, 1e-6f) : 0.0f;\n"
    "            if (lean > 0.4f && lean < 3.0f && still_at(c, p, s, z, mB(o)))\n"
    "                v = -log(z * dot(G, float3(to_unit(p, s), 1.0f)));\n"
    "        }\n"
    "        spot[i / 3u][i % 3u] = abs(v) < 0.7f ? v : 9.0f;\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (lane < LIT_H) {\n"
    "        float v[32];\n"
    "        int n = 0;\n"
    "        for (uint x = 0u; x < 32u; ++x) {\n"
    "            const uint i = lane * 32u + x;\n"
    "            const float e = spot[i / 3u][i % 3u];\n"
    "            if (e > 8.0f) continue;\n"
    "            int q_ = n++;\n"
    "            for (; q_ > 0 && v[q_ - 1] > e; --q_) v[q_] = v[q_ - 1];\n"
    "            v[q_] = e;\n"
    "        }\n"
    "        good[lane] = n > 6 ? v[n / 2] : 9.0f;\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (lane == 0u) { // (from close by to far off; a row that shows no road has what the one before it has)\n"
    "        float last = 0.0f;\n"
    "        for (int j = int(LIT_H) - 1; j >= 0; --j) {\n"
    "            float v[3];\n"
    "            int n = 0;\n"
    "            for (int d = -1; d <= 1; ++d) {\n"
    "                const int r = j + d;\n"
    "                if (r < 0 || r >= int(LIT_H) || good[r] > 8.0f) continue;\n"
    "                int q_ = n++;\n"
    "                for (; q_ > 0 && v[q_ - 1] > good[r]; --q_) v[q_] = v[q_ - 1];\n"
    "                v[q_] = good[r];\n"
    "            }\n"
    "            if (n > 0) last = mix(last, n == 2 ? 0.5f * (v[0] + v[1]) : v[n / 2], 0.7f);\n"
    "            now[RISE_AT + uint(j)] = as_type<uint>(last);\n"
    "        }\n"
    "    }\n"
    "}\n"
    "static inline float rz_for(const K k, float iz) // the depth value of what is 1 / iz away\n"
    "{\n"
    "    const float n = min(k.nearp, k.farp), f = max(k.nearp, k.farp);\n"
    "    return (f > 1e6f || f <= n) ? n * iz : max((n * f * iz - n) / (f - n), 0.0f);\n"
    "}\n"
    "// Whether nothing stands in front of the road at a place of a frame, or so close beside it that its blurred edge is there.\n"
    "static inline bool open_at(const K k, T depth, uint2 size, float2 at, float rz)\n"
    "{\n"
    "    const int2 q = int2(at);\n"
    "    const float lim = 1.12f * rz;\n"
    "    return max(max(rzT(k, depth, q, size), rzT(k, depth, q + int2(6, 0), size)), max(rzT(k, depth, q - int2(6, 0), size), rzT(k, depth, q - int2(0, 6), size))) < lim\n"
    "        && max(max(rzT(k, depth, q + int2(4, -4), size), rzT(k, depth, q - int2(4, 4), size)), rzT(k, depth, q + int2(0, 5), size)) < lim;\n"
    "}\n"
    "static inline float4 mem_cell(uint c) { return (c >> 30) != 0u ? float4(float3(float(c & 1023u), float((c >> 10) & 1023u), float((c >> 20) & 1023u)) * (320.0f / 1023.0f), 1.0f) : float4(0.0f); }\n"
    "template <typename M> static inline float3 plane_of(const M m) { return float3(as_type<float>(m[4]), as_type<float>(m[5]), as_type<float>(m[6])); }\n"
    "static inline float2 cell_at(float2 p, float2 size) // where a place of the picture is among the cells of the light and the lie\n"
    "{\n"
    "    return clamp((p - float2(0.0f, MEM_TOP * size.y)) / (size * float2(1.0f, 1.0f - MEM_TOP)) * float2(LIT_W, LIT_H) - 0.5f, float2(0.0f), float2(LIT_W, LIT_H) - 1.001f);\n"
    "}\n"
    "// 1 / distance of the ground over the plane's, a logarithm; and whether it is known: up to 1 from the frames before, 2 where\n"
    "// nothing hides it.\n"
    "template <typename M> static inline float2 lie_at(const M m, float2 p, float2 size)\n"
    "{\n"
    "    if (m[0] == 0u)\n"
    "        return float2(0.0f);\n"
    "    const float2 at = cell_at(p, size);\n"
    "    const uint2 i = uint2(at);\n"
    "    const float2 f = at - float2(i);\n"
    "    const M c = m + LIE_AT + i.y * LIT_W + i.x;\n"
    "    float2 sum = float2(0.0f);\n"
    "    for (uint j = 0u; j < 4u; ++j) {\n"
    "        const float2 v = float2(as_type<half2>(c[(j & 1u) + (j >> 1) * LIT_W]));\n"
    "        const float w = ((j & 1u) != 0u ? f.x : 1.0f - f.x) * (j > 1u ? f.y : 1.0f - f.y) * v.y;\n"
    "        sum += float2(v.x * w, w);\n"
    "    }\n"
    "    return float2(sum.x / max(sum.y, 1e-4f), sum.y);\n"
    "}\n"
    "template <typename M> static inline int2 chart_first(const M m) { return int2(as_type<int>(m[CHART_FIRST]), as_type<int>(m[CHART_FIRST + 1u])); }\n"
    "template <typename M> static inline float2 mem_cell_at(const M m, float2 p, float2 size, float lie) // the cell of the ground that a place of the picture shows, or would show\n"
    "{\n"
    "    const float3 u = float3(to_unit(p, size), 1.0f);\n"
    "    const float iz = dot(plane_of(m), u) * exp(lie);\n"
    "    return iz > 0.01f ? moved(m, CHART_AT, float4(u / iz, 1.0f)).xz / MEM_CELL - float2(chart_first(m)) - 0.5f : float2(-1e6f);\n"
    "}\n"
    "template <typename M> static inline float4 mem_four(const M m, float2 at) // the bare road between four cells; w: how much of it is known\n"
    "{\n"
    "    const float2 grid = float2(MEM_W, MEM_H);\n"
    "    if (m[0] == 0u || any(at < -0.5f) || any(at > grid - 0.5f))\n"
    "        return float4(0.0f);\n"
    "    const float2 a = clamp(at, float2(0.0f), grid - 1.001f);\n"
    "    const uint2 i = uint2(a);\n"
    "    const float2 f = a - float2(i);\n"
    "    const M c = m + MEM_AT + i.y * MEM_W + i.x;\n"
    "    const float4 v = mix(mix(mem_cell(c[0]), mem_cell(c[1]), f.x), mix(mem_cell(c[MEM_W]), mem_cell(c[MEM_W + 1u]), f.x), f.y);\n"
    "    return float4(v.rgb / max(v.w, 1e-3f), v.w);\n"
    "}\n"
    "template <typename M> static inline float4 mem_sixteen(const M m, float2 at) // the same by sixteen cells, sharper\n"
    "{\n"
    "    if (m[0] == 0u || any(at < 1.0f) || any(at >= float2(MEM_W, MEM_H) - 3.0f))\n"
    "        return mem_four(m, at);\n"
    "    const uint2 i = uint2(at);\n"
    "    const float2 f = at - float2(i);\n"
    "    const float4 wx = float4(((-0.5f * f.x + 1.0f) * f.x - 0.5f) * f.x, (1.5f * f.x - 2.5f) * f.x * f.x + 1.0f, ((-1.5f * f.x + 2.0f) * f.x + 0.5f) * f.x, (0.5f * f.x - 0.5f) * f.x * f.x);\n"
    "    const float4 wy = float4(((-0.5f * f.y + 1.0f) * f.y - 0.5f) * f.y, (1.5f * f.y - 2.5f) * f.y * f.y + 1.0f, ((-1.5f * f.y + 2.0f) * f.y + 0.5f) * f.y, (0.5f * f.y - 0.5f) * f.y * f.y);\n"
    "    const M c = m + MEM_AT + (i.y - 1u) * MEM_W + i.x - 1u;\n"
    "    float3 sum = float3(0.0f), lo = float3(1e6f), hi = float3(0.0f);\n"
    "    uint all_ = 1u << 30;\n"
    "    for (uint y = 0u; y < 4u; ++y)\n"
    "        for (uint x = 0u; x < 4u; ++x) {\n"
    "            const uint v = c[y * MEM_W + x];\n"
    "            all_ &= v;\n"
    "            const float3 e = mem_cell(v).rgb;\n"
    "            sum += e * (wx[x] * wy[y]);\n"
    "            if ((x == 1u || x == 2u) && (y == 1u || y == 2u)) { lo = min(lo, e); hi = max(hi, e); }\n"
    "        }\n"
    "    return all_ == 0u ? mem_four(m, at) : float4(clamp(sum, lo, hi), 1.0f);\n"
    "}\n"
    "static inline float4 mem_at(const device uint *m, float2 p, float2 size) { return m[0] == 0u ? float4(0.0f) : mem_four(m, mem_cell_at(m, p, size, lie_at(m, p, size).x)); }\n"
    "static inline float open_part(float2 lie) { return smoothstep(1.1f, 1.95f, lie.y); } // (by degrees towards what hides the road)\n"
    "template <typename M> static inline float4 lit_at(const M m, float2 p, float2 size) // the light at a place, a colour each, and how sure that is\n"
    "{\n"
    "    if (m[0] == 0u)\n"
    "        return float4(0.0f);\n"
    "    const float2 at = cell_at(p, size);\n"
    "    const uint2 i = uint2(at);\n"
    "    const float2 f = at - float2(i);\n"
    "    const M c = m + LIT_AT + 2u * (i.y * LIT_W + i.x);\n"
    "    float4 sum = float4(0.0f);\n"
    "    for (uint j = 0u; j < 4u; ++j) {\n"
    "        const uint n = 2u * ((j & 1u) + (j >> 1) * LIT_W);\n"
    "        const float4 v = float4(float2(as_type<half2>(c[n])), float2(as_type<half2>(c[n + 1u])));\n"
    "        const float w = ((j & 1u) != 0u ? f.x : 1.0f - f.x) * (j > 1u ? f.y : 1.0f - f.y) * v.w;\n"
    "        sum += float4(v.rgb * w, w);\n"
    "    }\n"
    "    return float4(sum.rgb / max(sum.w, 1e-4f), sum.w);\n"
    "}\n"
    "template <typename M> static inline float unlit_at(const M m, float2 p, float2 size) // how much of a place shows open road whose light is not known yet\n"
    "{\n"
    "    const float2 at = cell_at(p, size);\n"
    "    const uint2 i = uint2(at);\n"
    "    const float2 f = at - float2(i);\n"
    "    const uint c = i.y * LIT_W + i.x;\n"
    "    float sum = 0.0f;\n"
    "    for (uint j = 0u; j < 4u; ++j) {\n"
    "        const uint n = c + (j & 1u) + (j >> 1) * LIT_W;\n"
    "        const float w = ((j & 1u) != 0u ? f.x : 1.0f - f.x) * (j > 1u ? f.y : 1.0f - f.y);\n"
    "        sum += as_type<half2>(m[NEAR_AT + n]).y > 0.0h && as_type<half2>(m[LIT_AT + 2u * n + 1u]).y < 0.08h ? w : 0.0f;\n"
    "    }\n"
    "    return sum;\n"
    "}\n"
    "template <typename M> static inline float4 lit_near(const M m, float2 p, float2 size) // the same, from close by where the place itself showed no road\n"
    "{\n"
    "    float4 l = lit_at(m, p, size);\n"
    "    if (m[0] != 0u && unlit_at(m, p, size) > 0.05f)\n"
    "        return float4(0.0f);\n"
    "    if (l.w > 0.05f || m[0] == 0u)\n"
    "        return l;\n"
    "    float4 sum = float4(l.rgb * l.w, l.w);\n"
    "    const float r = 9.0f * size.y / 1080.0f;\n"
    "    for (int n = 1; n < 4 && sum.w < 0.1f; ++n)\n"
    "        for (int j = 0; j < 5; ++j) {\n"
    "            const float4 v = lit_at(m, p + float2(j == 4 ? 0 : (j & 1) * 2 - 1, j == 4 ? 1 : j < 2 ? 0 : 1) * r * float(n), size);\n"
    "            sum += float4(v.rgb * v.w, v.w);\n"
    "        }\n"
    "    return float4(sum.rgb / max(sum.w, 1e-4f), sum.w);\n"
    "}\n"
    "template <typename M> static inline float deep_at(const M m, float2 p, float2 size) // the deepest shadow of the car close to a place, a logarithm\n"
    "{\n"
    "    const uint2 i = uint2(cell_at(p, size) + 0.5f);\n"
    "    return m[0] == 0u ? 0.0f : float(as_type<half2>(m[NEAR_AT + i.y * LIT_W + i.x]).x);\n"
    "}\n"
    "// The grain of the road as a frame shows it at this very place of the picture: how much brighter it is there than some\n"
    "// thirty pixels around, a logarithm. None beside paint or a shadow.\n"
    "template <typename M> static inline float grain_at(const K k, T frame, const M m, float2 p, float2 size)\n"
    "{\n"
    "    const float2 at = cell_at(p, size) * 0.5f - 1.0f, f = fract(at), g = 1.0f - f;\n"
    "    const int2 i = int2(floor(at)) * 2;\n"
    "    const float4 wx = float4(g.x * g.x * g.x, 4.0f - 6.0f * f.x * f.x + 3.0f * f.x * f.x * f.x, 4.0f - 6.0f * g.x * g.x + 3.0f * g.x * g.x * g.x, f.x * f.x * f.x) / 6.0f;\n"
    "    const float4 wy = float4(g.y * g.y * g.y, 4.0f - 6.0f * f.y * f.y + 3.0f * f.y * f.y * f.y, 4.0f - 6.0f * g.y * g.y + 3.0f * g.y * g.y * g.y, f.y * f.y * f.y) / 6.0f;\n"
    "    float2 sum = float2(0.0f);\n"
    "    float lo = 1e6f, hi = -1e6f;\n"
    "    for (int y = 0; y < 4; ++y)\n"
    "        for (int x = 0; x < 4; ++x) {\n"
    "            const int2 c = clamp(i + int2(x, y) * 2, int2(0), int2(LIT_W, LIT_H) - 1);\n"
    "            const float v = float(as_type<half2>(m[NEAR_AT + uint(c.y) * LIT_W + uint(c.x)]).y), w = wx[x] * wy[y];\n"
    "            if (v <= 0.0f) continue;\n"
    "            sum += float2(v, 1.0f) * w;\n"
    "            if (w > 0.01f) { lo = min(lo, v); hi = max(hi, v); }\n"
    "        }\n"
    "    if (m[0] == 0u || sum.y < 0.6f)\n"
    "        return 0.0f;\n"
    "    const float d = log(dot(bilinear(k, frame, p).rgb, LUM3) + 3.0f) - sum.x / sum.y;\n"
    "    return clamp(d, -0.08f, 0.08f) * smoothstep(0.6f, 0.9f, sum.y) * (1.0f - smoothstep(0.12f, 0.25f, hi - lo));\n"
    "}\n"
    "// Of the difference between a place and the bare road there, what is light. (What makes the road brighter than it was known\n"
    "// has no colour: most often the road was known too dark, from a time when a shadow lay on it. A faint shadow has little.)\n"
    "static inline float3 cast_(float3 e)\n"
    "{\n"
    "    const float l = dot(e, LUM3), most = l > 0.0f ? 0.0f : 0.02f - 0.2f * l;\n"
    "    return min(l, 0.08f) + clamp(e - l, -most, most);\n"
    "}\n"
    "// And all of it, for the remembered road alone: the small errors of the way that was carried are the same a frame later.\n"
    "static inline float3 cast_all(float3 e) { const float l = dot(e, LUM3); return min(l, 0.1f) + clamp(e - l, -0.2f, 0.2f); }\n"
    "// A shadow darkens every colour. What is less than a tenth is the road's own, or an error of the way it was carried.\n"
    "static inline float3 shade(float3 s) { const float l = dot(s, LUM3); return clamp(s, l - 0.25f, l + 0.25f) * smoothstep(ROAD_FAINT, 2.0f * ROAD_FAINT, abs(l)); }\n"
    "static inline float3 shadow(float3 s) { return dot(s, LUM3) < 0.0f ? shade(s) : float3(0.0f); }\n"
    "// The bare road of the frame before, for a place of the newer frame: rgb, and whether it is known. What that frame\n"
    "// showed in the open is taken from the frame itself.\n"
    "static inline float4 road_before(const K k, const device uint *keys, const device uint *was, T frameA, T depthA, float2 p, float2 u, float iz)\n"
    "{\n"
    "    const float3 a = carried(cam_of(k, keys, CAM_B_A), float4(u, 1.0f, iz));\n"
    "    if (a.z < 0.1f)\n"
    "        return float4(0.0f);\n"
    "    const float2 lim = float2(k.osz), q = to_pixel(a.xy / a.z, lim), at = q / lim * float2(k.rszA);\n"
    "    float4 m;\n"
    "    const float4 l = lit_at(was, q, lim);\n"
    "    if (all(q >= 1.0f) && all(q < lim - 1.0f) && l.w > 0.05f && dot(l.rgb, LUM3) > -ROAD_FAINT && open_at(k, depthA, k.rszA, at, rz_for(k, iz / a.z)))\n"
    "        m = float4(bilinear(k, frameA, q).rgb, 1.0f);\n"
    "    else\n"
    "        m = mem_at(was, q, lim);\n"
    "    m.rgb *= lit_for(k, slope_at(k, keys, p), p, q);\n"
    "    return m;\n"
    "}\n"
    "// The lie of the ground at a place of the newer frame that something hides, as the frame before knew it.\n"
    "static inline float2 lie_before(const K k, const device uint *keys, const device uint *was, float3 plane, float2 u, float2 lim, float rise)\n"
    "{\n"
    "    const float3 a = carried(cam_of(k, keys, CAM_B_A), float4(u, 1.0f, dot(plane, float3(u, 1.0f))));\n"
    "    if (a.z < 0.1f)\n"
    "        return float2(0.0f);\n"
    "    const float2 ua = a.xy / a.z, l = lie_at(was, to_pixel(ua, lim), lim);\n"
    "    if (l.y < 0.3f)\n"
    "        return float2(0.0f);\n"
    "    const float io = dot(plane_of(was), float3(ua, 1.0f)) * exp(l.x);\n"
    "    const float3 b = carried(cam_of(k, keys, CAM_A_B), float4(ua, 1.0f, io));\n"
    "    if (b.z < 0.1f || io <= 0.0f)\n"
    "        return float2(0.0f);\n"
    "    return float2(clamp(log(io / b.z / max(dot(plane, float3(b.xy / b.z, 1.0f)), 1e-4f)), rise - 0.12f, rise + 0.12f), min(l.y, 1.0f));\n"
    "}\n"
    "template <typename M> static inline float2 plain_at(const M m, float2 p, float2 size) // how bright the road is on the screen around a place (a logarithm), and how much of it was seen\n"
    "{\n"
    "    if (m[0] == 0u)\n"
    "        return float2(0.0f);\n"
    "    const float2 at = cell_at(p, size);\n"
    "    const uint2 i = uint2(at);\n"
    "    const float2 f = at - float2(i);\n"
    "    float2 sum = float2(0.0f);\n"
    "    for (uint j = 0u; j < 4u; ++j) {\n"
    "        const float v = float(as_type<half2>(m[RAW_AT + 3u * ((i.y + (j >> 1)) * LIT_W + i.x + (j & 1u)) + 2u]).y);\n"
    "        const float w = v > 0.0f ? ((j & 1u) != 0u ? f.x : 1.0f - f.x) * (j > 1u ? f.y : 1.0f - f.y) : 0.0f;\n"
    "        sum += float2(v * w, w);\n"
    "    }\n"
    "    return float2(sum.x / max(sum.y, 1e-4f), sum.y);\n"
    "}\n"
    "// Light that stands still on the screen: a pool of it the car drives in, a lamp of its own. How much brighter a place is than\n"
    "// another its road was carried from, as far as both frames have it alike. What lies on the road, paint, a joint or the shadow\n"
    "// of a bridge, runs along with it and looks the same in both where that ground is; what a lamp lights does not (other_light:\n"
    "// how much the same ground changed from the one frame to the other; 9 = only one of them shows it).\n"
    "template <typename M, typename N> static inline float other_light(const K k, const M was, const N now, float2 slope, float2 pa, float2 pb, float2 lim)\n"
    "{\n"
    "    if (!LAMP_FG || any(min(pa, pb) < 0.0f) || any(max(pa, pb) >= lim))\n"
    "        return 9.0f;\n"
    "    const float2 a = plain_at(was, pa, lim), b = plain_at(now, pb, lim);\n"
    "    return min(a.y, b.y) < 0.5f ? 9.0f : abs(b.x - a.x - lit_by(k, slope, pb, pa));\n"
    "}\n"
    "template <typename M, typename N> static inline float lamp_at(const M was, const N now, float2 old, float2 own, float2 from, float2 lim, float other)\n"
    "{\n"
    "    if (!LAMP_FG)\n"
    "        return 0.0f;\n"
    "    const float2 a = plain_at(was, from, lim), b = plain_at(now, from, lim);\n"
    "    const float x = old.x - a.x, y = own.x - b.x, least = min(abs(x), abs(y));\n"
    "    if (min(min(old.y, own.y), min(a.y, b.y)) < 0.5f || x * y <= 0.0f)\n"
    "        return 0.0f;\n"
    "    // (Where they nearly agree the mean of the two: the least alone is always a little too small.)\n"
    "    return (x < 0.0f ? -1.0f : 1.0f) * (least + 0.5f * min(abs(x - y), 0.3f)) * smoothstep(0.25f, 0.45f, least) * smoothstep(0.2f, 0.5f, other / max(least, 0.01f));\n"
    "}\n"
    "// Light is what a place shows against the bare road known there. Big letters and arrows were known from far away, drawn out\n"
    "// along the road, and the asphalt between them would pass for a shadow. So where paint is known, but road of just the\n"
    "// brightness this place has lies close to it, and the newer frame shows such road beside it that no shadow lay on, the light\n"
    "// is the one that lay here in the frame before.\n"
    "static inline float3 light_of(const K k, const device uint *keys, const device uint *was, T frameB, float3 here, float3 m, float2 p, float2 u, float iz, float2 lim)\n"
    "{\n"
    "    const float3 e = log((here + 3.0f) / (m + 3.0f));\n"
    "    if (dot(e, LUM3) > -0.15f)\n"
    "        return e;\n"
    "    const float4 then = lit_at(was, p, lim);\n"
    "    const float lay = then.w > 0.05f ? min(dot(then.rgb, LUM3), 0.0f) : 0.0f, y = log(dot(here, LUM3) + 3.0f) - lay, paint = log(dot(m, LUM3) + 3.0f) - 0.35f;\n"
    "    if (abs(dot(e, LUM3) - lay) < 0.1f || y > paint)\n"
    "        return e;\n"
    "    const float3 a = carried(cam_of(k, keys, CAM_B_A), float4(u, 1.0f, iz));\n"
    "    if (a.z < 0.1f)\n"
    "        return e;\n"
    "    const float2 q = to_pixel(a.xy / a.z, lim), c = mem_cell_at(was, q, lim, lie_at(was, q, lim).x);\n"
    "    bool known = false, shown = false;\n"
    "    for (int i = 0; i < 8 && !known; ++i) { // (half a metre and a metre along the road, up to a foot across it)\n"
    "        const float4 v = mem_four(was, c + (i < 4 ? float2((i < 2 ? 5.0f : 12.0f) * float(2 * (i & 1) - 1), 0.0f) : float2(0.0f, (i < 6 ? 4.0f : 8.0f) * float(2 * (i & 1) - 1))));\n"
    "        known = v.w > 0.6f && abs(y - log(dot(v.rgb, LUM3) + 3.0f)) < 0.15f;\n"
    "    }\n"
    "    for (int i = 0; i < 8 && known && !shown; ++i) {\n"
    "        const float2 at = p + float2((i < 4 ? 20.0f : 44.0f) * float(2 * (i & 1) - 1), (i & 2) != 0 ? 14.0f : 0.0f) * lim.y / 1080.0f;\n"
    "        const float4 l = lit_at(was, at, lim);\n"
    "        shown = l.w > 0.05f && dot(l.rgb, LUM3) > -0.06f && plain_at(was, at, lim).y > 0.5f && abs(y - log(dot(bilinear(k, frameB, at).rgb, LUM3) + 3.0f)) < 0.15f;\n"
    "    }\n"
    "    return !shown ? e : lay < -0.1f ? then.rgb : float3(0.0f);\n"
    "}\n"
    "kernel void mvfg_lit(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], const device uint *keys [[buffer(1)]],\n"
    "                     const device uint *was [[buffer(2)]], device uint *now [[buffer(3)]], T frameA [[texture(0)]], T frameB [[texture(1)]],\n"
    "                     T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    if (id.x >= LIT_W || id.y >= LIT_H)\n"
    "        return;\n"
    "    float4 sum = float4(0.0f);\n"
    "    float2 lie = float2(0.0f), plain = float2(0.0f);\n"
    "    float tone = 0.0f, shut = 0.0f, mine = 0.0f;\n"
    "    bool roofed = false;\n"
    "    if (now[0] != 0u) { // (Through the windows of a car the road is seen with what they mirror: the car is close above and close below, much nearer than the road.)\n"
    "        const float2 lim = float2(k.osz), p = float2(0.0f, MEM_TOP * lim.y) + (float2(id.xy) + 0.5f) * lim * float2(1.0f, 1.0f - MEM_TOP) / float2(LIT_W, LIT_H);\n"
    "        const float rz = rz_for(k, max(dot(plane_of(now), float3(to_unit(p, lim), 1.0f)), ROAD_FAR));\n"
    "        const int2 o = int2(p / lim * float2(k.rsz));\n"
    "        for (int side = 0; side < 2 && (side == 0 || roofed); ++side) { // (above is asked only where something is close below)\n"
    "            roofed = false;\n"
    "            for (int j = 1; j < 10 && !roofed; ++j)\n"
    "                roofed = rzB(o + int2(0, (side == 0 ? 5 : -5) * j * int(k.rsz.y) / 720)) > 1.4f * rz;\n"
    "        }\n"
    "    }\n"
    "    if (roofed)\n"
    "        shut = mine = 9.0f;\n"
    "    if (now[0] != 0u && !roofed) {\n"
    "        const bool linked = was[0] != 0u && !fresh_cut(k, keys);\n"
    "        const float2 lim = float2(k.osz), cell = lim * float2(1.0f, 1.0f - MEM_TOP) / float2(LIT_W, LIT_H), sc = lim / float2(k.rsz), at = float2(0.0f, MEM_TOP * lim.y);\n"
    "        const float3 plane = plane_of(now);\n"
    "        // (Ground in the shade of a tree is as dark as it was known to be, with the car's own shadow over it or without: it\n"
    "        // does not tell that this one has gone. As dark here as in the frame before, where that shadow lay: it lies there still.)\n"
    "        const float2 mid = at + (float2(id.xy) + 0.5f) * cell, dark = linked ? plain_at(was, mid, lim) : float2(0.0f);\n"
    "        const float4 then = dark.y > 0.5f ? lit_at(was, mid, lim) : float4(0.0f);\n"
    "        const float lay = then.w > 0.05f ? dot(then.rgb, LUM3) : 0.0f;\n"
    "        for (int i = 0; i < 9; ++i) {\n"
    "            const float2 p = at + (float2(id.xy) + (float2(i % 3, i / 3) + 0.5f) / 3.0f) * cell, u = to_unit(p, lim);\n"
    "            const float iz = dot(plane, float3(u, 1.0f)), rz = rz_for(k, iz * exp(rise_at(now, p.y, lim.y))), d = rzB(int2(p / sc));\n"
    "            if (iz < ROAD_FAR || d < 0.95f * rz)\n"
    "                continue;\n"
    "            if (!open_at(k, depthB, k.rsz, p / sc, rz)) {\n"
    "                const int2 o = int2(p / sc);\n"
    "                if (d > 1.12f * rz && !still_at(cam_of(k, keys, CAM_B_A), float2(o) + 0.5f, float2(k.rsz), meters(k, d), mB(o))) {\n"
    "                    // (The camera's own car, or one that keeps up with it, stands still on the screen while the road runs under it.)\n"
    "                    const float3 a = carried(cam_of(k, keys, CAM_B_A), float4(u, 1.0f, iz));\n"
    "                    shut += 1.0f;\n"
    "                    mine += a.z > 0.1f && length(mB(o)) < 0.12f * length((to_pixel(a.xy / a.z, lim) - p) / sc) + 1.0f ? 1.0f : 0.0f;\n"
    "                }\n"
    "                continue;\n"
    "            }\n"
    "            const float own = 1.0f / meters(k, d);\n"
    "            lie += float2(log(own / iz), 1.0f);\n"
    "            const float3 here = bilinear(k, frameB, p).rgb;\n"
    "            plain += float2(log(dot(here, LUM3) + 3.0f), 1.0f);\n"
    "            const float4 m = linked ? road_before(k, keys, was, frameA, depthA, p, u, own) : float4(0.0f);\n"
    "            if (m.w > 0.6f) {\n"
    "                const float bright = log(dot(here, LUM3) + 3.0f);\n"
    "                const bool still = lay < -0.3f && bright < dark.x + 0.15f && bright - log(dot(m.rgb, LUM3) + 3.0f) > lay + 0.25f;\n"
    "                sum += float4(still ? then.rgb : light_of(k, keys, was, frameB, here, m.rgb, p, u, own, lim), 1.0f);\n"
    "                tone += dot(m.rgb, LUM3);\n"
    "            }\n"
    "        }\n"
    "        if (lie.y > 0.0f)\n"
    "            lie = float2(lie.x / lie.y, 1.0f + lie.y / 9.0f);\n"
    "        else if (linked)\n"
    "            lie = lie_before(k, keys, was, plane, to_unit(at + (float2(id.xy) + 0.5f) * cell, lim), lim, rise_at(now, at.y + (float(id.y) + 0.5f) * cell.y, lim.y));\n"
    "        sum.rgb /= max(sum.w, 1.0f);\n"
    "        if (sum.w > 6.0f) { // how the road changed on its own: as it comes nearer, and with the exposure\n"
    "            const float3 e = abs(sum.rgb);\n"
    "            const float far_ = max(max(e.x, e.y), e.z) / 0.15f, w = 1.0f / (1.0f + far_ * far_ * far_ * far_);\n"
    "            device atomic_int *row = (device atomic_int *)(now + ROW_AT + 4u * (id.y * ROWS / LIT_H * TONES + min(uint(tone / sum.w / TONE), TONES - 1u)));\n"
    "            for (int c = 0; c < 3; ++c)\n"
    "                atomic_fetch_add_explicit(row + c, int(sum[c] * w * 65536.0f), memory_order_relaxed);\n"
    "            atomic_fetch_add_explicit(row + 3, int(w * 256.0f), memory_order_relaxed);\n"
    "        }\n"
    "    }\n"
    "    // (Sure by the ninth; 0 = nothing known; -1 = something that moves by itself stands here, -2: it keeps up with the camera.)\n"
    "    device uint *o = now + RAW_AT + 3u * (id.y * LIT_W + id.x);\n"
    "    const float sure = sum.w > 0.0f ? sum.w / 9.0f : mine > 2.0f ? -2.0f : shut > 2.0f ? -1.0f : 0.0f;\n"
    "    o[0] = as_type<uint>(half2(sum.xy)); o[1] = as_type<uint>(half2(float2(sum.z, sure)));\n"
    "    o[2] = as_type<uint>(half2(half(tone / max(sum.w, 1.0f)), half(plain.y > 5.0f ? plain.x / plain.y : 0.0f)));\n"
    "    now[LIE_AT + id.y * LIT_W + id.x] = as_type<uint>(half2(lie));\n"
    "}\n"
    "// What the car hides of a row is not known, but the road to its left and right is: how much brighter that is half way\n"
    "// between the two frames than the newer one shows it in this very row, and how bright. The shadow of a bridge that comes\n"
    "// by crosses all of it, and what only one side has is a sign's shadow, or a tree's. Four halves a row: how much brighter,\n"
    "// how bright, whether it is known, and how much a shadow moves there (against the older frame too).\n"
    "static inline float agreed(float2 v) // what the left and the right have in common; 9 = not known there\n"
    "{\n"
    "    return max(v.x, v.y) > 8.0f || v.x * v.y <= 0.0f ? 0.0f : abs(v.x) < abs(v.y) ? v.x : v.y;\n"
    "}\n"
    "static inline float middle_of(thread float *v, int n) // the middle one of a few\n"
    "{\n"
    "    for (int i = 1; i < n; ++i)\n"
    "        for (int j = i; j > 0 && v[j - 1] > v[j]; --j) { const float x = v[j]; v[j] = v[j - 1]; v[j - 1] = x; }\n"
    "    return v[n / 2];\n"
    "}\n"
    "static inline void beside(const K k, const device uint *keys, const device uint *was, device uint *now, uint j, int2 side, int low)\n"
    "{\n"
    "    float2 newer = float2(9.0f), older = float2(9.0f), bright = float2(0.0f);\n"
    "    float mixed = 0.0f;\n"
    "    if (now[0] != 0u && was[0] != 0u && !fresh_cut(k, keys)) {\n"
    "        const float2 lim = float2(k.osz);\n"
    "        const Cam to_b = cam_of(k, keys, CAM_B_HALF), to_a = cam_of(k, keys, CAM_A_HALF);\n"
    "        for (int h = 0; h < 2 && side[1] >= 0; ++h) {\n"
    "            float at[9], by_b[9], by_a[9];\n"
    "            int n_ = 0, m_ = 0;\n"
    "            for (int n = 0; n < 9; ++n) {\n"
    "                const int x = side[h] + (h == 0 ? -1 : 1) * (4 + 5 * n);\n"
    "                if (x < 1 || x >= int(LIT_W) - 1) break;\n"
    "                const float2 c = float2((float(x) + 0.5f) / float(LIT_W) * lim.x, row_of(j, lim.y)), u = to_unit(c, lim);\n"
    "                const float iz = dot(plane_of(now), float3(u, 1.0f));\n"
    "                const float3 a = carried(to_b, float4(u, 1.0f, iz)), b = carried(to_a, float4(u, 1.0f, iz));\n"
    "                if (iz < ROAD_FAR || min(a.z, b.z) < 0.1f) continue;\n"
    "                const float2 pa = to_pixel(a.xy / a.z, lim), pb = to_pixel(b.xy / b.z, lim), slope = slope_at(k, keys, c);\n"
    "                // (Not from beside the car itself: its own shadow lies there, and stays where it is.)\n"
    "                const bool out = (pa.x / lim.x * float(LIT_W) - float(side[h])) * (h == 0 ? -1.0f : 1.0f) > 3.0f;\n"
    "                const float2 va = out ? plain_at(was, pa, lim) : float2(0.0f), vb = all(pb >= 0.0f) && all(pb < lim) ? plain_at(now, pb, lim) : float2(0.0f);\n"
    "                const float wa = va.y > 0.6f ? 1.0f : 0.0f, wb = vb.y > 0.6f ? 1.0f : 0.0f;\n"
    "                const float2 own = plain_at(now, c, lim), old = plain_at(was, c, lim);\n"
    "                if (wa + wb == 0.0f || own.y < 0.6f) continue;\n"
    "                const float other = other_light(k, was, now, slope, pa, pb, lim), la = lamp_at(was, now, old, own, pa, lim, other), lb = lamp_at(was, now, old, own, pb, lim, other);\n"
    "                const float then = (wa * (va.x + lit_by(k, slope, c, pa) + la) + wb * (vb.x + lit_by(k, slope, c, pb) + lb)) / (wa + wb);\n"
    "                at[n_] = then; by_b[n_++] = then - own.x;\n"
    "                if (old.y > 0.6f) by_a[m_++] = then - old.x;\n"
    "            }\n"
    "            if (n_ > 2) {\n"
    "                newer[h] = middle_of(by_b, n_); bright[h] = middle_of(at, n_);\n"
    "                mixed = max(mixed, by_b[n_ * 3 / 4] - by_b[n_ / 4]);\n"
    "            }\n"
    "            if (m_ > 2) older[h] = middle_of(by_a, m_);\n"
    "        }\n"
    "        // (and where that was)\n"
    "        if (j == LIT_H - 1u) {\n"
    "            now[SIDE_AT + 2u * LIT_H] = uint(clamp(side[0], 0, int(LIT_W))); now[SIDE_AT + 2u * LIT_H + 1u] = uint(clamp(side[1], 0, int(LIT_W)));\n"
    "            now[SIDE_AT + 2u * LIT_H + 2u] = uint(low);\n"
    "        }\n"
    "    }\n"
    "    const float known = max(newer.x, newer.y) < 8.0f ? 1.0f - smoothstep(0.3f, 0.6f, mixed) : 0.0f, e = agreed(newer); // (not the spots of light under a tree)\n"
    "    now[SIDE_AT + 2u * j] = as_type<uint>(half2(e, abs(newer.x) < abs(newer.y) ? bright.x : bright.y));\n"
    "    now[SIDE_AT + 2u * j + 1u] = as_type<uint>(half2(known, max(abs(e), abs(agreed(older)))));\n"
    "}\n"
    "template <typename M> static inline float4 beside_at(const M m, float2 p, float2 size) // the same for a place, over a few rows\n"
    "{\n"
    "    const float y = cell_at(p, size).y;\n"
    "    const int i = int(y);\n"
    "    float4 sum = float4(0.0f);\n"
    "    float all_ = 0.0f;\n"
    "    for (int j = i - 1; j <= i + 2; ++j) {\n"
    "        const M c = m + SIDE_AT + 2u * uint(clamp(j, 0, int(LIT_H) - 1));\n"
    "        const float4 v = float4(float2(as_type<half2>(c[0])), float2(as_type<half2>(c[1])));\n"
    "        const float w = max(2.0f - abs(y - float(j)), 0.0f);\n"
    "        sum += float4(v.xy * v.z, v.z, v.w * v.z) * w; all_ += w;\n"
    "    }\n"
    "    return float4(sum.xy / max(sum.z, 1e-3f), sum.z / all_, sum.w / max(sum.z, 1e-3f));\n"
    "}\n"
    "template <typename M> static inline bool spotted(const M now) { return as_type<float>(now[SPOTS_AT]) > 0.14f; } // spots of light and shade run by\n"
    "template <typename M> static inline bool some_spots(const M m) { return as_type<float>(m[SPOTS_AT]) > 0.07f; }\n"
    "static inline bool spots_known(constant uint *was, constant uint *now) { return SHADE_FG && spotted(now) && some_spots(was) && as_type<float>(now[7]) > SPOT_AFTER * as_type<float>(now[WAY_AT + 11u]); } // (13 frames or more since a cut)\n"
    "static inline float changing(float a, float b, float4 by) // how much brighter a place is half way than the newer frame has it: no further than the road beside the car is, and what is dark in both frames is the car's own shadow\n"
    "{\n"
    "    return by.x > 0.0f ? clamp(min(by.y, a) - b, 0.0f, by.x) : clamp(by.y - b, by.x, 0.0f);\n"
    "}\n"
    "// Shaded road darkens more than sunlit road as it comes nearer: what was counted for each row and tone, evened out over\n"
    "// the ones beside it, those few places tell about more than those many do. One group of threads.\n"
    "kernel void mvfg_tones(uint lane [[thread_index_in_threadgroup]], constant K &kc [[buffer(0)]], const device uint *keys [[buffer(1)]],\n"
    "                       const device uint *was [[buffer(2)]], device uint *now [[buffer(3)]])\n"
    "{\n"
    "    // (Where the camera's own car is, in a row or above it, and its lowest row.)\n"
    "    threadgroup int2 ends[LIT_H];\n"
    "    threadgroup float2 spots[LIT_H];\n"
    "    threadgroup float sunny[LIT_H];\n"
    "    // A cut also invalidates the prior brightness peak and shade counters.\n"
    "    const bool linked = was[0] != 0u && !fresh_cut(kc, keys);\n"
    "    if (lane < LIT_H) {\n"
    "        int2 e = int2(int(LIT_W), -1);\n"
    "        for (int d = 0; d < 2 && lane >= LIT_H * 3u / 10u && (lane & 1u) == 0u; ++d) // (what hangs together with it, from the middle outwards)\n"
    "            for (int x = int(LIT_W) / 2 - d, gap = 0, most = 24; x >= int(LIT_W) / 5 && x < int(LIT_W) * 4 / 5 && gap < most; x += 1 - 2 * d, ++gap)\n"
    "                if (float2(as_type<half2>(now[RAW_AT + 3u * (lane * LIT_W + uint(x)) + 1u])).y < -1.5f) {\n"
    "                    e = int2(min(e.x, x), max(e.y, x));\n"
    "                    gap = 0; most = 4;\n"
    "                }\n"
    "        ends[lane] = e;\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (lane < LIT_H) {\n"
    "        int2 side = int2(int(LIT_W), -1);\n"
    "        int low = 0;\n"
    "        for (uint y = 0u; y <= max(lane, LIT_H * 6u / 10u); ++y)\n"
    "            if (ends[y].y >= 0) { side = int2(min(side.x, ends[y].x), max(side.y, ends[y].y)); low = int(y); }\n"
    "        beside(kc, keys, was, now, lane, side, low);\n"
    "        // (And how much the road close to it changed at the same places of the screen: in a street under trees spots of light and\n"
    "        // shade run by. Not on a highway: there it is a gantry or a bridge.)\n"
    "        float2 u = float2(0.0f);\n"
    "        float top = 0.0f;\n"
    "        if (now[0] != 0u && linked && lane >= LIT_H * 3u / 10u && cam_of(kc, keys, CAM_B_A).w.w < SPOT_WAY)\n"
    "            for (int x = max(side.x - 40, 0) + int(lane % 3u) * 2; x <= min(side.y + 40, int(LIT_W) - 1); x += 6) {\n"
    "                const uint c = RAW_AT + 3u * (lane * LIT_W + uint(x)) + 2u;\n"
    "                const float a = float(as_type<half2>(was[c]).y), b = float(as_type<half2>(now[c]).y);\n"
    "                if (min(a, b) > 0.0f) u += float2(min(abs(a - b), 0.5f), 1.0f);\n"
    "                top = max(top, b);\n"
    "            }\n"
    "        spots[lane] = u; sunny[lane] = top;\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (lane == 0u) {\n"
    "        float2 u = float2(0.0f);\n"
    "        float top = 0.0f;\n"
    "        for (uint y = 0u; y < LIT_H; ++y) { u += spots[y]; top = max(top, sunny[y]); }\n"
    "        now[SUNNY_AT] = as_type<uint>(max(top, linked ? as_type<float>(was[SUNNY_AT]) - 0.02f : 0.0f));\n"
    "        now[SPOTS_AT] = as_type<uint>(u.y > 17.0f && cam_of(kc, keys, CAM_B_A).w.w < SPOT_WAY ? u.x / u.y : 0.0f);\n"
    "    }\n"
    "    if (lane >= ROWS * TONES)\n"
    "        return;\n"
    "    const int r = int(lane / TONES), t = int(lane % TONES);\n"
    "    float4 sum = float4(0.0f);\n"
    "    for (int y = 0; y < int(ROWS); ++y)\n"
    "        for (int x = 0; x < int(TONES); ++x) {\n"
    "            const device int *c = (const device int *)(now + ROW_AT) + 4 * (y * int(TONES) + x);\n"
    "            const float dy = float(y - r), dx = float(x - t), w = exp(-(dy * dy) / 1.0f - (dx * dx) / 0.7f) + 1e-5f;\n"
    "            sum += w * float4(float3(float(c[0]), float(c[1]), float(c[2])) / 65536.0f, float(c[3]) / 256.0f);\n"
    "        }\n"
    "    float3 e = sum.w > 1e-3f ? sum.rgb / (sum.w + 0.05f) : float3(0.0f);\n"
    "    // (On all its way the road's colour changes by a few hundredths, less than this tells wrong in one step: what the car\n"
    "    // hides for ten of them turned brown.)\n"
    "    e = mix(float3(dot(e, LUM3)), e, 0.15f);\n"
    "    now[TONE_AT + 2u * lane] = as_type<uint>(half2(e.xy)); now[TONE_AT + 2u * lane + 1u] = as_type<uint>(half2(e.z, 0.0h));\n"
    "}\n"
    "template <typename M> static inline float3 changed(const M now, float2 p, float2 size, float3 c) // a logarithm a colour: how road like this, at this place, changed since the frame before\n"
    "{\n"
    "    const float2 at = clamp(float2(dot(c, LUM3) / TONE - 0.5f, (p.y / size.y - MEM_TOP) / (1.0f - MEM_TOP) * float(ROWS) - 0.5f), float2(0.0f), float2(TONES, ROWS) - 1.001f);\n"
    "    const uint2 i = uint2(at);\n"
    "    const float2 f = at - float2(i);\n"
    "    const M e = now + TONE_AT + 2u * (i.y * TONES + i.x);\n"
    "    float3 sum = float3(0.0f);\n"
    "    for (uint j = 0u; j < 4u; ++j) {\n"
    "        const M v = e + 2u * ((j & 1u) + (j >> 1) * TONES);\n"
    "        sum += float3(float2(as_type<half2>(v[0])), float2(as_type<half2>(v[1])).x) * ((j & 1u) != 0u ? f.x : 1.0f - f.x) * (j > 1u ? f.y : 1.0f - f.y);\n"
    "    }\n"
    "    return sum;\n"
    "}\n"
    "// Paint, joints and cracks a little out of place leave narrow streaks in the light; a shadow of the car is broad. Each\n"
    "// cell takes the middle one of seven in its row, and of three rows.\n"
    "// (Lighter than the bare road by much: that was seen in the shadow of another car, and is bare only now. A lamp's light\n"
    "// that stands still on the screen lies on the road as it comes; as much of it is kept as a step makes.)\n"
    "#define COLD_WAY 34.0f\n"
    "#define WIDE_AT clamp(5.5f * dot(plane_of(now), float3(to_unit(float2(0.0f, MEM_TOP * lim.y) + (float2(id.xy) + 0.5f) * cell, lim), 1.0f)), 0.1f, 1.2f)\n"
    "kernel void mvfg_calm(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], const device uint *keys [[buffer(1)]],\n"
    "                      const device uint *was [[buffer(2)]], device uint *now [[buffer(3)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    if (id.x >= LIT_W || id.y >= LIT_H)\n"
    "        return;\n"
    "    const float2 lim = float2(k.osz), cell = lim * float2(1.0f, 1.0f - MEM_TOP) / float2(LIT_W, LIT_H);\n"
    "    device uint *o = now + LIT_AT + 2u * (id.y * LIT_W + id.x);\n"
    "    if (now[0] == 0u) {\n"
    "        o[0] = 0u; o[1] = 0u;\n"
    "        return;\n"
    "    }\n"
    "    const device uint *raw = now + RAW_AT;\n"
    "    const uint at = 3u * (id.y * LIT_W + id.x);\n"
    "    const float sure = float2(as_type<half2>(raw[at + 1u])).y;\n"
    "    device uint *deep = now + NEAR_AT + id.y * LIT_W + id.x;\n"
    "    const half bright = as_type<half2>(raw[at + 2u]).y;\n"
    "    o[0] = 0u; o[1] = 0u;\n"
    "    deep[0] = as_type<uint>(half2(0.0h, bright));\n"
    "    if (sure < 0.0f)\n"
    "        return;\n"
    "    // Whether a car is close enough to throw a shadow here, and whether it is the camera's own. Until that one has driven\n"
    "    // past all the road it hid at first its shadow is known in parts only: close to it the light is noted but not used yet.\n"
    "    const bool cold = as_type<float>(now[7]) < COLD_WAY;\n"
    "    bool near_ = false, own_ = false;\n"
    "    if (cold || sure == 0.0f) {\n"
    "        const float wide = WIDE_AT;\n"
    "        for (int y = -7; y <= 1 && !own_; ++y)\n"
    "            for (int x = -6; x <= 6 && !own_; ++x) {\n"
    "                const int2 c = int2(id.xy) + int2(float2(float(x) * 13.0f, float(y) * 4.0f) * wide);\n"
    "                if (any(c < 0) || c.x >= int(LIT_W) || c.y >= int(LIT_H)) continue;\n"
    "                const float v = float2(as_type<half2>(raw[3u * uint(c.y * int(LIT_W) + c.x) + 1u])).y;\n"
    "                near_ = near_ || v < 0.0f;\n"
    "                own_ = v < -1.5f;\n"
    "            }\n"
    "    }\n"
    "    const float most_ = cold && own_ ? 0.06f : 1.0f;\n"
    "    if (sure == 0.0f) {\n"
    "        // Open road, but never seen before. No car's shadow lies on it when none is close enough to throw one (two and a half\n"
    "        // metres to either side), or when it and what is around it are as bright as the brightest road to either side:\n"
    "        // farther around where the camera's own car is close, its shadow is there in every frame. Else that shadow lies\n"
    "        // where it lay in the frame before.\n"
    "        bool clear = !near_;\n"
    "        if (near_) {\n"
    "            const float wide = WIDE_AT;\n"
    "            float most = 0.0f, next = 0.0f;\n"
    "            for (int x = -10; x <= 10; ++x) {\n"
    "                const int c = int(id.x) + int(float(x) * 8.0f * wide);\n"
    "                if (c < 0 || c >= int(LIT_W)) continue;\n"
    "                const float b = float(as_type<half2>(raw[3u * (id.y * LIT_W + uint(c)) + 2u]).y);\n"
    "                if (b > most) { next = most; most = b; } else next = max(next, b);\n"
    "            }\n"
    "            clear = true;\n"
    "            const int2 r = own_ ? int2(3, 2) : int2(1, 1);\n"
    "            for (int y = -r.y; y <= r.y && clear; ++y)\n"
    "                for (int x = -r.x; x <= r.x && clear; ++x) {\n"
    "                    const int2 c = clamp(int2(id.xy) + int2(x, y), int2(0), int2(LIT_W, LIT_H) - 1);\n"
    "                    const float2 v = float2(float(as_type<half2>(raw[3u * uint(c.y * int(LIT_W) + c.x) + 2u]).y), float2(as_type<half2>(raw[3u * uint(c.y * int(LIT_W) + c.x) + 1u])).y);\n"
    "                    clear = v.x > next - 0.1f || (v.x <= 0.0f && v.y >= 0.0f && any(c != int2(id.xy)));\n"
    "                }\n"
    "        }\n"
    "        if (!clear && was[0] != 0u && !fresh_cut(k, keys)) {\n"
    "            const device uint *l = was + LIT_AT + 2u * (id.y * LIT_W + id.x);\n"
    "            const float2 zw = float2(as_type<half2>(l[1]));\n"
    "            // (After a turn, or for long, only a shadow is: where there was none one may have moved to since, and the road\n"
    "            // must not pass for dark.)\n"
    "            const bool deep_ = dot(float3(float2(as_type<half2>(l[0])), zw.x), LUM3) < -0.12f;\n"
    "            const float stays = deep_ ? min(0.1f, most_) : cold ? 0.0f : min(zw.y, 0.1f) * (0.99f - 2.0f * abs(cam_of(k, keys, CAM_B_A).x.z));\n"
    "            if (zw.y >= 0.05f && stays > 0.05f) {\n"
    "                o[0] = l[0]; o[1] = as_type<uint>(half2(half(zw.x), half(stays)));\n"
    "                return;\n"
    "            }\n"
    "        }\n"
    "        o[1] = as_type<uint>(half2(0.0h, clear ? half(min(0.1f, most_)) : 0.0h));\n"
    "        return;\n"
    "    }\n"
    "    const float2 own = float2(0.0f, MEM_TOP * lim.y) + (float2(id.xy) + 0.5f) * cell;\n"
    "    const float3 self = float3(float2(as_type<half2>(raw[at])), float2(as_type<half2>(raw[at + 1u])).x) - changed(now, own, lim, float3(float(as_type<half2>(raw[at + 2u]).x)));\n"
    "    // (Most of the road has no light worth a look at its neighbours.)\n"
    "    float most = abs(dot(self, LUM3));\n"
    "    for (int j = 0; j < 4 && most < 0.05f; ++j) {\n"
    "        const int x = clamp(int(id.x) + (j < 2 ? 4 * j - 2 : 0), 0, int(LIT_W) - 1), y = clamp(int(id.y) + (j < 2 ? 0 : 4 * j - 10), 0, int(LIT_H) - 1);\n"
    "        const uint c = 3u * uint(y * int(LIT_W) + x);\n"
    "        const float2 zw = float2(as_type<half2>(raw[c + 1u]));\n"
    "        if (zw.y >= 0.3f)\n"
    "            most = max(most, abs(dot(float3(float2(as_type<half2>(raw[c])), zw.x) - changed(now, own, lim, float3(float(as_type<half2>(raw[c + 2u]).x))), LUM3)));\n"
    "    }\n"
    "    if (most < 0.05f) {\n"
    "        const float3 e = self;\n"
    "        o[0] = as_type<uint>(half2(e.xy)); o[1] = as_type<uint>(half2(float2(e.z, min(sure, most_))));\n"
    "        return;\n"
    "    }\n"
    "    float4 row[3];\n"
    "    float low = 0.0f;\n"
    "    int rows = 0;\n"
    "    for (int y = max(int(id.y) - 2, 0); y <= min(int(id.y) + 2, int(LIT_H) - 1); ++y) {\n"
    "        const bool close = abs(y - int(id.y)) < 2; // (its edge is soft over two rows)\n"
    "        float4 v[7];\n"
    "        int n = 0;\n"
    "        for (int x = max(int(id.x) - 3, 0); x <= min(int(id.x) + 3, int(LIT_W) - 1); ++x) {\n"
    "            const uint c = 3u * uint(y * int(LIT_W) + x);\n"
    "            const float2 zw = float2(as_type<half2>(raw[c + 1u]));\n"
    "            if (zw.y < 0.3f) continue;\n"
    "            const float2 p = float2(0.0f, MEM_TOP * lim.y) + (float2(int2(x, y)) + 0.5f) * cell;\n"
    "            const float3 e = float3(float2(as_type<half2>(raw[c])), zw.x) - changed(now, p, lim, float3(float(as_type<half2>(raw[c + 2u]).x)));\n"
    "            const float l = dot(e, LUM3);\n"
    "            low = min(low, l);\n"
    "            if (!close) continue;\n"
    "            int i = n++;\n"
    "            for (; i > 0 && v[i - 1].w > l; --i) v[i] = v[i - 1];\n"
    "            v[i] = float4(e, l);\n"
    "        }\n"
    "        if (n > 0) {\n"
    "            const float4 m = v[n / 2];\n"
    "            int i = rows++;\n"
    "            for (; i > 0 && row[i - 1].w > m.w; --i) row[i] = row[i - 1];\n"
    "            row[i] = m;\n"
    "        }\n"
    "    }\n"
    "    const float3 e = rows > 0 ? row[rows / 2].rgb : self;\n"
    "    o[0] = as_type<uint>(half2(e.xy)); o[1] = as_type<uint>(half2(float2(e.z, min(sure, most_))));\n"
    "    deep[0] = as_type<uint>(half2(half(low), bright));\n"
    "}\n"
    "// What the pass that draws asks of a cell of the light and all around it, once for all its pixels: CELL_OPEN: they show open\n"
    "// road, CELL_PLAIN: in no light but its own, so faint that nothing is made of it, CELL_UNLIT: whose light is not known yet,\n"
    "// CELL_KNOWN: whose light is known, CELL_STRIP: a shadow may cross the strip behind the car here.\n"
    "#define CELL_OPEN 1u\n"
    "#define CELL_PLAIN 2u\n"
    "#define CELL_UNLIT 4u\n"
    "#define CELL_STRIP 8u\n"
    "#define CELL_KNOWN 16u\n"
    "static inline uint plain_cell(const device uint *m, int2 o)\n"
    "{\n"
    "    if (m[0] == 0u)\n"
    "        return 0u;\n"
    "    uint is = CELL_OPEN | CELL_PLAIN | CELL_UNLIT | CELL_KNOWN;\n"
    "    for (int i = 0; i < 9 && (is & CELL_OPEN) != 0u; ++i) {\n"
    "        const int2 c = clamp(o + int2(i % 3, i / 3) - 1, int2(0), int2(LIT_W, LIT_H) - 1);\n"
    "        const uint n = uint(c.y) * LIT_W + uint(c.x);\n"
    "        const float4 l = float4(float2(as_type<half2>(m[LIT_AT + 2u * n])), float2(as_type<half2>(m[LIT_AT + 2u * n + 1u])));\n"
    "        if (as_type<half2>(m[LIE_AT + n]).y < 1.99h)\n"
    "            is = 0u;\n"
    "        if (l.w < 0.09f || abs(dot(l.rgb, LUM3)) > PLAIN_LIT || as_type<half2>(m[NEAR_AT + n]).x < -0.06h)\n"
    "            is &= ~CELL_PLAIN;\n"
    "        if (l.w >= 0.07f)\n"
    "            is &= ~CELL_UNLIT;\n"
    "        if (l.w < 0.085f)\n"
    "            is &= ~CELL_KNOWN;\n"
    "    }\n"
    "    const float x0 = float(m[SIDE_AT + 2u * LIT_H]), x1 = float(m[SIDE_AT + 2u * LIT_H + 1u]), y1 = float(m[SIDE_AT + 2u * LIT_H + 2u]);\n"
    "    if (x1 > x0 && min(float(o.x) - x0, x1 - float(o.x)) > -14.0f && float(o.y) - y1 > -4.0f && !spotted(m))\n"
    "        for (int j = max(o.y - 2, 0); j <= min(o.y + 3, int(LIT_H) - 1); ++j) {\n"
    "            const half2 v = as_type<half2>(m[SIDE_AT + 2u * uint(j) + 1u]);\n"
    "            if (v.x > 0.0h && v.y > 0.1h)\n"
    "                is |= CELL_STRIP;\n"
    "        }\n"
    "    return is;\n"
    "}\n"
    "kernel void mvfg_memory(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], const device uint *keys [[buffer(1)]],\n"
    "                        const device uint *was [[buffer(2)]], device uint *now [[buffer(3)]], T frameB [[texture(1)]], T depthB [[texture(2)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    if (id.x >= MEM_W || id.y >= MEM_H)\n"
    "        return;\n"
    "    const bool linked = was[0] != 0u && !fresh_cut(k, keys);\n"
    "    if (id.x < LIT_W && id.y < LIT_H) { // (a word of the light's raw cells that is done with; for how many frames on end it was dark here, and how close such a place is)\n"
    "        const uint c = id.y * LIT_W + id.x, n = linked ? (was[RAW_AT + 3u * c] >> 8) & 15u : 0u;\n"
    "        const float is = float(as_type<half2>(now[NEAR_AT + c]).y);\n"
    "        float most = 0.0f;\n"
    "        // (The car's own shadow lies about the car. What stays dark well to the side of it is a verge in the shade.)\n"
    "        const float x0 = float(now[SIDE_AT + 2u * LIT_H]), x1 = float(now[SIDE_AT + 2u * LIT_H + 1u]);\n"
    "        const float about = x1 > x0 ? 1.0f - smoothstep(0.6f, 0.9f, max(x0 - float(id.x), float(id.x) - x1) / (x1 - x0)) : 1.0f;\n"
    "        if (SHADE_FG && about > 0.0f && now[0] != 0u && linked && some_spots(now))\n"
    "            for (int j = 0; j < 81; ++j) {\n"
    "                const int2 d = int2(j % 9, j / 9) - 4, e = clamp(int2(id.xy) + d, int2(0), int2(LIT_W, LIT_H) - 1);\n"
    "                most = max(most, smoothstep(SPOT_LEAST, SPOT_SURE, float((was[RAW_AT + 3u * (uint(e.y) * LIT_W + uint(e.x))] >> 8) & 15u)) * saturate(1.0f + SPOT_EDGE - SPOT_EDGE * length(float2(d))));\n"
    "            }\n"
    "        now[RAW_AT + 3u * c] = plain_cell(now, int2(id.xy)) | (now[0] == 0u ? 0u : is <= 0.0f ? n : is < as_type<float>(now[SUNNY_AT]) - 0.5f ? min(n + 1u, 15u) : 0u) << 8 | uint(255.0f * most * about) << 12;\n"
    "    }\n"
    "    device uint *cell = now + MEM_AT + id.y * MEM_W + id.x;\n"
    "    if (now[0] == 0u) {\n"
    "        cell[0] = 0u;\n"
    "        return;\n"
    "    }\n"
    "    // The ground of this cell, as the newer frame's camera has it: where the upright through it meets the plane, give or\n"
    "    // take what the ground lies beside the plane there.\n"
    "    const float2 g = (float2(chart_first(now) + int2(id.xy)) + 0.5f) * MEM_CELL, lim = float2(k.osz), sc = lim / float2(k.rsz);\n"
    "    const float3 plane = plane_of(now), o = moved(now, CHART_BACK, float4(g.x, 0.0f, g.y, 1.0f)), up = float3(row_at(now, CHART_BACK, 0u).y, row_at(now, CHART_BACK, 1u).y, row_at(now, CHART_BACK, 2u).y);\n"
    "    const float along = 1.0f / dot(plane, up), base = dot(plane, o);\n"
    "    float3 at = o + up * ((1.0f - base) * along);\n"
    "    float2 lie = at.z > 1.0f ? lie_at(now, to_pixel(at.xy / at.z, lim), lim) : float2(0.0f);\n"
    "    if (at.z > 1.0f)\n"
    "        at = o + up * ((exp(-lie.x) - base) * along);\n"
    "    for (int i = 0; i < 3 && abs(lie.x) > 0.03f && at.z > 1.0f; ++i) { // (on a rise the lie changes from row to row)\n"
    "        lie = lie_at(now, to_pixel(at.xy / at.z, lim), lim);\n"
    "        at = o + up * ((exp(-lie.x) - base) * along);\n"
    "    }\n"
    "    // What was known: the very same cell, unless the chart has begun anew.\n"
    "    uint had = 0u;\n"
    "    if (linked) {\n"
    "        if (now[CHART_SAME] != 0u) {\n"
    "            const int2 c = int2(id.xy) + chart_first(now) - chart_first(was);\n"
    "            had = all(c >= 0) && all(c < int2(MEM_W, MEM_H)) ? was[MEM_AT + uint(c.y) * MEM_W + uint(c.x)] : 0u;\n"
    "        } else {\n"
    "            const float4 v = mem_sixteen(was, moved(now, CHART_WAS, float4(at, 1.0f)).xz / MEM_CELL - float2(chart_first(was)) - 0.5f);\n"
    "            const uint3 c = uint3(clamp(v.rgb * (1023.0f / 320.0f) + 0.5f, 0.0f, 1023.0f));\n"
    "            had = v.w > 0.6f ? c.x | (c.y << 10) | (c.z << 20) | (1u << 30) : 0u;\n"
    "        }\n"
    "    }\n"
    "    const float iz = 1.0f / max(at.z, 1e-3f);\n"
    "    const float2 p = to_pixel(at.xy * iz, lim);\n"
    "    if (at.z < 1.0f || iz < ROAD_FAR || any(p < 1.0f) || any(p >= lim - 1.0f) || p.y < MEM_TOP * lim.y) {\n"
    "        cell[0] = had;\n"
    "        return;\n"
    "    }\n"
    "    bool seen = open_at(k, depthB, k.rsz, p / sc, rz_for(k, iz));\n"
    "    float dark = 0.0f, own = 0.0f, sure = 1.0f;\n"
    "    float3 n = float3(0.0f);\n"
    "    if (seen) {\n"
    "        const float4 l = lit_at(now, p, lim);\n"
    "        const float3 s = cast_(l.rgb);\n"
    "        seen = l.w > 0.05f; // (no light is known here: it may be the shadow of what stands close by)\n"
    "        sure = open_part(lie); // (towards what hides the road the old one stays by degrees: no seam where one frame's part ends)\n"
    "        const float r = 12.0f * lim.y / 1080.0f;\n"
    "        dark = own = dot(s, LUM3);\n"
    "        for (int j = 0; j < 4; ++j)\n"
    "            dark = min(dark, dot(lit_at(now, p + float2(j < 2 ? j * 2 - 1 : 0, j < 2 ? 0 : j * 2 - 5) * r, lim).rgb, LUM3));\n"
    "        n = bilinear(k, frameB, p).rgb * exp(-shadow(s));\n"
    "        seen = seen && (had != 0u || dark > -0.2f); // (first seen in the shadow of a car: how bright it is without is a guess, and it leaves that shadow soon)\n"
    "    }\n"
    "    float3 c = n;\n"
    "    bool known = seen;\n"
    "    if ((!seen || dark < -0.1f || sure < 1.0f) && had != 0u) {\n"
    "        // What is seen is kept as the light far from the car shows it. In a shadow of the car and close to one the\n"
    "        // finer picture would keep the shadow's edge, so there the road carried so far stays where it is lighter.\n"
    "        const float3 m = mem_cell(had).rgb, a = carried(cam_of(k, keys, CAM_B_A), float4(to_unit(p, lim), 1.0f, iz));\n"
    "        const float3 e = m * (a.z > 0.1f ? lit_for(k, slope_at(k, keys, p), p, to_pixel(a.xy / a.z, lim)) : 1.0f) * exp(changed(now, p, lim, m));\n"
    "        c = !seen ? e : mix(n, e, max(1.0f - sure, max(smoothstep(0.1f, 0.25f, log((dot(e, LUM3) + 3.0f) / (dot(n, LUM3) + 3.0f))) * smoothstep(0.1f, 0.2f, -dark), smoothstep(0.2f, 0.4f, -own))));\n"
    "        known = true;\n"
    "    }\n"
    "    const uint3 w = uint3(clamp(c * (1023.0f / 320.0f) + 0.5f, 0.0f, 1023.0f));\n"
    "    cell[0] = known ? w.x | (w.y << 10) | (w.z << 20) | (1u << 30) : 0u;\n"
    "}\n"
    "// Brighter than the bare road by much: only as much as both frames have here. A lamp's light stands still on the screen,\n"
    "// paint that was not known so white runs by.\n"
    "static inline float3 light_in(float4 la, float4 lb, float wa, float wb)\n"
    "{\n"
    "    const float3 e = (la.rgb * wa + lb.rgb * wb) / max(wa + wb, 1e-6f);\n"
    "    const float l = dot(e, LUM3), both = min(la.w > 0.05f ? dot(la.rgb, LUM3) : 0.0f, lb.w > 0.05f ? dot(lb.rgb, LUM3) : 0.0f);\n"
    "    return l > 0.05f ? e * min(max(both, 0.05f) / l, 1.0f) : e;\n"
    "}\n"
    "// The road beside and behind the car, before all else is made: each frame gives the ground it shows, brought to the light\n"
    "// of this place, or the bare road it was seen to be before. True where it is made. What this does not know, just after a\n"
    "// cut for one, is left to the passes after it.\n"
    "// Ground behind the camera's own car that the older frame does not show, and nothing is known of it: the newer frame's\n"
    "// picture of this very place, half way between the brightness of the two. The shadow under the car stays whole there,\n"
    "// and the road looks the same half a step further on. False where it was not that car that hid it.\n"
    "static inline bool hold_at(const K k, int2 p, constant uint *was, constant uint *now, T frameA, T frameB, T depthA, T mvA, bool newer, float2 at, float2 to, float rz, float way, float2 slope, thread float3 &o)\n"
    "{\n"
    "    const float2 lim = float2(k.osz), c = float2(p) + 0.5f;\n"
    "    const int2 q = int2(at * float2(k.rszA) / lim);\n"
    "    const float2 a = plain_at(was, c, lim), b = plain_at(now, c, lim);\n"
    "    // (Or it shows it in a shadow that stays where it is on the screen, and the newer one does not show it any more.)\n"
    "    const bool only = any(to < 1.0f) || any(to >= lim - 1.0f);\n"
    "    // (Spots of light and shade under a tree lie on the road and run along with it. The car's own shadow does not: it is as\n"
    "    // dark at this place in both frames, and around it.)\n"
    "    const float4 by = beside_at(now, c, lim); // (as the road to the left and right of the car changes, and no further than that is)\n"
    "    if (spotted(now)) {\n"
    "        float2 apart = float2(0.0f);\n"
    "        for (int i = 0; i < 9; ++i) {\n"
    "            const float2 n = c + float2(48.0f * float(i % 3 - 1), 20.0f * float(i / 3 - 1)), u = plain_at(was, n, lim), v = plain_at(now, n, lim);\n"
    "            if (min(u.y, v.y) > 0.3f) apart += float2(min(abs(u.x - v.x), 0.4f), 1.0f);\n"
    "        }\n"
    "        const float x = cell_at(c, lim).x, inside = min(x - float(now[SIDE_AT + 2u * LIT_H]), float(now[SIDE_AT + 2u * LIT_H + 1u]) - x); // (behind the car it may be darker)\n"
    "        if (apart.x > (inside > 4.0f ? 0.3f : 0.08f) * apart.y)\n"
    "            return false;\n"
    "    }\n"
    "    const float2 there = only ? plain_at(was, at, lim) : float2(0.0f);\n"
    "    bool mine = min(min(a.y, b.y), there.y) > 0.3f && abs(a.x - b.x) < 0.1f && abs(there.x + lit_by(k, slope, c, at) - a.x) > 0.14f;\n"
    "    for (int i = 0; i < 6 && !mine; ++i) {\n"
    "        const int2 n = clamp(q + (i == 0 ? int2(0) : i == 1 ? int2(6, 0) : i == 2 ? int2(-6, 0) : i == 3 ? int2(0, -6) : i == 4 ? int2(4, -4) : int2(-4, -4)), int2(0), int2(k.rszA) - 1);\n"
    "        // (What the title gave no motion for is not known to keep up with the camera: it read as zero, as the car does.)\n"
    "        bool measured;\n"
    "        const float2 own = older_motion(k, mvA, n, measured);\n"
    "        mine = measured && rzA(n) > 1.12f * rz && length(own) < 0.12f * way + 1.0f;\n"
    "    }\n"
    "    if (!mine)\n"
    "        return false;\n"
    "    const float4 v = fetch(k, newer ? frameB : frameA, p);\n"
    "    const float d = (newer ? a.x - b.x : b.x - a.x) * smoothstep(0.2f, 0.8f, min(a.y, b.y));\n"
    "    // (Where it changed much an edge of another shadow has come by. That one is shown whole too, and not half as dark.)\n"
    "    float e = d * (1.0f - smoothstep(0.1f, 0.3f, abs(d))) * (newer ? 1.0f - k.t : k.t);\n"
    "    if (newer && b.y > 0.3f)\n"
    "        e = mix(e, changing(a.y > 0.3f ? a.x : by.y, b.x, by), by.z * smoothstep(0.1f, 0.2f, abs(by.x)));\n"
    "    o = (v.rgb + 3.0f) * exp(e) - 3.0f;\n"
    "    return true;\n"
    "}\n"
    "// How much of the light one frame has at a place of the picture is not there in the other's: dark road that passed by.\n"
    "static inline float passing(float4 one, float4 other)\n"
    "{\n"
    "    return min(one.w, other.w) < 0.08f ? 0.0f : 0.95f * smoothstep(0.1f, 0.3f, dot(other.rgb - one.rgb, LUM3));\n"
    "}\n"
    "// The strip behind the bumper while the shadow of a bridge or a gantry runs across it. Half way between the frames that is\n"
    "// road the car hides in the older one and that has left the picture in the newer one, all but a rest of it: put together\n"
    "// from both it has the car's outline in it. So it is the newer frame's own picture of the place, as much darker or\n"
    "// brighter as the road to the left and right of it, and goes over into that road by degrees.\n"
    "static inline float strip_at(const K k, int2 p, constant uint *was, constant uint *now, T frameB, float2 c, float2 lim, thread float3 &o)\n"
    "{\n"
    "    const float2 at = cell_at(c, lim);\n"
    "    const float x0 = float(now[SIDE_AT + 2u * LIT_H]), x1 = float(now[SIDE_AT + 2u * LIT_H + 1u]), y1 = float(now[SIDE_AT + 2u * LIT_H + 2u]);\n"
    "    const float zone = smoothstep(-13.0f, -5.0f, min(at.x - x0, x1 - at.x)) * smoothstep(-3.0f, 0.0f, at.y - y1);\n"
    "    if (x1 <= x0 || zone <= 0.0f || spotted(now))\n"
    "        return 0.0f;\n"
    "    const float4 by = beside_at(now, c, lim);\n"
    "    const float2 a = plain_at(was, c, lim), b = plain_at(now, c, lim);\n"
    "    const float w = zone * by.z * smoothstep(0.1f, 0.25f, by.w) * smoothstep(0.1f, 0.4f, b.y);\n"
    "    if (w > 0.0f)\n"
    "        o = (fetch(k, frameB, p).rgb + 3.0f) * exp(changing(a.y > 0.3f ? a.x : by.y, b.x, by)) - 3.0f;\n"
    "    return w;\n"
    "}\n"
    "static inline Cam way_of(constant uint *now, uint which) { return Cam{ row_at(now, WAY_AT, which), row_at(now, WAY_AT, which + 1u), row_at(now, WAY_AT, which + 2u) }; }\n"
    "static inline uint plain_of_cell(constant uint *m, float2 p, float2 size) // what plain_cell says of the cell a place of the picture is in\n"
    "{\n"
    "    const uint2 i = uint2(cell_at(p, size) + 0.5f);\n"
    "    return m[0] == 0u ? 0u : m[RAW_AT + 3u * (i.y * LIT_W + i.x)];\n"
    "}\n"
    "// What takes longer: beside the car, behind it, and where its shadow lies.\n"
    "LONG_WAY bool road_long(const K k, int2 p, constant uint *was, constant uint *now, T frameA, T frameB, T depthB, T depthA, T mvA,\n"
    "                        texture2d<float, access::write> outImg, float2 pa, float2 pb, float2 slope, float dG, float az, float bz, bool hereB)\n"
    "{\n"
    "    const float t = k.t;\n"
    "    const float2 sc = float2(k.osz) / float2(k.rsz), scA = float2(k.osz) / float2(k.rszA), lim = float2(k.osz), c = float2(p) + 0.5f, step = pa - pb;\n"
    "    const float4 la = lit_near(was, c, lim), lb = lit_near(now, c, lim);\n"
    "    float3 sum = float3(0.0f), held = float3(0.0f), strip = float3(0.0f);\n"
    "    const float cross_ = strip_at(k, p, was, now, frameB, c, lim, strip);\n"
    "    if (cross_ > 0.99f) {\n"
    "        outImg.write(out_of(k, clamp(strip, 0.0f, 255.0f), fetch(k, frameB, p).a), uint2(p));\n"
    "        return true;\n"
    "    }\n"
    "    const bool unlit = max(la.w, lb.w) < 0.08f; // (no light is known here: none of the samples counts)\n"
    "    // (The shadow of the car is there in both. What only one of them has is a joint or a patch of the road that was too fine\n"
    "    // to be known, and it was here only then.)\n"
    "    const float wa = la.w * (1.0f - passing(la, lb)), wb = lb.w * (1.0f - passing(lb, la));\n"
    "    const float3 whole = light_in(la, lb, wa, wb), light = cast_(whole), of_old = cast_all(whole);\n"
    "    float3 more = float3(0.0f), olds = float3(0.0f), lo = float3(1e6f), hi = float3(0.0f);\n"
    "    // (The remembered road is as bright as the frame before showed it to be at this place, or it is not told.)\n"
    "    // (Nor in a lamp's light: it was seen in the dark before that, in too few levels.)\n"
    "    const float told = smoothstep(0.1f, 0.3f, max(la.w, lb.w)) * (LAMP_FG ? 1.0f - smoothstep(0.25f, 0.45f, dot(whole, LUM3)) : 1.0f);\n"
    "    float all_ = 0.0f, old = 0.0f, relit = 0.0f, full = 0.0f; // (sum, all_: what the frames show; olds, old: what is remembered)\n"
    "    const float2 own_a = plain_at(was, c, lim), own_b = plain_at(now, c, lim); // (how bright the two show this very place)\n"
    "    const float relit_ = other_light(k, was, now, slope, pa * sc, pb * sc, lim);\n"
    "    float guessed = 0.0f;\n"
    "    for (int i = 0; i < 2 && !unlit; ++i) {\n"
    "        const float2 at = (i == 0 ? pa : pb) * sc;\n"
    "        if (any(at < 1.0f) || any(at >= lim - 1.0f))\n"
    "            continue;\n"
    "        constant uint *m = i == 0 ? was : now;\n"
    "        const float2 lie = lie_at(m, at, lim);\n"
    "        const bool ok = lie.y > 1.99f || (i == 0 ? bare(k, depthA, k.rszA, int2(at / scA), dG / az) : bare(k, depthB, k.rsz, int2(pb), dG / bz));\n"
    "        // (Towards the edge of the picture the other one takes over by degrees.)\n"
    "        const float edge = ok ? clamp(min(min(at.x, lim.x - at.x), min(at.y, lim.y - at.y)) / 48.0f, 0.01f, 1.0f) : 1.0f;\n"
    "        const float4 l_ = ok ? lit_at(m, at, lim) : float4(0.0f);\n"
    "        const float deep_ = ok ? deep_at(m, at, lim) : 0.0f;\n"
    "        const float4 other = min(deep_, dot(l_.rgb, LUM3)) < -0.1f ? lit_at(i == 0 ? now : was, at, lim) : float4(0.0f);\n"
    "        const float4 l = float4(cast_(mix(l_.rgb, other.rgb, passing(l_, other))), l_.w);\n"
    "        const float open = ok ? open_part(lie) : 0.0f;\n"
    "        // (Darker there, or close by, than here: made lighter it would show the shadow's colour, its edge and every step\n"
    "        // of its few levels. The other way round nothing is lost.)\n"
    "        // (lamp: what the light of the cells leaves out of a lamp's.)\n"
    "        const float3 to_here = shade(light - l.rgb);\n"
    "        const float stands = ok ? lamp_at(was, now, own_a, own_b, at, lim, relit_) : 0.0f, untold = stands - dot(to_here, LUM3), lamp = stands * untold > 0.0f ? untold : 0.0f;\n"
    "        const float dim = ok ? smoothstep(0.12f, 0.35f, max(lamp, dot(light, LUM3) - min(dot(l.rgb, LUM3), other.w < 0.08f ? deep_ : max(deep_, deep_at(i == 0 ? now : was, at, lim))))) : 0.0f;\n"
    "        const float4 known = dim > 0.0f || open < 1.0f ? mem_sixteen(m, mem_cell_at(m, at, lim, lie.x)) : float4(0.0f);\n"
    "        const float3 seen = ok ? bilinear(k, i == 0 ? frameA : frameB, at).rgb : float3(0.0f);\n"
    "        // (What lies in a shadow there was seen before, without it. Beside what hides the road the one goes over into the other.)\n"
    "        const float kept = known.w <= 0.6f || told <= 0.0f ? 0.0f : !ok ? 1.0f : max(1.0f - open, dim * smoothstep(0.65f, 0.8f, dot(known.rgb, LUM3) / max(dot(seen, LUM3), 1.0f)));\n"
    "        if (kept <= 0.0f && l.w <= 0.05f)\n"
    "            continue;\n"
    "        if (ok) {\n"
    "            lo = min(lo, seen);\n"
    "            hi = max(hi, seen);\n"
    "            relit = max(relit, abs(dot(light - l.rgb, LUM3)) + abs(lamp));\n"
    "        }\n"
    "        const float3 was_ = known.rgb * exp(of_old), v = seen * exp(to_here + lamp);\n"
    "        if (all_ + old == 0.0f)\n"
    "            more = changed(now, c, lim, mix(v, was_, kept) * exp(-light)); // (one road: either tells how bright it is)\n"
    "        // (Light that is only guessed there, on road nobody saw before: it counts little unless it comes out as bright as\n"
    "        // one of the two shows this very place. Else a rest of the car's shadow would lie on the road, or a hole in that shadow.)\n"
    "        const float lum = log(max(dot(v, LUM3), 0.0f) + 3.0f), off = min(own_a.y > 0.3f ? abs(lum - own_a.x) : 9.0f, own_b.y > 0.3f ? abs(lum - own_b.x) : 9.0f);\n"
    "        const float doubt = off > 8.0f ? 0.0f : (1.0f - smoothstep(0.2f, 0.5f, l.w)) * smoothstep(0.12f, 0.25f, off);\n"
    "        guessed = max(guessed, doubt);\n"
    "        const float w = edge * (i == 0 ? 1.0f - t : t) * (1.0f - 0.97f * max(dim, doubt) * (1.0f - kept));\n"
    "        const float3 here = exp(lit_by(k, slope, c, at) + (i == 0 ? t : t - 1.0f) * more) * w;\n"
    "        sum += v * here * (1.0f - kept); all_ += w * (1.0f - kept);\n"
    "        olds += was_ * here * (kept * told); old += w * kept * told;\n"
    "        full += edge * (i == 0 ? 1.0f - t : t);\n"
    "    }\n"
    "    const float need = 1.0f - 0.9f * smoothstep(0.1f, 0.4f, all_), rest = 1.0f - smoothstep(0.1f, 0.5f, (all_ + old) / max(full, 0.01f));\n"
    "    // (Nothing to go by, or only a sample out of a deep shadow, which made lighter shows what else lay on the road there.)\n"
    "    const bool hold_ = rest > 0.0f && hold_at(k, p, was, now, frameA, frameB, depthA, mvA, hereB, pa * sc, pb * sc, dG / az, length(step), slope, held);\n"
    "    if (all_ + old < (guessed > 0.9f ? max(0.06f * full, 0.01f) : 0.01f)) {\n"
    "        if (!hold_ && cross_ < 0.02f)\n"
    "            return false;\n"
    "        held = hold_ ? held : strip;\n"
    "        outImg.write(out_of(k, clamp(mix(held, strip, cross_), 0.0f, 255.0f), fetch(k, frameB, p).a), uint2(p));\n"
    "        return true;\n"
    "    }\n"
    "    sum = (sum + olds * need) / (all_ + old * need);\n"
    "    if (old > 0.0f || relit > 0.05f) {\n"
    "        // (The light is known by cells, its edge no finer than that. No colour comes of it that neither the frames nor the\n"
    "        // road have at this place, or where they show this ground.)\n"
    "        const float3 x = fetch(k, frameA, p).rgb, y = fetch(k, frameB, p).rgb, m = old > 0.0f ? olds / old : x;\n"
    "        sum = clamp(sum, min(lo, min(min(x, y), m)) - 2.0f, max(hi, max(max(x, y), m)) + 2.0f);\n"
    "        // (What was carried along for many frames is smooth. It gets the grain the older frame shows here.)\n"
    "        if (old > 0.0f)\n"
    "            sum *= exp(old * need / (all_ + old * need) * grain_at(k, frameA, was, c, lim));\n"
    "    }\n"
    "    if (hold_)\n"
    "        sum = mix(sum, held, rest);\n"
    "    sum = mix(sum, strip, cross_);\n"
    "    // (The car's own shadow stays where it is on the screen. Where both frames show this place dark it is dark half way too,\n"
    "    // down to what is too fine for the cells of the light: its edge, or the shadow of a hitch.)\n"
    "    if (max(deep_at(was, c, lim), deep_at(now, c, lim)) < -0.3f) {\n"
    "        float a_ = 0.0f, b_ = 0.0f, lit = 0.0f;\n"
    "        for (int i = 0; i < 4; ++i) {\n"
    "            const float2 n = c + float2((i & 1) != 0 ? 1.0f : -1.0f, i > 1 ? 1.0f : -1.0f);\n"
    "            a_ += 0.25f * dot(bilinear(k, frameA, n).rgb, LUM3); b_ += 0.25f * dot(bilinear(k, frameB, n).rgb, LUM3);\n"
    "            lit = max(lit, plain_at(now, c + (i == 0 ? float2(-56.0f, 0.0f) : i == 1 ? float2(56.0f, 0.0f) : i == 2 ? float2(0.0f, 40.0f) : float2(0.0f, 72.0f)) * lim.y / 1080.0f, lim).x);\n"
    "        }\n"
    "        const float top = log(max(a_, b_) + 3.0f), is = log(max(dot(sum, LUM3), 0.0f) + 3.0f), over = is - top - 0.05f, under = log(min(a_, b_) + 3.0f) - 0.05f - is;\n"
    "        if (over > 0.0f)\n"
    "            sum = (sum + 3.0f) * exp(-over * smoothstep(0.25f, 0.45f, lit - top)) - 3.0f;\n"
    "        else if (under > 0.0f) // (and no darker: on ground that lay in the shade already that shadow takes nothing more away)\n"
    "            sum = (sum + 3.0f) * exp(under) - 3.0f;\n"
    "    }\n"
    "    outImg.write(out_of(k, clamp(sum, 0.0f, 255.0f), fetch(k, frameB, p).a), uint2(p));\n"
    "    return true;\n"
    "}\n"
    "// Road in the spotted shade of trees. The spots lie on the road and run along with it: what the two frames show of this ground is\n"
    "// right as it is, and nothing here holds it to what they show at this place of the screen (that drew marbled rims round every\n"
    "// spot). One shadow alone stands still on the screen, the car's own. In it, and where this ground is known only out of it, the\n"
    "// newer frame's own picture of the place stands: real road with real spots, half a step on. The one goes over into the other by\n"
    "// degrees, over some forty pixels.\n"
    "template <typename M> static inline float own_at(const M m, float2 p, float2 size) // how close a place is to the car's own shadow: 1 in it, 0 some forty pixels away\n"
    "{\n"
    "    const float2 at = cell_at(p, size), f = fract(at);\n"
    "    const uint2 i = uint2(at);\n"
    "    float sum = 0.0f;\n"
    "    for (uint j = 0u; j < 4u; ++j)\n"
    "        sum += ((j & 1u) != 0u ? f.x : 1.0f - f.x) * (j > 1u ? f.y : 1.0f - f.y) * float((m[RAW_AT + 3u * ((i.y + (j >> 1)) * LIT_W + i.x + (j & 1u))] >> 12) & 255u);\n"
    "    return sum / 255.0f;\n"
    "}\n"
    "static inline uint spots_at(const K k, int2 p, constant uint *was, constant uint *now, T frameA, T frameB, T depthB, T depthA, texture2d<float, access::write> outImg,\n"
    "                            float2 qa, float2 qb, float2 slope, float ra, float rb)\n"
    "{\n"
    "    const float2 lim = float2(k.osz), sc = lim / float2(k.rsz), scA = lim / float2(k.rszA), c = float2(p) + 0.5f;\n"
    "    const bool okA = all(qa >= 1.0f) && all(qa < lim - 1.0f) && bare(k, depthA, k.rszA, int2(qa / scA), ra), okB = all(qb >= 1.0f) && all(qb < lim - 1.0f) && bare(k, depthB, k.rsz, int2(qb / sc), rb);\n"
    "    const float2 ea = min(qa, lim - qa), eb = min(qb, lim - qb);\n"
    "    if (!okA && !okB && min(min(ea.x, ea.y), min(eb.x, eb.y)) > 1.0f) // (hidden in both: what hides it is what shows here)\n"
    "        return 0u;\n"
    "    const float wa = okA ? (1.0f - k.t) * clamp(min(ea.x, ea.y) / 48.0f, 0.0f, 1.0f) * (1.0f - own_at(was, qa, lim)) * open_part(lie_at(was, qa, lim)) : 0.0f, wb = okB ? k.t * clamp(min(eb.x, eb.y) / 48.0f, 0.0f, 1.0f) * (1.0f - own_at(now, qb, lim)) * open_part(lie_at(now, qb, lim)) : 0.0f;\n"
    "    const float4 y = fetch(k, frameB, p);\n"
    "    // (Both reasons count together, and a sample that counts for little counts for nothing: where the shadow ends just before the\n"
    "    // samples leave the picture there is no room to go over and back, and a level line came of it.)\n"
    "    const float held = 1.0f - (1.0f - smoothstep(0.2f, 0.9f, own_at(now, c, lim))) * smoothstep(0.01f, SPOT_FULL, wa + wb);\n"
    "    float3 v = y.rgb;\n"
    "    if (held < 1.0f) {\n"
    "        const float3 x = fetch(k, frameA, p).rgb, sa = wa > 0.0f ? bilinear(k, frameA, qa).rgb : y.rgb, sb = wb > 0.0f ? bilinear(k, frameB, qb).rgb : y.rgb;\n"
    "        const float3 sum = sa * (lit_for(k, slope, c, qa) * wa) + sb * (lit_for(k, slope, c, qb) * wb);\n"
    "        // (No brighter and no darker than the two frames have this place, or this ground.)\n"
    "        v = mix(clamp(sum / (wa + wb), min(min(x, y.rgb), min(sa, sb)) - 2.0f, max(max(x, y.rgb), max(sa, sb)) + 2.0f), v, held);\n"
    "    }\n"
    "    outImg.write(out_of(k, clamp(v, 0.0f, 255.0f), y.a), uint2(p));\n"
    "    return 1u;\n"
    "}\n"
    "static inline uint road_at(const K k, int2 p, const device uint *keys, constant uint *was, constant uint *now, T frameA, T frameB, T depthB, T mvB,\n"
    "                           T depthA, T mvA, T lvl0, texture2d<float, access::write> outImg)\n"
    "{\n"
    "    if (now[0] == 0u || (now[0] & 4u) != 0u || (k.flags & F_NOSHADE) != 0u || (k.flags & F_PLANE) == 0u)\n"
    "        return 0u;\n"
    "    const float t = k.t, drive = saturate(way_of(now, WAY_B_A).w.w * 10.0f - 2.5f);\n"
    "    if (drive <= 0.0f)\n"
    "        return 0u;\n"
    "    const float2 sc = float2(k.osz) / float2(k.rsz), scA = float2(k.osz) / float2(k.rszA), s = float2(k.rsz), lim = float2(k.osz), c = float2(p) + 0.5f;\n"
    "    const int2 r = min(int2(float2(p) / sc), int2(k.rsz) - 1), ia = min(int2(float2(p) / scA), int2(k.rszA) - 1);\n"
    "    const float dGa = rzA(ia), dGb = rzB(r), flat = dot(plane_of(now), float3(to_unit(c, lim), 1.0f));\n"
    "    // (The plane of the road, not a kerb, a verge or what lies on it.)\n"
    "    const bool onA = abs(flat * meters(k, dGa) - 1.0f) < 0.06f, onB = abs(flat * meters(k, dGb) - 1.0f) < 0.06f;\n"
    "    if (flat < 0.05f || !(onA || onB))\n"
    "        return 0u;\n"
    "    // (One ground in both, though only one of them could be told to stand still: both colours count.)\n"
    "    const bool one = abs(dGa - dGb) < 0.05f * min(dGa, dGb);\n"
    "    // (Where all around shows open road in both frames there is no need to ask again.)\n"
    "    const bool easy = one && onA && onB && (plain_of_cell(was, c, lim) & plain_of_cell(now, c, lim) & CELL_OPEN) != 0u;\n"
    "    bool stillA = easy, stillB = easy, floorA = easy, floorB = easy;\n"
    "    if (!easy) {\n"
    "        stillB = dGb > 0.0f && still_at(way_of(now, WAY_B_A), float2(r) + 0.5f, s, meters(k, dGb), mB(r));\n"
    "        stillA = dGa > 0.0f && ((now[0] & 2u) != 0u ? still_at(Cam{ row_at(now, 8u, 0u), row_at(now, 8u, 1u), row_at(now, WAY_AT + 36u, 0u) }, float2(ia) + 0.5f, float2(k.rszA), meters(k, dGa), mA(ia)) : stillB);\n"
    "        floorB = stillB && floor_at(k, depthB, k.rsz, r, dGb);\n"
    "        floorA = stillA && floor_at(k, depthA, k.rszA, ia, dGa);\n"
    "    }\n"
    "    if (stillA && stillB && !one) // two surfaces: which of them is here between the two is not known\n"
    "        return 0u;\n"
    "    const bool hereB = floorB || (one && floorA), hereA = floorA || (one && floorB);\n"
    "    if (!(hereB ? onB : hereA && onA))\n"
    "        return 0u;\n"
    "    const float dG = hereB ? dGb : dGa;\n"
    "    const float4 q = float4(to_unit((float2(p) + 0.5f) / sc, s), 1.0f, 1.0f / meters(k, max(dG, 1e-9f)));\n"
    "    const float3 a = carried(way_of(now, WAY_B_HALF), q), b = carried(way_of(now, WAY_A_HALF), q);\n"
    "    if (a.z < 0.1f || b.z < 0.1f)\n"
    "        return 0u;\n"
    "    const float2 pa = to_pixel(a.xy / a.z, s), pb = to_pixel(b.xy / b.z, s), step = pa - pb;\n"
    "    if (drive * saturate(0.25f * length(step * sc) - 1.0f) < 1.0f) // (slow ground: the pass after the next blends it in)\n"
    "        return 0u;\n"
    "    bool quick = false, faint = false;\n"
    "    if (easy) {\n"
    "        const uint hA = plain_of_cell(was, c, lim), hB = plain_of_cell(now, c, lim), sA = plain_of_cell(was, pa * sc, lim), sB = plain_of_cell(now, pb * sc, lim);\n"
    "        if ((hB & CELL_STRIP) == 0u && !spots_known(was, now)) {\n"
    "            // (No light is known here yet and it is not the camera's own car that hid this ground: nothing to go by.)\n"
    "            const float2 to = pb * sc;\n"
    "            if ((hA & hB & CELL_UNLIT) != 0u && (sA & CELL_OPEN) != 0u && all(to >= 1.0f) && all(to < lim - 1.0f))\n"
    "                return 0u;\n"
    "            quick = (hA & hB & sA & sB & CELL_OPEN) != 0u && (hA & hB & sA & sB & CELL_KNOWN) != 0u;\n"
    "            faint = (hA & hB & sA & sB & CELL_PLAIN) != 0u;\n"
    "        }\n"
    "    }\n"
    "    // What the frames carried to this place must be that ground too: a post or a trunk stands still in the world as the\n"
    "    // road does, and has to stay in front of it.\n"
    "    const uint seat = uint(r.y) * k.rsz.x + uint(r.x);\n"
    "    if (KEY_OF(keys[seat]) != 0u && !(LEFT_FG && keys[KEYS_A(k) + seat] != 0u)) {\n"
    "        const float4 v = lvl0.read(uint2(r));\n"
    "        const float2 from = (float2(p) + 0.5f) / sc - (1.0f - t) * v.xy;\n"
    "        const int2 o = clamp(int2(from), int2(0), int2(k.rsz) - 1);\n"
    "        const float then = v.z / max(carried(way_of(now, WAY_B_HALF), float4(to_unit(from, s), 1.0f, 1.0f / meters(k, max(v.z, 1e-9f)))).z, 0.1f);\n"
    "        if (abs(then - dG) > 0.1f * dG || length(v.xy - step) >= 0.25f * length(step) + 1.5f)\n"
    "            return 0u;\n"
    "        if ((plain_of_cell(now, (float2(o) + 0.5f) * sc, lim) & CELL_OPEN) == 0u && upright_at(k, depthB, k.rsz, o, rzB(o)))\n"
    "            return 0u;\n"
    "    } else if (keys[KEYS_A(k) + seat] != 0u) {\n"
    "        const uint src = keys[KEYS_A(k) + k.rsz.x * k.rsz.y + seat] & 0x0fffffffu;\n"
    "        const int2 o = int2(src % k.rszA.x, src / k.rszA.x);\n"
    "        const float za = rzA(o), then = za / max(carried(way_of(now, WAY_A_HALF), float4(to_unit(float2(o) + 0.5f, float2(k.rszA)), 1.0f, 1.0f / meters(k, max(za, 1e-9f)))).z, 0.1f);\n"
    "        if (abs(then - dG) > 0.1f * dG || ((plain_of_cell(was, (float2(o) + 0.5f) * scA, lim) & CELL_OPEN) == 0u && upright_at(k, depthA, k.rszA, o, za)))\n"
    "            return 0u;\n"
    "    } else if (!(floorA || floorB))\n"
    "        return 0u;\n"
    "    const float2 slope = slope_at(k, keys, c);\n"
    "    if (spots_known(was, now)) // (the frame before knew already where the car's shadow lies)\n"
    "        return spots_at(k, p, was, now, frameA, frameB, depthB, depthA, outImg, pa * sc, pb * sc, slope, dG / a.z, dG / b.z);\n"
    "    // Open road here, and where each frame shows this ground: the two samples, in the light of this place, and nothing\n"
    "    // else. (The long way comes to the same there; most of the road goes this way.)\n"
    "    if (quick) {\n"
    "        float3 sum = float3(0.0f), more = float3(0.0f), light = float3(0.0f), lo = float3(1e6f), hi = float3(0.0f);\n"
    "        float all_ = 0.0f, relit = 0.0f;\n"
    "        if (!faint) {\n"
    "            const float4 la = lit_at(was, c, lim), lb = lit_at(now, c, lim);\n"
    "            const float wa = la.w * (1.0f - passing(la, lb)), wb = lb.w * (1.0f - passing(lb, la));\n"
    "            light = light_in(la, lb, wa, wb);\n"
    "            quick = !LAMP_FG || dot(light, LUM3) < 0.25f; // (or a lamp's light stands here)\n"
    "            light = cast_(light);\n"
    "        }\n"
    "        for (int i = 0; i < 2 && quick; ++i) {\n"
    "            const float2 at = (i == 0 ? pa : pb) * sc;\n"
    "            if (any(at < 1.0f) || any(at >= lim - 1.0f))\n"
    "                continue;\n"
    "            float3 v = bilinear(k, i == 0 ? frameA : frameB, at).rgb;\n"
    "            if (!faint) {\n"
    "                constant uint *m = i == 0 ? was : now;\n"
    "                const float3 l_ = lit_at(m, at, lim).rgb, l = cast_(l_);\n"
    "                const float deep_ = deep_at(m, at, lim), apart = dot(light - l, LUM3);\n"
    "                if (min(deep_, dot(l_, LUM3)) < -0.1f || dot(light, LUM3) - min(dot(l, LUM3), deep_) > 0.12f || (LAMP_FG && dot(l_, LUM3) > 0.25f))\n"
    "                    quick = false; // (a shadow lies there: what is remembered counts)\n"
    "                lo = min(lo, v); hi = max(hi, v);\n"
    "                relit = max(relit, abs(apart));\n"
    "                if (abs(apart) > ROAD_FAINT)\n"
    "                    v *= exp(shade(light - l));\n"
    "            }\n"
    "            if (all_ == 0.0f)\n"
    "                more = changed(now, c, lim, v * exp(-light));\n"
    "            const float w = clamp(min(min(at.x, lim.x - at.x), min(at.y, lim.y - at.y)) / 48.0f, 0.01f, 1.0f) * (i == 0 ? 1.0f - t : t);\n"
    "            sum += v * (exp(lit_by(k, slope, c, at) + (i == 0 ? t : t - 1.0f) * more) * w);\n"
    "            all_ += w;\n"
    "        }\n"
    "        if (quick && all_ > 0.0f) {\n"
    "            const float4 y = fetch(k, frameB, p);\n"
    "            sum /= all_;\n"
    "            if (relit > 0.05f) {\n"
    "                const float3 x = fetch(k, frameA, p).rgb;\n"
    "                sum = clamp(sum, min(lo, min(x, y.rgb)) - 2.0f, max(hi, max(x, y.rgb)) + 2.0f);\n"
    "            }\n"
    "            outImg.write(out_of(k, clamp(sum, 0.0f, 255.0f), y.a), uint2(p));\n"
    "            return 1u;\n"
    "        }\n"
    "    }\n"
    "    return hereB ? 3u : 2u; // (the pass after this one makes it)\n"
    "}\n"
    "kernel void mvfg_road(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], device uint *keys [[buffer(1)]],\n"
    "                      constant uint *was [[buffer(2)]], constant uint *now [[buffer(3)]], T frameA [[texture(0)]], T frameB [[texture(1)]],\n"
    "                      T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]], T mvA [[texture(5)]],\n"
    "                      T lvl0 [[texture(7)]], texture2d<float, access::write> outImg [[texture(8)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    const int2 p = int2(id.xy) + int2(0, int(k.osz.y / 2u));\n"
    "    if (p.x >= int(k.osz.x) || p.y >= int(k.osz.y))\n"
    "        return;\n"
    "    ((device uchar *)(keys + MADE_AT(k)))[id.y * k.osz.x + id.x] = uchar(road_at(k, p, keys, was, now, frameA, frameB, depthB, mvB, depthA, mvA, lvl0, outImg));\n"
    "}\n"
    "// The long way, for the few places that need it: in a pass of its own, for all it has in hand would slow down every pixel.\n"
    "kernel void mvfg_long(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], device uint *keys [[buffer(1)]],\n"
    "                      constant uint *was [[buffer(2)]], constant uint *now [[buffer(3)]], T frameA [[texture(0)]], T frameB [[texture(1)]],\n"
    "                      T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]], T mvA [[texture(5)]], texture2d<float, access::write> outImg [[texture(8)]])\n"
    "{\n"
    "    const K k = kc;\n"
    "    const int2 p = int2(id.xy) + int2(0, int(k.osz.y / 2u));\n"
    "    if (p.x >= int(k.osz.x) || p.y >= int(k.osz.y))\n"
    "        return;\n"
    "    device uchar *made = (device uchar *)(keys + MADE_AT(k)) + (id.y * k.osz.x + id.x);\n"
    "    const uint way = uint(made[0]);\n"
    "    if (way < 2u)\n"
    "        return;\n"
    "    const bool hereB = way == 3u;\n"
    "    const float2 sc = float2(k.osz) / float2(k.rsz), scA = float2(k.osz) / float2(k.rszA), s = float2(k.rsz);\n"
    "    const float dG = hereB ? rzB(min(int2(float2(p) / sc), int2(k.rsz) - 1)) : rzA(min(int2(float2(p) / scA), int2(k.rszA) - 1));\n"
    "    const float4 q = float4(to_unit((float2(p) + 0.5f) / sc, s), 1.0f, 1.0f / meters(k, max(dG, 1e-9f)));\n"
    "    const float3 a = carried(way_of(now, WAY_B_HALF), q), b = carried(way_of(now, WAY_A_HALF), q);\n"
    "    made[0] = road_long(k, p, was, now, frameA, frameB, depthB, depthA, mvA, outImg, to_pixel(a.xy / a.z, s), to_pixel(b.xy / b.z, s),\n"
    "                        slope_at(k, keys, float2(p) + 0.5f), dG, a.z, b.z, hereB) ? 1 : 0;\n"
    "}\n"
    "#endif\n"
    "// (Before the main pass, which then has nothing to do at the places it makes: true there.)\n"
    "static inline bool light_body(const K k, uint2 gid, const device uint *keys, T frameA, T frameB, T depthB, T mvB,\n"
    "                              T depthA, T mvA, T lvl0, texture2d<float, access::write> outImg)\n"
    "{\n"
    "    const float t = k.t;\n"
    "    const int2 p = int2(gid) + int2(0, int(k.osz.y / 2u));\n"
    "    if (p.x >= int(k.osz.x) || p.y >= int(k.osz.y))\n"
    "        return false;\n"
    "#if ROAD_FG\n"
    "    if (made_at(k, keys, p)) // (the bare road is there)\n"
    "        return false;\n"
    "#endif\n"
    "#if FILL_FG\n"
    "    if (keys[CUT_AT(k) + 2] * 100u < keys[CUT_AT(k)] * uint(CUT_PCT))\n"
    "        return false;\n"
    "#endif\n"
    "    const uint camera = CAMERA_OF(k, keys);\n"
    "    // (Not without the HUD's own plane: a subtitle in the picture stands still over the road as the shadow does.)\n"
    "    if ((k.flags & F_NOSHADE) != 0u || (k.flags & F_PLANE) == 0u || (camera & 2u) == 0u)\n"
    "        return false;\n"
    "    // (For a car's speed alone, half a metre and more a frame: on foot and in a turn on the spot the road hardly runs\n"
    "    // under anything, and what stands in front of it matters more.)\n"
    "    const float drive = saturate(cam_of(k, keys, CAM_B_A).w.w * (ROAD_FG ? 10.0f : 4.0f) - (ROAD_FG ? 2.5f : 1.4f));\n"
    "    if (drive <= 0.0f)\n"
    "        return false;\n"
    "    const float2 sc = float2(k.osz) / float2(k.rsz), scA = float2(k.osz) / float2(k.rszA), s = float2(k.rsz), lim = float2(k.osz);\n"
    "    const int2 r = min(int2(float2(p) / sc), int2(k.rsz) - 1), ia = min(int2(float2(p) / scA), int2(k.rszA) - 1);\n"
    "    const float dGa = rzA(ia), dGb = rzB(r);\n"
    "    if (min(meters(k, max(dGa, 0.0f)), meters(k, max(dGb, 0.0f))) < 20.0f) {\n"
    "        bool hereB = dGb > 0.0f && still_at(cam_of(k, keys, CAM_B_A), float2(r) + 0.5f, s, meters(k, dGb), mB(r));\n"
    "        bool hereA = dGa > 0.0f && ((camera & 1u) != 0u ? still_at(cam_of(k, keys, CAM_A_BEFORE), float2(ia) + 0.5f, float2(k.rszA), meters(k, dGa), mA(ia)) : hereB);\n"
    "        const bool floorB = hereB && floor_at(k, depthB, k.rsz, r, dGb), floorA = hereA && floor_at(k, depthA, k.rszA, ia, dGa);\n"
    "        // (One ground in both, though only one of them could be told to stand still: both colours count.)\n"
    "        const bool one = abs(dGa - dGb) < 0.05f * min(dGa, dGb);\n"
    "        if (hereA && hereB && !one) // two surfaces: which of them is here between the two is not known\n"
    "            return false;\n"
    "        hereB = floorB || (one && floorA);\n"
    "        hereA = floorA || (one && floorB);\n"
    "        if (!hereA && !hereB) // (no ground here: the car itself, a wall)\n"
    "            return false;\n"
    "        const float dG = hereB ? dGb : dGa;\n"
    "        const float4 q = float4(to_unit((float2(p) + 0.5f) / sc, s), 1.0f, 1.0f / meters(k, max(dG, 1e-9f)));\n"
    "        const float3 a = carried(cam_of(k, keys, CAM_B_HALF), q), b = carried(cam_of(k, keys, CAM_A_HALF), q);\n"
    "        const float2 step = to_pixel(a.xy / max(a.z, 0.1f), s) - to_pixel(b.xy / max(b.z, 0.1f), s);\n"
    "        // What the frames carried to this place must be that ground too: a post or a trunk stands still in the world as\n"
    "        // the road does, and has to stay in front of it. Where neither carried anything, both have to show the ground.\n"
    "        const uint seat_ = uint(r.y) * k.rsz.x + uint(r.x);\n"
    "        const bool hole = KEY_OF(keys[seat_]) == 0u || (LEFT_FG && keys[KEYS_A(k) + seat_] != 0u);\n"
    "        const float4 vb = lvl0.read(uint2(r));\n"
    "        const float2 v = vb.xy;\n"
    "        if (!hole) {\n"
    "            const float2 from = (float2(p) + 0.5f) / sc - (1.0f - t) * v;\n"
    "            const int2 o = clamp(int2(from), int2(0), int2(k.rsz) - 1);\n"
    "            const float then = vb.z / max(carried(cam_of(k, keys, CAM_B_HALF), float4(to_unit(from, s), 1.0f, 1.0f / meters(k, max(vb.z, 1e-9f)))).z, 0.1f);\n"
    "            if (abs(then - dG) > 0.1f * dG || upright_at(k, depthB, k.rsz, o, rzB(o)))\n"
    "                return false;\n"
    "        } else if (keys[KEYS_A(k) + seat_] != 0u) {\n"
    "            const uint src = keys[KEYS_A(k) + k.rsz.x * k.rsz.y + seat_] & 0x0fffffffu;\n"
    "            const int2 o = int2(src % k.rszA.x, src / k.rszA.x);\n"
    "            const float za = rzA(o), then = za / max(carried(cam_of(k, keys, CAM_A_HALF), float4(to_unit(float2(o) + 0.5f, float2(k.rszA)), 1.0f, 1.0f / meters(k, max(za, 1e-9f)))).z, 0.1f);\n"
    "            if (abs(then - dG) > 0.1f * dG || upright_at(k, depthA, k.rszA, o, za))\n"
    "                return false;\n"
    "        } else if (!(hereA && hereB))\n"
    "            return false;\n"
    "        // (Nothing that moves by itself is in front of it at the time made.)\n"
    "        if ((hereA || hereB) && a.z > 0.1f && b.z > 0.1f && (hole || length(v - step) < 0.25f * length(step) + 1.5f)) {\n"
    "            const float2 pa = to_pixel(a.xy / a.z, s), pb = to_pixel(b.xy / b.z, s), G = (pa - pb) * sc, qa = pa * sc, qb = pb * sc;\n"
    "            // (What comes in or leaves at the sides is never under the car: the pass before has that right.)\n"
    "            if (min(qa.x, qb.x) < 0.0f || max(qa.x, qb.x) >= lim.x)\n"
    "                return false;\n"
    "            const float fast = drive * saturate(0.25f * length(G) - 1.0f);\n"
    "#if ROAD_FG\n"
    "            const float seat = 0.0f; // (slow ground blends in by degrees, below)\n"
    "#else\n"
    "            // (Slow ground blends in by a pattern: what the pass before wrote cannot be read here.)\n"
    "            const int2 cell = p & 3, bit = cell & 1, two = cell >> 1;\n"
    "            const float seat = (float(4 * (2 * (bit.x ^ bit.y) + bit.y) + 2 * (two.x ^ two.y) + two.y) + 0.5f) / 16.0f;\n"
    "#endif\n"
    "            if (fast > seat) {\n"
    "                const float4 a0 = fetch(k, frameA, p), b0 = fetch(k, frameB, p);\n"
    "                const float2 across = normalize(float2(-G.y, G.x)) * (clamp(110.0f / meters(k, dG), 6.0f, 24.0f) * float(k.osz.y) / 1080.0f);\n"
    "                const float ra = dG / a.z, rb = dG / b.z;\n"
    "                const bool okA = all(qa >= float2(0.0f)) && all(qa < lim) && bare(k, depthA, k.rszA, int2(qa / scA), ra);\n"
    "                const bool okB = all(qb >= float2(0.0f)) && all(qb < lim) && bare(k, depthB, k.rsz, int2(pb), rb);\n"
    "                const float3 xa = hereA ? a0.rgb : b0.rgb, xb = hereB ? b0.rgb : a0.rgb, lo = min(xa, xb), hi = max(xa, xb);\n"
    "                const float3 sA = okA ? bilinear(k, frameA, qa).rgb : float3(0.0f), sB = okB ? bilinear(k, frameB, qb).rgb : float3(0.0f);\n"
    "                float fa = okA ? (1.0f - t) * max(saturate(min(min(qa.x, lim.x - qa.x), min(qa.y, lim.y - qa.y)) / 120.0f), 0.02f) : 0.0f;\n"
    "                float fb = okB ? t * max(saturate(min(min(qb.x, lim.x - qb.x), min(qb.y, lim.y - qb.y)) / 120.0f), 0.02f) : 0.0f;\n"
    "                float3 held = mix(xa, xb, t);\n"
    "                const float3 apart = abs(sA - sB), outA = abs(sA - clamp(sA, lo, hi)), outB = abs(sB - clamp(sB, lo, hi));\n"
    "                const float differ = max(apart.r, max(apart.g, apart.b)), farA = max(outA.r, max(outA.g, outA.b)), farB = max(outB.r, max(outB.g, outB.b));\n"
    "                // Most of the road needs nothing: the samples agree, or they show what the real frames show here.\n"
    "                const float far_ = max(okA ? farA : 0.0f, okB ? farB : 0.0f);\n"
    "                const float need = smoothstep(8.0f, 28.0f, far_) * (okA && okB ? smoothstep(12.0f, 28.0f, differ) : 1.0f);\n"
    "                if (okA || okB)\n"
    "                    held = (sA * fa + sB * fb) / (fa + fb);\n"
    "#if DETAIL_FG\n"
    "                const float3 more = okA || okB ? crisp(k, frameA, frameB, qa, qb, sA, sB, 1.0f, 1.0f, okA ? (okB ? fa / (fa + fb) : 1.0f) : 0.0f) - held : float3(0.0f);\n"
    "                const float under = dot(held, LUM3);\n"
    "#endif\n"
    "                if ((okA || okB) && need > 0.0f) {\n"
    "                    const float3 plain = held;\n"
    "                    float3 baseA = float3(0.0f), baseB = float3(0.0f), coreA = float3(0.0f), coreB = float3(0.0f);\n"
    "                    if (okA) {\n"
    "                        coreA = plain_of(k, frameA, depthA, k.rszA, qa, across, ra, sA);\n"
    "                        // (With one sample only: light twice as strong or weak as what the other frame shows at the same\n"
    "                        // place of the screen lies on the road, a tree's shadow or a gap in it, and runs along with it.)\n"
    "                        const float road = okB ? 0.0f : on_road(coreA, plain_of(k, frameB, depthB, k.rsz, qa, across, ra, coreA));\n"
    "                        const float3 e = abs(sA - bilinear(k, frameB, qa).rgb), base = mix(lit_as(coreA, lo, hi), coreA, road), miss = abs(base - coreA);\n"
    "                        // Detail that the other frame shows at the same place stands still on the screen: not the road's.\n"
    "                        const float own = saturate((max(e.r, max(e.g, e.b)) - 12.0f) / 16.0f);\n"
    "                        baseA = clamp(base * mix(float3(1.0f), clamp(sA / max(coreA, 4.0f), okB ? 0.5f : 1.0f, 4.0f), own), min(base, sA), max(base, sA));\n"
    "                        fa /= 1.0f + 0.1f * max(miss.r, max(miss.g, miss.b));\n"
    "                    }\n"
    "                    if (okB) {\n"
    "                        coreB = plain_of(k, frameB, depthB, k.rsz, qb, across, rb, sB);\n"
    "                        const float road = okA ? 0.0f : on_road(coreB, plain_of(k, frameA, depthA, k.rszA, qb, across, rb, coreB));\n"
    "                        const float3 e = abs(sB - bilinear(k, frameA, qb).rgb), base = mix(lit_as(coreB, lo, hi), coreB, road), miss = abs(base - coreB);\n"
    "                        const float own = saturate((max(e.r, max(e.g, e.b)) - 12.0f) / 16.0f);\n"
    "                        baseB = clamp(base * mix(float3(1.0f), clamp(sB / max(coreB, 4.0f), 0.5f, 4.0f), own), min(base, sB), max(base, sB));\n"
    "                        fb /= 1.0f + 0.1f * max(miss.r, max(miss.g, miss.b));\n"
    "                    }\n"
    "                    held = (baseA * fa + baseB * fb) / (fa + fb);\n"
    "                    if (okA && okB) { // both alike: something that moves with the road\n"
    "                        const float3 e = abs(coreA - coreB);\n"
    "                        held = mix(held, (sA * fa + sB * fb) / (fa + fb), saturate(1.75f - max(e.r, max(e.g, e.b)) / 16.0f));\n"
    "                    }\n"
    "                    held = mix(plain, held, ROAD_FG && okA && okB ? need * fast : need); // (one sample alone does not have the shadow)\n"
    "                }\n"
    "#if DETAIL_FG\n"
    "                held += more * clamp(dot(held, LUM3) / max(under, 1.0f), 0.0f, 1.25f);\n"
    "#endif\n"
    "                outImg.write(out_of(k, clamp(held, 0.0f, 255.0f), b0.a), uint2(p));\n"
    "                return true;\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "    return false;\n"
    "}\n"
    "static inline void made_here(const K k, device uint *keys, uint2 at)\n"
    "{\n"
    "#if ROAD_FG\n"
    "    ((device uchar *)(keys + MADE_AT(k)))[at.y * k.osz.x + at.x] = 1;\n"
    "#endif\n"
    "}\n"
    "kernel void mvfg_light(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], device uint *keys [[buffer(1)]],\n"
    "                      T frameA [[texture(0)]], T frameB [[texture(1)]],\n"
    "                      T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]], T mvA [[texture(5)]],\n"
    "                      T lvl0 [[texture(7)]], texture2d<float, access::write> outImg [[texture(8)]])\n"
    "{\n"
    "    if (light_body(kc, id.xy, keys, frameA, frameB, depthB, mvB, depthA, mvA, lvl0, outImg)) made_here(kc, keys, id.xy);\n"
    "}\n"
    "kernel void mvfg_light_sdr(uint3 id [[thread_position_in_grid]], constant K &kc [[buffer(0)]], device uint *keys [[buffer(1)]],\n"
    "                      T frameA [[texture(0)]], T frameB [[texture(1)]],\n"
    "                      T depthB [[texture(2)]], T mvB [[texture(3)]], T depthA [[texture(4)]], T mvA [[texture(5)]],\n"
    "                      T lvl0 [[texture(7)]], texture2d<float, access::write> outImg [[texture(8)]])\n"
    "{\n"
    "    K k = kc;\n"
    "    k.flags = F_DEPTH_INVERTED | (PLANE_FG ? F_PLANE : 0u);\n"
    "    if (light_body(k, id.xy, keys, frameA, frameB, depthB, mvB, depthA, mvA, lvl0, outImg)) made_here(k, keys, id.xy);\n"
    "}\n"
    "#endif\n";

static id<MTLComputePipelineState> fg_pipe[22];
static atomic_int fg_pipe_state; // 0 not asked for, 1 being built, 2 built, 3 not built
// The passes are built on another thread, asked for at the first present with the generator on (the title is loading
// then): built where the first frame was generated, they held the presenting thread, and with it every submission of
// the title's, for seconds. Until they are there nothing is generated.
static BOOL fg_pipelines(void)
{
    int none = 0;
    if (atomic_compare_exchange_strong(&fg_pipe_state, &none, 1)) {
        const int cut_log = fg_fill() && fg_cut_log();
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            NSError *e = nil;
            u64 start = now_ns();
            BOOL ok = NO;
        again: ;
            const int road = fg_road();
            MTLCompileOptions *opts = [MTLCompileOptions new];
            opts.preprocessorMacros = @{@"STABLE_FG": @(fg_stable()), @"FILL_FG": @(fg_fill()), @"CUT_PCT": @(FG_CUT_PCT),
                                        @"CUT_LOG_FG": @(cut_log), @"RIM_FG": @(fg_rim()), @"EDGE_FG": @(fg_edges()),
                                        @"CAMERA_FG": @(fg_camera()), @"PLANE_FG": @(fg_plane()), @"LIGHT_FG": @(fg_light()),
                                        @"SLOPE_FG": @(road), @"ROAD_FG": @(road), @"LEFT_FG": @(road), @"HALO_FG": @(road),
                                        @"UNCOVER_FG": @(fg_uncover()),
                                        @"TRACK_FG": @(fg_track()), @"COALESCE_FG": @(fg_coalesce()),
                                        @"DETAIL_FG": @(fg_detail()), @"SHADE_FG": @(fg_shade()), @"LAMP_FG": @(fg_lamp())};
            if (fg_camera()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_CAMERA=1: what stands still in the world follows the camera's own step\n");
            if (fg_plane()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_PLANE=1: with the HUD on its own plane no text is looked for in the frames\n");
            if (fg_light()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_LIGHT=1: the road under the camera's own car keeps the light of its place\n");
            if (road) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_ROAD=1: the road under the camera's own car is the one seen ahead of it before\n");
            if (fg_uncover()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_UNCOVER=1: check the projection around newly visible surfaces\n");
            if (fg_coalesce()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_COALESCE=1: combine overlapping motion keys on supported groups\n");
            if (fg_track()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_TRACK=1: keep matching moving detail out of the screen text mask\n");
            if (fg_detail()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_DETAIL=1: generated frames keep the fine detail of the title's\n");
            if (fg_shade()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_SHADE=1: road under trees keeps its spots of light and shade\n");
            if (fg_lamp()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_LAMP=1: light that stands still on the screen stays where it is at night\n");
            if (fg_edges()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_EDGES=1: uncovered parts settle on the farther surface, still parts blend in\n");
            if (fg_rim()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_RIM=1: a shadow fixed to the camera holds its place at the bottom edge\n");
            if (fg_fill()) fprintf(stderr, "victory_metal: VICTORY_FRAMEGEN_FILL=1: gaps filled from surrounding background, cut fallback below %u%% depth agreement\n", (unsigned)FG_CUT_PCT);
            id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:MVFG_SOURCE] options:opts error:&e];
            static NSString *names[22] = {@"mvfg_prep", @"mvfg_keys", @"mvfg_scatter", @"mvfg_tiled", @"mvfg_resolve_sdr", @"mvfg_resolve", @"mvfg_cut",
                                          @"mvfg_steps", @"mvfg_keys_a", @"mvfg_scatter_a", @"mvfg_light_sdr", @"mvfg_light",
                                          @"mvfg_slope", @"mvfg_slope_fill", @"mvfg_ground", @"mvfg_lit", @"mvfg_tones", @"mvfg_calm", @"mvfg_memory", @"mvfg_road", @"mvfg_long", @"mvfg_edges"};
            const int count = road ? 22 : fg_light() ? 12 : fg_camera() ? 10 : fg_fill() ? 7 : 6;
            ok = l != nil;
            for (int i = 0; i < count && ok; i++) {
                id<MTLFunction> f = [l newFunctionWithName:names[i]];
                fg_pipe[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
                if (!fg_pipe[i]) ok = NO;
            }
            if (!ok && road) {
                fprintf(stderr, "victory_metal: framegen: the passes of VICTORY_FRAMEGEN_ROAD=1 did not build (%s); going on without them\n", e.localizedDescription.UTF8String ?: "?");
                atomic_store(&fg_road_refused, 1);
                goto again;
            }
            if (ok) fprintf(stderr, "victory_metal: framegen: mvfg, %d passes built in %.0f ms on another thread\n", count, (double)(now_ns() - start) * 1e-6);
            else fprintf(stderr, "victory_metal: framegen: mvfg, its passes did not build (%s); the title's frames are shown as they are\n",
                         e.localizedDescription.UTF8String ?: "?");
            atomic_store(&fg_pipe_state, ok ? 2 : 3);
        });
    }
    return atomic_load(&fg_pipe_state) == 2;
}
// VICTORY_FRAMEGEN_OFF=nogen: the copies are taken and counted, nothing is generated (to tell the two apart).
static int fg_nogen(void) { static int on = -1; if (on < 0) { const char *v = getenv("VICTORY_FRAMEGEN_OFF"); on = v && strstr(v, "nogen") != NULL; } return on; }
static uint32_t fg_switches(void)
{
    static int once; static uint32_t flags;
    if (!once) {
        const char *v = getenv("VICTORY_FRAMEGEN_OFF");
        static const struct { const char *name; uint32_t bit; } all[7] = { {"nogap", 8}, {"noedge", 16}, {"noshade", 32}, {"nocore", 64},
                                                                         {"noboth", 128}, {"mvflip", 256}, {"nofringe", 0x80000000u} };
        for (int i = 0; v && i < 7; i++) if (strstr(v, all[i].name)) flags |= all[i].bit;
        if (flags) fprintf(stderr, "victory_metal: framegen: rules off by VICTORY_FRAMEGEN_OFF=%s (flags %#x)\n", v, flags);
        once = 1;
    }
    return flags;
}
// As in ZverDVD 0.4 and 0.5, hold replacements through the next title
// serial. Display buffers retain their inputs and slots stay pinned separately.
static id<MTLTexture> fg_tex(id<MTLTexture> have, MTLPixelFormat f, NSUInteger w, NSUInteger h, MTLTextureUsage u)
{
    if (have && have.width == w && have.height == h && have.pixelFormat == f && (have.usage & u) == u) return have;
    retire(have);
    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
    td.usage = u; td.storageMode = MTLStorageModePrivate;
    return [device newTextureWithDescriptor:td];
}
static id<MTLBuffer> fg_buf(id<MTLBuffer> have, NSUInteger bytes)
{
    if (have && have.length >= bytes) return have;
    retire(have);
    return [device newBufferWithLength:bytes options:MTLResourceStorageModePrivate];
}
// The copies an upscaling's depth and motion vectors go into (render size w x h); NO, said once, where there are none.
static int upscale_tidy_on(void);
// K_UPSCALE bit 16 marks motion on the output grid. A top-left crop
// of that field cannot be paired with the render grid's depth. Allow
// larger backing textures for render-grid motion and dynamic resolution.
static int fg_motion_grid(const uint32_t *c, u64 width, u64 height)
{
    if (!c[0] || !c[1] || width < c[0] || height < c[1]) return 0;
    if ((c[8] & 16u) && (c[2] > c[0] || c[3] > c[1]) && width >= c[2] && height >= c[3]) return 0;
    return 1;
}
static BOOL fg_capture_fit(id<MTLTexture> depth, id<MTLTexture> motion, const uint32_t *c, MTLBlitOption *option)
{
    const uint32_t w = c[0], h = c[1];
    MTLPixelFormat df = depth.pixelFormat, mf = motion.pixelFormat;
    BOOL depth_ok = df == MTLPixelFormatDepth32Float || df == MTLPixelFormatDepth32Float_Stencil8 || df == MTLPixelFormatR32Float;
    BOOL motion_ok = mf == MTLPixelFormatRG16Float || mf == MTLPixelFormatRG32Float || mf == MTLPixelFormatRGBA16Float;
    if (!depth_ok || !motion_ok || w > depth.width || h > depth.height || !fg_motion_grid(c, motion.width, motion.height)) {
        static atomic_int said;
        if (!atomic_exchange(&said, 1))
            fprintf(stderr, "victory_metal: framegen: no copies for depth %lux%lu format %lu and motion vectors %lux%lu format %lu at render %ux%u; "
                    "no frames are generated\n", (unsigned long)depth.width, (unsigned long)depth.height, (unsigned long)df,
                    (unsigned long)motion.width, (unsigned long)motion.height, (unsigned long)mf, w, h);
        return NO;
    }
    *option = df == MTLPixelFormatDepth32Float_Stencil8 ? MTLBlitOptionDepthFromDepthStencil : MTLBlitOptionNone;
    const MTLTextureUsage use = MTLTextureUsageShaderRead | (upscale_tidy_on() ? MTLTextureUsageShaderWrite : 0); // (upscale_tidy writes them)
    fg_pdepth = fg_tex(fg_pdepth, MTLPixelFormatR32Float, w, h, use);
    fg_pmotion = fg_tex(fg_pmotion, mf, w, h, use);
    fg_pbuf = fg_buf(fg_pbuf, (NSUInteger)w * h * 4);
    return fg_pdepth && fg_pmotion && fg_pbuf;
}
// What the copies just recorded are of (c: K_UPSCALE's constants, 20 dwords).
static void fg_capture_note(const uint32_t *c, id<MTLTexture> depth, id<MTLTexture> motion)
{
    union { uint32_t u; float f; } f[20];
    for (int i = 0; i < 20; i++) f[i].u = c[i];
    struct fg_inputs in = { .valid = 1, .reset = (c[8] & 8) != 0 || fg_context != c[11],
                            .rsz = { c[0], c[1] }, .inverted = (c[8] & 2) != 0, .vscale = { f[6].f, f[7].f }, .planes = { f[16].f, f[17].f },
                            .jitter = { f[4].f, f[5].f }, .fov = f[18].f };
    fg_context = c[11];
    static u64 last[6]; static int said;
    u64 now[6] = { c[0], c[1], depth.pixelFormat, motion.pixelFormat, ((u64)c[6] << 32) | c[7], c[8] & 2 };
    if (memcmp(now, last, sizeof now) && said < 8) {
        said++; memcpy(last, now, sizeof now);
        fprintf(stderr, "victory_metal: framegen: inputs: render %ux%u, depth %lux%lu format %lu%s, motion vectors %lux%lu format %lu scale %g %g, "
                "planes %g %g, field of view %g, frame %g ms\n", c[0], c[1], (unsigned long)depth.width, (unsigned long)depth.height, (unsigned long)depth.pixelFormat,
                in.inverted ? " inverted" : "", (unsigned long)motion.width, (unsigned long)motion.height, (unsigned long)motion.pixelFormat,
                (double)f[6].f, (double)f[7].f, (double)f[16].f, (double)f[17].f, (double)f[18].f, (double)f[19].f);
    }
    fg_pin = in;
}
// The generation's command buffer is its own, so its GPU time is the generation's alone.
static void fg_timed(id<MTLCommandBuffer> commands)
{
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status == MTLCommandBufferStatusCompleted && done.GPUEndTime > done.GPUStartTime) {
            atomic_fetch_add(&fg_gpu_ns, (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9));
            atomic_fetch_add(&fg_gpu_n, 1);
        } else if (done.status == MTLCommandBufferStatusError) {
            static _Atomic u64 said;
            if (atomic_fetch_add(&said, 1) < 4)
                fprintf(stderr, "victory_metal: framegen: its command buffer failed: code %ld, %s\n", (long)done.error.code,
                        done.error.localizedDescription.UTF8String ?: "?");
        }
    }];
}
static struct fg_k fg_last_k; // the constants of the last generation, for VICTORY_FRAMEGEN_DUMP
// Records the frame half-way between slots a (the older) and b into fg_gen[b]; NO where it cannot be.
static BOOL fg_generate(int a, int b)
{
    id<MTLTexture> pa = fg_ring[a], pb = fg_ring[b];
    const struct fg_inputs *ia = &fg_in[a], *ib = &fg_in[b];
    MTLPixelFormat pf = pb.pixelFormat;
    // What mvfg_resolve_sdr is built for; anything else takes the general form.
    const uint32_t usual = 1u | (fg_plane() ? FG_PLANE_BIT : 0u);
    uint32_t flags = fg_switches() | (ib->inverted ? 1u : 0u) | (fg_plane() && fg_ohas[a] && fg_ohas[b] ? FG_PLANE_BIT : 0u);
    // This first pair uses the general resolve. Its older frame starts the new history.
    if (ia->reset) flags |= FG_RESET_A_BIT;
    if (pf == MTLPixelFormatRGBA16Float) flags |= 2u;
    else if (pf != MTLPixelFormatRGBA8Unorm && pf != MTLPixelFormatBGRA8Unorm && pf != MTLPixelFormatRGB10A2Unorm) {
        static atomic_int said;
        if (!atomic_exchange(&said, 1))
            fprintf(stderr, "victory_metal: framegen: no generation for a picture of format %lu; the title's frames are shown as they are\n", (unsigned long)pf);
        return NO;
    }
    if (!fg_pipelines()) return NO;
    MTLTextureUsage rw = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    fg_gen[b] = fg_tex(fg_gen[b], pf, pb.width, pb.height, rw);
    fg_dil = fg_tex(fg_dil, MTLPixelFormatRGBA16Float, ib->rsz[0], ib->rsz[1], rw);
    fg_lvl = fg_tex(fg_lvl, MTLPixelFormatRGBA16Float, ib->rsz[0], ib->rsz[1], rw);
    NSUInteger pixels = (NSUInteger)ib->rsz[0] * ib->rsz[1];
    if (fg_stable() && pixels > (1u << 28)) return NO;
    // The keys; the cut's four counts; with the camera's step the older frame's keys and 64 words of the step; with the
    // road 32 x 18 cells of 8 words and a byte for each pixel of the lower half; eight words for each 8 x 8 texels (TILES_AT).
    const BOOL road = fg_road();
    fg_keys = fg_buf(fg_keys, pixels * (fg_stable() ? 8 : 4) + 16 + (fg_camera() ? pixels * 8 + 256 : 0)
                              + (fg_camera() ? 32 * 18 * 32 + (pb.width * (pb.height - pb.height / 2) + 3) / 4 * 4 : 0)
                              + (fg_camera() ? (NSUInteger)((ib->rsz[0] + 7) / 8) * ((ib->rsz[1] + 7) / 8) * 32 : 0));
    if (!fg_gen[b] || !fg_dil || !fg_lvl || !fg_keys) return NO;
    for (int i = 0; i < 2 && road; i++)
        if (!(fg_road_mem[i] = fg_buf(fg_road_mem[i], FG_ROAD_BYTES))) return NO;
    struct fg_k k = { { ib->rsz[0], ib->rsz[1] }, { ia->rsz[0], ia->rsz[1] }, { (uint32_t)pb.width, (uint32_t)pb.height },
                      { ib->vscale[0], ib->vscale[1] }, { ia->vscale[0], ia->vscale[1] }, 0.5f, 0, flags, ib->planes[0], ib->planes[1], 0 };
    id<MTLCommandBuffer> commands = [queue commandBuffer];
    if (!commands) return NO;
    if (road && fg_road_slot != a) { // what is kept is of another frame than the older one of this pair
        id<MTLBlitCommandEncoder> clear = [commands blitCommandEncoder];
        if (!clear) return NO;
        [clear waitForFence:fence];
        [clear fillBuffer:fg_road_mem[fg_road_now] range:NSMakeRange(0, 4) value:0];
        [clear updateFence:fence];
        [clear endEncoding];
    }
    id<MTLComputeCommandEncoder> c = road ? [commands computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent] : [commands computeCommandEncoder];
    if (!c) return NO;
    [c waitForFence:fence];
    fg_last_k = k;
    [c setBytes:&k length:sizeof k atIndex:0];
    [c setBuffer:fg_keys offset:0 atIndex:1];
    [c setTexture:pa atIndex:0]; [c setTexture:pb atIndex:1];
    [c setTexture:fg_depth[b] atIndex:2]; [c setTexture:fg_motion[b] atIndex:3];
    [c setTexture:fg_depth[a] atIndex:4]; [c setTexture:fg_motion[a] atIndex:5];
    [c setTexture:fg_dil atIndex:6]; [c setTexture:fg_lvl atIndex:7]; [c setTexture:fg_gen[b] atIndex:8];
    MTLSize g8 = MTLSizeMake(8, 8, 1), rg = MTLSizeMake((k.rsz[0] + 7) / 8, (k.rsz[1] + 7) / 8, 1);
    MTLBarrierScope all = MTLBarrierScopeTextures | MTLBarrierScopeBuffers;
    if (road) {
        [c setBuffer:fg_road_mem[fg_road_now] offset:0 atIndex:2];
        fg_road_now ^= 1;
        [c setBuffer:fg_road_mem[fg_road_now] offset:0 atIndex:3];
        // Passes of one stage need nothing of each other and run side by side. The one of a single group stands first: the
        // groups of a stage start in this order, and it would wait for all of the others'.
        // The picture itself (`resolve`) is made in three parts: its upper half needs nothing of the road's passes, and fills the time in
        // which these few groups leave the GPU idle. What the road's passes and the light made of the lower half it leaves alone.
        const int resolve = flags == usual ? 4 : 5, light = (flags & FG_PLANE_BIT) ? (flags == usual ? 10 : 11) : -1;
        const uint32_t rows = (k.osz[1] + 7) / 8, upper = k.osz[1] / 2 / 8, first = upper * 9 / 20;
        // (The road's plane, 14, asks whether the cut, 6, found one: beside it that was a throw of dice, and the memory began anew
        // now and then for nothing. scatter_a, 9, adds to the keys only what no reader beside it looks at.)
        const struct { int pass; uint32_t from, rows; } stages[13][3] = {
            { {7}, {0}, {-1} }, { {1}, {6}, {21} }, { {14}, {2}, {8} }, { {3}, {12}, {9} }, { {13}, {-1} }, { {15}, {resolve, 0, first}, {-1} },
            { {16}, {resolve, first, upper - first}, {-1} }, { {17}, {-1} }, { {18}, {-1} }, { {19}, {-1} }, { {20}, {-1} }, { {light}, {-1} },
            { {resolve, upper, rows - upper}, {-1} } };
        MTLSize one = MTLSizeMake(1, 1, 1), g16 = MTLSizeMake(16, 16, 1), g32 = MTLSizeMake(32, 1, 1), tiles = MTLSizeMake((k.rsz[0] + 63) / 64, (k.rsz[1] + 63) / 64, 1),
                older = MTLSizeMake((k.rsz_a[0] + 7) / 8, (k.rsz_a[1] + 7) / 8, 1), whole = MTLSizeMake((k.osz[0] + 7) / 8, rows, 1),
                lower = MTLSizeMake((k.osz[0] + 7) / 8, (k.osz[1] - k.osz[1] / 2 + 7) / 8, 1), light_cells = MTLSizeMake(30, 11, 1);
        // The second A pass marks halos for both grids. Each source bounds its own reads.
        const MTLSize both = MTLSizeMake(MAX(older.width, rg.width), MAX(older.height, rg.height), 1);
        const MTLSize groups[22] = { rg, rg, rg, tiles, whole, whole, tiles, MTLSizeMake(2, 1, 1), older, both, lower, lower,
                                     MTLSizeMake(32, 18, 1), one, one, light_cells, one, light_cells, MTLSizeMake(96, 60, 1), lower, lower, rg };
        for (int s = 0; s < 13; s++) {
            if (stages[s][0].pass < 0) continue;
            if (s) [c memoryBarrierWithScope:all];
            for (int i = 0; i < 3 && stages[s][i].pass >= 0; i++) {
                const int pass = stages[s][i].pass;
                MTLSize n = groups[pass];
                if (pass == resolve) {
                    const uint32_t from = stages[s][i].from * 8;
                    if (!stages[s][i].rows) continue;
                    [c setBytes:&from length:sizeof from atIndex:4];
                    n.height = stages[s][i].rows;
                }
                [c setComputePipelineState:fg_pipe[pass]];
                [c dispatchThreadgroups:n threadsPerThreadgroup:pass == 21 ? g32 : pass == 3 || pass == 7 || pass == 13 || pass == 14 || pass == 16 ? g16 : g8];
            }
        }
    }
    for (int i = 0; i < 3 && !road; i++) {
        [c setComputePipelineState:fg_pipe[i]];
        [c dispatchThreadgroups:rg threadsPerThreadgroup:g8];
        if (i == 0 && fg_fill()) {
            [c memoryBarrierWithScope:all];
            [c setComputePipelineState:fg_pipe[6]];
            [c dispatchThreadgroups:MTLSizeMake((k.rsz[0] + 63) / 64, (k.rsz[1] + 63) / 64, 1) threadsPerThreadgroup:g8];
        }
        if (i == 0 && fg_camera()) {
            [c memoryBarrierWithScope:all];
            [c setComputePipelineState:fg_pipe[7]];
            [c dispatchThreadgroups:MTLSizeMake(2, 1, 1) threadsPerThreadgroup:MTLSizeMake(16, 16, 1)];
        }
        [c memoryBarrierWithScope:all];
    }
    for (int i = 8; i < 10 && fg_camera() && !road; i++) {
        [c setComputePipelineState:fg_pipe[i]];
        [c dispatchThreadgroups:MTLSizeMake((k.rsz_a[0] + 7) / 8, (k.rsz_a[1] + 7) / 8, 1) threadsPerThreadgroup:g8];
        [c memoryBarrierWithScope:all];
    }
    if (!road) {
        [c setComputePipelineState:fg_pipe[3]];
        [c dispatchThreadgroups:MTLSizeMake((k.rsz[0] + 63) / 64, (k.rsz[1] + 63) / 64, 1) threadsPerThreadgroup:MTLSizeMake(16, 16, 1)];
        [c memoryBarrierWithScope:all];
        const uint32_t from = 0;
        [c setBytes:&from length:sizeof from atIndex:4];
        [c setComputePipelineState:fg_pipe[flags == usual ? 4 : 5]];
        [c dispatchThreadgroups:MTLSizeMake((k.osz[0] + 7) / 8, (k.osz[1] + 7) / 8, 1) threadsPerThreadgroup:g8];
    }
    if (!road && fg_light() && (flags & FG_PLANE_BIT)) { // over the lower half
        [c memoryBarrierWithScope:all];
        [c setComputePipelineState:fg_pipe[flags == usual ? 10 : 11]];
        [c dispatchThreadgroups:MTLSizeMake((k.osz[0] + 7) / 8, (k.osz[1] - k.osz[1] / 2 + 7) / 8, 1) threadsPerThreadgroup:g8];
    }
    [c updateFence:fence];
    if (rr_frag_level() >= 3) [c updateFence:gfence];
    [c endEncoding];
    if (fg_fill() && fg_cut_log()) {
        // The detector's counts, read back without waiting: the count of cuts and the trace are the CPU's only use.
        id<MTLBuffer> seen = [device newBufferWithLength:16 options:MTLResourceStorageModeShared];
        id<MTLBlitCommandEncoder> back = [commands blitCommandEncoder];
        [back waitForFence:fence];
        [back copyFromBuffer:fg_keys sourceOffset:pixels * (fg_stable() ? 8 : 4) toBuffer:seen destinationOffset:0 size:16];
        [back updateFence:fence];
        [back endEncoding];
        u64 frame = fg_frame;
        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
            if (done.status != MTLCommandBufferStatusCompleted) return;
            const uint32_t *n = seen.contents;
            BOOL cut = n[2] * 100u < n[0] * (uint32_t)FG_CUT_PCT;
            if (cut) atomic_fetch_add(&fg_n_cut, 1);
            if (fg_cut_log() >= 2 || (cut && fg_cut_log()))
                fprintf(stderr, "victory_metal: framegen: cut %d frame %llu points %u in %u depth %u colour %u\n", (int)cut, frame, n[0], n[1], n[2], n[3] & 0x7fffffffu);
        }];
    }
    fg_timed(commands);
    if (fg_own_queue()) fg_made_at[b] = fg_signal(commands);
    [commands commit];
    return YES;
}
// VICTORY_FRAMEGEN=metalfx: the frame between slots a and b by MetalFX's frame interpolator (MTLFXFrameInterpolator),
// from the same copies, into fg_gen[b]. With `reset` (a scene cut, a first frame, a frame it was not given: a may be
// -1) it is given b alone and its picture is not for showing: the call only starts its history anew. NO where it
// cannot be. The title's vertical field of view is taken as radians where it is under pi.
static id fg_mfx;
static u64 fg_mfx_made[6], fg_mfx_token;
static int fg_mfx_last = -1; // the slot of the frame it was last given
static BOOL fg_interpolate(int a, int b, BOOL reset)
{
    if (@available(macOS 26.0, *)) {
        id<MTLTexture> pb = fg_ring[b], pa = a >= 0 && !reset ? fg_ring[a] : pb;
        const struct fg_inputs *ib = &fg_in[b];
        u64 want[6] = { pb.width, pb.height, pb.pixelFormat, ib->rsz[0], ib->rsz[1], fg_motion[b].pixelFormat };
        if (!fg_mfx_made[0] || memcmp(want, fg_mfx_made, sizeof want)) {
            memcpy(fg_mfx_made, want, sizeof want);
            retire(fg_mfx);
            fg_mfx = nil;
            u64 token = ++fg_mfx_token;
            if ([MTLFXFrameInterpolatorDescriptor supportsDevice:device]) {
                MTLFXFrameInterpolatorDescriptor *d = [MTLFXFrameInterpolatorDescriptor new];
                d.colorTextureFormat = pb.pixelFormat;
                d.outputTextureFormat = pb.pixelFormat;
                d.depthTextureFormat = MTLPixelFormatR32Float;
                d.motionTextureFormat = fg_motion[b].pixelFormat;
                d.inputWidth = ib->rsz[0]; d.inputHeight = ib->rsz[1];
                d.outputWidth = pb.width; d.outputHeight = pb.height;
                // Made on another thread (half a second and more), as the passes above are; nothing is generated
                // until it is there, and its history starts with the first frame it is given.
                dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                    if (@available(macOS 26.0, *)) {
                        u64 start = now_ns();
                        id made = [d newFrameInterpolatorWithDevice:device];
                        fprintf(stderr, "victory_metal: framegen: metalfx, interpolator %s for a %lux%lu picture of format %lu from %lux%lu inputs, %.0f ms on another thread\n",
                                made ? "made" : "NOT made", (unsigned long)d.outputWidth, (unsigned long)d.outputHeight, (unsigned long)d.colorTextureFormat,
                                (unsigned long)d.inputWidth, (unsigned long)d.inputHeight, (double)(now_ns() - start) * 1e-6);
                        pthread_mutex_lock(&submit_lock);
                        if (token == fg_mfx_token) fg_mfx = made;
                        pthread_mutex_unlock(&submit_lock);
                    }
                });
            } else
                fprintf(stderr, "victory_metal: framegen: metalfx, frame interpolation is not supported on this device; the title's frames are shown as they are\n");
        }
        id<MTLFXFrameInterpolator> fi = fg_mfx;
        if (!fi) return NO;
        fg_gen[b] = fg_tex(fg_gen[b], pb.pixelFormat, pb.width, pb.height, MTLTextureUsageShaderRead | fi.outputTextureUsage);
        if (!fg_gen[b]) return NO;
        fi.colorTexture = pb;
        fi.prevColorTexture = pa;
        fi.depthTexture = fg_depth[b];
        fi.motionTexture = fg_motion[b];
        fi.outputTexture = fg_gen[b];
        fi.motionVectorScaleX = ib->vscale[0];
        fi.motionVectorScaleY = ib->vscale[1];
        fi.deltaTime = (float)fg_dt;
        fi.nearPlane = fminf(ib->planes[0], ib->planes[1]);
        fi.farPlane = fmaxf(ib->planes[0], ib->planes[1]);
        fi.fieldOfView = ib->fov < 3.1416f ? ib->fov * 57.29578f : ib->fov;
        fi.aspectRatio = (float)pb.width / (float)pb.height;
        fi.jitterOffsetX = ib->jitter[0];
        fi.jitterOffsetY = ib->jitter[1];
        fi.depthReversed = ib->inverted != 0;
        fi.shouldResetHistory = reset;
        fi.fence = fence;
        id<MTLCommandBuffer> commands = [queue commandBuffer];
        if (!commands) return NO;
        [fi encodeToCommandBuffer:commands];
        fg_timed(commands);
        if (fg_own_queue()) fg_made_at[b] = fg_signal(commands);
        [commands commit];
        return YES;
    }
    static atomic_int said;
    if (!atomic_exchange(&said, 1))
        fprintf(stderr, "victory_metal: framegen: metalfx needs macOS 26; the title's frames are shown as they are\n");
    return NO;
}
// Every 300 frames of the title's: what became of them since the start.
static void fg_report(void)
{
    u64 real = atomic_load(&fg_n_real), n = atomic_load(&fg_gpu_n);
    if (!real || real % 300) return;
    if (fg_fill() && fg_cut_log() && fg_mode() == 2) fprintf(stderr, "victory_metal: framegen: cuts found: %llu (the newer frame shown in place of a generated one)\n", atomic_load(&fg_n_cut));
    fprintf(stderr, "victory_metal: framegen: %s, %llu frames of the title's, %llu generated to; none at %llu resets or first frames, %llu without "
            "inputs, %llu shorter than 40 ms, %llu with the generator not there (being made, refused or off); %llu frames of the title's shown late "
            "(the next came first); generation %.2f ms of GPU each\n",
            fg_mode() == 3 ? "metalfx" : "mvfg", real, atomic_load(&fg_n_gen), atomic_load(&fg_n_reset), atomic_load(&fg_n_noin), atomic_load(&fg_n_fast),
            atomic_load(&fg_n_wait), atomic_load(&fg_n_skipped),
            n ? (double)atomic_load(&fg_gpu_ns) * 1e-6 / (double)n : 0.0);
    if (atomic_load(&fg_n_lost) || atomic_load(&fg_n_hurried) || atomic_load(&fg_n_early)) fprintf(stderr, "victory_metal: framegen: %llu frames of the title's were never shown (the display thread was behind), %llu went to the display before the generated one was seen, %llu at once (two newer were waiting)\n", atomic_load(&fg_n_lost), atomic_load(&fg_n_hurried), atomic_load(&fg_n_early));
    if (atomic_load(&fg_n_unseen)) {
        os_unfair_lock_lock(&fg_turn_lock);
        const double wait = fg_seen_wait();
        os_unfair_lock_unlock(&fg_turn_lock);
        fprintf(stderr, "victory_metal: framegen: %llu generated pictures not seen in time (VICTORY_FRAMEGEN_HAND=1; the wait is %.1f ms now)\n", atomic_load(&fg_n_unseen), wait * 1e3);
    }
    if (atomic_load(&fg_n_crowded)) fprintf(stderr, "victory_metal: framegen: %llu frames found every slot still being shown (VICTORY_FRAMEGEN_QUEUE=1)\n", atomic_load(&fg_n_crowded));
    os_unfair_lock_lock(&fg_pace_lock);
    double off = fg_off_n ? fg_off_sum / (double)fg_off_n : 0.0, worst = fg_off_worst, pair = fg_off_n ? fg_pair_sum / (double)fg_off_n : 0.0;
    u64 pairs = fg_off_n;
    fg_off_sum = fg_off_worst = fg_pair_sum = 0.0; fg_off_n = 0;
    os_unfair_lock_unlock(&fg_pace_lock);
    fprintf(stderr, "victory_metal: framegen: shown (since the line before): %llu pairs of %.1f ms; the title's frame off the middle of its pair by %.1f ms "
            "on average, %.1f at worst (VICTORY_FRAMEGEN_PACE %.2f)\n", pairs, pair * 1e3, off * 1e3, worst * 1e3, fg_pace());
}
// One picture to the window: the mix of slots `p` and `l` (p >= 0), the frame generated to slot `l` (p == -2) or slot
// `l`, the UI and the pill over it.
// A frame's timing is published under fg_mu with the slots. The
// display thread must not read the producer's mutable fg_dt independently.
static double fg_published_dt, fg_published_middle;
static double fg_work_put, fg_work_woke; // the frame at work: told of, and begun (the display thread's alone)
// `half` > 0: the title's frame of a pair with VICTORY_FRAMEGEN_PACE=seen, to be shown so long after the generated one.
static BOOL fg_unavailable(int slot)
{
    mod_encoded(NO);
    if (slot == -1) atomic_fetch_add(&fg_n_lost, 1);
    else atomic_fetch_add(&fg_n_skipped, 1);
    return NO;
}
static BOOL fg_show(int p, int l, double hold, double half, int rhythm)
{
    @autoreleasepool {
        id<CAMetalDrawable> drawable = [layer nextDrawable];
        fg_turn_first();
        if (!drawable) return fg_unavailable(p);
        const double drawable_at = (double)now_ns() * 1e-9;
        id<MTLTexture> target = drawable.texture;
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = target;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        id<MTLTexture> picture = p == -2 ? fg_gen[l] : fg_ring[p >= 0 ? p : l];
        id<MTLTexture> overlay = fg_ohas[l] ? fg_oring[l] : nil;
        MTLViewport view;
        BOOL bars = prepare_planes(pass, picture, overlay, &view);
        const int own = fg_own_queue() && fg_show_own;
        const int locks = !own || !fg_display_on("VICTORY_FRAMEGEN_FREE", "display_free");
        if (locks) {
            pthread_mutex_lock(&submit_lock);
            recover_queue_locked();
        }
        const double through_at = (double)now_ns() * 1e-9;
        id<MTLCommandBuffer> commands = [own ? fg_queue : queue commandBuffer];
        if (!commands) {
            // A nil buffer never runs the completion which releases a slot.
            if (locks) pthread_mutex_unlock(&submit_lock);
            return fg_unavailable(p);
        }
        if (own) {
            [commands encodeWaitForEvent:fg_event value:p == -2 ? fg_made_at[l] : fg_title_at[l]];
        }
        id<MTLRenderCommandEncoder> e = [commands renderCommandEncoderWithDescriptor:pass];
        if (!e) {
            if (locks) pthread_mutex_unlock(&submit_lock);
            return fg_unavailable(p);
        }
        if (own) {
            atomic_fetch_add(&fg_reading[l], 1);
            [commands addCompletedHandler:^(id<MTLCommandBuffer> done) { (void)done; atomic_fetch_sub(&fg_reading[l], 1); }];
        } else [e waitForFence:fence beforeStages:MTLRenderStageFragment];
        const u64 mods = mod_draw_planes(e, target, picture, p >= 0 ? fg_ring[l] : nil, overlay, bars, view);
        struct fps_hud_uniform hud;
        if (e && prepare_fps_hud(&hud, mods, (float)target.width, (float)target.height, 1)) {
            [e setRenderPipelineState:fps_hud_pipeline];
            [e setVertexBytes:&hud length:sizeof(hud) atIndex:0];
            [e setFragmentBytes:&hud length:sizeof(hud) atIndex:0];
            [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
        }
        const u64 mod_frame = mod_encoded(mod_draw_panel(e, target, mods));
        // Use this submission's ticket. Delayed errors cannot revoke a newer visible frame.
        if (mod_frame) [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
            if (done.status == MTLCommandBufferStatusError) mod_feedback(mod_frame, NO);
        }];
        if (!own) [e updateFence:fence afterStages:MTLRenderStageFragment];
        [e endEncoding];
        if (fg_mvfg()) {
            int generated = p == -2;
            static u64 pictures;
            u64 n = ++pictures; // (this thread alone counts)
            double handed = (double)now_ns() * 1e-9;
            const u64 couple = fg_pair;
            const double put = fg_work_put, woke = fg_work_woke;
            const int side = atomic_load(&ab_b);
            const int hand = rhythm == 2 && own && fg_hand_now;
            [drawable addPresentedHandler:^(id<MTLDrawable> shown) {
                double at = shown.presentedTime, told = (double)now_ns() * 1e-9;
                if (rhythm == 2) { if (generated) fg_turn_seen(couple, at, hand); else fg_turn_shown(couple, at, half); }
                fg_presented(generated, at);
                if (at > 0.0) mod_feedback(mod_frame, YES);
                if (fg_times()) fprintf(stderr, "victory_metal: framegen times: %llu %s handed %.4f hold %.4f shown %.4f own %d pace %d told %.4f half %.4f put %.4f woke %.4f drawable %.4f through %.4f side %d\n",
                                        n, generated ? "made" : "title", handed, hold, at, own, rhythm, told, half, put, woke, drawable_at, through_at, side);
            }];
            if (fg_times()) [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
                fprintf(stderr, "victory_metal: framegen times: %llu gpu %.4f to %.4f\n", n, done.GPUStartTime, done.GPUEndTime);
            }];
            if (hand && generated) [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
                (void)done;
                const double wait = fg_made_done(couple, hold);
                if (wait > 0.0) fg_watch(couple, wait);
            }];
        } else if (mod_frame) {
            [drawable addPresentedHandler:^(id<MTLDrawable> shown) {
                if (shown.presentedTime > 0.0) mod_feedback(mod_frame, YES);
            }];
        }
        if (half > 0.0) {} // below
        else if (hold > 0.0) [commands presentDrawable:drawable afterMinimumDuration:hold];
        else [commands presentDrawable:drawable];
        [commands commit];
        if (locks) pthread_mutex_unlock(&submit_lock);
        if (half > 0.0) {
            [commands waitUntilScheduled]; // a drawable may be handed over from then on
            os_unfair_lock_lock(&fg_turn_lock);
            fg_turn.drawable = drawable; fg_turn.half = half; fg_turn.pair = fg_pair; fg_turn.frame = fg_at_work;
            os_unfair_lock_unlock(&fg_turn_lock);
            fg_turn_go(0);
        }
        return YES;
    }
}
static void *fg_thread(void *unused)
{
    (void)unused;
    u64 seen = 0;
    int held = -1, held_prev = -1; // pin both inputs of a legacy blend until committed
    const char *pair = getenv("VICTORY_FRAMEGEN_PAIR");
    const double pace = fg_mvfg() ? fg_pace() : 0.0;
    const int paired = pair && !strcmp(pair, "1") && pace > 0.0;
    if (paired) fprintf(stderr, "victory_metal: paired presentation, %.2f of half-frame\n", pace);
    for (;;) {
        fg_rank();
        pthread_mutex_lock(&fg_mu);
        while (fg_seq == seen) pthread_cond_wait(&fg_cv, &fg_mu);
        fg_work_put = fg_put_at; fg_work_woke = (double)now_ns() * 1e-9;
        if (held >= 0) atomic_fetch_sub(&fg_reading[held], 1);
        if (held_prev >= 0) atomic_fetch_sub(&fg_reading[held_prev], 1);
        if (seen && fg_seq > seen + 1) atomic_fetch_add(&fg_n_lost, fg_seq - seen - 1);
        seen = fg_seq; int l = fg_latest, p = fg_prevslot, g = fg_latest_gen; double dt = fg_published_dt, middle = fg_published_middle;
        atomic_fetch_add(&fg_reading[held = l], 1);
        held_prev = !fg_mvfg() && dt > 0.04 ? p : -1;
        if (held_prev >= 0) atomic_fetch_add(&fg_reading[held_prev], 1);
        pthread_mutex_unlock(&fg_mu);
        fg_at_work = seen;
        fg_show_own = fg_own_for(seen);
        fg_hand_now = fg_hand();
        double hold = dt * 0.5 * pace;
        if (paired) {
            // Let the compositor space the two pictures. Don't add a
            // second half-frame sleep after a potentially blocking drawable
            // acquisition. No hold on menus, resets or missing MV inputs.
            hold = g ? fmin(hold, 1.0 / 30.0) : 0.0;
            const int rhythm = fg_rhythm(seen);
            fg_pair++;
            if (g && !fg_show(-2, l, hold, 0.0, rhythm)) {
                // No callback can arrive for a picture never queued.
                // Present the real one immediately, with no partner delay.
                g = 0;
                hold = 0.0;
            }
            if (rhythm == 2) fg_show(-1, l, 0.0, g ? fmin(middle * 0.5, 0.05) : 0.0, rhythm);
            else fg_show(-1, l, g && rhythm == 1 ? fg_even_hold(dt, hold) : hold, 0.0, rhythm);
            continue;
        }
        // Above about 25 frames a second a mix adds judder, not smoothness. (mvfg: fg_submit decided, and generated.)
        if (fg_mvfg() ? g : (p >= 0 && dt > 0.04)) {
            if (!fg_show(fg_mvfg() ? -2 : p, l, hold, 0.0, 0)) {
                // No intermediate picture was submitted. Do not wait or skip
                // the real frame on the assumption that it was.
                fg_show(-1, l, 0.0, 0.0, 0);
                continue;
            }
            // Half a frame on screen, unless the next frame is already here.
            struct timespec until; clock_gettime(CLOCK_REALTIME, &until);
            u64 ns = (u64)until.tv_nsec + (u64)(dt * 0.5e9);
            until.tv_sec += (time_t)(ns / 1000000000ull); until.tv_nsec = (long)(ns % 1000000000ull);
            pthread_mutex_lock(&fg_mu);
            while (fg_seq == seen && pthread_cond_timedwait(&fg_cv, &fg_mu, &until) == 0) {}
            int newer = fg_seq != seen;
            pthread_mutex_unlock(&fg_mu);
            // The next frame came first. With a generator the title's frame is still shown, at once and late (its
            // slot is not written before the frame after the next), and only then the frame generated to the next.
            if (newer) { if (fg_mvfg()) { atomic_fetch_add(&fg_n_skipped, 1); fg_show(-1, l, hold, 0.0, 0); } continue; }
        }
        fg_show(-1, l, hold, 0.0, 0);
    }
    return NULL;
}
static void fg_start(void) { pthread_t th; pthread_create(&th, NULL, fg_thread, NULL); pthread_detach(th); }
// The title's present with VICTORY_FRAMEGEN=1: copy, hand over, return.
// Optional temporal diagnostic. Arm by placing a file named go in the
// sequence directory. Save consecutive reduced RGB pairs and raw reversed
// depth for comparison. No synchronous GPU wait or PNG encoding.
static void fg_sequence(u64 frame, int w, int generated)
{
    static const char *dir;
    static int initialised, armed, count;
    if (!initialised) { dir = getenv("VICTORY_METAL_SEQUENCE"); initialised = 1; }
    if (!dir || !*dir || !fg_in[w].valid || count >= 1200) return;
    if (!armed) {
        char path[1024];
        if (snprintf(path, sizeof path, "%s/go", dir) >= (int)sizeof path || unlink(path)) return;
        armed = 1;
    }
    // Limit diagnostic disk usage while preserving consecutive real/FG pairs.
    static int burst = -1;
    static unsigned attempted;
    if (burst < 0) {
        const char *mode = getenv("VICTORY_METAL_SEQUENCE_BURST");
        burst = !mode ? 0 : !strcmp(mode, "road") ? 2 : 1;
    }
    // Sample 18 adjacent pairs, bounded to 83 MB at the current capture size.
    if (burst == 2) {
        if (count >= 36 || (attempted++ % 44) >= 2) return;
    } else if (burst && (attempted++ % 24) >= 6) return;
    id<MTLTexture> color = fg_ring[w], depth = fg_depth[w];
    if (color.width != 1920 || color.height != 1080 || color.pixelFormat != MTLPixelFormatRGBA8Unorm ||
        depth.width != 1280 || depth.height != 720 || depth.pixelFormat != MTLPixelFormatR32Float) return;
    count++;
    id<MTLCommandBuffer> commands = [queue commandBuffer];
    id<MTLBlitCommandEncoder> copy = [commands blitCommandEncoder];
    [copy waitForFence:fence];
    struct shot_item real = {0}, gen = {0}, z = {0};
    BOOL ok = shot_copy(copy, color, &real) && shot_copy(copy, depth, &z);
    BOOL has_gen = generated && fg_gen[w].pixelFormat == color.pixelFormat && shot_copy(copy, fg_gen[w], &gen);
    [copy updateFence:fence];
    [copy endEncoding];
    if (ok) [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status != MTLCommandBufferStatusCompleted) return;
        char path[1024];
        if (snprintf(path, sizeof path, "%s/%08llu.seq", dir, frame) >= (int)sizeof path) return;
        FILE *f = fopen(path, "wbx");
        if (!f) return;
        // 640x360 float32 depth, RGB8 real, then optional RGB8 intermediate.
        const float *d = z.buf.contents;
        float row[640];
        for (int y = 0; y < 360; ++y) {
            for (int x = 0; x < 640; ++x) row[x] = d[2*y*1280 + 2*x];
            fwrite(row, sizeof row, 1, f);
        }
        for (int i = 0; i <= (int)has_gen; i++) {
            const unsigned char *p = i ? gen.buf.contents : real.buf.contents;
            unsigned char rgb[640*3];
            for (int y = 0; y < 360; ++y) {
                for (int x = 0; x < 640; ++x) {
                    const unsigned char *s = p + ((3*y+1)*1920 + 3*x+1)*4;
                    for (int k = 0; k < 3; ++k) rgb[3*x+k] = s[k];
                }
                fwrite(rgb, sizeof rgb, 1, f);
            }
        }
        fclose(f);
    }];
    [commands commit];
}

// VICTORY_FRAMEGEN_DUMP=<folder> (a diagnostic, off by default): once <folder>/go is there, every
// VICTORY_FRAMEGEN_DUMP_EVERY-th (6) generation's exact inputs and output are written, VICTORY_FRAMEGEN_DUMP_N (120)
// of them; a new go asks for as many again, 240 at most in all. So a changed
// generator can be run on the same frames outside the game. 256 bytes of header (FGD1), then the textures' rows.
static void fg_dump(u64 frame, int l, int w)
{
    static const char *dir; static int once, armed, every, seen, count, each;
    if (!once) {
        dir = getenv("VICTORY_FRAMEGEN_DUMP");
        const char *e = getenv("VICTORY_FRAMEGEN_DUMP_EVERY");
        every = e && atoi(e) > 0 ? atoi(e) : 6;
        const char *n = getenv("VICTORY_FRAMEGEN_DUMP_N");
        each = n && atoi(n) > 0 ? atoi(n) : 120;
        once = 1;
    }
    if (!dir || !*dir || count >= 240) return;
    if (!armed) {
        char go[1024];
        if (snprintf(go, sizeof go, "%s/go", dir) >= (int)sizeof go || unlink(go)) return;
        armed = each;
        seen = 0;
    }
    if (seen++ % every) return;
    armed--;
    id<MTLTexture> t[7] = { fg_ring[l], fg_ring[w], fg_gen[w], fg_depth[w], fg_motion[w], fg_depth[l], fg_motion[l] };
    struct { uint32_t magic, version, frame, generated; struct fg_k k; struct { uint32_t w, h, format, row; u64 at; } t[7]; u64 pad; } h;
    _Static_assert(sizeof h == 256, "FGD1 header");
    memset(&h, 0, sizeof h);
    h.magic = 0x31444746u; h.version = 1; h.frame = (uint32_t)frame; h.generated = 1; h.k = fg_last_k;
    u64 at = sizeof h;
    for (int i = 0; i < 7; i++) {
        if (!t[i]) return;
        MTLPixelFormat f = t[i].pixelFormat;
        uint32_t px = f == MTLPixelFormatRGBA16Float || f == MTLPixelFormatRG32Float ? 8 : 4;
        h.t[i].w = (uint32_t)t[i].width; h.t[i].h = (uint32_t)t[i].height; h.t[i].format = (uint32_t)f;
        h.t[i].row = h.t[i].w * px; h.t[i].at = at;
        at += (u64)h.t[i].row * h.t[i].h;
    }
    id<MTLBuffer> out = [device newBufferWithLength:at options:MTLResourceStorageModeShared];
    if (!out) return;
    memcpy(out.contents, &h, sizeof h);
    count++;
    id<MTLCommandBuffer> commands = [queue commandBuffer];
    id<MTLBlitCommandEncoder> b = [commands blitCommandEncoder];
    [b waitForFence:fence];
    for (int i = 0; i < 7; i++)
        [b copyFromTexture:t[i] sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(h.t[i].w, h.t[i].h, 1)
                  toBuffer:out destinationOffset:h.t[i].at destinationBytesPerRow:h.t[i].row destinationBytesPerImage:(NSUInteger)h.t[i].row * h.t[i].h];
    [b updateFence:fence];
    [b endEncoding];
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status != MTLCommandBufferStatusCompleted) return;
        char path[1024];
        if (snprintf(path, sizeof path, "%s/%08llu.fgd", dir, frame) >= (int)sizeof path) return;
        FILE *f = fopen(path, "wbx");
        if (!f) return;
        fwrite(out.contents, 1, out.length, f);
        fclose(f);
    }];
    [commands commit];
}

// VICTORY_METAL_SEQUENCE_UI=<folder> (a diagnostic, off by default): the title's overlay plane (its HUD, which the
// .seq files do not hold) as it was presented, whole; once <folder>/go is there, 160 presents at most. Four words
// (width, height, MTLPixelFormat, bytes a row), then the rows.
static void ui_sequence(u64 frame, int w)
{
    static const char *dir; static int once, armed, count;
    if (!once) { dir = getenv("VICTORY_METAL_SEQUENCE_UI"); once = 1; }
    if (!dir || !*dir || !fg_ohas[w] || count >= 160) return;
    if (!armed) {
        char go[1024];
        if (snprintf(go, sizeof go, "%s/go", dir) >= (int)sizeof go || unlink(go)) return;
        armed = 1;
    }
    count++;
    id<MTLCommandBuffer> commands = [queue commandBuffer];
    id<MTLBlitCommandEncoder> copy = [commands blitCommandEncoder];
    [copy waitForFence:fence];
    struct shot_item ui = {0};
    BOOL ok = shot_copy(copy, fg_oring[w], &ui);
    [copy updateFence:fence];
    [copy endEncoding];
    if (ok) [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        char path[1024];
        if (done.status != MTLCommandBufferStatusCompleted || snprintf(path, sizeof path, "%s/%08llu.ui", dir, frame) >= (int)sizeof path) return;
        FILE *f = fopen(path, "wbx");
        if (!f) return;
        uint32_t h[4] = { (uint32_t)ui.tex.width, (uint32_t)ui.tex.height, (uint32_t)ui.tex.pixelFormat, (uint32_t)ui.row };
        // Optional lossless top-left native HUD crop for bounded runs.
        if (getenv("VICTORY_METAL_SEQUENCE_TIP") && h[2] == MTLPixelFormatRGBA8Unorm && h[0] >= 964 && h[1] >= 830) {
            h[0] = 912; h[1] = 284; h[3] = h[0] * 4;
            fwrite(h, sizeof h, 1, f);
            const uint8_t *pixels = ui.buf.contents;
            for (unsigned y = 546; y < 830; ++y)
                fwrite(pixels + y * ui.row + 52 * 4, 1, h[3], f);
        } else {
            fwrite(h, sizeof h, 1, f);
            fwrite(ui.buf.contents, 1, ui.row * ui.tex.height, f);
        }
        fclose(f);
    }];
    [commands commit];
}

static void missing_picture_locked(void);

static void fg_submit(struct present_args *a)
{
    static pthread_once_t once = PTHREAD_ONCE_INIT;
    pthread_once(&once, fg_start);
    fg_tick();
    // One title present, irrespective of how many generated frames reach
    // the panel. The plain present path already counts its own.
    atomic_fetch_add(&pull_presents, 1);
    // Only the two published slots can acquire new readers here.
    pthread_mutex_lock(&fg_mu);
    int l = fg_latest, w = fg_write_slot(l, fg_prevslot, fg_reading);
    pthread_mutex_unlock(&fg_mu);
    pthread_mutex_lock(&submit_lock);
    // The halves of VICTORY_METAL_AB turn by the title's presents, shown this way too: without it a run with frame
    // generation stayed in half A, and its "halves" were one.
    present_half();
    static int discontinuity;
    recover_queue_locked();
    id<MTLTexture> cur = a->texture ? TOBJ(a->texture) : nil, ov = a->overlay ? TOBJ(a->overlay) : nil;
    if (!cur) missing_picture_locked();
    if (w >= 0) {
        fg_ring[w] = cur ? fg_fit(fg_ring[w], cur) : nil;
        if (ov) fg_oring[w] = fg_fit(fg_oring[w], ov);
    }
    id<MTLCommandBuffer> commands = w >= 0 && (!cur || fg_ring[w]) && (!ov || fg_oring[w]) ? [queue commandBuffer] : nil;
    id<MTLBlitCommandEncoder> b = [commands blitCommandEncoder];
    if (!b) {
        // Reusing a reader's slot corrupts the picture already queued. Keep
        // the published pair intact and restart history at the next real frame.
        if (w < 0) atomic_fetch_add(&fg_n_crowded, 1);
        else atomic_fetch_add(&fg_n_lost, 1);
        memset(&fg_pin, 0, sizeof fg_pin);
        fg_mfx_last = fg_road_slot = -1;
        discontinuity = 1;
        pthread_mutex_unlock(&submit_lock);
        CGSize sz = layer.drawableSize;
        a->width = (u64)sz.width; a->height = (u64)sz.height;
        a->ok = 1;
        return;
    }
    if (discontinuity) { l = -1; discontinuity = 0; }
    fg_ohas[w] = ov != nil;
    BOOL fresh = l >= 0 && !pair_planes(fg_ring[l], fg_ohas[l] ? fg_oring[l] : nil, cur, ov);
    int gen = 0;
    struct shot_item shots[5]; int nshots = 0;
    id<MTLCommandBuffer> shot_commands = nil;
    if (fg_mode() == 2) fg_pipelines(); // asked for from the first present on
    if (fg_mvfg()) {
        // The frame's inputs: what its upscaling left since the present before (none: nothing is generated to it).
        id<MTLTexture> td = fg_depth[w], tm = fg_motion[w];
        fg_depth[w] = fg_pdepth; fg_motion[w] = fg_pmotion; fg_pdepth = td; fg_pmotion = tm;
        fg_in[w] = fg_pin;
        memset(&fg_pin, 0, sizeof fg_pin);
    }
    [b waitForFence:fence];
    if (cur) [b copyFromTexture:cur toTexture:fg_ring[w]];
    if (ov) [b copyFromTexture:ov toTexture:fg_oring[w]];
    [b updateFence:fence];
    if (rr_frag_level() >= 3) [b updateFence:gfence];
    [b endEncoding];
    if (fg_own_queue()) fg_title_at[w] = fg_signal(commands);
    [commands commit];
    ui_sequence(a->frame, w);
    if (fg_mvfg()) {
        atomic_fetch_add(&fg_n_real, 1);
        BOOL reset = fg_in[w].reset || l < 0 || fresh || !fg_in[l].valid;
        if (!fg_in[w].valid) { atomic_fetch_add(&fg_n_noin, 1); fg_mfx_last = -1; }
        else if (fg_too_fast(fg_dt)) { atomic_fetch_add(&fg_n_fast, 1); fg_mfx_last = -1; }
        else if (fg_nogen()) { atomic_fetch_add(&fg_n_wait, 1); fg_mfx_last = -1; }
        else if (fg_mode() == 3) {
            // MetalFX keeps a history: a frame it was not given the one before of starts it anew, and is not shown.
            reset = reset || fg_mfx_last != l;
            if (!fg_interpolate(l, w, reset)) { fg_mfx_last = -1; atomic_fetch_add(&fg_n_wait, 1); }
            else { fg_mfx_last = w; if (reset) atomic_fetch_add(&fg_n_reset, 1); else { gen = 1; atomic_fetch_add(&fg_n_gen, 1); } }
        }
        else if (reset) atomic_fetch_add(&fg_n_reset, 1);
        else if (fg_frame = a->frame, fg_generate(l, w)) { gen = 1; atomic_fetch_add(&fg_n_gen, 1); }
        else atomic_fetch_add(&fg_n_wait, 1);
        fg_road_slot = gen && fg_mode() == 2 ? w : -1;
        fg_report();
        fg_delivery_report();
        fg_sequence(a->frame, w, gen);
        if (gen) fg_dump(a->frame, l, w);
        // VICTORY_METAL_SHOT with a generator: at <folder>/go the two frames, the one generated between them and the
        // newer one's depth and motion vectors are written (the pass census of the plain present is not taken here).
        if (gen && shot_dir()) {
            char go[1024]; snprintf(go, sizeof go, "%s/go", shot_dir());
            if (access(go, F_OK) == 0) {
                unlink(go);
                id<MTLTexture> ts[5] = { fg_ring[l], fg_gen[w], fg_ring[w], fg_depth[w], fg_motion[w] };
                static const char *tn[5] = { "fg-older", "fg-generated", "fg-newer", "fg-depth", "fg-motion" };
                shot_commands = [queue commandBuffer];
                id<MTLBlitCommandEncoder> sb = [shot_commands blitCommandEncoder];
                [sb waitForFence:fence];
                for (int i = 0; i < 5; i++) { snprintf(shots[nshots].name, 64, "%s", tn[i]); if (shot_copy(sb, ts[i], &shots[nshots])) nshots++; }
                [sb updateFence:fence];
                [sb endEncoding];
                [shot_commands commit];
            }
        }
    }
    pthread_mutex_unlock(&submit_lock);
    if (shot_commands) {
        [shot_commands waitUntilCompleted];
        shot_frame = a->frame;
        for (int i = 0; i < nshots; i++) shot_write(&shots[i], "");
        for (int i = 0; i < nshots; i++) { shots[i].tex = nil; shots[i].buf = nil; }
        fprintf(stderr, "victory_metal: shot frame %llu: %d images of the frame generator in %s\n", a->frame, nshots, shot_dir());
    }
    pthread_mutex_lock(&fg_mu);
    fg_published_dt = fg_dt; fg_published_middle = fg_middle();
    fg_prevslot = fresh ? -1 : l; fg_latest = w; fg_latest_gen = gen; fg_seq++; atomic_store(&fg_newest, fg_seq);
    fg_put_at = (double)now_ns() * 1e-9;
    pthread_cond_signal(&fg_cv);
    pthread_mutex_unlock(&fg_mu);
    CGSize sz = layer.drawableSize;
    a->width = (u64)sz.width; a->height = (u64)sz.height;
    a->ok = 1;
}

static NTSTATUS present(void *p)
{
    fast_cores();
    if (tl_on()) { os_unfair_lock_lock(&tl_lock); tl_setup(); double nowt = tl_now();
        if (tl_phead && !tl_slow && nowt - tl_pres[(tl_phead - 1) % 32] > tl_limit_s && nowt - tl_slow_at > tl_space_s && nowt - tl_last_dump > 2.0) { tl_slow = 1; tl_slow_at = nowt; tl_slow_gap = nowt - tl_pres[(tl_phead - 1) % 32];
            for (unsigned k = 0; k < 3; k++) tl_slow_before[k] = tl_phead > k + 1 ? tl_pres[(tl_phead - 1 - k) % 32] - tl_pres[(tl_phead - 2 - k) % 32] : 0; }
        tl_pres[tl_phead++ % 32] = nowt; os_unfair_lock_unlock(&tl_lock); }
    struct present_args *a = p;
    atomic_fetch_add(&present_no, 1);
    @autoreleasepool {
        if (!layer) {
            // (A test's present, and only a test's: the title's window has its layer before the first one. It
            // counts for the mesh pull windows and the halves as one shown does, so a present a line there is of
            // both kinds.)
            atomic_fetch_add(&pull_presents, 1);
            pthread_mutex_lock(&submit_lock);
            present_half();
            pthread_mutex_unlock(&submit_lock);
            return 0;
        }
        u64 start = now_ns();
        if (a->refit) fit_layer();
        // Even a blank or overlay-only frame goes through the same display queue.
        // A direct present here could overtake an earlier generated pair.
        id<MTLRenderPipelineState> basePipeline = make_present_pipeline();
        if (fg_on() && basePipeline && (fg_mvfg() || blend_pipeline)) {
            fg_submit(a);
            a->waited_ns = 0;
            a->cpu_ns = now_ns() - start;
            return 0;
        }
        if (!a->texture || !basePipeline) {
            // Consume any stale inputs even when no drawable can be acquired.
            pthread_mutex_lock(&submit_lock);
            missing_picture_locked();
            pthread_mutex_unlock(&submit_lock);
        }
        u64 asked = now_ns();
        id<CAMetalDrawable> drawable = [layer nextDrawable];
        a->waited_ns = now_ns() - asked;
        if (!drawable) {
            mod_encoded(NO);
            a->cpu_ns = now_ns() - start;
            return 0;
        }
        id<MTLTexture> target = drawable.texture;
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = target;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        MTLViewport view;
        // Encoded and committed under the submit lock: Metal orders a fence's
        // waits and updates as they are encoded, so a command buffer must
        // be committed in the order its fence waits were encoded, or one
        // waits for an update committed after it and the queue stalls.
        pthread_mutex_lock(&submit_lock);
        recover_queue_locked();
        bpx_have = 0; bpx_have2 = 0; bpx_between = 0; bpx_open = 0; // the pass census: a frame's passes against its own
        atomic_fetch_add(&mq_presents, 1);
        atomic_fetch_add(&pull_presents, 1);
        atomic_fetch_add(&pa_presents, 1);
        present_half();
        atomic_fetch_add(&bp_presents, 1);
        id<MTLCommandBuffer> commands = [queue commandBuffer];
        if (!commands) {
            mod_encoded(NO);
            pthread_mutex_unlock(&submit_lock);
            a->cpu_ns = now_ns() - start;
            return 0;
        }
        // VICTORY_METAL_SHOT: arm on <folder>/go (record the next frame's passes), dump at the present after it.
        struct shot_item shots[40]; int nshots = 0; BOOL shooting = NO;
        if (shot_dir()) {
            int st = atomic_load(&shot_state);
            if (st == 0) {
                char go[1024]; snprintf(go, sizeof go, "%s/go", shot_dir());
                if (access(go, F_OK) == 0) { unlink(go); os_unfair_lock_lock(&shot_lock); shot_rts = [NSMutableArray new]; os_unfair_lock_unlock(&shot_lock); atomic_store(&shot_state, 1); }
            } else if (st == 1) {
                shooting = YES; shot_frame = a->frame;
                id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
                [blit waitForFence:fence];
                os_unfair_lock_lock(&shot_lock); NSArray<id<MTLTexture>> *rts = [shot_rts copy]; atomic_store(&shot_state, 2); os_unfair_lock_unlock(&shot_lock);
                for (NSUInteger i = 0; i < rts.count && nshots < 36; i++) { snprintf(shots[nshots].name, 64, "rt%02lu", (unsigned long)i); if (shot_copy(blit, rts[i], &shots[nshots])) nshots++; }
                if (a->texture) { snprintf(shots[nshots].name, 64, "plane"); if (shot_copy(blit, TOBJ(a->texture), &shots[nshots])) nshots++; }
                else fprintf(stderr, "victory_metal: shot frame %llu: no plane texture (the window shows the clear colour)\n", a->frame);
                if (a->overlay) { snprintf(shots[nshots].name, 64, "overlay"); if (shot_copy(blit, TOBJ(a->overlay), &shots[nshots])) nshots++; }
                id<MTLTexture> pt = a->texture ? TOBJ(a->texture) : nil, base = pt.parentTexture ?: pt;
                BOOL was_rt = NO; for (id<MTLTexture> r in rts) if (r == pt || (r.parentTexture ?: r) == base) was_rt = YES;
                fprintf(stderr, "victory_metal: shot frame %llu: %lu render targets >= 640 wide this frame; the plane (%p, base %p, %lux%lu, usage %lu) %s one of them\n",
                        a->frame, (unsigned long)rts.count, (__bridge void *)pt, (__bridge void *)base, (unsigned long)pt.width, (unsigned long)pt.height,
                        (unsigned long)pt.usage, was_rt ? "was" : "was NOT");
                [blit endEncoding];
            }
        }
        id<MTLTexture> shown = a->texture && basePipeline ? TOBJ(a->texture) : nil;
        id<MTLTexture> overlay = a->overlay ? TOBJ(a->overlay) : nil;
        BOOL bars = prepare_planes(pass, shown, overlay, &view);
        id<MTLRenderCommandEncoder> encoder = [commands renderCommandEncoderWithDescriptor:pass];
        // After every encoder submitted before it, and before the next frame
        // overwrites the presented texture (all untracked).
        [encoder waitForFence:fence beforeStages:MTLRenderStageFragment];
        const u64 mods = mod_draw_planes(encoder, target, shown, nil, overlay, bars, view);
        struct fps_hud_uniform hud;
        if (encoder && prepare_fps_hud(&hud, mods, (float)target.width, (float)target.height, 0)) {
            [encoder setRenderPipelineState:fps_hud_pipeline];
            [encoder setVertexBytes:&hud length:sizeof(hud) atIndex:0];
            [encoder setFragmentBytes:&hud length:sizeof(hud) atIndex:0];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
        }
        const u64 mod_frame = mod_encoded(mod_draw_panel(encoder, target, mods));
        if (mod_frame) [drawable addPresentedHandler:^(id<MTLDrawable> shownFrame) {
            if (shownFrame.presentedTime > 0.0) mod_feedback(mod_frame, YES);
        }];
        [encoder updateFence:fence afterStages:MTLRenderStageFragment];
        [encoder endEncoding];
        // (`gap_note`: the call, the drawable, and the commit.)
        const double present_at = (double)start * 1e-9, present_shown = (double)(asked + a->waited_ns) * 1e-9, present_committed = tl_now();
        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
            // The present's own GPU time, and its place in the busy and idle sums (VICTORY_METAL_CPU_TIMES=1).
            if (done.status == MTLCommandBufferStatusCompleted && done.GPUEndTime > done.GPUStartTime)
                atomic_fetch_add(&present_gpu_ns, (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9));
            if (getenv("VICTORY_METAL_CPU_TIMES")) gap_note(done, 0, 0, present_at, present_shown, present_committed, 0);
            bp_cb_note(done);
            if (done.status == MTLCommandBufferStatusError) {
                mod_feedback(mod_frame, NO);
                note_revoked(done);
                static _Atomic u64 psaid;
                if (atomic_fetch_add(&psaid, 1) < 4)
                    fprintf(stderr, "victory_metal: present command buffer failed: code %ld, %s\n",
                            (long)done.error.code, done.error.localizedDescription.UTF8String ?: "?");
            }
        }];
        if (shooting) {
            id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
            snprintf(shots[nshots].name, 64, "window"); if (shot_copy(blit, target, &shots[nshots])) nshots++;
            [blit endEncoding];
        }
        // A missing render encoder already reported failure via mod_draw_panel.
        // Commit any independent blits without presenting an unwritten drawable.
        if (encoder) [commands presentDrawable:drawable];
        [commands commit];
        pthread_mutex_unlock(&submit_lock);
        if (shooting) {
            [commands waitUntilCompleted];
            for (int i = 0; i < nshots; i++) shot_write(&shots[i], "");
            for (int i = 0; i < nshots; i++) { shots[i].tex = nil; shots[i].buf = nil; }
            fprintf(stderr, "victory_metal: shot frame %llu: %d images in %s\n", a->frame, nshots, shot_dir());
            atomic_store(&shot_state, 0);
        }
        a->width = target.width;
        a->height = target.height;
        a->cpu_ns = now_ns() - start;
        a->ok = encoder != nil;
    }
    return 0;
}

// Diagnostics, off unless VICTORY_METAL_WRAP_CHECK=1: right before Metal wraps a range, the
// bytes in it that are not writable (the GPU's writes there are dropped with no error on an
// M2 Pro, measured: only the protection at wrap time counts), by kind, and the lifts that failed.
// BEGIN region permissions
// Full Mach region info counts resident and dirty pages across the whole mapping.
// Wrapping a buffer and checking a storage destination need only permissions,
// submap traversal and ownership. The short ABI lays out is_submap differently
// so copy the requested fields by name and pair each struct with its own count.
struct region_access { vm_prot_t protection, max_protection; unsigned int user_tag; boolean_t is_submap; };

static int vm_region_short_on(void)
{
    static _Atomic int cached = -1;
    int on = atomic_load_explicit(&cached, memory_order_relaxed);
    if (on < 0) {
        const char *v = getenv("VICTORY_VM_REGION_SHORT");
        on = v && !strcmp(v, "1");
        atomic_store_explicit(&cached, on, memory_order_relaxed);
    }
    return on;
}

static kern_return_t region_permissions(mach_vm_address_t *address, mach_vm_size_t *size,
                                        natural_t *depth, struct region_access *out)
{
    if (vm_region_short_on()) {
        vm_region_submap_short_info_data_64_t info;
        mach_msg_type_number_t count = VM_REGION_SUBMAP_SHORT_INFO_COUNT_64;
        kern_return_t kr = mach_vm_region_recurse(mach_task_self(), address, size, depth,
                                                  (vm_region_recurse_info_t)&info, &count);
        if (kr != KERN_SUCCESS) return kr;
        if (count < VM_REGION_SUBMAP_SHORT_INFO_COUNT_64) return KERN_FAILURE;
        *out = (struct region_access){info.protection, info.max_protection, info.user_tag, info.is_submap};
    } else {
        vm_region_submap_info_data_64_t info;
        mach_msg_type_number_t count = VM_REGION_SUBMAP_INFO_COUNT_64;
        kern_return_t kr = mach_vm_region_recurse(mach_task_self(), address, size, depth,
                                                  (vm_region_recurse_info_t)&info, &count);
        if (kr != KERN_SUCCESS) return kr;
        if (count < VM_REGION_SUBMAP_INFO_V0_COUNT_64) return KERN_FAILURE;
        *out = (struct region_access){info.protection, info.max_protection, info.user_tag, info.is_submap};
    }
    return KERN_SUCCESS;
}
// END region permissions

static _Atomic u64 wc_protect_failed, wc_wraps, wc_bad, wc_ro, wc_ro_fixed_max, wc_none, wc_hole;
static int wrap_check_on(void) { static int on = -1; if (on < 0) { const char *v = getenv("VICTORY_METAL_WRAP_CHECK"); on = v && strcmp(v, "1") == 0; } return on; }
static void wrap_check(u64 va, u64 len)
{
    mach_vm_address_t cur = va, end = va + len;
    u64 ro = 0, ro_max = 0, none = 0, hole = 0;
    natural_t depth = 0;
    while (cur < end) {
        mach_vm_address_t reg_addr = cur;
        mach_vm_size_t reg_size = 0;
        struct region_access info;
        if (region_permissions(&reg_addr, &reg_size, &depth, &info) != KERN_SUCCESS || reg_size == 0) { hole += end - cur; break; }
        if (info.is_submap) { depth++; continue; }
        if (reg_addr >= end) { hole += end - cur; break; }
        if (reg_addr > cur) { hole += reg_addr - cur; cur = reg_addr; }
        mach_vm_address_t seg_end = reg_addr + reg_size < end ? reg_addr + reg_size : end;
        u64 n = seg_end - cur;
        if (!(info.protection & VM_PROT_READ)) none += n;
        else if (!(info.protection & VM_PROT_WRITE)) { if (info.max_protection & VM_PROT_WRITE) ro += n; else ro_max += n; }
        cur = seg_end;
        depth = 0;
    }
    u64 w = atomic_fetch_add(&wc_wraps, 1) + 1;
    if (ro | ro_max | none | hole) {
        u64 k = atomic_fetch_add(&wc_bad, 1);
        atomic_fetch_add(&wc_ro, ro); atomic_fetch_add(&wc_ro_fixed_max, ro_max); atomic_fetch_add(&wc_none, none); atomic_fetch_add(&wc_hole, hole);
        if (k < 20) fprintf(stderr, "victory_metal: wrap check: [%#llx, +%#llx) not all writable: read-only %llu B (max read-only %llu B), no access %llu B, unmapped %llu B\n",
                            va, len, ro, ro_max, none, hole);
    }
    if ((w & 4095) == 0)
        fprintf(stderr, "victory_metal: wrap check: %llu wraps, %llu not all writable; read-only %llu MiB (max read-only %llu MiB), no access %llu MiB, unmapped %llu MiB; failed lifts %llu\n",
                w, atomic_load(&wc_bad), atomic_load(&wc_ro) >> 20, atomic_load(&wc_ro_fixed_max) >> 20, atomic_load(&wc_none) >> 20, atomic_load(&wc_hole) >> 20, atomic_load(&wc_protect_failed));
}

// VICTORY_METAL_WRITABLE_ALIAS=1 (off by default): Metal maps no-copy memory for the GPU with
// the protection it has when wrapped, and drops GPU writes to pages read-only then with no
// error (an M2 Pro, measured). Lifting the title's own pages (the default path below) races
// with the guards and Wine's write watch, which protect them again (seen: a few wraps a
// thousand left partly read-only) and turns those guards off for the pages it lifts. So the
// range is mapped a second time (mach_vm_remap, copy = FALSE: the same pages both ways), the
// alias made read and write, and Metal wraps the alias; the title's address keeps its
// protection. The alias goes with the buffer (its deallocator), which the PE side releases
// only frames after the GPU's last use. Ported from upstream's victory-d3d12 alias.rs
// (1407de0c, e7f5a3c7). 0 where no alias can be made: the range is wrapped as before.
static int writable_alias_on(void) { static int on = -1; if (on < 0) { const char *v = getenv("VICTORY_METAL_WRITABLE_ALIAS"); on = v && strcmp(v, "1") == 0; } return on; }
static u64 writable_alias(u64 va, u64 len)
{
    static _Atomic u64 failed;
    kern_return_t kr = KERN_INVALID_ARGUMENT;
    mach_vm_address_t at = 0;
    if (!((va | len) & (vm_page_size - 1))) {
        vm_prot_t cur, max;
        kr = mach_vm_remap(mach_task_self(), &at, len, 0, VM_FLAGS_ANYWHERE, mach_task_self(), va, FALSE, &cur, &max, VM_INHERIT_NONE);
        if (kr == KERN_SUCCESS) {
            kr = mach_vm_protect(mach_task_self(), at, len, FALSE, VM_PROT_READ | VM_PROT_WRITE);
            if (kr != KERN_SUCCESS) { mach_vm_deallocate(mach_task_self(), at, len); at = 0; }
        } else {
            at = 0;
        }
    }
    if (!at && atomic_fetch_add(&failed, 1) < 8)
        fprintf(stderr, "victory_metal: no writable alias for [%#llx, +%#llx) (kern_return %d): wrapped as before\n", va, len, kr);
    return at;
}

// 4: wraps PE memory [va, va + len) as a shared, untracked Metal buffer with
// no copy, and makes it resident. Both ends must be page-aligned.
struct wrap_args { u64 va, len, ok, handle, gpu; };
// VICTORY_METAL_CPU_TIMES=1: where a wrap's time goes (lifting the Mach protections, creating the buffer, making it resident).
static _Atomic u64 wrap_split_ns[3];
static NTSTATUS wrap(void *p)
{
    struct wrap_args *a = p;
    static int split_on = -1;
    if (split_on < 0) split_on = getenv("VICTORY_METAL_CPU_TIMES") != NULL;
    u64 wt0 = split_on ? now_ns() : 0, wt1 = 0, wt2 = 0;
    @autoreleasepool {
        // Wine implements MEM_WRITE_WATCH by keeping untouched pages at Mach
        // VM_PROT_READ while VirtualQuery reports PAGE_READWRITE (and
        // VirtualProtect(PAGE_READWRITE) leaves VPROT_WRITEWATCH pages
        // VM_PROT_READ). On Apple Silicon, newBufferWithBytesNoCopy maps
        // VM_PROT_READ pages read-only in the GPU MMU, so a GPU write there
        // faults. Lift any writable-max read-only Mach subregions before
        // wrapping so every page receives a read-write GPU mapping.
        // VICTORY_METAL_WRITABLE_ALIAS=1: wrap a read-write alias of the range instead (see writable_alias).
        u64 at = writable_alias_on() ? writable_alias(a->va, a->len) : 0;
        mach_vm_address_t cur = (mach_vm_address_t)a->va;
        mach_vm_address_t end = at ? cur : cur + (mach_vm_address_t)a->len;
        natural_t depth = 0;
        while (cur < end) {
            mach_vm_address_t reg_addr = cur;
            mach_vm_size_t reg_size = 0;
            struct region_access info;
            kern_return_t kr = region_permissions(&reg_addr, &reg_size, &depth, &info);
            if (kr != KERN_SUCCESS || reg_size == 0) break;
            if (info.is_submap) {
                depth++;
                continue;
            }
            if (reg_addr >= end) break;
            mach_vm_address_t seg_start = reg_addr > cur ? reg_addr : cur;
            mach_vm_address_t seg_end = reg_addr + reg_size;
            if (seg_end > end) seg_end = end;
            if (seg_end <= cur) break;
            if ((info.protection & VM_PROT_READ) && !(info.protection & VM_PROT_WRITE)
                && (info.max_protection & VM_PROT_WRITE)) {
                if (mach_vm_protect(mach_task_self(), seg_start, seg_end - seg_start, FALSE,
                                    info.protection | VM_PROT_WRITE) != KERN_SUCCESS)
                    atomic_fetch_add(&wc_protect_failed, 1);
            }
            cur = seg_end;
            depth = 0;
        }
        if (wrap_check_on()) wrap_check(at ? at : a->va, a->len);
        if (split_on) wt1 = now_ns();
        id<MTLBuffer> b = [device newBufferWithBytesNoCopy:(void *)(uintptr_t)(at ? at : a->va) length:a->len
                                                    options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked
                                                deallocator:at ? ^(void *ptr, NSUInteger n) { mach_vm_deallocate(mach_task_self(), (mach_vm_address_t)ptr, n); } : nil];
        if (split_on) wt2 = now_ns();
        if (!b && at) mach_vm_deallocate(mach_task_self(), at, a->len);
        if (!b) {
            static _Atomic u64 refused;
            if (atomic_fetch_add(&refused, 1) < 4) say_memory("a refused wrap");
            return 0;
        }
        b.label = @"w";
        atomic_fetch_add(&mem_wrap, (long long)a->len);
        make_resident(b);
        a->handle = hand_out(b);
        a->gpu = b.gpuAddress;
        a->ok = 1;
        if (split_on) {
            u64 wt3 = now_ns();
            atomic_fetch_add(&wrap_split_ns[0], wt1 - wt0);
            atomic_fetch_add(&wrap_split_ns[1], wt2 - wt1);
            atomic_fetch_add(&wrap_split_ns[2], wt3 - wt2);
        }
    }
    return 0;
}

// 5: releases a handle (any object this library handed out); a buffer or
// texture also leaves the residency set.
static void prune_empty_tex_heaps(void);
static void keep_heaps(NSUInteger out[3]);
struct release_args { u64 handle; };
static void conc_drop(u64 handle);
// VICTORY_METAL_HOLD_RELEASE=1: command buffers are made without retained references, so a released
// buffer or texture (a wrap of title memory, a texture of a heap) is held (and one not in a heap kept in the residency set) until the GPU has
// finished every command buffer committed up to the next serial after its release, then let go at a
// later submit. Without it, an object leaves at once (or at the next half-second batch) even while a
// command buffer still in flight reads it: a GPU address fault (kIOGPUCommandBufferCallbackErrorPageFault)
// after long play with much memory churn. Off by default.
static int hold_release(void) { static int on = -1; if (on < 0) { const char *v = getenv("VICTORY_METAL_HOLD_RELEASE"); on = v && strcmp(v, "1") == 0; if (on) fprintf(stderr, "victory_metal: released objects held until the GPU is past them (VICTORY_METAL_HOLD_RELEASE)\n"); } return on; }
static NSMutableArray *held_objects;     // released objects, oldest first
static NSMutableArray *held_serials;     // NSNumber: the serial each must see completed
static os_unfair_lock held_lock = OS_UNFAIR_LOCK_INIT;
static unsigned long held_count(void)
{
    os_unfair_lock_lock(&held_lock);
    const unsigned long n = held_objects.count;
    os_unfair_lock_unlock(&held_lock);
    return n;
}
static NTSTATUS release_now(void *raw);
// Lets go of held objects the GPU is past; called at submit, outside the submit lock's encoding.
static void release_held_in_pool(void);
static _Atomic int retired_any;
static void release_held(void)
{
    if (!hold_release() && !atomic_load(&retired_any)) return;
    // submit runs on a Wine thread with no autorelease pool of its own: without one, the autoreleased
    // subarray below kept every released object alive for ever (device memory 14.5 -> 19.7 GiB).
    // Freed on a queue of its own, not here: letting go of a wrap unmaps its memory and leaves the residency
    // set, and while moving thousands come due at once, which held submit for 400-550 ms frames.
    static dispatch_queue_t q;
    static _Atomic int queued;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ q = dispatch_queue_create("victory.metal.release_held", DISPATCH_QUEUE_SERIAL); });
    int no = 0;
    if (!atomic_compare_exchange_strong(&queued, &no, 1)) return;
    dispatch_async(q, ^{ atomic_store(&queued, 0); @autoreleasepool { release_held_in_pool(); } });
}
static void release_held_in_pool(void)
{
    u64 done = event.signaledValue;
    NSMutableArray *ready = nil;
    os_unfair_lock_lock(&held_lock);
    NSUInteger n = 0;
    while (n < held_serials.count && [held_serials[n] unsignedLongLongValue] <= done) n++;
    if (n) {
        ready = [[held_objects subarrayWithRange:NSMakeRange(0, n)] mutableCopy];
        [held_objects removeObjectsInRange:NSMakeRange(0, n)];
        [held_serials removeObjectsInRange:NSMakeRange(0, n)];
    }
    os_unfair_lock_unlock(&held_lock);
    // Each handed over at +1, as a handle is, so it is freed inside release_now as before.
    while (ready.count) {
        void *raw;
        @autoreleasepool { raw = (__bridge_retained void *)ready.lastObject; [ready removeLastObject]; }
        release_now(raw);
    }
}
// An object of the bridge's own that is replaced (a scratch buffer grown) while a command buffer may still name it:
// command buffers of the title's work keep no references (whatever VICTORY_METAL_HOLD_RELEASE says), so it is held as
// a released handle is, until the GPU has finished every command buffer committed up to the one being encoded now, and
// let go then. Held in an array of its own: release_now takes that for neither a resource nor an allocation and only
// lets it go, so nothing of the residency set or of the memory lines, which count the title's objects, is touched.
// (From ZverDVD 078b32fa.)
static void retire(id object)
{
    if (!object) return;
    os_unfair_lock_lock(&held_lock);
    u64 after = atomic_load_explicit(&last_serial, memory_order_acquire) + 1;
    if (!held_objects) { held_objects = [NSMutableArray new]; held_serials = [NSMutableArray new]; }
    [held_objects addObject:@[object]];
    [held_serials addObject:@(after)];
    os_unfair_lock_unlock(&held_lock);
    atomic_store(&retired_any, 1);
}
// A scratch buffer grows: said each time (they grow a few times a run), with the command buffer being encoded, to set
// beside a "command buffer N failed" line.
static void say_scratch_grown(const char *which, id<MTLBuffer> was, u64 want)
{
    fprintf(stderr, "victory_metal: %s scratch buffer grows from %llu to %llu KiB at %.1f s, present %llu, while command buffer %llu is encoded; "
            "the one before is held until the GPU is past it\n", which, (u64)was.length >> 10, want >> 10, tl_now(),
            (u64)atomic_load(&present_no), atomic_load_explicit(&last_serial, memory_order_acquire) + 1);
}
static NTSTATUS release_handle(void *p)
{
    struct release_args *a = p;
    remap_drop(a->handle);
    conc_drop(a->handle);
    if (hold_release()) {
        @autoreleasepool {
            // Heap-backed resources (textures of the texture and render target heaps, mostly) are held as well: a
            // texture let go while a command buffer in flight still samples it through a heap slot it read before
            // the slot changed is a GPU address fault too (the faults of 9 December were in passes of skinned and
            // textured shadow and G-buffer draws). Their heap space is reused that much later, so the texture heaps
            // may grow (an earlier trial saw about 160 to 590 heaps in 6 minutes, before held objects were freed off
            // the submit path): VICTORY_METAL_HOLD_HEAP=0 lets them go at once as before, to compare the "tex heaps"
            // count of the memory lines.
            static int hold_heap = -1;
            if (hold_heap < 0) { const char *v = getenv("VICTORY_METAL_HOLD_HEAP"); hold_heap = !(v && strcmp(v, "0") == 0); }
            if (!hold_heap) {
                id peek = (__bridge id)(void *)(uintptr_t)a->handle;
                if ([peek conformsToProtocol:@protocol(MTLResource)] && [(id<MTLResource>)peek heap] != nil) {
                    peek = nil;
                    return release_now((void *)(uintptr_t)a->handle);
                }
                peek = nil;
            }
            id object = (__bridge_transfer id)(void *)(uintptr_t)a->handle;
            os_unfair_lock_lock(&held_lock);
            // Sample under the append lock to preserve serial order.
            u64 after = atomic_load_explicit(&last_serial, memory_order_acquire) + 1;
            if (!held_objects) { held_objects = [NSMutableArray new]; held_serials = [NSMutableArray new]; }
            [held_objects addObject:object];
            [held_serials addObject:@(after)];
            os_unfair_lock_unlock(&held_lock);
        }
        return 0;
    }
    return release_now((void *)(uintptr_t)a->handle);
}
static NTSTATUS release_now(void *raw)
{
    @autoreleasepool {
        id object = (__bridge_transfer id)raw;
        // Heap-backed resources stay resident via their owning MTLHeap and are
        // never added to or removed from the residency set individually.
        int from_heap = [object conformsToProtocol:@protocol(MTLResource)] && [(id<MTLResource>)object heap] != nil;
        // Only make_buffer makes buffers in a heap (the buffer heap pool): one let go, for the "section buffers" line.
        if (from_heap && [object conformsToProtocol:@protocol(MTLBuffer)]) {
            atomic_fetch_add(&sb_gone_n, 1);
            atomic_fetch_add(&sb_gone_b, ((id<MTLBuffer>)object).length);
        }
        if (!from_heap && [object conformsToProtocol:@protocol(MTLAllocation)]) {
            os_unfair_lock_lock(&residency_lock);
            if (res_batch()) {
                if (!res_pending_remove) res_pending_remove = [NSMutableArray new];
                [res_pending_remove addObject:object];
            } else {
                [residency removeAllocation:object];
                residency_dirty = 1;
            }
            os_unfair_lock_unlock(&residency_lock);
        }
        if (!from_heap) {
            if ([object conformsToProtocol:@protocol(MTLBuffer)]) {
                u64 n = ((id<MTLBuffer>)object).length;
                atomic_fetch_sub([((id<MTLBuffer>)object).label isEqualToString:@"w"] ? &mem_wrap : &mem_buf, (long long)n);
            } else if ([object conformsToProtocol:@protocol(MTLTexture)] && ((id<MTLTexture>)object).parentTexture == nil && ((id<MTLTexture>)object).buffer == nil) {
                atomic_fetch_sub(&mem_tex, (long long)((id<MTLTexture>)object).allocatedSize);
            }
        }
        object = nil;
        if (from_heap) {
            static _Atomic u64 heap_releases = 0;
            static _Atomic u64 last_prune_ns = 0;
            u64 now = now_ns(), last = atomic_load(&last_prune_ns);
            if ((atomic_fetch_add(&heap_releases, 1) & 255) == 255 || now - last > 1000000000ull) {
                atomic_store(&last_prune_ns, now);
                prune_empty_tex_heaps();
            }
        }
    }
    return 0;
}

// The converter's C API (Apple's Metal shader converter), loaded at run time
// from VICTORY_MSC_LIB. The shader's DXIL container carries its root
// signature, which the converter honours.
typedef struct IRCompiler IRCompiler;
typedef struct IRObject IRObject;
typedef struct IRError IRError;
typedef struct IRMetalLibBinary IRMetalLibBinary;
typedef struct IRShaderReflection IRShaderReflection;
static struct {
    IRCompiler *(*CompilerCreate)(void);
    void (*CompilerDestroy)(IRCompiler *);
    IRObject *(*ObjectCreateFromDXIL)(const uint8_t *, size_t, int);
    IRObject *(*CompileAndLink)(IRCompiler *, const char *, const IRObject *, IRError **);
    int (*ObjectStage)(const IRObject *);
    IRMetalLibBinary *(*LibCreate)(void);
    bool (*ObjectLib)(const IRObject *, int, IRMetalLibBinary *);
    size_t (*LibSize)(const IRMetalLibBinary *);
    size_t (*LibBytes)(const IRMetalLibBinary *, uint8_t *);
    void (*LibDestroy)(IRMetalLibBinary *);
    uint32_t (*ErrorCode)(const IRError *);
    void (*ErrorDestroy)(IRError *);
    IRShaderReflection *(*ReflCreate)(void);
    bool (*ObjectRefl)(const IRObject *, int, IRShaderReflection *);
    const char *(*ReflEntry)(const IRShaderReflection *);
    const char *(*ReflJSON)(const IRShaderReflection *);
    void (*ReflReleaseString)(const char *);
    void (*ReflDestroy)(IRShaderReflection *);
    void (*ObjectDestroy)(IRObject *);
    // Geometry emulation; may be missing (then kind 3 pipelines are refused).
    void (*EnableEmulation)(IRCompiler *, bool);
    void (*HasGeometryShader)(IRCompiler *, bool);
    void (*InputTopology)(IRCompiler *, int);
    // Dual-source blending (IRDualSourceBlendingConfiguration); may be missing.
    void (*DualSource)(IRCompiler *, int);
    // The settings D3DMetal makes (`configure`); each may be missing.
    void (*CompatibilityFlags)(IRCompiler *, uint64_t);
    void (*MinimumFamily)(IRCompiler *, int);
    void (*Yield)(IRCompiler *, bool, int, uint16_t, uint16_t);
    void (*GloballyCoherent)(IRCompiler *, bool);
    void (*FP64Emulation)(IRCompiler *, bool);
    void (*FloatToUnorm)(IRCompiler *, bool);
    void (*PayloadReadWA)(IRCompiler *, bool);
    void (*ShaderDetection)(IRCompiler *, bool);
} ir;
static pthread_mutex_t converter_lock = PTHREAD_MUTEX_INITIALIZER;

static int load_converter(char *err, size_t errlen)
{
    pthread_mutex_lock(&converter_lock);
    int ok = ir.CompilerCreate != NULL;
    if (!ok) {
        const char *path = getenv("VICTORY_MSC_LIB");
        void *h = path ? dlopen(path, RTLD_NOW | RTLD_LOCAL) : NULL;
        ok = h != NULL;
        if (!h) snprintf(err, errlen, "dlopen %s: %s", path ? path : "(VICTORY_MSC_LIB unset)", dlerror());
#define SYM(field, name) if (ok && !(*(void **)&ir.field = dlsym(h, name))) { snprintf(err, errlen, "missing %s", name); ok = 0; }
        SYM(CompilerDestroy, "IRCompilerDestroy")
        SYM(ObjectCreateFromDXIL, "IRObjectCreateFromDXIL") SYM(CompileAndLink, "IRCompilerAllocCompileAndLink")
        SYM(ObjectStage, "IRObjectGetMetalIRShaderStage") SYM(LibCreate, "IRMetalLibBinaryCreate")
        SYM(ObjectLib, "IRObjectGetMetalLibBinary") SYM(LibSize, "IRMetalLibGetBytecodeSize")
        SYM(LibBytes, "IRMetalLibGetBytecode") SYM(LibDestroy, "IRMetalLibBinaryDestroy")
        SYM(ErrorCode, "IRErrorGetCode") SYM(ErrorDestroy, "IRErrorDestroy")
        SYM(ReflCreate, "IRShaderReflectionCreate") SYM(ObjectRefl, "IRObjectGetReflection")
        SYM(ReflEntry, "IRShaderReflectionGetEntryPointFunctionName") SYM(ReflDestroy, "IRShaderReflectionDestroy")
        SYM(ReflJSON, "IRShaderReflectionCopyJSONString") SYM(ReflReleaseString, "IRShaderReflectionReleaseString")
        SYM(ObjectDestroy, "IRObjectDestroy")
        if (ok) {
            *(void **)&ir.EnableEmulation = dlsym(h, "IRCompilerEnableGeometryAndTessellationEmulation");
            *(void **)&ir.HasGeometryShader = dlsym(h, "IRCompilerSetHasGeometryShader");
            *(void **)&ir.InputTopology = dlsym(h, "IRCompilerSetInputTopology");
            *(void **)&ir.DualSource = dlsym(h, "IRCompilerSetDualSourceBlendingConfiguration");
            *(void **)&ir.CompatibilityFlags = dlsym(h, "IRCompilerSetCompatibilityFlags");
            *(void **)&ir.MinimumFamily = dlsym(h, "IRCompilerSetMinimumGPUFamily");
            // C++ entries of the converter D3DMetal ships, by their mangled names.
            *(void **)&ir.Yield = dlsym(h, "_Z21IRCompilerEnableYieldP10IRCompilerb17DXIL2AIRYieldModett");
            *(void **)&ir.GloballyCoherent = dlsym(h, "_Z33IRCompilerSupportGloballyCoherentP10IRCompilerb");
            *(void **)&ir.FP64Emulation = dlsym(h, "_Z29IRCompilerEnableFP64EmulationP10IRCompilerb");
            *(void **)&ir.FloatToUnorm = dlsym(h, "_Z27IRCompilerPatchFloatToUnormP10IRCompilerb");
            *(void **)&ir.PayloadReadWA = dlsym(h, "_Z32IRCompilerEnableGOSPayloadReadWAP10IRCompilerb");
            *(void **)&ir.ShaderDetection = dlsym(h, "_Z31IRCompilerEnableShaderDetectionP10IRCompilerb");
        }
        // Last: the other calls test this one to know the table is whole.
        SYM(CompilerCreate, "IRCompilerCreate")
#undef SYM
    }
    pthread_mutex_unlock(&converter_lock);
    return ok;
}

// Part `name` of a DXBC container (its data and size), or NULL where the container cannot be read or has none.
static const uint8_t *dxil_part(u64 dxil, u64 len, const char name[4], uint32_t *size)
{
    if (!dxil || len < 36) return NULL;
    const uint8_t *b = (const uint8_t *)(uintptr_t)dxil;
    if (memcmp(b, "DXBC", 4) != 0) return NULL;
    uint32_t parts = 0;
    memcpy(&parts, b + 28, 4);
    if (parts > 64 || (u64)32 + (u64)parts * 4 > len) return NULL;
    for (uint32_t i = 0; i < parts; i++) {
        uint32_t off = 0, n = 0;
        memcpy(&off, b + 32 + i * 4, 4);
        if ((u64)off + 8 > len) continue;
        memcpy(&n, b + off + 4, 4);
        if ((u64)off + 8 + n > len) continue;
        if (memcmp(b + off, name, 4) == 0) { *size = n; return b + off + 8; }
    }
    return NULL;
}

// The program kind in a DXIL container's program header (the version word's high half): 0 pixel, 1 vertex,
// 2 geometry, 5 compute, 13 mesh, 14 amplification; -1 where it cannot be read.
static int dxil_kind(u64 dxil, u64 len)
{
    uint32_t n = 0, version = 0;
    const uint8_t *p = dxil_part(dxil, len, "DXIL", &n);
    if (!p || n < 4) return -1;
    memcpy(&version, p, 4);
    return (int)(version >> 16);
}

// Whether a DXIL container's feature flags (`SFI0`, bit 0) name doubles; also where they cannot be read, so
// that such a program keeps the converter's FP64 emulation.
static int dxil_has_fp64(u64 dxil, u64 len)
{
    uint32_t n = 0;
    uint64_t features = 0;
    const uint8_t *p = dxil_part(dxil, len, "SFI0", &n);
    if (!p || n < 8) return 1;
    memcpy(&features, p, 8);
    return (features & 1) != 0;
}

// VICTORY_MSC_COMPUTE_UNORM=1 (off by default; B4 of the 17 December bundle), with VICTORY_MSC_STAGE_FLAGS=1: the
// float-to-unorm patch for compute programs too, so that what they write to a UNORM texture is D3D12's (a NaN 0, past 1
// the largest). From macbox-gdk #171 (1cbc567, GPL-3.0). Without the stage flags every program has it.
static int msc_compute_unorm(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_MSC_COMPUTE_UNORM");
        on = v && strcmp(v, "1") == 0;
        if (on) fprintf(stderr, "victory_metal: VICTORY_MSC_COMPUTE_UNORM=1: compute programs keep the float-to-unorm patch\n");
    }
    return on;
}

// Configure the shader converter with bounds checks, loop yield on Apple 9/10,
// globally coherent views, FP64 emulation, and family workarounds for the
// highest GPU family supported by the device (up to Apple 10). `plain`: the
// program is converted by itself (not a half of the geometry emulation).
// `nobounds`: without the bounds checks, whatever the mask says (VICTORY_METAL_NOBOUNDS).
static void configure(IRCompiler *compiler, u64 dxil, u64 len, int plain, int nobounds)
{
    int family = gpu_family;
    int yield = (family == 1009 || family == 1010);
    // Bounds check 1, positions inf to NaN 2, minimum LOD clamp 4, LOD bias 8
    // (below Apple 10), position invariance 16, sample NaN to zero 32 (below
    // Apple 10), D3DMetal's 0x80 and 0x100 (below Apple 10), and 0x600.
    uint64_t flags = msc_compat_flags();
    int fp64 = 1, unorm = 1, payload = 1;
    // VICTORY_MSC_STAGE_FLAGS=1: by the program's stage (see `msc_stage_flags`).
    if (msc_stage_flags()) {
        const int kind = plain ? dxil_kind(dxil, len) : -1;
        if (kind == 5) { flags &= ~(uint64_t)(2 | 8 | 16); unorm = msc_compute_unorm(); payload = 0; }
        else if (kind == 1) { flags &= ~(uint64_t)8; unorm = 0; payload = 0; }
        else if (kind == 0) { flags &= ~(uint64_t)(2 | 16); payload = 0; }
        fp64 = dxil_has_fp64(dxil, len);
        static _Atomic int told;
        if (!atomic_exchange(&told, 1))
            fprintf(stderr, "victory_metal: VICTORY_MSC_STAGE_FLAGS=1: the converter is set up by stage (compute and vertex "
                    "programs without the float-to-unorm patch and the payload read workaround, pixel programs without the "
                    "latter, FP64 emulation only for programs with doubles; first program: kind %d, flags 0x%llx, fp64 %d)\n",
                    kind, (unsigned long long)flags, fp64);
    }
    if (nobounds) flags &= ~(uint64_t)1;
    if (ir.CompatibilityFlags) ir.CompatibilityFlags(compiler, flags);
    if (ir.MinimumFamily) ir.MinimumFamily(compiler, family);
    if (ir.Yield) ir.Yield(compiler, yield, yield ? 3 : 0, yield ? 128 : 0, yield ? 2048 : 0);
    if (ir.GloballyCoherent) ir.GloballyCoherent(compiler, msc_coherent());
    if (ir.FP64Emulation) ir.FP64Emulation(compiler, fp64);
    if (ir.FloatToUnorm) ir.FloatToUnorm(compiler, unorm);
    if (ir.PayloadReadWA) ir.PayloadReadWA(compiler, payload);
    if (ir.ShaderDetection) ir.ShaderDetection(compiler, family >= 1008);
}

// How convert() takes a program: by itself, or as one of the converter's
// geometry emulation: a vertex program feeding a geometry program (its
// object function) or the geometry program (a mesh function).
enum { PLAIN = 0, EMULATED_VERTEX = 1, EMULATED_GEOMETRY = 2 };

// The attribute index the converter gave vertex input `name` (its
// "vertex_inputs" entry's "index"), or -1 if the program reads no such input.
static long vertex_input_index(NSString *json, const char *name)
{
    const char *text = json.UTF8String;
    const char *start = text ? strstr(text, "\"vertex_inputs\":[") : NULL;
    if (!start) return -1;
    const char *end = strchr(start, ']');
    char key[64];
    snprintf(key, sizeof(key), "\"name\":\"%s\"", name);
    const char *at = strstr(start, key);
    if (!at || (end && at > end)) return -1;
    const char *object = at;
    while (object > start && *object != '{') object--;
    const char *index = strstr(object, "\"index\":");
    return index && index < at ? strtol(index + 8, NULL, 10) : -1;
}

// "name":number in a reflection's text, else `otherwise`.
static long number(NSString *json, const char *name, long otherwise)
{
    const char *text = json.UTF8String;
    char key[96];
    snprintf(key, sizeof(key), "\"%s\":", name);
    const char *at = text ? strstr(text, key) : NULL;
    long value;
    return at && sscanf(at + strlen(key), "%ld", &value) == 1 ? value : otherwise;
}

static NSString *ir_cache_key(u64 dxil, u64 len, int mode, int dual, int nobounds)
{
    CC_SHA256_CTX ctx;
    CC_SHA256_Init(&ctx);
    uint32_t hdr[3] = {(uint32_t)mode, (uint32_t)dual, (uint32_t)gpu_family};
    CC_SHA256_Update(&ctx, hdr, sizeof(hdr));
    // VICTORY_METAL_MSC_COHERENT=0 converts differently: its keys differ too. The default adds nothing, so
    // the keys (and files) made before the switch stay the ones read.
    if (!msc_coherent()) {
        static const char probe[] = "msc coherent 0";
        CC_SHA256_Update(&ctx, probe, (CC_LONG)(sizeof probe - 1));
    }
    // VICTORY_METAL_MSC_FLAGS: the mask in the key too; without them, nothing is added.
    if (msc_flags_custom()) {
        static const char probe[] = "msc flags ";
        uint64_t mask = msc_compat_flags();
        CC_SHA256_Update(&ctx, probe, (CC_LONG)(sizeof probe - 1));
        CC_SHA256_Update(&ctx, &mask, (CC_LONG)sizeof mask);
    }
    // VICTORY_MSC_STAGE_FLAGS=1 converts by stage: its keys differ too; without it, nothing is added.
    if (msc_stage_flags()) {
        static const char probe[] = "msc stage flags 1";
        CC_SHA256_Update(&ctx, probe, (CC_LONG)(sizeof probe - 1));
        // And VICTORY_MSC_COMPUTE_UNORM=1, the compute programs alone.
        if (msc_compute_unorm() && mode == PLAIN && dxil_kind(dxil, len) == 5) {
            static const char unorm[] = "msc compute unorm 1";
            CC_SHA256_Update(&ctx, unorm, (CC_LONG)(sizeof unorm - 1));
        }
    }
    // VICTORY_METAL_NOBOUNDS: the same container converted without bounds checks is another program.
    if (nobounds) {
        static const char probe[] = "msc nobounds 1";
        CC_SHA256_Update(&ctx, probe, (CC_LONG)(sizeof probe - 1));
    }
    CC_SHA256_Update(&ctx, (const void *)(uintptr_t)dxil, (CC_LONG)len);
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256_Final(digest, &ctx);
    char hex[CC_SHA256_DIGEST_LENGTH * 2 + 1];
    static const char d[] = "0123456789abcdef";
    for (int i = 0; i < CC_SHA256_DIGEST_LENGTH; i++) {
        hex[i * 2] = d[digest[i] >> 4];
        hex[i * 2 + 1] = d[digest[i] & 15];
    }
    hex[CC_SHA256_DIGEST_LENGTH * 2] = 0;
    return [NSString stringWithUTF8String:hex];
}

static void on_big_stack(void (^body)(void));

// Converts one DXIL container (carrying its root signature) to a Metal
// function; with `json`, the converter's reflection as text. The emulated
// programs are specialized with the vertex program's output size,
// `*vertex_output` (the vertex program sets it). A pixel program for
// dual-source blending (`dual`) writes its second target as the first
// target's second source. `nobounds`: without bounds checks (VICTORY_METAL_NOBOUNDS). Uses an in-memory and on-disk IR cache; only
// cache misses invoke `libmetalirconverter` (on a big stack).
static id<MTLFunction> convert_as(u64 dxil, u64 len, int mode, long *vertex_output, int dual, int nobounds, char *err, size_t errlen, NSString **json)
{
    static const uint32_t IR_MAGIC = 0x564D4952u; // "VMIR"
    NSString *key = ir_cache_key(dxil, len, mode, dual, nobounds);
    id<MTLLibrary> library = nil;
    NSString *entry = nil, *reflected = nil;

    // 1. In-memory IR cache lookup.
    os_unfair_lock_lock(&ir_cache_lock);
    NSArray *cached = ir_cache[key];
    os_unfair_lock_unlock(&ir_cache_lock);
    if (cached) {
        library = cached[0];
        entry = cached[1];
        NSString *r = cached[2];
        reflected = r.length ? r : nil;
    }

    // 2. On-disk IR cache lookup.
    NSString *file_path = (!library && ir_cache_dir) ? [ir_cache_dir stringByAppendingPathComponent:[key stringByAppendingString:@".ir"]] : nil;
    if (!library && file_path) {
        NSData *blob = [NSData dataWithContentsOfFile:file_path];
        if (blob.length >= 16) {
            const uint8_t *p = (const uint8_t *)blob.bytes;
            uint32_t h[4];
            memcpy(h, p, 16);
            if (h[0] == IR_MAGIC && (size_t)16 + h[1] + h[2] + h[3] == blob.length && h[1] > 0 && h[3] > 0) {
                NSString *e_str = [[NSString alloc] initWithBytes:p + 16 length:h[1] encoding:NSUTF8StringEncoding];
                NSString *j_str = h[2] ? [[NSString alloc] initWithBytes:p + 16 + h[1] length:h[2] encoding:NSUTF8StringEncoding] : nil;
                dispatch_data_t data = dispatch_data_create(p + 16 + h[1] + h[2], h[3], NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
                NSError *lib_err = nil;
                id<MTLLibrary> lib = [device newLibraryWithData:data error:&lib_err];
                if (lib && e_str.length && (!h[2] || j_str)) {
                    library = lib;
                    entry = e_str;
                    reflected = j_str;
                    os_unfair_lock_lock(&ir_cache_lock);
                    ir_cache[key] = @[library, entry, reflected ?: @""];
                    os_unfair_lock_unlock(&ir_cache_lock);
                }
            }
        }
    }

    // 3. Cache miss: run Apple's DXIL-to-Metal-IR converter.
    if (!library) {
        if (!load_converter(err, errlen)) return nil;
        IRCompiler *compiler = ir.CompilerCreate();
        configure(compiler, dxil, len, mode == PLAIN, nobounds);
        if (dual) {
            if (!ir.DualSource) {
                snprintf(err, errlen, "this converter has no dual-source blending");
                ir.CompilerDestroy(compiler);
                return nil;
            }
            // IRDualSourceBlendingConfigurationForceEnabled.
            ir.DualSource(compiler, 1);
        }
        if (mode != PLAIN) {
            if (!ir.EnableEmulation || !ir.HasGeometryShader || !ir.InputTopology) {
                snprintf(err, errlen, "this converter has no geometry emulation");
                ir.CompilerDestroy(compiler);
                return nil;
            }
            ir.EnableEmulation(compiler, true);
            if (mode == EMULATED_VERTEX) {
                ir.HasGeometryShader(compiler, true);
                // Triangles: the only input the recorder feeds a geometry program.
                ir.InputTopology(compiler, 3);
            }
        }
        IRObject *in = ir.ObjectCreateFromDXIL((const uint8_t *)(uintptr_t)dxil, len, 0);
        __block IRError *e = NULL;
        __block IRObject *out = NULL;
        if (in) {
            on_big_stack(^{
                out = ir.CompileAndLink(compiler, NULL, in, &e);
            });
        }
        if (!out) {
            snprintf(err, errlen, "the converter refused it (error %u)", e ? ir.ErrorCode(e) : 0);
            if (e) ir.ErrorDestroy(e);
            if (in) ir.ObjectDestroy(in);
            ir.CompilerDestroy(compiler);
            return nil;
        }
        int stage = ir.ObjectStage(out);
        IRMetalLibBinary *lib = ir.LibCreate();
        NSMutableData *bytes = nil;
        if (ir.ObjectLib(out, stage, lib)) {
            bytes = [NSMutableData dataWithLength:ir.LibSize(lib)];
            ir.LibBytes(lib, bytes.mutableBytes);
        }
        entry = @"main";
        IRShaderReflection *r = ir.ReflCreate();
        if (ir.ObjectRefl(out, stage, r)) {
            if (ir.ReflEntry(r)) entry = [NSString stringWithUTF8String:ir.ReflEntry(r)];
            // Always capture reflection JSON so cache hits serve any caller needing it.
            const char *text = ir.ReflJSON(r);
            if (text) {
                reflected = [NSString stringWithUTF8String:text];
                ir.ReflReleaseString(text);
            }
        }
        ir.ReflDestroy(r);
        ir.LibDestroy(lib);
        ir.ObjectDestroy(out);
        ir.ObjectDestroy(in);
        ir.CompilerDestroy(compiler);
        if (!bytes) {
            snprintf(err, errlen, "no metallib for stage %d", stage);
            return nil;
        }
        NSError *lib_err = nil;
        dispatch_data_t data = dispatch_data_create(bytes.bytes, bytes.length, NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
        library = [device newLibraryWithData:data error:&lib_err];
        if (!library) {
            snprintf(err, errlen, "newLibraryWithData: %s", lib_err.localizedDescription.UTF8String ?: "?");
            return nil;
        }
        os_unfair_lock_lock(&ir_cache_lock);
        ir_cache[key] = @[library, entry, reflected ?: @""];
        os_unfair_lock_unlock(&ir_cache_lock);
        if (file_path) {
            NSData *e_data = [entry dataUsingEncoding:NSUTF8StringEncoding];
            NSData *j_data = reflected ? [reflected dataUsingEncoding:NSUTF8StringEncoding] : [NSData data];
            uint32_t h[4] = {IR_MAGIC, (uint32_t)e_data.length, (uint32_t)j_data.length, (uint32_t)bytes.length};
            NSMutableData *out_blob = [NSMutableData dataWithCapacity:16 + e_data.length + j_data.length + bytes.length];
            [out_blob appendBytes:h length:16];
            [out_blob appendData:e_data];
            [out_blob appendData:j_data];
            [out_blob appendData:bytes];
            NSString *tmp = [NSString stringWithFormat:@"%@.tmp.%d.%llu", file_path, (int)getpid(), (u64)(uintptr_t)pthread_self()];
            if (![out_blob writeToFile:tmp atomically:NO] || rename(tmp.UTF8String, file_path.UTF8String) != 0) {
                unlink(tmp.UTF8String);
            }
        }
    }

    if (json) *json = reflected;
    NSError *error = nil;
    if (mode == PLAIN) {
        id<MTLFunction> function = [library newFunctionWithName:entry];
        if (!function) snprintf(err, errlen, "no function: %s", error.localizedDescription.UTF8String ?: "");
        return function;
    }
    if (mode == EMULATED_VERTEX) {
        *vertex_output = number(reflected, "vertex_output_size_in_bytes", 0);
        entry = [entry stringByAppendingString:@".dxil_irconverter_object_shader"];
    }
    MTLFunctionConstantValues *constants = [MTLFunctionConstantValues new];
    bool tessellation = false;
    int size = (int)*vertex_output;
    [constants setConstantValue:&tessellation type:MTLDataTypeBool withName:@"tessellationEnabled"];
    [constants setConstantValue:&size type:MTLDataTypeInt withName:@"vertex_shader_output_size_fc"];
    id<MTLFunction> function = [library newFunctionWithName:entry constantValues:constants error:&error];
    if (!function) snprintf(err, errlen, "no %s: %s", entry.UTF8String, error.localizedDescription.UTF8String ?: "");
    return function;
}

static id<MTLFunction> convert(u64 dxil, u64 len, int nobounds, char *err, size_t errlen, NSString **json)
{
    return convert_as(dxil, len, PLAIN, NULL, 0, nobounds, err, errlen, json);
}

// "name":[x,y,z] in a reflection's text, into `out`.
static void three(NSString *json, const char *name, u64 *out)
{
    const char *text = json.UTF8String;
    char key[64];
    snprintf(key, sizeof(key), "\"%s\":[", name);
    const char *at = text ? strstr(text, key) : NULL;
    unsigned x = 0, y = 0, z = 0;
    if (at && sscanf(at + strlen(key), "%u,%u,%u", &x, &y, &z) == 3) {
        out[0] = x;
        out[1] = y;
        out[2] = z;
    }
}

// Runs `body` on a thread with a 16 MiB stack (the converter recurses
// deeply; the unix-call stack is 1 MiB).
static void *run_block(void *p)
{
    void (^body)(void) = (__bridge void (^)(void))p;
    body();
    return NULL;
}
static void on_big_stack(void (^body)(void))
{
    pthread_attr_t attr;
    pthread_t thread;
    pthread_attr_init(&attr);
    pthread_attr_setstacksize(&attr, 16 << 20);
    if (pthread_create(&thread, &attr, run_block, (__bridge void *)body) == 0) pthread_join(thread, NULL);
}

// 6: a compute pipeline from a DXIL container that carries its root
// signature; `threads` is its thread-group size.
struct pipeline_args { u64 kind, dxil, len, ok, handle, threads_x, threads_y, threads_z, convert_us, build_us; char err[256]; };
static int use_binary_archive(void);
// A render or mesh pipeline with no fragment stage (depth only) is neither looked up in the archive nor added:
// added, it fails the archive's next save ("expecting 'fragment' stage in pipeline no. ...", 15 December).
static int arc_with(id<MTLFunction> fragment)
{
    if (!use_binary_archive()) return 0;
    if (!fragment) atomic_fetch_add(&arc_n[6], 1);
    return fragment != nil;
}
static int use_binary_archive(void)
{
    static int on = -1;
    if (on < 0) on = !getenv("MTL_SHADER_VALIDATION");
    return on && binary_archive != nil;
}

// VICTORY_METAL_CONCURRENT_PIPES=<fnv,fnv,...> (the FNV-1a hashes `VICTORY_METAL_GPU_TIMES=1` logs for each
// compute pipeline): runs of dispatches of these pipelines go to a concurrent encoder instead of the serial one
// (their dispatches may overlap; the title's own barriers still apply, and the encoders stay ordered by fences).
// Only for pipelines whose dispatches write independent cells; off by default.
// A released handle's address is reused by later objects, so release drops it from the list.
static u64 conc_handles[64];
static int conc_n;
static os_unfair_lock conc_lock = OS_UNFAIR_LOCK_INIT;
static int conc_pipe(u64 handle)
{
    int found = 0;
    os_unfair_lock_lock(&conc_lock);
    for (int i = 0; i < conc_n; i++) if (conc_handles[i] == handle) found = 1;
    os_unfair_lock_unlock(&conc_lock);
    return found;
}
// VICTORY_METAL_SPLIT_FNV=<fnv,fnv,...> with VICTORY_METAL_GPU_TIMES=1: a compute encoder whose first dispatch
// runs one of these pipelines is ended after it, and so is every compute encoder after it up to the next render
// pass or blit encoder (a chain, at most SW_MAX encoders): each dispatch gets timestamps of its own, where the
// timing sums an encoder by its first pipeline, and the chain's encoders are summed by place every 5 s. Each
// extra encoder waits on the fence, so the chain runs a little slower; a probe, off by default. Under conc_lock.
#define SW_MAX 512
static u64 split_handles[64];
static int split_n;
static int split_pipe(u64 handle)
{
    int found = 0;
    os_unfair_lock_lock(&conc_lock);
    for (int i = 0; i < split_n; i++) if (split_handles[i] == handle) found = 1;
    os_unfair_lock_unlock(&conc_lock);
    return found;
}
// VICTORY_METAL_CULL_CUT=1. The translated meshlet visibility shader
// (4fb416369fc50b6e) has this exact FNV in the R6 release. A different
// translation stays on the normal path until checked. No per-dispatch
// hash or pipeline-table lookup. This pipeline is shared by all lists.
static _Atomic(u64) cull_pipe;
static _Atomic(u64) cull_cuts;
static _Atomic(u64) direct_culls;
static void nb_drop(u64 handle);
// VICTORY_METAL_SKIP_DISPATCH=<hashes> (none by default; C1 of series 3): the compute pipelines of the title's programs
// it names (victory-gpu tells each when it is made: `make_pipeline`, kind 0x600), whose dispatches, direct and from a
// buffer, are not encoded, nor the clamp of their groups: the ray chain's, whose light we make ourselves. The barriers
// around them stay. With VICTORY_METAL_AB=skip, in every other AB_FRAMES presents.
//
// Whether a pipeline is one of them is asked at every dispatch, four times at one from a buffer: some 4,500 times a
// frame on the submitting thread, and each took the lock and walked the whole list (61 pipelines in the README's
// set), all of it for a pipeline not listed. The list is kept as it was, under its lock, for who is in and how many
// (skip_add, skip_drop, at a pipeline's making and release); beside it a table by the handle's hash that skip_has
// reads without the lock: a slot holds 0 (never used), 1 (a handle that went) or a handle, and a lookup walks from
// the handle's slot to the first 0. A slot changes by one atomic store under the lock, so a reader sees a handle
// either in or out, as it did when it took the lock just before or just after the change.
#define SKIP_MAX 1024
#define SKIP_SLOTS 4096 // a power of two, four times the list
#define SKIP_GONE 1ull
static u64 skip_handles[SKIP_MAX];
static _Atomic u64 skip_table[SKIP_SLOTS];
static int skip_used; // slots of the table not 0 (under the lock)
static _Atomic int skip_n;
static _Atomic u64 skip_done; // dispatches left out, since the mesh pull line before
static os_unfair_lock skip_lock = OS_UNFAIR_LOCK_INIT;
static unsigned skip_slot(u64 handle) { return (unsigned)(((handle >> 4) * 0x9E3779B97F4A7C15ull) >> 52) & (SKIP_SLOTS - 1); }
// The slot of the table that holds `handle`, or -1; `*free_at`: the first slot on its way a handle may take (one
// that went, else the 0 the walk ended at), or -1. Under the lock.
static int skip_find(u64 handle, int *free_at)
{
    int gone = -1;
    for (unsigned i = skip_slot(handle), k = 0; k < SKIP_SLOTS; i = (i + 1) & (SKIP_SLOTS - 1), k++) {
        const u64 at = atomic_load_explicit(&skip_table[i], memory_order_relaxed);
        if (at == handle) { if (free_at) *free_at = gone; return (int)i; }
        if (at == SKIP_GONE && gone < 0) gone = (int)i;
        if (at == 0) { if (free_at) *free_at = gone >= 0 ? gone : (int)i; return -1; }
    }
    if (free_at) *free_at = gone;
    return -1;
}
// Whether the list holds `handle`, as skip_has found it until 20 December: the lock, and the whole list walked. For
// a handle the table cannot hold (0, 1), and for the test that the table says the same.
static int skip_listed(u64 handle)
{
    int found = 0;
    os_unfair_lock_lock(&skip_lock);
    const int n = atomic_load(&skip_n);
    for (int i = 0; i < n && !found; i++) found = skip_handles[i] == handle;
    os_unfair_lock_unlock(&skip_lock);
    return found;
}
static void skip_add(u64 handle)
{
    os_unfair_lock_lock(&skip_lock);
    int n = atomic_load(&skip_n), table_full = 0;
    if (n < SKIP_MAX) {
        int free_at = -1;
        // (In the table once, however many times in the list. A new slot only while three quarters of them are
        // not used up, so that a walk always ends at a 0.)
        if (handle > SKIP_GONE && skip_find(handle, &free_at) < 0) {
            const int fresh = free_at >= 0 && atomic_load_explicit(&skip_table[free_at], memory_order_relaxed) == 0;
            if (free_at < 0 || (fresh && skip_used >= SKIP_SLOTS / 4 * 3)) { n = SKIP_MAX; table_full = 1; }
            else { skip_used += fresh; atomic_store_explicit(&skip_table[free_at], handle, memory_order_release); }
        }
        if (n < SKIP_MAX) { skip_handles[n] = handle; atomic_store(&skip_n, n + 1); }
    }
    os_unfair_lock_unlock(&skip_lock);
    if (n == 0) fprintf(stderr, "victory_metal: VICTORY_METAL_SKIP_DISPATCH: dispatches of the programs it names are left out\n");
    // (Two limits: the pipelines listed at once, and the table's slots ever taken, those of pipelines that went among them.)
    if (n == SKIP_MAX && !table_full) fprintf(stderr, "victory_metal: VICTORY_METAL_SKIP_DISPATCH: more than %d pipelines listed at once; the rest run\n", SKIP_MAX);
    if (table_full) fprintf(stderr, "victory_metal: VICTORY_METAL_SKIP_DISPATCH: %d slots of its table taken by pipelines listed since the start; the rest run\n", SKIP_SLOTS / 4 * 3);
}
static int skip_has(u64 handle)
{
    if (handle <= SKIP_GONE) return skip_listed(handle);
    for (unsigned i = skip_slot(handle), k = 0; k < SKIP_SLOTS; i = (i + 1) & (SKIP_SLOTS - 1), k++) {
        const u64 at = atomic_load_explicit(&skip_table[i], memory_order_acquire);
        if (at == handle) return 1;
        if (at == 0) return 0;
    }
    return 0;
}
static void skip_drop(u64 handle)
{
    if (!atomic_load(&skip_n)) return;
    os_unfair_lock_lock(&skip_lock);
    int n = atomic_load(&skip_n), still = 0;
    for (int i = 0; i < n; i++) if (skip_handles[i] == handle) { skip_handles[i] = skip_handles[--n]; break; }
    atomic_store(&skip_n, n);
    // (Out of the table when the list holds it no more: the list let one of two go, as it always did.)
    for (int i = 0; i < n && !still; i++) still = skip_handles[i] == handle;
    const int at = still || handle <= SKIP_GONE ? -1 : skip_find(handle, NULL);
    if (at >= 0) atomic_store_explicit(&skip_table[at], SKIP_GONE, memory_order_release);
    os_unfair_lock_unlock(&skip_lock);
}
// Tests: `op` 0 lists `handle`, 1 lets it go, 2 neither; then what the table (`fast`) and the list (`listed`) say of
// it, and how many the list holds.
struct skip_test_args { u64 op, handle, fast, listed, n; };
static NTSTATUS skip_test(void *p)
{
    struct skip_test_args *a = p;
    if (a->op == 0) skip_add(a->handle);
    if (a->op == 1) skip_drop(a->handle);
    a->fast = (u64)skip_has(a->handle);
    a->listed = (u64)skip_listed(a->handle);
    a->n = (u64)atomic_load(&skip_n);
    return 0;
}
static void conc_drop(u64 handle)
{
    nb_drop(handle);
    if (atomic_load_explicit(&cull_pipe, memory_order_relaxed) == handle) {
        u64 old = handle;
        atomic_compare_exchange_strong(&cull_pipe, &old, 0);
    }
    skip_drop(handle);
    if (!conc_n && !split_n) return;
    os_unfair_lock_lock(&conc_lock);
    for (int i = 0; i < conc_n; i++) if (conc_handles[i] == handle) { conc_handles[i] = conc_handles[--conc_n]; break; }
    for (int i = 0; i < split_n; i++) if (split_handles[i] == handle) { split_handles[i] = split_handles[--split_n]; break; }
    os_unfair_lock_unlock(&conc_lock);
}
// VICTORY_METAL_NOBOUNDS=<title hashes> (victory-gpu `mac_switches::nobounds_list`): each listed compute program's
// pipeline has a second one, of the same container converted without bounds checks, which a dispatch runs in its
// place: always, or with VICTORY_METAL_AB=bounds only in the command buffers begun in a B window (the half is read
// once a command buffer, and its encoders are timed under it). The container is the same, so everything that keeps
// programs by its hash must tell the two apart: the IR cache by its key; the binary archive by the converted
// function. The lists by FNV (VICTORY_METAL_CONCURRENT_PIPES, VICTORY_METAL_SPLIT_FNV, pf_note) hold handles, and only
// the first pipeline has one. Under nb_lock. `nb_chain`: the pipelines whose encoders the "ab bounds" line times.
// VICTORY_METAL_AB=rcp and =loops (with VICTORY_RCP_FAST=1 and VICTORY_LOOP_CONSTANTS): a compute program translated
// with the switch is another container; its pipeline is the second one of the same program's without it, in the
// same table (`ab`: NB_BOUNDS, NB_RCP, NB_LOOPS), and runs in its place in the command buffers begun in a B window.
#define NB_MAX 8192 // (a long drive makes 3,900 compute pipelines, VICTORY_METAL_AB=bounds_all a second of nearly each)
enum { NB_BOUNDS, NB_RCP, NB_LOOPS, NB_NOFENCE, NB_SLOTS, NB_ALL }; // (`Second` of victory-gpu `mac_switches`)
static struct { u64 plain, title; __strong id<MTLComputePipelineState> pipe; int used, ab; } nb[NB_MAX];
// By the first pipeline's handle, its place in `nb` plus one (open addressing; made again when one goes).
static uint16_t nb_at[4 * NB_MAX];
// The compute programs with no second pipeline, by why (victory-gpu `mac_switches::SecondMade`): the switch changes
// nothing in them, they could not be made, VICTORY_METAL_NOBOUNDS has them, the switch's list leaves them out.
static _Atomic u64 nb_none[4];
static _Atomic u64 nb_first; // first pipelines asked for without bounds checks (VICTORY_METAL_NOBOUNDS_ALL)
static uint32_t nb_hash(u64 handle) { return (uint32_t)((handle >> 4) * 0x9E3779B97F4A7C15ull >> 49); } // of 4 * NB_MAX
static void nb_enter(int i)
{
    uint32_t k = nb_hash(nb[i].plain);
    while (nb_at[k]) k = (k + 1) % (4 * NB_MAX);
    nb_at[k] = (uint16_t)(i + 1);
}
// Of the second pipelines of `handle` of a kind in `kinds` (bits by NB_*), the last kind's, or -1. (A program without
// bounds checks has two in a run whose halves differ by a translation: its own without them, and the other one's.)
static int nb_find(u64 handle, int kinds)
{
    int best = -1;
    for (uint32_t k = nb_hash(handle); nb_at[k]; k = (k + 1) % (4 * NB_MAX)) {
        const int i = nb_at[k] - 1;
        if (nb[i].plain == handle && (kinds >> nb[i].ab & 1) && (best < 0 || nb[i].ab > nb[best].ab)) best = i;
    }
    return best;
}
static _Atomic int nb_n;
static int nb_listed;
static u64 nb_chain[2][8];
static int nb_chain_n[2];
static NSMutableArray *nb_gone; // of released pipelines: kept, a command buffer in flight may still run one
static _Atomic u64 nb_runs;     // dispatches run without bounds checks, since the last line
static os_unfair_lock nb_lock = OS_UNFAIR_LOCK_INIT;
// The pipeline to run for `handle`: its second one if it has one of a kind in `kinds` (bits by NB_*).
static u64 nb_swap(u64 handle, int kinds)
{
    u64 to = handle;
    os_unfair_lock_lock(&nb_lock);
    const int i = nb_find(handle, kinds);
    if (i >= 0) { to = (u64)(uintptr_t)(__bridge void *)nb[i].pipe; nb[i].used = 1; }
    os_unfair_lock_unlock(&nb_lock);
    if (to != handle) atomic_fetch_add(&nb_runs, 1);
    return to;
}
static void nb_drop(u64 handle)
{
    if (!atomic_load(&nb_n) && !nb_chain_n[0] && !nb_chain_n[1]) return;
    os_unfair_lock_lock(&nb_lock);
    int n = atomic_load(&nb_n);
    const int had = n;
    for (int i = 0; i < n;) {
        if (nb[i].plain != handle) { i++; continue; }
        if (!nb_gone) nb_gone = [NSMutableArray new];
        [nb_gone addObject:nb[i].pipe];
        nb[i] = nb[n - 1];
        nb[--n].pipe = nil;
    }
    if (n != had) {
        atomic_store(&nb_n, n);
        memset(nb_at, 0, sizeof nb_at);
        for (int j = 0; j < n; j++) nb_enter(j);
    }
    for (int c = 0; c < 2; c++)
        for (int i = 0; i < nb_chain_n[c]; i++)
            if (nb_chain[c][i] == handle) { nb_chain[c][i] = nb_chain[c][--nb_chain_n[c]]; break; }
    os_unfair_lock_unlock(&nb_lock);
}
// The chain (0 or 1) compute encoders beginning with `handle` are timed as, or -1.
static int nb_chain_of(u64 handle)
{
    int chain = -1;
    os_unfair_lock_lock(&nb_lock);
    for (int c = 0; c < 2; c++)
        for (int i = 0; i < nb_chain_n[c]; i++) if (nb_chain[c][i] == handle) chain = c;
    os_unfair_lock_unlock(&nb_lock);
    return chain;
}
static void nb_chain_add(u64 handle, int chain)
{
    os_unfair_lock_lock(&nb_lock);
    if (nb_chain_n[chain] < 8) nb_chain[chain][nb_chain_n[chain]++] = handle;
    os_unfair_lock_unlock(&nb_lock);
}
// VICTORY_METAL_GPU_TIMES=1: each compute pipeline's FNV by handle, for the chain's lines (a handle made again
// takes its new hash).
#define PFN_MAX 16384
static u64 pf_h[PFN_MAX], pf_fnv[PFN_MAX];
static int pf_n;
static os_unfair_lock pf_lock = OS_UNFAIR_LOCK_INIT;
static void pf_note(u64 handle, u64 fnv)
{
    os_unfair_lock_lock(&pf_lock);
    int i = 0;
    while (i < pf_n && pf_h[i] != handle) i++;
    if (i < PFN_MAX) { pf_h[i] = handle; pf_fnv[i] = fnv; if (i == pf_n) pf_n++; }
    os_unfair_lock_unlock(&pf_lock);
}
static u64 pf_find(u64 handle)
{
    u64 fnv = 0;
    os_unfair_lock_lock(&pf_lock);
    for (int i = 0; i < pf_n; i++) if (pf_h[i] == handle) { fnv = pf_fnv[i]; break; }
    os_unfair_lock_unlock(&pf_lock);
    return fnv;
}

static NTSTATUS make_pipeline(void *p)
{
    struct pipeline_args *a = p;
    // About the pipeline at `handle`, made before: 0x200 and 0x300, its encoders are a chain the "ab bounds" line
    // times; 0x100, its second pipeline, of the same container, without bounds checks (`threads_x` the programs
    // VICTORY_METAL_NOBOUNDS lists, `threads_y` the title's hash of this one).
    if (a->kind == 0x200 || a->kind == 0x300) {
        nb_chain_add(a->handle, a->kind == 0x300);
        a->ok = 1;
        return 0;
    }
    if (a->kind == 0x600) { // its dispatches are left out (VICTORY_METAL_SKIP_DISPATCH)
        skip_add(a->handle);
        a->ok = 1;
        return 0;
    }
    if (a->kind == 0x500) { // a program has no second pipeline: why (`nb_none`)
        atomic_fetch_add(&nb_none[a->threads_x & 3], 1);
        a->ok = 1;
        return 0;
    }
    // 0x400: its second pipeline, of another container (`threads_x` NB_RCP and on, `threads_y` as above; `threads_z`:
    // it too without bounds checks, as the first one's that runs in the other half).
    const int nobounds = a->kind == 0x100, second = a->kind == 0x400, second_ab = second ? (int)a->threads_x : NB_BOUNDS;
    // (Kind 0 with 1 in `threads_x`: a first pipeline without them, VICTORY_METAL_NOBOUNDS_ALL.)
    const int unchecked = nobounds || (a->kind == 0 && a->threads_x == 1 && (msc_compat_flags() & 1)) || (second && a->threads_z && (msc_compat_flags() & 1));
    if (a->kind == 0 && unchecked) atomic_fetch_add(&nb_first, 1);
    const u64 plain = a->handle, title = a->threads_y;
    if (nobounds) nb_listed = (int)a->threads_x;
    // A mask without the checks (VICTORY_METAL_MSC_FLAGS=0x486) builds both alike, under two keys and at two
    // addresses: a comparison of the two would say 0. No program is swapped then.
    if ((nobounds || second_ab == NB_ALL) && !(msc_compat_flags() & 1)) {
        static _Atomic int told;
        if (!atomic_exchange(&told, 1))
            fprintf(stderr, "victory_metal: VICTORY_METAL_NOBOUNDS: NO PROGRAM IS SWAPPED: the mask 0x%llx (VICTORY_METAL_MSC_FLAGS) leaves "
                    "out the bounds checks of every program already; set its bit 1 (0x487)\n", (unsigned long long)msc_compat_flags());
        SAY(a->err, "the converter's mask has no bounds checks to leave out");
        return 0;
    }
    if (a->kind != 0 && !nobounds && !second) {
        SAY(a->err, "pipeline kind %llu: use the graphics entry", a->kind);
        return 0;
    }
    @autoreleasepool {
        u64 t = now_ns();
        NSString *json = nil;
        id<MTLFunction> function = convert(a->dxil, a->len, unchecked, a->err, sizeof(a->err), &json);
        a->convert_us = (now_ns() - t) / 1000;
        if (!function) return 0;
        three(json, "tg_size", &a->threads_x);
        t = now_ns();
        NSError *error = nil;
        id<MTLComputePipelineState> pipeline = nil;
        // VICTORY_METAL_LABELS=1: the pipeline's label is its container's FNV-1a (as the log line below gives it).
        NSString *label = nil;
        if (metal_labels()) {
            u64 lh = 1469598103934665603ull;
            for (u64 i = 0; i < a->len; i++) lh = (lh ^ ((const unsigned char *)(uintptr_t)a->dxil)[i]) * 1099511628211ull;
            label = [NSString stringWithFormat:@"c %016llx", (unsigned long long)lh];
        }
        if (label && !use_binary_archive()) {
            MTLComputePipelineDescriptor *cd = [MTLComputePipelineDescriptor new];
            cd.computeFunction = function;
            cd.label = label;
            pipeline = [device newComputePipelineStateWithDescriptor:cd options:MTLPipelineOptionNone reflection:nil error:&error];
        } else if (use_binary_archive()) {
            MTLComputePipelineDescriptor *cd = [MTLComputePipelineDescriptor new];
            cd.computeFunction = function;
            if (label) cd.label = label;
            cd.binaryArchives = arc_lookup();
            if (cd.binaryArchives) pipeline = [device newComputePipelineStateWithDescriptor:cd options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:nil];
            arc_note(pipeline ? 0 : 1, nil);
            if (!pipeline) {
                cd.binaryArchives = nil;
                pipeline = [device newComputePipelineStateWithDescriptor:cd options:MTLPipelineOptionNone reflection:nil error:&error];
                if (pipeline) arc_add(cd);
            }
        } else {
            pipeline = [device newComputePipelineStateWithFunction:function error:&error];
        }
        a->build_us = (now_ns() - t) / 1000;
        if (!pipeline) {
            SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
            return 0;
        }
        if (nobounds || second) {
            // Never the checked one again, from whatever cache: that would measure nothing.
            if ((u64)(uintptr_t)(__bridge void *)pipeline == plain || pipeline == nil) {
                SAY(a->err, "the first pipeline came back");
                return 0;
            }
            os_unfair_lock_lock(&nb_lock);
            const int at = atomic_load(&nb_n);
            if (at < NB_MAX) {
                nb[at].plain = plain; nb[at].title = title; nb[at].pipe = pipeline; nb[at].used = 0; nb[at].ab = second_ab;
                nb_enter(at);
                atomic_store(&nb_n, at + 1);
            }
            os_unfair_lock_unlock(&nb_lock);
            if (at >= NB_MAX) { SAY(a->err, "more than %d second pipelines", NB_MAX); return 0; }
            if (second) { a->ok = 1; return 0; }
            fprintf(stderr, "victory_metal: VICTORY_METAL_NOBOUNDS: program %016llx: pipeline %#llx with bounds checks, %#llx without (different); "
                    "IR cache keys %.12s and %.12s\n", title, plain, (u64)(uintptr_t)(__bridge void *)pipeline,
                    ir_cache_key(a->dxil, a->len, PLAIN, 0, 0).UTF8String, ir_cache_key(a->dxil, a->len, PLAIN, 0, 1).UTF8String);
            a->ok = 1;
            return 0;
        }
        a->handle = hand_out(pipeline);
        const char *conc_list = getenv("VICTORY_METAL_CONCURRENT_PIPES");
        const char *cut = getenv("VICTORY_METAL_CULL_CUT");
        if (conc_list || cut || getenv("VICTORY_METAL_GPU_TIMES") || error_detail() || metal_labels()) {
            u64 h = 1469598103934665603ull;
            for (u64 i = 0; i < a->len; i++) h = (h ^ ((const unsigned char *)(uintptr_t)a->dxil)[i]) * 1099511628211ull;
            if (cut && !strcmp(cut, "1") && h == 0x907007b43643644aull && a->len == 39008) {
                atomic_store(&cull_pipe, a->handle);
                fprintf(stderr, "victory_metal: VICTORY_METAL_CULL_CUT=1: meshlet visibility pipeline %#llx\n", a->handle);
            }
            // VICTORY_METAL_LABELS=1: the hash by handle for an encoder's label (also when no other switch notes it).
            if (metal_labels() && !getenv("VICTORY_METAL_GPU_TIMES") && !error_detail()) pf_note(a->handle, h);
            // What bounds how many of its threads a core keeps (registers: max threads; group memory: its length).
            if (getenv("VICTORY_METAL_GPU_TIMES"))
                fprintf(stderr, "victory_metal: compute pipeline %#llx dxil %llu bytes fnv %016llx max threads %lu width %lu group memory %lu\n",
                        a->handle, a->len, h, (unsigned long)pipeline.maxTotalThreadsPerThreadgroup,
                        (unsigned long)pipeline.threadExecutionWidth, (unsigned long)pipeline.staticThreadgroupMemoryLength);
            char hex[17];
            snprintf(hex, sizeof hex, "%016llx", h);
            const char *split_list = getenv("VICTORY_METAL_SPLIT_FNV");
            // VICTORY_METAL_ERROR_DETAIL=1: the hash by handle for an encoder's signposts.
            if (error_detail() && !getenv("VICTORY_METAL_GPU_TIMES")) pf_note(a->handle, h);
            if (getenv("VICTORY_METAL_GPU_TIMES")) {
                pf_note(a->handle, h);
                if (split_list && strcasestr(split_list, hex) && split_n < 64) {
                    os_unfair_lock_lock(&conc_lock);
                    split_handles[split_n++] = a->handle;
                    os_unfair_lock_unlock(&conc_lock);
                    fprintf(stderr, "victory_metal: pipeline %#llx (fnv %s) starts a chain of one-dispatch encoders (VICTORY_METAL_SPLIT_FNV)\n", a->handle, hex);
                }
            }
            if (conc_list && strcasestr(conc_list, hex) && conc_n < 64) {
                os_unfair_lock_lock(&conc_lock);
                conc_handles[conc_n++] = a->handle;
                os_unfair_lock_unlock(&conc_lock);
                fprintf(stderr, "victory_metal: pipeline %#llx (fnv %s) dispatches concurrently (VICTORY_METAL_CONCURRENT_PIPES)\n", a->handle, hex);
            }
        }
        a->ok = 1;
    }
    return 0;
}

// 12: a render pipeline: kind 1, a vertex and a fragment program; kind 2, a
// mesh and a fragment program (no object stage); kind 3, a vertex, a
// geometry and a fragment program, through the converter's geometry
// emulation (the vertex program as an object function, the geometry
// program as a mesh function). `fragment` may be 0 (depth only). Formats are MTLPixelFormat values; each `blend` word packs
// one target's state: enabled (bit 0), source and destination factors and
// operation for colour (bits 1-5, 6-10, 11-13) and alpha (14-18, 19-23,
// 24-26), and the MTLColorWriteMask (27-30). `topology` is the input
// MTLPrimitiveTopologyClass of a vertex pipeline. `threads` returns a mesh
// program's thread-group size; for kind 3, the vertices an object thread
// group runs (whole triangles whose outputs fit the payload), the input
// triangles a mesh thread group takes and the geometry program's instances.
// A vertex input of an input layout: the converter's name for it (the
// semantic in lower case and its index), MTLVertexFormat, byte offset, the
// title's vertex buffer slot, per instance, instance step rate.
struct vertex_input { char name[40]; u64 format, offset, slot, instanced, step_rate; };
struct graphics_args {
    u64 kind, first, first_len, geometry, geometry_len, fragment, fragment_len;
    u64 colors[8], depth, stencil, samples, alpha_to_coverage, topology, blend[8];
    u64 inputs;
    struct vertex_input input[16];
    u64 ok, handle, threads[3], convert_us, build_us;
    char err[256];
};
static NTSTATUS make_graphics(void *p)
{
    struct graphics_args *a = p;
    @autoreleasepool {
        u64 t = now_ns();
        NSString *json = nil;
        long vertex_output = 0;
        id<MTLFunction> first = a->kind == 3
            ? convert_as(a->first, a->first_len, EMULATED_VERTEX, &vertex_output, 0, 0, a->err, sizeof(a->err), NULL)
            : convert(a->first, a->first_len, 0, a->err, sizeof(a->err), &json);
        id<MTLFunction> geometry = first && a->kind == 3
            ? convert_as(a->geometry, a->geometry_len, EMULATED_GEOMETRY, &vertex_output, 0, 0, a->err, sizeof(a->err), &json)
            : nil;
        // Dual-source blending: the first target's blending reads the
        // second source (MTLBlendFactorSource1Color to
        // OneMinusSource1Alpha, 15 to 18).
        static const int factors_at[] = {1, 6, 14, 19};
        int dual = 0;
        for (int i = 0; i < 4 && (a->blend[0] & 1); i++) {
            u64 factor = a->blend[0] >> factors_at[i] & 31;
            dual |= factor >= 15 && factor <= 18;
        }
        id<MTLFunction> fragment = first && (a->kind != 3 || geometry) && a->fragment
            ? convert_as(a->fragment, a->fragment_len, PLAIN, NULL, dual, 0, a->err, sizeof(a->err), NULL) : nil;
        a->convert_us = (now_ns() - t) / 1000;
        if (!first || (a->kind == 3 && !geometry) || (a->fragment && !fragment)) return 0;
            t = now_ns();
            NSError *error = nil;
            id<MTLRenderPipelineState> pipeline = nil;
            void (^targets)(MTLRenderPipelineColorAttachmentDescriptorArray *) = ^(MTLRenderPipelineColorAttachmentDescriptorArray *colors) {
                for (int i = 0; i < 8; i++) {
                    if (!a->colors[i]) continue;
                    MTLRenderPipelineColorAttachmentDescriptor *c = colors[i];
                    u64 b = a->blend[i];
                    c.pixelFormat = (MTLPixelFormat)a->colors[i];
                    c.blendingEnabled = b & 1;
                    c.sourceRGBBlendFactor = (MTLBlendFactor)(b >> 1 & 31);
                    c.destinationRGBBlendFactor = (MTLBlendFactor)(b >> 6 & 31);
                    c.rgbBlendOperation = (MTLBlendOperation)(b >> 11 & 7);
                    c.sourceAlphaBlendFactor = (MTLBlendFactor)(b >> 14 & 31);
                    c.destinationAlphaBlendFactor = (MTLBlendFactor)(b >> 19 & 31);
                    c.alphaBlendOperation = (MTLBlendOperation)(b >> 24 & 7);
                    c.writeMask = (MTLColorWriteMask)(b >> 27 & 15);
                }
            };
            if (a->kind == 1) {
                MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
                d.vertexFunction = first;
                d.fragmentFunction = fragment;
                targets(d.colorAttachments);
                d.depthAttachmentPixelFormat = (MTLPixelFormat)a->depth;
                d.stencilAttachmentPixelFormat = (MTLPixelFormat)a->stencil;
                d.rasterSampleCount = a->samples ? a->samples : 1;
                d.alphaToCoverageEnabled = a->alpha_to_coverage != 0;
                d.inputPrimitiveTopology = (MTLPrimitiveTopologyClass)a->topology;
                // An input layout: Metal's vertex fetch, the converter's
                // stage-in attributes from 11, the title's slot s at buffer
                // 6 + s, strides given with each draw's buffers.
                if (a->inputs) {
                    MTLVertexDescriptor *v = [MTLVertexDescriptor vertexDescriptor];
                    for (u64 i = 0; i < a->inputs && i < 16; i++) {
                        const struct vertex_input *e = &a->input[i];
                        char name[41];
                        memcpy(name, e->name, 40);
                        name[40] = 0;
                        long index = vertex_input_index(json, name);
                        if (index < 0) continue;
                        MTLVertexAttributeDescriptor *at = v.attributes[11 + index];
                        at.format = (MTLVertexFormat)e->format;
                        at.offset = e->offset;
                        at.bufferIndex = 6 + e->slot;
                        MTLVertexBufferLayoutDescriptor *l = v.layouts[6 + e->slot];
                        l.stride = MTLBufferLayoutStrideDynamic;
                        if (!e->instanced) {
                            l.stepFunction = MTLVertexStepFunctionPerVertex;
                        } else if (e->step_rate) {
                            l.stepFunction = MTLVertexStepFunctionPerInstance;
                            l.stepRate = e->step_rate;
                        } else {
                            l.stepFunction = MTLVertexStepFunctionConstant;
                            l.stepRate = 0;
                        }
                    }
                    d.vertexDescriptor = v;
                }
                if (arc_with(fragment)) {
                    d.binaryArchives = arc_lookup();
                    if (d.binaryArchives) pipeline = [device newRenderPipelineStateWithDescriptor:d options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:nil];
                    arc_note(pipeline ? 0 : 1, nil);
                    if (!pipeline) {
                        d.binaryArchives = nil;
                        pipeline = [device newRenderPipelineStateWithDescriptor:d error:&error];
                        if (pipeline) arc_add(d);
                    }
                } else {
                    pipeline = [device newRenderPipelineStateWithDescriptor:d error:&error];
                }
            } else if (a->kind == 2) {
                three(json, "num_threads", a->threads);
                MTLMeshRenderPipelineDescriptor *d = [MTLMeshRenderPipelineDescriptor new];
                d.meshFunction = first;
                d.fragmentFunction = fragment;
                targets(d.colorAttachments);
                d.depthAttachmentPixelFormat = (MTLPixelFormat)a->depth;
                d.stencilAttachmentPixelFormat = (MTLPixelFormat)a->stencil;
                d.rasterSampleCount = a->samples ? a->samples : 1;
                d.alphaToCoverageEnabled = a->alpha_to_coverage != 0;
                u64 threads = a->threads[0] * (a->threads[1] ? a->threads[1] : 1) * (a->threads[2] ? a->threads[2] : 1);
                if (threads) d.maxTotalThreadsPerMeshThreadgroup = threads;
                if (arc_with(fragment)) {
                    d.binaryArchives = arc_lookup();
                    if (d.binaryArchives) pipeline = [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:nil];
                    arc_note(pipeline ? 0 : 1, nil);
                    if (!pipeline) {
                        d.binaryArchives = nil;
                        pipeline = [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionNone reflection:nil error:&error];
                        if (pipeline) arc_add(d);
                    }
                } else {
                    pipeline = [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionNone reflection:nil error:&error];
                }
            } else if (a->kind == 3) {
                long payload = number(json, "max_payload_size_in_bytes", 0);
                long prims = number(json, "max_input_primitives_per_mesh_threadgroup", 0);
                if (vertex_output <= 0 || payload <= 0 || prims <= 0) {
                    SAY(a->err, "geometry emulation sizes: vertex output %ld, payload %ld, primitives %ld", vertex_output, payload, prims);
                    return 0;
                }
                MTLMeshRenderPipelineDescriptor *d = [MTLMeshRenderPipelineDescriptor new];
                d.objectFunction = first;
                d.meshFunction = geometry;
                d.fragmentFunction = fragment;
                targets(d.colorAttachments);
                d.depthAttachmentPixelFormat = (MTLPixelFormat)a->depth;
                d.stencilAttachmentPixelFormat = (MTLPixelFormat)a->stencil;
                d.rasterSampleCount = a->samples ? a->samples : 1;
                d.alphaToCoverageEnabled = a->alpha_to_coverage != 0;
                if (arc_with(fragment)) {
                    d.binaryArchives = arc_lookup();
                    if (d.binaryArchives) pipeline = [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:nil];
                    arc_note(pipeline ? 0 : 1, nil);
                    if (!pipeline) {
                        d.binaryArchives = nil;
                        pipeline = [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionNone reflection:nil error:&error];
                        if (pipeline) arc_add(d);
                    }
                } else {
                    pipeline = [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionNone reflection:nil error:&error];
                }
                // Whole triangles: as many as the payload holds and an
                // object thread group runs.
                long most = pipeline ? (long)pipeline.maxTotalThreadsPerObjectThreadgroup : 0;
                long vertices = payload / vertex_output / 3 * 3;
                if (vertices > most / 3 * 3) vertices = most / 3 * 3;
                if (pipeline && vertices < 3) {
                    SAY(a->err, "geometry emulation: a %ld-byte vertex leaves no triangle in %ld payload bytes", vertex_output, payload);
                    return 0;
                }
                a->threads[0] = (u64)vertices;
                a->threads[1] = (u64)prims;
                a->threads[2] = (u64)number(json, "instance_count", 1);
            } else {
                SAY(a->err, "graphics kind %llu unknown", a->kind);
                return 0;
            }
            a->build_us = (now_ns() - t) / 1000;
            if (!pipeline) {
                SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
                return 0;
            }
            a->handle = hand_out(pipeline);
            a->ok = 1;
        }
    return 0;
}

// 13: a depth-stencil state. Compares are MTLCompareFunction values, the
// stencil operations MTLStencilOperation values (front, then back face:
// fail, depth fail, pass, compare).
struct depth_args { u64 compare, write, stencil, front[4], back[4], read_mask, write_mask, ok, handle; };
static NTSTATUS make_depth(void *p)
{
    struct depth_args *a = p;
    @autoreleasepool {
        MTLDepthStencilDescriptor *d = [MTLDepthStencilDescriptor new];
        d.depthCompareFunction = (MTLCompareFunction)a->compare;
        d.depthWriteEnabled = a->write != 0;
        if (a->stencil) {
            MTLStencilDescriptor *faces[2] = {[MTLStencilDescriptor new], [MTLStencilDescriptor new]};
            const u64 *ops[2] = {a->front, a->back};
            for (int f = 0; f < 2; f++) {
                faces[f].stencilFailureOperation = (MTLStencilOperation)ops[f][0];
                faces[f].depthFailureOperation = (MTLStencilOperation)ops[f][1];
                faces[f].depthStencilPassOperation = (MTLStencilOperation)ops[f][2];
                faces[f].stencilCompareFunction = (MTLCompareFunction)ops[f][3];
                faces[f].readMask = (uint32_t)a->read_mask;
                faces[f].writeMask = (uint32_t)a->write_mask;
            }
            d.frontFaceStencil = faces[0];
            d.backFaceStencil = faces[1];
        }
        id<MTLDepthStencilState> state = [device newDepthStencilStateWithDescriptor:d];
        if (!state) return 0;
        a->handle = hand_out(state);
        a->ok = 1;
    }
    return 0;
}

// The command stream: 64-bit words, each command a header word (kind in
// bits 0-15, its length in words, header included, in bits 16-31) and its
// operands. Kinds (crates/victory-gpu/src/metal/stream.rs keeps the same):
enum {
    K_DISPATCH = 1,  // pipeline, resource heap, sampler heap, tlab address, tlab bytes, groups x y z, threads x y z
    K_BARRIER = 2,   // earlier writes are visible to later commands; operands: none, or one to eight textures (the
                     // barrier is for those alone); hints in the header's high half (K_BARRIER_*)
    K_COPY = 3,      // source buffer, source offset, destination buffer, destination offset, bytes
    K_FILL = 4,      // buffer, offset, bytes, byte value
    K_PASS = 5,      // a render pass: 8 colours (texture, level | slice << 16, load | store << 8,
                     // clear red | green << 32, clear blue | alpha << 32, as float bits), depth
                     // (texture, level | slice << 16, load | store << 8, clear depth bits), stencil
                     // (texture, level | slice << 16, load | store << 8, clear value), width,
                     // height, samples, layers. Load: 0 load, 1 clear, 2 don't care. Store: 0
                     // store, 1 don't care. Bit 16 of the depth's actions (K_PASS_DEPTH_READ_ONLY): the
                     // title's depth view is read-only (read by VICTORY_METAL_MERGE_PASSES alone).
    K_END_PASS = 6,  // (nothing)
    K_RENDER_PIPELINE = 7, // pipeline, depth-stencil state (0: none)
    K_RASTER = 8,    // cull, winding, fill, depth bias, slope, clamp (float bits), depth clip mode
    K_VIEWPORTS = 9, // count, then x | y << 32, width | height << 32, near | far << 32 (float bits) each
    K_SCISSORS = 10, // count, then x | y << 32, width | height << 32 each
    K_BLEND_COLOR = 11, // red | green << 32, blue | alpha << 32 (float bits)
    K_STENCIL_REF = 12, // front, back
    K_ARGS = 13,     // stage (0 vertex, 1 fragment, 2 mesh, 3 object), tlab address, tlab bytes, resource heap, sampler heap
    K_DRAW = 14,     // primitive, vertex start, vertex count, instances, base instance
    K_DRAW_INDEXED = 15, // primitive, index count, index type (0 16-bit, 1 32-bit), index buffer,
                     // index offset, instances, base vertex, base instance
    K_DRAW_MESH = 16, // groups x y z, threads per mesh group x y z
    K_UPLOAD = 17,   // buffer, offset, row bytes, image bytes, texture, level, slice, x, y, z, width, height, depth
    K_DOWNLOAD = 18, // texture, level, slice, x, y, z, width, height, depth, buffer, offset, row bytes, image bytes
    K_DRAW_GEOMETRY = 19, // through a kind 3 pipeline: index type (0 none, 1 16-bit, 2 32-bit), index
                     // buffer GPU address, count, instances, first vertex or index, base vertex,
                     // base instance, vertices per object group, triangles per mesh group, instances
                     // of the geometry program
    K_COPY_TEXTURE = 20, // source texture, slice, level, x, y, z, width, height, depth, destination
                     // texture, slice, level, x, y, z
    K_VERTEX_BUFFERS = 22, // count, then per buffer: the title's slot, buffer, offset, stride
    K_INDIRECT = 21, // ExecuteIndirect of one argument: kind (0 draw, 1 indexed draw, 2 dispatch, 3 mesh
                     // dispatch), records buffer, offset, stride, most records, count buffer (0: none),
                     // offset, the most groups in x; then a draw's primitive, an indexed draw's primitive,
                     // index type (0 16-bit, 1 32-bit), index buffer and offset, a dispatch's pipeline,
                     // resource heap, sampler heap, tlab address, tlab bytes, threads x y z, a mesh
                     // dispatch's threads x y z (16 operands in all)
    K_SYNC_DEPTH = 23, // mode (0 u16->d, 1 d->u16, 2 u32->d, 3 d->u32, 4 u8->s, 5 s->u8), src tex, dst tex, w, h
    K_AMBIENT = 24, // pass (0 keep..6 hold), uav tex, srv tex, sky tex, gx, gy, gz, const_ptr, const_len
    K_CLEAR_UAV = 25, // mode (0 buf, 1..9 tex), handle, p2, p3, p4, v0|v1, v2|v3
    K_EXPAND_RECTS_INDIRECT = 26, // slot, src_buf, src_off, stride, max_rects, elems_len, elems...
    K_MARGS = 27,    // a draw merge's arguments for the next indirect mesh draw (VICTORY_MERGE_DRAWS): stage, address,
                     // bytes, resource heap, sampler heap, user-data byte offset, user-data dwords, draw-table byte
                     // offset (~0: none), the merged pipeline
    K_PARGS = 28,    // the next mesh draw is a pulled one (VICTORY_METAL_MESH_PULL; the render pipeline set is its pull
                     // variant's, not a mesh pipeline): the compute form's arguments' address, bytes, resource heap,
                     // sampler heap, the byte offsets of the record's and of the scratch ring's address, the compute
                     // pipeline, the bytes of a vertex in the ring, threads x y z, the compute pipeline for a run of
                     // such draws (VICTORY_METAL_PULL_MERGE; 0: none), where the arguments hold the user data (bytes
                     // in, dwords), whether the render pipeline is a conservative one (VICTORY_METAL_CONSERVATIVE)
    K_UPSCALE = 29,  // one upscaling by MetalFX (VICTORY_METAL_UPSCALER=metalfx): colour, depth, motion vector,
                     // exposure (0: none) and output textures, const_ptr, const_len (16 dwords: render w h,
                     // output w h, jitter x y, motion-vector scale x y, flags, pre-exposure, sharpening, the
                     // context's number, largest render w h, largest output w h; then, for what follows the
                     // upscaler, the camera's near and far planes, vertical field of view and the frame's time
                     // in ms as float bits: 20 dwords, of which the upscaling reads the first 16)
};

// Hints in a K_BARRIER header (victory-gpu `Stream::BARRIER_*_BIT`, VICTORY_METAL_ENHANCED_BARRIERS; none: the barrier
// it always was): only textures, or only buffers, were written or are read; no barrier in a compute encoder; none
// in a render pass; in a render pass, before the fragment stage alone.
static const u64 K_BARRIER_TEXTURES = 1ull << 33, K_BARRIER_BUFFERS = 1ull << 34, K_BARRIER_NO_COMPUTE = 1ull << 35,
                 K_BARRIER_NO_RENDER = 1ull << 36, K_BARRIER_FRAGMENT = 1ull << 37;

// VICTORY_METAL_MERGE_PASSES=1 (from macbox-gdk c6b97b8, MACBOX_METAL_MERGE_PASSES there; off unless it is 1 or 2): a
// render pass that continues the one before it in its command buffer stays in that pass's encoder, in place of a
// store, a fence and a load of every target between the two. A pass continues the one before when nothing or only
// barriers lie between them, it has the same targets (textures, levels, slices, size, samples, layers), clears none
// of them and stores what the open one stores (`mp_continues`). The barriers between run in the open pass, as
// barriers recorded inside a pass do. Unlike the other fork's, these are not merged:
// - a pass that needs work of ours before it (indirect draws: their clamps, merged runs and rectangle expansions;
//   pulled mesh draws: their prep and kernels): that work needs a compute encoder, which ends the pass (unless it
//   went before the run this pass is in, VICTORY_METAL_PULL_BATCH=2);
// - a pass whose first draw would inherit a viewport or scissor set in the open encoder (a new encoder starts with
//   the whole target; the recording sets both anew in every pass when the title has set any);
// - a pass whose depth view is read-only (K_PASS_DEPTH_READ_ONLY) after one that may write depth: such a pass may
//   sample the depth the pass before wrote, which is in the texture only once that pass's encoder has ended (a
//   memory barrier in a render pass is not one for its targets on Apple GPUs). 2 merges these too, as the other
//   fork does (a measurement: wrong where the pass does sample that depth).
// Counted per 5 s on the VICTORY_METAL_CPU_TIMES line, or on a line of its own without it (`mp_say`).
static const u64 K_PASS_DEPTH_READ_ONLY = 1ull << 16; // in a K_PASS's depth actions (victory-gpu `Stream::pass_reads_depth`)
static const u64 K_PASS_HALF_B = 1ull << 17; // there too, with a depth target or not: VICTORY_METAL_AB=clearpass, half B (`Stream::pass`)
static _Atomic u64 mp_merged, mp_prep, mp_store, mp_state, mp_depth, mp_said_ns;
// VICTORY_METAL_PULL_BATCH, with the counters above: runs of passes prepared at once, their passes with a prep, and the
// passes of `mp_merged` whose prep went before their run.
static _Atomic u64 pb_runs, pb_passes, pb_joined;
static int merge_passes_level(void)
{
    static int level = -1;
    if (level < 0) {
        const char *e = getenv("VICTORY_METAL_MERGE_PASSES");
        level = e && !strcmp(e, "1") ? 1 : e && !strcmp(e, "2") ? 2 : 0;
        if (level)
            fprintf(stderr, "victory_metal: VICTORY_METAL_MERGE_PASSES=%d: a render pass continuing the one before (same targets, no "
                    "clear, only barriers between, no pass prep of ours) stays in its encoder%s\n", level,
                    level == 2 ? "; also one whose depth view turns read-only (a measurement)" : "");
    }
    return level;
}
static int bpx_same_targets(const u64 *o, const u64 *p, int *clear);
// Whether the pass after the K_END_PASS that ends before word `at` continues the open one (`cur`: its K_PASS
// operands; `vp_set`, `sc_set`: whether the open encoder has a viewport, a scissor set). `prepped`: the passes before
// this word have their clamps, prep and kernels already (VICTORY_METAL_PULL_BATCH=2; else 0).
static int mp_continues(const u64 *w, u64 words, u64 at, const u64 *cur, int vp_set, int sc_set, int level, u64 prepped)
{
    while (at < words) {
        const u64 h = w[at], l = (h >> 16) & 0xffff;
        if ((h & 0xffff) != K_BARRIER || !l || at + l > words) break;
        at += l;
    }
    if (at >= words) return 0;
    const u64 len = (w[at] >> 16) & 0xffff;
    if ((w[at] & 0xffff) != K_PASS || len != 53 || at + len > words) return 0;
    const u64 *o = w + at + 1;
    int clear = 0;
    if (!bpx_same_targets(o, cur, &clear) || clear) return 0;
    for (int q = 0; q < 10; q++) {
        const int i = q < 8 ? 5 * q : q == 8 ? 40 : 44;
        if (o[i] && ((o[i + 2] >> 8) & 0xff) % 2 != ((cur[i + 2] >> 8) & 0xff) % 2) { atomic_fetch_add(&mp_store, 1); return 0; }
    }
    if (level < 2 && o[40] && (o[42] & K_PASS_DEPTH_READ_ONLY) && !(cur[42] & K_PASS_DEPTH_READ_ONLY)) {
        atomic_fetch_add(&mp_depth, 1);
        return 0;
    }
    int vp = 0, sc = 0, drawn = 0;
    const int ready = at < prepped;
    for (u64 i = at + len; i < words;) {
        const u64 h = w[i], l = (h >> 16) & 0xffff, k = h & 0xffff;
        if (!l || i + l > words || k == K_END_PASS || k == K_PASS) break;
        if (k == K_EXPAND_RECTS_INDIRECT || (!ready && (k == K_INDIRECT || k == K_PARGS))) { atomic_fetch_add(&mp_prep, 1); return 0; }
        if (k == K_VIEWPORTS) vp = 1;
        else if (k == K_SCISSORS) sc = 1;
        else if (!drawn && (k == K_DRAW || k == K_DRAW_INDEXED || k == K_DRAW_MESH || k == K_DRAW_GEOMETRY || k == K_INDIRECT)) {
            drawn = 1;
            if ((vp_set && !vp) || (sc_set && !sc)) { atomic_fetch_add(&mp_state, 1); return 0; }
        }
        i += l;
    }
    return 1;
}
// The counters since the last line, as text (" | " first on the VICTORY_METAL_CPU_TIMES line).
static int mp_text(char *line, size_t size, const char *lead)
{
    return snprintf(line, size, "%spasses merged into the one before %llu (not merged: pass prep of ours %llu, depth turning read-only %llu, "
                    "another store action %llu, a viewport or scissor kept %llu); runs prepared at once %llu (%llu passes, %llu of them merged)", lead,
                    atomic_exchange(&mp_merged, 0), atomic_exchange(&mp_prep, 0), atomic_exchange(&mp_depth, 0),
                    atomic_exchange(&mp_store, 0), atomic_exchange(&mp_state, 0), atomic_exchange(&pb_runs, 0),
                    atomic_exchange(&pb_passes, 0), atomic_exchange(&pb_joined, 0));
}
static u64 now_ns(void);
// Every 5 s, from a completed handler, without VICTORY_METAL_CPU_TIMES (with it the counters are on its line).
static void mp_say(void)
{
    static int own = -1;
    if (own < 0) own = merge_passes_level() && !getenv("VICTORY_METAL_CPU_TIMES");
    if (!own) return;
    u64 now = now_ns(), last = atomic_load(&mp_said_ns);
    if (now - last < 5000000000ull || !atomic_compare_exchange_strong(&mp_said_ns, &last, now)) return;
    if (!last) return; // the first window starts here
    char line[448];
    mp_text(line, sizeof line, "");
    fprintf(stderr, "victory_metal: VICTORY_METAL_MERGE_PASSES (5 s): %s\n", line);
}

// Indirect records are clamped on the GPU before they run, as the D3D12
// path clamps them (src/indirect-clamp.hlsl, the same rules): vertex and
// index counts to 2^24, instances to 2^26 vertex instances, groups to
// 65,535 a dimension (x up to `widest`) and 2^20 a dispatch, mesh
// dispatches one-dimensional, and a budget of 2^27 vertex instances or
// threads per command buffer past which records run empty. Records past
// the count run empty too. The clamped records go to the command buffer's
// scratch, 20 bytes each (a budget word first); indirect draws are clamped
// before their render pass, so that nothing comes between its draws.
// VICTORY_METAL_CUT_COUNT=1 (off by default; log only): how many records ran empty for the budget, or for a dispatch
// over 2^20 groups, counted by the kernel (`COUNT_CUTS`) and said every 5 s. A mesh or tree missing for a frame with
// nothing here was not lost to the clamp.
static const char *CLAMP_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "static uint clamped(device const uint *a, device uint *d, uint kind, uint widest, uint vertices) {\n"
    "    if (kind <= 1 || kind >= 4) {\n"
    "        uint indexed = (kind == 1 || kind == 5) ? 1u : 0u;\n"
    "        uint count = min(a[0], 1u << 24);\n"
    // (Rectangles for a vertex program that makes six vertices of three: VICTORY_METAL_RECT_VERTEX.)
    "        if (kind == 0 && vertices == 1u) count = count / 3u * 6u;\n"
    "        uint instances = min(a[1], (1u << 26) / max(count, 1u));\n"
    "        d[0] = count; d[1] = instances; d[2] = a[2]; d[3] = a[3]; d[4] = indexed ? a[4] : 0;\n"
    "        if (kind >= 4) {\n"
    "            uint gx = (count && instances && vertices) ? (count + vertices - 1u) / vertices : 0u;\n"
    "            d[5] = gx; d[6] = gx ? instances : 0u; d[7] = gx ? 1u : 0u;\n"
    "        }\n"
    "        return count * instances;\n"
    "    }\n"
    "    uint3 g = uint3(a[0], a[1], a[2]);\n"
    "    if (kind == 2) {\n"
    "        g = uint3(g.x <= widest ? g.x : 65535u, min(g.y, 65535u), min(g.z, 65535u));\n"
    "        if ((g.y != 0 && g.x > (1u << 20) / g.y) || (g.z != 0 && g.x * g.y > (1u << 20) / g.z)) g = uint3(0);\n"
    "    } else {\n"
    "        g = uint3(min(g.x, 65535u), min(g.y, 1u), min(g.z, 1u));\n"
    "    }\n"
    "    d[0] = g.x; d[1] = g.y; d[2] = g.z; d[3] = 0; d[4] = 0;\n"
    "    return g.x * g.y * g.z * (kind == 2 ? 64u : 128u);\n"
    "}\n"
    "struct ClampJob {\n"
    "    ulong in_gpu;\n"
    "    ulong count_gpu;\n"
    "    uint out_off, kind, stride, records, counted, widest, vertices, _pad;\n"
    "};\n"
    "#ifdef COUNT_CUTS\n"
    "#define CUTS , device atomic_uint *cuts [[buffer(3)]]\n"
    "#define CUT(i, n) atomic_fetch_add_explicit(cuts + (i), (n), memory_order_relaxed)\n"
    "#else\n"
    "#define CUTS\n"
    "#define CUT(i, n)\n"
    "#endif\n"
    "kernel void clamp_batch(device const ClampJob *jobs [[buffer(0)]], device atomic_uint *budget [[buffer(1)]],\n"
    "                        device uchar *dest_base [[buffer(2)]], uint tg [[threadgroup_position_in_grid]],\n"
    "                        uint lane [[thread_index_in_threadgroup]] CUTS) {\n"
    "    ClampJob r = jobs[tg];\n"
    "    device const uchar *args = (device const uchar *)r.in_gpu;\n"
    "    device const uint *count = (device const uint *)r.count_gpu;\n"
    "    device uint *dest = (device uint *)(dest_base + r.out_off);\n"
    "    threadgroup uint costs[64];\n"
    "    uint walked = r.counted ? min(r.records, count[0]) : r.records;\n"
    "    uint words = r.kind >= 4 ? 8u : 5u;\n"
    "    for (uint tile = 0; tile < (r.records + 63) / 64; tile++) {\n"
    "        uint record = tile * 64 + lane;\n"
    "        device uint *d = dest + record * words;\n"
    "        uint cost = 0;\n"
    "        if (record < walked) cost = clamped((device const uint *)(args + record * r.stride), d, r.kind, r.widest, r.vertices);\n"
    "        else if (record < r.records) {\n"
    "            for (uint j = 0; j < words; j++) d[j] = 0;\n"
    "        }\n"
    "        costs[lane] = cost;\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        if (lane == 0 && tile * 64 < walked) {\n"
    "            uint used = atomic_load_explicit(budget, memory_order_relaxed);\n"
    "            uint left = (1u << 27) - min(used, 1u << 27);\n"
    "            uint spent = 0;\n"
    "            for (uint i = 0; i < 64; i++) {\n"
    "                if (costs[i] > left) { costs[i] = 0xffffffffu; left = 0; } else { left -= costs[i]; spent += costs[i]; }\n"
    "            }\n"
    "            if (spent) atomic_fetch_add_explicit(budget, spent, memory_order_relaxed);\n"
    "        }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        if (costs[lane] == 0xffffffffu) {\n"
    "            CUT(r.kind == 2 ? 1 : 0, 1u);\n"
    "            d[0] = 0;\n"
    "            if (r.kind >= 4) { d[5] = 0; d[6] = 0; d[7] = 0; }\n"
    "        }\n"
    "    }\n"
    "}\n";

// Compute kernels that sync a depth/stencil texture with its compute-writable twin
// (matching crates/victory-gpu/src/twin.rs, including the 16-bit 0x37800080 scale).
// Apple Silicon forbids compute `access::write` on depth/stencil pixel formats, so
// twin -> depth/stencil copies go through a scratch buffer + MTLBlitCommandEncoder
// (with `u16_to_f32_buf` converting R16_UINT -> float32 for upgraded D16 -> Depth32Float).
static const char *SYNC_DEPTH_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "kernel void u16_to_f32_buf(texture2d<uint, access::read> s [[texture(0)]], device float *d [[buffer(0)]], constant uint &stride [[buffer(1)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < s.get_width() && p.y < s.get_height()) d[p.y * stride + p.x] = float(s.read(p).x) * as_type<float>(0x37800080u);\n"
    "}\n"
    "kernel void depth_to_u16(texture2d<float, access::read> s [[texture(0)]], texture2d<uint, access::write> d [[texture(1)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < d.get_width() && p.y < d.get_height()) d.write(uint4(uint(saturate(s.read(p).x) * 65535.0f + 0.5f), 0, 0, 0), p);\n"
    "}\n"
    "kernel void depth_to_u32(texture2d<float, access::read> s [[texture(0)]], texture2d<uint, access::write> d [[texture(1)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < d.get_width() && p.y < d.get_height()) d.write(uint4(as_type<uint>(s.read(p).x), 0, 0, 0), p);\n"
    "}\n"
    "kernel void u8_copy(texture2d<uint, access::read> s [[texture(0)]], texture2d<uint, access::write> d [[texture(1)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < d.get_width() && p.y < d.get_height()) d.write(uint4(s.read(p).x, 0, 0, 0), p);\n"
    "}\n";

static id<MTLComputePipelineState> sync_depth_pipeline(u64 mode)
{
    static id<MTLComputePipelineState> made[4];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:SYNC_DEPTH_SOURCE] options:nil error:&e];
        static NSString *names[4] = {@"u16_to_f32_buf", @"depth_to_u16", @"depth_to_u32", @"u8_copy"};
        for (int i = 0; i < 4; i++) {
            id<MTLFunction> f = [l newFunctionWithName:names[i]];
            made[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
            if (!made[i]) fprintf(stderr, "victory_metal: sync_depth[%d] failed: %s\n", i, e.localizedDescription.UTF8String ?: "?");
        }
    });
    return mode < 4 ? made[mode] : nil;
}

static id<MTLBuffer> sync_depth_scratch_buf(u64 bytes)
{
    static id<MTLBuffer> buf;
    static u64 cap;
    if (bytes <= cap && buf) return buf;
    u64 want = (bytes + 65535ull) & ~65535ull;
    if (want < (1ull << 20)) want = 1ull << 20;
    id<MTLBuffer> next = [device newBufferWithLength:want options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
    if (!next) return nil;
    // The one before may be in the command buffer being encoded (an earlier, smaller use) or in one in flight.
    if (buf) { say_scratch_grown("the depth sync's", buf, want); retire(buf); }
    buf = next;
    cap = want;
    return buf;
}

static id<MTLBuffer> rect_expand_scratch_buf(u64 bytes)
{
    static id<MTLBuffer> buf;
    static u64 cap;
    if (bytes <= cap && buf) return buf;
    u64 want = (bytes + 65535ull) & ~65535ull;
    if (want < (1ull << 20)) want = 1ull << 20;
    id<MTLBuffer> next = [device newBufferWithLength:want options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
    if (!next) return nil;
    // The one before may be in the command buffer being encoded (an earlier, smaller use) or in one in flight.
    if (buf) { say_scratch_grown("the rectangles'", buf, want); retire(buf); }
    buf = next;
    cap = want;
    return buf;
}

// Compute kernels for ClearUnorderedAccessViewUint / Float (buffers & 2D/2DArray/3D textures).
static const char *CLEAR_UAV_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct ClearUavArgs { uint4 v; uint x0; uint y0; uint w; uint h; uint slices; uint channels; };\n"
    "kernel void clear_buf_u32(device uint *dst [[buffer(0)]], constant ClearUavArgs &a [[buffer(1)]], uint id [[thread_position_in_grid]]) {\n"
    "    if (id < a.w) { uint ch = max(a.channels, 1u); dst[id] = a.v[id % ch]; }\n"
    "}\n"
    "kernel void clear_tex2d_f(texture2d<float, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h) d.write(as_type<float4>(a.v), uint2(a.x0 + p.x, a.y0 + p.y));\n"
    "}\n"
    "kernel void clear_tex2d_u(texture2d<uint, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h) d.write(a.v, uint2(a.x0 + p.x, a.y0 + p.y));\n"
    "}\n"
    "kernel void clear_tex2d_i(texture2d<int, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h) d.write(as_type<int4>(a.v), uint2(a.x0 + p.x, a.y0 + p.y));\n"
    "}\n"
    "kernel void clear_tex2da_f(texture2d_array<float, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(as_type<float4>(a.v), uint2(a.x0 + p.x, a.y0 + p.y), p.z);\n"
    "}\n"
    "kernel void clear_tex2da_u(texture2d_array<uint, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(a.v, uint2(a.x0 + p.x, a.y0 + p.y), p.z);\n"
    "}\n"
    "kernel void clear_tex2da_i(texture2d_array<int, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(as_type<int4>(a.v), uint2(a.x0 + p.x, a.y0 + p.y), p.z);\n"
    "}\n"
    "kernel void clear_tex3d_f(texture3d<float, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(as_type<float4>(a.v), uint3(a.x0 + p.x, a.y0 + p.y, p.z));\n"
    "}\n"
    "kernel void clear_tex3d_u(texture3d<uint, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(a.v, uint3(a.x0 + p.x, a.y0 + p.y, p.z));\n"
    "}\n"
    "kernel void clear_tex3d_i(texture3d<int, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(as_type<int4>(a.v), uint3(a.x0 + p.x, a.y0 + p.y, p.z));\n"
    "}\n"
    "kernel void scale_tex3d_f(texture3d<float, access::read_write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) { uint3 c = uint3(a.x0 + p.x, a.y0 + p.y, p.z); d.write(d.read(c) * as_type<float>(a.v.x), c); }\n"
    "}\n";

struct clear_uav_args { uint32_t v[4]; uint32_t x0, y0, w, h, slices, channels; };

static id<MTLComputePipelineState> clear_uav_pipeline(u64 mode)
{
    static id<MTLComputePipelineState> made[11];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:CLEAR_UAV_SOURCE] options:nil error:&e];
        static NSString *names[11] = {
            @"clear_buf_u32",
            @"clear_tex2d_f", @"clear_tex2d_u", @"clear_tex2d_i",
            @"clear_tex2da_f", @"clear_tex2da_u", @"clear_tex2da_i",
            @"clear_tex3d_f", @"clear_tex3d_u", @"clear_tex3d_i",
            @"scale_tex3d_f"
        };
        for (int i = 0; i < 11; i++) {
            id<MTLFunction> f = [l newFunctionWithName:names[i]];
            made[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
            if (!made[i]) fprintf(stderr, "victory_metal: clear_uav[%d] failed: %s\n", i, e.localizedDescription.UTF8String ?: "?");
        }
    });
    return mode < 11 ? made[mode] : nil;
}

// Compute kernels for GPU-side indirect RECTANGLE_LIST vertex expansion (3 corners -> 6 triangle vertices).
static const char *EXPAND_RECTS_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct RectExpandParams {\n"
    "    uint stride; uint max_rects; uint elems_len; uint indexed; uint src_verts;\n"
    "    uint elem_off[16]; uint elem_kind[16]; uint elem_n[16];\n"
    "};\n"
    "struct RectRewriteParams { uint max_rects; uint is_indexed; };\n"
    "static inline uint elem_bytes(uint k) { return k == 0 ? 4u : ((k == 1 || k == 2 || k == 4) ? 2u : 1u); }\n"
    "static inline float read_comp(const device uchar *p, uint k) {\n"
    "    if (k == 0) { uint u = uint(p[0]) | (uint(p[1]) << 8) | (uint(p[2]) << 16) | (uint(p[3]) << 24); return as_type<float>(u); }\n"
    "    if (k == 1) { ushort u = ushort(p[0]) | (ushort(p[1]) << 8); return float(as_type<half>(u)); }\n"
    "    if (k == 2) { ushort u = ushort(p[0]) | (ushort(p[1]) << 8); return float(u) / 65535.0f; }\n"
    "    if (k == 3) { return float(p[0]) / 255.0f; }\n"
    "    if (k == 4) { short s = as_type<short>(ushort(uint(p[0]) | (uint(p[1]) << 8))); return max(float(s) / 32767.0f, -1.0f); }\n"
    "    char s = as_type<char>(p[0]); return max(float(s) / 127.0f, -1.0f);\n"
    "}\n"
    "static inline void write_comp(device uchar *p, uint k, float v) {\n"
    "    if (k == 0) { uint u = as_type<uint>(v); p[0]=u&255; p[1]=(u>>8)&255; p[2]=(u>>16)&255; p[3]=(u>>24)&255; }\n"
    "    else if (k == 1) { ushort u = as_type<ushort>(half(v)); p[0]=u&255; p[1]=(u>>8)&255; }\n"
    "    else if (k == 2) { ushort u = ushort(rint(clamp(v, 0.0f, 1.0f) * 65535.0f)); p[0]=u&255; p[1]=(u>>8)&255; }\n"
    "    else if (k == 3) { p[0] = uchar(rint(clamp(v, 0.0f, 1.0f) * 255.0f)); }\n"
    "    else if (k == 4) { ushort u = as_type<ushort>(short(rint(clamp(v, -1.0f, 1.0f) * 32767.0f))); p[0]=u&255; p[1]=(u>>8)&255; }\n"
    "    else { p[0] = as_type<uchar>(char(rint(clamp(v, -1.0f, 1.0f) * 127.0f))); }\n"
    "}\n"
    "static inline uint fetch_index(const device uchar *ib, uint idx, uint indexed, int base_v, uint max_v) {\n"
    "    uint raw = (indexed == 2u)\n"
    "        ? (uint(ib[idx*4u]) | (uint(ib[idx*4u+1u]) << 8) | (uint(ib[idx*4u+2u]) << 16) | (uint(ib[idx*4u+3u]) << 24))\n"
    "        : (uint(ib[idx*2u]) | (uint(ib[idx*2u+1u]) << 8));\n"
    "    int v = int(raw) + base_v;\n"
    "    return uint(clamp(v, 0, max(int(max_v) - 1, 0)));\n"
    "}\n"
    "kernel void expand_rects_indirect(\n"
    "    const device uint *args [[buffer(0)]],\n"
    "    const device uchar *src [[buffer(1)]],\n"
    "    device uchar *dst [[buffer(2)]],\n"
    "    constant RectExpandParams &p [[buffer(3)]],\n"
    "    const device uchar *ib [[buffer(4)]],\n"
    "    uint rid [[thread_position_in_grid]]\n"
    ") {\n"
    "    uint rects = min(args[0] / 3u, p.max_rects);\n"
    "    if (rid >= rects || p.stride == 0 || p.src_verts == 0) return;\n"
    "    uint start_i = args[2];\n"
    "    uint v0, v1, v2;\n"
    "    if (p.indexed == 0u) {\n"
    "        uint last = p.src_verts - 1u;\n"
    "        v0 = min(start_i + rid * 3u, last);\n"
    "        v1 = min(v0 + 1u, last);\n"
    "        v2 = min(v0 + 2u, last);\n"
    "    } else {\n"
    "        int bv = as_type<int>(args[3]);\n"
    "        v0 = fetch_index(ib, start_i + rid * 3u, p.indexed, bv, p.src_verts);\n"
    "        v1 = fetch_index(ib, start_i + rid * 3u + 1u, p.indexed, bv, p.src_verts);\n"
    "        v2 = fetch_index(ib, start_i + rid * 3u + 2u, p.indexed, bv, p.src_verts);\n"
    "    }\n"
    "    uint s0 = v0 * p.stride;\n"
    "    uint s1 = v1 * p.stride;\n"
    "    uint s2 = v2 * p.stride;\n"
    "    uint right = 1u;\n"
    "    for (uint e = 0; e < p.elems_len; e++) {\n"
    "        uint k = p.elem_kind[e], off = p.elem_off[e], n = p.elem_n[e];\n"
    "        uint eb = elem_bytes(k);\n"
    "        if (k <= 1u && n >= 2u && off + 2u * eb <= p.stride) {\n"
    "            float2 q0 = float2(read_comp(src + s0 + off, k), read_comp(src + s0 + off + eb, k));\n"
    "            float2 q1 = float2(read_comp(src + s1 + off, k), read_comp(src + s1 + off + eb, k));\n"
    "            float2 q2 = float2(read_comp(src + s2 + off, k), read_comp(src + s2 + off + eb, k));\n"
    "            float d0 = abs(dot(q1 - q0, q2 - q0));\n"
    "            float d1 = abs(dot(q0 - q1, q2 - q1));\n"
    "            float d2 = abs(dot(q0 - q2, q1 - q2));\n"
    "            right = (d0 <= d1 && d0 <= d2) ? 0u : ((d1 <= d2) ? 1u : 2u);\n"
    "            break;\n"
    "        }\n"
    "    }\n"
    "    uint a = (right + 2u) % 3u, b = (right + 1u) % 3u;\n"
    "    uint sv[3] = { s0, s1, s2 };\n"
    "    uint map[6] = { 0u, 1u, 2u, a, b, a };\n"
    "    uint db = rid * 6u * p.stride;\n"
    "    for (uint slot = 0; slot < 6u; slot++) {\n"
    "        uint sp = sv[map[slot]], dp = db + slot * p.stride;\n"
    "        for (uint i = 0; i < p.stride; i++) dst[dp + i] = src[sp + i];\n"
    "    }\n"
    "    uint d5 = db + 5u * p.stride;\n"
    "    for (uint e = 0; e < p.elems_len; e++) {\n"
    "        uint k = p.elem_kind[e], off = p.elem_off[e], n = p.elem_n[e];\n"
    "        uint eb = elem_bytes(k);\n"
    "        uint inside = (off < p.stride) ? ((p.stride - off) / eb) : 0u;\n"
    "        uint cnt = min(n, inside);\n"
    "        for (uint c = 0; c < cnt; c++) {\n"
    "            uint co = off + c * eb;\n"
    "            float va = read_comp(src + sv[a] + co, k);\n"
    "            float vb = read_comp(src + sv[b] + co, k);\n"
    "            float vr = read_comp(src + sv[right] + co, k);\n"
    "            write_comp(dst + d5 + co, k, va + vb - vr);\n"
    "        }\n"
    "    }\n"
    "}\n"
    "kernel void rewrite_rect_indirect(device uint *args [[buffer(0)]], constant RectRewriteParams &rw [[buffer(1)]]) {\n"
    "    uint rects = min(args[0] / 3u, rw.max_rects);\n"
    "    args[0] = rects * 6u;\n"
    "    args[2] = 0u;\n"
    "    if (rw.is_indexed != 0u) args[3] = args[4];\n"
    "}\n";

struct rect_expand_params {
    uint32_t stride, max_rects, elems_len, indexed, src_verts;
    uint32_t elem_off[16], elem_kind[16], elem_n[16];
};
struct rect_rewrite_params { uint32_t max_rects, is_indexed; };

static id<MTLComputePipelineState> expand_rects_pipeline(int rewrite)
{
    static id<MTLComputePipelineState> made[2];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:EXPAND_RECTS_SOURCE] options:nil error:&e];
        static NSString *names[2] = {@"expand_rects_indirect", @"rewrite_rect_indirect"};
        for (int i = 0; i < 2; i++) {
            id<MTLFunction> f = [l newFunctionWithName:names[i]];
            made[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
            if (!made[i]) fprintf(stderr, "victory_metal: expand_rects[%d] failed: %s\n", i, e.localizedDescription.UTF8String ?: "?");
        }
    });
    return made[rewrite ? 1 : 0];
}

// Adapted from VIctory Metal 404 (49001f3c, 5e37c7ec). Replace floor(log2(top))
// with the float exponent, rebiasing by 16 - 127. Keep Zver's exp2, carry at
// 511.5 and unpack: replacing those changed output on M1 Max at boundaries.
OBJC
sh "$here/metal-contact-rays.sh"
cat <<'OBJC'
#define PACK_RGB9E5 \
    "static inline uint pack9995(float3 c) {\n" \
    "    c = clamp(c, 0.0f, 65408.0f);\n" \
    "    float top = max(c.x, max(c.y, c.z));\n" \
    "#ifdef FAST_RGB9E5\n" \
    "    int e = clamp(int((as_type<uint>(top) & 0x7fffffffu) >> 23) - 111, 0, 31);\n" \
    "#else\n" \
    "    int e = clamp(int(floor(log2(max(top, 1e-9f)))) + 16, 0, 31);\n" \
    "#endif\n" \
    "    float scale = exp2(float(24 - e));\n" \
    "    if (top * scale >= 511.5f) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }\n" \
    "    uint3 m = min(uint3(c * scale + 0.5f), uint3(511u));\n" \
    "    return m.x | (m.y << 9u) | (m.z << 18u) | (uint(e) << 27u);\n" \
    "}\n"

// Choose once at library creation. Leave all other compiler settings alone.
static id<MTLLibrary> rgb9_library(const char *source, const char *flag, MTLCompileOptions *options, NSError **error)
{
    NSString *program = [NSString stringWithUTF8String:source];
    const char *setting = getenv(flag);
    if (setting && !strcmp(setting, "1")) {
        NSError *why = nil;
        id<MTLLibrary> fast = [device newLibraryWithSource:[@"#define FAST_RGB9E5 1\n" stringByAppendingString:program]
                                                  options:options error:&why];
        if (fast) {
            fprintf(stderr, "victory_metal: %s active\n", flag);
            return fast;
        }
        fprintf(stderr, "victory_metal: %s failed, using standard pack: %s\n", flag, why.localizedDescription.UTF8String ?: "?");
    }
    return [device newLibraryWithSource:program options:options error:error];
}

// Compute kernels for VICTORY_AMBIENT=estimate. The default mirrors ambient_estimate_set.rs::SOURCE.
// AMBIENT_AREA adapts the cell coverage from WinMac v0.1.18 (62e2c02, GPL-3.0,
// tools/metal/bridge/ambient-source.h). Bound wide cells to 24 centred samples per
// axis. Keep the existing colour, per-texel luma limit and temporal behaviour.
static const char *AMBIENT_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "constant uint CX = 64u, CY = 36u, CELLS = 2304u, PX = 160u, PY = 90u, FLOOR_AT = 2u * 2304u + 1u;\n"
    "struct AmbientSet {\n"
    "    float level; float strength; float radius; float near_z;\n"
    "    float tan_y; float follow; float most; uint width;\n"
    "    uint height; uint flat; float air; uint slices;\n"
    "    float jump; float fresh; float dt; float held;\n"
    "    float mean_part; float turn; float least_part; float most_part;\n"
    "    float sky_gain; float sky_least; float sky_power; float floor_r;\n"
    "    float floor_g; float floor_b; uint sky_width; uint sky_height;\n"
    "    float reflect_least;\n"
    "};\n"
    "static inline float luma(float3 c) { return dot(c, float3(0.2126f, 0.7152f, 0.0722f)); }\n"
    "static inline float3 seen(texture2d<float, access::read> depth, int2 p, float2 size, float near_z, float tan_y) {\n"
    "    int2 c = clamp(p, int2(0, 0), int2(size) - 1);\n"
    "    float d = depth.read(uint2(c)).x;\n"
    "    float z = min(near_z / max(d, 1e-7f), 1000.0f);\n"
    "    float2 ndc = (float2(p) + 0.5f) / size * 2.0f - 1.0f;\n"
    "    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);\n"
    "}\n"
    "static inline float3 unpack9995(uint v) {\n"
    "    return float3(v & 511u, (v >> 9u) & 511u, (v >> 18u) & 511u) * exp2(float(v >> 27u) - 24.0f);\n"
    "}\n"
    PACK_RGB9E5
    "kernel void ambient_keep(device float4 *cells [[buffer(0)]], constant AmbientSet &s [[buffer(2)]],\n"
    "                         texture2d<float, access::read> radiance [[texture(1)]],\n"
    "#if AMBIENT_AREA\n"
    "                         uint lane [[thread_index_in_threadgroup]], uint2 size [[threads_per_threadgroup]],\n"
    "                         uint2 at [[threadgroup_position_in_grid]]) {\n"
    "#else\n"
    "                         uint2 at [[thread_position_in_grid]]) {\n"
    "#endif\n"
    "    if (at.x >= CX || at.y >= CY || !s.width || !s.height) return;\n"
    "    float3 sum = float3(0.0f);\n"
    "#if AMBIENT_AREA\n"
    "    uint2 dims = uint2(s.width, s.height), grid = uint2(CX, CY);\n"
    "    uint2 begin = at * dims / grid;\n"
    "    uint2 span = max((at + 1u) * dims / grid - begin, uint2(1u));\n"
    "    uint2 count = min(span, uint2(24u));\n"
    "    float divisor = float(count.x * count.y);\n"
    "    // One SIMD group per cell. Each texel belongs to exactly one lane.\n"
    "    for (uint i = lane; i < count.x * count.y; i += size.x) {\n"
    "            uint2 offset = uint2(i % count.x, i / count.x);\n"
    "            uint2 p = begin + select(offset, ((2u * offset + 1u) * span) / 48u, span > 24u);\n"
    "#else\n"
    "    float divisor = 25.0f;\n"
    "    for (uint y = 0; y < 5; y++)\n"
    "        for (uint x = 0; x < 5; x++) {\n"
    "            uint2 p = uint2((float2(at) + (float2(x, y) + 0.5f) / 5.0f) * float2(s.width, s.height) / float2(CX, CY));\n"
    "            p = min(p, uint2(s.width - 1, s.height - 1));\n"
    "#endif\n"
    "            float3 c = radiance.read(p).xyz;\n"
    "            bool sane = c.x >= 0.0f && c.y >= 0.0f && c.z >= 0.0f && c.x < 65100.0f && c.y < 65100.0f && c.z < 65100.0f;\n"
    "            if (!sane) c = float3(0.0f);\n"
    "            sum += c / max(1.0f, luma(c) / 20.0f);\n"
    "        }\n"
    "#if AMBIENT_AREA\n"
    "    sum = simd_sum(sum);\n"
    "    if (lane != 0) return;\n"
    "#endif\n"
    "    cells[at.y * CX + at.x] = float4(sum / divisor, 1.0f);\n"
    "}\n"
    "kernel void ambient_mean(device float4 *cells [[buffer(0)]], constant AmbientSet &s [[buffer(2)]],\n"
    "                         texture2d<float, access::read> sky [[texture(2)]]) {\n"
    "    float3 sum = float3(0.0f);\n"
    "    for (uint i = 0; i < CELLS; i++) sum += cells[i].xyz;\n"
    "    float4 was = cells[CELLS];\n"
    "    float3 mean = sum / float(CELLS);\n"
    "    float a = max(luma(mean), 1e-5f), b = max(luma(was.xyz), 1e-5f);\n"
    "    bool jumped = s.jump > 0.0f && max(a / b, b / a) > s.jump;\n"
    "    float age = 0.001f;\n"
    "    if (was.w > 0.0f && !jumped) { age = was.w + s.dt; mean = mix(was.xyz, mean, s.follow); }\n"
    "    cells[CELLS] = float4(mean, age);\n"
    "    float3 least_light = float3(s.floor_r, s.floor_g, s.floor_b);\n"
    "    float day = 1.0f;\n"
    "    if (s.sky_gain > 0.0f && s.sky_width > 0 && s.sky_height > 0) {\n"
    "        float3 all = float3(0.0f);\n"
    "        const uint N = 8u;\n"
    "        for (uint y = 0; y < N; y++)\n"
    "            for (uint x = 0; x < N; x++) {\n"
    "                uint2 sp = uint2((x * 2u + 1u) * s.sky_width / (N * 2u), (y * 2u + 1u) * s.sky_height / (N * 2u));\n"
    "                all += clamp(sky.read(sp).xyz, 0.0f, 8.0f);\n"
    "            }\n"
    "        float3 dome = all / float(N * N);\n"
    "        float m = luma(dome);\n"
    "        const float3 NIGHT = float3(0.6f, 0.75f, 1.0f);\n"
    "        float3 hue = mix(NIGHT, mix(float3(1.0f), dome / max(m, 1e-6f), 0.5f), saturate(m / 0.05f));\n"
    "        least_light = hue * (s.sky_gain * pow(max(m, 0.0f), s.sky_power) + s.sky_least);\n"
    "#if SEB_LAMP_CONTACT\n"
    "        // Match the stock R7 floor and fade out at the end of its night tint.\n"
    "        if (abs(s.sky_gain - 0.108f) < 1e-6f && s.sky_least == 0.05f && s.sky_power == 0.4f)\n"
    "            day = smoothstep(0.0f, 0.05f, m);\n"
    "#endif\n"
    "    }\n"
    "    cells[FLOOR_AT] = float4(least_light, day);\n"
    "}\n"
    "kernel void ambient_place(device float4 *cells [[buffer(0)]], constant AmbientSet &s [[buffer(2)]],\n"
    "                          texture2d<float, access::read> depth [[texture(1)]], uint2 at [[thread_position_in_grid]]) {\n"
    "    if (at.x >= CX || at.y >= CY) return;\n"
    "    float2 size = float2(s.width, s.height);\n"
    "    float3 p = seen(depth, int2((float2(at) + 0.5f) * size / float2(CX, CY)), size, s.near_z, s.tan_y);\n"
    "    cells[CELLS + 1u + at.y * CX + at.x] = float4(p, p.z * p.z);\n"
    "}\n"
    // VICTORY_METAL_AMBIENT_OPT (macros; none without it: the code as before): AMBIENT_DEPTH_CACHE, the gather keeps
    // its points' depth for the shading pass; AMBIENT_UNROLL, the cells' loop unrolled by 6 (2,304 = 6 x 384, same
    // order); AMBIENT_RECIP, its two divides as a reciprocal and a reciprocal square root; AMBIENT_SHADE, the same
    // in the shading pass. From the WinMac port (GPL-3.0).
    "kernel void ambient_gather(device const float4 *cells [[buffer(0)]], device float4 *points [[buffer(1)]],\n"
    "#if AMBIENT_DEPTH_CACHE\n"
    "                           device float *sample_z [[buffer(3)]],\n"
    "#endif\n"
    "                           constant AmbientSet &s [[buffer(2)]], texture2d<float, access::read> depth [[texture(1)]],\n"
    "                           uint2 at [[thread_position_in_grid]]) {\n"
    "    if (at.x >= PX || at.y >= PY) return;\n"
    "    float2 size = float2(s.width, s.height);\n"
    "    float3 p = seen(depth, int2((float2(at) + 0.5f) * size / float2(PX, PY)), size, s.near_z, s.tan_y);\n"
    "#if AMBIENT_DEPTH_CACHE\n"
    "    sample_z[at.y * PX + at.x] = p.z;\n"
    "#endif\n"
    "    float r2 = 0.25f + 0.0025f * p.z * p.z;\n"
    "    float whole = 0.0f;\n"
    "    float3 toward = float3(0.0f), light = float3(0.0f), red = float3(0.0f), green = float3(0.0f), blue = float3(0.0f);\n"
    "#if AMBIENT_UNROLL\n"
    "#pragma clang loop unroll_count(6)\n"
    "#endif\n"
    "    for (uint i = 0; i < CELLS; i++) {\n"
    "        float4 c = cells[CELLS + 1u + i];\n"
    "        float3 L = cells[i].xyz;\n"
    "        float3 d = c.xyz - p;\n"
    "        float dd = dot(d, d);\n"
    "#if AMBIENT_RECIP\n"
    "        float w = c.w * fast::divide(1.0f, dd + r2);\n"
    "        float3 dir = d * rsqrt(dd + 0.25f * r2);\n"
    "#else\n"
    "        float w = c.w / (dd + r2);\n"
    "        float3 dir = d / sqrt(dd + 0.25f * r2);\n"
    "#endif\n"
    "        whole += w; toward += w * dir; light += w * L;\n"
    "        red += w * L.x * dir; green += w * L.y * dir; blue += w * L.z * dir;\n"
    "    }\n"
    "    whole = max(whole, 1e-6f); light /= whole; toward /= whole;\n"
    "    uint at0 = (at.y * PX + at.x) * 3u;\n"
    "    points[at0]      = float4(red / whole - light.x * toward, light.x);\n"
    "    points[at0 + 1u] = float4(green / whole - light.y * toward, light.y);\n"
    "    points[at0 + 2u] = float4(blue / whole - light.z * toward, light.z);\n"
    "}\n"
    "kernel void ambient_raise(device const float4 *cells [[buffer(0)]], device const float4 *points [[buffer(1)]],\n"
    "#if AMBIENT_DEPTH_CACHE\n"
    "                          device const float *sample_z [[buffer(3)]],\n"
    "#endif\n"
    "                          constant AmbientSet &s [[buffer(2)]], texture2d<uint, access::read_write> light [[texture(0)]],\n"
    "#if SEB_LAMP_CONTACT\n"
    "                          uint2 block [[threadgroup_position_in_grid]], uint2 extent [[threads_per_threadgroup]],\n"
    "#endif\n"
    "                          texture2d<float, access::read> depth [[texture(1)]], uint2 at [[thread_position_in_grid]]) {\n"
    "#if SEB_LAMP_CONTACT\n"
    "    threadgroup float openings[64];\n"
    "    // The condition is uniform per group. A partial group never reaches the barrier.\n"
    "    const float4 base = cells[FLOOR_AT];\n"
    "    bool night = base.w < 1.0f && s.flat == 0u && s.strength > 0.0f &&\n"
    "                 all(extent == uint2(8u)) && all((block + 1u) * 8u <= uint2(s.width, s.height));\n"
    "    float floor_open = 1.0f;\n"
    "#endif\n"
    "    if (at.x >= s.width || at.y >= s.height) return;\n"
    "    float2 size = float2(s.width, s.height);\n"
    "    int2 p = int2(at);\n"
    "    float4 around = cells[CELLS];\n"
    "    float3 found = around.xyz * s.level;\n"
    "    float open = 1.0f;\n"
    "    if (s.flat == 0u) {\n"
    "        float3 c = seen(depth, p, size, s.near_z, s.tan_y);\n"
    "        float3 l = seen(depth, p + int2(-1, 0), size, s.near_z, s.tan_y);\n"
    "        float3 r = seen(depth, p + int2(1, 0), size, s.near_z, s.tan_y);\n"
    "        float3 u = seen(depth, p + int2(0, -1), size, s.near_z, s.tan_y);\n"
    "        float3 d = seen(depth, p + int2(0, 1), size, s.near_z, s.tan_y);\n"
    "        float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;\n"
    "        float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;\n"
    "        float3 n = normalize(cross(dy, dx) + float3(0.0f, 0.0f, -1e-9f));\n"
    "        if (dot(n, c) > 0.0f) n = -n;\n"
    "        float px = min(s.radius * size.y / (2.0f * s.tan_y * c.z), 128.0f);\n"
    "        float noise = fract(52.9829189f * fract(dot(float2(p), float2(0.06711056f, 0.00583715f))));\n"
    "        if (s.strength > 0.0f && px >= 1.5f && c.z < 400.0f) {\n"
    "            float shut = 0.0f;\n"
    "#if AMBIENT_SHADE\n"
    "            float2 invSize = 1.0f / size;\n"
    "            float xScale = s.tan_y * size.x / size.y;\n"
    "            float invRadius2 = 1.0f / (s.radius * s.radius);\n"
    "#endif\n"
    "            const int N = 12;\n"
    "            for (int i = 0; i < N; i++) {\n"
    "                float a = float(i) * 2.399963f + noise * 6.2831853f;\n"
    "                float2 o = float2(cos(a), sin(a)) * (sqrt((float(i) + 0.5f) / float(N)) * px);\n"
    "#if AMBIENT_SHADE\n"
    "                int2 q = p + int2(round(o));\n"
    "                float raw = depth.read(uint2(clamp(q, int2(0), int2(size) - 1))).x;\n"
    "                float z = min(fast::divide(s.near_z, max(raw, 1e-7f)), 1000.0f);\n"
    "                float2 ndc = (float2(q) + 0.5f) * invSize * 2.0f - 1.0f;\n"
    "                float3 v = float3(ndc.x * xScale * z, -ndc.y * s.tan_y * z, z) - c;\n"
    "#else\n"
    "                float3 v = seen(depth, p + int2(round(o)), size, s.near_z, s.tan_y) - c;\n"
    "#endif\n"
    "                float vv = dot(v, v);\n"
    "                float over = dot(v, n) - 0.004f * c.z - 0.005f;\n"
    "#if AMBIENT_SHADE\n"
    "                shut += max(over, 0.0f) * rsqrt(vv + 1e-6f) * saturate(1.0f - vv * invRadius2);\n"
    "#else\n"
    "                shut += max(over, 0.0f) / sqrt(vv + 1e-6f) * saturate(1.0f - vv / (s.radius * s.radius));\n"
    "#endif\n"
    "            }\n"
    "            open = saturate(1.0f - s.strength * 2.0f * shut / float(N));\n"
    "        }\n"
    "#if SEB_LAMP_CONTACT\n"
    "        if (night) {\n"
    "            // Reuse the four depths above. Reduce phase noise in the artificial\n"
    "            // ambient floor only and reject edges between unrelated surfaces.\n"
    "            uint2 lane = at & 7u;\n"
    "            uint i = lane.x + lane.y * 8u;\n"
    "            openings[i] = open;\n"
    "            threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "            bool4 inside = bool4(lane.x > 0u, lane.x < 7u, lane.y > 0u, lane.y < 7u);\n"
    "            float4 dz = abs(float4(l.z, r.z, u.z, d.z) - c.z);\n"
    "            float4 weights = select(float4(0.0f), saturate(1.25f - dz / min(0.08f, 0.015f * c.z + 0.005f)), inside);\n"
    "            float4 nearby = float4(openings[(i + 63u) & 63u], openings[(i + 1u) & 63u],\n"
    "                                   openings[(i + 56u) & 63u], openings[(i + 8u) & 63u]);\n"
    "            float mean = (1.5f * open + dot(weights, nearby)) / (1.5f + dot(weights, float4(1.0f)));\n"
    "            float stable = mean * (0.65f + 0.35f * mean);\n"
    "            stable = clamp(stable, open - 0.15f, min(open + 0.15f, 1.25f * open));\n"
    "            floor_open = mix(stable, open, base.w);\n"
    "        }\n"
    "#endif\n"
    "        float2 g = (float2(p) + 0.5f) / size * float2(PX, PY) - 0.5f + (noise - 0.5f) * 0.5f;\n"
    "        int2 g0 = int2(floor(g));\n"
    "        float2 f = g - float2(g0);\n"
    "        float4 sr = float4(0.0f), sg = float4(0.0f), sb = float4(0.0f);\n"
    "#if AMBIENT_SHADE\n"
    "        float invZ = 1.0f / c.z;\n"
    "#endif\n"
    "        float sum = 0.0f;\n"
    "        for (int k = 0; k < 4; k++) {\n"
    "            int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX - 1, PY - 1));\n"
    "#if AMBIENT_DEPTH_CACHE\n"
    "            float z = sample_z[uint(q.y) * PX + uint(q.x)];\n"
    "#else\n"
    "            float z = seen(depth, int2((float2(q) + 0.5f) * size / float2(PX, PY)), size, s.near_z, s.tan_y).z;\n"
    "#endif\n"
    "            float bx = (k & 1) != 0 ? f.x : 1.0f - f.x;\n"
    "            float by = (k >> 1) != 0 ? f.y : 1.0f - f.y;\n"
    "#if AMBIENT_SHADE\n"
    "            float w = fast::divide(bx * by + 1e-3f, 0.02f + abs(z - c.z) * invZ);\n"
    "#else\n"
    "            float w = (bx * by + 1e-3f) / (0.02f + abs(z - c.z) / c.z);\n"
    "#endif\n"
    "            uint at0 = uint(q.y * int(PX) + q.x) * 3u;\n"
    "            sr += w * points[at0]; sg += w * points[at0 + 1u]; sb += w * points[at0 + 2u]; sum += w;\n"
    "        }\n"
    "#if AMBIENT_SHADE\n"
    "        float invSum = 1.0f / sum;\n"
    "        float3 all = float3(sr.w, sg.w, sb.w) * invSum;\n"
    "        float3 lit = all + s.turn * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) * invSum;\n"
    "#else\n"
    "        float3 all = float3(sr.w, sg.w, sb.w) / sum;\n"
    "        float3 lit = all + s.turn * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;\n"
    "#endif\n"
    "        lit = clamp(lit, s.least_part * all, s.most_part * all);\n"
    "        found = mix(lit, around.xyz, s.mean_part) * s.level;\n"
    "    }\n"
    "#if SEB_LAMP_CONTACT\n"
    "    // The measured part keeps its own occlusion. Only missing light\n"
    "    // contributed by the artificial floor gets the filtered contact term.\n"
    "    if (night) found = found * open + max(base.xyz - found, float3(0.0f)) * floor_open;\n"
    "    else\n"
    "#endif\n"
    "    found = max(found * open, cells[FLOOR_AT].xyz * open);\n"
    "    float3 written = found;\n"
    "    if (s.most > 0.0f) {\n"
    "        float3 was = unpack9995(light.read(at).x);\n"
    "        float bound = s.most;\n"
    "        if (s.fresh > 0.0f) bound = mix(1.0f, s.most, saturate(around.w / s.fresh));\n"
    "        float top = max(luma(found) * bound, 1e-6f);\n"
    "        was *= min(1.0f, top / max(luma(was), 1e-6f));\n"
    "        written = max(was, found);\n"
    "    }\n"
    "    light.write(uint4(pack9995(written), 0u, 0u, 0u), at);\n"
    "}\n"
    "kernel void ambient_air(device const float4 *cells [[buffer(0)]], device const float4 *points [[buffer(1)]],\n"
    "                        constant AmbientSet &s [[buffer(2)]], texture3d<float, access::read_write> scattered [[texture(0)]],\n"
    "                        uint3 at [[thread_position_in_grid]]) {\n"
    "    if (at.x >= s.width || at.y >= s.height || at.z >= s.slices) return;\n"
    "    uint2 q = min(uint2((float2(at.xy) + 0.5f) / float2(s.width, s.height) * float2(PX, PY)), uint2(PX - 1u, PY - 1u));\n"
    "    uint at0 = (q.y * PX + q.x) * 3u;\n"
    "    float3 seen_there = float3(points[at0].w, points[at0 + 1u].w, points[at0 + 2u].w);\n"
    "    float away = float(at.z) / float(s.slices);\n"
    "    float cap = s.air * max(mix(luma(cells[CELLS].xyz), luma(seen_there), away), luma(cells[FLOOR_AT].xyz));\n"
    "    float4 c = scattered.read(at);\n"
    "    float has = luma(c.xyz);\n"
    "    if (has > cap) scattered.write(float4(c.xyz * (cap / has), c.w), at);\n"
    "}\n"
    "kernel void ambient_hold(device const float4 *cells [[buffer(0)]], device const float4 *points [[buffer(1)]],\n"
    "                         constant AmbientSet &s [[buffer(2)]], texture2d<uint, access::read_write> light [[texture(0)]],\n"
    "                         uint2 at [[thread_position_in_grid]]) {\n"
    "    if (at.x >= s.width || at.y >= s.height) return;\n"
    "    uint2 q = min(uint2((float2(at) + 0.5f) / float2(s.width, s.height) * float2(PX, PY)), uint2(PX - 1u, PY - 1u));\n"
    "    uint at0 = (q.y * PX + q.x) * 3u;\n"
    "    float3 seen_there = float3(points[at0].w, points[at0 + 1u].w, points[at0 + 2u].w);\n"
    "    float cap = max(luma(mix(seen_there, cells[CELLS].xyz, s.mean_part)) * s.level, luma(cells[FLOOR_AT].xyz)) * s.held;\n"
    "    float3 there = unpack9995(light.read(at).x);\n"
    "    float has = luma(there);\n"
    "    if (has > cap) {\n"
    "        light.write(uint4(pack9995(there * (cap / has)), 0u, 0u, 0u), at);\n"
    "    } else if (s.reflect_least > 0.0f) {\n"
    "        float3 around = mix(seen_there, cells[CELLS].xyz, s.mean_part) * s.level;\n"
    "        if (luma(around) < luma(cells[FLOOR_AT].xyz)) around = cells[FLOOR_AT].xyz;\n"
    "        float3 least = around * s.reflect_least;\n"
    "        if (has < luma(least)) light.write(uint4(pack9995(least), 0u, 0u, 0u), at);\n"
    "    }\n"
    "}\n";

// VICTORY_METAL_AMBIENT_OPT=<recip,shade,unroll,large,depth,g84,area or all> (off by default; VICTORY_AMBIENT=estimate's
// kernels): recip, shade, unroll, depth: the macros of AMBIENT_SOURCE (depth: the gather keeps its points' depth in
// `ambient_depth` and the shading pass right after it reads them there); large: the shading pass in 32x32 groups
// (where the pipeline allows 1024 threads); g84: the gather in 8x4 groups, not 8x2 (16 threads: half a SIMD). The
// first five and area from the WinMac port (GPL-3.0). Area averages the whole radiance cell up to 24x24. Read once.
enum { AO_RECIP = 1, AO_SHADE = 2, AO_UNROLL = 4, AO_LARGE = 8, AO_DEPTH = 16, AO_G84 = 32, AO_AREA = 64 };
static int light_every(void);
static unsigned ambient_opt(void)
{
    static int v = -1;
    if (v < 0) {
        const char *e = getenv("VICTORY_METAL_AMBIENT_OPT");
        unsigned bits = 0;
        if (e && *e) {
            static const char *const names[] = {"recip", "shade", "unroll", "large", "depth", "g84", "area"};
            if (strcmp(e, "all") == 0) bits = 127;
            else
                for (int i = 0; i < 7; i++) {
                    const char *at = strstr(e, names[i]);
                    const size_t n = strlen(names[i]);
                    if (at && (at == e || at[-1] == ',') && (at[n] == 0 || at[n] == ',')) bits |= 1u << i;
                }
        }
        // (VICTORY_METAL_LIGHT_EVERY=2 weighs a frame's points by the depth they were gathered at: kept in every
        // frame, so that the halves of its A/B differ by the gathering alone.)
        if (light_every()) bits |= AO_DEPTH;
        v = (int)bits;
    }
    return (unsigned)v;
}
// The area variant uses one SIMD group per cell. A refused variant must
// retain the scalar grid supplied in the stream, even with AO_AREA set.
static void ambient_keep_grid(MTLSize *groups, MTLSize *threads)
{
    if (ambient_area_width) {
        *groups = MTLSizeMake(64, 36, 1);
        *threads = MTLSizeMake(ambient_area_width, 1, 1);
    }
}
static id<MTLComputePipelineState> ambient_pipeline(u64 pass)
{
    static id<MTLComputePipelineState> made[7];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        ambient_cells = [device newBufferWithLength:(2 * 2304 + 2) * 16 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
        ambient_points = [device newBufferWithLength:160 * 90 * 48 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
        if (ambient_cells) memset(ambient_cells.contents, 0, ambient_cells.length);
        if (ambient_points) memset(ambient_points.contents, 0, ambient_points.length);
        NSError *e = nil;
        unsigned opt = ambient_opt();
        MTLCompileOptions *co = nil;
        const char *contact = getenv("VICTORY_METAL_NIGHT_CONTACT");
        const int requested = contact && !strcmp(contact, "1");
        int useContact = requested;
        static NSString *names[7] = {@"ambient_keep", @"ambient_mean", @"ambient_place", @"ambient_gather", @"ambient_raise", @"ambient_air", @"ambient_hold"};
        // At most two attempts per sampler. Keep the floor writer, reader
        // and cached reader on the same variant after a compile or link failure.
        for (;;) {
            e = nil;
            co = nil;
            if (useContact || (opt & (AO_RECIP | AO_SHADE | AO_UNROLL | AO_AREA))) {
                co = [MTLCompileOptions new];
                co.preprocessorMacros = @{@"AMBIENT_RECIP": @((opt & AO_RECIP) ? 1 : 0), @"AMBIENT_SHADE": @((opt & AO_SHADE) ? 1 : 0),
                                          @"AMBIENT_UNROLL": @((opt & AO_UNROLL) ? 1 : 0), @"AMBIENT_AREA": @((opt & AO_AREA) ? 1 : 0),
                                          @"SEB_LAMP_CONTACT": @(useContact)};
            }
            id<MTLLibrary> l = rgb9_library(AMBIENT_SOURCE, "VICTORY_AMBIENT_FAST_PACK", co, &e);
            if (!l) fprintf(stderr, "victory_metal: ambient library failed: %s\n", e.localizedDescription.UTF8String ?: "?");
            for (int i = 0; i < 7; i++) {
                id<MTLFunction> f = [l newFunctionWithName:names[i]];
                made[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
                if (l && !made[i]) fprintf(stderr, "victory_metal: ambient[%d] failed: %s\n", i, e.localizedDescription.UTF8String ?: "?");
            }
            if (useContact && (!made[1] || !made[4])) {
                fprintf(stderr, "victory_metal: retrying ambient light without night contact\n");
                useContact = 0;
                continue;
            }
            if (opt & AO_AREA) {
                const NSUInteger width = made[0].threadExecutionWidth;
                if (!width || width > made[0].maxTotalThreadsPerThreadgroup) {
                    fprintf(stderr, "victory_metal: area sampling unavailable, retrying scalar sampling\n");
                    opt &= ~AO_AREA;
                    useContact = requested;
                    continue;
                }
                ambient_area_width = width;
            }
            break;
        }
        if ((opt & AO_LARGE) && made[4]) ambient_large_groups = made[4].maxTotalThreadsPerThreadgroup >= 1024;
        if ((opt & AO_DEPTH) && made[3] && made[4]) {
            MTLCompileOptions *cc = [MTLCompileOptions new];
            NSMutableDictionary *macros = co ? [co.preprocessorMacros mutableCopy] : [NSMutableDictionary dictionary];
            macros[@"AMBIENT_DEPTH_CACHE"] = @1;
            cc.preprocessorMacros = macros;
            id<MTLLibrary> cached = rgb9_library(AMBIENT_SOURCE, "VICTORY_AMBIENT_FAST_PACK", cc, &e);
            id<MTLFunction> gather = [cached newFunctionWithName:names[3]];
            id<MTLFunction> raise = [cached newFunctionWithName:names[4]];
            if (gather && raise) {
                ambient_cached_gather = [device newComputePipelineStateWithFunction:gather error:&e];
                ambient_cached_raise = [device newComputePipelineStateWithFunction:raise error:&e];
                if (ambient_cached_gather && ambient_cached_raise &&
                    (!ambient_large_groups || ambient_cached_raise.maxTotalThreadsPerThreadgroup >= 1024))
                    ambient_depth = [device newBufferWithLength:160 * 90 * sizeof(float) options:MTLResourceStorageModePrivate];
            }
            if (!ambient_depth) fprintf(stderr, "victory_metal: VICTORY_METAL_AMBIENT_OPT: no depth cache, the passes as before\n");
        }
        if (opt)
            fprintf(stderr, "victory_metal: VICTORY_METAL_AMBIENT_OPT:%s%s%s%s%s%s%s\n", (opt & AO_RECIP) ? " recip" : "",
                    (opt & AO_SHADE) ? " shade" : "", (opt & AO_UNROLL) ? " unroll" : "",
                    ambient_large_groups ? " large (shading 32x32)" : (opt & AO_LARGE) ? " large refused (8x8)" : "",
                    ambient_depth ? " depth (cache)" : "", (opt & AO_G84) ? " g84 (gather 8x4)" : "",
                    (opt & AO_AREA) ? " area" : "");
    });
    return pass < 7 ? made[pass] : nil;
}

// VICTORY_METAL_UPSCALER=metalfx (K_UPSCALE): MetalFX's temporal upscaler in place of the title's FidelityFX one, then
// a sharpening pass from the upscaler's picture (RGBA16Float) into the title's output. The sharpening is AMD's RCAS with the taps
// taken through a hue-preserving Reinhard curve for linear HDR, as vodka-macos has it (mathiash98/vodka-macos e64c6ae,
// crates/larp-gpu/src/sharpen.rs, GPL-3). up_made: what the upscaler was made for (colour size, output size, the four
// formats, exposure found by itself, input content sizes). Command buffers do not retain what they use, so an
// upscaler and its pictures are retired by serial when their size or format changes.
// Making an upscaler takes seconds (about 4 on an M1 Max under Rosetta), so it is made on another thread (up_state: 0
// none asked for, 1 being made, 2 made, 3 refused; up_lock guards these); until it is there, and if MetalFX
// refuses, the title's picture is enlarged by a plain bilinear pass, so the output is always written.
static id<MTLFXTemporalScaler> up_scaler;
static id<MTLTexture> up_scratch;
static u64 up_made[10], up_ticket;
static int up_content, up_state;
// UPSCALE_HISTORY_BEGIN
// One temporal history for the title queue. State changes only under submit_lock.
struct upscale_history {
    u64 at_ns, present, context;
    const void *scaler;
};
static int upscale_discontinuity(struct upscale_history *history, u64 now, u64 frame, u64 context,
                                 const void *scaler, int cut)
{
    // A missing upscale can mean a skipped world frame or a different
    // render path. A second encode within one present is still contiguous.
    int restart = cut || !history->at_ns || history->context != context || history->scaler != scaler ||
                  frame - history->present > 1 || now - history->at_ns >= 500000000ull;
    *history = (struct upscale_history){now, frame, context, scaler};
    return restart;
}
// UPSCALE_HISTORY_END
static struct upscale_history up_previous;
// An upscale without a picture is not a valid input for the next pair.
static void missing_picture_locked(void)
{
    memset(&fg_pin, 0, sizeof fg_pin);
    fg_road_slot = fg_mfx_last = -1;
    up_previous = (struct upscale_history){0};
}
static os_unfair_lock up_lock = OS_UNFAIR_LOCK_INIT;

// VICTORY_METALFX_CLEAN_INPUT=1 (optional) clears negative and nonfinite RGB before
// MetalFX can accumulate colored fringes. Preserve alpha and all nonnegative finite
// half values. With WIRES or DITHER the existing pass handles the clamp too.
// Adapted from Animacustoms/ZverDVD_M1_Max 0.5.0 bbe5132db8d2c7c3aebcc22ab839a237bacfd1b8
// and 42cc5bea41b68ebb0100596ba71b894542db0b22. WinMac 72c1ccb, 97d3794, 722b6dd,
// 29ce1ba and 7a35ca2 by Julian and dartersfloss (GPL-3.0).
static id<MTLTexture> up_clean;
static const char *UPSCALE_CLEAN_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "kernel void upscale_clean(texture2d<half, access::read> color [[texture(0)]],\n"
    "                          texture2d<half, access::write> dst [[texture(1)]],\n"
    "                          uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x >= dst.get_width() || p.y >= dst.get_height()) return;\n"
    "    ushort4 bits = as_type<ushort4>(color.read(p));\n"
    "    bits.rgb = select(ushort3(0), bits.rgb, bits.rgb < ushort3(0x7c00));\n"
    "    dst.write(as_type<half4>(bits), p);\n"
    "}\n";
// VICTORY_UPSCALE_DUMP=<folder> (a diagnostic, off by default): once <folder>/go is there, the exact inputs of the next
// VICTORY_UPSCALE_DUMP_N (48) upscalings are written (a new go asks for as many again, 480 at most in all), so that
// changes before and after the upscaler can be tried on the same frames outside the game. 256 bytes of header (UPD1:
// magic, version, number, constants, the 20 constants, then width, height, format, row and offset of each picture),
// then the rows of the colour, the depth (as floats), the motion vectors and the sharpened picture.
struct up_dump_head { uint32_t magic, version, number, constants, uc[20]; struct { uint32_t w, h, format, row; u64 at; } t[4]; u64 pad[8]; };
_Static_assert(sizeof(struct up_dump_head) == 256, "UPD1 header");
static u64 up_number;
static const char *up_dump_next(void)
{
    static const char *dir; static int once, armed, each, count;
    if (!once) {
        dir = getenv("VICTORY_UPSCALE_DUMP");
        const char *n = getenv("VICTORY_UPSCALE_DUMP_N");
        each = n && atoi(n) > 0 ? atoi(n) : 48;
        once = 1;
    }
    if (!dir || !*dir || count >= 480) return NULL;
    if (!armed) {
        char go[1024];
        if (snprintf(go, sizeof go, "%s/go", dir) >= (int)sizeof go || unlink(go)) return NULL;
        armed = each;
    }
    armed--;
    count++;
    return dir;
}
static int upscale_clean_on(void)
{
    static int on = -1;
    if (on < 0) { const char *v = getenv("VICTORY_METALFX_CLEAN_INPUT"); on = v && strcmp(v, "1") == 0; }
    return on;
}
static id<MTLComputePipelineState> upscale_clean_pipeline(void)
{
    static id<MTLComputePipelineState> made;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        MTLCompileOptions *co = [MTLCompileOptions new];
        co.fastMathEnabled = NO;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:UPSCALE_CLEAN_SOURCE] options:co error:&e];
        id<MTLFunction> f = [l newFunctionWithName:@"upscale_clean"];
        made = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
        fprintf(stderr, "victory_metal: VICTORY_METALFX_CLEAN_INPUT=1: %s\n",
                made ? "the upscaler's picture is made finite and not negative first" : (e.localizedDescription.UTF8String ?: "?"));
    });
    return made;
}
// VICTORY_METALFX_WIRES=1 and VICTORY_METALFX_DITHER=1 (off by default): what the title draws in dots for its own upscaler
// to average is made whole before MetalFX takes the picture, which keeps the dots. WIRES: wires, masts and fences' rails
// are drawn a pixel wide or more, with a part of their pixels dropped by a noise that has 8 places in turn: a wire became
// a string of beads. The points left lie on a line; the line is drawn, each pixel with its share of it. DITHER: the edges
// of the sun's shadows are a checkerboard that changes places every frame: they became combs and dots, on the road under
// trees and along every seam and trim of a car; each such pixel gives back half of its step.
// One pass over the picture, which also makes the copies of depth and motion the frame generator needs (three blits
// before; they stay when the pass cannot run), then one over the few hundred tiles that hold something thin. The place of
// the noise is not guessed: the wires vote for it (UPSCALE_TIDY_SOURCE: args 8..15), and until it is known none is redrawn.
static const char *UPSCALE_TIDY_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "// The title's picture before the upscaler. Two of its ways to draw less than a pixel, or a soft edge, leave dots that its own upscaler averages away and MetalFX keeps:\n"
    "// the edges of the sun's shadows, a checkerboard that changes places every frame; and wires and masts, drawn a pixel wide or more with a part of their pixels dropped by noise.\n"
    "static inline half4 tidy_color(half4 value) {\n"
    "#if CLAMP_INPUT\n"
    "    ushort4 bits = as_type<ushort4>(value);\n"
    "    bits.rgb = select(ushort3(0), bits.rgb, bits.rgb < ushort3(0x7c00));\n"
    "    return as_type<half4>(bits);\n"
    "#else\n"
    "    return value;\n"
    "#endif\n"
    "}\n"
    "struct CleanSet { uint w, h, number, offset, wires, dither, seats, pad; };\n"
    "#define CLEAN_NEAR 0.06f\n"
    "#define CLEAN_Z 256.0f\n"
    "// The title's noise at a pixel, in one of the 8 places of its cycle: a wire's pixel is drawn where its opacity is above it.\n"
    "static float clean_noise(int2 p, uint place) { const float2 q = float2(p)+0.5f+5.588238f*float(place+9u); return fract(52.9829189f*fract(0.06711056f*q.x+0.00583715f*q.y)); }\n"
    "constexpr sampler CLEAN_AT(coord::normalized, address::clamp_to_edge, filter::nearest);\n"
    "#define CLEAN_LOG(c) log(max(dot((c), half3(0.2126h, 0.7152h, 0.0722h)), 1e-4h))\n"
    "// 1. Every pixel. Light, dark, light, dark, light over five pixels of one surface, up or across, gives back half of its step, unless the pixels to both sides go up and down\n"
    "// with it: that is a groove, a slat or a line. On the way the frame's depth and motion are copied for the frame generator (not with NO_COPIES), and the tiles that hold a few\n"
    "// thin points before something far are listed for the wires (args: 0..2 the size of their pass, 3 the count, 4 the count of the frame before, 8..15 the votes).\n"
    "kernel void clean_all(texture2d<half, access::read> color [[texture(0)]], depth2d<float, access::sample> depth [[texture(1)]], texture2d<half, access::write> out [[texture(3)]],\n"
    "#ifndef NO_COPIES\n"
    "                      texture2d<half, access::read> motion [[texture(2)]], texture2d<float, access::write> depth2 [[texture(4)]], texture2d<half, access::write> motion2 [[texture(5)]],\n"
    "#endif\n"
    "                      constant CleanSet &k [[buffer(0)]], device atomic_uint *args [[buffer(1)]], device ushort2 *tiles [[buffer(2)]],\n"
    "                      uint2 id [[thread_position_in_grid]], uint2 lane [[thread_position_in_threadgroup]], uint2 group [[threadgroup_position_in_grid]], uint li [[thread_index_in_threadgroup]])\n"
    "{\n"
    "    threadgroup half l[144]; threadgroup float z[256]; threadgroup atomic_uint points; // (l: 12x12, the light of the tile and 2 round it; z: 16x16, 4 round it)\n"
    "    if (li == 0u) atomic_store_explicit(&points, 0u, memory_order_relaxed);\n"
    "    const int2 at = int2(group)*8, top = int2(k.w, k.h)-1;\n"
    "    { const int2 o = int2(lane)*2; const float4 g = depth.gather(CLEAN_AT, (float2(at-4+o)+1.0f)/float2(k.w, k.h)); const int b = o.y*16+o.x; z[b] = g.w; z[b+1] = g.z; z[b+16] = g.x; z[b+17] = g.y; }\n"
    "    half4 whole = tidy_color(color.read(uint2(min(int2(id), top))));\n"
    "    l[(int(lane.y)+2)*12+int(lane.x)+2] = CLEAN_LOG(whole.rgb);\n"
    "    for (int i = int(li); i < 80; i += 64) {\n"
    "        const int2 o = i < 48 ? int2(i % 12, i < 24 ? i/12 : 8+i/12) : int2(((i-48) & 3)+(((i-48) & 2) != 0 ? 8 : 0), 2+(i-48)/4);\n"
    "        l[o.y*12+o.x] = CLEAN_LOG(tidy_color(color.read(uint2(clamp(at-2+o, int2(0), top)))).rgb);\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    const int c = (int(lane.y)+4)*16+int(lane.x)+4, e = (int(lane.y)+2)*12+int(lane.x)+2; const float zc = z[c];\n"
    "#ifndef NO_COPIES\n"
    "    depth2.write(float4(zc, 0.0f, 0.0f, 0.0f), id); motion2.write(motion.read(id), id);\n"
    "#endif\n"
    "    if (zc > 0.0f && k.dither != 0u) {\n"
    "        const half e0 = l[e]; half best = 0.0h, give = 0.0h;\n"
    "        for (int a = 0; a < 2; ++a) {\n"
    "            const int f = a == 0 ? 12 : 1, g = 13-f, d = a == 0 ? 16 : 1;\n"
    "            const half lp = l[e+f], lm = l[e-f], t0 = e0-0.5h*(lm+lp), tp = lp-0.5h*(e0+l[e+2*f]), tm = lm-0.5h*(e0+l[e-2*f]), least = min(abs(t0), min(abs(tp), abs(tm)));\n"
    "            if (least <= 0.16h || t0*tp >= 0.0h || t0*tm >= 0.0h) continue;\n"
    "            const half s0 = t0 > 0.0h ? 1.0h : -1.0h;\n"
    "            if (min(s0*(l[e+g]-0.5h*(l[e+g+f]+l[e+g-f])), s0*(l[e-g]-0.5h*(l[e-g+f]+l[e-g-f]))) > 0.25h*abs(t0)) continue;\n"
    "            const float zp = z[c+d], zm = z[c-d];\n"
    "            if (abs(zp+zm-2.0f*zc) > 0.01f*zc || abs(zp-zm) > 0.12f*zc || abs(z[c+2*d]-2.0f*zp+zc) > 0.02f*zc || abs(z[c-2*d]-2.0f*zm+zc) > 0.02f*zc) continue;\n"
    "            const half most = max(abs(t0), max(abs(tp), abs(tm))), sure = smoothstep(0.16h, 0.32h, least)*smoothstep(0.45h, 0.70h, least/most);\n"
    "            if (sure*least > best) { best = sure*least; give = sure*t0; }\n"
    "        }\n"
    "        if (give != 0.0h) whole.rgb *= exp(-0.5h*give);\n"
    "    }\n"
    "    if (all(id < uint2(k.w, k.h))) out.write(tidy_color(whole), id);\n"
    "    if (k.wires == 0u) return;\n"
    "    // Something thin: what lies three pixels off on both sides is far behind it (the tile, and a ring of one pixel round it). Points the noise would have dropped are no wire's.\n"
    "    uint slim = 0u; int2 q = int2(id);\n"
    "    for (int j = 0; j < 2; ++j) {\n"
    "        int b = c;\n"
    "        if (j == 1) { if (li >= 36u) break; const int i = int(li); b = i < 10 ? 3*16+3+i : i < 20 ? 12*16+3+i-10 : i < 28 ? (4+i-20)*16+3 : (4+i-28)*16+12; q = at-4+int2(b & 15, b >> 4); }\n"
    "        const float zb = z[b], far = zb*0.93f;\n"
    "        if (zb > 0.0f && (max(z[b+48], z[b-48]) < far || max(z[b+3], z[b-3]) < far || max(z[b+51], z[b-51]) < far || max(z[b+45], z[b-45]) < far))\n"
    "            slim += clean_noise(q, (k.number+k.offset) & 7u) > 0.85f ? 65537u : 1u;\n"
    "    }\n"
    "    if (slim) atomic_fetch_add_explicit(&points, slim, memory_order_relaxed);\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (li == 0u) { const uint n = atomic_load_explicit(&points, memory_order_relaxed); if (n > 0u && n <= 40u) { const uint seat = atomic_fetch_add_explicit(args+3, 1u, memory_order_relaxed); if (seat < k.seats) tiles[seat] = ushort2(group); } }\n"
    "}\n"
    "// The size of the wires' pass, and the count made ready for the next frame\n"
    "kernel void clean_seats(device uint *args [[buffer(1)]], constant CleanSet &k [[buffer(0)]]) { args[4] = args[3]; args[0] = min(args[3], k.seats); args[1] = 1u; args[2] = 1u; args[3] = 0u; }\n"
    "// 2. The listed tiles. The points of a wire that the noise left lie on a line: a tile's threads find up to three lines through it together (half of them try a pair of points\n"
    "// each), and every pixel by a line gets the share of it that the line covers. Only where nothing but that noise sorts the points kept from the points dropped, so that leaves,\n"
    "// posts and fences stay as they are. The noise's place in its cycle is found by votes, one tile in 8 (offset over 7: not known yet, nothing is redrawn).\n"
    "kernel void clean_lines(texture2d<half, access::read> color [[texture(0)]], depth2d<float, access::sample> depth [[texture(1)]], texture2d<half, access::write> out [[texture(3)]],\n"
    "#ifndef NO_COPIES\n"
    "                        texture2d<half, access::read> motion [[texture(2)]], texture2d<float, access::write> depth2 [[texture(4)]], texture2d<half, access::write> motion2 [[texture(5)]],\n"
    "#endif\n"
    "                        constant CleanSet &k [[buffer(0)]], device atomic_uint *args [[buffer(1)]], device const ushort2 *tiles [[buffer(2)]],\n"
    "                        uint group [[threadgroup_position_in_grid]], uint li [[thread_index_in_threadgroup]], uint sg [[simdgroup_index_in_threadgroup]], uint sgs [[simdgroups_per_threadgroup]])\n"
    "{\n"
    "    // z: 26x26 depths, the tile, 6 round it for the points, 3 more to see that a point is thin. pts: the thin points from the tile's corner, their depth, and whether a line has them.\n"
    "    const int N = 26, E = 9; const uint f0 = (k.number+k.offset) & 7u; const bool votes = ((tiles[group].x+3u*tiles[group].y+k.number) & 7u) == 0u; const uint fa = votes ? 0u : f0, fb = votes ? 8u : f0+1u;\n"
    "    threadgroup half z[N*N]; threadgroup uchar counts[64]; threadgroup char2 pts[128]; threadgroup half zp[128]; threadgroup bool used[128];\n"
    "    // (What the halves of a group tell each other. Every step has a place of its own: one half may still read what the other goes on from.)\n"
    "    threadgroup float2 tried[8]; threadgroup float4 best; threadgroup float bestz; threadgroup float4 fit[8]; threadgroup float3 fit2[8]; threadgroup float4 light[8], ends[8], found[8]; threadgroup uint2 totals[8]; threadgroup uint fits_[8];\n"
    "    const int2 tile = int2(tiles[group])*8, top = int2(k.w, k.h)-1, lane = int2(li & 7u, li >> 3), p = tile+lane;\n"
    "    for (int i = int(li); i < N*N/4; i += 64) { const int2 o = int2(i % (N/2), i / (N/2))*2; const half4 g = half4(depth.gather(CLEAN_AT, (float2(tile-E+o)+1.0f)/float2(k.w, k.h))*CLEAN_Z); const int b = o.y*N+o.x; z[b] = g.w; z[b+1] = g.z; z[b+N] = g.x; z[b+N+1] = g.y; }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    #define ZAT(o) float(z[((o).y+E)*N+(o).x+E])\n"
    "    // The thin points of 20x20, in a fixed order\n"
    "    uint mine = 0u, noisy = 0u; char2 own[7];\n"
    "    for (int i = int(li); i < 400; i += 64) { const int2 o = int2(i % 20, i / 20)-6; const int b = (o.y+E)*N+o.x+E; const half q = z[b], far = q*0.93h;\n"
    "        if (q > 0.0h && (max(z[b+3*N], z[b-3*N]) < far || max(z[b+3], z[b-3]) < far || max(z[b+3*N+3], z[b-3*N-3]) < far || max(z[b+3*N-3], z[b-3*N+3]) < far)) { own[mine++] = char2(o); noisy += clean_noise(tile+o, f0) > 0.85f ? 1u : 0u; } }\n"
    "    counts[li] = uchar(mine | noisy << 4);\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    uint at = 0u, np = 0u, loud = 0u; for (uint i = 0u; i < 64u; ++i) { const uint n = counts[i]; at += i < li ? n & 15u : 0u; np += n & 15u; loud += n >> 4; }\n"
    "    if (np < 5u || np > 80u || loud*16u > np) return;\n"
    "    for (uint i = 0u; i < mine; ++i) { pts[at+i] = own[i]; zp[at+i] = half(ZAT(int2(own[i]))); used[at+i] = false; }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    half4 mixed = tidy_color(color.read(uint2(min(p, top)))); const half alpha = mixed.a; float3 now = float3(mixed.rgb); bool changed = false, cleared = false;\n"
    "#ifndef NO_COPIES\n"
    "    float fillz = 0.0f; half2 fillm = 0.0h;\n"
    "#endif\n"
    "    float left = float(np);\n"
    "    for (int turn = 0; turn < 3 && left >= 6.0f; ++turn) {\n"
    "        // Each thread tries the line through one pair of free points; the one with the most points beside it wins\n"
    "        float2 u = 0.0f, mm = 0.0f; float zl = 0.0f, score = 0.0f;\n"
    "        if (li < 32u) {\n"
    "            const uint h = li*2654435761u+uint(turn)*40503u; uint i = (h >> 7) % np, j = (h >> 17) % np; for (uint s = 0u; s < np && used[i]; ++s) i = i+1u == np ? 0u : i+1u;\n"
    "            for (uint s = 0u; s < np; ++s) { const float2 d = float2(pts[j])-float2(pts[i]); if (!used[j] && abs(zp[j]-zp[i]) < CLEAN_NEAR*zp[i] && dot(d, d) >= 30.0f) break; j = j+1u == np ? 0u : j+1u; }\n"
    "            const float2 d = float2(pts[j])-float2(pts[i]);\n"
    "            if (!used[i] && !used[j] && dot(d, d) >= 30.0f && abs(zp[j]-zp[i]) < CLEAN_NEAR*zp[i]) {\n"
    "                u = normalize(d); mm = float2(pts[i]); zl = zp[i]; const float2 v = float2(-u.y, u.x);\n"
    "                if (abs(dot(float2(3.5f)-mm, v)) < 6.5f) for (uint s = 0u; s < np; ++s) if (!used[s] && abs(zp[s]-zl) < CLEAN_NEAR*zl) score += saturate(1.7f-abs(dot(float2(pts[s])-mm, v)));\n"
    "            }\n"
    "        }\n"
    "        float most = simd_max(score); uint who = simd_min(score == most ? li : 1000u);\n"
    "        if (simd_is_first()) tried[sg] = float2(most, float(who));\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        for (uint s = 0u; s < sgs; ++s) if (tried[s].x > most || (tried[s].x == most && uint(tried[s].y) < who)) { most = tried[s].x; who = uint(tried[s].y); }\n"
    "        if (most < 3.0f) break;\n"
    "        if (li == who) { best = float4(u, mm); bestz = zl; }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        u = best.xy; mm = best.zw; zl = bestz;\n"
    "        // The line that fits those points best\n"
    "        float4 a4 = 0.0f; float3 b3 = 0.0f;\n"
    "        { const float2 v = float2(-u.y, u.x); for (uint s = li; s < np; s += 64u) { const float2 o = float2(pts[s]); if (!used[s] && abs(zp[s]-zl) < CLEAN_NEAR*zl && abs(dot(o-mm, v)) < 1.7f) { a4 += float4(1.0f, o, zp[s]); b3 += float3(o.x*o.x, o.y*o.y, o.x*o.y); } } }\n"
    "        a4 = simd_sum(a4); b3 = simd_sum(b3); if (simd_is_first()) { fit[sg] = a4; fit2[sg] = b3; }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        a4 = 0.0f; b3 = 0.0f; for (uint s = 0u; s < sgs; ++s) { a4 += fit[s]; b3 += fit2[s]; }\n"
    "        const float n = a4.x; if (n < 5.0f) break;\n"
    "        left -= n; mm = a4.yz/n;\n"
    "        const float3 cv = b3/n-float3(mm.x*mm.x, mm.y*mm.y, mm.x*mm.y); const float h2 = 0.5f*(cv.x-cv.y), r2 = sqrt(h2*h2+cv.z*cv.z); if (r2 < 0.6f) break;\n"
    "        u = normalize(h2 >= 0.0f ? float2(h2+r2, cv.z) : float2(cv.z, r2-h2));\n"
    "        const float2 v = float2(-u.y, u.x); const float band = clamp(1.0f+1.9f*sqrt(max(0.5f*(cv.x+cv.y)-r2, 0.0f)), 1.3f, 3.2f), reach = max(0.45f, band-1.55f);\n"
    "        // Its ends, its colour and way in the frame, what else of its depth stands close beside it; its points are its own from here on\n"
    "        float first = 99.0f, last = -99.0f, kept[8], drop[8]; float4 sum = 0.0f; float2 mo = 0.0f; uint2 tally = 0u; for (int f = 0; f < 8; ++f) { kept[f] = 0.0f; drop[f] = 1.0f; }\n"
    "        for (uint s = li; s < np; s += 64u) if (!used[s] && abs(zp[s]-zl) < CLEAN_NEAR*zl) {\n"
    "            const float2 o = float2(pts[s]); const float off = abs(dot(o-mm, v));\n"
    "            if (off < band) {\n"
    "                used[s] = true; const float t = dot(o-mm, u); first = min(first, t); last = max(last, t);\n"
    "                const int2 q = tile+int2(pts[s]); const uint2 uq = uint2(clamp(q, int2(0), top)); sum += float4(float3(tidy_color(color.read(uq)).rgb), 1.0f); for (uint f = fa; f < fb; ++f) kept[f] = max(kept[f], clean_noise(q, f));\n"
    "#ifndef NO_COPIES\n"
    "                // An invalid vector averaged into the line can fall below the sentinel threshold.\n"
    "                const float2 raw = float2(motion.read(uq).rg);\n"
    "                if (all((as_type<uint2>(raw) & 0x7fffffffu) < as_type<uint>(5000.0f))) { mo += raw; ++tally.y; }\n"
    "#endif\n"
    "            } else if (off < band+2.0f) ++tally.x;\n"
    "        }\n"
    "        first = simd_min(first); last = simd_max(last); sum = simd_sum(sum); mo = simd_sum(mo); tally = simd_sum(tally);\n"
    "        if (simd_is_first()) { light[sg] = sum; ends[sg] = float4(first, last, mo); totals[sg] = tally; }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        sum = 0.0f; mo = 0.0f; tally = 0u; for (uint s = 0u; s < sgs; ++s) { sum += light[s]; first = min(first, ends[s].x); last = max(last, ends[s].y); mo += ends[s].zw; tally += totals[s]; }\n"
    "        if (last-first < 6.0f || float(tally.x) > 0.34f*n) break;\n"
    "        // Kept points are those with noise under the wire's opacity, dropped ones those above it\n"
    "        float nd = 0.0f, nk = 0.0f; const bool wide = abs(u.x) >= abs(u.y); const float slope = wide ? u.y/u.x : u.x/u.y, longer = max(abs(u.x), abs(u.y)), across = reach/longer;\n"
    "        for (int s = int(li); s < 80; s += 64) {\n"
    "            const int along = s % 20-6; const float mid = wide ? mm.y+(float(along)-mm.x)*slope : mm.x+(float(along)-mm.y)*slope; const int g = int(ceil(mid-across))+s / 20;\n"
    "            if (float(g) > mid+across || g < -6 || g > 13) continue;\n"
    "            const int2 o = wide ? int2(along, g) : int2(g, along); const float t = dot(float2(o)-mm, u); if (t < first || t > last) continue;\n"
    "            const float q = ZAT(o);\n"
    "            if (abs(q-zl) < CLEAN_NEAR*zl) nk += 1.0f; else if (q < 0.93f*zl) { nd += 1.0f; for (uint f = fa; f < fb; ++f) drop[f] = min(drop[f], clean_noise(tile+o, f)); }\n"
    "        }\n"
    "        nd = simd_sum(nd); nk = simd_sum(nk); const float kp = simd_max(kept[f0]), dr = simd_min(drop[f0]);\n"
    "        uint not_ = 0u; if (votes) for (uint f = 0u; f < 8u; ++f) if (simd_max(kept[f]) > simd_min(drop[f])) not_ |= 1u << f; // (this half's own points speak against a place)\n"
    "        if (simd_is_first()) { found[sg] = float4(nd, nk, kp, dr); fits_[sg] = not_; }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        nd = 0.0f; nk = 0.0f; not_ = 0u; float K = 0.0f, D = 1.0f; for (uint s = 0u; s < sgs; ++s) { nd += found[s].x; nk += found[s].y; K = max(K, found[s].z); D = min(D, found[s].w); not_ |= fits_[s]; }\n"
    "        if (votes && li == 0u && nd > 2.0f && nd+nk > 9.0f) for (uint f = 0u; f < 8u; ++f) if (!(not_ & (1u << f))) atomic_fetch_add_explicit(args+8u+((f-k.number) & 7u), 1u, memory_order_relaxed);\n"
    "        if (nd < 1.0f || nd+nk < 6.0f || K > D+0.10f || k.offset > 7u) break;\n"
    "        // How thick: its points by its length; and this pixel's share of a line that thick\n"
    "        const float M = n/max((last-first)*longer+1.0f, 1.0f), half_ = 0.5f*M*longer; const float2 o = float2(lane)-mm; const float t = dot(o, u);\n"
    "        if (t < first-1.0f || t > last+1.0f) continue;\n"
    "        const float off = dot(o, v), w = 0.25f*(abs(v.x)+abs(v.y))+0.25f, a = saturate((min(off+w, half_)-max(off-w, -half_))/(2.0f*w));\n"
    "        const float zc = ZAT(lane); const bool here = abs(zc-zl) < CLEAN_NEAR*zl && abs(off) < band;\n"
    "        if (!here && (a <= 0.004f || zc > zl*(1.0f+CLEAN_NEAR))) continue; // (off the line, or something nearer covers it)\n"
    "        if (here && !cleared) { // one of its own points: what lies behind it, from both sides\n"
    "            float3 s = 0.0f; float ws = 0.0f; const int2 d = abs(v.x) > abs(v.y) ? int2(1, 0) : int2(0, 1);\n"
    "            for (int side = -1; side <= 1; side += 2) for (int j = 1; j <= 5; ++j) { const int2 q = lane+d*side*j; if (ZAT(q) < 0.93f*zl) { const float g = 1.0f/float(j); s += g*float3(tidy_color(color.read(uint2(clamp(tile+q, int2(0), top)))).rgb); ws += g; break; } }\n"
    "            if (ws == 0.0f) continue;\n"
    "            now = s/ws; cleared = true;\n"
    "        }\n"
    "        // (Blended where the eye and the upscaler weigh light: a dark line on a bright sky keeps the weight its dots had.)\n"
    "        const float3 wire = sum.rgb/max(sum.a, 1.0f), m = mix(sqrt(max(now, 0.0f)), sqrt(max(wire, 0.0f)), a);\n"
    "        now = m*m; changed = true;\n"
    "#ifndef NO_COPIES\n"
    "        if (a > 0.3f && zc < 0.93f*zl && tally.y != 0u) { fillz = a4.w/n; fillm = half2(mo/float(tally.y)); } // (and the frame generator is told that the wire goes on)\n"
    "#endif\n"
    "    }\n"
    "    if (!changed || any(p > top)) return;\n"
    "    out.write(tidy_color(half4(half3(now), alpha)), uint2(p));\n"
    "#ifndef NO_COPIES\n"
    "    if (fillz > 0.0f) { depth2.write(float4(fillz/CLEAN_Z), uint2(p)); motion2.write(half4(fillm, 0.0h, 0.0h), uint2(p)); }\n"
    "#endif\n"
    "}\n";
enum { UP_TIDY_SEATS = 6000 };
static id<MTLComputePipelineState> up_tidy_pipe[5]; // every pixel with the copies, without; the size of the wires' pass; the wires with the copies, without
static id<MTLBuffer> up_tidy_args, up_tidy_tiles;
static _Atomic int up_tidy_state; // 0 not asked for, 1 being built, 2 built, 3 refused
static int upscale_tidy_on(void) // 1 the wires, 2 the shadows' edges
{
    static int on = -1;
    if (on < 0) {
        const char *w = getenv("VICTORY_METALFX_WIRES"), *d = getenv("VICTORY_METALFX_DITHER");
        on = (w && strcmp(w, "1") == 0 ? 1 : 0) | (d && strcmp(d, "1") == 0 ? 2 : 0);
    }
    return on;
}
static int upscale_tidy_ready(void)
{
    int none = 0;
    if (atomic_compare_exchange_strong(&up_tidy_state, &none, 1)) {
        const int clean = upscale_clean_on();
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            NSError *e = nil;
            int ok = 1;
            for (int bare = 0; bare < 2 && ok; bare++) {
                MTLCompileOptions *co = [MTLCompileOptions new];
                if (clean) co.preprocessorMacros = bare ? @{@"NO_COPIES": @1, @"CLAMP_INPUT": @1} : @{@"CLAMP_INPUT": @1};
                else if (bare) co.preprocessorMacros = @{@"NO_COPIES": @1};
                id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:UPSCALE_TIDY_SOURCE] options:co error:&e];
                NSString *names[3] = {@"clean_all", @"clean_seats", @"clean_lines"};
                const int seat[3] = { bare, 2, 3 + bare };
                for (int i = 0; i < 3 && ok; i++) {
                    if (bare && i == 1) continue;
                    id<MTLFunction> f = [l newFunctionWithName:names[i]];
                    up_tidy_pipe[seat[i]] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
                    ok = up_tidy_pipe[seat[i]] != nil && (i == 1 || up_tidy_pipe[seat[i]].maxTotalThreadsPerThreadgroup >= 64);
                }
            }
            up_tidy_args = [device newBufferWithLength:64 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
            up_tidy_tiles = [device newBufferWithLength:UP_TIDY_SEATS * 4 options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
            ok = ok && up_tidy_args && up_tidy_tiles;
            if (ok) memset(up_tidy_args.contents, 0, 64);
            if (ok) fprintf(stderr, "victory_metal: before the upscaler:%s%s\n", upscale_tidy_on() & 1 ? " wires are drawn as lines (VICTORY_METALFX_WIRES=1)" : "",
                            upscale_tidy_on() & 2 ? " the dots of the shadows' edges are averaged (VICTORY_METALFX_DITHER=1)" : "");
            else fprintf(stderr, "victory_metal: before the upscaler: the passes of VICTORY_METALFX_WIRES and _DITHER did not build (%s); the title's picture goes in as it is\n",
                         e.localizedDescription.UTF8String ?: "?");
            atomic_store(&up_tidy_state, ok ? 2 : 3);
        });
    }
    return atomic_load(&up_tidy_state) == 2;
}
// Where the noise is in its cycle of 8, counted from our number of the upscaling: what most wires say. 8: not known. The title counts frames
// we do not see (menus, loading, now and then one in play), so it can move. The place in use gets by far the most votes itself while it is
// right; when another gets three times as many, it is not. With a wrong place few tiles vote at all (clean_input leaves out those whose
// points do not fit it), so the votes are added up until there are 24, for 9 seconds at most, and the place 3 or 5 further on, whose
// noise runs alike, gets up to two thirds of the right one's. A wrong place redraws nothing: the points kept and dropped do not fit it.
static uint32_t upscale_tidy_place(void)
{
    static uint32_t seen[8], place = 8;
    static int since, waits, said;
    if (++since < 16) return place;
    since = 0;
    const _Atomic uint32_t *votes = (const _Atomic uint32_t *)up_tidy_args.contents + 8;
    uint32_t now[8], n[8], most = 0, next = 0, at = 8;
    for (uint32_t i = 0; i < 8; i++) {
        now[i] = atomic_load_explicit(&votes[i], memory_order_relaxed);
        n[i] = now[i] - seen[i];
        if (n[i] > most) { next = most; most = n[i]; at = i; } else if (n[i] > next) next = n[i];
    }
    if (most < 24 && ++waits < 8) return place;
    waits = 0;
    memcpy(seen, now, sizeof seen);
    if (most >= 24 && 10 * most > 13 * next && at != place && (place > 7 || most > 3 * n[place])) {
        if (said++ < 8) fprintf(stderr, "victory_metal: the wires' noise is at place %u of 8 (%u votes, the next %u)\n", at, most, next);
        place = at;
    }
    return place;
}
static BOOL upscale_tidy_fits(id<MTLTexture> color, id<MTLTexture> depth, id<MTLTexture> motion, const uint32_t *c)
{
    const MTLPixelFormat df = depth.pixelFormat;
    return (c[8] & 2) /* depth 0 at the horizon */ && color.pixelFormat == MTLPixelFormatRGBA16Float && motion.pixelFormat == MTLPixelFormatRG16Float
        && (df == MTLPixelFormatDepth32Float || df == MTLPixelFormatDepth32Float_Stencil8) && c[0] == color.width && c[1] == color.height
        && c[0] == depth.width && c[1] == depth.height && c[0] == motion.width && c[1] == motion.height;
}
// copies: the frame generator's depth and motion are written too (fg_capture_fit made room for them).
static void upscale_tidy(id<MTLComputeCommandEncoder> enc, id<MTLTexture> color, id<MTLTexture> depth, id<MTLTexture> motion, id<MTLTexture> dst,
                         const uint32_t *c, u64 number, int copies)
{
    const int on = upscale_tidy_on();
    const struct { uint32_t w, h, number, offset, wires, dither, seats, pad; } k = { c[0], c[1], (uint32_t)number, on & 1 ? upscale_tidy_place() : 8u,
                                                                                     on & 1, (on >> 1) & 1, UP_TIDY_SEATS, 0 };
    [enc setComputePipelineState:up_tidy_pipe[copies ? 0 : 1]];
    [enc setBytes:&k length:sizeof k atIndex:0];
    [enc setBuffer:up_tidy_args offset:0 atIndex:1];
    [enc setBuffer:up_tidy_tiles offset:0 atIndex:2];
    [enc setTexture:color atIndex:0];
    [enc setTexture:depth atIndex:1];
    [enc setTexture:dst atIndex:3];
    if (copies) {
        [enc setTexture:motion atIndex:2];
        [enc setTexture:fg_pdepth atIndex:4];
        [enc setTexture:fg_pmotion atIndex:5];
    }
    [enc dispatchThreadgroups:MTLSizeMake((c[0] + 7) / 8, (c[1] + 7) / 8, 1) threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
    if (!(on & 1)) return;
    [enc memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
    [enc setComputePipelineState:up_tidy_pipe[2]];
    [enc dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
    [enc memoryBarrierWithScope:MTLBarrierScopeBuffers];
    [enc setComputePipelineState:up_tidy_pipe[copies ? 3 : 4]];
    [enc dispatchThreadgroupsWithIndirectBuffer:up_tidy_args indirectBufferOffset:0 threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
}
// VICTORY_METAL_CLEAR_BARRIER=1 (off by default): each clear of a writable view is followed by a barrier for buffers
// and textures at once. Dispatches overlap with VICTORY_METAL_SERIAL_COMPUTE=0, and a typed buffer view reads through
// the texture cache, which the barrier for buffers before the clear alone did not cover. From WinMac 3056cd6
// (dartersfloss, GPL-3.0-or-later).
static int clear_barrier(void)
{
    static int on = -1;
    if (on < 0) { const char *v = getenv("VICTORY_METAL_CLEAR_BARRIER"); on = v && strcmp(v, "1") == 0; }
    return on;
}

static const char *UPSCALE_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct K { uint w; uint h; float strength; uint hdr; float sx; float sy; };\n"
    "static float3 sane(float3 c) { return select(float3(0.0f), min(c, float3(65000.0f)), c > float3(0.0f)); }\n"
    "static float max3(float3 v) { return max(v.r, max(v.g, v.b)); }\n"
    "static float luma(float3 c) { return 0.25f * c.r + 0.5f * c.g + 0.25f * c.b; }\n"
    "static float3 to_work(float3 c, bool hdr) {\n"
    "    if (!hdr) return saturate(c);\n"
    "    float m = max3(c);\n"
    "    float tm = sqrt(m / (1.0f + m));\n"
    "    return m > 1e-6f ? c * (tm / m) : float3(0.0f);\n"
    "}\n"
    "static float3 from_work(float3 t, float max_linear, bool hdr) {\n"
    "    if (!hdr) return saturate(t);\n"
    "    t = max(t, float3(0.0f));\n"
    "    float tm = max3(t);\n"
    "    if (tm <= 1e-6f) return float3(0.0f);\n"
    "    float u = min(tm, 0.9999f);\n"
    "    float u2 = u * u;\n"
    "    float m = u2 / max(1.0f - u2, 1e-4f);\n"
    "    m = min(m, max_linear * 1.25f + 0.25f);\n"
    "    return t * (m / tm);\n"
    "}\n"
    PACK_RGB9E5
    "static float3 finish_sharp(float3 b, float3 d, float3 e, float3 f, float3 h, float max_lin, K k) {\n"
    "    bool hdr = k.hdr != 0u;\n"
    "    float s = saturate(k.strength);\n"
    "    float bL = luma(b), dL = luma(d), eL = luma(e), fL = luma(f), hL = luma(h);\n"
    "    float nz = 0.25f * (bL + dL + fL + hL) - eL;\n"
    "    float maxL = max(max(max(bL, dL), max(fL, hL)), eL);\n"
    "    float minL = min(min(min(bL, dL), min(fL, hL)), eL);\n"
    "    nz = saturate(abs(nz) / max(maxL - minL, 1e-5f));\n"
    "    nz = -0.5f * nz + 1.0f;\n"
    "    float3 mn4 = min(min(b, d), min(f, h));\n"
    "    float3 mx4 = max(max(b, d), max(f, h));\n"
    "    float3 hit_min = min(mn4, e) / max(4.0f * mx4, float3(1e-5f));\n"
    "    float3 hit_max = (float3(1.0f) - max(mx4, e)) / min(4.0f * mn4 - float3(4.0f), float3(-1e-5f));\n"
    "    float3 lobe3 = max(-hit_min, hit_max);\n"
    "    float lobe = max(-0.1875f, min(max3(lobe3), 0.0f)) * s * nz;\n"
    "    float3 sharp = (lobe * (b + d + f + h) + e) / (4.0f * lobe + 1.0f);\n"
    "#ifdef SHARPEN_LIMIT\n"
    "    sharp = clamp(sharp, min(mn4, e), max(mx4, e));\n"
    "#endif\n"
    "    return from_work(sharp, max_lin, hdr);\n"
    "}\n"
    "static float4 sharpened(texture2d<float, access::read> src, K k, uint2 tid)\n"
    "{\n"
    "    float4 center = src.read(tid);\n"
    "    if (!(k.strength > 0.0f)) return center;\n"
    "    int2 p = int2(tid), hi = int2(int(k.w) - 1, int(k.h) - 1);\n"
    "    bool hdr = k.hdr != 0u;\n"
    "    float3 bl = sane(src.read(uint2(clamp(p + int2(0, -1), int2(0), hi))).rgb);\n"
    "    float3 dl = sane(src.read(uint2(clamp(p + int2(-1, 0), int2(0), hi))).rgb);\n"
    "    float3 el = sane(center.rgb);\n"
    "    float3 fl = sane(src.read(uint2(clamp(p + int2(1, 0), int2(0), hi))).rgb);\n"
    "    float3 hl = sane(src.read(uint2(clamp(p + int2(0, 1), int2(0), hi))).rgb);\n"
    "    float3 b = to_work(bl, hdr), d = to_work(dl, hdr), e = to_work(el, hdr), f = to_work(fl, hdr), h = to_work(hl, hdr);\n"
    "    float max_lin = max(max(max(max3(bl), max3(dl)), max(max3(fl), max3(hl))), max3(el));\n"
    "    return float4(finish_sharp(b,d,e,f,h,max_lin,k), center.a);\n"
    "}\n"
    "kernel void upscale_sharpen(texture2d<float, access::read> src [[texture(0)]],\n"
    "                            texture2d<float, access::write> dst [[texture(1)]],\n"
    "                            constant K &k [[buffer(0)]],\n"
    "                            uint2 tid [[thread_position_in_grid]])\n"
    "{\n"
    "    if (tid.x >= k.w || tid.y >= k.h) return;\n"
    "    dst.write(sharpened(src, k, tid), tid);\n"
    "}\n"
    "#ifdef SHARPEN_TILE\n"
    "static float4 tap(texture2d<float, access::read> src, uint2 p, K k) {\n"
    "    float3 c = sane(src.read(p).rgb);\n"
    "    return float4(to_work(c, k.hdr != 0u), max3(c));\n"
    "}\n"
    "#endif\n"
    "kernel void upscale_sharpen_packed(texture2d<float, access::read> src [[texture(0)]],\n"
    "                                   texture2d<uint, access::write> dst [[texture(1)]],\n"
    "                                   constant K &k [[buffer(0)]],\n"
    "                                   uint2 tid [[thread_position_in_grid]])\n"
    "{\n"
    "#ifdef SHARPEN_TILE\n"
    "    threadgroup float4 tile[96];\n"
    "    if (k.strength > 0.0f) {\n"
    "        uint2 hi = uint2(k.w-1,k.h-1), p = min(tid,hi), t = tid & 7u;\n"
    "        uint i = t.y*8u + t.x;\n"
    "        float4 e = tap(src,p,k);\n"
    "        tile[i] = e;\n"
    "        if (i < 32u) {\n"
    "            int a = int(i & 7u);\n"
    "            int2 offset = i < 8u ? int2(a,-1) : i < 16u ? int2(-1,a) : i < 24u ? int2(8,a) : int2(a,8);\n"
    "            uint2 edge = uint2(clamp(int2(tid-t)+offset,int2(0),int2(hi)));\n"
    "            tile[64+i] = tap(src,edge,k);\n"
    "        }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        if (any(tid > hi)) return;\n"
    "        float4 b = tile[t.y ? i-8 : 64+t.x];\n"
    "        float4 d = tile[t.x ? i-1 : 72+t.y];\n"
    "        float4 f = tile[t.x < 7 ? i+1 : 80+t.y];\n"
    "        float4 h = tile[t.y < 7 ? i+8 : 88+t.x];\n"
    "        float peak = max(e.w,max(max(b.w,d.w),max(f.w,h.w)));\n"
    "        float3 out = finish_sharp(b.xyz,d.xyz,e.xyz,f.xyz,h.xyz,peak,k);\n"
    "        dst.write(uint4(pack9995(sane(out)),0u,0u,0u),tid);\n"
    "        return;\n"
    "    }\n"
    "#endif\n"
    "    if (tid.x >= k.w || tid.y >= k.h) return;\n"
    "    dst.write(uint4(pack9995(sane(sharpened(src, k, tid).rgb)), 0u, 0u, 0u), tid);\n"
    "}\n"
    "static float4 enlarged(texture2d<float, access::sample> src, K k, uint2 tid)\n"
    "{\n"
    "    constexpr sampler lin(coord::normalized, address::clamp_to_edge, filter::linear);\n"
    "    return src.sample(lin, (float2(tid) + 0.5f) / float2(k.w, k.h) * float2(k.sx, k.sy), level(0.0f));\n"
    "}\n"
    "kernel void upscale_plain(texture2d<float, access::sample> src [[texture(0)]],\n"
    "                          texture2d<float, access::write> dst [[texture(1)]],\n"
    "                          constant K &k [[buffer(0)]],\n"
    "                          uint2 tid [[thread_position_in_grid]])\n"
    "{\n"
    "    if (tid.x >= k.w || tid.y >= k.h) return;\n"
    "    dst.write(enlarged(src, k, tid), tid);\n"
    "}\n"
    "kernel void upscale_plain_packed(texture2d<float, access::sample> src [[texture(0)]],\n"
    "                                 texture2d<uint, access::write> dst [[texture(1)]],\n"
    "                                 constant K &k [[buffer(0)]],\n"
    "                                 uint2 tid [[thread_position_in_grid]])\n"
    "{\n"
    "    if (tid.x >= k.w || tid.y >= k.h) return;\n"
    "    dst.write(uint4(pack9995(sane(enlarged(src, k, tid).rgb)), 0u, 0u, 0u), tid);\n"
    "}\n";

// The pass that writes the title's output of this format: the sharpening of the upscaler's picture, or (plain) the
// bilinear enlargement of the title's own picture while there is no upscaler. Floats are written as they are; a
// 32-bit integer texture holds the picture packed as 9-9-9-5 shared-exponent words (the title's upscaler output:
// written as R32_UINT, read as RGB9E5), as the ambient light's passes write the title's light. nil, said once, for
// any other format.
static id<MTLComputePipelineState> upscale_pipeline(MTLPixelFormat format, int plain)
{
    static id<MTLComputePipelineState> made[4];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        // VIctory Metal 404 (3ac803c2): bound the sharpening lobe using
        // the five samples already in registers, before the inverse HDR transform.
        const char *limit = getenv("VICTORY_METAL_SHARPEN_LIMIT");
        // Packed path only. Dispatch complete 8x8 groups even at the edges.
        // 64 centre samples + 32 border samples replace 320 texture reads
        // and conversions. Every thread reaches the barrier before clipping.
        const char *tile = getenv("VICTORY_METAL_SHARPEN_TILE");
        NSMutableDictionary *flags = [NSMutableDictionary dictionary];
        if (limit && !strcmp(limit, "1")) flags[@"SHARPEN_LIMIT"] = @1;
        if (tile && !strcmp(tile, "1")) flags[@"SHARPEN_TILE"] = @1;
        MTLCompileOptions *co = nil;
        if (flags.count) {
            co = [MTLCompileOptions new];
            co.preprocessorMacros = flags;
        }
        id<MTLLibrary> l = rgb9_library(UPSCALE_SOURCE, "VICTORY_METALFX_FAST_PACK", co, &e);
        if (co) {
            if (l) fprintf(stderr, "victory_metal: sharpening limit=%d tile=%d\n",
                           flags[@"SHARPEN_LIMIT"] != nil, flags[@"SHARPEN_TILE"] != nil);
            else {
                fprintf(stderr, "victory_metal: sharpening fallback: %s\n", e.localizedDescription.UTF8String ?: "?");
                l = rgb9_library(UPSCALE_SOURCE, "VICTORY_METALFX_FAST_PACK", nil, &e);
            }
        }
        static NSString *names[4] = {@"upscale_sharpen", @"upscale_sharpen_packed", @"upscale_plain", @"upscale_plain_packed"};
        for (int i = 0; i < 4; i++) {
            id<MTLFunction> f = [l newFunctionWithName:names[i]];
            made[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
            if (!made[i]) fprintf(stderr, "victory_metal: the upscaler's pass %d did not build: %s\n", i, e.localizedDescription.UTF8String ?: "?");
        }
    });
    switch (format) {
        case MTLPixelFormatRGBA16Float: case MTLPixelFormatRGBA32Float: case MTLPixelFormatRG11B10Float:
        case MTLPixelFormatRGBA8Unorm: case MTLPixelFormatBGRA8Unorm: case MTLPixelFormatRGB10A2Unorm:
            return made[plain ? 2 : 0];
        case MTLPixelFormatR32Uint:
            return made[plain ? 3 : 1];
        default: {
            static atomic_int said;
            if (!atomic_exchange(&said, 1))
                fprintf(stderr, "victory_metal: the upscaler's output is of format %lu, which its passes do not write; the upscaled picture is not written\n", (unsigned long)format);
            return nil;
        }
    }
}

// The upscaler for these textures and constants (c: K_UPSCALE's) and the picture it writes (*scratch), or nil while
// it is being made or after MetalFX refused it. A size or a format that changes asks for a new one, made on another
// thread; what it was made for, or that it was not, is said once for each.
static id<MTLFXTemporalScaler> upscale_scaler(id<MTLTexture> color, id<MTLTexture> depth, id<MTLTexture> motion,
                                              id<MTLTexture> out, const uint32_t *c, id<MTLTexture> __strong *scratch)
{
    if (c[0] != color.width || c[1] != color.height) up_content = 1;
    struct { u64 v[10]; } want = {{ color.width, color.height, c[2], c[3], color.pixelFormat, depth.pixelFormat,
                                    motion.pixelFormat, out.pixelFormat, (c[8] & 4) != 0, (u64)up_content }};
    os_unfair_lock_lock(&up_lock);
    if (up_state && !memcmp(want.v, up_made, sizeof up_made)) {
        id<MTLFXTemporalScaler> s = up_state == 2 ? up_scaler : nil;
        *scratch = s ? up_scratch : nil;
        os_unfair_lock_unlock(&up_lock);
        return s;
    }
    // The same dimensions can return before an earlier build finishes.
    // Only the newest request can replace the published scaler.
    const u64 ticket = ++up_ticket;
    memcpy(up_made, want.v, sizeof up_made);
    // A scaler address can be reused after retirement.
    up_previous = (struct upscale_history){0};
    retire(up_scaler);
    retire(up_scratch);
    up_scaler = nil;
    up_scratch = nil;
    up_state = 1;
    os_unfair_lock_unlock(&up_lock);
    unsigned long mw = motion.width, mh = motion.height, ow = out.width, oh = out.height;
    unsigned long usages[4] = { color.usage, depth.usage, motion.usage, out.usage };
    unsigned long u0 = usages[0], u1 = usages[1], u2 = usages[2], u3 = usages[3];
    uint32_t rw = c[0], rh = c[1];
    int content = up_content;
    // Capture the queue while submit_lock protects it. Recovery can swap
    // the global queue while this block is still making the scaler.
    id<MTLCommandQueue> warm_queue = queue;
    const int clean = color.pixelFormat == MTLPixelFormatRGBA16Float && upscale_clean_on();
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        uint64_t t0 = mach_absolute_time();
        if (clean) (void)upscale_clean_pipeline();
        id<MTLFXTemporalScaler> s = nil;
        id<MTLTexture> picture = nil;
        if (![MTLFXTemporalScalerDescriptor supportsDevice:device]) {
            fprintf(stderr, "victory_metal: MetalFX's temporal upscaler is not supported on this device\n");
        } else {
            MTLFXTemporalScalerDescriptor *d = [MTLFXTemporalScalerDescriptor new];
            d.colorTextureFormat = (MTLPixelFormat)want.v[4];
            d.depthTextureFormat = (MTLPixelFormat)want.v[5];
            d.motionTextureFormat = (MTLPixelFormat)want.v[6];
            d.outputTextureFormat = MTLPixelFormatRGBA16Float;
            d.inputWidth = want.v[0];
            d.inputHeight = want.v[1];
            d.outputWidth = want.v[2];
            d.outputHeight = want.v[3];
            d.autoExposureEnabled = want.v[8] != 0;
            // This work already runs off the submit thread. Finish building
            // the optimized scaler here before using it for real frames.
            if ([d respondsToSelector:@selector(setRequiresSynchronousInitialization:)])
                d.requiresSynchronousInitialization = YES;
            if (content) {
                d.inputContentPropertiesEnabled = YES;
                d.inputContentMinScale = [MTLFXTemporalScalerDescriptor supportedInputContentMinScaleForDevice:device];
                d.inputContentMaxScale = [MTLFXTemporalScalerDescriptor supportedInputContentMaxScaleForDevice:device];
            }
            @try {
                s = [d newTemporalScalerWithDevice:device];
            } @catch (NSException *x) {
                fprintf(stderr, "victory_metal: MetalFX refused the upscaler: %s\n", x.reason.UTF8String ?: "?");
            }
            if (s) {
                MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                                                              width:want.v[2] height:want.v[3] mipmapped:NO];
                td.usage = s.outputTextureUsage | MTLTextureUsageShaderRead;
                td.storageMode = MTLStorageModePrivate;
                picture = [device newTextureWithDescriptor:td];
            }
        }
        mach_timebase_info_data_t tb;
        mach_timebase_info(&tb);
        double ms = (double)(mach_absolute_time() - t0) * tb.numer / tb.denom / 1e6;
        // One upscaling of textures of our own, run to its end here: what MetalFX builds at its first use (in the
        // first game run with a background-made upscaler the first scene window still held about 1.8 s more CPU time
        // in submit calls than the windows after it) is built on this thread, not in a frame. What it leaves in the
        // picture and in the upscaler's history is dropped: a new upscaler's first real use resets it.
        double warm_ms = 0;
        BOOL warmed = NO;
        if (s && picture) {
            uint64_t w0 = mach_absolute_time();
            @try {
                MTLTextureDescriptor *wd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:(MTLPixelFormat)want.v[4]
                                                                                              width:want.v[0] height:want.v[1] mipmapped:NO];
                wd.usage = s.colorTextureUsage | MTLTextureUsageShaderRead;
                wd.storageMode = MTLStorageModePrivate;
                id<MTLTexture> wc = [device newTextureWithDescriptor:wd];
                wd.usage = s.depthTextureUsage | MTLTextureUsageShaderRead;
                wd.pixelFormat = (MTLPixelFormat)want.v[5];
                id<MTLTexture> wz = [device newTextureWithDescriptor:wd];
                wd.usage = s.motionTextureUsage | MTLTextureUsageShaderRead;
                wd.pixelFormat = (MTLPixelFormat)want.v[6];
                id<MTLTexture> wm = [device newTextureWithDescriptor:wd];
                if (wc && wz && wm) {
                    s.colorTexture = wc;
                    s.depthTexture = wz;
                    s.motionTexture = wm;
                    s.outputTexture = picture;
                    if (content) { s.inputContentWidth = want.v[0]; s.inputContentHeight = want.v[1]; }
                    s.motionVectorScaleX = 1.0f;
                    s.motionVectorScaleY = 1.0f;
                    s.reset = YES;
                    id<MTLCommandBuffer> wb = [warm_queue commandBuffer];
                    if (wb) {
                        [s encodeToCommandBuffer:wb];
                        [wb commit];
                        [wb waitUntilCompleted];
                        warmed = wb.status == MTLCommandBufferStatusCompleted;
                    }
                    if (wb.error) fprintf(stderr, "victory_metal: the upscaler's first run on textures of our own failed: %s\n", wb.error.localizedDescription.UTF8String ?: "?");
                    s.colorTexture = nil;
                    s.depthTexture = nil;
                    s.motionTexture = nil;
                    s.outputTexture = nil;
                }
            } @catch (NSException *x) {
                fprintf(stderr, "victory_metal: the upscaler's first run on textures of our own was refused: %s\n", x.reason.UTF8String ?: "?");
            }
            warm_ms = (double)(mach_absolute_time() - w0) * tb.numer / tb.denom / 1e6;
        }
        int made = s && picture && warmed;
        os_unfair_lock_lock(&up_lock);
        int current = ticket == up_ticket;
        if (current) {
            up_scaler = made ? s : nil;
            up_scratch = made ? picture : nil;
            up_state = made ? 2 : 3;
        }
        os_unfair_lock_unlock(&up_lock);
        fprintf(stderr, "victory_metal: MetalFX temporal upscaler %s in %.0f ms and first run in %.0f ms%s: colour %llux%llu format %llu, depth format %llu, "
                        "motion vectors %lux%lu format %llu, its picture %llux%llu RGBA16Float for the title's output of format %llu "
                        "(%lux%lu), render %ux%u, exposure %s, input content sizes %s, usages colour %#lx depth %#lx motion %#lx "
                        "output %#lx (the textures' %#lx %#lx %#lx %#lx)\n",
                made ? "made" : "NOT made (the title's picture is enlarged by a plain bilinear pass instead)", ms, warm_ms,
                current ? "" : " (for sizes or formats that changed meanwhile: not used)",
                want.v[0], want.v[1], want.v[4], want.v[5], mw, mh, want.v[6], want.v[2], want.v[3], want.v[7], ow, oh, rw, rh,
                want.v[8] ? "found by the upscaler" : "the title's texture", content ? "on" : "off",
                (unsigned long)(s ? s.colorTextureUsage : 0), (unsigned long)(s ? s.depthTextureUsage : 0),
                (unsigned long)(s ? s.motionTextureUsage : 0), (unsigned long)(s ? s.outputTextureUsage : 0), u0, u1, u2, u3);
    });
    *scratch = nil;
    return nil;
}

// VICTORY_METAL_CUT_COUNT=1: what the clamp's kernel counts up (records of draws, of dispatches), and its line.
static int cut_count(void)
{
    static int on = -1;
    if (on < 0) { const char *v = getenv("VICTORY_METAL_CUT_COUNT"); on = v && strcmp(v, "1") == 0; }
    return on;
}
static id<MTLBuffer> cut_buffer(void)
{
    static id<MTLBuffer> made;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        made = [device newBufferWithLength:16 options:MTLResourceStorageModeShared];
        if (made) memset(made.contents, 0, 16);
    });
    return made;
}
static void cut_line(void)
{
    static _Atomic u64 said;
    static uint32_t was[2]; // under the exchange below: one thread a window
    static _Atomic u64 batches;
    u64 n = atomic_fetch_add(&batches, 1) + 1, now = now_ns(), last = atomic_load(&said);
    if (now - last < 5000000000ull || !atomic_compare_exchange_strong(&said, &last, now)) return;
    const volatile uint32_t *c = cut_buffer().contents;
    if (!c) return;
    uint32_t d = c[0], g = c[1];
    fprintf(stderr, "victory_metal: VICTORY_METAL_CUT_COUNT (5 s): indirect records run empty for the budget: draws %u, dispatches %u (%llu clamp batches in all)\n",
            d - was[0], g - was[1], (unsigned long long)n);
    was[0] = d;
    was[1] = g;
}

static id<MTLComputePipelineState> clamp_batch_pipeline(void)
{
    static id<MTLComputePipelineState> made;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        MTLCompileOptions *co = nil;
        if (cut_count()) {
            co = [MTLCompileOptions new];
            co.preprocessorMacros = @{ @"COUNT_CUTS": @1 };
        }
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:CLAMP_SOURCE] options:co error:&e];
        id<MTLFunction> f = [l newFunctionWithName:@"clamp_batch"];
        made = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
        if (!made) fprintf(stderr, "victory_metal: indirect clamp did not build: %s\n", e.localizedDescription.UTF8String ?: "?");
    });
    return made;
}

struct clamp_job {
    u64 in_gpu;
    u64 count_gpu;
    uint32_t out_off, kind, stride, records, counted, widest, vertices, _pad;
};
_Static_assert(sizeof(struct clamp_job) == 48, "clamp_job must match MSL ClampJob (48 bytes)");

// Dispatches `n_jobs` clamp_job entries written at `scratch + jobs_off`.
static void dispatch_clamp_batch(id<MTLComputeCommandEncoder> compute, id<MTLBuffer> scratch, u64 jobs_off, u64 n_jobs)
{
    id<MTLComputePipelineState> p = clamp_batch_pipeline();
    if (!p || !scratch || !n_jobs) return;
    // VICTORY_METAL_ERROR_DETAIL=1: our clamp reads the title's indirect arguments at their GPU address, with no
    // length: named in a failed buffer's report like the pipelines an encoder sets.
    if (error_detail()) [compute insertDebugSignpost:[NSString stringWithFormat:@"indirect clamp of ours, %llu jobs", (unsigned long long)n_jobs]];
    [compute setComputePipelineState:p];
    [compute setBuffer:scratch offset:jobs_off atIndex:0];
    [compute setBuffer:scratch offset:0 atIndex:1];
    [compute setBuffer:scratch offset:0 atIndex:2];
    if (cut_count()) {
        [compute setBuffer:cut_buffer() offset:0 atIndex:3];
        cut_line();
    }
    [compute dispatchThreadgroups:MTLSizeMake(n_jobs, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
}

// VICTORY_METAL_MESH_PULL (victory-gpu `pipeline::mesh_pull`, victory-shader `Options::mesh_pull`). An M1 or M2 runs a
// mesh program in a hidden compute pass of the driver's before the rasteriser (about 120 us a pass and 4 us a draw,
// tools/macos/mesh-probe.sh). A mesh draw recorded with K_PARGS (direct with groups in x alone, or indirect with one
// record and no count) runs instead as the mesh program's compute form before its pass, which writes each thread's
// vertex (its output elements, `stride` bytes) and its primitive's three indices to the scratch ring, and as an
// indexed indirect draw in the pass of the pull variant's render pipeline, whose vertex program (converted like any
// other; its one root argument is the ring's address) reads the vertex at SV_VertexID. The indices count vertices from
// the ring's start and the base vertex is 0: the converter's SV_VertexID leaves a base vertex out.
// Before the pass: `pull_prep` (one thread a draw, in the pass's prep encoder) reads the draw's groups, takes its
// place in the ring and writes, into 64 bytes of the command buffer's scratch, the record the compute form reads
// (the byte of its first vertex, of its first index, its first vertex's number), its groups (the kernel's indirect
// dispatch, at 16) and its indexed draw's arguments (at 32). Then a concurrent compute encoder runs the kernels, a
// dispatch a draw (an encoder of its own: an indirect dispatch's groups are fetched in fence order, not barrier
// order, as for the clamp).
// The ring is 512 MiB of private memory, taken round and round. A pass's draws take one contiguous place together
// (`pull_prep` sums them: one thread group, a prefix sum a tile of 64 draws, no atomics to wait on), which starts
// again at 0 where it would run past the end. What a pass's kernels wrote is read by that pass's vertex stage alone,
// and the next kernels wait for that stage's end (`pfence`), so the ring must hold one pass. Draws past the ring's
// size in their pass draw nothing and are counted (overflows); `pull_say` gives the most a pass took.
//
// VICTORY_METAL_MESH_PULL_AHEAD=1 (off until measured): the ring is 1 GiB, and a pass's kernels wait for the vertex
// stage of the pulled pass before the last one (`pfence`), not of the last, so they run beside that one. `pull_prep`
// then keeps the place of the pass before (the header's `prev_start`, `prev_end`; with the switch every prep writes them, an empty
// place for a pass of empty draws) out of the new one: at the cursor if the pass fits there, else after the place
// before, else at the ring's start, else in the larger of the two free parts with the draws past its end left out
// (overflows), so what that pass's vertex stage may still read is never written. The prep itself reads and writes
// only the header and the command buffer's scratch, never the ring, and waits for no `pfence`.
// VICTORY_METAL_MESH_PULL_SORT=1 (off until measured): a pass's kernels run by compute pipeline, in the order the
// pipelines first come: each dispatch reads its own record and arguments by address and writes its own place, which
// the prep gave by the draw's place among the jobs, not by the order of the dispatches.
static int pull_ahead(void)
{
    static int on = -1;
    if (on < 0) { const char *v = getenv("VICTORY_METAL_MESH_PULL_AHEAD"); on = v && strcmp(v, "1") == 0; }
    return on;
}
// VICTORY_METAL_N00_COUNT=1 (a measure, off by default; the picture is the same): the mesh pull kernel counts the
// indirect draws it gives no group whose arguments have x above 0 and y or z 0, e.g. (n, 0, 0), which the clamp
// (`min(y,1)*min(z,1)`) turns into nothing; the mesh pull line says how many a present and their x.
static int n00_count(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_METAL_N00_COUNT");
        on = v && strcmp(v, "1") == 0;
        if (on) fprintf(stderr, "victory_metal: VICTORY_METAL_N00_COUNT=1: the mesh pull line counts indirect draws of (x, 0, 0) and the like\n");
    }
    return on;
}
static int pull_sort(void)
{
    static int on = -1;
    if (on < 0) { const char *v = getenv("VICTORY_METAL_MESH_PULL_SORT"); on = v && strcmp(v, "1") == 0; }
    return on;
}
// VICTORY_METAL_PULL_BATCH=1 or 2 (off until measured; needs VICTORY_METAL_RR_FRAG_WAIT=3): a run of passes with only
// barriers between them is prepared at once. Before its first pass go one prep (the places and groups of all the run's
// pulled draws, the clamps of its other indirect draws) and one encoder of kernels, in place of such a pair before every
// pass; the run's other passes follow the render pass before them directly. With RR_FRAG_WAIT=3 a pass's prep and kernels
// wait for the compute and blit work before them and not for the render pass before, so the order between what the title
// writes and what they read is as without it. (Rectangle expansions stay with their own pass.)
// A run takes one place in the ring, as a pass does (`pull_prep` sums its draws), so it has at most PULL_BATCH_MAX pulled
// passes, and none is made after a pass or a run took over a quarter of the ring (`pull_batch_room`).
// The vertex stages of a run's passes run one after another (`pfence`): the kernels that write its place next wait for the
// fence's last update, which then comes after all of them.
// 2: a pass prepared before its run may also stay in the encoder of the pass before it (VICTORY_METAL_MERGE_PASSES), which
// its prep kept apart before.
// With VICTORY_METAL_AB=batch only every other mesh pull window makes runs.
#define PULL_BATCH_MAX 4
static int pull_batch_level(void)
{
    static int level = -1;
    if (level < 0) {
        const char *v = getenv("VICTORY_METAL_PULL_BATCH");
        level = v && !strcmp(v, "1") ? 1 : v && !strcmp(v, "2") ? 2 : 0;
        if (level)
            fprintf(stderr, "victory_metal: VICTORY_METAL_PULL_BATCH=%d: passes one after another are prepared at once, %d pulled ones at most%s\n",
                    level, PULL_BATCH_MAX, level == 2 ? "; one that continues the pass before stays in its encoder" : "");
    }
    return level;
}
// VICTORY_METAL_AB=<cull|pad|tile16|merge|bounds|rcp|loops;
// not by these windows: clearpass and rects, `ab_clearpass`, and nofence, slots, light2, one_enc, copies, barriers, bounds_all, skip, gpu_times, display_free, display_first, display, hand, sort, `ab_by_frames`> (a measure, off by default): the switch named works only in every other mesh pull
// window (`pull_say`), so one drive gives both halves at the same time of day and place; the mesh pull line says
// "ab A" (without) or "ab B" (with) for the window it closes.
static const char *ab_name(void);
// Those of VICTORY_METAL_AB whose halves are blocks of AB_FRAMES presents, not the mesh pull windows (5 s each): a
// line of 5 s then has both, beside each other in time and place. A command buffer is of the half it is encoded in
// (`ab_now` in `submit`; the half turns in `present`, both under the submit lock). Every 5 s "ab frames <name>" says
// by half what "ab clearpass" does (`cp_note`).
static int ab_by_frames(void)
{
    static int on = -1;
    if (on < 0) {
        static const char *const names[] = {"nofence", "slots", "light2", "one_enc", "copies", "barriers", "bounds_all", "skip", "gpu_times",
                                          "display_free", "display_first", "display", "hand", "sort"};
        const char *v = ab_name();
        on = 0;
        for (size_t i = 0; v && i < sizeof names / sizeof *names; i++) on |= strcmp(v, names[i]) == 0;
    }
    return on;
}
static const char *ab_name(void)
{
    static const char *v = (const char *)1;
    if (v == (const char *)1) { v = getenv("VICTORY_METAL_AB"); if (v && !*v) v = NULL; }
    return v;
}
static _Atomic u64 ab_gpu_ns; // the GPU time of the command buffers done in the mesh pull window (as `gpu_word` sums them)
// Whether switch `name` works now: always, unless VICTORY_METAL_AB names it.
static int ab_for(const char *name)
{
    const char *v = ab_name();
    return !v || strcmp(v, name) != 0 || atomic_load(&ab_b);
}
// VICTORY_METAL_TILE16=<pixels> (off by default; R3 of the 16 December GPU plan; =1: 65536): a render pass whose
// area is at most that many pixels gets 16x16 tiles in place of the driver's 32x32. A tile is one GPU core's: a
// small target has fewer tiles than the GPU has cores (40x23: 2, 120x68: 12). Out of the game on the M1 Max
// (miron_tools/bench/tbench.m), a heavy additive pass a pass: 40x23 0.632 -> 0.333 ms, 120x68 0.644 -> 0.179,
// 240x136 0.646 -> 0.549, 640x360 0.888 -> 0.807, 1280x720 0.568 -> 0.564 (32x32 as unset at every size).
static u64 tile16_max(void)
{
    static long long v = -1;
    if (v < 0) {
        const char *e = getenv("VICTORY_METAL_TILE16");
        v = e ? atoll(e) : 0;
        if (v == 1) v = 65536;
        if (v < 0) v = 0;
        if (v) fprintf(stderr, "victory_metal: VICTORY_METAL_TILE16=%lld: render passes of at most that many pixels take 16x16 tiles "
                       "(the mesh pull line counts them)\n", v);
    }
    return (u64)v;
}
static _Atomic u64 tile16_passes; // in the mesh pull window
// VICTORY_METAL_AB=clearpass (with VICTORY_METAL_CLEAR_PAST_PASS=1) and =rects (with VICTORY_METAL_RECT_VERTEX=1), which
// need VICTORY_METAL_GPU_TIMES: the halves are
// victory-gpu's (`HALF_FRAMES`, 64 each), and not the mesh pull windows: every pass says its own (K_PASS_HALF_B), and a
// command buffer is of its passes' half. Every 5 s a line with, for each half: the frames, its command buffers and
// their GPU time, the time of their compute encoders, the passes' vertex and fragment stages, the gaps between
// encoders, the passes, those of them with no draw and the time of those (from their vertex stage's start, or where
// they have none their fragment stage's; "timed": how many had a time). Left out: command buffers with passes of both halves
// ("mixed"), and those with no pass, or not timed. Under gt_lock.
static int ab_clearpass(void)
{
    static int on = -1;
    if (on < 0) on = ab_name() && (strcmp(ab_name(), "clearpass") == 0 || strcmp(ab_name(), "rects") == 0);
    return on;
}
static struct cp_half { double gpu, compute, vertex, fragment, gaps, gaps_pull, gaps_blit, gaps_pass, empty_ms; u64 cbs, passes, empty, empty_timed; } cp[2];
static u64 cp_mixed, cp_none, cp_said_ns;
// VICTORY_METAL_LIGHT_EVERY=2 (off by default; C6 of the 17 December plan): the light estimate's cells are placed and
// gathered (`ambient_place`, `ambient_gather`) every second frame; the frame between shades (`ambient_raise`) with the
// points gathered the frame before, against the depth they were gathered at (VICTORY_METAL_AMBIENT_OPT's depth cache,
// which this turns on; without it nothing is left out). The light of the estimate is then a frame late half the time,
// also over a cut. Left out only where the last gathering was in the present right before (`present_no`: not two in a
// row, not after a menu, not a second estimate of one frame), and not where the picture's size, near plane or field of
// view changed. With VICTORY_METAL_AB=light2, in every other AB_FRAMES presents. Under the submit lock.
static int light_every(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_METAL_LIGHT_EVERY");
        on = v && strcmp(v, "2") == 0;
        if (on) fprintf(stderr, "victory_metal: VICTORY_METAL_LIGHT_EVERY=2: the light estimate is gathered every second frame\n");
    }
    return on;
}
// The last gathering's near plane, field of view, width and height (words 3, 4, 7 and 8 of its constants), the present
// it was in, whether its depth was kept (else there is nothing to shade a later frame with), and whether the one being
// encoded is left out.
static struct { uint32_t of[4]; u64 in; int depth, now; } light_last;
static _Atomic u64 light_n[2]; // gatherings run and left out since the mesh pull line before
static _Atomic u64 rect_n[2]; // indirect draws of rectangle lists since then: through the geometry emulation, by their vertex program (VICTORY_METAL_RECT_VERTEX)
// VICTORY_METAL_PULL_ONE_ENC=1 (off by default; G4 of the 17 December gap review, R4 of 16 December's, from eed3c3ac of
// arch/gpu): a pass's mesh pull kernels go into the encoder of its prep, after a buffer and texture memory barrier, not
// into one of their own after it (one encoder boundary less before the pass). The barrier orders the prep's writes
// before the kernels' indirect fetches, as with VICTORY_METAL_CLAMP_NO_SPLIT=1 for the clamps. Only where the prep opened
// its encoder itself: in one that holds the title's dispatches the kernels' wait for `pfence` would hold those back too.
// And only where that encoder dispatches concurrently. Its time and the gap before it are then counted as the kernels'
// (cause "mesh pull"). With VICTORY_METAL_AB=one_enc, in every other AB_FRAMES presents.
static int pull_one_enc(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_METAL_PULL_ONE_ENC");
        on = v && strcmp(v, "1") == 0;
        if (on) fprintf(stderr, "victory_metal: mesh pull: VICTORY_METAL_PULL_ONE_ENC=1: a pass's kernels go into its prep's own encoder, after a memory barrier\n");
    }
    return on;
}
static _Atomic u64 pull_one; // passes whose kernels went into their prep's encoder, in the mesh pull window
// VICTORY_METAL_PULL_IN_TITLE=1, adapted from ZverDVD 0.5.0
// 3fb99a825c0726f37590f8b3aee799c344aab358 (GPL-3.0). An open title
// encoder has already waited on the full fence, including prior vertex
// readers. Preserve the barrier after prep and the ring's own fence wait.
// The local multi-pass batch path stays separate.
static int title_pull_enabled(void)
{
    // Only called while submit_lock is held.
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_METAL_PULL_IN_TITLE");
        on = v && strcmp(v, "1") == 0;
    }
    return on;
}
static int title_pull_eligible(int enabled, int have_encoder, int concurrent, int opened, int g_only, int in_batch)
{
    return enabled && have_encoder && concurrent && !g_only && !in_batch
        && opened != ENC_PASS_PREP && opened != ENC_MESH_PULL;
}
// VICTORY_METAL_COPIES_IN_COMPUTE=1 (off by default; G3 of the 17 December gap review): a run of buffer to buffer copies
// beside compute work (an open compute encoder, or a dispatch next after them) is made by a kernel of ours in that
// encoder, not in a blit encoder between two others: two encoder boundaries less. Only a run of copies of whole 4-byte
// words, 1 MiB at most each, with nothing but barriers between. In order as a blit encoder makes them: a memory barrier
// before the run and after it, where the title has one, and between two where one touches what the other writes. With VICTORY_METAL_AB=copies, in
// every other AB_FRAMES presents. Under the submit lock.
static const char *const COPY_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "kernel void copy_words(device const uint *from [[buffer(0)]], device uint *to [[buffer(1)]], constant uint &n [[buffer(2)]],\n"
    "                       uint i [[thread_position_in_grid]]) { if (i < n) to[i] = from[i]; }\n";
static id<MTLComputePipelineState> copy_pipeline(void)
{
    static int made = -1;
    static id<MTLComputePipelineState> pipeline;
    if (made < 0) {
        const char *v = getenv("VICTORY_METAL_COPIES_IN_COMPUTE");
        made = 0;
        if (v && strcmp(v, "1") == 0) {
            NSError *e = nil;
            id<MTLLibrary> lib = [device newLibraryWithSource:@(COPY_SOURCE) options:nil error:&e];
            id<MTLFunction> f = [lib newFunctionWithName:@"copy_words"];
            if (f) pipeline = [device newComputePipelineStateWithFunction:f error:&e];
            made = pipeline != nil;
            fprintf(stderr, "victory_metal: VICTORY_METAL_COPIES_IN_COMPUTE=1: buffer copies beside compute work are made in its encoder%s%s\n",
                    made ? "" : ": NOT MADE: ", made ? "" : e.localizedDescription.UTF8String ?: "?");
        }
    }
    return pipeline;
}
// The K_COPYs from word `at` with only barriers between: how many, if a kernel may make them all (else 0), the word
// after the last of them, and whether a dispatch of the title's comes next.
static u64 copy_run(const u64 *w, u64 words, u64 at, u64 *end, int *dispatch)
{
    u64 n = 0;
    int plain = 1;
    *end = at;
    *dispatch = 0;
    while (at < words) {
        const u64 h = w[at], k = h & 0xffff, l = (h >> 16) & 0xffff;
        if (!l || at + l > words) break;
        if (k == K_COPY && l == 6) {
            const u64 *o = w + at + 1;
            plain &= !((o[1] | o[3] | o[4]) & 3) && o[4] && o[4] <= 1 << 20;
            n++;
            *end = at + l;
        } else if (k != K_BARRIER) {
            *dispatch = k == K_DISPATCH || (k == K_INDIRECT && l == 17 && w[at + 1] == 2);
            break;
        }
        at += l;
    }
    return plain ? n : 0;
}
static _Atomic u64 copies_made, copy_runs; // copies a kernel made, and their runs, since the mesh pull line before
// VICTORY_METAL_EXTRA_BARRIERS=<N> (a measure, off by default; P1 of the 17 December gap review): in the title's compute,
// every N-th dispatch that follows another with no barrier between gets a memory barrier before it. What a frame's
// compute grows by, over their number ("extra barriers" of the mesh pull line), is what a barrier costs there, with the
// dispatches it keeps from running beside each other. With VICTORY_METAL_AB=barriers, in every other AB_FRAMES presents.
// The picture does not change.
static u64 extra_barriers(void)
{
    static long long n = -1;
    if (n < 0) {
        const char *v = getenv("VICTORY_METAL_EXTRA_BARRIERS");
        n = v ? atoll(v) : 0;
        if (n < 0) n = 0;
        if (n) fprintf(stderr, "victory_metal: VICTORY_METAL_EXTRA_BARRIERS=%lld: a memory barrier before every so many dispatches of the title's that have none (a measure)\n", n);
    }
    return (u64)n;
}
static _Atomic u64 extra_sent; // since the mesh pull line before
// VICTORY_METAL_PAD=<N> (a measure, off by default: 0; PAD of the 16 December GPU plan): about N empty mesh pull
// kernels a present more, each the one just encoded again with zero groups (an indirect dispatch from a buffer of
// zeros: the pipeline and buffers are set, no thread runs). Spread over the kernels by the last window's kernels a
// present (16.16 rate, `pad_rate`). With VICTORY_METAL_AB=pad only every other mesh pull window has them. The
// picture does not change.
static u64 pad_n(void)
{
    static long long n = -1;
    if (n < 0) {
        const char *v = getenv("VICTORY_METAL_PAD");
        n = v ? atoll(v) : 0;
        if (n < 0) n = 0;
        if (n) fprintf(stderr, "victory_metal: VICTORY_METAL_PAD=%lld: empty mesh pull kernels a present (the mesh pull line counts them)\n", n);
    }
    return (u64)n;
}
static _Atomic u64 pad_rate;             // empty kernels a kernel, 16.16 (0: none yet)
static _Atomic u64 pad_kernels, pad_done; // in the window: pull kernels encoded, empty ones added
static u64 pad_acc;                      // under the submit lock, as the encoding
static id<MTLBuffer> pad_zero;           // 16 zero bytes: the indirect groups of an empty kernel
// Whether the kernel just encoded gets empty ones after it, and how many.
static u64 pad_after(void)
{
    const u64 n = pad_n();
    if (!n || !ab_for("pad")) return 0;
    u64 rate = atomic_load(&pad_rate);
    if (!rate) rate = (n << 16) / 3000; // before the first window: about 3000 kernels a present
    pad_acc += rate;
    const u64 k = pad_acc >> 16;
    pad_acc &= 0xffff;
    return k;
}
static u64 pull_ring_bytes(void) { return pull_ahead() ? 1024ull << 20 : 512ull << 20; }
#define PULL_RING_BYTES pull_ring_bytes()
enum { PH_CURSOR, PH_UNITS, PH_WRAPS, PH_OVERFLOWS, PH_DRAWS, PH_GROUPS, PH_EMPTY, PH_PASS_MOST, PH_PREV_START, PH_PREV_END, PH_N00, PH_N00_X,
       PH_WORDS = 16 };
static id<MTLBuffer> pull_ring_buf, pull_head_buf;
static _Atomic u64 pull_passes, pull_cmds, pull_encs, pull_unplaced, pull_said_ns, pull_none, pull_waits, pull_psets, pull_wide;
// Log only: runs of pulled passes one after another in a command buffer with no compute encoder of the title's
// (dispatches, depth syncs, clears) and no blit encoder opened between two of them: what one prep and one kernels'
// encoder could serve. By length (1, 2, 3, 4-7, 8-15, 16 or more): the runs and their passes. A run is counted when
// it ends (`pull_run_len`, `pull_run_broken` under the submit lock).
#define PR_BUCKETS 6
static const char *const pr_name[PR_BUCKETS] = {"1", "2", "3", "4-7", "8-15", "16+"};
static _Atomic u64 pull_run_hist[PR_BUCKETS], pull_run_passes[PR_BUCKETS];
static u64 pull_run_len;
static int pull_run_broken;
static void pull_run_close(void)
{
    if (!pull_run_len) return;
    const int b = pull_run_len == 1 ? 0 : pull_run_len == 2 ? 1 : pull_run_len == 3 ? 2 : pull_run_len < 8 ? 3 : pull_run_len < 16 ? 4 : 5;
    atomic_fetch_add(&pull_run_hist[b], 1);
    atomic_fetch_add(&pull_run_passes[b], pull_run_len);
    pull_run_len = 0;
}
static os_unfair_lock pull_lock = OS_UNFAIR_LOCK_INIT;
static uint32_t pull_seen[PH_WORDS];
// With VICTORY_METAL_GPU_TIMES: the kernels' encoders, and the render passes with pull draws (whole, and their
// vertex and fragment stages), under `pull_lock`.
static double pull_kernel_ms, pull_pass_ms, pull_pass_vms, pull_pass_fms;
static u64 pull_kernel_n, pull_pass_n;
// (`vertex_bytes` is a multiple of four; its lowest bit says that a conservative pipeline draws the job's primitives,
// an instance each.)
struct pull_job { u64 args_gpu; uint32_t groups, threads, vertex_bytes, out_off; };
_Static_assert(sizeof(struct pull_job) == 24, "pull_job must match MSL PullJob (24 bytes)");
struct pull_params { uint32_t jobs, ring_bytes, ahead, n00; };
_Static_assert(sizeof(struct pull_params) == 16, "pull_params must match MSL PullParams (16 bytes)");
// A pulled draw of the command buffer: its K_PARGS operands, its 64 bytes in the scratch, its arguments in the
// argument ring, and its groups (an indirect draw's at `args_gpu`).
// VICTORY_METAL_PULL_MERGE: `run` is 0 for a draw with a kernel of its own, the draws of the run it begins, or
// PULL_IN_RUN for one after that (the run's kernel does its work); `run_off` the run's groups in the scratch.
struct pull_draw { const u64 *pa; u64 out_off, toff, args_gpu, groups, run_off; uint32_t run; };
#define PULL_IN_RUN (~0u)
// VICTORY_METAL_CONSERVATIVE: the arguments of a conservative pipeline's vertex program (victory-shader `touched_root`).
struct pull_wide_args { uint64_t ring, record; float half[2], zero[2]; };
_Static_assert(sizeof(struct pull_wide_args) == 32, "pull_wide_args must match victory-shader's touched_root (32 bytes)");
// VICTORY_METAL_PULL_MERGE=1 (victory-gpu `pipeline::pull_merge`; off until measured): neighbouring pulled draws of a
// pass that run one compute pipeline with the same heaps and the same arguments but for their user data run as one
// dispatch of its merged form (victory-shader `Options::mesh_pull_merged`), 2 to 128 draws a run. Only the kernels
// are merged: each draw keeps its record, its place in the ring and its indexed draw in the pass, and the ring's
// contents are the same. A draw of no group takes none of the run's. After `pull_prep` has written each record's
// groups, `pull_runs` sums them to each draw's first group in the run and the run's groups; the first record's dword
// 13 (PULL_TABLE_DWORD) says where the run's table is. With VICTORY_METAL_AB=merge only every other mesh pull window
// merges. The mesh pull line counts the runs, their draws, the kernels run and what ended runs.
#define PULL_TABLE_DWORD 13
#define PULL_RUN_MAX 128
static int pull_merge_on(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_METAL_PULL_MERGE");
        on = v && strcmp(v, "1") == 0;
        if (on) fprintf(stderr, "victory_metal: VICTORY_METAL_PULL_MERGE=1: runs of pulled draws of one pipeline run as one kernel (the mesh pull line counts them)\n");
    }
    return on;
}
enum { PM_RUNS, PM_DRAWS, PM_KERNELS, PM_PIPELINE, PM_HEAPS, PM_ARGS, PM_NO_FORM, PM_SPLIT, PM_NO_ROOM, PM_COUNTERS };
static _Atomic u64 pull_merge_n[PM_COUNTERS];
struct pull_run_job { uint32_t rec_off, table_off, args_off, n; };
_Static_assert(sizeof(struct pull_run_job) == 16, "pull_run_job must match MSL PullRun (16 bytes)");
// Why pulled draw `b` cannot go on the run draw `a` begins (their K_PARGS operands): a PM_* counter, -1 if it can.
// The arguments are compared as recorded, before the addresses of the record and the ring are written into them.
static int pull_run_breaks(const u64 *a, const u64 *b)
{
    if (a[6] != b[6] || a[11] != b[11]) return PM_PIPELINE;
    if (!a[11]) return PM_NO_FORM;
    if (a[2] != b[2] || a[3] != b[3]) return PM_HEAPS;
    if (a[1] != b[1] || a[4] != b[4] || a[5] != b[5]) return PM_ARGS;
    for (int i = 7; i < 14; i++) if (a[i] != b[i]) return PM_ARGS;
    const uint8_t *x = (const uint8_t *)(uintptr_t)a[0], *y = (const uint8_t *)(uintptr_t)b[0];
    const u64 len = a[1], u0 = a[12], u1 = a[12] + 4 * a[13];
    if (u1 > len || u0 > u1) return PM_ARGS;
    if (memcmp(x, y, u0) || memcmp(x + u1, y + u1, len - u1)) return PM_ARGS;
    return -1;
}
static const char *PULL_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct PullJob { ulong args_gpu; uint groups, threads, vertex_bytes, out_off; };\n"
    "struct PullParams { uint jobs, ring_bytes, ahead, n00; };\n"
    // The place to take next (bytes) and counters: 64-byte units taken, wraps, overflows, draws, groups, empty draws,
    // the most bytes a pass took. One prep runs at a time (encoders are in fence order): the first four and the last
    // are its first thread's alone, and so are the last two: the place of the pass before
    // (VICTORY_METAL_MESH_PULL_AHEAD). With VICTORY_METAL_N00_COUNT (`p.n00`): the indirect draws of no group whose
    // arguments are (x, 0, 0) or (x, 0, 1) or (x, 1, 0) with x above 0, and their x in all.
    "struct PullHead { atomic_uint cursor, units, wraps, overflows, draws, groups, empty, pass_most, prev_start, prev_end, n00, n00_x; };\n"
    "static uint groups_of(PullJob j) {\n"
    "    if (j.args_gpu == 0ul) return j.groups;\n"
    "    device const uint *a = (device const uint *)j.args_gpu;\n"
    "    return min(a[0], 65535u) * min(a[1], 1u) * min(a[2], 1u);\n"
    "}\n"
    // The vertices, the indices, and a vertex of slack: the first vertex is a whole number of vertices from the ring's start.
    "static ulong need_of(PullJob j, uint groups) {\n"
    "    uint stride = max(j.vertex_bytes & ~3u, 4u);\n"
    "    return groups == 0u ? 0ul : ulong(groups) * ulong(j.threads) * ulong(stride + 12u) + ulong(stride);\n"
    "}\n"
    // One 32-lane SIMD group. Split into 24+24+16 bits so all three
    // uint sums fit, even for the largest jobs. Recombine with carries
    // using ulong addition, keeping the baseline ring-overflow semantics.
    "#ifdef PULL_SIMD\n"
    "static uint3 pull_parts(ulong x) { return uint3(uint(x)&0xffffffu, uint(x>>24)&0xffffffu, uint(x>>48)); }\n"
    "static ulong pull_join(uint3 v) { return ulong(v.x)+(ulong(v.y)<<24)+(ulong(v.z)<<48); }\n"
    "#endif\n"
    "kernel void pull_prep(device const PullJob *jobs [[buffer(0)]], device uchar *base [[buffer(1)]],\n"
    "                      device PullHead &head [[buffer(2)]], constant PullParams &p [[buffer(3)]],\n"
    "                      uint lane [[thread_index_in_threadgroup]]) {\n"
    "#ifdef PULL_SIMD\n"
    "    constexpr uint width = 32u;\n"
    "    ulong prefix = 0ul;\n"
    "    uint origin = 0u, capacity = 0u;\n"
    "#else\n"
    "    constexpr uint width = 64u;\n"
    "    threadgroup ulong sums[64];\n"
    "    threadgroup ulong run[3];\n"
    "#endif\n"
    "    const uint tiles = (p.jobs + width - 1u) / width;\n"
    "    const ulong limit = ulong(p.ring_bytes);\n"
    // 1: the pass's bytes, and its place.
    "    ulong mine = 0ul;\n"
    "    for (uint t = 0u; t < tiles; t++) {\n"
    "        uint i = t * width + lane;\n"
    "        if (i < p.jobs) { PullJob j = jobs[i]; mine += need_of(j, groups_of(j)); }\n"
    "    }\n"
    "#ifdef PULL_SIMD\n"
    "    ulong total = pull_join(simd_sum(pull_parts(mine)));\n"
    "    if (lane == 0u) {\n"
    "#else\n"
    "    sums[lane] = mine;\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (lane == 0u) {\n"
    "        ulong total = 0ul;\n"
    "        for (uint k = 0u; k < 64u; k++) total += sums[k];\n"
    "#endif\n"
    "        uint cur = atomic_load_explicit(&head.cursor, memory_order_relaxed);\n"
    "        uint take, from, cap;\n"
    "        if (p.ahead == 0u) {\n"
    "            take = uint(min(total, limit));\n"
    "            from = cur > p.ring_bytes - take ? 0u : cur;\n"
    "            cap = p.ring_bytes;\n"
    "            if (from == 0u && cur != 0u && take != 0u) atomic_fetch_add_explicit(&head.wraps, 1u, memory_order_relaxed);\n"
    "        } else {\n"
    // The place of the pass before, [ps, pe), may still be read: the new place is outside it. An empty one (no
    // pass yet, or one of empty draws) leaves the whole ring: ps = pe = 0. The free parts are [pe, ring) and
    // [0, ps); `c` is the cursor, moved past the place before if it lies inside (it is that place's end otherwise),
    // and `room_c` what is free from it on. The first of these that holds the pass takes it: at the cursor, after
    // the place before, at the ring's start; if none does, the larger free part, and `cap` leaves the draws past
    // its end out (overflows): nothing is written outside [from, from + cap).
    "            uint ring = p.ring_bytes;\n"
    "            uint pe = min(atomic_load_explicit(&head.prev_end, memory_order_relaxed), ring);\n"
    "            uint ps = min(atomic_load_explicit(&head.prev_start, memory_order_relaxed), pe);\n"
    "            if (ps >= pe) { ps = 0u; pe = 0u; }\n"
    "            uint want = uint(min(total, limit));\n"
    "            uint c = min(cur, ring);\n"
    "            if (c >= ps && c < pe) c = pe;\n"
    "            uint room_c = c >= pe ? ring - c : ps - c;\n"
    "            uint room_hi = ring - pe;\n"
    "            uint room_lo = ps;\n"
    "            if (want <= room_c) { from = c; cap = room_c; }\n"
    "            else if (want <= room_hi) { from = pe; cap = room_hi; }\n"
    "            else if (want <= room_lo) { from = 0u; cap = room_lo; }\n"
    "            else if (room_hi >= room_lo) { from = pe; cap = room_hi; }\n"
    "            else { from = 0u; cap = room_lo; }\n"
    "            take = min(want, cap);\n"
    "            if (from < cur && take != 0u) atomic_fetch_add_explicit(&head.wraps, 1u, memory_order_relaxed);\n"
    "            atomic_store_explicit(&head.prev_start, from, memory_order_relaxed);\n"
    "            atomic_store_explicit(&head.prev_end, from + take, memory_order_relaxed);\n"
    "        }\n"
    "        atomic_store_explicit(&head.cursor, from + take, memory_order_relaxed);\n"
    "        atomic_fetch_add_explicit(&head.units, (take + 63u) / 64u, memory_order_relaxed);\n"
    "        if (take > atomic_load_explicit(&head.pass_most, memory_order_relaxed)) atomic_store_explicit(&head.pass_most, take, memory_order_relaxed);\n"
    "#ifdef PULL_SIMD\n"
    "        origin = from; capacity = cap;\n"
    "    }\n"
    "    origin = simd_broadcast(origin, 0u);\n"
    "    capacity = simd_broadcast(capacity, 0u);\n"
    "#else\n"
    "        run[0] = 0ul;\n"
    "        run[1] = ulong(from);\n"
    "        run[2] = ulong(cap);\n"
    "    }\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    ulong origin = run[1], capacity = run[2];\n"
    "#endif\n"
    // 2: each draw's place: the pass's, plus the bytes of the draws before it.
    "    for (uint t = 0u; t < tiles; t++) {\n"
    "        uint i = t * width + lane;\n"
    "        bool has = i < p.jobs;\n"
    "        PullJob j = jobs[has ? i : 0u];\n"
    "        uint groups = has ? groups_of(j) : 0u;\n"
    "        ulong need = has ? need_of(j, groups) : 0ul;\n"
    "#ifdef PULL_SIMD\n"
    "        uint3 partial = simd_prefix_inclusive_sum(pull_parts(need));\n"
    "        ulong end = prefix + pull_join(partial);\n"
    "        prefix += pull_join(simd_broadcast(partial, 31u));\n"
    "#else\n"
    "        sums[lane] = need;\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        for (uint step = 1u; step < 64u; step <<= 1u) {\n"
    "            ulong add = lane >= step ? sums[lane - step] : 0ul;\n"
    "            threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "            sums[lane] += add;\n"
    "            threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        }\n"
    "        ulong end = run[0] + sums[lane];\n"
    "        ulong tile_end = run[0] + sums[63];\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        if (lane == 0u) run[0] = tile_end;\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "#endif\n"
    "        if (!has) continue;\n"
    "        bool placed = groups != 0u && end <= capacity;\n"
    "        if (groups == 0u && p.n00 != 0u && j.args_gpu != 0ul) {\n"
    "            device const uint *a = (device const uint *)j.args_gpu;\n"
    "            if (a[0] != 0u && (a[1] == 0u || a[2] == 0u)) {\n"
    "                atomic_fetch_add_explicit(&head.n00, 1u, memory_order_relaxed);\n"
    "                atomic_fetch_add_explicit(&head.n00_x, min(a[0], 65535u), memory_order_relaxed);\n"
    "            }\n"
    "        }\n"
    "        if (groups == 0u) atomic_fetch_add_explicit(&head.empty, 1u, memory_order_relaxed);\n"
    "        else if (!placed) {\n"
    "            atomic_fetch_add_explicit(&head.overflows, 1u, memory_order_relaxed);\n"
    "            groups = 0u;\n"
    "        } else {\n"
    "            atomic_fetch_add_explicit(&head.draws, 1u, memory_order_relaxed);\n"
    "            atomic_fetch_add_explicit(&head.groups, groups, memory_order_relaxed);\n"
    "        }\n"
    "        uint slots = groups * j.threads;\n"
    "        uint stride = max(j.vertex_bytes & ~3u, 4u);\n"
    "        uint start = placed ? uint(origin + end - need) : 0u;\n"
    "        uint first = (start + stride - 1u) / stride;\n"
    "        uint vertices_at = first * stride;\n"
    "        uint indices_at = vertices_at + slots * stride;\n"
    "        device uint *out = (device uint *)(base + j.out_off);\n"
    "        out[0] = vertices_at; out[1] = indices_at; out[2] = first; out[3] = 0u;\n"
    "        out[4] = groups; out[5] = groups != 0u ? 1u : 0u; out[6] = out[5]; out[7] = 0u;\n"
    // The draw: indexed, or for a conservative pipeline a strip of four vertices for each primitive.
    "        bool wide = (j.vertex_bytes & 1u) != 0u;\n"
    "        out[8] = wide ? 4u : slots * 3u; out[9] = wide ? slots : out[5]; out[10] = wide ? 0u : indices_at / 4u;\n"
    "        out[11] = 0u; out[12] = 0u;\n"
    "    }\n"
    "}\n"
    // VICTORY_METAL_PULL_MERGE, a thread group a run and a thread a draw: each draw's first group in the run's grid
    // and then the grid's end (from dword 8 of the run's table), and the run's groups, {all, 1, 1} or zeros. A
    // draw's groups are the first of the three `pull_prep` wrote in its record (dword 4). Their sum is not cut at
    // 65535 as a merged mesh draw's is (`merge_runs`): a compute grid has no such limit.
    "struct PullRun { uint rec_off, table_off, args_off, n; };\n"
    "kernel void pull_runs(device const PullRun *runs [[buffer(0)]], device uchar *base [[buffer(1)]],\n"
    "                      uint tg [[threadgroup_position_in_grid]], uint lane [[thread_index_in_threadgroup]]) {\n"
    "    threadgroup uint sums[128];\n"
    "    PullRun r = runs[tg];\n"
    "    device uint *table = (device uint *)(base + r.table_off);\n"
    "    uint groups = lane < r.n ? *(device const uint *)(base + r.rec_off + 64u * lane + 16u) : 0u;\n"
    "    sums[lane] = groups;\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    for (uint step = 1u; step < 128u; step <<= 1u) {\n"
    "        uint add = lane >= step ? sums[lane - step] : 0u;\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        sums[lane] += add;\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    }\n"
    "    if (lane < r.n) table[8u + lane] = sums[lane] - groups;\n"
    "    if (lane == 0u) {\n"
    "        uint end = sums[r.n - 1u];\n"
    "        table[8u + r.n] = end;\n"
    "        device uint *g = (device uint *)(base + r.args_off);\n"
    "        g[0] = end; g[1] = end != 0u ? 1u : 0u; g[2] = g[1]; g[3] = 0u;\n"
    "    }\n"
    "}\n";
static unsigned pull_width = 64;
static id<MTLComputePipelineState> pull_prep_pipeline(void)
{
    static id<MTLComputePipelineState> made;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        const char *fast = getenv("VICTORY_METAL_PULL_SIMD");
        if (fast && !strcmp(fast, "1")) {
            NSString *code = [@"#define PULL_SIMD 1\n" stringByAppendingString:[NSString stringWithUTF8String:PULL_SOURCE]];
            id<MTLLibrary> lib = [device newLibraryWithSource:code options:nil error:&e];
            id<MTLFunction> fn = [lib newFunctionWithName:@"pull_prep"];
            id<MTLComputePipelineState> pipe = fn ? [device newComputePipelineStateWithFunction:fn error:&e] : nil;
            if (pipe && pipe.threadExecutionWidth == 32 && pipe.maxTotalThreadsPerThreadgroup >= 32) {
                made = pipe;
                pull_width = 32;
                fprintf(stderr, "victory_metal: mesh prep SIMD32 active\n");
                return;
            }
            fprintf(stderr, "victory_metal: using original mesh prep: %s\n", e.localizedDescription.UTF8String ?: "SIMD width");
        }
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:PULL_SOURCE] options:nil error:&e];
        id<MTLFunction> f = [l newFunctionWithName:@"pull_prep"];
        made = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
        if (!made) fprintf(stderr, "victory_metal: mesh pull: the prep compute did not build: %s\n", e.localizedDescription.UTF8String ?: "?");
    });
    return made;
}
// VICTORY_METAL_PULL_MERGE's sums; nil where they do not build (then no run is merged).
static id<MTLComputePipelineState> pull_runs_pipeline(void)
{
    static id<MTLComputePipelineState> made;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:PULL_SOURCE] options:nil error:&e];
        id<MTLFunction> f = [l newFunctionWithName:@"pull_runs"];
        made = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
        if (made && made.maxTotalThreadsPerThreadgroup < PULL_RUN_MAX) made = nil;
        if (!made) fprintf(stderr, "victory_metal: VICTORY_METAL_PULL_MERGE: the runs' sums did not build; no run is merged: %s\n", e.localizedDescription.UTF8String ?: "?");
    });
    return made;
}
// The scratch ring and its header (the place to take next and the counters, which the GPU keeps), made at the first
// pulled draw; nil where that fails (pulled draws then draw nothing, and are counted).
static id<MTLBuffer> pull_ring(void)
{
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        if (!pull_prep_pipeline()) return;
        id<MTLBuffer> ring = [device newBufferWithLength:PULL_RING_BYTES options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
        id<MTLBuffer> head = [device newBufferWithLength:4 * PH_WORDS options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
        if (!ring || !head) {
            fprintf(stderr, "victory_metal: mesh pull: NO %llu MiB SCRATCH RING: pulled draws draw nothing (run without VICTORY_METAL_MESH_PULL)\n", PULL_RING_BYTES >> 20);
            return;
        }
        memset(head.contents, 0, 4 * PH_WORDS);
        ring.label = @"mesh pull scratch ring";
        make_resident_now(ring);
        make_resident_now(head);
        pfence[0] = [device newFence];
        pfence[1] = [device newFence];
        pfence_armed[0] = pfence_armed[1] = 0;
        pull_head_buf = head;
        pull_ring_buf = ring;
        fprintf(stderr, "victory_metal: mesh pull (VICTORY_METAL_MESH_PULL): a %llu MiB scratch ring; kernels %s; their dispatches %s\n",
                PULL_RING_BYTES >> 20,
                pull_ahead() ? "wait for the vertex stage of the pulled pass before the last (VICTORY_METAL_MESH_PULL_AHEAD=1)"
                             : "wait for the vertex stage of the last pulled pass",
                pull_sort() ? "by compute pipeline (VICTORY_METAL_MESH_PULL_SORT=1)" : "in the draws' order");
    });
    return pull_ring_buf;
}
// VICTORY_METAL_GPU_TIMES: an encoder with pulled draws (`gt_rec.pull`): the kernels' compute encoder (kind 0), or a
// render pass (kind 1) with its vertex and fragment stages (`vms` below 0: no stage timestamps).
static void pull_gpu_note(int kind, double ms, double vms, double fms)
{
    os_unfair_lock_lock(&pull_lock);
    if (kind == 0) { pull_kernel_ms += ms; pull_kernel_n++; }
    else if (kind == 1) { pull_pass_ms += ms; pull_pass_n++; if (vms >= 0) { pull_pass_vms += vms; pull_pass_fms += fms; } }
    os_unfair_lock_unlock(&pull_lock);
}

// What the converter's emulated stages read at buffer 5 (object and mesh).
struct __attribute__((packed)) draw_info {
    uint16_t index_type;
    uint8_t topology, threads_per_patch;
    uint16_t primitives_per_mesh_group, object_group_vertices, mesh_group_primitives;
    uint16_t geometry_instances, patches_per_object_group, control_points;
    uint64_t index_buffer;
};
_Static_assert(sizeof(struct draw_info) == 24, "the converter's draw info is 24 bytes");

// VICTORY_METAL_PULL_BATCH: the run of passes that begins with the pass whose K_PASS is at word `at`: the word after its
// last pass with a prep of ours (pulled draws, other indirect draws) and, in `passes`, how many have one; 0 where the
// first pass has none, or no pass after it does. A run is passes and barriers: any other command outside a pass ends it.
static u64 pull_batch_end(const u64 *w, u64 words, u64 at, u64 *passes)
{
    u64 end = 0, pulled = 0, prepped = 0;
    for (u64 i = at; i < words;) {
        u64 h = w[i], l = (h >> 16) & 0xffff, k = h & 0xffff;
        if (!l || i + l > words || (k != K_BARRIER && k != K_PASS)) break;
        i += l;
        if (k == K_BARRIER) continue;
        int pulls = 0, preps = 0;
        while (i < words) {
            h = w[i]; l = (h >> 16) & 0xffff; k = h & 0xffff;
            if (!l || i + l > words || k == K_PASS) break;
            if (k == K_PARGS) pulls = preps = 1;
            else if (k == K_INDIRECT) preps = 1;
            i += l;
            if (k == K_END_PASS) break;
        }
        if (!preps && !prepped) break;
        pulled += (u64)pulls;
        if (pulled > PULL_BATCH_MAX) break;
        if (preps && ++prepped > 1) end = i;
    }
    *passes = prepped;
    return end;
}
// Whether the ring has room for runs: the most a pass or a run took (PH_PASS_MOST) is at most a quarter of it. Two runs
// after one another share the ring (VICTORY_METAL_MESH_PULL_AHEAD), so one that is twice as large still fits.
static int pull_batch_room(void)
{
    return pull_head_buf && ((const volatile uint32_t *)pull_head_buf.contents)[PH_PASS_MOST] <= PULL_RING_BYTES / 4;
}

static float as_float(u64 bits)
{
    uint32_t b = (uint32_t)bits;
    float f;
    memcpy(&f, &b, 4);
    return f;
}

// The stages a fence or barrier waits for or covers in a render pass.
static const MTLRenderStages ALL_RENDER = MTLRenderStageVertex | MTLRenderStageFragment | MTLRenderStageObject | MTLRenderStageMesh;

// Report the first few command buffers that caused GPU errors (not the victims
// of an earlier fault, code 1).
// With the submit lock held, before a command buffer is made (every place that makes one): a queue noted as taking
// no more submissions is replaced. `queue`, `fence` and `gfence` are read and written under the submit lock alone
// (each command buffer is made, encoded and committed under it), so they change here with no reader beside; the
// old ones are kept (`dead_queues`): their buffers still in flight come back through them. The fences are new too:
// one updated by an encoder of an ignored buffer is never updated for a waiter on the new queue. The new queue's
// first buffer is ours and only updates both new fences, so no encoder after it waits for a fence nothing has
// updated; its completed handler says whether the new queue runs. At most three times a run, two seconds apart
// (a queue that dies at once again is a fault that repeats, not one to hide).
static NSMutableArray *dead_queues;
static void recover_queue_locked(void)
{
    if (!atomic_load(&queue_dead)) return;
    static int made, gave_up;
    static u64 last_ns;
    if (gave_up) return;
    u64 now = now_ns();
    if (last_ns && now - last_ns < 2000000000ull) return;
    if (made >= 3) {
        gave_up = 1;
        fprintf(stderr, "victory_metal: the command queue takes no submissions again after 3 new queues; left as it is\n");
        return;
    }
    last_ns = now;
    made++;
    @autoreleasepool {
        id<MTLCommandQueue> nq = [device newCommandQueueWithMaxCommandBufferCount:256];
        id<MTLFence> nf = [device newFence], ng = [device newFence];
        if (!nq || !nf || !ng) {
            fprintf(stderr, "victory_metal: the command queue takes no submissions, and no new queue or fence could be made (try %d of 3)\n", made);
            return;
        }
        os_unfair_lock_lock(&residency_lock);
        [nq addResidencySet:residency];
        os_unfair_lock_unlock(&residency_lock);
        if (!dead_queues) dead_queues = [NSMutableArray new];
        [dead_queues addObject:queue];
        [dead_queues addObject:fence];
        if (gfence) [dead_queues addObject:gfence];
        queue = nq;
        fence = nf;
        gfence = ng;
        // (Pictures on the display's own queue wait for signals of the dead queue's buffers, which never come.)
        if (fg_event && fg_event.signaledValue < fg_event_value) fg_event.signaledValue = fg_event_value;
        fg_road_slot = fg_mfx_last = -1;
        // Discard inputs whose copies were on the retired queue. Neither
        // temporal path can trust that queue's history.
        memset(&fg_pin, 0, sizeof fg_pin);
        up_previous = (struct upscale_history){0};
        os_unfair_lock_lock(&up_lock);
        if (up_state == 1 || up_state == 3) {
            ++up_ticket;
            up_state = 0;
        }
        os_unfair_lock_unlock(&up_lock);
        // (The dead queue runs nothing more: no vertex stage of its passes is left to wait for.)
        for (int s = 0; s < 2; s++) {
            if (pfence[s]) { [dead_queues addObject:pfence[s]]; pfence[s] = [device newFence]; }
            pfence_armed[s] = 0;
        }
        atomic_store(&queue_raw, (__bridge void *)nq);
        atomic_store(&queue_dead, 0);
        const int n = made;
        id<MTLCommandBuffer> first = [nq commandBuffer];
        id<MTLBlitCommandEncoder> b = [first blitCommandEncoder];
        [b updateFence:nf];
        [b updateFence:ng];
        [b endEncoding];
        [first addCompletedHandler:^(id<MTLCommandBuffer> done) {
            if (done.status == MTLCommandBufferStatusError) {
                note_revoked(done);
                fprintf(stderr, "victory_metal: new command queue %d of 3: its first command buffer failed: code %ld, %s\n", n,
                        (long)done.error.code, done.error.localizedDescription.UTF8String ?: "?");
            } else {
                fprintf(stderr, "victory_metal: new command queue %d of 3 runs command buffers\n", n);
            }
        }];
        [first commit];
        fprintf(stderr, "victory_metal: the command queue took no more submissions (code 4): a new queue and new fences made (%d of 3)\n", n);
    }
}

static const char *encoder_state(MTLCommandEncoderErrorState s)
{
    switch (s) {
    case MTLCommandEncoderErrorStateCompleted: return "completed";
    case MTLCommandEncoderErrorStateAffected: return "affected";
    case MTLCommandEncoderErrorStatePending: return "pending";
    case MTLCommandEncoderErrorStateFaulted: return "FAULTED";
    default: return "unknown";
    }
}

static void report_error(id<MTLCommandBuffer> done, u64 serial)
{
    static _Atomic u64 said, said_code1;
    NSError *e = done.error;
    // Before the limits below: a queue that died is noted however many errors were said.
    note_revoked(done);
    if (e.code == 1) {
        if (atomic_fetch_add(&said_code1, 1) >= 4) return;
    } else if (atomic_fetch_add(&said, 1) >= 10) {
        return;
    }
    say_memory("a GPU error");
    fprintf(stderr, "victory_metal: command buffer %llu failed: code %ld, %s\n", serial, (long)e.code,
            e.localizedDescription.UTF8String ?: "?");
    // VICTORY_METAL_ERROR_DETAIL=1: the buffer's encoders by state, and each faulted or affected one (at most 12)
    // with its label and the last pipelines it set (its signposts, the last 6).
    if (!error_detail()) return;
    NSArray<id<MTLCommandBufferEncoderInfo>> *infos = e.userInfo[MTLCommandBufferEncoderInfoErrorKey];
    if (!infos.count) {
        fprintf(stderr, "victory_metal:   no encoder status came with the error\n");
        return;
    }
    unsigned long by[5] = {0, 0, 0, 0, 0};
    for (id<MTLCommandBufferEncoderInfo> info in infos) {
        NSInteger s = info.errorState;
        by[s >= 0 && s < 5 ? s : 0]++;
    }
    fprintf(stderr, "victory_metal:   %lu encoders: %lu completed, %lu faulted, %lu affected, %lu pending, %lu unknown\n",
            (unsigned long)infos.count, by[MTLCommandEncoderErrorStateCompleted], by[MTLCommandEncoderErrorStateFaulted],
            by[MTLCommandEncoderErrorStateAffected], by[MTLCommandEncoderErrorStatePending], by[MTLCommandEncoderErrorStateUnknown]);
    int shown = 0;
    unsigned long at = 0;
    for (id<MTLCommandBufferEncoderInfo> info in infos) {
        MTLCommandEncoderErrorState s = info.errorState;
        if ((s == MTLCommandEncoderErrorStateFaulted || s == MTLCommandEncoderErrorStateAffected) && shown < 12) {
            NSArray<NSString *> *posts = info.debugSignposts;
            NSUInteger from = posts.count > 6 ? posts.count - 6 : 0;
            NSString *last = [[posts subarrayWithRange:NSMakeRange(from, posts.count - from)] componentsJoinedByString:@"; "];
            fprintf(stderr, "victory_metal:   encoder %lu %s: %s; %lu pipelines set%s%s\n", at, encoder_state(s),
                    info.label.UTF8String ?: "(no label)", (unsigned long)posts.count, posts.count ? ", the last: " : "",
                    last.UTF8String ?: "");
            shown++;
        }
        at++;
    }
}

// 7: encodes one stream into one command buffer and commits it. `serial`
// gets the number the completion word reaches when the GPU has finished it.
// `bad` names the word where decoding stopped, when it did.
// `prepared_ago`, `queued_ago`: how many ns before this call the title's submission it is of began (its call to us), and
// was handed to the thread that calls this; 0: not known (`gap_note`).
struct submit_args { u64 stream, words, ok, serial, bad, prepared_ago, queued_ago; };
static id<MTLCounterSet> gt_set;
// VICTORY_METAL_GPU_TIMES=1: GPU timestamps at the start and end of every
// compute, render and blit encoder, summed per kind and printed every 5 s with the
// five longest encoders (their dispatch or draw count, the first dispatch's
// groups and threads, a pass's size). For finding what the GPU time is spent
// on; off by default (a counter sample buffer is made for every submission).
#define GT_MAX 1024
// `cause`: a compute encoder's ENC_* (why it was opened); render and blit go by `kind`. `loads`, `stores`:
// a render pass's attachments (colour, depth, stencil) with load action Load and store action Store.
// `chain`, `how`, `ind`, `ipipe`: a compute encoder's place in a VICTORY_METAL_SPLIT_FNV chain (1 on, 0 none),
// what it runs there (0 a dispatch, 1 an indirect dispatch, 2 only the clamp of one, 3 the work its encoder held
// before the chain's first dispatch), its indirect dispatch records and their first pipeline.
// `prep`: a render pass's jobs in the compute encoder just before it (indirect clamps, merged runs, rectangle
// expansions); `first`: its first draw command (DK_*); `mesh_first`: its mesh draw commands before its first
// vertex one; `vtx`: whether it has a vertex one.
struct gt_rec { uint32_t kind, calls, w, h, gx, gy, gz, tx, ty, tz, cause, loads, stores, chain, how, ind, prep, first, mesh_first; uint16_t vtx, after_metalfx; uint32_t cont, dcmds, pull, pchg; u64 pipe, ipipe, groups, root, lastp; };
// `pchg`, `lastp`: the pipelines an encoder sets one after another (a change counts, the first too) and the last one:
// how many pipelines share the time given to its first (`gpu by pipeline` lines), and so how sure that is.
// The timestamps' own cost, every 5 s in the "gpu by pass" line (VICTORY_METAL_GPU_BY_PASS): CPU time making counter sample buffers and copying
// the records on the submitting thread [0], and reading and summing them on the completion thread [1].
static _Atomic u64 gt_own_ns[2], gt_own_buffers;
// `dcmds`: a render pass's draw commands of every kind (`calls` leaves the indirect ones out; a merged run is one).
// `root`: the listed pipeline that began the VICTORY_METAL_SPLIT_FNV chain a compute encoder is a place of (several
// may be listed: each one's chain is summed and printed apart).
// `cont`: a render pass that continues the one before (`bpx_one`): 1 with no pass prep jobs, 2 with.
// `groups`: a compute encoder's thread groups, its dispatches' by their sizes and, with VICTORY_METAL_SPLIT_FNV,
// its indirect dispatches' by their clamped arguments, read back after the command buffer: a `gq_job` each,
// its records copied from the scratch at the command buffer's end (the scratch is not reused before then).
struct gq_job { int rec; uint32_t records; u64 off; };
// Draw commands as the GPU timestamps see them: a render pass's vertex stage start is sampled at the boundary of
// its vertex stage, and draws through the converter's mesh path (mesh pipelines, the geometry emulation,
// merged runs) run object and mesh stages instead.
enum { DK_NONE, DK_VERTEX, DK_VERTEX_INDIRECT, DK_MESH, DK_MESH_INDIRECT, DK_PULL, DK_KINDS };
static const char *const dk_name[DK_KINDS] = {"no draw", "vertex", "vertex indirect", "mesh", "mesh indirect", "mesh pull"};
// Mesh draw commands before the first vertex one: none (a vertex draw first), 1-3, 4-15, 16 or more, all of the
// pass's (no vertex draw); passes with no draw go by DK_NONE.
#define MF_CLASSES 5
static int mf_class(const struct gt_rec *r)
{
    return !r->vtx ? 4 : r->mesh_first == 0 ? 0 : r->mesh_first < 4 ? 1 : r->mesh_first < 16 ? 2 : 3;
}
static const char *const mf_name[MF_CLASSES] = {"vertex first", "1-3", "4-15", "16+", "no vertex draw"};
// Render pass gaps by attachments x pass area (pixels): none, under 0.5 M, 0.5-2 M, 2-8 M, 8 M or more.
#define RG_CLASSES 5
static int rg_class(u64 px) { return px == 0 ? 0 : px < 500000 ? 1 : px < 2000000 ? 2 : px < 8000000 ? 3 : 4; }
static const char *const rg_class_name[RG_CLASSES] = {"0", "<0.5M", "0.5-2M", "2-8M", ">=8M"};
// Render pass times by draw commands: none, 1, 2-7, 8-31, 32 or more.
#define DC_CLASSES 5
static int dc_class(uint32_t n) { return n == 0 ? 0 : n == 1 ? 1 : n < 8 ? 2 : n < 32 ? 3 : 4; }
static const char *const dc_class_name[DC_CLASSES] = {"no draw", "1", "2-7", "8-31", "32+"};
// VICTORY_METAL_GPU_BY_PASS=1 (it turns the GPU timestamps above on by itself; off by default): every 5 s, every
// timed encoder's GPU time summed by what it is: its kind (compute, render, blit), why it was opened (compute: ENC_*),
// its first pipeline (a handle: `victory-gpu` logs each handle's shader hashes, "metal render pipeline" and "metal
// compute pipeline"), and a render pass's size. One line a row, the costliest BP_TOP and the rest in one line, after a
// head line with the window's presents and wall time (for ms a frame), the command buffers' GPU time (their union, and
// the idle time between one's end and the next one's start), what the fully timed command buffers spent outside their
// encoders (gaps between encoders, before the first and after the last), and the instrument's own CPU time.
// Log only: a reader sums the rows over windows and divides by the presents for ms a frame.
static int bp_on(void)
{
    static int on = -1;
    if (on < 0) { const char *v = getenv("VICTORY_METAL_GPU_BY_PASS"); on = v && v[0] && strcmp(v, "0") != 0; }
    return on;
}
static os_unfair_lock gt_lock = OS_UNFAIR_LOCK_INIT;
#define BP_MAX 2048
#define BP_TOP 100
// Under gt_lock. `split`: render passes with their vertex and fragment stages apart (four samples).
static struct bp_row { uint32_t kind, cause, w, h; u64 pipe, n, calls, pchg, split; double ms, vms, fms; } bp[BP_MAX];
static int bp_n;
static u64 bp_lost, bp_cbs, bp_full_cbs, bp_untimed;
static double bp_last_end, bp_busy_ms, bp_idle_ms, bp_full_ms, bp_union_ms, bp_gaps_ms, bp_edges_ms;
// A command buffer's GPU span (a title's or a present's) in the busy and idle sums: they complete in about the
// order they ran on the one queue, so the idle time is what lies between one's end and the next one's start.
static void bp_cb_note(id<MTLCommandBuffer> done)
{
    if (!bp_on() || done.status != MTLCommandBufferStatusCompleted || done.GPUEndTime <= done.GPUStartTime) return;
    const double s = done.GPUStartTime, e = done.GPUEndTime;
    os_unfair_lock_lock(&gt_lock);
    bp_cbs++;
    if (bp_last_end > 0 && s > bp_last_end && s - bp_last_end < 1.0) bp_idle_ms += (s - bp_last_end) * 1e3;
    if (e > bp_last_end) { bp_busy_ms += (e - (s > bp_last_end ? s : bp_last_end)) * 1e3; bp_last_end = e; }
    os_unfair_lock_unlock(&gt_lock);
}
static void bp_add(const struct gt_rec *r, double ms, double vms, double fms)
{
    const uint32_t cause = r->kind == 0 ? r->cause : 0, w = r->kind == 1 ? r->w : 0, h = r->kind == 1 ? r->h : 0;
    int g = -1;
    for (int j = 0; j < bp_n; j++)
        if (bp[j].pipe == r->pipe && bp[j].kind == r->kind && bp[j].cause == cause && bp[j].w == w && bp[j].h == h) { g = j; break; }
    if (g < 0) {
        if (bp_n == BP_MAX) { bp_lost++; return; }
        g = bp_n++;
        memset(&bp[g], 0, sizeof bp[g]);
        bp[g].kind = r->kind; bp[g].cause = cause; bp[g].w = w; bp[g].h = h; bp[g].pipe = r->pipe;
    }
    bp[g].ms += ms; bp[g].n++; bp[g].calls += r->kind == 1 ? r->dcmds : r->calls; bp[g].pchg += r->pchg;
    if (vms >= 0) { bp[g].vms += vms; bp[g].fms += fms; bp[g].split++; }
}
// Under gt_lock, once a window (`wall_ns`, 0 for the first): the lines, then a new window.
static void bp_say(u64 wall_ns)
{
    if (wall_ns) {
        const u64 own0 = atomic_exchange(&gt_own_ns[0], 0), own1 = atomic_exchange(&gt_own_ns[1], 0), bufs = atomic_exchange(&gt_own_buffers, 0);
        fprintf(stderr, "victory_metal: gpu by pass (5 s, %llu presents, wall %.1f ms): command buffers %llu, busy %.1f ms, idle between "
                "command buffers %.1f ms; fully timed command buffers %llu (%.1f ms): encoders %.1f ms (their union), gaps between "
                "encoders %.1f ms, before the first and after the last %.1f ms; encoders untimed %llu, rows lost %llu; own cost: "
                "submit thread %.2f ms, completion thread %.2f ms, sample buffers %llu (%.1f MiB)\n",
                atomic_exchange(&bp_presents, 0), (double)wall_ns / 1e6, bp_cbs, bp_busy_ms, bp_idle_ms, bp_full_cbs, bp_full_ms,
                bp_union_ms, bp_gaps_ms, bp_edges_ms, bp_untimed, bp_lost, (double)own0 / 1e6, (double)own1 / 1e6, bufs,
                (double)bufs * 8.0 * 4 * GT_MAX / 1048576.0);
        static const char kc[3] = {'c', 'r', 'b'};
        for (int t = 0; t < BP_TOP; t++) {
            int best = -1;
            for (int j = 0; j < bp_n; j++) if (bp[j].ms > 0 && (best < 0 || bp[j].ms > bp[best].ms)) best = j;
            if (best < 0) break;
            const struct bp_row *b = &bp[best];
            fprintf(stderr, "victory_metal: gpu pass %c %#llx fnv %016llx cause %u size %ux%u: %.3f ms, %llu encoders, %llu calls, "
                    "%.2f pipelines an encoder; vertex %.3f ms, fragment %.3f ms in %llu split\n",
                    kc[b->kind < 3 ? b->kind : 2], b->pipe, b->kind == 0 ? pf_find(b->pipe) : 0ull, b->cause, b->w, b->h, b->ms, b->n,
                    b->calls, b->n ? (double)b->pchg / (double)b->n : 0.0, b->vms, b->fms, b->split);
            bp[best].ms = -bp[best].ms - 1.0;
        }
        double rest[3] = {0, 0, 0}; u64 rest_n[3] = {0, 0, 0}, rows = 0;
        for (int j = 0; j < bp_n; j++)
            if (bp[j].ms > 0) { const int k = bp[j].kind < 3 ? (int)bp[j].kind : 2; rest[k] += bp[j].ms; rest_n[k] += bp[j].n; rows++; }
        fprintf(stderr, "victory_metal: gpu pass rest: %llu rows; compute %.3f ms in %llu, render %.3f ms in %llu, blit %.3f ms in %llu\n",
                rows, rest[0], rest_n[0], rest[1], rest_n[1], rest[2], rest_n[2]);
    }
    bp_n = 0; bp_lost = 0; bp_cbs = 0; bp_full_cbs = 0; bp_untimed = 0;
    bp_busy_ms = 0; bp_idle_ms = 0; bp_full_ms = 0; bp_union_ms = 0; bp_gaps_ms = 0; bp_edges_ms = 0;
}
static int gt_enabled(void)
{
    static int on = -1;
    if (on < 0) {
        on = 0;
        if ((getenv("VICTORY_METAL_GPU_TIMES") || bp_on()) && [device supportsCounterSampling:MTLCounterSamplingPointAtStageBoundary]) {
            for (id<MTLCounterSet> cs in device.counterSets)
                if ([cs.name isEqualToString:MTLCommonCounterSetTimestamp]) { gt_set = cs; on = 1; }
        }
        fprintf(stderr, "victory_metal: GPU timestamps per encoder %s\n", on ? "on" : "off (VICTORY_METAL_GPU_TIMES and VICTORY_METAL_GPU_BY_PASS unset, or not supported)");
    }
    return on;
}
// GT_GAP_BEGIN
enum { GT_GAP_UNSAMPLED = ENC_CAUSES + 2, GT_GAP_FX, GT_GAP_KINDS };
static int gt_gap_bucket(const struct gt_rec *next, int across)
{
    // A skipped sample can hide other work. Even with both neighbors sampled
    // this interval includes any waits, not just MetalFX's own encoders.
    if (across) return GT_GAP_UNSAMPLED;
    if (next->after_metalfx) return GT_GAP_FX;
    if (next->kind == 1) return ENC_CAUSES;
    if (next->kind == 2) return ENC_CAUSES + 1;
    return next->cause < ENC_CAUSES ? (int)next->cause : ENC_TITLE;
}
static double gt_span_ms(uint64_t a, uint64_t b, double ns_per_tick, double cb_ms)
{
    if (!a || !b || a == ~0ull || b == ~0ull || b < a || !isfinite(ns_per_tick) || ns_per_tick <= 0 ||
        !isfinite(cb_ms) || cb_ms <= 0) return -1;
    // A span must fit the enclosing command buffer. Allow 1% and 10 us
    // for the difference between the calibrated counter and GPU timestamps.
    double ms = (double)(b - a) * ns_per_tick / 1e6;
    return isfinite(ms) && ms <= cb_ms * 1.01 + 0.01 ? ms : -1;
}
// GT_GAP_END
static struct {
    int clock_set; u64 cpu0, gpu0; double ns_per_tick;
    // By encoder kind: 0 compute, 1 render, 2 blit.
    double ms[3]; u64 enc[3], calls[3], submits, last_ns;
    double top_ms[5]; struct gt_rec top[5];
    // Render passes summed per size (the top five hide how many small ones add up).
    struct { uint32_t w, h; u64 passes, draws; double ms; } sz[32];
    // GPU time between one encoder's end and the next one's start in the same command buffer, by the
    // next encoder (gt_gap_bucket). Keep valid gaps over one second in the totals.
    double gap_ms[GT_GAP_KINDS];
    u64 gap_n[GT_GAP_KINDS], gap_none, gap_unsampled, gap_invalid, gap_long, max_n, full_cbs, untimed;
    // Compute encoders' time by what opened them (ENC_*), and how much of an encoder's time ran beside another
    // encoder's of the same command buffer, from the same timestamps: a compute encoder beside a render pass's
    // vertex stage [0] and beside its fragment stage [1], a compute encoder beside another compute encoder [2],
    // a pass's vertex stage beside another pass's fragment stage [3]. One fence orders every encoder, so
    // anything here is what VICTORY_METAL_RR_FRAG_WAIT lets through.
    double cause_ms[ENC_CAUSES], beside_ms[4];
    u64 cause_n[ENC_CAUSES];
    // The gaps before render passes again: by the encoder before (compute by cause, ENC_CAUSES render,
    // + 1 blit, + 2 after encoders without timestamps); by the pass's loaded attachments x area; and,
    // after a render pass, by that pass's stored and this pass's loaded attachments x area.
    double rg_prev_ms[ENC_CAUSES + 3], rg_load_ms[RG_CLASSES], rg_rr_ms[RG_CLASSES][RG_CLASSES];
    u64 rg_prev_n[ENC_CAUSES + 3], rg_load_n[RG_CLASSES], rg_rr_n[RG_CLASSES][RG_CLASSES];
    // And by the encoder before as render (0), compute (1), blit or without timestamps (2): crossed with whether
    // the pass had jobs in the compute encoder before it; with its first draw command; with its mesh draw
    // commands before its first vertex one (passes with draws).
    double rg_prep_ms[2][3], rg_first_ms[DK_KINDS][3], rg_mf_ms[MF_CLASSES][3];
    u64 rg_prep_n[2][3], rg_first_n[DK_KINDS][3], rg_mf_n[MF_CLASSES][3];
    // Render passes that continue the one before (`gt_rec.cont`; [1] with no pass prep jobs, [2] with), and all
    // the others ([0]): their time, their draws, and the gaps before them.
    double cont_ms[3], cont_gap_ms[3];
    u64 cont_n[3], cont_draws[3], cont_gap_n[3];
    // Render pass times (vertex stage start to fragment stage end, so with what the pass waited between its
    // stages) by loaded attachments x area crossed with draw commands, and by stored attachments x area: what a
    // pass costs with few draws at each class is its loads and stores, what grows with the draws is their work.
    double pl_ms[RG_CLASSES][DC_CLASSES], ps_ms[RG_CLASSES];
    u64 pl_n[RG_CLASSES][DC_CLASSES], ps_n[RG_CLASSES];
    // Render passes' stages (four samples an encoder), by the pass's first draw command (DK_*) and by its draw commands
    // (DC_CLASSES): [0] the vertex stage (start to end), [1] between the vertex stage's end and the fragment
    // stage's start, [2] the fragment stage; passes with all four timestamps, and those without (a stage that
    // did not run leaves no timestamp).
    double st_first_ms[DK_KINDS][3], st_dc_ms[DC_CLASSES][3];
    u64 st_first_n[DK_KINDS], st_dc_n[DC_CLASSES], st_none, two_only;
} gt;
// VICTORY_METAL_GPU_TIMES=1 also sums compute encoders by their first pipeline (under gt_lock): the 10
// costliest every 5 s, to find the shaders worth a concurrent encoder (VICTORY_METAL_CONCURRENT_PIPES).
#define GP_MAX 512
static u64 gp_h[GP_MAX], gp_enc[GP_MAX], gp_calls[GP_MAX], gp_pchg[GP_MAX];
static double gp_ms[GP_MAX];
static int gp_n;
// And render passes by the first render pipeline they set (a pass has many: its time goes to the first, as a
// compute encoder's does), with the passes' vertex stage and fragment stage times apart (four samples an encoder): the 30
// costliest every 5 s. `victory-gpu` logs each handle's shaders ("metal render pipeline").
#define GR_MAX 1024
static u64 gr_h[GR_MAX], gr_enc[GR_MAX], gr_calls[GR_MAX], gr_pchg[GR_MAX];
static uint32_t gr_w[GR_MAX], gr_h_px[GR_MAX]; // the size of the first pass counted
static double gr_ms[GR_MAX], gr_vms[GR_MAX], gr_fms[GR_MAX];
static int gr_n;
// How many of each the 5 s lines name (the rest are summed in a line of their own).
#define GP_TOP 30
// Four samples an encoder (`GT_AT`): its start and end, and for a render pass (start of its vertex stage, end of its
// fragment stage) also the end of its vertex stage and the start of its fragment stage, so a pass's time splits
// into its geometry (vertex, or object and mesh stages as far as the GPU counts them there), the wait between the
// stages and its fragments. 4 x GT_MAX timestamps are the 32768 bytes a counter sample buffer may hold; where the
// device gives no buffer of that many (seen right after a command queue was replaced, with the old queue's
// buffers still holding theirs), that command buffer takes two an encoder as before and its passes' stages are
// not split: `gt_q` is the samples an encoder of the command buffer at hand (4 or 2), kept with it, so buffers
// of both kinds in flight are each read as they were written.
#define GT_AT(i) (gt_q * (i))
// VICTORY_METAL_GPU_TIMES, for merging direct mesh draws (log only; written under the submit lock): the direct
// mesh draws (K_DRAW_MESH), the runs they form (draws one after another in a pass with one render pipeline and
// only arguments between: what one merged draw could take), the runs of one draw, the draws that follow another
// direct mesh draw but start a new run, by the first command other than arguments between the two, and of those
// the ones whose pipeline is the same (another depth-stencil state, or other state between).
static _Atomic u64 dm_draws, dm_runs, dm_single, dm_same_pipe, dm_break[32];
// And render pipelines by pass: passes that set one, the pipelines set (changes of pipeline), the different ones,
// the sets of a pipeline the pass had set before (A, B, A: what sorting a pass's draws by pipeline would join),
// and passes by their different pipelines (1, 2-3, 4-7, 8-15, 16 or more).
static _Atomic u64 pp_passes, pp_sets, pp_distinct, pp_returns, pp_hist[5];
// The same by pass size, for the sizes seen first in a window (under the submit lock; read with `gt_lock` held
// too, so a line may miss a pass): where the sets of a pipeline set before are (shadow maps, the G-buffer).
#define PPZ 16
static struct { uint32_t w, h; u64 passes, sets, distinct, returns; } pp_sz[PPZ];
// VICTORY_METAL_SPLIT_FNV's chains (under gt_lock): encoders by place, pipeline and what they run, and the
// chains begun (their first encoders timed).
#define SWT_MAX 2048
static struct { uint32_t place, how, gx, gy, gz, tx, ty, tz; u64 pipe, ipipe, enc, calls, ind, groups, root; double ms; } swt[SWT_MAX];
static int swt_n;
static u64 swt_chains;
// VICTORY_METAL_AB=bounds: the GPU time of the two chains' compute encoders (by their first pipeline, as the "gpu by
// compute pipeline" lines) by the half their command buffer ran in, and the command buffers; under gt_lock.
// And of all compute encoders ([2]).
static double nb_ab_ms[2][3];
static u64 nb_ab_n[2][3], nb_ab_cbs[2], nb_said_ns;
static void nb_say(int half)
{
    char line[768];
    os_unfair_lock_lock(&gt_lock);
    if (half) nb_ab_cbs[half - 1]++;
    const u64 now = now_ns();
    if (!nb_said_ns) nb_said_ns = now;
    const int due = now - nb_said_ns >= 5000000000ull;
    if (due) {
        // The listed programs (by the title's hash) a dispatch has run without bounds checks so far.
        int used = 0;
        os_unfair_lock_lock(&nb_lock);
        for (int i = 0, n = atomic_load(&nb_n); i < n; i++) {
            int seen = !nb[i].used;
            for (int j = 0; n <= 256 && j < i; j++) if (nb[j].used && nb[j].title == nb[i].title) seen = 1;
            used += !seen;
        }
        const int built = atomic_load(&nb_n);
        os_unfair_lock_unlock(&nb_lock);
        // (Without VICTORY_METAL_AB=bounds no halves: that the programs run so, alone.)
        if (!half)
            snprintf(line, sizeof line, "victory_metal: nobounds (5 s): programs %d of %d; pipelines without checks %d, their dispatches %llu; first pipelines without them %llu\n",
                     used, nb_listed, built, atomic_exchange(&nb_runs, 0), atomic_load(&nb_first));
        else if (strcmp(ab_name(), "bounds") != 0)
            snprintf(line, sizeof line, "victory_metal: ab %s (5 s): programs %d; A 2815 %.3f/%llu, 4e65 %.3f/%llu, all compute %.3f/%llu; B 2815 %.3f/%llu, "
                 "4e65 %.3f/%llu, all compute %.3f/%llu; command buffers A %llu, B %llu; second pipelines %d, their dispatches %llu; programs with none: alike %llu, NOT MADE %llu, "
                 "without bounds checks %llu, not asked %llu; first pipelines without them %llu\n", ab_name(), used,
                 nb_ab_ms[0][0], nb_ab_n[0][0], nb_ab_ms[0][1], nb_ab_n[0][1], nb_ab_ms[0][2], nb_ab_n[0][2], nb_ab_ms[1][0], nb_ab_n[1][0],
                 nb_ab_ms[1][1], nb_ab_n[1][1], nb_ab_ms[1][2], nb_ab_n[1][2], nb_ab_cbs[0], nb_ab_cbs[1], built, atomic_exchange(&nb_runs, 0),
                 atomic_load(&nb_none[0]), atomic_load(&nb_none[1]), atomic_load(&nb_none[2]), atomic_load(&nb_none[3]), atomic_load(&nb_first));
        else snprintf(line, sizeof line, "victory_metal: ab bounds (5 s): programs %d of %d; A 2815 %.3f/%llu, 4e65 %.3f/%llu; B 2815 %.3f/%llu, "
                 "4e65 %.3f/%llu; command buffers A %llu, B %llu; pipelines without checks %d, their dispatches %llu\n", used, nb_listed,
                 nb_ab_ms[0][0], nb_ab_n[0][0], nb_ab_ms[0][1], nb_ab_n[0][1], nb_ab_ms[1][0], nb_ab_n[1][0], nb_ab_ms[1][1],
                 nb_ab_n[1][1], nb_ab_cbs[0], nb_ab_cbs[1], built, atomic_exchange(&nb_runs, 0));
        memset(nb_ab_ms, 0, sizeof nb_ab_ms); memset(nb_ab_n, 0, sizeof nb_ab_n); memset(nb_ab_cbs, 0, sizeof nb_ab_cbs);
        nb_said_ns = now;
    }
    os_unfair_lock_unlock(&gt_lock);
    if (due) fputs(line, stderr);
}
// The frames' times by half, from one present to the next (the "ab frames" and "ab clearpass" lines), and since
// the mesh pull line before (its own, for the switches whose halves are its windows): their sum, the frames of
// over 100 ms and the longest. A frame is of the half its present ends (`half`: 0 A, 1 B, -1 none); under the
// submit lock.
enum { CPF_NS, CPF_SLOW, CPF_WORST, CPF_N };
static _Atomic u64 cp_frames[3][CPF_N]; // A, B, the mesh pull window
static void cp_frame(int half)
{
    static u64 last;
    const u64 now = now_ns(), took = last ? now - last : 0;
    last = now;
    if (!took) return;
    for (int k = 0; k < 2; k++) {
        const int h = k ? 2 : half;
        if (h < 0) continue;
        atomic_fetch_add(&cp_frames[h][CPF_NS], took);
        if (took > 100000000ull) atomic_fetch_add(&cp_frames[h][CPF_SLOW], 1);
        if (took > atomic_load(&cp_frames[h][CPF_WORST])) atomic_store(&cp_frames[h][CPF_WORST], took);
    }
}
// A present (under the submit lock): the frame it ends counted for its half, and the half turned where the halves
// are blocks of presents (`ab_by_frames`).
static void present_half(void)
{
    if (ab_by_frames()) {
        static u64 presents;
        const int b = atomic_load(&ab_b);
        atomic_fetch_add(&cp_presents[b], 1);
        cp_frame(b);
        if (++presents % AB_FRAMES == 0) atomic_store(&ab_b, !b);
    } else if (atomic_load(&cp_last)) {
        atomic_fetch_add(&cp_presents[atomic_load(&cp_last) - 1], 1);
        cp_frame(atomic_load(&cp_last) - 1);
    } else cp_frame(-1);
}
// The text of them for `h`, which starts again.
static int cp_frame_text(char *line, size_t size, int h)
{
    const u64 ns = atomic_exchange(&cp_frames[h][CPF_NS], 0), slow = atomic_exchange(&cp_frames[h][CPF_SLOW], 0);
    const u64 worst = atomic_exchange(&cp_frames[h][CPF_WORST], 0);
    return snprintf(line, size, " frame time %.1f ms, frames over 100 ms %llu, the longest %.1f ms,", (double)ns * 1e-6, slow, (double)worst * 1e-6);
}
// Counts command buffer's half `half` (1 A, 2 B, 3 both, 0 no pass), under gt_lock; the line when it is due.
static int cp_note(int half, char *line, size_t size)
{
    if (half == 3) cp_mixed++;
    else if (!half) cp_none++;
    const u64 now = now_ns();
    if (!cp_said_ns) cp_said_ns = now;
    if (now - cp_said_ns < 5000000000ull) return 0;
    cp_said_ns = now;
    int n = ab_clearpass() ? snprintf(line, size, "victory_metal: ab %s (5 s):", ab_name()) : snprintf(line, size, "victory_metal: ab frames %s (5 s):", ab_name());
    for (int h = 0; h < 2; h++) {
        const struct cp_half *c = &cp[h];
        char frames[120];
        cp_frame_text(frames, sizeof frames, h);
        n += snprintf(line + n, size - (size_t)n, " %c frames %llu,%s command buffers %llu, gpu %.3f ms, compute %.3f, vertex %.3f, fragment %.3f, "
                      "gaps %.3f (before mesh pull %.3f, blit %.3f, pass %.3f), idle %.3f (holes %.3f), passes %llu, without draws %llu (%.3f ms, timed %llu);", 'A' + h, atomic_exchange(&cp_presents[h], 0), frames, c->cbs, c->gpu, c->compute,
                      c->vertex, c->fragment, c->gaps, c->gaps_pull, c->gaps_blit, c->gaps_pass, (double)atomic_exchange(&cp_idle_ns[h], 0) * 1e-6,
                      (double)atomic_exchange(&cp_hole_ns[h], 0) * 1e-6, c->passes, c->empty, c->empty_ms, c->empty_timed);
    }
    snprintf(line + n, size - (size_t)n, " command buffers of both halves %llu, with no pass %llu\n", cp_mixed, cp_none);
    memset(cp, 0, sizeof cp);
    cp_mixed = cp_none = 0;
    return 1;
}
static void gt_account(id<MTLCounterSampleBuffer> sb, const struct gt_rec *rec, int n, int untimed, int gt_q, double cb_ms, int nb_half, int cp_of)
{
    const u64 own0 = now_ns();
    NSData *data = [sb resolveCounterRange:NSMakeRange(0, (NSUInteger)GT_AT(n))];
    if (!data || data.length < 8 * (NSUInteger)GT_AT(n)) return;
    const uint64_t *t = data.bytes;
    MTLTimestamp cpu = 0, gpu = 0;
    [device sampleTimestamps:&cpu gpuTimestamp:&gpu];
    os_unfair_lock_lock(&gt_lock);
    struct cp_half *const half = cp_of == 1 || cp_of == 2 ? &cp[cp_of - 1] : NULL;
    if (half) {
        half->cbs++; half->gpu += cb_ms;
        // (Counted with timestamps or not: a pass with no draw may have no vertex stage, and no start.)
        for (int i = 0; i < n; i++) if (rec[i].kind == 1) { half->passes++; half->empty += !rec[i].dcmds; }
    }
    if (!gt.clock_set) { gt.clock_set = 1; gt.cpu0 = cpu; gt.gpu0 = gpu; }
    else if (cpu > gt.cpu0 + 200000000ull && gpu > gt.gpu0) gt.ns_per_tick = (double)(cpu - gt.cpu0) / (double)(gpu - gt.gpu0);
    for (int i = 0; half && gt.ns_per_tick > 0 && i < n; i++) {
        if (rec[i].kind != 1 || rec[i].dcmds) continue;
        uint64_t a = t[GT_AT(i)], b = t[GT_AT(i) + 1];
        if ((!a || a == ~0ull) && gt_q == 4) a = t[GT_AT(i) + 3];
        if (!a || a == ~0ull || b == ~0ull || b < a) continue;
        half->empty_ms += (double)(b - a) * gt.ns_per_tick / 1e6;
        half->empty_timed++;
    }
    if (gt.ns_per_tick > 0) {
        for (int i = 0; i < n; i++) {
            uint64_t a = t[GT_AT(i)], b = t[GT_AT(i) + 1];
            if (a == ~0ull || b == ~0ull || b < a || (a == 0 && b != 0)) continue;
            double ms = (double)(b - a) * gt.ns_per_tick / 1e6;
            int k = rec[i].kind;
            gt.ms[k] += ms; gt.enc[k]++; gt.calls[k] += rec[i].calls;
            if (k == 0) { const int cz = rec[i].cause < ENC_CAUSES ? (int)rec[i].cause : ENC_TITLE; gt.cause_ms[cz] += ms; gt.cause_n[cz]++; }
            // A render pass's stages: vertex start `a`, vertex end, fragment start, fragment end `b`.
            double vms = -1, wms = 0, fms = 0;
            if (k == 1 && gt_q == 4) {
                uint64_t ve = t[GT_AT(i) + 2], fs = t[GT_AT(i) + 3];
                if (a && ve && fs && ve != ~0ull && fs != ~0ull && ve >= a && fs <= b) {
                    vms = (double)(ve - a) * gt.ns_per_tick / 1e6;
                    wms = fs > ve ? (double)(fs - ve) * gt.ns_per_tick / 1e6 : 0;
                    fms = (double)(b - fs) * gt.ns_per_tick / 1e6;
                    const int fk = rec[i].first < DK_KINDS ? (int)rec[i].first : DK_NONE, dc = dc_class(rec[i].dcmds);
                    gt.st_first_ms[fk][0] += vms; gt.st_first_ms[fk][1] += wms; gt.st_first_ms[fk][2] += fms; gt.st_first_n[fk]++;
                    gt.st_dc_ms[dc][0] += vms; gt.st_dc_ms[dc][1] += wms; gt.st_dc_ms[dc][2] += fms; gt.st_dc_n[dc]++;
                } else gt.st_none++;
            }
            if (half && k == 0) half->compute += ms;
            // (A pass without its stages' times counts as fragment.)
            if (half && k == 1) { half->vertex += vms >= 0 ? vms : 0; half->fragment += vms >= 0 ? fms : ms; }
            if (rec[i].pull) pull_gpu_note(k, ms, vms, fms);
            if (bp_on()) bp_add(&rec[i], ms, k == 1 && gt_q == 4 ? vms : -1, fms);
            if (k == 1 && rec[i].pipe) {
                int g = -1;
                for (int j = 0; j < gr_n; j++) if (gr_h[j] == rec[i].pipe) { g = j; break; }
                if (g < 0 && gr_n < GR_MAX) { g = gr_n++; gr_h[g] = rec[i].pipe; gr_ms[g] = 0; gr_vms[g] = 0; gr_fms[g] = 0; gr_enc[g] = 0; gr_calls[g] = 0; gr_pchg[g] = 0; gr_w[g] = rec[i].w; gr_h_px[g] = rec[i].h; }
                if (g >= 0) { gr_ms[g] += ms; gr_enc[g]++; gr_calls[g] += rec[i].dcmds; gr_pchg[g] += rec[i].pchg; if (vms >= 0) { gr_vms[g] += vms; gr_fms[g] += fms; } }
            }
            if (nb_half && k == 0) { nb_ab_ms[nb_half - 1][2] += ms; nb_ab_n[nb_half - 1][2]++; }
            if (nb_half && k == 0 && rec[i].pipe) {
                const int chain = nb_chain_of(rec[i].pipe);
                if (chain >= 0) { nb_ab_ms[nb_half - 1][chain] += ms; nb_ab_n[nb_half - 1][chain]++; }
            }
            if (k == 0 && rec[i].pipe) {
                int g = -1;
                for (int j = 0; j < gp_n; j++) if (gp_h[j] == rec[i].pipe) { g = j; break; }
                if (g < 0 && gp_n < GP_MAX) { g = gp_n++; gp_h[g] = rec[i].pipe; gp_ms[g] = 0; gp_enc[g] = 0; gp_calls[g] = 0; gp_pchg[g] = 0; }
                if (g >= 0) { gp_ms[g] += ms; gp_enc[g]++; gp_calls[g] += rec[i].calls; gp_pchg[g] += rec[i].pchg; }
            }
            if (k == 0 && rec[i].chain) {
                const struct gt_rec *r = &rec[i];
                int s = -1;
                for (int j = 0; j < swt_n; j++)
                    if (swt[j].place == r->chain && swt[j].pipe == r->pipe && swt[j].ipipe == r->ipipe && swt[j].how == r->how && swt[j].root == r->root) { s = j; break; }
                if (s < 0 && swt_n < SWT_MAX) {
                    s = swt_n++;
                    memset(&swt[s], 0, sizeof swt[s]);
                    swt[s].place = r->chain; swt[s].how = r->how; swt[s].pipe = r->pipe; swt[s].ipipe = r->ipipe; swt[s].root = r->root;
                    swt[s].gx = r->gx; swt[s].gy = r->gy; swt[s].gz = r->gz; swt[s].tx = r->tx; swt[s].ty = r->ty; swt[s].tz = r->tz;
                }
                if (s >= 0) { swt[s].ms += ms; swt[s].enc++; swt[s].calls += r->calls; swt[s].ind += r->ind; swt[s].groups += r->groups; }
                if (r->chain == 1) swt_chains++;
            }
            if (k == 1) {
                int b = -1;
                for (int j = 0; j < 32; j++) if (gt.sz[j].passes && gt.sz[j].w == rec[i].w && gt.sz[j].h == rec[i].h) { b = j; break; }
                if (b < 0) for (int j = 0; j < 32; j++) if (!gt.sz[j].passes) { b = j; gt.sz[j].w = rec[i].w; gt.sz[j].h = rec[i].h; break; }
                if (b >= 0) { gt.sz[b].passes++; gt.sz[b].draws += rec[i].calls; gt.sz[b].ms += ms; }
                const int cc = rec[i].cont < 3 ? (int)rec[i].cont : 0;
                gt.cont_ms[cc] += ms; gt.cont_n[cc]++; gt.cont_draws[cc] += rec[i].calls;
                const u64 area = (u64)rec[i].w * rec[i].h;
                const int lc = rg_class(rec[i].loads * area), sc = rg_class(rec[i].stores * area), dc = dc_class(rec[i].dcmds);
                gt.pl_ms[lc][dc] += ms; gt.pl_n[lc][dc]++;
                gt.ps_ms[sc] += ms; gt.ps_n[sc]++;
            }
            int worst = 0;
            for (int j = 1; j < 5; j++) if (gt.top_ms[j] < gt.top_ms[worst]) worst = j;
            if (ms > gt.top_ms[worst]) { gt.top_ms[worst] = ms; gt.top[worst] = rec[i]; }
        }
        // The records are the command buffer's first `n` encoders in the order they were encoded (timing
        // stops only at GT_MAX). A render pass is sampled at stage boundaries, and a stage that did not
        // run leaves its sample 0 (not ~0): taken from 0, a gap was the GPU clock itself (thousands of
        // seconds). So 0 is no timestamp too, and the gap is from the last encoder that had both.
        uint64_t last_end = 0;
        int across = 0, last_i = -1;
        for (int i = 0; i < n; i++) {
            uint64_t start_cur = t[GT_AT(i)], end_cur = t[GT_AT(i) + 1];
            if (gt_span_ms(start_cur, end_cur, gt.ns_per_tick, cb_ms) < 0) {
                if (!start_cur || !end_cur || start_cur == ~0ull || end_cur == ~0ull) gt.gap_unsampled++;
                else gt.gap_invalid++;
                if (last_end) across = 1;
                continue;
            }
            if (last_end) {
                if (start_cur <= last_end) gt.gap_none++;
                else {
                    double ms = gt_span_ms(last_end, start_cur, gt.ns_per_tick, cb_ms);
                    if (ms < 0) gt.gap_invalid++;
                    else {
                        int g = gt_gap_bucket(&rec[i], across);
                        if (ms > 1000.0) gt.gap_long++;
                        gt.gap_ms[g] += ms; gt.gap_n[g]++;
                        if (half) {
                            half->gaps += ms;
                            if (g == ENC_MESH_PULL) half->gaps_pull += ms;
                            else if (g == ENC_CAUSES) half->gaps_pass += ms;
                            else if (g == ENC_CAUSES + 1) half->gaps_blit += ms;
                        }
                        if (rec[i].kind == 1 && last_i >= 0) {
                            const struct gt_rec *pr = &rec[last_i];
                            int pk = across ? ENC_CAUSES + 2 : pr->kind == 1 ? ENC_CAUSES : pr->kind == 2 ? ENC_CAUSES + 1
                                   : pr->cause < ENC_CAUSES ? (int)pr->cause : ENC_TITLE;
                            int lc = rg_class((u64)rec[i].loads * rec[i].w * rec[i].h);
                            gt.rg_prev_ms[pk] += ms; gt.rg_prev_n[pk]++;
                            gt.rg_load_ms[lc] += ms; gt.rg_load_n[lc]++;
                            { const int cc = rec[i].cont < 3 ? (int)rec[i].cont : 0; gt.cont_gap_ms[cc] += ms; gt.cont_gap_n[cc]++; }
                            if (pk == ENC_CAUSES) {
                                int sc = rg_class((u64)pr->stores * pr->w * pr->h);
                                gt.rg_rr_ms[sc][lc] += ms; gt.rg_rr_n[sc][lc]++;
                            }
                            int pg = pk == ENC_CAUSES ? 0 : pk < ENC_CAUSES ? 1 : 2, pp = rec[i].prep != 0;
                            int fk = rec[i].first < DK_KINDS ? (int)rec[i].first : DK_NONE;
                            gt.rg_prep_ms[pp][pg] += ms; gt.rg_prep_n[pp][pg]++;
                            gt.rg_first_ms[fk][pg] += ms; gt.rg_first_n[fk][pg]++;
                            if (fk != DK_NONE) { int mc = mf_class(&rec[i]); gt.rg_mf_ms[mc][pg] += ms; gt.rg_mf_n[mc][pg]++; }
                        }
                    }
                }
            }
            last_end = end_cur;
            last_i = i;
            across = 0;
        }
        // VICTORY_METAL_GPU_BY_PASS: a command buffer with every encoder timed: its encoders' union, the gaps between
        // them, and the rest of its GPU time (before the first encoder and after the last).
        if (bp_on()) {
            bp_untimed += (u64)(untimed > 0 ? untimed : 0);
            if (untimed <= 0 && n < GT_MAX && cb_ms > 0) {
                uint64_t lo = 0, hi = 0; double uni = 0, gaps = 0; int ok = 1;
                for (int i = 0; i < n && ok; i++) {
                    const uint64_t a = t[GT_AT(i)], b = t[GT_AT(i) + 1];
                    if (!a || !b || a == ~0ull || b == ~0ull || b < a) { ok = 0; break; }
                    if (!hi) { lo = a; hi = b; uni += (double)(b - a); continue; }
                    if (a > hi) { gaps += (double)(a - hi); uni += (double)(b - a); hi = b; }
                    else if (b > hi) { uni += (double)(b - hi); hi = b; }
                    if (a < lo) lo = a;
                }
                if (ok && hi && gt_span_ms(lo, hi, gt.ns_per_tick, cb_ms) >= 0) {
                    const double u = uni * gt.ns_per_tick / 1e6, g = gaps * gt.ns_per_tick / 1e6;
                    bp_full_cbs++; bp_full_ms += cb_ms; bp_union_ms += u; bp_gaps_ms += g;
                    if (cb_ms > u + g) bp_edges_ms += cb_ms - u - g;
                }
            }
        }
    }
    // What ran beside what (`beside_ms`): each timed encoder against the twelve encoded after it. A pass's
    // vertex stage is [start, vertex end] and its fragment stage [fragment start, end] when all four samples
    // are there (gt_q == 4), else the whole pass counts as its fragment stage.
    if (gt.ns_per_tick > 0) {
        #define GT_OK(x_, y_) ((x_) && (y_) && (x_) != ~0ull && (y_) != ~0ull && (y_) >= (x_))
        #define GT_BOTH(a0_, a1_, b0_, b1_) (((a1_) < (b1_) ? (a1_) : (b1_)) > ((a0_) > (b0_) ? (a0_) : (b0_)) \
            ? (double)(((a1_) < (b1_) ? (a1_) : (b1_)) - ((a0_) > (b0_) ? (a0_) : (b0_))) * gt.ns_per_tick / 1e6 : 0.0)
        for (int i = 0; i < n; i++) {
            const uint64_t a0 = t[GT_AT(i)], a1 = t[GT_AT(i) + 1];
            if (!GT_OK(a0, a1) || rec[i].kind == 2) continue;
            uint64_t av1 = a0, af0 = a0; // a pass: vertex end, fragment start
            if (rec[i].kind == 1 && gt_q == 4) {
                const uint64_t ve = t[GT_AT(i) + 2], fs = t[GT_AT(i) + 3];
                if (GT_OK(a0, ve) && GT_OK(fs, a1)) { av1 = ve; af0 = fs; }
            }
            for (int j = i + 1; j < n && j <= i + 12; j++) {
                const uint64_t b0 = t[GT_AT(j)], b1 = t[GT_AT(j) + 1];
                if (!GT_OK(b0, b1) || rec[j].kind == 2) continue;
                uint64_t bv1 = b0, bf0 = b0;
                if (rec[j].kind == 1 && gt_q == 4) {
                    const uint64_t ve = t[GT_AT(j) + 2], fs = t[GT_AT(j) + 3];
                    if (GT_OK(b0, ve) && GT_OK(fs, b1)) { bv1 = ve; bf0 = fs; }
                }
                if (rec[i].kind == 0 && rec[j].kind == 0) gt.beside_ms[2] += GT_BOTH(a0, a1, b0, b1);
                else if (rec[i].kind == 0) { gt.beside_ms[0] += GT_BOTH(a0, a1, b0, bv1); gt.beside_ms[1] += GT_BOTH(a0, a1, bf0, b1); }
                else if (rec[j].kind == 0) { gt.beside_ms[0] += GT_BOTH(a0, av1, b0, b1); gt.beside_ms[1] += GT_BOTH(af0, a1, b0, b1); }
                else gt.beside_ms[3] += GT_BOTH(af0, a1, b0, bv1) + GT_BOTH(a0, av1, bf0, b1);
            }
        }
        #undef GT_OK
        #undef GT_BOTH
    }
    if ((u64)n > gt.max_n) gt.max_n = (u64)n;
    if (n >= GT_MAX) gt.full_cbs++;
    gt.untimed += (u64)(untimed > 0 ? untimed : 0);
    if (gt_q != 4) gt.two_only++;
    gt.submits++;
    u64 now = now_ns();
    if (now - gt.last_ns > 5000000000ull) {
        if (gt.last_ns) {
            fprintf(stderr, "victory_metal: gpu times (5 s, %llu submits): compute %.0f ms in %llu encoders (%llu dispatches), render %.0f ms in %llu passes (%llu draws), blit %.0f ms in %llu encoders (%llu commands)\n",
                    gt.submits, gt.ms[0], gt.enc[0], gt.calls[0], gt.ms[1], gt.enc[1], gt.calls[1], gt.ms[2], gt.enc[2], gt.calls[2]);
            for (int j = 0; j < 5; j++) {
                const struct gt_rec *r = &gt.top[j];
                if (gt.top_ms[j] <= 0) continue;
                if (r->kind == 0) fprintf(stderr, "victory_metal:   %6.2f ms compute, %u dispatches, first %ux%ux%u groups of %ux%ux%u, first pipeline %#llx\n", gt.top_ms[j], r->calls, r->gx, r->gy, r->gz, r->tx, r->ty, r->tz, r->pipe);
                else if (r->kind == 2) fprintf(stderr, "victory_metal:   %6.2f ms blit, %u commands\n", gt.top_ms[j], r->calls);
                else fprintf(stderr, "victory_metal:   %6.2f ms render %ux%u, %u draws\n", gt.top_ms[j], r->w, r->h, r->calls);
            }
            // A render pass is timed from its vertex start to its fragment end: its load and store actions
            // fall in the gaps before and after it.
            fprintf(stderr, "victory_metal: gpu gaps before encoders (5 s, within a command buffer): compute title %.0f ms/%llu, "
                    "pass prep %.0f ms/%llu, indirect split %.0f ms/%llu, depth sync %.0f ms/%llu, clear uav %.0f ms/%llu, "
                    "render %.0f ms/%llu, blit %.0f ms/%llu, after encoders without timestamps %.0f ms/%llu, "
                    "interval including MetalFX %.0f ms/%llu; none or overlapping %llu, encoders without timestamps %llu, "
                    "invalid spans %llu, over 1 s (included) %llu; timed encoders per "
                    "command buffer at most %llu of %d, command buffers full %llu, encoders untimed %llu\n",
                    gt.gap_ms[ENC_TITLE], gt.gap_n[ENC_TITLE], gt.gap_ms[ENC_PASS_PREP], gt.gap_n[ENC_PASS_PREP],
                    gt.gap_ms[ENC_INDIRECT_SPLIT], gt.gap_n[ENC_INDIRECT_SPLIT], gt.gap_ms[ENC_DEPTH_SYNC], gt.gap_n[ENC_DEPTH_SYNC],
                    gt.gap_ms[ENC_CLEAR_UAV], gt.gap_n[ENC_CLEAR_UAV], gt.gap_ms[ENC_CAUSES], gt.gap_n[ENC_CAUSES],
                    gt.gap_ms[ENC_CAUSES + 1], gt.gap_n[ENC_CAUSES + 1], gt.gap_ms[GT_GAP_UNSAMPLED], gt.gap_n[GT_GAP_UNSAMPLED],
                    gt.gap_ms[GT_GAP_FX], gt.gap_n[GT_GAP_FX], gt.gap_none, gt.gap_unsampled, gt.gap_invalid, gt.gap_long,
                    gt.max_n, GT_MAX, gt.full_cbs, gt.untimed);
            fprintf(stderr, "victory_metal: gpu gaps before render passes (5 s), by the encoder before: render %.0f ms/%llu, "
                    "compute title %.0f ms/%llu, pass prep %.0f ms/%llu, indirect split %.0f ms/%llu, depth sync %.0f ms/%llu, "
                    "clear uav %.0f ms/%llu, blit %.0f ms/%llu, without timestamps %.0f ms/%llu\n",
                    gt.rg_prev_ms[ENC_CAUSES], gt.rg_prev_n[ENC_CAUSES], gt.rg_prev_ms[ENC_TITLE], gt.rg_prev_n[ENC_TITLE],
                    gt.rg_prev_ms[ENC_PASS_PREP], gt.rg_prev_n[ENC_PASS_PREP], gt.rg_prev_ms[ENC_INDIRECT_SPLIT],
                    gt.rg_prev_n[ENC_INDIRECT_SPLIT], gt.rg_prev_ms[ENC_DEPTH_SYNC], gt.rg_prev_n[ENC_DEPTH_SYNC],
                    gt.rg_prev_ms[ENC_CLEAR_UAV], gt.rg_prev_n[ENC_CLEAR_UAV], gt.rg_prev_ms[ENC_CAUSES + 1],
                    gt.rg_prev_n[ENC_CAUSES + 1], gt.rg_prev_ms[ENC_CAUSES + 2], gt.rg_prev_n[ENC_CAUSES + 2]);
            if (gt.gap_n[ENC_MESH_PULL] || gt.rg_prev_n[ENC_MESH_PULL])
                fprintf(stderr, "victory_metal: gpu gaps (5 s) before mesh pull compute %.0f ms/%llu; before render passes after mesh pull "
                        "compute %.0f ms/%llu\n", gt.gap_ms[ENC_MESH_PULL], gt.gap_n[ENC_MESH_PULL], gt.rg_prev_ms[ENC_MESH_PULL],
                        gt.rg_prev_n[ENC_MESH_PULL]);
            fprintf(stderr, "victory_metal: gpu compute by cause (5 s; ms/encoders): title %.0f/%llu, pass prep %.0f/%llu, indirect split %.0f/%llu, "
                    "depth sync %.0f/%llu, clear uav %.0f/%llu, mesh pull %.0f/%llu; run beside another encoder of the command buffer: "
                    "compute beside a vertex stage %.0f ms, beside a fragment stage %.0f ms, compute beside compute %.0f ms, a vertex stage "
                    "beside another pass's fragment stage %.0f ms\n",
                    gt.cause_ms[ENC_TITLE], gt.cause_n[ENC_TITLE], gt.cause_ms[ENC_PASS_PREP], gt.cause_n[ENC_PASS_PREP],
                    gt.cause_ms[ENC_INDIRECT_SPLIT], gt.cause_n[ENC_INDIRECT_SPLIT], gt.cause_ms[ENC_DEPTH_SYNC], gt.cause_n[ENC_DEPTH_SYNC],
                    gt.cause_ms[ENC_CLEAR_UAV], gt.cause_n[ENC_CLEAR_UAV], gt.cause_ms[ENC_MESH_PULL], gt.cause_n[ENC_MESH_PULL],
                    gt.beside_ms[0], gt.beside_ms[1], gt.beside_ms[2], gt.beside_ms[3]);
            {
                // Attachments x pass area in pixels: loaded (load action Load) by this pass; after a render
                // pass, stored (store action Store) by it, against this pass's loaded, nonzero cells only.
                char rl[1600]; int rn = snprintf(rl, sizeof rl, "victory_metal: gpu gaps before render passes (5 s), by loaded attachments x area:");
                for (int c = 0; c < RG_CLASSES; c++)
                    rn += snprintf(rl + rn, sizeof rl - rn, " %s %.0f ms/%llu;", rg_class_name[c], gt.rg_load_ms[c], gt.rg_load_n[c]);
                rn += snprintf(rl + rn, sizeof rl - rn, " after a render pass, by its stored x this one's loaded:");
                for (int sc = 0; sc < RG_CLASSES; sc++)
                    for (int lc = 0; lc < RG_CLASSES; lc++)
                        if (gt.rg_rr_n[sc][lc] && rn < (int)sizeof rl - 60)
                            rn += snprintf(rl + rn, sizeof rl - rn, " stored %s loaded %s %.0f ms/%llu;", rg_class_name[sc],
                                           rg_class_name[lc], gt.rg_rr_ms[sc][lc], gt.rg_rr_n[sc][lc]);
                fprintf(stderr, "%s\n", rl);
            }
            {
                // By the encoder before (render, compute, other), nonzero cells only.
                static const char *const pg_name[3] = {"after render", "after compute", "after other"};
                char dl[2400]; int dn = snprintf(dl, sizeof dl, "victory_metal: gpu gaps before render passes (5 s), by jobs in the compute encoder before:");
                for (int pp = 0; pp < 2; pp++)
                    for (int pg = 0; pg < 3; pg++)
                        if (gt.rg_prep_n[pp][pg] && dn < (int)sizeof dl - 80)
                            dn += snprintf(dl + dn, sizeof dl - dn, " %s %s %.0f ms/%llu;", pp ? "jobs" : "no jobs", pg_name[pg],
                                           gt.rg_prep_ms[pp][pg], gt.rg_prep_n[pp][pg]);
                dn += snprintf(dl + dn, sizeof dl - dn, " by first draw:");
                for (int fk = 0; fk < DK_KINDS; fk++)
                    for (int pg = 0; pg < 3; pg++)
                        if (gt.rg_first_n[fk][pg] && dn < (int)sizeof dl - 80)
                            dn += snprintf(dl + dn, sizeof dl - dn, " %s %s %.0f ms/%llu;", dk_name[fk], pg_name[pg],
                                           gt.rg_first_ms[fk][pg], gt.rg_first_n[fk][pg]);
                dn += snprintf(dl + dn, sizeof dl - dn, " by mesh draws before the first vertex draw:");
                for (int mc = 0; mc < MF_CLASSES; mc++)
                    for (int pg = 0; pg < 3; pg++)
                        if (gt.rg_mf_n[mc][pg] && dn < (int)sizeof dl - 80)
                            dn += snprintf(dl + dn, sizeof dl - dn, " %s %s %.0f ms/%llu;", mf_name[mc], pg_name[pg],
                                           gt.rg_mf_ms[mc][pg], gt.rg_mf_n[mc][pg]);
                fprintf(stderr, "%s\n", dl);
            }
            if (merge_draws_on()) {
                u64 mv[MERGE_COUNTERS];
                for (int q = 0; q < MERGE_COUNTERS; q++) mv[q] = atomic_exchange(&merge_n[q], 0);
                // Draws that could have joined a run (a merged pipeline, one record) but ran alone.
                u64 singles = mv[MERGE_IN] > mv[MERGE_MERGED] + mv[MERGE_COUNTED] + mv[MERGE_NO_VARIANT]
                    ? mv[MERGE_IN] - mv[MERGE_MERGED] - mv[MERGE_COUNTED] - mv[MERGE_NO_VARIANT] : 0;
                fprintf(stderr, "victory_metal: draw merge (5 s): indirect mesh draws %llu -> commands %llu; %llu runs merging %llu draws; "
                        "not merged %llu (runs broken by: other commands between %llu, arguments outside user data %llu, "
                        "128-draw split %llu; no merged pipeline %llu, count buffer or several records %llu, no scratch room %llu)\n",
                        mv[MERGE_IN], mv[MERGE_OUT], mv[MERGE_RUNS], mv[MERGE_MERGED], singles, mv[MERGE_NOT_ARGS_ONLY],
                        mv[MERGE_OUTSIDE], mv[MERGE_SPLIT], mv[MERGE_NO_VARIANT], mv[MERGE_COUNTED], mv[MERGE_NO_SPACE]);
                char brk[600]; int bn = snprintf(brk, sizeof brk, "victory_metal: draw merge (5 s): other commands between, by the first after a run's last draw:");
                for (int q = 0; q < 32; q++) {
                    u64 v = atomic_exchange(&merge_break[q], 0);
                    if (v && bn < (int)sizeof brk - 40) bn += snprintf(brk + bn, sizeof brk - bn, " %s %llu;", k_name[q], v);
                }
                fprintf(stderr, "%s\n", brk);
            }
        }
        if (bp_on()) bp_say(gt.last_ns ? now - gt.last_ns : 0);
        if (gt.last_ns && gp_n) {
            // The GP_TOP costliest (with their container's hash, as "compute pipeline ... fnv" gives it), then
            // all the others in one line: every encoder's time is in one of the two.
            for (int r = 0; r < GP_TOP; r++) {
                int best = -1;
                for (int j = 0; j < gp_n; j++) if (gp_ms[j] > 0 && (best < 0 || gp_ms[j] > gp_ms[best])) best = j;
                if (best < 0) break;
                fprintf(stderr, "victory_metal: gpu by pipeline (5 s): %#llx %.0f ms in %llu encoders, %llu dispatches, fnv %016llx, %.1f us an encoder, "
                        "%.1f pipelines set an encoder\n",
                        gp_h[best], gp_ms[best], gp_enc[best], gp_calls[best], pf_find(gp_h[best]),
                        gp_enc[best] ? gp_ms[best] * 1000.0 / (double)gp_enc[best] : 0.0,
                        gp_enc[best] ? (double)gp_pchg[best] / (double)gp_enc[best] : 0.0);
                gp_ms[best] = -1;
            }
            double rest_ms = 0; u64 rest_enc = 0, rest_calls = 0, rest_n = 0;
            for (int j = 0; j < gp_n; j++) if (gp_ms[j] > 0) { rest_ms += gp_ms[j]; rest_enc += gp_enc[j]; rest_calls += gp_calls[j]; rest_n++; }
            if (rest_n)
                fprintf(stderr, "victory_metal: gpu by pipeline (5 s): %llu other first pipelines %.0f ms in %llu encoders, %llu dispatches%s\n",
                        rest_n, rest_ms, rest_enc, rest_calls, gp_n >= GP_MAX ? " (the table was full: more went uncounted)" : "");
        }
        gp_n = 0;
        if (gt.last_ns && gr_n) {
            for (int r = 0; r < GP_TOP; r++) {
                int best = -1;
                for (int j = 0; j < gr_n; j++) if (gr_ms[j] > 0 && (best < 0 || gr_ms[j] > gr_ms[best])) best = j;
                if (best < 0) break;
                fprintf(stderr, "victory_metal: gpu by render pipeline (5 s; a pass's first): %#llx %.0f ms in %llu passes, %llu draw commands; "
                        "vertex stage %.0f ms, fragment stage %.0f ms; first pass %ux%u, %.1f pipelines set a pass\n",
                        gr_h[best], gr_ms[best], gr_enc[best], gr_calls[best], gr_vms[best], gr_fms[best], gr_w[best], gr_h_px[best],
                        gr_enc[best] ? (double)gr_pchg[best] / (double)gr_enc[best] : 0.0);
                gr_ms[best] = -1;
            }
            double rest_ms = 0; u64 rest_enc = 0, rest_n = 0;
            for (int j = 0; j < gr_n; j++) if (gr_ms[j] > 0) { rest_ms += gr_ms[j]; rest_enc += gr_enc[j]; rest_n++; }
            if (rest_n)
                fprintf(stderr, "victory_metal: gpu by render pipeline (5 s; a pass's first): %llu others %.0f ms in %llu passes%s\n",
                        rest_n, rest_ms, rest_enc, gr_n >= GR_MAX ? " (the table was full: more went uncounted)" : "");
        }
        gr_n = 0;
        if (gt.last_ns) {
            char line[1500]; int n = snprintf(line, sizeof line, "victory_metal: render pass stages (5 s; vertex stage/between/fragment stage ms, passes) by first draw:");
            for (int fk = 0; fk < DK_KINDS; fk++)
                if (gt.st_first_n[fk] && n < (int)sizeof line - 100)
                    n += snprintf(line + n, sizeof line - n, " %s %.0f/%.0f/%.0f %llu;", dk_name[fk], gt.st_first_ms[fk][0],
                                  gt.st_first_ms[fk][1], gt.st_first_ms[fk][2], gt.st_first_n[fk]);
            n += snprintf(line + n, sizeof line - n, " by draw commands:");
            for (int d = 0; d < DC_CLASSES; d++)
                if (gt.st_dc_n[d] && n < (int)sizeof line - 100)
                    n += snprintf(line + n, sizeof line - n, " %s %.0f/%.0f/%.0f %llu;", dc_class_name[d], gt.st_dc_ms[d][0],
                                  gt.st_dc_ms[d][1], gt.st_dc_ms[d][2], gt.st_dc_n[d]);
            snprintf(line + n, sizeof line - n, " passes without all four timestamps %llu; command buffers with two samples an encoder %llu",
                     gt.st_none, gt.two_only);
            fprintf(stderr, "%s\n", line);
            // Direct mesh draws and the runs a merged draw could take; pipelines by pass.
            u64 dd = atomic_exchange(&dm_draws, 0), dr = atomic_exchange(&dm_runs, 0), ds = atomic_exchange(&dm_single, 0);
            u64 dp = atomic_exchange(&dm_same_pipe, 0);
            n = snprintf(line, sizeof line, "victory_metal: direct mesh draws (5 s): %llu draws in %llu runs of one pipeline with only arguments "
                         "between (%llu runs of one draw); a draw after another starts a new run at:", dd, dr, ds);
            for (int q = 0; q < 32; q++) {
                u64 v = atomic_exchange(&dm_break[q], 0);
                if (v && n < (int)sizeof line - 120) n += snprintf(line + n, sizeof line - n, " %s %llu;", k_name[q], v);
            }
            snprintf(line + n, sizeof line - n, " of them with the same pipeline %llu; merged (VICTORY_MERGE_DIRECT): %llu runs of %llu draws", dp,
                     atomic_exchange(&dmm_runs, 0), atomic_exchange(&dmm_draws, 0));
            fprintf(stderr, "%s\n", line);
            u64 ph[5];
            for (int q = 0; q < 5; q++) ph[q] = atomic_exchange(&pp_hist[q], 0);
            fprintf(stderr, "victory_metal: render pipelines by pass (5 s): %llu passes set %llu pipelines, %llu different ones, %llu sets of one the "
                    "pass had set before; passes by different pipelines: 1 %llu, 2-3 %llu, 4-7 %llu, 8-15 %llu, 16+ %llu\n",
                    atomic_exchange(&pp_passes, 0), atomic_exchange(&pp_sets, 0), atomic_exchange(&pp_distinct, 0),
                    atomic_exchange(&pp_returns, 0), ph[0], ph[1], ph[2], ph[3], ph[4]);
            n = snprintf(line, sizeof line, "victory_metal: render pipelines by pass size (5 s; passes/pipelines set/different/set before):");
            for (int q = 0; q < PPZ; q++)
                if (pp_sz[q].passes && pp_sz[q].sets > pp_sz[q].passes && n < (int)sizeof line - 90)
                    n += snprintf(line + n, sizeof line - n, " %ux%u %llu/%llu/%llu/%llu;", pp_sz[q].w, pp_sz[q].h, pp_sz[q].passes, pp_sz[q].sets,
                                  pp_sz[q].distinct, pp_sz[q].returns);
            fprintf(stderr, "%s\n", line);
            memset(pp_sz, 0, sizeof pp_sz);
        }
        memset(gt.st_first_ms, 0, sizeof gt.st_first_ms); memset(gt.st_first_n, 0, sizeof gt.st_first_n);
        memset(gt.st_dc_ms, 0, sizeof gt.st_dc_ms); memset(gt.st_dc_n, 0, sizeof gt.st_dc_n); gt.st_none = 0; gt.two_only = 0;
        if (gt.last_ns && swt_n) {
            // In chain order; at one place, the costliest first.
            double total = 0;
            for (int j = 0; j < swt_n; j++) total += swt[j].ms;
            fprintf(stderr, "victory_metal: gpu split chain (VICTORY_METAL_SPLIT_FNV, 5 s): %llu chains, %.0f ms in all\n", swt_chains, total);
            for (int r = 0; r < swt_n; r++) {
                int best = -1;
                for (int j = 0; j < swt_n; j++) {
                    if (swt[j].ms < 0) continue;
                    if (best < 0 || swt[j].root < swt[best].root
                        || (swt[j].root == swt[best].root && (swt[j].place < swt[best].place || (swt[j].place == swt[best].place && swt[j].ms > swt[best].ms)))) best = j;
                }
                if (best < 0) break;
                char what[240];
                if (swt[best].how == 3)
                    snprintf(what, sizeof what, "its encoder before the chain: %llu dispatches, first pipeline %#llx fnv %016llx; "
                             "%llu indirect records, first pipeline %#llx fnv %016llx", swt[best].calls, swt[best].pipe,
                             pf_find(swt[best].pipe), swt[best].ind, swt[best].ipipe, pf_find(swt[best].ipipe));
                else if (swt[best].how == 2) snprintf(what, sizeof what, "indirect clamp only");
                else if (swt[best].how == 1)
                    snprintf(what, sizeof what, "pipeline %#llx fnv %016llx, indirect %llu records, groups of %ux%ux%u", swt[best].pipe,
                             pf_find(swt[best].pipe), swt[best].ind, swt[best].tx, swt[best].ty, swt[best].tz);
                else
                    snprintf(what, sizeof what, "pipeline %#llx fnv %016llx, %llu dispatches, first %ux%ux%u groups of %ux%ux%u", swt[best].pipe,
                             pf_find(swt[best].pipe), swt[best].calls, swt[best].gx, swt[best].gy, swt[best].gz, swt[best].tx, swt[best].ty, swt[best].tz);
                // Thread groups: all the place's, per encoder, and its time per group.
                char grp[120] = "";
                if (swt[best].how != 2 && swt[best].enc)
                    snprintf(grp, sizeof grp, "; %llu groups, %.0f per encoder, %.3f us per group", swt[best].groups,
                             (double)swt[best].groups / (double)swt[best].enc,
                             swt[best].groups ? swt[best].ms * 1000.0 / (double)swt[best].groups : 0.0);
                fprintf(stderr, "victory_metal:   chain of %016llx %3u: %s: %.2f ms in %llu encoders (%.0f us each)%s\n", pf_find(swt[best].root),
                        swt[best].place, what, swt[best].ms, swt[best].enc, swt[best].enc ? swt[best].ms * 1000.0 / (double)swt[best].enc : 0.0, grp);
                swt[best].ms = -1;
            }
        }
        swt_n = 0; swt_chains = 0;
        if (gt.last_ns) {
            char line[2600]; int n = snprintf(line, sizeof line, "victory_metal: render passes by size (5 s):");
            for (int j = 0; j < 32; j++) if (gt.sz[j].passes && n < (int)sizeof line - 70)
                n += snprintf(line + n, sizeof line - n, " %ux%u %llu passes %llu draws %.0f ms;", gt.sz[j].w, gt.sz[j].h, gt.sz[j].passes, gt.sz[j].draws, gt.sz[j].ms);
            fprintf(stderr, "%s\n", line);
            fprintf(stderr, "victory_metal: render passes continuing the one before (5 s; same targets, no clear, nothing or only "
                    "barriers between): without pass prep jobs %llu passes %llu draws %.0f ms, gaps before them %.0f ms/%llu; with "
                    "pass prep jobs %llu passes %llu draws %.0f ms, gaps before them %.0f ms/%llu; all other passes %llu passes "
                    "%llu draws %.0f ms, gaps before them %.0f ms/%llu\n",
                    gt.cont_n[1], gt.cont_draws[1], gt.cont_ms[1], gt.cont_gap_ms[1], gt.cont_gap_n[1],
                    gt.cont_n[2], gt.cont_draws[2], gt.cont_ms[2], gt.cont_gap_ms[2], gt.cont_gap_n[2],
                    gt.cont_n[0], gt.cont_draws[0], gt.cont_ms[0], gt.cont_gap_ms[0], gt.cont_gap_n[0]);
        }
        if (gt.last_ns) {
            char line[1400]; int n = snprintf(line, sizeof line, "victory_metal: render pass times (5 s; ms/passes) by loaded attachments x area, each by draw commands:");
            for (int l = 0; l < RG_CLASSES; l++) {
                u64 any = 0;
                for (int d = 0; d < DC_CLASSES; d++) any += gt.pl_n[l][d];
                if (!any) continue;
                n += snprintf(line + n, sizeof line - n, " %s:", rg_class_name[l]);
                for (int d = 0; d < DC_CLASSES; d++)
                    if (gt.pl_n[l][d]) n += snprintf(line + n, sizeof line - n, " %s %.0f/%llu,", dc_class_name[d], gt.pl_ms[l][d], gt.pl_n[l][d]);
                line[n - 1] = ';';
            }
            n += snprintf(line + n, sizeof line - n, " by stored attachments x area:");
            for (int c = 0; c < RG_CLASSES; c++)
                if (gt.ps_n[c]) n += snprintf(line + n, sizeof line - n, " %s %.0f/%llu;", rg_class_name[c], gt.ps_ms[c], gt.ps_n[c]);
            fprintf(stderr, "%s\n", line);
        }
        memset(gt.pl_ms, 0, sizeof gt.pl_ms); memset(gt.pl_n, 0, sizeof gt.pl_n);
        memset(gt.ps_ms, 0, sizeof gt.ps_ms); memset(gt.ps_n, 0, sizeof gt.ps_n);
        memset(gt.cont_ms, 0, sizeof gt.cont_ms); memset(gt.cont_gap_ms, 0, sizeof gt.cont_gap_ms);
        memset(gt.cont_n, 0, sizeof gt.cont_n); memset(gt.cont_draws, 0, sizeof gt.cont_draws); memset(gt.cont_gap_n, 0, sizeof gt.cont_gap_n);
        memset(gt.sz, 0, sizeof gt.sz);
        memset(gt.ms, 0, sizeof gt.ms); memset(gt.enc, 0, sizeof gt.enc); memset(gt.calls, 0, sizeof gt.calls);
        memset(gt.top_ms, 0, sizeof gt.top_ms); gt.submits = 0; gt.last_ns = now;
        memset(gt.gap_ms, 0, sizeof gt.gap_ms); memset(gt.gap_n, 0, sizeof gt.gap_n);
        memset(gt.cause_ms, 0, sizeof gt.cause_ms); memset(gt.cause_n, 0, sizeof gt.cause_n); memset(gt.beside_ms, 0, sizeof gt.beside_ms);
        gt.gap_none = 0; gt.gap_unsampled = 0; gt.gap_invalid = 0; gt.gap_long = 0; gt.max_n = 0; gt.full_cbs = 0; gt.untimed = 0;
        memset(gt.rg_prev_ms, 0, sizeof gt.rg_prev_ms); memset(gt.rg_prev_n, 0, sizeof gt.rg_prev_n);
        memset(gt.rg_load_ms, 0, sizeof gt.rg_load_ms); memset(gt.rg_load_n, 0, sizeof gt.rg_load_n);
        memset(gt.rg_rr_ms, 0, sizeof gt.rg_rr_ms); memset(gt.rg_rr_n, 0, sizeof gt.rg_rr_n);
        memset(gt.rg_prep_ms, 0, sizeof gt.rg_prep_ms); memset(gt.rg_prep_n, 0, sizeof gt.rg_prep_n);
        memset(gt.rg_first_ms, 0, sizeof gt.rg_first_ms); memset(gt.rg_first_n, 0, sizeof gt.rg_first_n);
        memset(gt.rg_mf_ms, 0, sizeof gt.rg_mf_ms); memset(gt.rg_mf_n, 0, sizeof gt.rg_mf_n);
    }
    os_unfair_lock_unlock(&gt_lock);
    atomic_fetch_add(&gt_own_ns[1], now_ns() - own0);
}

// VICTORY_METAL_MESH_PULL: every 5 s, from a completed handler: what the GPU counted in the ring's header since the
// last line (read as it stands), what the encoding counted, and with VICTORY_METAL_GPU_TIMES the GPU time of the
// kernels' encoders and of the passes with pulled draws.
static void pull_say(void)
{
    u64 now = now_ns(), last = atomic_load(&pull_said_ns);
    if (now - last < 5000000000ull || !atomic_compare_exchange_strong(&pull_said_ns, &last, now)) return;
    if (!last || !pull_head_buf) { atomic_store(&ab_gpu_ns, 0); return; } // the first window starts here
    uint32_t cur[PH_WORDS], d[PH_WORDS];
    memcpy(cur, pull_head_buf.contents, sizeof cur);
    os_unfair_lock_lock(&pull_lock);
    // (The most a pass took is the GPU's running maximum: taken and started again here.)
    ((uint32_t *)pull_head_buf.contents)[PH_PASS_MOST] = 0;
    for (int i = 0; i < PH_WORDS; i++) { d[i] = cur[i] - pull_seen[i]; pull_seen[i] = i == PH_PASS_MOST ? 0 : cur[i]; }
    double kms = pull_kernel_ms, pms = pull_pass_ms, vms = pull_pass_vms, fms = pull_pass_fms;
    u64 kn = pull_kernel_n, pn = pull_pass_n;
    pull_kernel_ms = pull_pass_ms = pull_pass_vms = pull_pass_fms = 0;
    pull_kernel_n = pull_pass_n = 0;
    os_unfair_lock_unlock(&pull_lock);
    u64 presents = atomic_exchange(&pull_presents, 0);
    double mib = (double)d[PH_UNITS] * 64.0 / 1048576.0;
    char line[2400];
    int n = snprintf(line, sizeof line, "victory_metal: mesh pull (5 s, %llu presents): pull draws %u, groups %u, overflows %u (draws left out: "
                     "their pass past the room of the %llu MiB scratch ring), draws with no group %u (and %llu direct ones left out when encoding); "
                     "scratch taken %.0f MiB (%.1f MiB a present), max MiB a pass %.1f, ring wraps %u; encoded: draw commands %llu in "
                     "%llu passes, %llu kernel encoders (%llu waited for an earlier pass's vertex stage; %llu compute pipelines set), "
                     "draws left out for want of the ring, argument or scratch room %llu",
                     presents, d[PH_DRAWS], d[PH_GROUPS], d[PH_OVERFLOWS], PULL_RING_BYTES >> 20, d[PH_EMPTY], atomic_exchange(&pull_none, 0), mib,
                     presents ? mib / (double)presents : 0.0, (double)cur[PH_PASS_MOST] / 1048576.0, d[PH_WRAPS],
                     atomic_exchange(&pull_cmds, 0), atomic_exchange(&pull_passes, 0), atomic_exchange(&pull_encs, 0),
                     atomic_exchange(&pull_waits, 0), atomic_exchange(&pull_psets, 0), atomic_exchange(&pull_unplaced, 0));
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    const u64 wide = atomic_exchange(&pull_wide, 0);
    if (wide && n < (int)sizeof line - 1) n += snprintf(line + n, sizeof line - n, "; conservative draws %llu", wide);
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (gt_enabled())
        n += snprintf(line + n, sizeof line - n, "; gpu: kernels %.1f ms in %llu encoders, passes with pull draws %.1f ms in %llu (vertex stage %.1f "
                      "ms, fragment stage %.1f ms)", kms, kn, pms, pn, vms, fms);
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (n00_count() && n < (int)sizeof line - 1)
        n += snprintf(line + n, sizeof line - n, "; VICTORY_METAL_N00_COUNT: draws of no group with x above 0 and y or z 0 %u "
                      "(%.1f a present), their x %u (%.1f a present)", d[PH_N00], presents ? (double)d[PH_N00] / (double)presents : 0.0,
                      d[PH_N00_X], presents ? (double)d[PH_N00_X] / (double)presents : 0.0);
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (atomic_load(&skip_n))
        n += snprintf(line + n, sizeof line - n, "; dispatches left out (VICTORY_METAL_SKIP_DISPATCH) %llu", atomic_exchange(&skip_done, 0));
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (pad_n()) {
        // VICTORY_METAL_PAD: the next window's rate from this one's kernels a present; with VICTORY_METAL_AB=pad
        // this window's half, then the other.
        const u64 kernels = atomic_exchange(&pad_kernels, 0), pads = atomic_exchange(&pad_done, 0);
        if (kernels && presents) atomic_store(&pad_rate, (pad_n() * presents << 16) / kernels);
        n += snprintf(line + n, sizeof line - n, "; VICTORY_METAL_PAD %llu: empty kernels added %llu (%.0f a present) to %llu "
                      "(%.0f a present)", pad_n(), pads, presents ? (double)pads / (double)presents : 0.0, kernels,
                      presents ? (double)kernels / (double)presents : 0.0);
    }
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (pull_one_enc()) n += snprintf(line + n, sizeof line - n, "; kernels in their prep's encoder (VICTORY_METAL_PULL_ONE_ENC=1) %llu passes",
                                      atomic_exchange(&pull_one, 0));
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    {
        const u64 by_mesh = atomic_exchange(&rect_n[0], 0), by_vertex = atomic_exchange(&rect_n[1], 0);
        if (by_mesh || by_vertex) n += snprintf(line + n, sizeof line - n, "; indirect rectangle lists by geometry %llu, by vertex program (VICTORY_METAL_RECT_VERTEX=1) %llu", by_mesh, by_vertex);
    }
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (light_every()) n += snprintf(line + n, sizeof line - n, "; light estimates gathered (VICTORY_METAL_LIGHT_EVERY=2) %llu, left out %llu",
                                     atomic_exchange(&light_n[0], 0), atomic_exchange(&light_n[1], 0));
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (copy_pipeline()) n += snprintf(line + n, sizeof line - n, "; copies in compute encoders (VICTORY_METAL_COPIES_IN_COMPUTE=1) %llu in %llu runs",
                                       atomic_exchange(&copies_made, 0), atomic_exchange(&copy_runs, 0));
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (extra_barriers()) n += snprintf(line + n, sizeof line - n, "; extra barriers (VICTORY_METAL_EXTRA_BARRIERS=%llu) %llu",
                                        extra_barriers(), atomic_exchange(&extra_sent, 0));
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (tile16_max()) {
        const u64 t16 = atomic_exchange(&tile16_passes, 0);
        n += snprintf(line + n, sizeof line - n, "; VICTORY_METAL_TILE16 %llu: passes with 16x16 tiles %llu (%.0f a present)",
                      tile16_max(), t16, presents ? (double)t16 / (double)presents : 0.0);
    }
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (pull_merge_on()) {
        u64 pm[PM_COUNTERS];
        for (int q = 0; q < PM_COUNTERS; q++) pm[q] = atomic_exchange(&pull_merge_n[q], 0);
        n += snprintf(line + n, sizeof line - n, "; VICTORY_METAL_PULL_MERGE: dispatches %llu (%.0f a present), runs %llu of %llu draws; runs "
                      "ended by: another pipeline %llu, heaps %llu, arguments %llu, %d draws %llu; no merged form %llu, no scratch room %llu",
                      pm[PM_KERNELS], presents ? (double)pm[PM_KERNELS] / (double)presents : 0.0, pm[PM_RUNS], pm[PM_DRAWS],
                      pm[PM_PIPELINE], pm[PM_HEAPS], pm[PM_ARGS], PULL_RUN_MAX, pm[PM_SPLIT], pm[PM_NO_FORM], pm[PM_NO_ROOM]);
    }
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    if (atomic_load(&cull_pipe)) {
        if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
        n += snprintf(line + n, sizeof line - n, "; meshlet visibility cuts %llu, direct culls %llu",
                      atomic_exchange(&cull_cuts, 0), atomic_exchange(&direct_culls, 0));
    }
    if (ab_name() && !ab_clearpass() && !ab_by_frames()) {
        // VICTORY_METAL_AB: this window's half, then the other.
        const int b = atomic_load(&ab_b);
        n += snprintf(line + n, sizeof line - n, "; window gpu %.1f ms", (double)atomic_exchange(&ab_gpu_ns, 0) * 1e-6);
        if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
        char frames[120];
        cp_frame_text(frames, sizeof frames, 2);
        n += snprintf(line + n, sizeof line - n, ";%s of the window", frames);
        if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
        n += snprintf(line + n, sizeof line - n, "; VICTORY_METAL_AB %s: ab %s", ab_name(), b ? "B" : "A");
        atomic_store(&ab_b, !b);
    }
    if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
    // The runs ended in the window (one still open is counted when it ends).
    n += snprintf(line + n, sizeof line - n, "; runs of pulled passes in a command buffer with no compute or copy of the title's between, by length (runs/passes):");
    for (int b = 0; b < PR_BUCKETS; b++) {
        if (n > (int)sizeof line - 1) n = (int)sizeof line - 1;
        n += snprintf(line + n, sizeof line - n, " %s %llu/%llu%s", pr_name[b], atomic_exchange(&pull_run_hist[b], 0),
                      atomic_exchange(&pull_run_passes[b], 0), b + 1 < PR_BUCKETS ? "," : "");
    }
    fprintf(stderr, "%s\n", line);
}
static void release_held(void);
// CULL_CUT_BEGIN
// Count producers and the consumer must not share a command buffer.
// Mark the boundary during scratch sizing, before any clamp can look
// ahead across it. Consecutive culls with only barriers share a cut.
struct cull_scan { int producer, pass; };
static inline int cut_before_cull(struct cull_scan *scan, const u64 *w, u64 kind, u64 len, u64 target)
{
    if (kind == K_BARRIER) return 0;
    if (kind == K_PASS) scan->pass = 1;
    if (kind == K_END_PASS) scan->pass = 0;
    if (!scan->pass && kind == K_INDIRECT && len == 17 && w[1] == 2 && w[5] && w[9] == target)
        return scan->producer;
    // A direct launch of the same kernel also publishes indirect arguments.
    // Keep earlier clamp batches from reading past the producer.
    if (!scan->pass && kind == K_DISPATCH && len == 12 && w[1] == target && w[6] && w[7] && w[8])
        return scan->producer;
    scan->producer = 1;
    return 0;
}
// CULL_CUT_END

// Called with submit_lock held. On a split, words becomes the exact prefix
// length so every lookahead (including the indirect clamp batch) stops here.
static id<MTLCommandBuffer> submit_piece(struct submit_args *a, u64 cull)
{
    // (`gap_note`: when what this command buffer holds was begun, handed on, taken to be encoded and committed.)
    const double sent_encoded = tl_now();
    const double sent_queued = a->queued_ago ? sent_encoded - (double)a->queued_ago * 1e-9 : 0;
    const double sent_prepared = a->prepared_ago ? sent_encoded - (double)a->prepared_ago * 1e-9 : 0;
    @autoreleasepool {
        const u64 *w = (const u64 *)(uintptr_t)a->stream;
        // VICTORY_METAL_ERROR_DETAIL=1: the same buffer (no retained references) with its encoders' execution status
        // kept for `report_error`; `ed_n` numbers its encoders in the order they are opened.
        const int ed = error_detail();
        unsigned ed_n = 0;
        // VICTORY_METAL_LABELS=1: whether the open compute encoder has had its label ("e <fnv>", `LAB_POST`).
        const int labs = metal_labels();
        int enc_named = 0;
        id<MTLCommandBuffer> commands;
        if (ed) {
            MTLCommandBufferDescriptor *cbd = [MTLCommandBufferDescriptor new];
            cbd.retainedReferences = NO;
            cbd.errorOptions = MTLCommandBufferErrorOptionEncoderExecutionStatus;
            commands = [queue commandBufferWithDescriptor:cbd];
        } else {
            commands = [queue commandBufferWithUnretainedReferences];
        }
        if (!commands) {
            // No serial or encoder state for work the queue refused.
            a->bad = 0;
            fprintf(stderr, "victory_metal: cannot allocate a title command buffer\n");
            return nil;
        }
        id<MTLCounterSampleBuffer> gt_sb = nil;
        int gt_q = 4; // samples an encoder in `gt_sb` (GT_AT)
        struct gt_rec gt_rec[GT_MAX];
        // VICTORY_METAL_NOBOUNDS: whether this command buffer's dispatches of the listed programs run without bounds
        // checks; with VICTORY_METAL_AB=bounds also its half (1 A, 2 B; else 0), read here once for both.
        // (And so for the second pipelines of VICTORY_METAL_AB=rcp and =loops.)
        // `ab_now`: this command buffer's half; AB_ON(name): whether switch `name` works in it (`ab_for`).
        const int ab_now = atomic_load(&ab_b) != 0;
        #define AB_ON(name_) (!ab_name() || strcmp(ab_name(), (name_)) != 0 || ab_now)
        // VICTORY_METAL_SKIP_DISPATCH: whether this command buffer leaves its programs' dispatches out.
        const int skip_now = atomic_load(&skip_n) && AB_ON("skip");
        #define SKIPPED(pipe_) (skip_now && skip_has(pipe_))
        const int nb_b = AB_ON("bounds"), nb_second = ab_now ? 1 << NB_RCP | 1 << NB_LOOPS | 1 << NB_NOFENCE | 1 << NB_SLOTS | 1 << NB_ALL : 0;
        const int nb_on = atomic_load(&nb_n) ? (nb_b ? 1 << NB_BOUNDS : 0) | nb_second : 0;
        const int nb_named = ab_name() && (strcmp(ab_name(), "bounds") == 0 || strcmp(ab_name(), "rcp") == 0 || strcmp(ab_name(), "loops") == 0
                                           || strcmp(ab_name(), "nofence") == 0 || strcmp(ab_name(), "slots") == 0 || strcmp(ab_name(), "bounds_all") == 0);
        const int nb_half = nb_named ? 1 + ab_now : 0;
        // VICTORY_METAL_AB=clearpass: the halves of its passes (1 A, 2 B, 3 both); by frames (`ab_by_frames`), its own.
        int cp_of = ab_by_frames() ? 1 + ab_now : 0;
        int gt_n = 0, gt_untimed = 0;
        struct gt_rec *gt_cur = NULL;
        // VICTORY_METAL_AB=gpu_times: what VICTORY_METAL_GPU_TIMES itself costs. Half A has no timestamps and none of
        // the copies its counts are read from.
        if (gt_enabled() && AB_ON("gpu_times")) {
            const u64 own0 = now_ns();
            MTLCounterSampleBufferDescriptor *sd = [MTLCounterSampleBufferDescriptor new];
            sd.counterSet = gt_set;
            sd.storageMode = MTLStorageModeShared;
            sd.sampleCount = (NSUInteger)GT_AT(GT_MAX);
            gt_sb = [device newCounterSampleBufferWithDescriptor:sd error:nil];
            if (!gt_sb) {
                // No buffer of four samples an encoder now: this command buffer's takes two.
                static _Atomic int told;
                if (!atomic_exchange(&told, 1))
                    fprintf(stderr, "victory_metal: GPU timestamps: no sample buffer of %d samples for a command buffer; two an encoder there, "
                            "its render pass stages not split (counted in the \"render pass stages\" line)\n", 4 * GT_MAX);
                gt_q = 2;
                sd.sampleCount = (NSUInteger)GT_AT(GT_MAX);
                gt_sb = [device newCounterSampleBufferWithDescriptor:sd error:nil];
            }
            atomic_fetch_add(&gt_own_ns[0], now_ns() - own0);
            if (gt_sb) atomic_fetch_add(&gt_own_buffers, 1);
        }
        id<MTLComputeCommandEncoder> compute = nil;
        id<MTLBlitCommandEncoder> blit = nil;
        id<MTLRenderCommandEncoder> render = nil;
        u64 cur_cpipe = 0, cur_ch0 = 0, cur_ch1 = 0;
        int cur_ctlab = 0, cur_rtlab[4] = {0, 0, 0, 0};
        u64 cur_rpipe = 0, cur_rdstate = ~0ull, cur_rh[4][2] = {{0}};
        u64 cur_raster[7] = {0}, cur_blend[2] = {0}, cur_sref[2] = {0};
        int cur_has_raster = 0, cur_has_blend = 0, cur_has_sref = 0;
        int compute_dirty = 0, render_dirty = 0, rect_expanded_next = 0;
        int compute_conc = 0, want_conc = 0;
        // VICTORY_METAL_RR_FRAG_WAIT (`rr_frag_level`): the last encoder ended (0 none, 1 compute, 2 blit, 3 render)
        // and whether a barrier came since the last render pass began; a pass right after a pass, with no barrier
        // since the one before began (level 1) or with (2), waits for the fence only before its fragment stage, so its
        // vertex/object/mesh work overlaps. Level 3: `prep_gonly` whether the open compute encoder is a pass prep
        // encoder opened right after a render pass (it waits and updates `gfence` only), `after_gonly` whether the
        // last encoder ended was one (the pass after it waits for `gfence` before its geometry, `fence` before its
        // fragment stage); `g3` whether compute and blit encoders update `gfence` too.
        const int rr_frag_wait = rr_frag_level(), g3 = rr_frag_wait >= 3;
        int prep_gonly = 0, after_gonly = 0;
        int compute_opened = ENC_TITLE; // why the open compute encoder was opened (ENC_*)
        int pull_pass = 0; // VICTORY_METAL_MESH_PULL: the open render pass has pulled draws (END_RENDER updates `pfence`)
        int pull_slot = 0; // and which of the two fences is that pass's (set with its kernels' encoder)
        // VICTORY_METAL_PULL_BATCH: whether this command buffer makes runs; the passes before word `batch_end` are in the
        // last run made, and `batch_pulls` whether that run has kernels.
        const int batch_on = pull_batch_level() && g3 && ab_for("batch");
        u64 batch_end = 0;
        int batch_pulls = 0;
        // A command buffer that is not committed (a bad stream) leaves these as it found them.
        const u64 pull_seq_0 = pull_seq;
        const int pfence_armed_0[2] = { pfence_armed[0], pfence_armed[1] };
        // (Log only: a run of pulled passes ends with its command buffer.)
        pull_run_broken = 1;
        int last_enc = 0, bar_since_render = 1;
        int compute_cause = ENC_TITLE; // why the next COMPUTE would open an encoder (ENC_*)
        int sw_chain = 0; // VICTORY_METAL_SPLIT_FNV: the place of the next compute encoder in a chain, 0 in none
        u64 sw_root = 0;  // and the listed pipeline that began that chain (each place's `gt_rec.root`)
        // Serial compute encoders match D3DMetal (`[commands computeCommandEncoder]`)
        // and prevent races when a title dispatches back-to-back compute passes
        // on the same UAV without an intervening UAV barrier.
        // `VICTORY_METAL_SERIAL_COMPUTE=0` opts back into concurrent dispatch.
        static int serial_compute = -1;
        if (serial_compute < 0) {
            const char *v = getenv("VICTORY_METAL_SERIAL_COMPUTE");
            serial_compute = (!v || strcmp(v, "0") != 0);
            // Three switches act on serial encoders only (`serial_compute &&` at each of them below): with
            // VICTORY_METAL_SERIAL_COMPUTE=0 they change nothing, which is said once, with the ones this run sets
            // (tools/macos/forjavi-play.sh sets all three in its recommended profile).
            if (!serial_compute) {
                const char *pipes = getenv("VICTORY_METAL_CONCURRENT_PIPES"), *run = getenv("VICTORY_METAL_CONCURRENT_RUN");
                const char *no_bar = getenv("VICTORY_METAL_SERIAL_NO_BARRIER");
                const int pipes_set = pipes && pipes[0], run_set = run && atoi(run) > 0, no_bar_set = no_bar && strcmp(no_bar, "0") != 0;
                fprintf(stderr, "victory_metal: WARNING: VICTORY_METAL_SERIAL_COMPUTE=0: every compute encoder dispatches concurrently and "
                        "every barrier the title asks for inside one is sent. Switches that act on serial encoders only do nothing in "
                        "this run: VICTORY_METAL_CONCURRENT_PIPES (%s), VICTORY_METAL_CONCURRENT_RUN (%s), "
                        "VICTORY_METAL_SERIAL_NO_BARRIER (%s)\n",
                        pipes_set ? "set: its pipelines get no encoder of their own" : "not set",
                        run_set ? "set: no run of dispatches is told apart" : "not set",
                        no_bar_set ? "set: no barrier is left out" : "not set");
            }
        }
        static id<MTLDepthStencilState> default_depth = nil;
        if (!default_depth) {
            MTLDepthStencilDescriptor *dd = [MTLDepthStencilDescriptor new];
            dd.depthCompareFunction = MTLCompareFunctionAlways;
            dd.depthWriteEnabled = NO;
            default_depth = [device newDepthStencilStateWithDescriptor:dd];
        }
        u64 pass_w = 0, pass_h = 0;
        // VICTORY_METAL_ERROR_DETAIL=1: a compute encoder's label names why it was opened; ED_POST leaves a signpost
        // for a pipeline an encoder sets (a compute pipeline's FNV when it is known, as VICTORY_METAL_GPU_TIMES logs it).
        static const char *const ED_CAUSE[ENC_CAUSES] = { "title", "pass prep", "indirect split", "depth sync", "clear uav", "mesh pull" };
#define ED_POST(enc, what, handle) do { if (ed) { u64 ed_f = pf_find(handle); \
            [(enc) insertDebugSignpost:ed_f ? [NSString stringWithFormat:@"%s %#llx fnv %016llx", (what), (unsigned long long)(handle), (unsigned long long)ed_f] \
                                            : [NSString stringWithFormat:@"%s %#llx", (what), (unsigned long long)(handle)]]; } } while (0)
#define LAB_POST(handle) do { if (labs && !enc_named && compute) { u64 lab_f = pf_find(handle); \
            if (lab_f) { compute.label = [NSString stringWithFormat:@"e %016llx", (unsigned long long)lab_f]; enc_named = 1; } } } while (0)
#define RESET_COMPUTE_CACHE() do { cur_cpipe = 0; cur_ch0 = 0; cur_ch1 = 0; cur_ctlab = 0; } while (0)
#define RESET_RENDER_CACHE() do { cur_rpipe = 0; cur_rdstate = ~0ull; memset(cur_rh, 0, sizeof(cur_rh)); memset(cur_rtlab, 0, sizeof(cur_rtlab)); cur_has_raster = 0; cur_has_blend = 0; cur_has_sref = 0; } while (0)
#define END_COMPUTE if (compute) { last_enc = 1; if (gt_cur && gt_cur->kind == 0 && gt_cur->chain) gt_cur->root = sw_root; \
            if (prep_gonly) { [compute updateFence:gfence]; after_gonly = 1; } \
            else { [compute updateFence:fence]; if (g3) [compute updateFence:gfence]; after_gonly = 0; } \
            prep_gonly = 0; [compute endEncoding]; compute = nil; compute_dirty = 0; compute_conc = 0; RESET_COMPUTE_CACHE(); }
#define END_BLIT if (blit) { last_enc = 2; after_gonly = 0; [blit updateFence:fence]; if (g3) [blit updateFence:gfence]; [blit endEncoding]; blit = nil; }
#define END_RENDER if (render) { last_enc = 3; after_gonly = 0; if (pull_pass) { [render updateFence:pfence[pull_slot] afterStages:MTLRenderStageVertex]; pfence_armed[pull_slot] = 1; pull_pass = 0; } [render updateFence:fence afterStages:ALL_RENDER]; [render endEncoding]; render = nil; render_dirty = 0; rect_expanded_next = 0; pass_w = 0; pass_h = 0; RESET_RENDER_CACHE(); }
#define COMPUTE OPEN_COMPUTE(0)
#define OPEN_COMPUTE(after_fx_) if (compute && compute_conc != want_conc) { END_COMPUTE } \
        if (!compute) { END_BLIT END_RENDER compute_conc = want_conc; compute_opened = compute_cause; atomic_fetch_add(&enc_compute, 1); enc_named = 0; \
            atomic_fetch_add(&enc_cause[compute_cause], 1); \
            if (compute_cause != ENC_PASS_PREP && compute_cause != ENC_MESH_PULL) pull_run_broken = 1; \
            if (gt_sb && gt_n < GT_MAX) { \
                MTLComputePassDescriptor *cpd = [MTLComputePassDescriptor computePassDescriptor]; \
                cpd.dispatchType = (serial_compute && !want_conc) ? MTLDispatchTypeSerial : MTLDispatchTypeConcurrent; \
                cpd.sampleBufferAttachments[0].sampleBuffer = gt_sb; \
                cpd.sampleBufferAttachments[0].startOfEncoderSampleIndex = GT_AT(gt_n); \
                cpd.sampleBufferAttachments[0].endOfEncoderSampleIndex = GT_AT(gt_n) + 1; \
                compute = [commands computeCommandEncoderWithDescriptor:cpd]; \
                gt_cur = &gt_rec[gt_n++]; memset(gt_cur, 0, sizeof *gt_cur); gt_cur->cause = (uint32_t)compute_cause; \
                gt_cur->after_metalfx = (after_fx_); \
            } else { \
                gt_cur = NULL; if (gt_sb) gt_untimed++; \
                compute = [commands computeCommandEncoderWithDispatchType:(serial_compute && !want_conc) ? MTLDispatchTypeSerial : MTLDispatchTypeConcurrent]; \
            } \
            if (ed) compute.label = [NSString stringWithFormat:@"compute %u (%s%s)", ed_n++, ED_CAUSE[compute_cause < ENC_CAUSES ? compute_cause : 0], want_conc ? ", concurrent" : ""]; \
            if (g3 && (compute_cause == ENC_PASS_PREP || compute_cause == ENC_MESH_PULL) && last_enc == 3) { prep_gonly = 1; [compute waitForFence:gfence]; } \
            else [compute waitForFence:fence]; } \
        compute_cause = ENC_TITLE;
#define BLIT if (!blit) { END_COMPUTE END_RENDER atomic_fetch_add(&enc_blit, 1); sw_chain = 0; pull_run_broken = 1; \
            if (gt_sb && gt_n < GT_MAX) { \
                MTLBlitPassDescriptor *bpd = [MTLBlitPassDescriptor blitPassDescriptor]; \
                bpd.sampleBufferAttachments[0].sampleBuffer = gt_sb; \
                bpd.sampleBufferAttachments[0].startOfEncoderSampleIndex = GT_AT(gt_n); \
                bpd.sampleBufferAttachments[0].endOfEncoderSampleIndex = GT_AT(gt_n) + 1; \
                blit = [commands blitCommandEncoderWithDescriptor:bpd]; \
                gt_cur = &gt_rec[gt_n++]; memset(gt_cur, 0, sizeof *gt_cur); gt_cur->kind = 2; \
            } else { \
                gt_cur = NULL; if (gt_sb) gt_untimed++; \
                blit = [commands blitCommandEncoder]; \
            } \
            if (ed) blit.label = [NSString stringWithFormat:@"blit %u", ed_n++]; \
            [blit waitForFence:fence]; } \
        if (gt_cur && gt_cur->kind == 2) gt_cur->calls++;
        // Indirect commands + TLAB arguments: pre-size pooled scratch and TLAB
        // shared buffers in one pass so dispatches/draws use `setBufferOffset:`
        // instead of per-call `setBytes:`.
        u64 indirect = 0, dmesh = 0, pargs = 0, scratch_bytes = 16, tlab_bytes = 0;
        u64 rect_expands = 0, rect_scratch_bytes = 0;
        struct cull_scan scan = {0};
        for (u64 i = 0; i < a->words;) {
            u64 h = w[i], k = h & 0xffff, l = (h >> 16) & 0xffff;
            if (l == 0 || l > a->words - i) break;
            if (cull && cut_before_cull(&scan, w + i, k, l, cull)) {
                a->words = i;
                break;
            }
            if (k == K_DISPATCH && l == 12) {
                tlab_bytes += (w[i + 5] + 15) & ~15ull;
            } else if (k == K_ARGS && l == 6) {
                tlab_bytes += (w[i + 3] + 15) & ~15ull;
            } else if (k == K_INDIRECT && l == 17) {
                indirect++;
                u64 rec_bytes = w[i + 1] >= 4 ? 32 : 20;
                scratch_bytes += ((w[i + 5] * rec_bytes + 15) & ~15ull) + sizeof(struct clamp_job);
                // A merged run's share per draw: its first group and arguments address, and the run's header,
                // grid end, merged arguments and job (a run has two draws or more).
                if (w[i + 1] == 3) scratch_bytes += 96;
                if (w[i + 1] == 2) tlab_bytes += (w[i + 13] + 15) & ~15ull;
            } else if (k == K_DRAW_MESH && l == 7) {
                // A merged run of direct draws: a draw's first group, and its share of the run's header and end.
                dmesh++;
                scratch_bytes += 64;
            } else if (k == K_MARGS && l == 10) {
                // The merged draw's arguments and the restored ones after it; its table rows.
                tlab_bytes += 2 * ((w[i + 3] + 15) & ~15ull);
                scratch_bytes += 4 * w[i + 7] + 16;
            } else if (k == K_PARGS && l == 16) {
                // A pulled draw's arguments; its record, groups and indexed draw (64 bytes) and its prep job.
                pargs++;
                tlab_bytes += (w[i + 2] + 15) & ~15ull;
                scratch_bytes += 112;
                // VICTORY_METAL_PULL_MERGE: its share of a run: its first group and user data, and (a run has two
                // draws or more) the run's header, grid end, merged groups and job.
                if (pull_merge_on()) scratch_bytes += 128 + 4 * w[i + 14];
            } else if (k == K_EXPAND_RECTS_INDIRECT && l >= 9) {
                rect_expands++;
                u64 out_b = w[i + 5] * 6ull * (w[i + 4] & 0xffffffffu);
                rect_scratch_bytes += (out_b + 15) & ~15ull;
            }
            i += l;
        }
        id<MTLBuffer> rect_scratch = rect_scratch_bytes > 0 ? rect_expand_scratch_buf(rect_scratch_bytes) : nil;
        u64 *rect_offs = rect_expands ? calloc(rect_expands, sizeof(u64)) : NULL;
        u64 rect_scratch_used = 0, rect_seen = 0, rect_prepped = 0;
        static u64 scratch_serial[32];
        static __strong id<MTLBuffer> scratch_buf[32];
        id<MTLBuffer> scratch = nil;
        int scratch_slot = -1;
        u64 *clamped_at = NULL, scratch_used = 16, indirect_seen = 0, dmesh_seen = 0;
        int32_t *dm_role = NULL; // per direct mesh draw: 0 not merged, r + 1 the head of merged run r, -1 a merged draw after it
        // VICTORY_METAL_MESH_PULL: the command buffer's pulled draws, and per indirect and per direct mesh draw
        // 0 (not pulled) or its place there + 1; whether the open pass has the ring's address as its vertex stage's
        // arguments; whether a K_PARGS came since the last mesh draw. (A direct draw of no group has place -1:
        // nothing to run or draw.)
        struct pull_draw *pull_draws = NULL;
        int32_t *pull_ind = NULL, *pull_dir = NULL;
        uint32_t *pull_next = NULL; // VICTORY_METAL_MESH_PULL_SORT: per pulled draw, the next one of its compute pipeline in its pass
        u64 pull_n = 0;
        int pull_vb = 0, pargs_pending = 0;
        float half_vp[2] = { 0, 0 }; // half the size of the open pass's first viewport, in pixels
        // The mesh draws whose groups the GPU writes into the scratch (`mq_*`): where, and the threads of a group.
        const int mq_on = mesh_count_on() && AB_ON("gpu_times");
        struct mq_job *mq = NULL;
        int mq_n = 0, mq_cap = 0;
#define MQ_ADD(at_off, what, thr) do { if (mq_on) { \
            if (mq_n == mq_cap) { int cap = mq_cap ? 2 * mq_cap : 256; struct mq_job *more = realloc(mq, (size_t)cap * sizeof *mq); if (more) { mq = more; mq_cap = cap; } } \
            if (mq_n < mq_cap) mq[mq_n++] = (struct mq_job){ (at_off), (uint32_t)(what), (uint32_t)(thr) }; } } while (0)
        // VICTORY_METAL_MESH_PULL: a pulled draw `pd` in the open pass, whose pipeline is its pull variant's: the
        // vertex stage's arguments are the ring's address (until a vertex pipeline's K_ARGS binds its own).
        // VICTORY_METAL_CONSERVATIVE: the vertex program of a conservative pipeline (victory-shader `emit::touched`)
        // also takes the draw's record, where the indices' place is, and half the viewport, and draws without
        // indices: four vertices for each primitive, which are the arguments the prep wrote for it. A plain pulled
        // draw after it finds the ring where it was.
#define PULL_DRAW(pd) do { \
            const int wide_ = (pd)->pa[14] != 0; \
            if (!pull_vb) { \
                [render useResource:pull_ring_buf usage:MTLResourceUsageRead stages:MTLRenderStageVertex]; \
                [render useResource:scratch usage:MTLResourceUsageRead stages:MTLRenderStageVertex]; \
            } \
            if (!pull_vb || wide_) { \
                const struct pull_wide_args at_ = { pull_ring_buf.gpuAddress, scratch.gpuAddress + (pd)->out_off, { half_vp[0], half_vp[1] }, { 0, 0 } }; \
                [render setVertexBytes:&at_ length:wide_ ? sizeof at_ : sizeof at_.ring atIndex:2]; cur_rtlab[0] = 0; \
                pull_vb = 1; \
            } \
            if (!pull_pass) { pull_pass = 1; atomic_fetch_add(&pull_passes, 1); } \
            if (wide_) { \
                [render drawPrimitives:MTLPrimitiveTypeTriangleStrip indirectBuffer:scratch indirectBufferOffset:(pd)->out_off + 32]; \
                atomic_fetch_add(&pull_wide, 1); \
            } else [render drawIndexedPrimitives:MTLPrimitiveTypeTriangle indexType:MTLIndexTypeUInt32 indexBuffer:pull_ring_buf indexBufferOffset:0 \
                           indirectBuffer:scratch indirectBufferOffset:(pd)->out_off + 32]; \
            render_dirty = 1; atomic_fetch_add(&pull_cmds, 1); \
            if (gt_cur && gt_cur->kind == 1) gt_cur->pull++; \
        } while (0)
        struct gq_job *gq = NULL; // VICTORY_METAL_SPLIT_FNV: indirect dispatches whose groups are read back
        int gq_n = 0, gq_cap = 0;
        int32_t *merge_role = NULL; // per indirect: 0 not merged, r + 1 the head of merged run r, -1 a merged draw after it
        struct merge_run *merge_runs = NULL;
        u64 merge_runs_n = 0, merge_runs_cap = 0;
        const u64 *last_args[4] = {NULL, NULL, NULL, NULL}; // the last K_ARGS operands by stage, to restore after a merged draw
        const int direct_runs = dmesh >= 2 && merge_draws_on();
        u64 done_serial = (indirect || direct_runs || tlab_bytes) ? event.signaledValue : 0;
        if (indirect || direct_runs || pargs) {
            for (int i = 0; i < 32; i++) {
                if (scratch_buf[i] && scratch_serial[i] <= done_serial && scratch_buf[i].length >= scratch_bytes) {
                    scratch = scratch_buf[i];
                    scratch_slot = i;
                    break;
                }
            }
            if (!scratch) {
                u64 want = (scratch_bytes + 65535) & ~65535ull;
                scratch = [device newBufferWithLength:want options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
                if (scratch) {
                    for (int i = 0; i < 32; i++) {
                        if (!scratch_buf[i] || scratch_serial[i] <= done_serial) {
                            scratch_buf[i] = scratch;
                            scratch_slot = i;
                            break;
                        }
                    }
                }
            }
            if (scratch) memset(scratch.contents, 0, 16);
            if (indirect) clamped_at = calloc(indirect, sizeof(u64));
            if (indirect && merge_draws_on()) merge_role = calloc(indirect, sizeof(int32_t));
            if (direct_runs && scratch) dm_role = calloc(dmesh, sizeof(int32_t));
            if (pargs && scratch && pull_ring()) {
                pull_draws = calloc(pargs, sizeof *pull_draws);
                if (pull_draws && pull_sort() && ab_for("sort") && pargs < 0xffffffffull) pull_next = calloc(pargs, sizeof(uint32_t));
                if (pull_draws && indirect) pull_ind = calloc(indirect, sizeof(int32_t));
                if (pull_draws && dmesh) pull_dir = calloc(dmesh, sizeof(int32_t));
            }
        }
        static u64 tlab_serial[32];
        static __strong id<MTLBuffer> tlab_buf[32];
        id<MTLBuffer> tlab = nil;
        uint8_t *tlab_ptr = NULL;
        u64 tlab_cap = 0, tlab_used = 0;
        int tlab_slot = -1;
        if (tlab_bytes) {
            for (int i = 0; i < 32; i++) {
                if (tlab_buf[i] && tlab_serial[i] <= done_serial && tlab_buf[i].length >= tlab_bytes) {
                    tlab = tlab_buf[i];
                    tlab_slot = i;
                    break;
                }
            }
            if (!tlab) {
                u64 want = (tlab_bytes + 262143) & ~262143ull;
                if (want < 1048576) want = 1048576;
                tlab = [device newBufferWithLength:want options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
                if (tlab) {
                    for (int i = 0; i < 32; i++) {
                        if (!tlab_buf[i] || tlab_serial[i] <= done_serial) {
                            tlab_buf[i] = tlab;
                            tlab_slot = i;
                            break;
                        }
                    }
                }
            }
            if (tlab) {
                tlab_ptr = (uint8_t *)tlab.contents;
                tlab_cap = tlab.length;
            }
        }
        u64 at = 0;
        int ok = 1;
        u64 cur_begin[52], prev_begin[52];
        int have_cur = 0, adj = 0;
        // VICTORY_METAL_MERGE_PASSES: its level; whether the K_END_PASS before left its pass open for the next
        // K_PASS to continue; whether the open encoder has a viewport, a scissor set.
        const int mp_level = merge_passes_level();
        int mp_next = 0, mp_vp = 0, mp_sc = 0;
        // The open pass's run of direct mesh draws and its pipelines (`dm_*`, `pp_*`; past 64 different pipelines
        // every further one counts as new).
        int dmr_prev = 0, dmr_args_only = 0, dmr_len = 0, pp_n = 0, pp_sets_here = 0, pp_returns_here = 0;
        u64 dmr_pipe = 0, dmr_breaker = 0, pp_seen[64];
        // VICTORY_METAL_AMBIENT_OPT=depth: the operands of the ambient gather just encoded that kept its depth.
        const u64 *ambient_gathered = NULL;
        while (at < a->words) {
            u64 header = w[at];
            u64 kind = header & 0xffff, len = (header >> 16) & 0xffff;
            if (len == 0 || at + len > a->words) { ok = 0; break; }
            const u64 *o = w + at + 1;
            if (kind != K_PASS && kind != K_END_PASS) { if (adj && kind == K_BARRIER) atomic_fetch_add(&bp_bar, 1); adj = 0; }
            if (!bpx_open && kind != K_PASS && kind != K_END_PASS)
                bpx_between |= kind == K_BARRIER ? 1u
                             : kind == K_DISPATCH || kind == K_SYNC_DEPTH || kind == K_AMBIENT || kind == K_CLEAR_UAV || kind == K_UPSCALE
                               || (kind == K_INDIRECT && len == 17 && o[0] == 2) ? 2u
                             : kind == K_COPY || kind == K_FILL || kind == K_UPLOAD || kind == K_DOWNLOAD || kind == K_COPY_TEXTURE ? 4u : 8u;
            if (gt_cur && gt_cur->kind == 1 && render
                && (kind == K_DRAW || kind == K_DRAW_INDEXED || kind == K_DRAW_MESH || kind == K_DRAW_GEOMETRY))
                gt_cur->calls++;
            if (gt_sb && render) {
                // Direct mesh draws' runs and the pass's pipelines (`dm_*`, `pp_*`), before the command runs:
                // `cur_rpipe` is still the pipeline before a K_RENDER_PIPELINE here.
                if (kind == K_DRAW_MESH) {
                    atomic_fetch_add(&dm_draws, 1);
                    if (dmr_prev && dmr_args_only && dmr_pipe == cur_rpipe) dmr_len++;
                    else {
                        if (dmr_prev) {
                            atomic_fetch_add(&dm_break[dmr_breaker < 32 ? dmr_breaker : 31], 1);
                            if (dmr_pipe == cur_rpipe) atomic_fetch_add(&dm_same_pipe, 1);
                            if (dmr_len == 1) atomic_fetch_add(&dm_single, 1);
                        }
                        atomic_fetch_add(&dm_runs, 1);
                        dmr_len = 1;
                    }
                    dmr_prev = 1; dmr_args_only = 1; dmr_pipe = cur_rpipe; dmr_breaker = 0;
                } else if (kind != K_ARGS && kind != K_MARGS && kind != K_END_PASS && kind != K_PASS) {
                    if (dmr_args_only) dmr_breaker = kind;
                    dmr_args_only = 0;
                }
                if (kind == K_RENDER_PIPELINE && len == 3 && o[0] != cur_rpipe) {
                    int seen = 0;
                    for (int q = 0; q < pp_n; q++) if (pp_seen[q] == o[0]) { seen = 1; break; }
                    pp_sets_here++;
                    if (seen) pp_returns_here++;
                    else { if (pp_n < 64) pp_seen[pp_n] = o[0]; pp_n++; }
                }
                if (kind == K_END_PASS || kind == K_PASS) { // (a pass also ends where the next begins)
                    if (dmr_prev && dmr_len == 1) atomic_fetch_add(&dm_single, 1);
                    dmr_prev = 0; dmr_len = 0;
                    if (pp_n) {
                        atomic_fetch_add(&pp_passes, 1); atomic_fetch_add(&pp_sets, (u64)pp_sets_here);
                        atomic_fetch_add(&pp_distinct, (u64)pp_n); atomic_fetch_add(&pp_returns, (u64)pp_returns_here);
                        atomic_fetch_add(&pp_hist[pp_n == 1 ? 0 : pp_n < 4 ? 1 : pp_n < 8 ? 2 : pp_n < 16 ? 3 : 4], 1);
                        int z = -1;
                        for (int q = 0; q < PPZ; q++) if (pp_sz[q].passes && pp_sz[q].w == (uint32_t)pass_w && pp_sz[q].h == (uint32_t)pass_h) { z = q; break; }
                        if (z < 0) for (int q = 0; q < PPZ; q++) if (!pp_sz[q].passes) { z = q; pp_sz[q].w = (uint32_t)pass_w; pp_sz[q].h = (uint32_t)pass_h; break; }
                        if (z >= 0) { pp_sz[z].passes++; pp_sz[z].sets += (u64)pp_sets_here; pp_sz[z].distinct += (u64)pp_n; pp_sz[z].returns += (u64)pp_returns_here; }
                    }
                    pp_n = 0; pp_sets_here = 0; pp_returns_here = 0;
                }
            }
            if (gt_cur && gt_cur->kind == 1 && render) {
                // A draw command's kind, before it runs: indirect draws by kind (0 and 1 vertex, 3 mesh, 4 and 5
                // the geometry emulation; a merged run's head draws mesh, the draws after it nothing).
                int dk = DK_NONE;
                if (kind == K_DRAW || kind == K_DRAW_INDEXED) dk = DK_VERTEX;
                else if (kind == K_DRAW_MESH && pull_dir && dmesh_seen < dmesh && pull_dir[dmesh_seen] > 0) dk = DK_PULL;
                else if (kind == K_INDIRECT && len == 17 && pull_ind && indirect_seen < indirect && pull_ind[indirect_seen] > 0) dk = DK_PULL;
                else if (kind == K_DRAW_MESH && dm_role && dmesh_seen < dmesh && dm_role[dmesh_seen] < 0) dk = DK_NONE;
                else if (kind == K_DRAW_MESH || kind == K_DRAW_GEOMETRY) dk = DK_MESH;
                else if (kind == K_INDIRECT && len == 17 && o[0] != 2 && o[4]) {
                    int32_t role = merge_role && indirect_seen < indirect ? merge_role[indirect_seen] : 0;
                    dk = role < 0 ? DK_NONE : role > 0 || o[0] >= 3 ? DK_MESH_INDIRECT : DK_VERTEX_INDIRECT;
                }
                if (dk != DK_NONE) {
                    gt_cur->dcmds++;
                    if (gt_cur->first == DK_NONE) gt_cur->first = (uint32_t)dk;
                    if (dk == DK_VERTEX || dk == DK_VERTEX_INDIRECT || dk == DK_PULL) gt_cur->vtx = 1;
                    else if (!gt_cur->vtx) gt_cur->mesh_first++;
                }
            }
            switch (kind) {
            case K_INDIRECT: {
                if (len != 17) { ok = 0; break; }
                u64 k = indirect_seen++, records = o[4];
                if (!records) break;
                if (o[0] >= 4 || (o[0] == 0 && o[9] == 1)) atomic_fetch_add(&rect_n[o[0] == 0], 1);
                u64 off = ~0ull;
                // (Before any encoder is asked for. The clamp of indirect dispatches' groups is as it was, code and
                // order: a dispatch left out is only not among the jobs the two scans below gather for it, so that no
                // clamp is made for records nothing will fetch.)
                if (o[0] == 2 && SKIPPED(o[8])) { atomic_fetch_add(&skip_done, 1); break; }
                if (o[0] == 2) {
                    COMPUTE
                    // VICTORY_METAL_INDIRECT_NO_CLAMP=1: straight from the title's records.
                    const int direct = indirect_direct(o);
                    if (direct) {
                        off = 0;
                    } else if (clamped_at && clamped_at[k]) {
                        off = clamped_at[k];
                    } else if (scratch && clamped_at) {
                        // A cull can write the very next dispatch's count.
                        // Never fold that read into the cull's own prep, even
                        // if the list has no explicit barrier between them.
                        const int cull_batch = cull && o[8] == cull;
                        u64 n_jobs = 0;
                        for (u64 si = at, sk = k; si < a->words;) {
                            u64 sh = w[si], sl = (sh >> 16) & 0xffff, skind = sh & 0xffff;
                            if (sl == 0 || sl > a->words - si) break;
                            if (skind == K_INDIRECT && sl == 17 && w[si + 1] == 2) {
                                // A dispatch in this batch can produce the next count.
                                // Stop before reading it, even when the producer is
                                // an ordinary pipeline between the cull and its consumer.
                                if (si != at && cull && (w[si + 9] == cull || w[si + 6])) break;
                                if (!clamped_at[sk] && w[si + 5] && w[si + 2] && !indirect_direct(w + si + 1) && !SKIPPED(w[si + 9])) n_jobs++;
                                if (cull_batch) break;
                                sk++;
                            } else if (skind != K_DISPATCH) {
                                break;
                            }
                            si += sl;
                        }
                        if (n_jobs > 0) {
                            u64 jobs_off = scratch_used;
                            scratch_used += n_jobs * sizeof(struct clamp_job);
                            struct clamp_job *jobs = (struct clamp_job *)((uint8_t *)scratch.contents + jobs_off);
                            u64 ji = 0;
                            for (u64 si = at, sk = k; si < a->words && ji < n_jobs;) {
                                u64 sh = w[si], sl = (sh >> 16) & 0xffff, skind = sh & 0xffff;
                                if (sl == 0) break;
                                if (skind == K_INDIRECT && sl == 17 && w[si + 1] == 2) {
                                    const u64 *co = w + si + 1;
                                    if (!clamped_at[sk] && co[4] && co[1] && !indirect_direct(co) && !SKIPPED(co[8])) {
                                        u64 out_off = scratch_used;
                                        scratch_used += (co[4] * 20 + 15) & ~15ull;
                                        __unsafe_unretained id<MTLBuffer> inb = OBJ(co[1]);
                                        __unsafe_unretained id<MTLBuffer> cntb = co[5] ? OBJ(co[5]) : nil;
                                        jobs[ji++] = (struct clamp_job){
                                            .in_gpu = inb.gpuAddress + co[2],
                                            .count_gpu = cntb ? (cntb.gpuAddress + co[6]) : 0,
                                            .out_off = (uint32_t)out_off,
                                            .kind = 2,
                                            .stride = (uint32_t)co[3],
                                            .records = (uint32_t)co[4],
                                            .counted = co[5] != 0,
                                            .widest = (uint32_t)co[7],
                                            .vertices = 0,
                                            ._pad = 0,
                                        };
                                        clamped_at[sk] = out_off;
                                    }
                                    sk++;
                                } else if (skind != K_DISPATCH) {
                                    break;
                                }
                                si += sl;
                            }
                            if (compute_dirty) {
                                [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                                compute_dirty = 0;
                                atomic_fetch_add(&ic_n[IC_BAR_BEFORE], 1);
                            }
                            dispatch_clamp_batch(compute, scratch, jobs_off, ji);
                            atomic_fetch_add(&ic_n[IC_RUNS], 1);
                            atomic_fetch_add(&ic_n[IC_JOBS], ji);
                            // End and restart the compute encoder so the indirect command
                            // processor waits on the MTLFence before reading clamped args
                            // from `scratch` (`MTLBarrierScopeBuffers` only orders shader
                            // buffer reads, not indirect dispatch fetches).
                            // VICTORY_METAL_CLAMP_NO_SPLIT=1 keeps the encoder and puts a buffer
                            // memory barrier there instead, a probe of whether the barrier orders
                            // the fetch too (metal::tests' clamped_indirect_dispatches_read_this_
                            // submits_records); the clamp's bindings are dropped from the cache.
                            static int no_split = -1;
                            if (no_split < 0) { const char *e = getenv("VICTORY_METAL_CLAMP_NO_SPLIT"); no_split = e && strcmp(e, "0") != 0; }
                            // The command processor also needs to see the fresh
                            // *clamped* count. Fence just that batch.
                            if (no_split && !cull_batch) {
                                [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                                RESET_COMPUTE_CACHE();
                                atomic_fetch_add(&ic_n[IC_BAR_AFTER], 1);
                            } else {
                                atomic_fetch_add(&ic_n[IC_SPLITS], 1);
                                // In a chain, an encoder holding only this clamp is a place of its own.
                                if (sw_chain && gt_cur && gt_cur->kind == 0 && !gt_cur->calls && !gt_cur->ind && !gt_cur->chain) {
                                    gt_cur->chain = (uint32_t)sw_chain; gt_cur->how = 2;
                                    sw_chain = sw_chain < SW_MAX ? sw_chain + 1 : 0;
                                }
                                END_COMPUTE
                                compute_cause = ENC_INDIRECT_SPLIT;
                                COMPUTE
                            }
                        }
                        off = clamped_at[k] ? clamped_at[k] : ~0ull;
                    }
                    if (off == ~0ull) break;
                    // VICTORY_METAL_SPLIT_FNV: as for a dispatch (K_DISPATCH); ending the encoder here also orders
                    // the clamp before the indirect fetch, as the split does.
                    if (split_n && !sw_chain && gt_cur && gt_cur->kind == 0 && split_pipe(o[8])) {
                        sw_root = o[8];
                        if (gt_cur->calls || gt_cur->ind) {
                            gt_cur->chain = 1; gt_cur->how = 3;
                            END_COMPUTE
                            COMPUTE
                            sw_chain = 2;
                        } else sw_chain = 1;
                    }
                    if (gt_cur && gt_cur->kind == 0) {
                        if (!gt_cur->ipipe) gt_cur->ipipe = o[8];
                        if (gt_cur->lastp != o[8]) { gt_cur->pchg++; gt_cur->lastp = o[8]; }
                        if (sw_chain && !gt_cur->chain && !gt_cur->calls && !gt_cur->ind) {
                            gt_cur->chain = (uint32_t)sw_chain; gt_cur->how = 1; gt_cur->pipe = o[8];
                            gt_cur->tx = (uint32_t)o[13]; gt_cur->ty = (uint32_t)o[14]; gt_cur->tz = (uint32_t)o[15];
                        }
                        gt_cur->ind += (uint32_t)records;
                        if (split_n && scratch && !direct) {
                            if (gq_n == gq_cap) {
                                int cap = gq_cap ? 2 * gq_cap : 64;
                                struct gq_job *more = realloc(gq, (size_t)cap * sizeof *gq);
                                if (more) { gq = more; gq_cap = cap; }
                            }
                            if (gq_n < gq_cap) gq[gq_n++] = (struct gq_job){ (int)(gt_cur - gt_rec), (uint32_t)records, off };
                        }
                    }
                    const u64 run_ = nb_on ? nb_swap(o[8], nb_on) : o[8];
                    if (cur_cpipe != run_) { [compute setComputePipelineState:OBJ(run_)]; cur_cpipe = run_; ED_POST(compute, "indirect dispatch", o[8]); LAB_POST(o[8]); }
                    if (o[9] && cur_ch0 != o[9]) { [compute setBuffer:OBJ(o[9]) offset:0 atIndex:0]; cur_ch0 = o[9]; }
                    if (o[10] && cur_ch1 != o[10]) { [compute setBuffer:OBJ(o[10]) offset:0 atIndex:1]; cur_ch1 = o[10]; }
                    if (tlab_ptr && o[12] && tlab_used + o[12] <= tlab_cap) {
                        u64 toff = tlab_used;
                        memcpy(tlab_ptr + toff, (const void *)(uintptr_t)o[11], o[12]);
                        tlab_used += (o[12] + 15) & ~15ull;
                        if (!cur_ctlab) { [compute setBuffer:tlab offset:toff atIndex:2]; cur_ctlab = 1; }
                        else [compute setBufferOffset:toff atIndex:2];
                    } else {
                        [compute setBytes:(const void *)(uintptr_t)o[11] length:o[12] atIndex:2];
                        cur_ctlab = 0;
                    }
                    if (direct) {
                        // Each record's first three words are its groups, where the title wrote them.
                        __unsafe_unretained id<MTLBuffer> records_buffer = OBJ(o[1]);
                        for (u64 r = 0; r < records; r++)
                            [compute dispatchThreadgroupsWithIndirectBuffer:records_buffer indirectBufferOffset:o[2] + o[3] * r
                                                     threadsPerThreadgroup:MTLSizeMake(o[13], o[14], o[15])];
                        atomic_fetch_add(&ic_n[IC_DIRECT], 1);
                        atomic_fetch_add(&ic_n[IC_DIRECT_RECORDS], records);
                    } else {
                        for (u64 r = 0; r < records; r++)
                            [compute dispatchThreadgroupsWithIndirectBuffer:scratch indirectBufferOffset:off + 20 * r
                                                     threadsPerThreadgroup:MTLSizeMake(o[13], o[14], o[15])];
                        atomic_fetch_add(&ic_n[IC_CLAMPED], 1);
                        atomic_fetch_add(&ic_n[IC_CLAMPED_RECORDS], records);
                    }
                    compute_dirty = 3;
                    if (sw_chain) { END_COMPUTE sw_chain = sw_chain < SW_MAX ? sw_chain + 1 : 0; }
                    else if (cull && o[8] == cull) {
                        // Publish the visible set on both the normal fence
                        // and the one used by overlapping mesh preparation.
                        END_COMPUTE
                    }
                    break;
                }
                if (!render) { ok = 0; break; }
                {
                    // VICTORY_METAL_MESH_PULL: a pulled draw's kernel ran before the pass. One recorded as pulled but
                    // not taken (no ring, no room) draws nothing: the pipeline set is no mesh pipeline.
                    const int was_pulled = pargs_pending;
                    pargs_pending = 0;
                    if (pull_ind && pull_ind[k]) {
                        PULL_DRAW(&pull_draws[pull_ind[k] - 1]);
                        if (o[0] == 3 && merge_role) atomic_fetch_add(&merge_n[MERGE_OUT], 1);
                        rect_expanded_next = 0;
                        break;
                    }
                    if (was_pulled) { atomic_fetch_add(&pull_unplaced, 1); rect_expanded_next = 0; break; }
                }
                if (merge_role && merge_role[k] < 0) break; // drawn by its run's merged draw
                if (merge_role && merge_role[k] > 0) {
                    struct merge_run *mr = &merge_runs[merge_role[k] - 1];
                    u64 table = scratch.gpuAddress + mr->table_off;
                    for (int st = 1; st <= 2; st++) {
                        const u64 *m = mr->margs[st];
                        if (m) merge_bind(render, st, tlab, tlab_ptr, &tlab_used, tlab_cap, cur_rtlab, cur_rh,
                                          (const void *)(uintptr_t)m[1], m[2], m[3], m[4], m[7], table);
                    }
                    [render useResource:scratch usage:MTLResourceUsageRead stages:MTLRenderStageMesh | MTLRenderStageFragment];
                    [render setRenderPipelineState:OBJ(mr->pipeline)];
                    [render drawMeshThreadgroupsWithIndirectBuffer:scratch indirectBufferOffset:mr->args_off
                                       threadsPerObjectThreadgroup:MTLSizeMake(1, 1, 1)
                                         threadsPerMeshThreadgroup:MTLSizeMake(o[8], o[9], o[10])];
                    MQ_ADD(mr->args_off, MQ_MERGED, o[8] * o[9] * o[10]);
                    // Back to the title's pipeline and the last draw's arguments, for what follows.
                    if (cur_rpipe) [render setRenderPipelineState:OBJ(cur_rpipe)];
                    for (int st = 1; st <= 2; st++) {
                        const u64 *la = last_args[st];
                        if (la) merge_bind(render, st, tlab, tlab_ptr, &tlab_used, tlab_cap, cur_rtlab, cur_rh,
                                           (const void *)(uintptr_t)la[1], la[2], la[3], la[4], ~0ull, 0);
                    }
                    render_dirty = 1;
                    atomic_fetch_add(&merge_n[MERGE_OUT], 1);
                    rect_expanded_next = 0;
                    break;
                }
                if (o[0] == 3 && merge_role) atomic_fetch_add(&merge_n[MERGE_OUT], 1);
                off = clamped_at ? clamped_at[k] : 0;
                if (!off || off == ~0ull) break;
                render_dirty = 1;
                if (o[0] == 4 || o[0] == 5) {
                    uint32_t vertices = (uint32_t)o[8], prims = (uint32_t)o[9];
                    if (!vertices || !prims) break;
                    struct draw_info info = {
                        .index_type = (uint16_t)(o[0] == 5 ? o[11] : 0), .topology = 3,
                        .primitives_per_mesh_group = (uint16_t)prims, .object_group_vertices = (uint16_t)vertices,
                        .mesh_group_primitives = (uint16_t)prims, .geometry_instances = (uint16_t)(o[10] ? o[10] : 1),
                        .index_buffer = o[0] == 5 ? o[12] : 0,
                    };
                    [render setObjectBytes:&info length:sizeof(info) atIndex:5];
                    [render setMeshBytes:&info length:sizeof(info) atIndex:5];
                    for (u64 r = 0; r < records; r++) {
                        u64 rec = off + 32 * r;
                        [render setObjectBuffer:scratch offset:rec atIndex:4];
                        [render drawMeshThreadgroupsWithIndirectBuffer:scratch indirectBufferOffset:rec + 20
                                           threadsPerObjectThreadgroup:MTLSizeMake(vertices, 1, 1)
                                             threadsPerMeshThreadgroup:MTLSizeMake(prims, 1, 1)];
                        MQ_ADD(rec + 20, MQ_GEOMETRY, prims);
                    }
                    break;
                }
                for (u64 r = 0; r < records; r++) {
                    u64 rec = off + 20 * r;
                    if (o[0] == 0 || (o[0] == 1 && rect_expanded_next))
                        [render drawPrimitives:(MTLPrimitiveType)o[8] indirectBuffer:scratch indirectBufferOffset:rec];
                    else if (o[0] == 1)
                        [render drawIndexedPrimitives:(MTLPrimitiveType)o[8] indexType:o[9] ? MTLIndexTypeUInt32 : MTLIndexTypeUInt16
                                          indexBuffer:OBJ(o[10]) indexBufferOffset:o[11] indirectBuffer:scratch indirectBufferOffset:rec];
                    else {
                        [render drawMeshThreadgroupsWithIndirectBuffer:scratch indirectBufferOffset:rec
                                           threadsPerObjectThreadgroup:MTLSizeMake(1, 1, 1)
                                             threadsPerMeshThreadgroup:MTLSizeMake(o[8], o[9], o[10])];
                        MQ_ADD(rec, MQ_INDIRECT, o[8] * o[9] * o[10]);
                    }
                }
                rect_expanded_next = 0;
                break;
            }
            case K_DISPATCH:
                if (len != 12) { ok = 0; break; }
                if (SKIPPED(o[0])) { atomic_fetch_add(&skip_done, 1); break; }
                atomic_fetch_add(&disp_n, 1);
                want_conc = serial_compute && conc_n && conc_pipe(o[0]);
                // VICTORY_METAL_CONCURRENT_RUN=<n>: a run of n or more dispatches (with barriers between, which are kept) that
                // would start a compute encoder goes to a concurrent one; shorter runs stay serial.
                static int run_min = -1;
                if (run_min < 0) { const char *e = getenv("VICTORY_METAL_CONCURRENT_RUN"); run_min = e ? atoi(e) : 0; }
                if (run_min > 0 && serial_compute && !want_conc) {
                    if (compute) want_conc = compute_conc;
                    else {
                        int nd = 0;
                        for (u64 j = at; j < a->words && nd < run_min; ) {
                            u64 hk = w[j] & 0xffff, hl = (w[j] >> 16) & 0xffff;
                            if (!hl) break;
                            if (hk == K_DISPATCH) nd++; else if (hk != K_BARRIER) break;
                            j += hl;
                        }
                        want_conc = nd >= run_min;
                    }
                }
                COMPUTE
                // VICTORY_METAL_SPLIT_FNV: a dispatch of a listed pipeline outside a chain starts one in an encoder
                // of its own. An encoder already holding work (indirect dispatches, as every encoder after a
                // clamp's split begins; or other dispatches) ends first, and that work is the chain's place 1.
                if (split_n && !sw_chain && gt_cur && gt_cur->kind == 0 && compute && split_pipe(o[0])) {
                    sw_root = o[0];
                    if (gt_cur->calls || gt_cur->ind) {
                        gt_cur->chain = 1; gt_cur->how = 3;
                        END_COMPUTE
                        COMPUTE
                        sw_chain = 2;
                    } else sw_chain = 1;
                }
                want_conc = 0;
                // VICTORY_METAL_EXTRA_BARRIERS: one of ours where the title has none.
                if (extra_barriers() && compute_dirty && AB_ON("barriers")) {
                    static u64 seen;
                    if (++seen % extra_barriers() == 0) {
                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        atomic_fetch_add(&extra_sent, 1);
                    }
                }
                if (gt_cur && gt_cur->kind == 0 && compute) gt_cur->groups += o[5] * o[6] * o[7];
                if (gt_cur && gt_cur->kind == 0 && compute && gt_cur->lastp != o[0]) { gt_cur->pchg++; gt_cur->lastp = o[0]; }
                if (gt_cur && gt_cur->kind == 0 && compute && gt_cur->calls++ == 0) {
                    gt_cur->gx = (uint32_t)o[5]; gt_cur->gy = (uint32_t)o[6]; gt_cur->gz = (uint32_t)o[7]; gt_cur->pipe = o[0];
                    gt_cur->tx = (uint32_t)o[8]; gt_cur->ty = (uint32_t)o[9]; gt_cur->tz = (uint32_t)o[10];
                    if (sw_chain) gt_cur->chain = (uint32_t)sw_chain;
                }
                const u64 run_ = nb_on ? nb_swap(o[0], nb_on) : o[0];
                if (cur_cpipe != run_) { [compute setComputePipelineState:OBJ(run_)]; cur_cpipe = run_; ED_POST(compute, "dispatch", o[0]); LAB_POST(o[0]); }
                if (o[1] && cur_ch0 != o[1]) { [compute setBuffer:OBJ(o[1]) offset:0 atIndex:0]; cur_ch0 = o[1]; }
                if (o[2] && cur_ch1 != o[2]) { [compute setBuffer:OBJ(o[2]) offset:0 atIndex:1]; cur_ch1 = o[2]; }
                if (tlab_ptr && o[4] && tlab_used + o[4] <= tlab_cap) {
                    u64 toff = tlab_used;
                    memcpy(tlab_ptr + toff, (const void *)(uintptr_t)o[3], o[4]);
                    tlab_used += (o[4] + 15) & ~15ull;
                    if (!cur_ctlab) { [compute setBuffer:tlab offset:toff atIndex:2]; cur_ctlab = 1; }
                    else [compute setBufferOffset:toff atIndex:2];
                } else {
                    [compute setBytes:(const void *)(uintptr_t)o[3] length:o[4] atIndex:2];
                    cur_ctlab = 0;
                }
                [compute dispatchThreadgroups:MTLSizeMake(o[5], o[6], o[7])
                        threadsPerThreadgroup:MTLSizeMake(o[8], o[9], o[10])];
                compute_dirty = 3;
                const int direct_cull = cull && o[0] == cull && o[5] && o[6] && o[7];
                if (direct_cull) atomic_fetch_add(&direct_culls, 1);
                if (sw_chain) { END_COMPUTE sw_chain = sw_chain < SW_MAX ? sw_chain + 1 : 0; }
                else if (direct_cull) { END_COMPUTE }
                break;
            case K_BARRIER: {
                // Inside a compute encoder or a render pass, a memory barrier;
                // skip redundant barriers with no intervening work (new encoders
                // already synchronized via `waitForFence:`).
                // With hints (K_BARRIER_*; a header without them and without operands is as before): of one scope,
                // none in a compute encoder or none in a render pass, before the fragment stage alone; with
                // operands, for those textures alone. `compute_dirty` holds what is written and not yet behind a
                // barrier: 1 buffers, 2 textures (every write sets both; a barrier of one scope clears its own,
                // one for resources clears neither).
                if (len > 9) { ok = 0; break; }
                const int b_scope = (header & K_BARRIER_TEXTURES) ? 2 : (header & K_BARRIER_BUFFERS) ? 1 : 3;
                u64 b_res = len - 1;
                __unsafe_unretained id<MTLResource> bres[8];
                for (u64 q = 0; q < b_res; q++) {
                    __unsafe_unretained id obj = TOBJ(o[q]);
                    if (!obj) { b_res = 0; break; } // (then a barrier of its scope)
                    bres[q] = obj;
                }
                bar_since_render = 1;
                if (compute && compute_dirty) {
                    u64 fr_at = at + len;
                    while (fr_at < a->words && (w[fr_at] & 0xffff) == K_BARRIER && ((w[fr_at] >> 16) & 0xffff))
                        fr_at += (w[fr_at] >> 16) & 0xffff;
                    u64 fr_kind = fr_at < a->words ? (w[fr_at] & 0xffff) : 0;
                    if (fr_at >= a->words) atomic_fetch_add(&fr_end, 1);
                    else if (fr_kind == K_UPLOAD || fr_kind == K_DOWNLOAD || fr_kind == K_COPY_TEXTURE || fr_kind == K_COPY
                             || fr_kind == K_FILL) atomic_fetch_add(&fr_blit, 1);
                    else if (fr_kind == K_PASS) atomic_fetch_add(&fr_pass, 1);
                    else atomic_fetch_add(&fr_compute, 1);
                }
                if (compute && compute_dirty) {
                    // A serial encoder already runs each dispatch after the one before it, memory effects included,
                    // so VICTORY_METAL_SERIAL_NO_BARRIER=1 leaves the extra memory barrier out there (a concurrent
                    // encoder, for VICTORY_METAL_CONCURRENT_PIPES, keeps it).
                    static int no_bar = -1;
                    if (no_bar < 0) { const char *e = getenv("VICTORY_METAL_SERIAL_NO_BARRIER"); no_bar = e && strcmp(e, "0") != 0; }
                    if (no_bar && serial_compute && !compute_conc) { atomic_fetch_add(&bar_skipped, 1); compute_dirty = 0; }
                    else if (header & K_BARRIER_NO_COMPUTE) atomic_fetch_add(&bar_no_compute, 1);
                    else if (b_res) {
                        [compute memoryBarrierWithResources:bres count:(NSUInteger)b_res];
                        atomic_fetch_add(&bar_sent, 1);
                        atomic_fetch_add(&bar_res, 1);
                    } else {
                        const int eff = compute_dirty & b_scope;
                        if (eff) {
                            [compute memoryBarrierWithScope:((eff & 1) ? MTLBarrierScopeBuffers : 0) | ((eff & 2) ? MTLBarrierScopeTextures : 0)];
                            atomic_fetch_add(&bar_sent, 1);
                            if (eff != 3) atomic_fetch_add(&bar_narrow, 1);
                            compute_dirty &= ~eff;
                        } else atomic_fetch_add(&bar_no_compute, 1);
                    }
                }
                if (render && render_dirty) {
                    const MTLRenderStages before = (header & K_BARRIER_FRAGMENT) ? MTLRenderStageFragment : ALL_RENDER;
                    if (header & K_BARRIER_NO_RENDER) atomic_fetch_add(&bar_no_render, 1);
                    else if (b_res)
                        [render memoryBarrierWithResources:bres count:(NSUInteger)b_res afterStages:ALL_RENDER beforeStages:before];
                    else {
                        [render memoryBarrierWithScope:b_scope == 2 ? MTLBarrierScopeTextures : b_scope == 1 ? MTLBarrierScopeBuffers
                                                       : (MTLBarrierScopeBuffers | MTLBarrierScopeTextures)
                                           afterStages:ALL_RENDER
                                          beforeStages:before];
                        // (Only a whole barrier leaves nothing unsynced.)
                        if (b_scope == 3 && before == ALL_RENDER) render_dirty = 0;
                    }
                }
                END_BLIT
                break;
            }
            case K_COPY:
                atomic_fetch_add(&cmd_copy, 1);
                if (len != 6) { ok = 0; break; }
                // VICTORY_METAL_COPIES_IN_COMPUTE: (`at` is this command's first word: the run is taken whole.)
                if (copy_pipeline() && AB_ON("copies")) {
                    u64 end = at;
                    int dispatch = 0;
                    const u64 run = copy_run(w, a->words, at, &end, &dispatch);
                    if (run && (compute || dispatch)) {
                        COMPUTE
                        if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        [compute setComputePipelineState:copy_pipeline()];
                        RESET_COMPUTE_CACHE();
                        u64 since = at; // the first copy no barrier has followed
                        for (u64 c = at; c < end; c += (w[c] >> 16) & 0xffff) {
                            if ((w[c] & 0xffff) != K_COPY) {
                                // The title's own barrier between two copies stays one (several in a row: one).
                                if (since < c) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                                since = c + ((w[c] >> 16) & 0xffff);
                                continue;
                            }
                            const u64 *q = w + c + 1;
                            int meets = 0;
                            for (u64 d = since; d < c && !meets; d += (w[d] >> 16) & 0xffff) {
                                if ((w[d] & 0xffff) != K_COPY) continue;
                                const u64 *e = w + d + 1;
                                #define COPY_MEETS(b1_, o1_, b2_, o2_) ((b1_) == (b2_) && (o1_) < (o2_) + e[4] && (o2_) < (o1_) + q[4])
                                meets = COPY_MEETS(q[0], q[1], e[2], e[3]) || COPY_MEETS(q[2], q[3], e[2], e[3]) || COPY_MEETS(q[2], q[3], e[0], e[1]);
                                #undef COPY_MEETS
                            }
                            if (meets) { [compute memoryBarrierWithScope:MTLBarrierScopeBuffers]; since = c; }
                            const uint32_t n = (uint32_t)(q[4] / 4);
                            [compute setBuffer:OBJ(q[0]) offset:q[1] atIndex:0];
                            [compute setBuffer:OBJ(q[2]) offset:q[3] atIndex:1];
                            [compute setBytes:&n length:sizeof n atIndex:2];
                            [compute dispatchThreadgroups:MTLSizeMake((n + 63) / 64, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                        }
                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        compute_dirty = 0;
                        atomic_fetch_add(&copies_made, run);
                        atomic_fetch_add(&copy_runs, 1);
                        len = end - at; // (what the loop goes on by)
                        break;
                    }
                }
                BLIT
                [blit copyFromBuffer:OBJ(o[0]) sourceOffset:o[1] toBuffer:OBJ(o[2]) destinationOffset:o[3] size:o[4]];
                break;
            case K_FILL:
                atomic_fetch_add(&cmd_fill, 1);
                if (len != 5) { ok = 0; break; }
                BLIT
                [blit fillBuffer:OBJ(o[0]) range:NSMakeRange(o[1], o[2]) value:(uint8_t)o[3]];
                break;
            case K_PASS: {
                sw_chain = 0; // a render pass ends a VICTORY_METAL_SPLIT_FNV chain
                if (len >= 53) {
                    if (ab_clearpass()) {
                        cp_of |= o[42] & K_PASS_HALF_B ? 2 : 1;
                        atomic_store(&cp_last, o[42] & K_PASS_HALF_B ? 2 : 1);
                    }
                    atomic_fetch_add(&bp_passes, 1);
                    if (adj) {
                        atomic_fetch_add(&bp_pairs, 1);
                        int same = 1, clear = 0;
                        for (int q = 0; q < 8; q++) {
                            if (o[5 * q] != prev_begin[5 * q] || o[5 * q + 1] != prev_begin[5 * q + 1]) same = 0;
                            if (o[5 * q] && (o[5 * q + 2] & 0xff) % 3 == 1) clear = 1;
                        }
                        if (o[40] != prev_begin[40] || o[41] != prev_begin[41] || o[44] != prev_begin[44] || o[45] != prev_begin[45]) same = 0;
                        if (o[48] != prev_begin[48] || o[49] != prev_begin[49] || o[50] != prev_begin[50] || o[51] != prev_begin[51]) same = 0;
                        if (o[40] && (o[42] & 0xff) % 3 == 1) clear = 1;
                        if (o[44] && (o[46] & 0xff) % 3 == 1) clear = 1;
                        if (same) { atomic_fetch_add(&bp_same, 1); if (!clear) atomic_fetch_add(&bp_merge, 1); }
                    }
                    memcpy(cur_begin, o, 52 * sizeof(u64)); have_cur = 1; adj = 0;
                }
                // The pass against the one before it, whatever lay between (`bpx_*`).
                int bpx_cont = 0;
                if (len >= 53) {
                    if (bpx_have) {
                        const unsigned bw = bpx_between;
                        const int b = bw == 0 ? BPB_NONE : bw == 1 ? BPB_BARRIER : (bw & ~1u) == 2 ? BPB_COMPUTE
                                    : (bw & ~1u) == 4 ? BPB_BLIT : BPB_MIXED;
                        int clear = 0, clear2 = 0;
                        const int same = bpx_same_targets(o, bpx_prev, &clear);
                        atomic_fetch_add(&bpx_pairs[b], 1);
                        if (same) { atomic_fetch_add(&bpx_same[b], 1); if (!clear) atomic_fetch_add(&bpx_merge[b], 1); }
                        bpx_cont = same && !clear && b <= BPB_BARRIER;
                        if (!same && bpx_have2 && bpx_same_targets(o, bpx_prev2, &clear2)) atomic_fetch_add(&bpx_aba, 1);
                    }
                    memcpy(bpx_prev2, bpx_prev, sizeof bpx_prev2); bpx_have2 = bpx_have;
                    memcpy(bpx_prev, o, sizeof bpx_prev); bpx_have = 1;
                    bpx_between = 0; bpx_open = 1;
                }
                if (len != 53) { ok = 0; break; }
                // VICTORY_METAL_MERGE_PASSES: the pass continues the open one (`mp_continues` at its K_END_PASS):
                // the encoder stays. Nothing below opens a compute encoder for such a pass (it has no indirect
                // draw, no pulled draw and no rectangle expansion); its runs of direct mesh draws are still found.
                const int mp_join = mp_next && render != nil;
                mp_next = 0;
                if (!mp_join) {
                END_BLIT
                END_RENDER
                }
                // VICTORY_MERGE_DRAWS: the pass's runs of indirect mesh draws to merge, their tables and jobs.
                u64 merge_jobs_off = 0, merge_jobs = 0;
                u64 prep_jobs = 0; // the pass's clamp, merge and rectangle jobs, for VICTORY_METAL_GPU_TIMES
                if (merge_role && clamped_at && scratch && merge_runs_pipeline()) {
                    u64 run_k[MERGE_MAX_RUN];
                    const u64 *run_m[MERGE_MAX_RUN][4];
                    const u64 *run_c[MERGE_MAX_RUN];
                    u64 run_n = 0;
                    const u64 *pend[4] = {NULL, NULL, NULL, NULL}; // K_MARGS since the last indirect draw
                    int args_only = 0;
                    u64 breaker = 0; // the first command other than arguments since the last indirect draw
                    struct merge_job jobs_here[512];
                    u64 jobs_n = 0;
                    // Ends the run collected so far: two draws or more become a merged run.
                    #define MERGE_CLOSE() do { \
                        if (run_n >= 2 && jobs_n < 512) { \
                            const u64 *mm = run_m[0][2], *mf = run_m[0][1]; \
                            u64 sm = mm[6], sp = mf ? mf[6] : 0; \
                            u64 rows_m = (8 + run_n + 1 + 3) & ~3ull, rows_p = rows_m + run_n * sm; \
                            u64 words = rows_p + run_n * sp; \
                            u64 t_off = (scratch_used + 15) & ~15ull; \
                            u64 a_off = (t_off + 4 * words + 15) & ~15ull; \
                            u64 g_off = (a_off + 8 * run_n + 15) & ~15ull; \
                            if (g_off + 16 <= scratch.length) { \
                                scratch_used = g_off + 16; \
                                uint32_t *t = (uint32_t *)((uint8_t *)scratch.contents + t_off); \
                                uint64_t *ad = (uint64_t *)((uint8_t *)scratch.contents + a_off); \
                                memset(t, 0, 32); \
                                t[0] = (uint32_t)run_n; t[1] = (uint32_t)sm; t[2] = (uint32_t)rows_m; t[3] = (uint32_t)sp; t[4] = (uint32_t)rows_p; \
                                for (u64 d = 0; d < run_n; d++) { \
                                    const uint8_t *bm = (const uint8_t *)(uintptr_t)run_m[d][2][1]; \
                                    memcpy(t + rows_m + d * sm, bm + run_m[d][2][5], 4 * sm); \
                                    if (sp) { \
                                        const uint8_t *bp = (const uint8_t *)(uintptr_t)run_m[d][1][1]; \
                                        memcpy(t + rows_p + d * sp, bp + run_m[d][1][5], 4 * sp); \
                                    } \
                                    __unsafe_unretained id<MTLBuffer> ib = OBJ(run_c[d][1]); \
                                    ad[d] = ib.gpuAddress + run_c[d][2]; \
                                } \
                                if (merge_runs_n == merge_runs_cap) { \
                                    merge_runs_cap = merge_runs_cap ? 2 * merge_runs_cap : 64; \
                                    merge_runs = realloc(merge_runs, merge_runs_cap * sizeof *merge_runs); \
                                } \
                                struct merge_run *mr = &merge_runs[merge_runs_n++]; \
                                mr->pipeline = mm[8]; mr->table_off = t_off; mr->args_off = g_off; \
                                for (int st = 0; st < 4; st++) mr->margs[st] = run_m[0][st]; \
                                merge_role[run_k[0]] = (int32_t)merge_runs_n; \
                                for (u64 d = 1; d < run_n; d++) merge_role[run_k[d]] = -1; \
                                jobs_here[jobs_n++] = (struct merge_job){(uint32_t)t_off, (uint32_t)a_off, (uint32_t)g_off, (uint32_t)run_n}; \
                                atomic_fetch_add(&merge_n[MERGE_RUNS], 1); \
                                atomic_fetch_add(&merge_n[MERGE_MERGED], run_n); \
                            } else atomic_fetch_add(&merge_n[MERGE_NO_SPACE], run_n); \
                        } else if (run_n >= 2) atomic_fetch_add(&merge_n[MERGE_NO_SPACE], run_n); \
                        run_n = 0; \
                    } while (0)
                    for (u64 i = at + len, k = indirect_seen; i < a->words;) {
                        u64 h = w[i], l = (h >> 16) & 0xffff, hk = h & 0xffff;
                        if (l == 0 || hk == K_END_PASS || hk == K_PASS) break;
                        const u64 *c = w + i + 1;
                        if (hk == K_MARGS && l == 10) {
                            if (c[0] < 4) pend[c[0]] = c;
                        } else if (hk == K_INDIRECT && l == 17) {
                            if (c[0] == 3) {
                                atomic_fetch_add(&merge_n[MERGE_IN], 1);
                                const u64 *mm = pend[2];
                                if (c[4] != 1 || c[5]) {
                                    MERGE_CLOSE();
                                    atomic_fetch_add(&merge_n[MERGE_COUNTED], 1);
                                } else if (!mm || !mm[8]) {
                                    MERGE_CLOSE();
                                    atomic_fetch_add(&merge_n[MERGE_NO_VARIANT], 1);
                                } else {
                                    int joins = run_n > 0;
                                    if (joins && !args_only) {
                                        joins = 0;
                                        atomic_fetch_add(&merge_n[MERGE_NOT_ARGS_ONLY], 1);
                                        atomic_fetch_add(&merge_break[breaker < 32 ? breaker : 31], 1);
                                    } else if (joins && (!margs_alike(run_m[0][2], mm) || !margs_alike(run_m[0][1], pend[1]))) {
                                        joins = 0; atomic_fetch_add(&merge_n[MERGE_OUTSIDE], 1);
                                    } else if (joins && run_n >= MERGE_MAX_RUN) { joins = 0; atomic_fetch_add(&merge_n[MERGE_SPLIT], 1); }
                                    if (!joins) MERGE_CLOSE();
                                    run_k[run_n] = k;
                                    for (int st = 0; st < 4; st++) run_m[run_n][st] = pend[st];
                                    run_c[run_n] = c;
                                    run_n++;
                                }
                            } else MERGE_CLOSE();
                            k++;
                            for (int st = 0; st < 4; st++) pend[st] = NULL;
                            args_only = 1;
                        } else if (hk != K_ARGS) {
                            if (args_only) breaker = hk;
                            args_only = 0;
                        }
                        i += l;
                    }
                    MERGE_CLOSE();
                    #undef MERGE_CLOSE
                    if (jobs_n) {
                        merge_jobs_off = (scratch_used + 15) & ~15ull;
                        if (merge_jobs_off + jobs_n * sizeof(struct merge_job) <= scratch.length) {
                            memcpy((uint8_t *)scratch.contents + merge_jobs_off, jobs_here, jobs_n * sizeof(struct merge_job));
                            scratch_used = merge_jobs_off + jobs_n * sizeof(struct merge_job);
                            merge_jobs = jobs_n;
                        } else {
                            // No room for the jobs: none of these runs is merged after all.
                            for (u64 r = merge_runs_n - jobs_n; r < merge_runs_n; r++)
                                for (u64 q = 0; q < indirect; q++)
                                    if (merge_role[q] == (int32_t)(r + 1)) merge_role[q] = 0;
                            for (u64 q = 0; q < indirect; q++) if (merge_role[q] == -1 && q >= indirect_seen) merge_role[q] = 0;
                            atomic_fetch_add(&merge_n[MERGE_NO_SPACE], jobs_n);
                        }
                    }
                }
                // Runs of direct mesh draws to merge (`dm_role`): the same test as for indirect ones (a merged
                // pipeline, the same arguments outside the user data, only arguments between two draws), and groups
                // in x alone with one thread group size. The table is whole here: each draw's first group, the end.
                if (dm_role && scratch) {
                    u64 run_k[MERGE_MAX_RUN], run_g[MERGE_MAX_RUN], run_n = 0;
                    const u64 *run_m[MERGE_MAX_RUN][4];
                    const u64 *run_c0 = NULL;
                    const u64 *pend[4] = {NULL, NULL, NULL, NULL};
                    int args_only = 0;
                    #define DIRECT_CLOSE() do { \
                        if (run_n >= 2) { \
                            const u64 *mm = run_m[0][2], *mf = run_m[0][1]; \
                            u64 sm = mm[6], sp = mf ? mf[6] : 0; \
                            u64 rows_m = (8 + run_n + 1 + 3) & ~3ull, rows_p = rows_m + run_n * sm; \
                            u64 words = rows_p + run_n * sp; \
                            u64 t_off = (scratch_used + 15) & ~15ull; \
                            if (t_off + 4 * words + 16 <= scratch.length) { \
                                scratch_used = t_off + 4 * words; \
                                uint32_t *t = (uint32_t *)((uint8_t *)scratch.contents + t_off); \
                                memset(t, 0, 32); \
                                t[0] = (uint32_t)run_n; t[1] = (uint32_t)sm; t[2] = (uint32_t)rows_m; t[3] = (uint32_t)sp; t[4] = (uint32_t)rows_p; \
                                u64 first = 0; \
                                for (u64 d = 0; d < run_n; d++) { \
                                    t[8 + d] = (uint32_t)first; first += run_g[d]; \
                                    const uint8_t *bm = (const uint8_t *)(uintptr_t)run_m[d][2][1]; \
                                    memcpy(t + rows_m + d * sm, bm + run_m[d][2][5], 4 * sm); \
                                    if (sp) { \
                                        const uint8_t *bp = (const uint8_t *)(uintptr_t)run_m[d][1][1]; \
                                        memcpy(t + rows_p + d * sp, bp + run_m[d][1][5], 4 * sp); \
                                    } \
                                } \
                                t[8 + run_n] = (uint32_t)first; \
                                if (merge_runs_n == merge_runs_cap) { \
                                    merge_runs_cap = merge_runs_cap ? 2 * merge_runs_cap : 64; \
                                    merge_runs = realloc(merge_runs, merge_runs_cap * sizeof *merge_runs); \
                                } \
                                struct merge_run *mr = &merge_runs[merge_runs_n++]; \
                                mr->pipeline = mm[8]; mr->table_off = t_off; mr->args_off = 0; mr->groups = first; \
                                for (int st = 0; st < 4; st++) mr->margs[st] = run_m[0][st]; \
                                dm_role[run_k[0]] = (int32_t)merge_runs_n; \
                                for (u64 d = 1; d < run_n; d++) dm_role[run_k[d]] = -1; \
                                atomic_fetch_add(&dmm_runs, 1); \
                                atomic_fetch_add(&dmm_draws, run_n); \
                            } \
                        } \
                        run_n = 0; \
                    } while (0)
                    for (u64 i = at + len, k = dmesh_seen; i < a->words;) {
                        u64 h = w[i], l = (h >> 16) & 0xffff, hk = h & 0xffff;
                        if (l == 0 || hk == K_END_PASS || hk == K_PASS) break;
                        const u64 *c = w + i + 1;
                        if (hk == K_MARGS && l == 10) {
                            if (c[0] < 4) pend[c[0]] = c;
                        } else if (hk == K_DRAW_MESH && l == 7) {
                            const u64 *mm = pend[2];
                            // The merged draw needs every member's mesh-stage rows and, where the first has a
                            // fragment stage, each one's fragment rows too.
                            if (!mm || !mm[8] || c[1] != 1 || c[2] != 1 || c[0] > 0xffffff) {
                                DIRECT_CLOSE();
                            } else {
                                int joins = run_n > 0 && args_only && run_n < MERGE_MAX_RUN
                                    && c[3] == run_c0[3] && c[4] == run_c0[4] && c[5] == run_c0[5]
                                    && margs_alike(run_m[0][2], mm) && margs_alike(run_m[0][1], pend[1]);
                                if (!joins) DIRECT_CLOSE();
                                if (!run_n) run_c0 = c;
                                run_k[run_n] = k; run_g[run_n] = c[0];
                                for (int st = 0; st < 4; st++) run_m[run_n][st] = pend[st];
                                run_n++;
                            }
                            k++;
                            for (int st = 0; st < 4; st++) pend[st] = NULL;
                            args_only = 1;
                        } else if (hk != K_ARGS) {
                            args_only = 0;
                        }
                        i += l;
                    }
                    DIRECT_CLOSE();
                    #undef DIRECT_CLOSE
                }
                // VICTORY_METAL_PULL_BATCH: a run's first pass prepares the whole run: the pulled draws and the clamps below
                // are then those of all its passes, to `prep_to`. A pass of the run after it has them already.
                const int batched = at < batch_end;
                int batch_here = 0;
                if (!batched) {
                    batch_end = 0; batch_pulls = 0;
                    if (batch_on && pull_draws && scratch && !merge_role && !dm_role && pull_batch_room()) {
                        u64 n = 0;
                        batch_end = pull_batch_end(w, a->words, at, &n);
                        if (batch_end) {
                            batch_here = 1;
                            atomic_fetch_add(&pb_runs, 1);
                            atomic_fetch_add(&pb_passes, n);
                        }
                    }
                }
                const u64 prep_to = batched ? at + len : batch_here ? batch_end : a->words;
                // VICTORY_METAL_MESH_PULL: the pass's mesh draws recorded with K_PARGS (direct with groups in x alone,
                // indirect with one record and no count; not in a merged run): each one's 64 bytes of scratch, its
                // arguments with the addresses of its record and of the ring, and its prep job.
                const u64 pull_first = pull_n;
                if (pull_draws && scratch) {
                    const u64 *pp = NULL; // the K_PARGS since the last mesh draw
                    #define PULL_TAKE(role, gpu, n_groups) do { \
                        u64 plen = pp[1], o_off = (scratch_used + 15) & ~15ull; \
                        if (pull_n < pargs && tlab_ptr && plen && tlab_used + plen <= tlab_cap && pp[4] + 8 <= plen && pp[5] + 8 <= plen \
                            && pp[6] && pp[7] >= 4 && pp[7] <= 4096 && !(pp[7] & 3) && o_off + 64 <= scratch.length && o_off + 64 <= 0xffffffffull) { \
                            u64 t_off = tlab_used, rec = scratch.gpuAddress + o_off, ring = pull_ring_buf.gpuAddress; \
                            memcpy(tlab_ptr + t_off, (const void *)(uintptr_t)pp[0], plen); \
                            memcpy(tlab_ptr + t_off + pp[4], &rec, 8); \
                            memcpy(tlab_ptr + t_off + pp[5], &ring, 8); \
                            tlab_used += (plen + 15) & ~15ull; \
                            scratch_used = o_off + 64; \
                            pull_draws[pull_n] = (struct pull_draw){ pp, o_off, t_off, (gpu), (n_groups), 0, 0 }; \
                            (role) = (int32_t)++pull_n; \
                        } \
                    } while (0)
                    for (u64 i = at + len, k = indirect_seen, dk = dmesh_seen; i < prep_to;) {
                        u64 h = w[i], l = (h >> 16) & 0xffff, hk = h & 0xffff;
                        if (l == 0 || (!batch_here && (hk == K_END_PASS || hk == K_PASS))) break;
                        const u64 *c = w + i + 1;
                        if (hk == K_END_PASS || hk == K_PASS) pp = NULL;
                        else if (hk == K_PARGS && l == 16) pp = c;
                        else if (hk == K_INDIRECT && l == 17) {
                            if (pp && c[0] == 3 && c[4] == 1 && !c[5] && c[1] && pull_ind && !(merge_role && merge_role[k])) {
                                __unsafe_unretained id<MTLBuffer> ib = OBJ(c[1]);
                                PULL_TAKE(pull_ind[k], ib.gpuAddress + c[2], 0);
                            }
                            pp = NULL;
                            k++;
                        } else if (hk == K_DRAW_MESH && l == 7) {
                            if (pp && c[1] == 1 && c[2] == 1 && c[0] == 0 && pull_dir && dk < dmesh) {
                                pull_dir[dk] = -1; // a direct draw of no group: no kernel, no draw
                                atomic_fetch_add(&pull_none, 1);
                            } else if (pp && c[1] == 1 && c[2] == 1 && c[0] <= 65535 && pull_dir && dk < dmesh && !(dm_role && dm_role[dk]))
                                PULL_TAKE(pull_dir[dk], 0, c[0]);
                            pp = NULL;
                            dk++;
                        }
                        i += l;
                    }
                    #undef PULL_TAKE
                    u64 pulled = pull_n - pull_first, jobs_off = (scratch_used + 15) & ~15ull;
                    if (pulled && jobs_off + pulled * sizeof(struct pull_job) > scratch.length) {
                        // No room for the jobs: none of these draws is pulled after all.
                        for (u64 q = 0; q < indirect && pull_ind; q++) if (pull_ind[q] > (int32_t)pull_first) pull_ind[q] = 0;
                        for (u64 q = 0; q < dmesh && pull_dir; q++) if (pull_dir[q] > (int32_t)pull_first) pull_dir[q] = 0;
                        atomic_fetch_add(&pull_unplaced, pulled);
                        pull_n = pull_first;
                        pulled = 0;
                    }
                    if (pulled) {
                        struct pull_job *jobs = (struct pull_job *)((uint8_t *)scratch.contents + jobs_off);
                        scratch_used = jobs_off + pulled * sizeof(struct pull_job);
                        for (u64 q = 0; q < pulled; q++) {
                            const struct pull_draw *pd = &pull_draws[pull_first + q];
                            jobs[q] = (struct pull_job){ pd->args_gpu, (uint32_t)pd->groups, (uint32_t)(pd->pa[8] * pd->pa[9] * pd->pa[10]),
                                                         ((uint32_t)pd->pa[7] & ~3u) | (pd->pa[14] != 0),
                                                         (uint32_t)pd->out_off };
                        }
                        // VICTORY_METAL_PULL_MERGE: the pass's runs and their tables. Whether this window merges
                        // (VICTORY_METAL_AB) is read here alone: the kernels go by the draws' `run`.
                        u64 run_jobs_off = 0, run_jobs = 0;
                        if (pull_merge_on() && ab_for("merge") && pull_runs_pipeline()) {
                            // Half as many runs as draws at most. No room for the jobs or a run's table: its draws
                            // run one by one.
                            run_jobs_off = (scratch_used + 15) & ~15ull;
                            const u64 most = pulled / 2;
                            struct pull_run_job *rj = NULL;
                            if (most && run_jobs_off + most * sizeof *rj <= scratch.length) {
                                rj = (struct pull_run_job *)((uint8_t *)scratch.contents + run_jobs_off);
                                scratch_used = run_jobs_off + most * sizeof *rj;
                            } else if (most) atomic_fetch_add(&pull_merge_n[PM_NO_ROOM], 1);
                            for (u64 q = pull_first; rj && q < pull_n;) {
                                const u64 *p0 = pull_draws[q].pa;
                                u64 n = 1;
                                int why = -1;
                                for (; q + n < pull_n; n++) {
                                    if (n == PULL_RUN_MAX) { why = PM_SPLIT; break; }
                                    if (pull_draws[q + n].out_off != pull_draws[q].out_off + 64 * n) { why = PM_ARGS; break; }
                                    if ((why = pull_run_breaks(p0, pull_draws[q + n].pa)) >= 0) break;
                                }
                                if (why >= 0) atomic_fetch_add(&pull_merge_n[why], 1);
                                if (n >= 2) {
                                    const u64 words = p0[13], rows = (8 + n + 1 + 3) & ~3ull;
                                    const u64 t_off = (scratch_used + 15) & ~15ull;
                                    const u64 g_off = (t_off + 4 * (rows + n * words) + 15) & ~15ull;
                                    if (g_off + 16 <= scratch.length && g_off + 16 <= 0xffffffffull) {
                                        scratch_used = g_off + 16;
                                        uint32_t *t = (uint32_t *)((uint8_t *)scratch.contents + t_off);
                                        memset(t, 0, 32);
                                        t[0] = (uint32_t)n; t[1] = (uint32_t)words; t[2] = (uint32_t)rows;
                                        for (u64 d = 0; d < n; d++)
                                            memcpy(t + rows + d * words, (const uint8_t *)(uintptr_t)pull_draws[q + d].pa[0] + p0[12], 4 * words);
                                        ((uint32_t *)((uint8_t *)scratch.contents + pull_draws[q].out_off))[PULL_TABLE_DWORD] = (uint32_t)(t_off - pull_draws[q].out_off);
                                        rj[run_jobs++] = (struct pull_run_job){ (uint32_t)pull_draws[q].out_off, (uint32_t)t_off, (uint32_t)g_off, (uint32_t)n };
                                        pull_draws[q].run = (uint32_t)n;
                                        pull_draws[q].run_off = g_off;
                                        for (u64 d = 1; d < n; d++) pull_draws[q + d].run = PULL_IN_RUN;
                                        atomic_fetch_add(&pull_merge_n[PM_RUNS], 1);
                                        atomic_fetch_add(&pull_merge_n[PM_DRAWS], n);
                                    } else atomic_fetch_add(&pull_merge_n[PM_NO_ROOM], 1);
                                }
                                q += n;
                            }
                        }
                        struct pull_params prm = { (uint32_t)pulled, (uint32_t)PULL_RING_BYTES, (uint32_t)pull_ahead(), (uint32_t)n00_count() };
                        compute_cause = ENC_PASS_PREP;
                        COMPUTE
                        if (compute_dirty) {
                            [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                            compute_dirty = 0;
                        }
                        if (ed) [compute insertDebugSignpost:[NSString stringWithFormat:@"mesh pull prep of ours, %llu draws", (unsigned long long)pulled]];
                        [compute setComputePipelineState:pull_prep_pipeline()];
                        [compute setBuffer:scratch offset:jobs_off atIndex:0];
                        [compute setBuffer:scratch offset:0 atIndex:1];
                        [compute setBuffer:pull_head_buf offset:0 atIndex:2];
                        [compute setBytes:&prm length:sizeof prm atIndex:3];
                        // One thread group: it takes the pass's place in the ring, then each draw's by prefix sums.
                        [compute dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(pull_width, 1, 1)];
                        if (run_jobs) {
                            // The runs' sums read the groups the prep just wrote.
                            [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                            [compute setComputePipelineState:pull_runs_pipeline()];
                            [compute setBuffer:scratch offset:run_jobs_off atIndex:0];
                            [compute setBuffer:scratch offset:0 atIndex:1];
                            [compute dispatchThreadgroups:MTLSizeMake(run_jobs, 1, 1) threadsPerThreadgroup:MTLSizeMake(PULL_RUN_MAX, 1, 1)];
                        }
                        compute_dirty = 3;
                        RESET_COMPUTE_CACHE();
                        prep_jobs += pulled;
                    }
                }
                // The pass's indirect draws, clamped in one batched compute dispatch before it starts (not the
                // merged ones: `merge_runs` reads their arguments; nor the pulled ones, whose prep reads theirs).
                if (clamped_at && scratch) {
                    u64 n_jobs = 0;
                    for (u64 i = at + len, k = indirect_seen; i < prep_to;) {
                        u64 h = w[i], l = (h >> 16) & 0xffff;
                        if (l == 0 || (!batch_here && ((h & 0xffff) == K_END_PASS || (h & 0xffff) == K_PASS))) break;
                        if ((h & 0xffff) == K_INDIRECT && l == 17) {
                            if (w[i + 1] != 2 && w[i + 5] && w[i + 2] && !(merge_role && merge_role[k]) && !(pull_ind && pull_ind[k])) n_jobs++;
                            k++;
                        }
                        i += l;
                    }
                    if (n_jobs > 0) {
                        u64 jobs_off = scratch_used;
                        scratch_used += n_jobs * sizeof(struct clamp_job);
                        struct clamp_job *jobs = (struct clamp_job *)((uint8_t *)scratch.contents + jobs_off);
                        u64 ji = 0;
                        for (u64 i = at + len, k = indirect_seen; i < prep_to && ji < n_jobs;) {
                            u64 h = w[i], l = (h >> 16) & 0xffff;
                            if (l == 0 || (!batch_here && ((h & 0xffff) == K_END_PASS || (h & 0xffff) == K_PASS))) break;
                            if ((h & 0xffff) == K_INDIRECT && l == 17) {
                                const u64 *c = w + i + 1;
                                if (c[0] != 2 && c[4] && c[1] && !(merge_role && merge_role[k]) && !(pull_ind && pull_ind[k])) {
                                    u64 rec_bytes = c[0] >= 4 ? 32 : 20;
                                    u64 out_off = scratch_used;
                                    scratch_used += (c[4] * rec_bytes + 15) & ~15ull;
                                    __unsafe_unretained id<MTLBuffer> inb = OBJ(c[1]);
                                    __unsafe_unretained id<MTLBuffer> cntb = c[5] ? OBJ(c[5]) : nil;
                                    jobs[ji++] = (struct clamp_job){
                                        .in_gpu = inb.gpuAddress + c[2],
                                        .count_gpu = cntb ? (cntb.gpuAddress + c[6]) : 0,
                                        .out_off = (uint32_t)out_off,
                                        .kind = (uint32_t)c[0],
                                        .stride = (uint32_t)c[3],
                                        .records = (uint32_t)c[4],
                                        .counted = c[5] != 0,
                                        .widest = (uint32_t)c[7],
                                        .vertices = (uint32_t)(c[0] >= 4 ? c[8] : c[0] == 0 ? c[9] : 0),
                                        ._pad = 0,
                                    };
                                    clamped_at[k] = out_off;
                                }
                                k++;
                            }
                            i += l;
                        }
                        compute_cause = ENC_PASS_PREP;
                        COMPUTE
                        if (compute_dirty) {
                            [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                            compute_dirty = 0;
                        }
                        dispatch_clamp_batch(compute, scratch, jobs_off, ji);
                        RESET_COMPUTE_CACHE();
                        prep_jobs += ji;
                    }
                    if (merge_jobs) {
                        prep_jobs += merge_jobs;
                        compute_cause = ENC_PASS_PREP;
                        COMPUTE
                        if (compute_dirty) {
                            [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                            compute_dirty = 0;
                        }
                        if (ed) [compute insertDebugSignpost:[NSString stringWithFormat:@"merged runs' sums of ours, %llu runs", (unsigned long long)merge_jobs]];
                        [compute setComputePipelineState:merge_runs_pipeline()];
                        [compute setBuffer:scratch offset:merge_jobs_off atIndex:0];
                        [compute setBuffer:scratch offset:0 atIndex:1];
                        [compute dispatchThreadgroups:MTLSizeMake(merge_jobs, 1, 1) threadsPerThreadgroup:MTLSizeMake(MERGE_MAX_RUN, 1, 1)];
                        compute_dirty = 3;
                        RESET_COMPUTE_CACHE();
                    }
                    // GPU-side indirect RECTANGLE_LIST vertex expansion right after clamping.
                    if (rect_scratch && rect_offs) {
                        u64 n_rects_pass = 0;
                        for (u64 i = at + len; i < a->words;) {
                            u64 h = w[i], l = (h >> 16) & 0xffff;
                            if (l == 0 || (h & 0xffff) == K_END_PASS || (h & 0xffff) == K_PASS) break;
                            if ((h & 0xffff) == K_EXPAND_RECTS_INDIRECT && l >= 9) n_rects_pass++;
                            i += l;
                        }
                        if (n_rects_pass > 0) {
                            prep_jobs += n_rects_pass;
                            id<MTLComputePipelineState> ep = expand_rects_pipeline(0);
                            id<MTLComputePipelineState> rp = expand_rects_pipeline(1);
                            compute_cause = ENC_PASS_PREP;
                            COMPUTE
                            [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                            for (u64 i = at + len, k = indirect_seen; i < a->words;) {
                                u64 h = w[i], l = (h >> 16) & 0xffff;
                                if (l == 0 || (h & 0xffff) == K_END_PASS || (h & 0xffff) == K_PASS) break;
                                if ((h & 0xffff) == K_EXPAND_RECTS_INDIRECT && l >= 9) {
                                    // Find the immediately following K_INDIRECT's clamped slot `k` and rewrite once.
                                    u64 group_start = i, group_end = i;
                                    u64 min_max_rects = ~0ull;
                                    uint32_t group_indexed = 0;
                                    while (group_end < a->words) {
                                        u64 gh = w[group_end], gl = (gh >> 16) & 0xffff;
                                        if (gl == 0 || (gh & 0xffff) != K_EXPAND_RECTS_INDIRECT || gl < 9) break;
                                        if (w[group_end + 5] < min_max_rects) min_max_rects = w[group_end + 5];
                                        if ((w[group_end + 1] >> 33) & 1u) group_indexed = 1;
                                        group_end += gl;
                                    }
                                    u64 args_off = (k < indirect) ? clamped_at[k] : 0;
                                    for (u64 gi = group_start; gi < group_end;) {
                                        u64 gl = (w[gi] >> 16) & 0xffff;
                                        const u64 *ro = w + gi + 1;
                                        u64 stride = ro[3] & 0xffffffffu, src_verts = ro[3] >> 32;
                                        u64 max_rects = ro[4], elen = ro[5];
                                        uint32_t is_idx = (uint32_t)((ro[0] >> 33) & 1u);
                                        uint32_t wide_idx = (uint32_t)((ro[0] >> 32) & 1u);
                                        if (elen > 16) elen = 16;
                                        u64 out_b = (max_rects * 6ull * stride + 15) & ~15ull;
                                        u64 out_off = rect_scratch_used;
                                        rect_scratch_used += out_b;
                                        if (rect_prepped < rect_expands) rect_offs[rect_prepped++] = out_off;
                                        if (ep && args_off && ro[1] && (!is_idx || ro[6]) && max_rects > 0 && stride > 0) {
                                            struct rect_expand_params prm = {0};
                                            prm.stride = (uint32_t)stride;
                                            prm.max_rects = (uint32_t)max_rects;
                                            prm.elems_len = (uint32_t)elen;
                                            prm.indexed = is_idx ? (wide_idx ? 2u : 1u) : 0u;
                                            prm.src_verts = (uint32_t)src_verts;
                                            for (u64 ei = 0; ei < elen; ei++) {
                                                u64 ew = ro[8 + ei];
                                                prm.elem_off[ei] = (uint32_t)(ew & 0xffffffffu);
                                                prm.elem_kind[ei] = (uint32_t)((ew >> 32) & 0xffu);
                                                prm.elem_n[ei] = (uint32_t)((ew >> 40) & 0xffu);
                                            }
                                            [compute setComputePipelineState:ep];
                                            [compute setBuffer:scratch offset:args_off atIndex:0];
                                            [compute setBuffer:OBJ(ro[1]) offset:ro[2] atIndex:1];
                                            [compute setBuffer:rect_scratch offset:out_off atIndex:2];
                                            [compute setBytes:&prm length:sizeof(prm) atIndex:3];
                                            [compute setBuffer:(is_idx ? OBJ(ro[6]) : scratch) offset:(is_idx ? ro[7] : 0) atIndex:4];
                                            [compute dispatchThreadgroups:MTLSizeMake((max_rects + 63) / 64, 1, 1)
                                                    threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                                        }
                                        gi += gl;
                                    }
                                    if (rp && args_off && min_max_rects != ~0ull) {
                                        struct rect_rewrite_params rw = { (uint32_t)min_max_rects, group_indexed };
                                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                                        [compute setComputePipelineState:rp];
                                        [compute setBuffer:scratch offset:args_off atIndex:0];
                                        [compute setBytes:&rw length:sizeof(rw) atIndex:1];
                                        [compute dispatchThreadgroups:MTLSizeMake(1, 1, 1)
                                                threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
                                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                                    }
                                    RESET_COMPUTE_CACHE();
                                    i = group_end;
                                    continue;
                                }
                                if ((h & 0xffff) == K_INDIRECT && l == 17) k++;
                                i += l;
                            }
                        }
                    }
                }
                // VICTORY_METAL_MESH_PULL: the pulled draws' kernels, a dispatch a draw in a concurrent encoder of
                // their own after the prep's (their groups and records are read in fence order). After a prep encoder
                // that waited for `gfence` alone (level 3), this one does too.
                if (pull_n > pull_first) {
                    // VICTORY_METAL_PULL_ONE_ENC: into the prep's encoder; its level 3 wait (`prep_gonly`) stays as it is.
                    const int concurrent = !serial_compute || compute_conc;
                    const int one_enc = pull_one_enc() && AB_ON("one_enc") && compute && compute_opened == ENC_PASS_PREP && concurrent;
                    const int in_title = title_pull_eligible(title_pull_enabled(), compute != nil, concurrent,
                                                             compute_opened, prep_gonly, batched || batch_here);
                    if (one_enc || in_title) {
                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        compute_dirty = 0;
                        RESET_COMPUTE_CACHE();
                        if (one_enc) {
                            if (gt_cur && gt_cur->kind == 0) gt_cur->cause = ENC_MESH_PULL;
                            atomic_fetch_add(&pull_one, 1);
                        }
                    } else {
                        const int was_gonly = prep_gonly;
                        END_COMPUTE
                        if (was_gonly) last_enc = 3;
                        compute_cause = ENC_MESH_PULL;
                        want_conc = 1;
                        COMPUTE
                        want_conc = 0;
                    }
                    atomic_fetch_add(&pull_encs, 1);
                    // (Log only: this pass goes on the run of pulled passes, or begins one.)
                    if (pull_run_broken) pull_run_close();
                    pull_run_broken = 0;
                    pull_run_len++;
                    // What these write may take the place of what an earlier pulled pass's vertex stage reads: the
                    // last pass's (fence 0 always), or with VICTORY_METAL_MESH_PULL_AHEAD the one before the last
                    // (the fence of this pass's parity, which that pass updated; the prep kept this pass's place out
                    // of the last one's). A fence no pass updated since it was last waited for is not waited for.
                    pull_slot = pull_ahead() ? (int)(pull_seq & 1) : 0;
                    pull_seq++;
                    batch_pulls = batch_here;
                    if (pfence_armed[pull_slot]) {
                        [compute waitForFence:pfence[pull_slot]];
                        pfence_armed[pull_slot] = 0;
                        atomic_fetch_add(&pull_waits, 1);
                    }
                    [compute useResource:pull_ring_buf usage:MTLResourceUsageWrite];
                    [compute useResource:scratch usage:MTLResourceUsageRead];
                    // One signpost an encoder (VICTORY_METAL_ERROR_DETAIL), not one a pipeline set.
                    if (ed) [compute insertDebugSignpost:[NSString stringWithFormat:@"mesh pull kernels of ours, %llu draws", (unsigned long long)(pull_n - pull_first)]];
                    ED_POST(compute, "mesh pull kernel (the first)", pull_draws[pull_first].run ? pull_draws[pull_first].pa[11] : pull_draws[pull_first].pa[6]);
                    u64 psets = 0, pads = 0, kernels = 0;
                    #define PULL_PIPE(pd_) ((pd_)->run ? (pd_)->pa[11] : (pd_)->pa[6])
                    // VICTORY_METAL_PAD: the buffer of zeros, once.
                    const int pad_on = pad_n() != 0;
                    if (pad_on && !pad_zero) pad_zero = [device newBufferWithLength:16 options:MTLResourceStorageModeShared];
                    // (A draw's heap of 0, `pa[2]` or `pa[3]`: the list had none set, so its program reads none, and
                    // the buffer the kernel before left there stays: whichever kernel that is, in either order.)
                    #define PULL_KERNEL(q_) do { \
                        const struct pull_draw *pd = &pull_draws[(q_)]; \
                        if (pd->run == PULL_IN_RUN) break; /* its run's kernel writes its vertices */ \
                        const u64 *pa = pd->pa; \
                        const u64 pipe_ = PULL_PIPE(pd); \
                        kernels++; \
                        if (cur_cpipe != pipe_) { [compute setComputePipelineState:OBJ(pipe_)]; cur_cpipe = pipe_; psets++; } \
                        if (pa[2] && cur_ch0 != pa[2]) { [compute setBuffer:OBJ(pa[2]) offset:0 atIndex:0]; cur_ch0 = pa[2]; } \
                        if (pa[3] && cur_ch1 != pa[3]) { [compute setBuffer:OBJ(pa[3]) offset:0 atIndex:1]; cur_ch1 = pa[3]; } \
                        if (!cur_ctlab) { [compute setBuffer:tlab offset:pd->toff atIndex:2]; cur_ctlab = 1; } \
                        else [compute setBufferOffset:pd->toff atIndex:2]; \
                        [compute dispatchThreadgroupsWithIndirectBuffer:scratch indirectBufferOffset:(pd->run ? pd->run_off : pd->out_off + 16) \
                                                 threadsPerThreadgroup:MTLSizeMake(pa[8], pa[9], pa[10])]; \
                        if (pad_on) { \
                            for (u64 e = pad_after(); e && pad_zero; e--, pads++) \
                                [compute dispatchThreadgroupsWithIndirectBuffer:pad_zero indirectBufferOffset:0 \
                                                         threadsPerThreadgroup:MTLSizeMake(pa[8], pa[9], pa[10])]; \
                        } \
                    } while (0)
                    // VICTORY_METAL_MESH_PULL_SORT: the draws by compute pipeline, the pipelines in the order they
                    // first come and a pipeline's draws in theirs (`pull_next` chains them). A dispatch's record,
                    // groups and arguments are its own draw's (`out_off`, `toff`), and its place in the ring is the
                    // prep's, by the draw's place among the jobs: the order of the dispatches changes neither.
                    // Past PG_MAX pipelines in a pass the draws run in their own order.
                    enum { PG_MAX = 256, PG_HASH = 1024 };
                    int grouped = pull_next != NULL, pg_n = 0;
                    u64 pg_pipe[PG_MAX];
                    uint32_t pg_head[PG_MAX], pg_tail[PG_MAX];
                    if (grouped) {
                        int16_t pg_at[PG_HASH];
                        memset(pg_at, 0xff, sizeof pg_at);
                        for (u64 q = pull_first; q < pull_n; q++) {
                            if (pull_draws[q].run == PULL_IN_RUN) continue;
                            const u64 pipe = PULL_PIPE(&pull_draws[q]);
                            uint32_t h = (uint32_t)((pipe * 0x9e3779b97f4a7c15ull) >> 54);
                            int g;
                            while ((g = pg_at[h]) >= 0 && pg_pipe[g] != pipe) h = (h + 1) & (PG_HASH - 1);
                            pull_next[q] = ~0u;
                            if (g < 0) {
                                if (pg_n == PG_MAX) { grouped = 0; break; }
                                g = pg_n++;
                                pg_at[h] = (int16_t)g;
                                pg_pipe[g] = pipe;
                                pg_head[g] = (uint32_t)q;
                            } else pull_next[pg_tail[g]] = (uint32_t)q;
                            pg_tail[g] = (uint32_t)q;
                        }
                    }
                    if (grouped) {
                        for (int g = 0; g < pg_n; g++)
                            for (uint32_t q = pg_head[g]; q != ~0u; q = pull_next[q]) PULL_KERNEL(q);
                    } else {
                        for (u64 q = pull_first; q < pull_n; q++) PULL_KERNEL(q);
                    }
                    #undef PULL_KERNEL
                    atomic_fetch_add(&pull_psets, psets);
                    atomic_fetch_add(&pull_merge_n[PM_KERNELS], kernels);
                    if (pad_on) {
                        atomic_fetch_add(&pad_kernels, kernels);
                        atomic_fetch_add(&pad_done, pads);
                    }
                    if (in_title && gt_cur && gt_cur->kind == 0) {
                        // A mixed encoder stays under its original cause. Its
                        // time cannot be charged to one pipeline or chain.
                        gt_cur->calls += (uint32_t)kernels;
                        gt_cur->pipe = 0;
                        gt_cur->chain = 0;
                    } else if (gt_cur && gt_cur->kind == 0) {
                        // (Its time goes by the first kernel's pipeline in the "gpu by compute pipeline" lines.)
                        gt_cur->pull = (uint32_t)(pull_n - pull_first);
                        gt_cur->calls = (uint32_t)kernels;
                        gt_cur->pipe = PULL_PIPE(&pull_draws[pull_first]);
                        gt_cur->tx = (uint32_t)pull_draws[pull_first].pa[8]; gt_cur->ty = (uint32_t)pull_draws[pull_first].pa[9];
                        gt_cur->tz = (uint32_t)pull_draws[pull_first].pa[10];
                    }
                    #undef PULL_PIPE
                    compute_dirty = 3;
                }
                END_COMPUTE
                if (mp_join && render) {
                    // (Were a compute encoder opened above after all, the pass before is ended and this one
                    // begins as any other.)
                    atomic_fetch_add(&mp_merged, 1);
                    if (batched) atomic_fetch_add(&pb_joined, 1);
                    if (bpx_cont) {
                        atomic_fetch_add(&bpx_one, 1);
                        if (o[48] * o[49] >= 300000) atomic_fetch_add(&bpx_one_big, 1);
                    }
                    break;
                }
                MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
                static const MTLLoadAction loads[3] = {MTLLoadActionLoad, MTLLoadActionClear, MTLLoadActionDontCare};
                static const MTLStoreAction stores[2] = {MTLStoreActionStore, MTLStoreActionDontCare};
                for (int i = 0; i < 8; i++) {
                    const u64 *c = o + 5 * i;
                    if (!c[0]) continue;
                    __unsafe_unretained MTLRenderPassColorAttachmentDescriptor *d = pass.colorAttachments[i];
                    __unsafe_unretained id<MTLTexture> ct = TOBJ(c[0]);
                    d.texture = ct;
                    d.level = c[1] & 0xffff;
                    // A 3D texture's slices are its depth planes.
                    if (ct.textureType == MTLTextureType3D) d.depthPlane = c[1] >> 16 & 0xffff;
                    else d.slice = c[1] >> 16 & 0xffff;
                    d.loadAction = loads[(c[2] & 0xff) % 3];
                    d.storeAction = stores[(c[2] >> 8 & 0xff) % 2];
                    d.clearColor = MTLClearColorMake(as_float(c[3]), as_float(c[3] >> 32), as_float(c[4]), as_float(c[4] >> 32));
                }
                const u64 *dp = o + 40, *st = o + 44;
                if (dp[0]) {
                    __unsafe_unretained MTLRenderPassDepthAttachmentDescriptor *da = pass.depthAttachment;
                    da.texture = TOBJ(dp[0]);
                    da.level = dp[1] & 0xffff;
                    da.slice = dp[1] >> 16 & 0xffff;
                    da.loadAction = loads[(dp[2] & 0xff) % 3];
                    da.storeAction = stores[(dp[2] >> 8 & 0xff) % 2];
                    da.clearDepth = as_float(dp[3]);
                }
                if (st[0]) {
                    __unsafe_unretained MTLRenderPassStencilAttachmentDescriptor *sa = pass.stencilAttachment;
                    sa.texture = TOBJ(st[0]);
                    sa.level = st[1] & 0xffff;
                    sa.slice = st[1] >> 16 & 0xffff;
                    sa.loadAction = loads[(st[2] & 0xff) % 3];
                    sa.storeAction = stores[(st[2] >> 8 & 0xff) % 2];
                    sa.clearStencil = (uint32_t)st[3];
                }
                // A pass with no attachment (rasterizing for its side effects)
                // needs its size and sample count given.
                pass.renderTargetWidth = o[48];
                pass.renderTargetHeight = o[49];
                pass.defaultRasterSampleCount = o[50] ? o[50] : 1;
                // VICTORY_METAL_TILE16: a small pass's tiles.
                if (tile16_max() && o[48] * o[49] <= tile16_max() && ab_for("tile16")) {
                    pass.tileWidth = 16;
                    pass.tileHeight = 16;
                    atomic_fetch_add(&tile16_passes, 1);
                }
                if (o[51] > 1) pass.renderTargetArrayLength = o[51];
                if (mesh_count_on()) { // what it loads and stores (`pa_say`)
                    for (int i = 0; i < 8; i++)
                        if (o[5 * i]) pa_note(pass.colorAttachments[i].texture, pass.colorAttachments[i].loadAction, pass.colorAttachments[i].storeAction, o[48], o[49], o[51], 0, 0);
                    if (dp[0]) pa_note(pass.depthAttachment.texture, pass.depthAttachment.loadAction, pass.depthAttachment.storeAction, o[48], o[49], o[51], 1, 0);
                    if (st[0]) pa_note(pass.stencilAttachment.texture, pass.stencilAttachment.loadAction, pass.stencilAttachment.storeAction, o[48], o[49], o[51], 1, 1);
                }
                if (gt_sb && gt_n < GT_MAX) {
                    pass.sampleBufferAttachments[0].sampleBuffer = gt_sb;
                    pass.sampleBufferAttachments[0].startOfVertexSampleIndex = GT_AT(gt_n);
                    pass.sampleBufferAttachments[0].endOfFragmentSampleIndex = GT_AT(gt_n) + 1;
                    if (gt_q == 4) {
                        pass.sampleBufferAttachments[0].endOfVertexSampleIndex = GT_AT(gt_n) + 2;
                        pass.sampleBufferAttachments[0].startOfFragmentSampleIndex = GT_AT(gt_n) + 3;
                    }
                    gt_cur = &gt_rec[gt_n++]; memset(gt_cur, 0, sizeof *gt_cur);
                    gt_cur->kind = 1; gt_cur->w = (uint32_t)o[48]; gt_cur->h = (uint32_t)o[49];
                    gt_cur->prep = (uint32_t)(prep_jobs < 0xffffffffull ? prep_jobs : 0xffffffffull);
                    gt_cur->cont = bpx_cont ? (prep_jobs ? 2 : 1) : 0;
                    // Attachments loaded (load code 0, Load) and stored (store code 0, Store): 8 colours, depth, stencil.
                    for (int q = 0; q < 10; q++) {
                        const u64 *at = q < 8 ? o + 5 * q : q == 8 ? o + 40 : o + 44;
                        if (!at[0]) continue;
                        if ((at[2] & 0xff) % 3 == 0) gt_cur->loads++;
                        if ((at[2] >> 8 & 0xff) % 2 == 0) gt_cur->stores++;
                    }
                } else {
                    gt_cur = NULL;
                    if (gt_sb) gt_untimed++;
                }
                if (bpx_cont) {
                    atomic_fetch_add(&bpx_one, 1);
                    if (prep_jobs) atomic_fetch_add(&bpx_one_prep, 1);
                    if (o[48] * o[49] >= 300000) atomic_fetch_add(&bpx_one_big, 1);
                }
                render = [commands renderCommandEncoderWithDescriptor:pass];
                if (!render) { ok = 0; break; }
                if (ed) render.label = [NSString stringWithFormat:@"render %u (%llux%llu)", ed_n++, (unsigned long long)o[48], (unsigned long long)o[49]];
                if (shot_dir()) shot_note_pass(pass);
                RESET_RENDER_CACHE();
                pull_vb = 0; pull_pass = 0;
                half_vp[0] = (float)o[48] * 0.5f; half_vp[1] = (float)o[49] * 0.5f;
                mp_vp = 0; mp_sc = 0;
                if (after_gonly) {
                    // Level 3: the geometry after this pass's prep (which waited for the compute and blit work
                    // before the pass before), the fragment stage after the pass before.
                    [render waitForFence:gfence beforeStages:MTLRenderStageVertex | MTLRenderStageObject | MTLRenderStageMesh];
                    [render waitForFence:fence beforeStages:MTLRenderStageFragment];
                    atomic_fetch_add(&rr_frag_waits, 1);
                } else if (rr_frag_wait && last_enc == 3 && (rr_frag_wait >= 2 || !bar_since_render)) {
                    // Level 3: the geometry still after the compute and blit work before the pass before (done
                    // already, mostly), which levels 1 and 2 leave unordered.
                    if (g3) [render waitForFence:gfence beforeStages:MTLRenderStageVertex | MTLRenderStageObject | MTLRenderStageMesh];
                    [render waitForFence:fence beforeStages:MTLRenderStageFragment];
                    atomic_fetch_add(&rr_frag_waits, 1);
                } else [render waitForFence:fence beforeStages:ALL_RENDER];
                // VICTORY_METAL_PULL_BATCH: after the vertex stage of the run's pulled pass before, so that this one's update
                // of the fence comes after both.
                if (batched && batch_pulls && pfence_armed[pull_slot])
                    [render waitForFence:pfence[pull_slot] beforeStages:MTLRenderStageVertex];
                after_gonly = 0;
                bar_since_render = 0;
                pass_w = o[48];
                pass_h = o[49];
                break;
            }
            case K_END_PASS:
                if (have_cur) { memcpy(prev_begin, cur_begin, sizeof prev_begin); adj = 1; }
                bpx_open = 0;
                if (mp_level && render && have_cur
                    && mp_continues(w, a->words, at + len, cur_begin, mp_vp, mp_sc, mp_level, pull_batch_level() == 2 ? batch_end : 0)) {
                    mp_next = 1; // the next K_PASS goes on in this encoder
                    rect_expanded_next = 0;
                    break;
                }
                END_RENDER
                break;
            case K_RENDER_PIPELINE:
                if (len != 3 || !render) { ok = 0; break; }
                if (gt_cur && gt_cur->kind == 1 && !gt_cur->pipe) gt_cur->pipe = o[0];
                if (gt_cur && gt_cur->kind == 1 && gt_cur->lastp != o[0]) { gt_cur->pchg++; gt_cur->lastp = o[0]; }
                if (cur_rpipe != o[0]) { [render setRenderPipelineState:OBJ(o[0])]; cur_rpipe = o[0]; ED_POST(render, "draws", o[0]); }
                if (cur_rdstate != o[1]) { [render setDepthStencilState:o[1] ? OBJ(o[1]) : default_depth]; cur_rdstate = o[1]; }
                break;
            case K_RASTER:
                if (len != 8 || !render) { ok = 0; break; }
                if (!cur_has_raster || memcmp(cur_raster, o, sizeof(cur_raster)) != 0) {
                    memcpy(cur_raster, o, sizeof(cur_raster));
                    cur_has_raster = 1;
                    [render setCullMode:(MTLCullMode)o[0]];
                    [render setFrontFacingWinding:(MTLWinding)o[1]];
                    [render setTriangleFillMode:(MTLTriangleFillMode)o[2]];
                    [render setDepthBias:as_float(o[3]) slopeScale:as_float(o[4]) clamp:as_float(o[5])];
                    [render setDepthClipMode:(MTLDepthClipMode)o[6]];
                }
                break;
            case K_VIEWPORTS: {
                if (len < 2 || !render || len != 2 + 3 * o[0] || o[0] > 16) { ok = 0; break; }
                MTLViewport v[16];
                for (u64 i = 0; i < o[0]; i++) {
                    const u64 *x = o + 1 + 3 * i;
                    v[i] = (MTLViewport){as_float(x[0]), as_float(x[0] >> 32), as_float(x[1]), as_float(x[1] >> 32),
                                         as_float(x[2]), as_float(x[2] >> 32)};
                }
                [render setViewports:v count:o[0]];
                if (o[0]) { half_vp[0] = (float)v[0].width * 0.5f; half_vp[1] = (float)v[0].height * 0.5f; }
                mp_vp = 1;
                break;
            }
            case K_SCISSORS: {
                if (len < 2 || !render || len != 2 + 2 * o[0] || o[0] > 16) { ok = 0; break; }
                MTLScissorRect r[16];
                for (u64 i = 0; i < o[0]; i++) {
                    const u64 *x = o + 1 + 2 * i;
                    NSUInteger sx = (NSUInteger)(x[0] & 0xffffffff), sy = (NSUInteger)(x[0] >> 32);
                    NSUInteger sw = (NSUInteger)(x[1] & 0xffffffff), sh = (NSUInteger)(x[1] >> 32);
                    if (pass_w && sx > pass_w) sx = pass_w;
                    if (pass_h && sy > pass_h) sy = pass_h;
                    if (pass_w && sx + sw > pass_w) sw = pass_w - sx;
                    if (pass_h && sy + sh > pass_h) sh = pass_h - sy;
                    r[i] = (MTLScissorRect){sx, sy, sw, sh};
                }
                [render setScissorRects:r count:o[0]];
                mp_sc = 1;
                break;
            }
            case K_BLEND_COLOR:
                if (len != 3 || !render) { ok = 0; break; }
                if (!cur_has_blend || cur_blend[0] != o[0] || cur_blend[1] != o[1]) {
                    cur_blend[0] = o[0]; cur_blend[1] = o[1]; cur_has_blend = 1;
                    [render setBlendColorRed:as_float(o[0]) green:as_float(o[0] >> 32) blue:as_float(o[1]) alpha:as_float(o[1] >> 32)];
                }
                break;
            case K_STENCIL_REF:
                if (len != 3 || !render) { ok = 0; break; }
                if (!cur_has_sref || cur_sref[0] != o[0] || cur_sref[1] != o[1]) {
                    cur_sref[0] = o[0]; cur_sref[1] = o[1]; cur_has_sref = 1;
                    [render setStencilFrontReferenceValue:(uint32_t)o[0] backReferenceValue:(uint32_t)o[1]];
                }
                break;
            case K_MARGS:
                if (len != 10) ok = 0;
                break;
            case K_PARGS:
                if (len != 16) ok = 0;
                pargs_pending = 1;
                break;
            case K_ARGS: {
                if (len != 6 || !render) { ok = 0; break; }
                if (o[0] < 4) last_args[o[0]] = o;
                const void *bytes = (const void *)(uintptr_t)o[1];
                int use_tlab = (tlab_ptr && o[2] && tlab_used + o[2] <= tlab_cap);
                u64 toff = 0;
                if (use_tlab) {
                    toff = tlab_used;
                    memcpy(tlab_ptr + toff, bytes, o[2]);
                    tlab_used += (o[2] + 15) & ~15ull;
                }
                switch (o[0]) {
                case 0:
                    pull_vb = 0; // (the pulled draws' ring address was at buffer 2)
                    if (o[3] && cur_rh[0][0] != o[3]) { [render setVertexBuffer:OBJ(o[3]) offset:0 atIndex:0]; cur_rh[0][0] = o[3]; }
                    if (o[4] && cur_rh[0][1] != o[4]) { [render setVertexBuffer:OBJ(o[4]) offset:0 atIndex:1]; cur_rh[0][1] = o[4]; }
                    if (use_tlab) {
                        if (!cur_rtlab[0]) { [render setVertexBuffer:tlab offset:toff atIndex:2]; cur_rtlab[0] = 1; }
                        else [render setVertexBufferOffset:toff atIndex:2];
                    } else { [render setVertexBytes:bytes length:o[2] atIndex:2]; cur_rtlab[0] = 0; }
                    break;
                case 1:
                    if (o[3] && cur_rh[1][0] != o[3]) { [render setFragmentBuffer:OBJ(o[3]) offset:0 atIndex:0]; cur_rh[1][0] = o[3]; }
                    if (o[4] && cur_rh[1][1] != o[4]) { [render setFragmentBuffer:OBJ(o[4]) offset:0 atIndex:1]; cur_rh[1][1] = o[4]; }
                    if (use_tlab) {
                        if (!cur_rtlab[1]) { [render setFragmentBuffer:tlab offset:toff atIndex:2]; cur_rtlab[1] = 1; }
                        else [render setFragmentBufferOffset:toff atIndex:2];
                    } else { [render setFragmentBytes:bytes length:o[2] atIndex:2]; cur_rtlab[1] = 0; }
                    break;
                case 2:
                    if (o[3] && cur_rh[2][0] != o[3]) { [render setMeshBuffer:OBJ(o[3]) offset:0 atIndex:0]; cur_rh[2][0] = o[3]; }
                    if (o[4] && cur_rh[2][1] != o[4]) { [render setMeshBuffer:OBJ(o[4]) offset:0 atIndex:1]; cur_rh[2][1] = o[4]; }
                    if (use_tlab) {
                        if (!cur_rtlab[2]) { [render setMeshBuffer:tlab offset:toff atIndex:2]; cur_rtlab[2] = 1; }
                        else [render setMeshBufferOffset:toff atIndex:2];
                    } else { [render setMeshBytes:bytes length:o[2] atIndex:2]; cur_rtlab[2] = 0; }
                    break;
                case 3:
                    if (o[3] && cur_rh[3][0] != o[3]) { [render setObjectBuffer:OBJ(o[3]) offset:0 atIndex:0]; cur_rh[3][0] = o[3]; }
                    if (o[4] && cur_rh[3][1] != o[4]) { [render setObjectBuffer:OBJ(o[4]) offset:0 atIndex:1]; cur_rh[3][1] = o[4]; }
                    if (use_tlab) {
                        if (!cur_rtlab[3]) { [render setObjectBuffer:tlab offset:toff atIndex:2]; cur_rtlab[3] = 1; }
                        else [render setObjectBufferOffset:toff atIndex:2];
                    } else { [render setObjectBytes:bytes length:o[2] atIndex:2]; cur_rtlab[3] = 0; }
                    break;
                default:
                    ok = 0;
                }
                break;
            }
            case K_DRAW:
                if (len != 6 || !render) { ok = 0; break; }
                render_dirty = 1;
                [render drawPrimitives:(MTLPrimitiveType)o[0] vertexStart:o[1] vertexCount:o[2] instanceCount:o[3] baseInstance:o[4]];
                break;
            case K_DRAW_INDEXED:
                if (len != 9 || !render) { ok = 0; break; }
                render_dirty = 1;
                [render drawIndexedPrimitives:(MTLPrimitiveType)o[0] indexCount:o[1]
                                    indexType:o[2] ? MTLIndexTypeUInt32 : MTLIndexTypeUInt16
                                  indexBuffer:OBJ(o[3]) indexBufferOffset:o[4]
                                instanceCount:o[5] baseVertex:(NSInteger)o[6] baseInstance:o[7]];
                break;
            case K_UPLOAD:
                atomic_fetch_add(&cmd_upload, 1);
                if (len != 14) { ok = 0; break; }
                BLIT
                [blit copyFromBuffer:OBJ(o[0]) sourceOffset:o[1] sourceBytesPerRow:o[2] sourceBytesPerImage:o[3]
                          sourceSize:MTLSizeMake(o[10], o[11], o[12]) toTexture:TOBJ(o[4]) destinationSlice:o[6]
                    destinationLevel:o[5] destinationOrigin:MTLOriginMake(o[7], o[8], o[9])];
                break;
            case K_COPY_TEXTURE:
                atomic_fetch_add(&cmd_copytex, 1);
                if (len != 16) { ok = 0; break; }
                BLIT
                [blit copyFromTexture:TOBJ(o[0]) sourceSlice:o[1] sourceLevel:o[2] sourceOrigin:MTLOriginMake(o[3], o[4], o[5])
                           sourceSize:MTLSizeMake(o[6], o[7], o[8]) toTexture:TOBJ(o[9]) destinationSlice:o[10]
                     destinationLevel:o[11] destinationOrigin:MTLOriginMake(o[12], o[13], o[14])];
                break;
            case K_DOWNLOAD:
                atomic_fetch_add(&cmd_download, 1);
                if (len != 14) { ok = 0; break; }
                BLIT
                [blit copyFromTexture:TOBJ(o[0]) sourceSlice:o[2] sourceLevel:o[1] sourceOrigin:MTLOriginMake(o[3], o[4], o[5])
                           sourceSize:MTLSizeMake(o[6], o[7], o[8]) toBuffer:OBJ(o[9]) destinationOffset:o[10]
               destinationBytesPerRow:o[11] destinationBytesPerImage:o[12]];
                break;
            case K_VERTEX_BUFFERS: {
                if (len < 2 || !render || len != 2 + 4 * o[0]) { ok = 0; break; }
                for (u64 i = 0; i < o[0]; i++) {
                    const u64 *b = o + 1 + 4 * i;
                    [render setVertexBuffer:OBJ(b[1]) offset:b[2] attributeStride:b[3] atIndex:6 + b[0]];
                }
                break;
            }
            case K_DRAW_GEOMETRY: {
                if (len != 11 || !render) { ok = 0; break; }
                uint32_t count = (uint32_t)o[2], instances = (uint32_t)o[3];
                uint32_t vertices = (uint32_t)o[7], prims = (uint32_t)o[8];
                if (!count || !instances || !vertices || !prims) break;
                // {count, instances, first, base instance} drawn, {count,
                // instances, first index, base vertex, base instance} indexed.
                uint32_t args[5] = {count, instances, (uint32_t)o[4], (uint32_t)(o[0] ? o[5] : o[6]), (uint32_t)(o[0] ? o[6] : 0)};
                struct draw_info info = {
                    .index_type = (uint16_t)o[0], .topology = 3,
                    .primitives_per_mesh_group = (uint16_t)prims, .object_group_vertices = (uint16_t)vertices,
                    .mesh_group_primitives = (uint16_t)prims, .geometry_instances = (uint16_t)(o[9] ? o[9] : 1),
                    .index_buffer = o[1],
                };
                [render setObjectBytes:args length:sizeof(args) atIndex:4];
                [render setObjectBytes:&info length:sizeof(info) atIndex:5];
                [render setMeshBytes:&info length:sizeof(info) atIndex:5];
                render_dirty = 1;
                [render drawMeshThreadgroups:MTLSizeMake((count + vertices - 1) / vertices, instances, 1)
                 threadsPerObjectThreadgroup:MTLSizeMake(vertices, 1, 1)
                   threadsPerMeshThreadgroup:MTLSizeMake(prims, 1, 1)];
                if (mq_on) mq_note(MQ_DIRECT, (u64)((count + vertices - 1) / vertices) * instances, prims);
                break;
            }
            case K_DRAW_MESH: {
                if (len != 7 || !render) { ok = 0; break; }
                const u64 dk = dmesh_seen++;
                {
                    // VICTORY_METAL_MESH_PULL: as for an indirect draw (K_INDIRECT).
                    const int was_pulled = pargs_pending;
                    pargs_pending = 0;
                    if (pull_dir && dk < dmesh && pull_dir[dk] > 0) {
                        PULL_DRAW(&pull_draws[pull_dir[dk] - 1]);
                        break;
                    }
                    if (pull_dir && dk < dmesh && pull_dir[dk] < 0) break; // no group: nothing to draw
                    if (was_pulled) { atomic_fetch_add(&pull_unplaced, 1); break; }
                }
                if (dm_role && dk < dmesh && dm_role[dk] < 0) break; // drawn by its run's merged draw
                if (dm_role && dk < dmesh && dm_role[dk] > 0) {
                    struct merge_run *mr = &merge_runs[dm_role[dk] - 1];
                    u64 table = scratch.gpuAddress + mr->table_off;
                    for (int st = 1; st <= 2; st++) {
                        const u64 *m = mr->margs[st];
                        if (m) merge_bind(render, st, tlab, tlab_ptr, &tlab_used, tlab_cap, cur_rtlab, cur_rh,
                                          (const void *)(uintptr_t)m[1], m[2], m[3], m[4], m[7], table);
                    }
                    [render useResource:scratch usage:MTLResourceUsageRead stages:MTLRenderStageMesh | MTLRenderStageFragment];
                    [render setRenderPipelineState:OBJ(mr->pipeline)];
                    if (mr->groups)
                        [render drawMeshThreadgroups:MTLSizeMake(mr->groups, 1, 1)
                         threadsPerObjectThreadgroup:MTLSizeMake(1, 1, 1)
                           threadsPerMeshThreadgroup:MTLSizeMake(o[3], o[4], o[5])];
                    if (mq_on) mq_note(MQ_MERGED, mr->groups, o[3] * o[4] * o[5]);
                    // Back to the title's pipeline and the last draw's arguments, for what follows.
                    if (cur_rpipe) [render setRenderPipelineState:OBJ(cur_rpipe)];
                    for (int st = 1; st <= 2; st++) {
                        const u64 *la = last_args[st];
                        if (la) merge_bind(render, st, tlab, tlab_ptr, &tlab_used, tlab_cap, cur_rtlab, cur_rh,
                                           (const void *)(uintptr_t)la[1], la[2], la[3], la[4], ~0ull, 0);
                    }
                    render_dirty = 1;
                    break;
                }
                render_dirty = 1;
                [render drawMeshThreadgroups:MTLSizeMake(o[0], o[1], o[2])
                 threadsPerObjectThreadgroup:MTLSizeMake(1, 1, 1)
                   threadsPerMeshThreadgroup:MTLSizeMake(o[3], o[4], o[5])];
                if (mq_on) mq_note(MQ_DIRECT, o[0] * o[1] * o[2], o[3] * o[4] * o[5]);
                break;
            }
            case K_SYNC_DEPTH: {
                if (len != 6) { ok = 0; break; }
                u64 mode = o[0], w = o[3], h = o[4];
                if (!o[1] || !o[2] || !w || !h) break;
                if (mode < 6) {
                    atomic_fetch_add(&sync_depth_n[mode], 1);
                    atomic_fetch_add(&sync_depth_bytes, w * h * (mode <= 1 ? 2 : mode <= 3 ? 4 : 1));
                }
                if (mode == 1 || mode == 3 || mode == 5) {
                    // Depth/stencil -> color uint twin: compute read of depth/stencil is valid on Metal.
                    u64 pidx = mode == 1 ? 1 : (mode == 3 ? 2 : 3);
                    __unsafe_unretained id<MTLComputePipelineState> sp = sync_depth_pipeline(pidx);
                    if (!sp) break;
                    compute_cause = ENC_DEPTH_SYNC;
                    COMPUTE
                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                    [compute setComputePipelineState:sp];
                    cur_cpipe = 0;
                    [compute setTexture:TOBJ(o[1]) atIndex:0];
                    [compute setTexture:TOBJ(o[2]) atIndex:1];
                    [compute dispatchThreadgroups:MTLSizeMake((w + 7) / 8, (h + 7) / 8, 1)
                            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                } else if (mode == 0 || mode == 2 || mode == 4) {
                    // Color uint twin -> depth/stencil: use blit via scratch buffer (Apple Silicon forbids
                    // compute shader writes directly to depth/stencil pixel formats).
                    __unsafe_unretained id<MTLTexture> sv = TOBJ(o[1]);
                    __unsafe_unretained id<MTLTexture> dv = TOBJ(o[2]);
                    __unsafe_unretained id<MTLTexture> st = sv.parentTexture ?: sv;
                    NSUInteger sl = sv.parentTexture ? sv.parentRelativeLevel : 0;
                    NSUInteger ss = sv.parentTexture ? sv.parentRelativeSlice : 0;
                    __unsafe_unretained id<MTLTexture> dt = dv.parentTexture ?: dv;
                    NSUInteger dl = dv.parentTexture ? dv.parentRelativeLevel : 0;
                    NSUInteger ds = dv.parentTexture ? dv.parentRelativeSlice : 0;
                    MTLPixelFormat dfmt = dt.pixelFormat;
                    MTLBlitOption bopt = MTLBlitOptionNone;
                    if (dfmt == MTLPixelFormatDepth32Float_Stencil8) {
                        bopt = (mode == 4) ? MTLBlitOptionStencilFromDepthStencil : MTLBlitOptionDepthFromDepthStencil;
                    }
                    if (mode == 0 && dfmt != MTLPixelFormatDepth16Unorm) {
                        // Upgraded D16 -> Depth32Float / Depth32Float_Stencil8: expand u16 to float32 in scratch.
                        __unsafe_unretained id<MTLComputePipelineState> sp = sync_depth_pipeline(0);
                        u64 bpr = ((w * 4) + 255ull) & ~255ull;
                        u64 bytes = bpr * h;
                        id<MTLBuffer> scratch = sp ? sync_depth_scratch_buf(bytes) : nil;
                        if (!scratch) break;
                        uint32_t stride = (uint32_t)(bpr / 4);
                        compute_cause = ENC_DEPTH_SYNC;
                        COMPUTE
                        if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        [compute setComputePipelineState:sp];
                        RESET_COMPUTE_CACHE();
                        [compute setTexture:sv atIndex:0];
                        [compute setBuffer:scratch offset:0 atIndex:0];
                        [compute setBytes:&stride length:sizeof(stride) atIndex:1];
                        [compute dispatchThreadgroups:MTLSizeMake((w + 7) / 8, (h + 7) / 8, 1)
                                threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                        BLIT
                        [blit copyFromBuffer:scratch sourceOffset:0 sourceBytesPerRow:bpr sourceBytesPerImage:bytes
                                  sourceSize:MTLSizeMake(w, h, 1)
                                   toTexture:dt destinationSlice:ds destinationLevel:dl
                           destinationOrigin:MTLOriginMake(0, 0, 0) options:bopt];
                    } else {
                        u64 bpp = (mode == 0) ? 2 : (mode == 2 ? 4 : 1);
                        u64 bpr = ((w * bpp) + 255ull) & ~255ull;
                        u64 bytes = bpr * h;
                        id<MTLBuffer> scratch = sync_depth_scratch_buf(bytes);
                        if (!scratch) break;
                        BLIT
                        [blit copyFromTexture:st sourceSlice:ss sourceLevel:sl
                                 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(w, h, 1)
                                     toBuffer:scratch destinationOffset:0
                         destinationBytesPerRow:bpr destinationBytesPerImage:bytes];
                        [blit copyFromBuffer:scratch sourceOffset:0 sourceBytesPerRow:bpr sourceBytesPerImage:bytes
                                  sourceSize:MTLSizeMake(w, h, 1)
                                   toTexture:dt destinationSlice:ds destinationLevel:dl
                           destinationOrigin:MTLOriginMake(0, 0, 0) options:bopt];
                    }
                }
                break;
            }
            case K_AMBIENT: {
                if (len != 10) { ok = 0; break; }
                contact_start();
                __unsafe_unretained id<MTLComputePipelineState> ap = ambient_pipeline(o[0]);
                if (!ap || !ambient_cells || !ambient_points || !o[4] || !o[5] || !o[6]) break;
                static const MTLSize tgs[7] = {
                    {8, 4, 1}, {1, 1, 1}, {8, 4, 1}, {8, 2, 1}, {8, 8, 1}, {8, 8, 2}, {8, 8, 1}
                };
                // VICTORY_METAL_AMBIENT_OPT (`ambient_opt`; as before without it). depth: a gather of the whole
                // 160 x 90 (20 x 45 groups of 8x2) keeps its depth, and the shading pass right after it in the stream,
                // with the same depth view and constants, reads it there (`ambient_gathered`).
                // VICTORY_METAL_LIGHT_EVERY: decided at the placing, which the gathering follows.
                if (light_every() && (o[0] == 2 || o[0] == 3)) {
                    if (o[0] == 2) {
                        const uint32_t *c = (const uint32_t *)(uintptr_t)o[7];
                        const uint32_t of[4] = {o[8] >= 36 ? c[3] : 0, o[8] >= 36 ? c[4] : 0, o[8] >= 36 ? c[7] : 0, o[8] >= 36 ? c[8] : 0};
                        light_last.now = AB_ON("light2") && light_last.depth && light_last.in + 1 == atomic_load(&present_no) &&
                            memcmp(of, light_last.of, sizeof of) == 0;
                        memcpy(light_last.of, of, sizeof of);
                    } else atomic_fetch_add(&light_n[light_last.now], 1);
                    if (light_last.now) { ambient_gathered = NULL; break; }
                    if (o[0] == 3) light_last.in = atomic_load(&present_no);
                }
                MTLSize ag = MTLSizeMake(o[4], o[5], o[6]), at_ = tgs[o[0]];
                const int store_depth = ambient_depth && o[0] == 3 && o[2] && o[4] == 20 && o[5] == 45 && o[6] == 1;
                const int late = o[0] == 4 && light_last.now; // shaded with the points of the frame before
                const int use_depth = late ? ambient_depth && light_last.depth && o[2] : ambient_depth && o[0] == 4 && ambient_gathered && o == ambient_gathered + 10 &&
                    o[2] == ambient_gathered[2] && o[8] && o[8] == ambient_gathered[8] &&
                    !memcmp((const void *)(uintptr_t)o[7], (const void *)(uintptr_t)ambient_gathered[7], o[8]);
                if (o[0] == 3) light_last.depth = store_depth;
                if (o[0] == 4) light_last.now = 0;
                ambient_gathered = store_depth ? o : NULL;
                // Use the gather from this command stream only. A held
                // estimate, an old depth grid or geometry-only fence is unsafe.
                id<MTLBuffer> light_points = ambient_points;
                struct contact_view eye;
                if (use_depth && !late && !prep_gonly && !light_every() &&
                    atomic_load(&contact_state) == 2 &&
                    contact_camera((const void *)(uintptr_t)o[7], o[8], &eye)) {
                    END_COMPUTE
                    END_BLIT
                    END_RENDER
                    if (contact_run(commands, fence, g3 ? gfence : nil, ambient_depth, ambient_points, eye))
                        light_points = contact_lit;
                }
                if (store_depth) ap = ambient_cached_gather;
                if (use_depth) ap = ambient_cached_raise;
                if (o[0] == 0) {
                    ambient_keep_grid(&ag, &at_);
                } else if (o[0] == 3 && (ambient_opt() & AO_G84)) {
                    // The stream counts 8x2 groups: the same threads in 8x4 ones (the kernel checks its bounds).
                    ag.height = (ag.height * 2 + 3) / 4;
                    at_ = MTLSizeMake(8, 4, 1);
                } else if (o[0] == 4 && ambient_large_groups) {
                    // The stream counts 8x8 groups: 4x4 of them a group.
                    ag.width = (ag.width + 3) / 4;
                    ag.height = (ag.height + 3) / 4;
                    at_ = MTLSizeMake(32, 32, 1);
                }
                compute_cause = ENC_CLEAR_UAV;
                COMPUTE
                if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                [compute setComputePipelineState:ap];
                RESET_COMPUTE_CACHE();
                [compute setBuffer:ambient_cells offset:0 atIndex:0];
                [compute setBuffer:light_points offset:0 atIndex:1];
                [compute setBytes:(const void *)(uintptr_t)o[7] length:o[8] atIndex:2];
                if (o[1]) [compute setTexture:TOBJ(o[1]) atIndex:0];
                if (o[2]) [compute setTexture:TOBJ(o[2]) atIndex:1];
                if (o[3]) [compute setTexture:TOBJ(o[3]) atIndex:2];
                if (store_depth || use_depth) [compute setBuffer:ambient_depth offset:0 atIndex:3];
                [compute dispatchThreadgroups:ag threadsPerThreadgroup:at_];
                [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                compute_dirty = 0;
                break;
            }
            case K_UPSCALE: {
                // Multiple upscales can precede a single present. The last
                // must supply its own inputs even if an earlier one succeeded.
                const int pending_cut = fg_pin.reset;
                fg_pin.valid = 0;
                fg_pin.reset = 1; // cleared by fg_capture_note after a successful copy
                if (len != 8) { ok = 0; break; }
                const uint32_t *uc = (const uint32_t *)(uintptr_t)o[5];
                if (!uc || o[6] < 64 || !o[0] || !o[1] || !o[2] || !o[4]) break;
                id<MTLTexture> ucolor = TOBJ(o[0]), udepth = TOBJ(o[1]), umotion = TOBJ(o[2]), uout = TOBJ(o[4]);
                id<MTLTexture> uexposure = o[3] ? TOBJ(o[3]) : nil;
                id<MTLTexture> uscratch = nil;
                id<MTLFXTemporalScaler> us = upscale_scaler(ucolor, udepth, umotion, uout, uc, &uscratch);
                // Without an upscaler (being made, or refused): the plain enlargement of the title's picture.
                id<MTLComputePipelineState> up = upscale_pipeline(uout.pixelFormat, us == nil);
                // A refused sharpening pipeline must not discard the
                // scaler's image. The plain pass can copy and pack it 1:1.
                if (!up && us) up = upscale_pipeline(uout.pixelFormat, 1);
                if (!up) break;
                union { uint32_t u; float f; } uf[11];
                for (int i = 0; i < 11; i++) uf[i].u = uc[i];
                id<MTLTexture> utitle = ucolor;
                const BOOL utidy = us && upscale_tidy_on() && upscale_tidy_fits(ucolor, udepth, umotion, uc) && upscale_tidy_ready();
                BOOL ucopied = NO; // the frame generator's copies are made by upscale_tidy
                id<MTLComputePipelineState> uclean = us && !utidy && upscale_clean_on() && ucolor.pixelFormat == MTLPixelFormatRGBA16Float
                    ? upscale_clean_pipeline() : nil;
                if (uclean || utidy) {
                    const MTLTextureUsage uneed = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite | us.colorTextureUsage;
                    if (!up_clean || up_clean.width != ucolor.width || up_clean.height != ucolor.height || (up_clean.usage & uneed) != uneed) {
                        MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                                                                      width:ucolor.width height:ucolor.height mipmapped:NO];
                        td.usage = uneed;
                        td.storageMode = MTLStorageModePrivate;
                        id<MTLTexture> t = [device newTextureWithDescriptor:td];
                        retire(up_clean);
                        up_clean = t;
                    }
                    if (up_clean) {
                        want_conc = 0;
                        compute_cause = ENC_CLEAR_UAV;
                        COMPUTE
                        if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        RESET_COMPUTE_CACHE();
                        if (utidy) {
                            MTLBlitOption unused;
                            ucopied = fg_mvfg() && o[6] >= 80 && fg_capture_fit(udepth, umotion, uc, &unused);
                            upscale_tidy(compute, ucolor, udepth, umotion, up_clean, uc, up_number + 1, ucopied);
                        } else {
                            [compute setComputePipelineState:uclean];
                            [compute setTexture:ucolor atIndex:0];
                            [compute setTexture:up_clean atIndex:1];
                            [compute dispatchThreadgroups:MTLSizeMake((ucolor.width + 7) / 8, (ucolor.height + 7) / 8, 1)
                                    threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                        }
                        compute_dirty = 3;
                        ucolor = up_clean;
                    }
                }
                // Consecutive depth planes must have the same convention.
                const u64 history_context = (u64)uc[11] | ((u64)(uc[8] & 2) << 32);
                const int history_cut = upscale_discontinuity(&up_previous, now_ns(), atomic_load(&present_no),
                                                              history_context, (__bridge void *)us, (uc[8] & 8) != 0);
                if (us) {
                    // MetalFX encodes into the command buffer with encoders of its own: ours end first, and it waits
                    // for and updates the fence they share.
                    END_COMPUTE END_BLIT END_RENDER
                    us.colorTexture = ucolor;
                    us.depthTexture = udepth;
                    us.motionTexture = umotion;
                    us.outputTexture = uscratch;
                    us.exposureTexture = (uc[8] & 4) ? nil : uexposure;
                    if (up_content) { us.inputContentWidth = uc[0]; us.inputContentHeight = uc[1]; }
                    us.jitterOffsetX = uf[4].f;
                    us.jitterOffsetY = uf[5].f;
                    us.motionVectorScaleX = uf[6].f;
                    us.motionVectorScaleY = uf[7].f;
                    us.depthReversed = (uc[8] & 2) != 0;
                    us.preExposure = uf[9].f;
                    us.reset = history_cut;
                    us.fence = fence;
                    [us encodeToCommandBuffer:commands];
                    last_enc = 2; after_gonly = 0;
                }
                struct { uint32_t w, h; float strength; uint32_t hdr; float sx, sy; } uk = {
                    uc[2], uc[3], uf[10].f, uc[8] & 1,
                    (float)uc[0] / (float)(ucolor.width ?: 1), (float)uc[1] / (float)(ucolor.height ?: 1) };
                if (us) uk.sx = uk.sy = 1.0f;
                want_conc = 0;
                compute_cause = ENC_CLEAR_UAV;
                OPEN_COMPUTE(us != nil)
                [compute setComputePipelineState:up];
                RESET_COMPUTE_CACHE();
                [compute setBytes:&uk length:sizeof uk atIndex:0];
                [compute setTexture:us ? uscratch : ucolor atIndex:0];
                [compute setTexture:uout atIndex:1];
                [compute dispatchThreadgroups:MTLSizeMake((uc[2] + 7) / 8, (uc[3] + 7) / 8, 1)
                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                compute_dirty &= ~2; // (a buffer written before in this encoder still waits for its barrier)
                up_number++;
                const char *ud_dir = up_dump_next();
                if (ud_dir) { // VICTORY_UPSCALE_DUMP
                    struct up_dump_head uh = { .magic = 0x31445055u, .version = 1, .number = (uint32_t)up_number, .constants = (uint32_t)(o[6] < 80 ? o[6] : 80) };
                    memcpy(uh.uc, uc, uh.constants);
                    id<MTLTexture> ut[4] = { utitle, udepth, umotion, uout };
                    u64 uat = sizeof uh;
                    for (int i = 0; i < 4; i++) {
                        const MTLPixelFormat uf_ = ut[i].pixelFormat;
                        uh.t[i].w = i < 3 ? uc[0] : uc[2]; uh.t[i].h = i < 3 ? uc[1] : uc[3]; uh.t[i].format = (uint32_t)uf_;
                        uh.t[i].row = uh.t[i].w * (uf_ == MTLPixelFormatRGBA16Float || uf_ == MTLPixelFormatRG32Float ? 8 : 4); uh.t[i].at = uat;
                        uat += (u64)uh.t[i].row * uh.t[i].h;
                    }
                    id<MTLBuffer> ub = [device newBufferWithLength:uat options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
                    if (ub) {
                        memcpy(ub.contents, &uh, sizeof uh);
                        BLIT
                        for (int i = 0; i < 4; i++)
                            [blit copyFromTexture:ut[i] sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(uh.t[i].w, uh.t[i].h, 1)
                                         toBuffer:ub destinationOffset:uh.t[i].at destinationBytesPerRow:uh.t[i].row
                            destinationBytesPerImage:(NSUInteger)uh.t[i].row * uh.t[i].h
                                          options:ut[i].pixelFormat == MTLPixelFormatDepth32Float_Stencil8 ? MTLBlitOptionDepthFromDepthStencil : MTLBlitOptionNone];
                        const u64 un = up_number;
                        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
                            if (done.status != MTLCommandBufferStatusCompleted) return;
                            char path[1024];
                            if (snprintf(path, sizeof path, "%s/%08llu.upd", ud_dir, un) >= (int)sizeof path) return;
                            FILE *f = fopen(path, "wbx");
                            if (!f) return;
                            fwrite(ub.contents, 1, ub.length, f);
                            fclose(f);
                        }];
                    }
                }
                // VICTORY_FRAMEGEN=mvfg: the frame's depth and motion vectors, kept for the frame generated at its present
                // (the depth through a buffer, into an R32Float texture: a blit does not change a format).
                if (fg_mvfg()) {
                    MTLBlitOption fg_opt = MTLBlitOptionNone;
                    if (o[6] < 80) {
                        static atomic_int fg_said;
                        if (!atomic_exchange(&fg_said, 1))
                            fprintf(stderr, "victory_metal: framegen: the upscaling command has no camera planes (%llu bytes of constants); no frames are generated\n", o[6]);
                    } else if (ucopied) {
                        fg_capture_note(uc, udepth, umotion);
                    } else if (fg_capture_fit(udepth, umotion, uc, &fg_opt)) {
                        BLIT
                        MTLSize fg_sz = MTLSizeMake(uc[0], uc[1], 1);
                        MTLOrigin fg_at = MTLOriginMake(0, 0, 0);
                        NSUInteger fg_row = (NSUInteger)uc[0] * 4, fg_all = fg_row * uc[1];
                        [blit copyFromTexture:udepth sourceSlice:0 sourceLevel:0 sourceOrigin:fg_at sourceSize:fg_sz toBuffer:fg_pbuf
                            destinationOffset:0 destinationBytesPerRow:fg_row destinationBytesPerImage:fg_all options:fg_opt];
                        [blit copyFromBuffer:fg_pbuf sourceOffset:0 sourceBytesPerRow:fg_row sourceBytesPerImage:fg_all sourceSize:fg_sz
                                   toTexture:fg_pdepth destinationSlice:0 destinationLevel:0 destinationOrigin:fg_at];
                        [blit copyFromTexture:umotion sourceSlice:0 sourceLevel:0 sourceOrigin:fg_at sourceSize:fg_sz
                                    toTexture:fg_pmotion destinationSlice:0 destinationLevel:0 destinationOrigin:fg_at];
                        fg_capture_note(uc, udepth, umotion);
                    }
                    if ((history_cut || pending_cut) && fg_pin.valid) fg_pin.reset = 1;
                }
                break;
            }
            case K_CLEAR_UAV: {
                atomic_fetch_add(&cmd_clearuav, 1);
                if (len != 8) { ok = 0; break; }
                u64 mode = o[0];
                __unsafe_unretained id<MTLComputePipelineState> cp = clear_uav_pipeline(mode);
                if (!cp || !o[1]) break;
                struct clear_uav_args ca = {
                    .v = { (uint32_t)o[5], (uint32_t)(o[5] >> 32), (uint32_t)o[6], (uint32_t)(o[6] >> 32) },
                    .x0 = (uint32_t)o[2],
                    .y0 = (uint32_t)(o[2] >> 32),
                    .w = (uint32_t)o[3],
                    .h = (uint32_t)(o[3] >> 32),
                    .slices = (uint32_t)o[4],
                    .channels = (uint32_t)(o[3] >> 32),
                };
                if (mode == 0) {
                    if (!ca.w) break;
                    compute_cause = ENC_CLEAR_UAV;
                    COMPUTE
                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                    [compute setComputePipelineState:cp];
                    RESET_COMPUTE_CACHE();
                    [compute setBuffer:OBJ(o[1]) offset:o[2] atIndex:0];
                    [compute setBytes:&ca length:sizeof(ca) atIndex:1];
                    [compute dispatchThreadgroups:MTLSizeMake((ca.w + 63) / 64, 1, 1)
                            threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                    compute_dirty = 3;
                    if (clear_barrier()) {
                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        compute_dirty = 0;
                    }
                } else if (mode <= 10) {
                    if (!ca.w || !ca.h) break;
                    u64 z = (mode >= 4) ? (ca.slices ? ca.slices : 1) : 1;
                    compute_cause = ENC_CLEAR_UAV;
                    COMPUTE
                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                    [compute setComputePipelineState:cp];
                    RESET_COMPUTE_CACHE();
                    [compute setTexture:TOBJ(o[1]) atIndex:0];
                    [compute setBytes:&ca length:sizeof(ca) atIndex:0];
                    if (mode <= 3) {
                        [compute dispatchThreadgroups:MTLSizeMake((ca.w + 7) / 8, (ca.h + 7) / 8, 1)
                                threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    } else {
                        [compute dispatchThreadgroups:MTLSizeMake((ca.w + 7) / 8, (ca.h + 7) / 8, z)
                                threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    }
                    compute_dirty = 3;
                    if (clear_barrier()) {
                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        compute_dirty = 0;
                    }
                }
                break;
            }
            case K_EXPAND_RECTS_INDIRECT: {
                if (len < 9 || !render) { ok = 0; break; }
                if (rect_scratch && rect_offs && rect_seen < rect_expands) {
                    [render setVertexBuffer:rect_scratch offset:rect_offs[rect_seen++] atIndex:6 + (o[0] & 0xffffffffu)];
                    rect_expanded_next = 1;
                }
                break;
            }
            default:
                ok = 0;
            }
            if (!ok) break;
            at += len;
        }
        END_COMPUTE
        END_BLIT
        END_RENDER
        // VICTORY_METAL_SPLIT_FNV: the clamped arguments of this command buffer's indirect dispatches, copied
        // after all of its work for the completed handler to count their thread groups.
        id<MTLBuffer> gq_buf = nil;
        if (ok && gq_n && gt_sb) {
            u64 bytes = 0;
            for (int q = 0; q < gq_n; q++) bytes += 20ull * gq[q].records;
            gq_buf = bytes ? [device newBufferWithLength:bytes options:MTLResourceStorageModeShared] : nil;
            if (gq_buf) {
                id<MTLBlitCommandEncoder> copy = [commands blitCommandEncoder];
                [copy waitForFence:fence];
                u64 to = 0;
                for (int q = 0; q < gq_n; q++) {
                    [copy copyFromBuffer:scratch sourceOffset:gq[q].off toBuffer:gq_buf destinationOffset:to size:20ull * gq[q].records];
                    to += 20ull * gq[q].records;
                }
                [copy endEncoding];
            }
        }
        if (!gq_buf) { free(gq); gq = NULL; gq_n = 0; }
        // The mesh draws' arguments (`mq_*`): the scratch up to the last of them, copied after all of the buffer's
        // work for the completed handler to read.
        id<MTLBuffer> mq_buf = nil;
        if (ok && mq_n && scratch) {
            u64 bytes = 0;
            for (int q = 0; q < mq_n; q++) if (mq[q].off + 12 > bytes) bytes = mq[q].off + 12;
            if (bytes > scratch.length) bytes = scratch.length;
            mq_buf = bytes ? [device newBufferWithLength:bytes options:MTLResourceStorageModeShared] : nil;
            if (mq_buf) {
                id<MTLBlitCommandEncoder> copy = [commands blitCommandEncoder];
                [copy waitForFence:fence];
                [copy copyFromBuffer:scratch sourceOffset:0 toBuffer:mq_buf destinationOffset:0 size:bytes];
                [copy endEncoding];
            }
        }
        if (!mq_buf) { free(mq); mq = NULL; mq_n = 0; }
#undef MQ_ADD
        free(clamped_at);
        free(merge_role);
        free(dm_role);
        free(pull_draws);
        free(pull_ind);
        free(pull_dir);
        free(pull_next);
        free(merge_runs);
        free(rect_offs);
#undef ED_POST
#undef RESET_COMPUTE_CACHE
#undef RESET_RENDER_CACHE
#undef END_COMPUTE
#undef END_BLIT
#undef END_RENDER
#undef COMPUTE
#undef OPEN_COMPUTE
#undef BLIT
        if (!ok) {
            free(gq);
            free(mq);
            pull_seq = pull_seq_0;
            pfence_armed[0] = pfence_armed_0[0]; pfence_armed[1] = pfence_armed_0[1];
            a->bad = at;
            return nil;
        }
        os_unfair_lock_lock(&residency_lock);
        if (res_batch() && res_pending_remove.count && now_ns() - res_last_flush > 500000000ull) {
            for (id o in res_pending_remove) [residency removeAllocation:o];
            [res_pending_remove removeAllObjects];
            res_last_flush = now_ns();
            residency_dirty = 1;
        }
        if (residency_dirty) {
            u64 rc0 = now_ns();
            [residency commit];
            if (res_batch()) { res_request_locked(); residency_unrequested = 0; }
            residency_dirty = 0;
            atomic_fetch_add(&res_commits, 1);
            atomic_fetch_add(&res_commit_ns, now_ns() - rc0);
            if (rs_on()) { atomic_fetch_add(&rs_ns[2], now_ns() - rc0); atomic_fetch_add(&rs_n[2], 1); }
        } else if (res_batch() && residency_unrequested) {
            // Committed by the background thread since: still to be asked for before this buffer goes.
            res_request_locked();
            residency_unrequested = 0;
        }
        os_unfair_lock_unlock(&residency_lock);
        u64 serial = ++last_serial;
        if (scratch_slot >= 0) scratch_serial[scratch_slot] = serial;
        if (tlab_slot >= 0) tlab_serial[tlab_slot] = serial;
        [commands encodeSignalEvent:event value:serial];
        struct gt_rec *gt_copy = NULL;
        if (gt_sb && gt_n) {
            const u64 own0 = now_ns();
            gt_copy = malloc(gt_n * sizeof *gt_copy); memcpy(gt_copy, gt_rec, gt_n * sizeof *gt_copy);
            atomic_fetch_add(&gt_own_ns[0], now_ns() - own0);
        }
        int gt_count = gt_n, gt_missed = gt_untimed;
        double tl_commit = tl_on() ? tl_now() : 0;
        const double sent_committed = tl_now();
        unsigned tl_nec = 0, tl_nd = 0, tl_ner = 0, tl_ndraw = 0;
        for (int q = 0; tl_commit > 0 && gt_copy && q < gt_count; q++) {
            if (gt_copy[q].kind == 0) { tl_nec++; tl_nd += gt_copy[q].calls; }
            else if (gt_copy[q].kind == 1) { tl_ner++; tl_ndraw += gt_copy[q].calls; }
        }
        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
            // Keep pooled scratch and TLAB buffers alive until the GPU finishes.
            (void)scratch;
            (void)tlab;
            if (gt_copy && gq && done.status == MTLCommandBufferStatusCompleted) {
                // Each record's thread groups (x, y, z first in its 20 bytes), to its encoder's.
                const uint8_t *g = gq_buf.contents;
                for (int q = 0; q < gq_n; q++) {
                    for (uint32_t r = 0; r < gq[q].records; r++, g += 20) {
                        const uint32_t *xyz = (const uint32_t *)(const void *)g;
                        if (gq[q].rec >= 0 && gq[q].rec < gt_count) gt_copy[gq[q].rec].groups += (u64)xyz[0] * xyz[1] * xyz[2];
                    }
                }
            }
            free(gq);
            if (mq) {
                if (done.status == MTLCommandBufferStatusCompleted) {
                    const uint8_t *base = mq_buf.contents;
                    const u64 length = mq_buf.length;
                    for (int q = 0; q < mq_n; q++) {
                        if (mq[q].off + 12 > length) continue;
                        const uint32_t *xyz = (const uint32_t *)(const void *)(base + mq[q].off);
                        mq_note((int)mq[q].kind, (u64)xyz[0] * xyz[1] * xyz[2], mq[q].threads);
                    }
                }
                free(mq);
            }
            if (mq_on) mq_say();
            if (mq_on) pa_say();
            if (pull_ring_buf) pull_say();
            mp_say();
            bp_cb_note(done);
            if (gt_copy) {
                if (done.status == MTLCommandBufferStatusCompleted)
                    gt_account(gt_sb, gt_copy, gt_count, gt_missed, gt_q, (done.GPUEndTime - done.GPUStartTime) * 1e3, nb_half, cp_of);
                free(gt_copy);
            } else if ((cp_of == 1 || cp_of == 2) && done.status == MTLCommandBufferStatusCompleted) {
                // Without timestamps (`gpu_times`, half A): its GPU time alone.
                os_unfair_lock_lock(&gt_lock);
                cp[cp_of - 1].cbs++; cp[cp_of - 1].gpu += (done.GPUEndTime - done.GPUStartTime) * 1e3;
                os_unfair_lock_unlock(&gt_lock);
            }
            if (nb_half || nb_listed || atomic_load(&nb_first)) nb_say(nb_half);
            if (ab_clearpass() || ab_by_frames()) {
                char text[1700];
                os_unfair_lock_lock(&gt_lock);
                const int due = cp_note(cp_of, text, sizeof text);
                os_unfair_lock_unlock(&gt_lock);
                if (due) fputs(text, stderr);
            }
            if (done.status == MTLCommandBufferStatusError && error_word) {
                atomic_fetch_add(error_word, 1);
                report_error(done, serial);
            }
            if (gpu_word && done.status == MTLCommandBufferStatusCompleted
                && done.GPUEndTime > done.GPUStartTime && (done.GPUEndTime - done.GPUStartTime) < 60.0) {
                atomic_fetch_add(gpu_word, (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9));
                atomic_fetch_add(&ab_gpu_ns, (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9));
            }
            if (tl_commit > 0 && done.GPUEndTime > done.GPUStartTime) {
                double hdl = tl_now();
                os_unfair_lock_lock(&tl_lock);
                tl_ring[tl_head++ % 64] = (struct tl_ev){ serial, tl_commit, done.GPUStartTime, done.GPUEndTime, hdl, tl_nec, tl_nd, tl_ner, tl_ndraw };
                if (tl_slow && tl_head >= 40 && hdl - tl_slow_at > 0.12) {
                    fprintf(stderr, "victory_metal: timeline SLOW FRAME (a present %.1f ms after the one before, limit %.0f ms; presents before it %.1f %.1f %.1f ms apart)\n", tl_slow_gap * 1e3, tl_limit_s * 1e3,
                            tl_slow_before[2] * 1e3, tl_slow_before[1] * 1e3, tl_slow_before[0] * 1e3);
                    tl_dump(); tl_slow = 0; tl_last_dump = hdl;
                }
                else if (!tl_slow_only && hdl - tl_last_dump > 60.0) { if (tl_last_dump > 0 && tl_head >= 40) tl_dump(); tl_last_dump = hdl; }
                os_unfair_lock_unlock(&tl_lock);
            }
            if (getenv("VICTORY_METAL_CPU_TIMES")) gap_note(done, sent_prepared, sent_queued, sent_encoded, 0, sent_committed, cp_of);
            if (!completion_word) return;
            u64 seen = atomic_load(completion_word);
            while (seen < serial && !atomic_compare_exchange_weak(completion_word, &seen, serial)) {}
        }];
        [commands commit];
        a->serial = serial;
        return commands;
    }
}

// Keep the prefix and suffix adjacent, including across concurrent presents.
// All pins, scratch lifetimes, completion callbacks and fence signals follow
// the normal submit path. Rust receives only the last serial for the batch.
static NTSTATUS submit(void *p)
{
    fast_cores();
    release_held();
    struct submit_args *a = p;
    @autoreleasepool {
        pthread_mutex_lock(&submit_lock);
        recover_queue_locked();
        // Hold the same A/B decision across the complete logical submit.
        const u64 cull = ab_for("cull") ? atomic_load(&cull_pipe) : 0;
        id<MTLCommandBuffer> previous = nil;
        u64 start = 0;
        const u64 taken = now_ns();
        do {
            // (`gap_note`: how long ago each piece's submission was begun and handed on, as of that piece.)
            const u64 since = now_ns() - taken;
            struct submit_args part = { .stream = a->stream + start * sizeof(u64), .words = a->words - start,
                                        .prepared_ago = a->prepared_ago ? a->prepared_ago + since : 0,
                                        .queued_ago = a->queued_ago ? a->queued_ago + since : 0 };
            id<MTLCommandBuffer> sent = submit_piece(&part, cull);
            if (!sent) {
                // The discarded buffer may have recorded copies or a temporal
                // upscale whose contents never reached the GPU.
                memset(&fg_pin, 0, sizeof fg_pin);
                up_previous = (struct upscale_history){0};
                // A malformed suffix must not release the prefix's unretained
                // resources early. Only this error path can wait for the GPU.
                a->bad = start + part.bad;
                pthread_mutex_unlock(&submit_lock);
                [previous waitUntilCompleted];
                return 0;
            }
            previous = sent;
            start += part.words;
            a->serial = part.serial;
            if (start < a->words) atomic_fetch_add(&cull_cuts, 1);
        } while (start < a->words);
        a->ok = 1;
        pthread_mutex_unlock(&submit_lock);
    }
    return 0;
}

// 8: waits until the GPU has finished serial `serial` or `timeout_ms` passed;
// `done` is the last serial finished.
struct wait_args { u64 serial, timeout_ms, done; };
static NTSTATUS wait_serial(void *p)
{
    struct wait_args *a = p;
    @autoreleasepool {
        u64 t0 = now_ns();
        [event waitUntilSignaledValue:a->serial timeoutMS:a->timeout_ms];
        // The event is signalled when the GPU finishes the command buffer; the completion word the caller
        // checks is set by the buffer's completed handler, a little later. Returning before it is set made
        // the completion thread loop at full speed (millions of calls a second, one core busy), so wait for
        // the word, sleeping in between, within the same timeout.
        static int early = -1;
        if (early < 0) { const char *e = getenv("VICTORY_METAL_COMPLETION_EARLY"); early = !(e && strcmp(e, "0") == 0); }
        if (completion_word && early && event.signaledValue >= a->serial) {
            // The event is the last thing in the buffer, signalled once its commands have run: the work up to
            // the signalled serial is done, so the word can move now instead of when the completed handler
            // gets to run (it sets it too, never lower). Saves the handler's delay on every fence the title waits for.
            u64 sig = event.signaledValue, seen = atomic_load(completion_word);
            while (seen < sig && !atomic_compare_exchange_weak(completion_word, &seen, sig)) {}
        } else if (completion_word && getenv("VICTORY_METAL_COMPLETION_SPIN") == NULL) {
            u64 limit = t0 + a->timeout_ms * 1000000ull;
            while (atomic_load(completion_word) < a->serial && now_ns() < limit) usleep(30);
        }
        a->done = event.signaledValue;
    }
    return 0;
}

// Private texture heap pools: separate long-lived render/depth targets (64 MiB
// heaps) from streamed CPU-fed textures (32 MiB heaps) so transient loading
// textures never pin render-target heaps and empty heaps reclaim cleanly.
// Smaller texture heaps fragment less: a heap goes back to the system once its
// last texture dies, so 16 MiB heaps empty out far more often than 64 MiB ones.
// VICTORY_METAL_TEX_HEAP_MB overrides (default 16).
static NSUInteger tex_heap_bytes(void)
{
    static NSUInteger v;
    if (!v) { const char *e = getenv("VICTORY_METAL_TEX_HEAP_MB"); int mb = e ? atoi(e) : 16; v = (NSUInteger)(mb < 4 ? 4 : mb > 64 ? 64 : mb) << 20; }
    return v;
}
static const NSUInteger RT_HEAP_BYTES = 64ull << 20;
static const NSUInteger TEX_HEAP_MAX_ALLOC = 64ull << 20;

static void prune_heap_pool_locked(NSMutableArray<id<MTLHeap>> *pool, NSUInteger keep)
{
    if (!pool || pool.count <= keep) return;
    for (NSInteger k = (NSInteger)pool.count - 1; k >= 0 && pool.count > keep; k--) {
        id<MTLHeap> eh = pool[(NSUInteger)k];
        if (eh.usedSize == 0) {
            os_unfair_lock_lock(&residency_lock);
            [residency removeAllocation:eh];
            residency_dirty = 1;
            os_unfair_lock_unlock(&residency_lock);
            [pool removeObjectAtIndex:(NSUInteger)k];
        }
    }
}

// Memory policy (24 GB Macs): VICTORY_METAL_BUDGET_GB caps the device's
// allocated size. Above it, empty heaps are given back at once (keep 0) instead
// of staying resident. VICTORY_METAL_KEEP_HEAPS=<tex>,<rt>,<buf> sets how many
// empty heaps each pool keeps below the budget (default 2,1,2).
static double budget_gb(void)
{
    static double v = -1;
    if (v < 0) { const char *e = getenv("VICTORY_METAL_BUDGET_GB"); v = e ? atof(e) : 0; }
    return v;
}
static int over_budget(void)
{
    double b = budget_gb();
    return b > 0 && device.currentAllocatedSize / 1073741824.0 > b;
}
static void keep_heaps(NSUInteger out[3])
{
    static NSUInteger k[3] = {2, 1, 2};
    static int init;
    if (!init) {
        init = 1;
        const char *e = getenv("VICTORY_METAL_KEEP_HEAPS");
        if (e) sscanf(e, "%lu,%lu,%lu", (unsigned long *)&k[0], (unsigned long *)&k[1], (unsigned long *)&k[2]);
    }
    int over = over_budget();
    for (int i = 0; i < 3; i++) out[i] = over ? 0 : k[i];
}

static void prune_empty_tex_heaps(void)
{
    static _Atomic u64 last_say;
    if (getenv("VICTORY_METAL_MEMLOG")) {
        u64 n = now_ns(), l = atomic_load(&last_say);
        if (n - l > 5000000000ull) { atomic_store(&last_say, n); say_memory("periodic"); }
    }
    NSUInteger keep[3];
    keep_heaps(keep);
    os_unfair_lock_lock(&tex_heap_lock);
    prune_heap_pool_locked(tex_heaps, keep[0]);
    prune_heap_pool_locked(rt_heaps, keep[1]);
    os_unfair_lock_unlock(&tex_heap_lock);
    os_unfair_lock_lock(&buf_heap_lock);
    prune_heap_pool_locked(buf_heaps, keep[2]);
    os_unfair_lock_unlock(&buf_heap_lock);
}

static id<MTLTexture> alloc_private_texture(MTLTextureDescriptor *d)
{
    MTLSizeAndAlign sa = [device heapTextureSizeAndAlignWithDescriptor:d];
    if (sa.size == 0 || sa.size > TEX_HEAP_MAX_ALLOC) return nil;
    int is_rt = (d.usage & MTLTextureUsageRenderTarget) != 0;
    os_unfair_lock_lock(&tex_heap_lock);
    if (!tex_heaps) tex_heaps = [NSMutableArray new];
    if (!rt_heaps) rt_heaps = [NSMutableArray new];
    NSMutableArray<id<MTLHeap>> *pool = is_rt ? rt_heaps : tex_heaps;
    NSUInteger heap_bytes = is_rt ? RT_HEAP_BYTES : tex_heap_bytes();
    id<MTLTexture> t = nil;
    NSUInteger count = pool.count;
    // First-fit from oldest heap so long-lived textures pack into early heaps
    // and newer heaps empty out cleanly after loading bursts.
    for (NSUInteger k = 0; k < count; k++) {
        id<MTLHeap> h = pool[k];
        if ([h maxAvailableSizeWithAlignment:sa.align] >= sa.size) {
            t = [h newTextureWithDescriptor:d];
            if (t) break;
        }
    }
    if (!t) {
        { NSUInteger kp[3]; keep_heaps(kp); prune_heap_pool_locked(pool, is_rt ? kp[1] : kp[0]); }
        MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
        hd.type = MTLHeapTypeAutomatic;
        hd.storageMode = MTLStorageModePrivate;
        hd.cpuCacheMode = MTLCPUCacheModeDefaultCache;
        hd.hazardTrackingMode = MTLHazardTrackingModeUntracked;
        hd.size = sa.size > heap_bytes ? sa.size : heap_bytes;
        id<MTLHeap> h = [device newHeapWithDescriptor:hd];
        if (h) {
            make_resident(h);
            [pool addObject:h];
            t = [h newTextureWithDescriptor:d];
        }
    }
    os_unfair_lock_unlock(&tex_heap_lock);
    return t;
}

// 9: a texture, made resident. `usage` and `storage` are MTLTextureUsage and
// MTLStorageMode values; `resource_id` is its gpuResourceID for heap entries.
struct texture_args { u64 type, format, width, height, depth, layers, levels, samples, usage, storage, ok, handle, resource_id; };

static NTSTATUS make_texture(void *p)
{
    struct texture_args *a = p;
    @autoreleasepool {
        MTLTextureDescriptor *d = [MTLTextureDescriptor new];
        d.textureType = (MTLTextureType)a->type;
        d.pixelFormat = (MTLPixelFormat)a->format;
        d.width = a->width;
        d.height = a->height;
        d.depth = a->depth ? a->depth : 1;
        d.arrayLength = a->layers ? a->layers : 1;
        d.mipmapLevelCount = a->levels ? a->levels : 1;
        d.sampleCount = a->samples ? a->samples : 1;
        d.usage = (MTLTextureUsage)a->usage;
        if (@available(macOS 14.0, *)) {} else d.usage &= ~(MTLTextureUsage)0x20; // (MTLTextureUsageShaderAtomic is not there yet.)
        d.storageMode = (MTLStorageMode)a->storage;
        d.cpuCacheMode = MTLCPUCacheModeDefaultCache;
        d.hazardTrackingMode = MTLHazardTrackingModeUntracked;
        id<MTLTexture> t = nil;
        int pooled = 0;
        if (a->storage == MTLStorageModePrivate) {
            t = alloc_private_texture(d);
            pooled = (t != nil);
        }
        if (!t) t = [device newTextureWithDescriptor:d];
        if (!t) return 0;
        if (!pooled) { make_resident(t); atomic_fetch_add(&mem_tex, (long long)t.allocatedSize); }
        a->resource_id = t.gpuResourceID._impl;
        a->handle = hand_out(t);
        a->ok = 1;
    }
    return 0;
}

// 10: a sampler that heaps can hold. Filters, address modes and the compare
// function are MTLSampler* values; LOD clamps are float bits.
struct sampler_args { u64 min, mag, mip, u, v, w, compare, anisotropy, lod_min, lod_max, border, normalized, ok, handle, resource_id; };
static NTSTATUS make_sampler(void *p)
{
    struct sampler_args *a = p;
    @autoreleasepool {
        MTLSamplerDescriptor *d = [MTLSamplerDescriptor new];
        d.minFilter = (MTLSamplerMinMagFilter)a->min;
        d.magFilter = (MTLSamplerMinMagFilter)a->mag;
        d.mipFilter = (MTLSamplerMipFilter)a->mip;
        d.sAddressMode = (MTLSamplerAddressMode)a->u;
        d.tAddressMode = (MTLSamplerAddressMode)a->v;
        d.rAddressMode = (MTLSamplerAddressMode)a->w;
        d.compareFunction = (MTLCompareFunction)a->compare;
        d.maxAnisotropy = a->anisotropy ? a->anisotropy : 1;
        float lod_min, lod_max;
        uint32_t bits = (uint32_t)a->lod_min;
        memcpy(&lod_min, &bits, 4);
        bits = (uint32_t)a->lod_max;
        memcpy(&lod_max, &bits, 4);
        d.lodMinClamp = lod_min;
        d.lodMaxClamp = lod_max;
        d.borderColor = (MTLSamplerBorderColor)a->border;
        d.normalizedCoordinates = a->normalized != 0;
        d.supportArgumentBuffers = YES;
        id<MTLSamplerState> s = [device newSamplerStateWithDescriptor:d];
        if (!s) return 0;
        a->resource_id = s.gpuResourceID._impl;
        a->handle = hand_out(s);
        a->ok = 1;
    }
    return 0;
}

// 11: copies bytes between PE memory and a region of a shared texture on the
// CPU: `write` 1 uploads from `memory`, 0 reads into it. For tests and shots;
// the GPU must not be using the texture.
struct region_args { u64 texture, write, level, slice, x, y, z, width, height, depth, memory, row_bytes, image_bytes, ok; };
static NTSTATUS texture_region(void *p)
{
    struct region_args *a = p;
    @autoreleasepool {
        id<MTLTexture> t = OBJ(a->texture);
        MTLRegion r = MTLRegionMake3D(a->x, a->y, a->z, a->width, a->height, a->depth ? a->depth : 1);
        if (a->write)
            [t replaceRegion:r mipmapLevel:a->level slice:a->slice withBytes:(const void *)(uintptr_t)a->memory
                 bytesPerRow:a->row_bytes bytesPerImage:a->image_bytes];
        else
            [t getBytes:(void *)(uintptr_t)a->memory bytesPerRow:a->row_bytes bytesPerImage:a->image_bytes
                fromRegion:r mipmapLevel:a->level slice:a->slice];
        a->ok = 1;
    }
    return 0;
}

// 14: a view of a texture in another format, type, range of levels and
// slices, or channel order (`swizzle`: MTLTextureSwizzle red, green, blue,
// alpha in bytes 0-3; 0 keeps the identity).
struct view_args { u64 texture, format, type, level, levels, slice, slices, swizzle, ok, handle, resource_id; };
static NTSTATUS make_view(void *p)
{
    struct view_args *a = p;
    @autoreleasepool {
        id<MTLTexture> t = OBJ(a->texture);
        MTLTextureSwizzleChannels s = MTLTextureSwizzleChannelsDefault;
        if (a->swizzle)
            s = MTLTextureSwizzleChannelsMake(a->swizzle & 0xff, a->swizzle >> 8 & 0xff, a->swizzle >> 16 & 0xff, a->swizzle >> 24 & 0xff);
        id<MTLTexture> v = [t newTextureViewWithPixelFormat:(MTLPixelFormat)a->format textureType:(MTLTextureType)a->type
                                                     levels:NSMakeRange(a->level, a->levels)
                                                     slices:NSMakeRange(a->slice, a->slices)
                                                    swizzle:s];
        if (!v) return 0;
        a->resource_id = v.gpuResourceID._impl;
        a->handle = hand_out(v);
        a->ok = 1;
    }
    return 0;
}

// 17: promotes texture `old` to `neu`, a texture of the same shape made with more usage (mac,
// VICTORY_METAL_RT_LAZY_USAGE): one command buffer, committed as serial `serial` after everything
// committed before it and ordered after it by the fence, copies every level and slice of `old` into
// `neu` (a cube's six faces per element, a 3D level's depth); then the `count` pairs of handles at
// `pairs` (old, new: the texture's own and each of its views') take effect (`remap`), still under the
// submit lock, so every stream submitted after this call uses `neu` where it names `old`. Both stay
// alive while the command buffer runs: it retains them. `neu` is a texture of its own, never
// aliasable: Metal never places it over `old`, which is alive until its handle is released.
struct promote_args { u64 old, neu, pairs, count, ok, serial; char err[128]; };
static NTSTATUS promote_texture(void *p)
{
    struct promote_args *a = p;
    @autoreleasepool {
        id<MTLTexture> from = OBJ(a->old), to = OBJ(a->neu);
        if (from.textureType != to.textureType || from.pixelFormat != to.pixelFormat || from.width != to.width
            || from.height != to.height || from.depth != to.depth || from.arrayLength != to.arrayLength
            || from.mipmapLevelCount != to.mipmapLevelCount || from.sampleCount != to.sampleCount) {
            SAY(a->err, "the textures differ in shape");
            return 0;
        }
        if (from.sampleCount > 1 || from.parentTexture || to.parentTexture) {
            SAY(a->err, "a multisample texture or a view");
            return 0;
        }
        if (from.isAliasable || to.isAliasable || (from.heap && from.heap == to.heap && from.heap.type == MTLHeapTypePlacement)) {
            SAY(a->err, "the textures may share memory");
            return 0;
        }
        MTLTextureType type = from.textureType;
        NSUInteger faces = (type == MTLTextureTypeCube || type == MTLTextureTypeCubeArray) ? 6 : 1;
        NSUInteger slices = from.arrayLength * faces;
        const u64 *pairs = (const u64 *)(uintptr_t)a->pairs;
        pthread_mutex_lock(&submit_lock);
        recover_queue_locked();
        id<MTLCommandBuffer> commands = [queue commandBuffer];
        id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
        if (!blit) {
            // No encoder (including no buffer) means no copy. Keep the
            // old mapping and never publish an unfulfillable serial.
            pthread_mutex_unlock(&submit_lock);
            SAY(a->err, "no command buffer or blit encoder for promotion");
            return 0;
        }
        [blit waitForFence:fence];
        for (NSUInteger level = 0; level < from.mipmapLevelCount; level++) {
            NSUInteger w = from.width >> level, h = from.height >> level, d = from.depth >> level;
            MTLSize size = MTLSizeMake(w ? w : 1, h ? h : 1, type == MTLTextureType3D ? (d ? d : 1) : 1);
            for (NSUInteger slice = 0; slice < slices; slice++)
                [blit copyFromTexture:from sourceSlice:slice sourceLevel:level sourceOrigin:MTLOriginMake(0, 0, 0)
                           sourceSize:size toTexture:to destinationSlice:slice destinationLevel:level
                    destinationOrigin:MTLOriginMake(0, 0, 0)];
        }
        [blit updateFence:fence];
        if (rr_frag_level() >= 3) [blit updateFence:gfence];
        [blit endEncoding];
        os_unfair_lock_lock(&remap_lock);
        if (!remap_map) remap_map = [NSMutableDictionary new];
        for (u64 i = 0; i < a->count; i++) {
            NSNumber *k = @(pairs[2 * i]);
            if (!remap_map[k]) atomic_fetch_add(&remap_n, 1);
            remap_map[k] = OBJ(pairs[2 * i + 1]);
        }
        os_unfair_lock_unlock(&remap_lock);
        u64 serial = ++last_serial;
        [commands encodeSignalEvent:event value:serial];
        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
            if (done.status == MTLCommandBufferStatusError && error_word) {
                atomic_fetch_add(error_word, 1);
                report_error(done, serial);
            }
            if (!completion_word) return;
            u64 seen = atomic_load(completion_word);
            while (seen < serial && !atomic_compare_exchange_weak(completion_word, &seen, serial)) {}
        }];
        [commands commit];
        pthread_mutex_unlock(&submit_lock);
        a->serial = serial;
        a->ok = 1;
    }
    return 0;
}

// 15: a typed buffer view: a texture buffer of `width` texels of `format`
// over `buffer` from byte `offset` (16-byte aligned), read and written by
// shaders. The converter takes a typed view's heap entry as {address,
// the texture buffer's resource id, length}; it applies no element offset
// of its own, so the view starts where the title's does.
struct buffer_view_args { u64 buffer, offset, width, format, bytes_per_texel, ok, handle, resource_id; };
static NTSTATUS make_buffer_view(void *p)
{
    struct buffer_view_args *a = p;
    @autoreleasepool {
        id<MTLBuffer> b = OBJ(a->buffer);
        MTLTextureDescriptor *d = [MTLTextureDescriptor textureBufferDescriptorWithPixelFormat:(MTLPixelFormat)a->format
                                                                                         width:a->width
                                                                               resourceOptions:b.resourceOptions
                                                                                         usage:MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite];
        id<MTLTexture> t = [b newTextureWithDescriptor:d offset:a->offset bytesPerRow:a->width * a->bytes_per_texel];
        if (!t) return 0;
        a->resource_id = t.gpuResourceID._impl;
        a->handle = hand_out(t);
        a->ok = 1;
    }
    return 0;
}

// Shared buffer heap pool for PhysicalHeap sections <= 32 MiB (64 KiB aligned),
// keeping the residency set small even when the title allocates many small
// physical-page sections.
static const NSUInteger BUF_HEAP_BYTES = 256ull << 20;
static const NSUInteger BUF_HEAP_MAX_ALLOC = 32ull << 20;

// 16: allocates a shared, untracked Metal buffer of `len` bytes (zeroed) for
// backing a physical-page section, made resident (directly or via its heap).
struct new_buffer_args { u64 len, ok, handle, gpu, cpu; };
static NTSTATUS make_buffer(void *p)
{
    struct new_buffer_args *a = p;
    @autoreleasepool {
        if (a->len == 0) return 0;
        MTLResourceOptions opts = MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked;
        id<MTLBuffer> b = nil;
        int pooled = 0;
        // Suballocate 64 KiB-multiple sections up to 32 MiB from 256 MiB shared
        // heaps; verify 16 KiB page alignment required by mach_vm_remap.
        if (a->len <= BUF_HEAP_MAX_ALLOC && (a->len & 0xffffull) == 0) {
            MTLSizeAndAlign sa = [device heapBufferSizeAndAlignWithLength:a->len options:opts];
            if (sa.size > 0 && sa.size <= BUF_HEAP_BYTES) {
                os_unfair_lock_lock(&buf_heap_lock);
                if (!buf_heaps) buf_heaps = [NSMutableArray new];
                NSUInteger count = buf_heaps.count;
                for (NSUInteger k = 0; k < count; k++) {
                    id<MTLHeap> h = buf_heaps[k];
                    if ([h maxAvailableSizeWithAlignment:sa.align] >= sa.size) {
                        id<MTLBuffer> cand = [h newBufferWithLength:a->len options:opts];
                        if (cand && ((uintptr_t)cand.contents & 0x3fffull) == 0) {
                            b = cand;
                            pooled = 1;
                            break;
                        }
                    }
                }
                if (!b) {
                    { NSUInteger kp[3]; keep_heaps(kp); prune_heap_pool_locked(buf_heaps, kp[2]); }
                    MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
                    hd.type = MTLHeapTypeAutomatic;
                    hd.storageMode = MTLStorageModeShared;
                    hd.cpuCacheMode = MTLCPUCacheModeDefaultCache;
                    hd.hazardTrackingMode = MTLHazardTrackingModeUntracked;
                    hd.size = BUF_HEAP_BYTES;
                    id<MTLHeap> h = [device newHeapWithDescriptor:hd];
                    if (h) {
                        make_resident_now(h);
                        [buf_heaps addObject:h];
                        id<MTLBuffer> cand = [h newBufferWithLength:a->len options:opts];
                        if (cand && ((uintptr_t)cand.contents & 0x3fffull) == 0) {
                            b = cand;
                            pooled = 1;
                        }
                    }
                }
                os_unfair_lock_unlock(&buf_heap_lock);
            }
        }
        if (pooled) {
            // Reused heap regions are not guaranteed zeroed by Metal.
            memset(b.contents, 0, a->len);
            atomic_fetch_add(&sb_made_n, 1); atomic_fetch_add(&sb_made_b, b.length);
        } else {
            b = [device newBufferWithLength:a->len options:opts];
            if (!b) return 0;
            atomic_fetch_add(&sb_solo_n, 1); atomic_fetch_add(&sb_solo_b, a->len);
            atomic_fetch_add(&mem_buf, (long long)a->len);
            make_resident(b);
        }
        a->handle = hand_out(b);
        a->gpu = b.gpuAddress;
        a->cpu = (u64)(uintptr_t)b.contents;
        a->ok = 1;
    }
    return 0;
}

// VICTORY_METAL_CPU_TIMES=1: the time every call into this library takes on the calling thread, summed per
// entry and printed every 5 s with the call counts (threads overlap, so the sums can pass the wall time).
// For finding where a frame's CPU time goes when the GPU time does not explain it; off by default.
#define CT_N 18
static const char *const ct_names[CT_N] = { "init", "nop", "layer", "present", "wrap", "release", "pipeline", "submit", "wait", "texture", "sampler",
    "tex_region", "graphics", "depth", "view", "buffer_view", "buffer", "promote" };
static _Atomic u64 ct_ns[CT_N], ct_calls[CT_N], ct_last;
static int ct_on(void)
{
    static int on = -1;
    if (on < 0) on = getenv("VICTORY_METAL_CPU_TIMES") != NULL;
    return on;
}
static void ct_note(int i, u64 ns)
{
    atomic_fetch_add(&ct_ns[i], ns);
    atomic_fetch_add(&ct_calls[i], 1);
    u64 now = now_ns(), last = atomic_load(&ct_last);
    if (!last) { atomic_compare_exchange_strong(&ct_last, &last, now); return; }
    if (now - last < 5000000000ull || !atomic_compare_exchange_strong(&ct_last, &last, now)) return;
    // Room for every part below (about 1,400 bytes in all): a part that did not fit would leave `n` past the end.
    char line[4096]; int n = snprintf(line, sizeof line, "victory_metal: cpu in calls (5 s):");
    u64 submit_ns = 0, presents = 0;
    for (int k = 0; k < CT_N; k++) {
        u64 t = atomic_exchange(&ct_ns[k], 0), c = atomic_exchange(&ct_calls[k], 0);
        if (k == 7) submit_ns = t;
        if (k == 3) presents = c;
        if (c && k != 8 && n < (int)sizeof line - 60) n += snprintf(line + n, sizeof line - n, " %s %llu ms/%llu", ct_names[k], t / 1000000, c);
        else if (c && k == 8 && n < (int)sizeof line - 60) n += snprintf(line + n, sizeof line - n, " (wait %llu ms/%llu)", t / 1000000, c);
    }
    n += snprintf(line + n, sizeof line - n, " | wrap split: protect %llu ms newbuffer %llu ms resident %llu ms",
                  atomic_exchange(&wrap_split_ns[0], 0) / 1000000, atomic_exchange(&wrap_split_ns[1], 0) / 1000000, atomic_exchange(&wrap_split_ns[2], 0) / 1000000);
    n += snprintf(line + n, sizeof line - n, " | residency: lock wait %llu ms/%llu add %llu ms/%llu commit %llu ms/%llu bg commit %llu ms/%llu",
                  atomic_exchange(&rs_ns[0], 0) / 1000000, atomic_exchange(&rs_n[0], 0), atomic_exchange(&rs_ns[1], 0) / 1000000, atomic_exchange(&rs_n[1], 0),
                  atomic_exchange(&rs_ns[2], 0) / 1000000, atomic_exchange(&rs_n[2], 0),
                  atomic_exchange(&rs_ns[3], 0) / 1000000, atomic_exchange(&rs_n[3], 0));
    n += snprintf(line + n, sizeof line - n, " | dispatches %llu barriers sent %llu skipped %llu (with hints: of one scope %llu, for "
                  "resources %llu, none in compute %llu, none in render %llu)",
                  atomic_exchange(&disp_n, 0), atomic_exchange(&bar_sent, 0), atomic_exchange(&bar_skipped, 0),
                  atomic_exchange(&bar_narrow, 0), atomic_exchange(&bar_res, 0), atomic_exchange(&bar_no_compute, 0),
                  atomic_exchange(&bar_no_render, 0));
    {
        u64 ic[IC_COUNTERS];
        for (int q = 0; q < IC_COUNTERS; q++) ic[q] = atomic_exchange(&ic_n[q], 0);
        n += snprintf(line + n, sizeof line - n, " | indirect dispatch: clamp runs %llu (commands %llu; barriers before %llu after %llu, encoder splits %llu), "
                      "clamped commands %llu records %llu, direct commands %llu records %llu",
                      ic[IC_RUNS], ic[IC_JOBS], ic[IC_BAR_BEFORE], ic[IC_BAR_AFTER], ic[IC_SPLITS],
                      ic[IC_CLAMPED], ic[IC_CLAMPED_RECORDS], ic[IC_DIRECT], ic[IC_DIRECT_RECORDS]);
    }
    if (getenv("VICTORY_METAL_RR_FRAG_WAIT"))
        n += snprintf(line + n, sizeof line - n, " | passes waiting before fragment only %llu", atomic_exchange(&rr_frag_waits, 0));
    n += snprintf(line + n, sizeof line - n, " | encoders: compute %llu blit %llu (copy %llu fill %llu upload %llu copytex %llu download %llu clearuav %llu)",
                  atomic_exchange(&enc_compute, 0), atomic_exchange(&enc_blit, 0), atomic_exchange(&cmd_copy, 0), atomic_exchange(&cmd_fill, 0),
                  atomic_exchange(&cmd_upload, 0), atomic_exchange(&cmd_copytex, 0), atomic_exchange(&cmd_download, 0), atomic_exchange(&cmd_clearuav, 0));
    n += snprintf(line + n, sizeof line - n, " | compute encoders by cause: title %llu pass prep %llu indirect split %llu depth sync %llu clear uav %llu mesh pull %llu",
                  atomic_exchange(&enc_cause[ENC_TITLE], 0), atomic_exchange(&enc_cause[ENC_PASS_PREP], 0),
                  atomic_exchange(&enc_cause[ENC_INDIRECT_SPLIT], 0), atomic_exchange(&enc_cause[ENC_DEPTH_SYNC], 0),
                  atomic_exchange(&enc_cause[ENC_CLEAR_UAV], 0), atomic_exchange(&enc_cause[ENC_MESH_PULL], 0));
    n += snprintf(line + n, sizeof line - n, " | depth twin syncs u16->d %llu d->u16 %llu u32->d %llu d->u32 %llu u8->s %llu s->u8 %llu (%llu MB)",
                  atomic_exchange(&sync_depth_n[0], 0), atomic_exchange(&sync_depth_n[1], 0), atomic_exchange(&sync_depth_n[2], 0),
                  atomic_exchange(&sync_depth_n[3], 0), atomic_exchange(&sync_depth_n[4], 0), atomic_exchange(&sync_depth_n[5], 0),
                  atomic_exchange(&sync_depth_bytes, 0) >> 20);
    n += snprintf(line + n, sizeof line - n, " | passes %llu adjacent %llu same-targets %llu mergeable %llu (barrier between %llu)",
                  atomic_exchange(&bp_passes, 0), atomic_exchange(&bp_pairs, 0), atomic_exchange(&bp_same, 0), atomic_exchange(&bp_merge, 0), atomic_exchange(&bp_bar, 0));
    n += snprintf(line + n, sizeof line - n, " | barriers in a written compute encoder by what follows: buffer end %llu, blit %llu, pass %llu, compute %llu",
                  atomic_exchange(&fr_end, 0), atomic_exchange(&fr_blit, 0), atomic_exchange(&fr_pass, 0), atomic_exchange(&fr_compute, 0));
    n += snprintf(line + n, sizeof line - n, " | pass pairs by what lies between (pairs/same targets/same and no clear):");
    for (int b = 0; b < BPB_KINDS; b++)
        n += snprintf(line + n, sizeof line - n, " %s %llu/%llu/%llu%s", bpb_name[b], atomic_exchange(&bpx_pairs[b], 0),
                      atomic_exchange(&bpx_same[b], 0), atomic_exchange(&bpx_merge[b], 0), b + 1 < BPB_KINDS ? "," : "");
    n += snprintf(line + n, sizeof line - n, "; passes continuing the one before %llu (with pass prep jobs %llu, 0.3 MP or more %llu), "
                  "targets of the pass before the last %llu",
                  atomic_exchange(&bpx_one, 0), atomic_exchange(&bpx_one_prep, 0), atomic_exchange(&bpx_one_big, 0), atomic_exchange(&bpx_aba, 0));
    if (merge_passes_level()) n += mp_text(line + n, sizeof line - n, " | ");
    u64 idle_ns = atomic_exchange(&gap_idle_ns, 0), commit_ns = atomic_exchange(&res_commit_ns, 0);
    u64 pgpu_ns = atomic_exchange(&present_gpu_ns, 0);
    n += snprintf(line + n, sizeof line - n, " | gpu busy %llu ms idle %llu ms (gaps>1ms %llu ms/%llu) in %llu CBs",
                  atomic_exchange(&gap_busy_ns, 0) / 1000000, idle_ns / 1000000,
                  atomic_exchange(&gap_big_ns, 0) / 1000000, atomic_exchange(&gap_big_n, 0), atomic_exchange(&gap_cbs, 0));
    n += snprintf(line + n, sizeof line - n, " | residency commits %llu (%llu ms)",
                  atomic_exchange(&res_commits, 0), commit_ns / 1000000);
    // Per presented frame, to set beside the frame summary's frame_ms and gpu_ms (whose gpu_ms leaves out the present):
    // frame_ms ~ gpu_ms + present gpu + gpu idle; submit is encoding and committing (with the wait for submit_lock).
    if (presents)
        n += snprintf(line + n, sizeof line - n, " | per frame (%llu presents): present gpu %.2f ms gpu idle %.2f ms submit %.2f ms residency commit %.2f ms",
                      presents, pgpu_ns / 1e6 / presents, idle_ns / 1e6 / presents, submit_ns / 1e6 / presents, commit_ns / 1e6 / presents);
    fprintf(stderr, "%s\n", line);
}
OBJC
sh "$here/metal-bridge-mach.sh"
cat <<'OBJC'

#define CT(i, fn) static NTSTATUS fn##_ct(void *p) { if (!ct_on()) return fn(p); u64 t = now_ns(); NTSTATUS r = fn(p); ct_note(i, now_ns() - t); return r; }
CT(0, init) CT(1, nop) CT(2, make_layer) CT(3, present) CT(4, wrap) CT(5, release_handle) CT(6, make_pipeline) CT(7, submit) CT(8, wait_serial)
CT(9, make_texture) CT(10, make_sampler) CT(11, texture_region) CT(12, make_graphics) CT(13, make_depth) CT(14, make_view) CT(15, make_buffer_view)
CT(16, make_buffer) CT(17, promote_texture)

// 24 (VICTORY_EXIT_BY_HOST=1 in the layer; ABI 47; from ZverDVD cb19898a): the process ends here and now, with the exit
// code at `p` (a 32-bit word): the system's own end of a process, not the Windows side's. (A run there hung in that one:
// after NtTerminateProcess a thread waited for Wine's lock of the address space.) What was built in the last seconds is
// saved first, as at the usual end.
static NTSTATUS process_exit(void *p)
{
    const int code = p ? (int)*(const uint32_t *)p : 0;
    if (archive_saved_at_exit) @autoreleasepool { save_archive_at_exit(); }
    fprintf(stderr, "victory_metal: the process ends here (_exit, code %d)\n", code);
    fflush(stderr);
    fflush(stdout);
    _exit(code);
    return 0;
}
__attribute__((visibility("default"))) const void *__wine_unix_call_funcs[] = {
    init_ct,
    nop_ct,
    make_layer_ct,
    present_ct,
    wrap_ct,
    release_handle_ct,
    make_pipeline_ct,
    submit_ct,
    wait_serial_ct,
    make_texture_ct,
    make_sampler_ct,
    texture_region_ct,
    make_graphics_ct,
    make_depth_ct,
    make_view_ct,
    make_buffer_view_ct,
    make_buffer_ct,
    promote_texture_ct,
    mach_match,
    mach_look,
    mach_name,
    mach_poll,
    thread_cpu,
    skip_test,
    process_exit,
    thread_rank,
    thread_level,
    memory_writable,
};
OBJC
} | /usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O3 -g -fobjc-arc -fvisibility=hidden \
    -Wall -Wno-unused-function -dynamiclib -install_name @rpath/victory_metal.so -o "$so" \
    -x objective-c - -framework Metal -framework MetalFX -framework QuartzCore -framework Foundation -framework ImageIO -framework CoreGraphics -framework AppKit -framework CoreText
codesign -s - -f "$so" 2>/dev/null

"$cc" -O2 -shared -o "$dll" -x c - <<'C'
/* The PE side of the Metal bridge: nothing but a module for Wine to bind
   victory_metal.so to. VIctory finds the library's calls through ntdll. */
#include <windows.h>
BOOL WINAPI DllMain(HINSTANCE instance, DWORD reason, LPVOID reserved)
{
    (void)instance; (void)reason; (void)reserved;
    return TRUE;
}
C
# Wine treats a PE file as builtin when "Wine builtin DLL" and a NUL are at
# offset 0x40 (server/mapping.c). That is in the DOS stub, before the PE
# header (its offset is the 32-bit word at 0x3c), which must start at 0x60
# or later for the 32 bytes to fit.
pe=$(od -An -t u4 -j 60 -N 4 "$dll" | tr -d ' ')
[ "$pe" -ge 96 ] || { echo "$dll: PE header at $pe, inside the builtin mark" >&2; exit 1; }
{ printf 'Wine builtin DLL'; head -c 16 /dev/zero; } | dd of="$dll" bs=1 seek=64 conv=notrunc 2>/dev/null
nm -gU "$so" | grep -q ___wine_unix_call_funcs || { echo "$so: no __wine_unix_call_funcs" >&2; exit 1; }
