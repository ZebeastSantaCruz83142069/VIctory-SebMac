#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Exercise the real archive writer with scripted allocation, replay and save
# failures. Native descriptor classes only. No Metal device or game inputs.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src=${1:-"$here/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <os/lock.h>
#include <pthread.h>
#include <stdio.h>
#include <stdatomic.h>
#include <errno.h>
#include <time.h>
#include <unistd.h>
typedef uint64_t u64;

static u64 now_ns(void) { return 1; }
static unsigned throw_alloc, fail_alloc, fail_save, refuse_add, mutated, stored;
static NSMutableArray *saved_ids;
static NSMutableDictionary *labels;

@interface Archive : NSObject
@property(nonatomic, strong) NSMutableArray *ids;
@property(nonatomic) BOOL frozen;
@end
@implementation Archive
- (BOOL)append:(id)desc {
    if (_frozen) { mutated++; return NO; }
    if (refuse_add && --refuse_add == 0) return NO;
    [_ids addObject:labels[[NSValue valueWithNonretainedObject:desc]]];
    return YES;
}
- (BOOL)addComputePipelineFunctionsWithDescriptor:(MTLComputePipelineDescriptor *)d error:(NSError **)e { return [self append:d]; }
- (BOOL)addRenderPipelineFunctionsWithDescriptor:(MTLRenderPipelineDescriptor *)d error:(NSError **)e { return [self append:d]; }
- (BOOL)addMeshRenderPipelineFunctionsWithDescriptor:(MTLMeshRenderPipelineDescriptor *)d error:(NSError **)e { return [self append:d]; }
- (BOOL)serializeToURL:(NSURL *)path error:(NSError **)e {
    if (fail_save) {
        fail_save--;
        *e = [NSError errorWithDomain:NSPOSIXErrorDomain code:EIO userInfo:nil];
        return NO;
    }
    if (![_ids.description writeToURL:path atomically:NO encoding:NSUTF8StringEncoding error:e]) return NO;
    _frozen = YES; // every segment below contains a render or mesh pipeline
    [saved_ids addObject:[_ids copy]];
    stored++;
    return YES;
}
@end
@interface Device : NSObject
@end
@implementation Device
- (id<MTLBinaryArchive>)newBinaryArchiveWithDescriptor:(MTLBinaryArchiveDescriptor *)d error:(NSError **)e {
    if (throw_alloc) { throw_alloc--; [NSException raise:@"TestArchiveRejected" format:@"bad segment"]; }
    if (fail_alloc) { fail_alloc--; return nil; }
    Archive *segment = [Archive new];
    segment.ids = [NSMutableArray new];
    return (id<MTLBinaryArchive>)segment;
}
@end
static Device *device;
static NSString *archive_path;
OBJC
    sed -n '/^static id<MTLBinaryArchive> binary_archive;/,/^static int gpu_family;$/p;
            /^static id<MTLBinaryArchive> arc_open_safe(/,/^}$/p;
            /^static u64 arc_loaded, arc_size/,/^static int archive_saved_at_exit;/p;
            /^\/\/ The archive.s line (VICTORY_METAL_CACHE,/,/^\/\/ Serials are taken and committed/p' "$src"
    cat <<'OBJC'
static void add(id d, int n) {
    labels[[NSValue valueWithNonretainedObject:d]] = @(n);
    arc_add(d);
    dispatch_sync(archive_save_queue, ^{});
}
static void save(void) {
    dispatch_sync(archive_save_queue, ^{save_archive_now();});
}
#define REQUIRE(cond) do { if (!(cond)) {fprintf(stderr,"line %d: %s\n",__LINE__, #cond); return 1;} } while(0)
int main(int argc, char **argv) { @autoreleasepool {
    if (argc != 2) return 2;
    unsetenv("VICTORY_METAL_ARCHIVE_FAIL");
    arc_root = [NSString stringWithUTF8String:argv[1]];
    labels = [NSMutableDictionary new];
    saved_ids = [NSMutableArray new];
    device = [Device new];
    archive_save_queue = dispatch_queue_create("test.archive", DISPATCH_QUEUE_SERIAL);
    arc_pending = [NSMutableArray new];
    arc_all = @[];
    NSError *error = nil;
    throw_alloc = 1;
    REQUIRE(!arc_open_safe([MTLBinaryArchiveDescriptor new], &error));
    REQUIRE([error.localizedDescription isEqualToString:@"TestArchiveRejected"]);
    REQUIRE(arc_open_safe([MTLBinaryArchiveDescriptor new], &error) && !error);
    throw_alloc = 1;
    REQUIRE(!arc_new_segment() && !binary_archive && !archive_path);
    REQUIRE(arc_new_segment());
    puts("A rejected archive leaves the following segment usable.");
    add([MTLRenderPipelineDescriptor new], 1);
    fail_alloc = 1; // a save succeeds, but Metal cannot start a fresh segment
    save();
    NSArray *first = arc_lookup();
    REQUIRE(first.count == 1 && stored == 1);
    add([MTLRenderPipelineDescriptor new], 2);
    REQUIRE(mutated == 0);
    save();
    REQUIRE(first.count == 1 && arc_lookup().count == 2);
    REQUIRE([saved_ids[0] isEqual:@[@1]] && [saved_ids[1] isEqual:@[@2]]);
    puts("A failed rotation never mutates or overwrites a published archive.");
    add([MTLRenderPipelineDescriptor new], 3);
    add([MTLComputePipelineDescriptor new], 4);
    add([MTLMeshRenderPipelineDescriptor new], 5);
    fail_save = 1;
    refuse_add = 2; // replay loses a middle descriptor
    save();
    REQUIRE(stored == 2 && arc_pending.count == 3);
    REQUIRE(atomic_load(&arc_n[3]) == 1 && atomic_load(&arc_n[5]) == 1);
    save();
    NSArray *all = @[@3,@4,@5];
    REQUIRE(stored == 3 && [saved_ids[2] isEqual:all] && arc_pending.count == 0);
    REQUIRE(arc_lookup().count == 3);
    puts("Rejected replay kept all three unsaved descriptors for retry in order.");
    add([MTLRenderPipelineDescriptor new], 6);
    fail_alloc = fail_save = 1;
    save_archive_at_exit();
    REQUIRE(stored == 4 && [saved_ids[3] isEqual:@[@6]] && arc_pending.count == 0);
    REQUIRE(arc_lookup().count == 4 && mutated == 0);
    REQUIRE(atomic_load(&archive_dirty_count) == 0 && atomic_load(&arc_n[5]) == 2);
    REQUIRE(atomic_load(&arc_n[3]) == 2);
    REQUIRE([[[NSFileManager defaultManager] contentsOfDirectoryAtPath:arc_root error:NULL] count] == 4);
    puts("Writer recovered on its second exit save. All four immutable files survived.");
    return 0;
} }
OBJC
} > "$tmp/archive.m"
xcrun clang -fobjc-arc -O2 -Wall -Wno-unused-function -Wno-unused-variable -framework Foundation -framework Metal "$tmp/archive.m" -o "$tmp/archive"
mkdir "$tmp/store"
"$tmp/archive" "$tmp/store"
