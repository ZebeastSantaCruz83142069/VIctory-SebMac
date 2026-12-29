#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Isolated CPU-only fixture for conversion ownership and stack allocation.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src=${1:-"$here/../metal-bridge.sh"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#include <dispatch/dispatch.h>
#include <errno.h>
#include <os/lock.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <unistd.h>
#include <stdint.h>
#include <string.h>
typedef unsigned long long u64;
static NSMutableDictionary<NSString *, NSArray *> *ir_cache;
static os_unfair_lock ir_cache_lock = OS_UNFAIR_LOCK_INIT;
static _Atomic unsigned made, bad;
static int fail_create;
static int launch(pthread_t *thread, const pthread_attr_t *attr, void *(*run)(void *), void *state) {
    if (fail_create) return EAGAIN;
    return pthread_create(thread, attr, run, state);
}
#define pthread_create launch
OBJC
    sed -n '/^\/\/ COMPUTE_GROUP_BEGIN/,/^\/\/ COMPUTE_GROUP_END/p;
            /^static NSArray \*cached_ir(/,/^}/p;
            /^static void \*run_block(/,/^}/p;
            /^static int on_big_stack(void (\^body)(void))$/,/^}/p' "$src"
    cat <<'OBJC'
#undef pthread_create
#define REQUIRE(cond) do { if (!(cond)) {fprintf(stderr,"line %d: %s\n", __LINE__, #cond);return 1;} } while(0)
int main(void) { @autoreleasepool {
    u64 tg[3] = {7,7,7};
    REQUIRE(!compute_group(nil, tg));
    for (NSString *badJSON in @[@"{}", @"{\"tg_size\":[8,4,0]}", @"{\"tg_size\":[8,4,-1]}",
                                @"{\"tg_size\":[8,4,1.0]}", @"{\"tg_size\":[8,4,1,2]}",
                                @"{\"tg_size\":[8,4,1", @"{\"tg_size\":[8,4,1]",
                                @"{\"tg_size\":[8,4,4294967297]}", @"{\"tg_size\":[8,4,1]x}"]) {
        REQUIRE(!compute_group(badJSON,tg));
        REQUIRE(tg[0]==7 && tg[1]==7 && tg[2]==7);
    }
    REQUIRE(compute_group(@"{\"tg_size\":[128,1,1]}",tg) && tg[0]==128 && tg[1]==1 && tg[2]==1);
    REQUIRE(compute_group(@"{\"tg_size\" : [ 8, 4, 2 ] , \"stage\":5}",tg) && tg[0]==8 && tg[1]==4 && tg[2]==2);
    ir_cache = [NSMutableDictionary new];
    NSArray *one = @[@"library", @"main", @"reflection"];
    dispatch_apply(32, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^(size_t i) {
        @autoreleasepool {
            NSArray *library = cached_ir(@"same", ^NSArray *{
                atomic_fetch_add(&made, 1);
                usleep(3000);
                return one;
            });
            if (library != one) atomic_fetch_add(&bad, 1);
        }
    });
    REQUIRE(made == 1 && bad == 0);
    REQUIRE(!cached_ir(@"retry", ^NSArray *{return nil;}));
    NSArray *other = cached_ir(@"retry", ^NSArray *{
        return cached_ir(@"distinct", ^NSArray *{return @[@"independent"];});
    });
    REQUIRE([other.firstObject isEqual:@"independent"]);
    REQUIRE(cached_ir(@"retry", ^NSArray *{return nil;}) == other);
    REQUIRE(cached_ir(@"same", ^NSArray *{return nil;}) == one);
    __block int ran = 0;
    fail_create = 1;
    REQUIRE(on_big_stack(^{ran++;}) == EAGAIN && ran == 0);
    fail_create = 0;
    REQUIRE(on_big_stack(^{ran++;}) == 0 && ran == 1);
    puts("IR conversion sharing, failure retry, independent keys and stack launch passed");
} }
OBJC
} >"$tmp/cache.m"
/usr/bin/clang -O2 -fobjc-arc -fblocks -framework Foundation "$tmp/cache.m" -o "$tmp/cache"
"$tmp/cache"
