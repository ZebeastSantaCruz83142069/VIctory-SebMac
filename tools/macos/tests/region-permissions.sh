#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Exercise the routines that the bridge compiles, on this process's own mappings.
set -eu
if [ "$(uname -s)" != Darwin ]; then
    echo "Mach region tests skipped outside macOS"
    exit 0
fi
src=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -f "$tmp/check" "$tmp/check.c"; rmdir "$tmp"' EXIT
{
    cat <<'C'
#include <assert.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
typedef uint64_t u64;
typedef int NTSTATUS;
C
    sed -n '/^\/\/ BEGIN region permissions$/,/^\/\/ END region permissions$/p' "$src/metal-bridge.sh"
    sed -n '/^struct memory_writable_args /,/^}/p' "$src/metal-bridge-mach.sh"
    cat <<'C'
static void compare(mach_vm_address_t at)
{
    mach_vm_address_t left = at, right = at;
    mach_vm_size_t a = 0, b = 0;
    natural_t d1 = 0, d2 = 0;
    struct region_access got;
    vm_region_submap_info_data_64_t full;
    mach_msg_type_number_t count = VM_REGION_SUBMAP_INFO_COUNT_64;
    kern_return_t one = region_permissions(&left, &a, &d1, &got);
    kern_return_t two = mach_vm_region_recurse(mach_task_self(), &right, &b, &d2,
                                               (vm_region_recurse_info_t)&full, &count);
    assert(one == two);
    if (one != KERN_SUCCESS) return;
    assert(left == right && a == b && d1 == d2);
    assert(got.protection == full.protection && got.max_protection == full.max_protection);
    assert(got.user_tag == full.user_tag && got.is_submap == full.is_submap);
}
static void check(u64 at, u64 length, u64 answer, u64 tag)
{
    struct memory_writable_args request = {at, length, 99, 99};
    assert(memory_writable(&request) == 0 && request.answer == answer && request.tag == tag);
}

int main(int argc, char **argv)
{
    assert(argc == 2 && vm_region_short_on() == atoi(argv[1]));
    const mach_vm_size_t p = getpagesize(), n = 64 * p;
    mach_vm_address_t base = 0, tagged = 0;
    assert(mach_vm_allocate(mach_task_self(), &base, n, VM_FLAGS_ANYWHERE) == KERN_SUCCESS);
    check(base, 0, 1, 0);
    check(base, n, 1, 0);
    check(UINT64_MAX - 1, 4, 0, 0);
    assert(mach_vm_protect(mach_task_self(), base + 8*p, 4*p, FALSE, VM_PROT_READ) == KERN_SUCCESS);
    assert(mach_vm_protect(mach_task_self(), base + 16*p, 4*p, FALSE, VM_PROT_NONE) == KERN_SUCCESS);
    assert(mach_vm_deallocate(mach_task_self(), base + 24*p, 4*p) == KERN_SUCCESS);
    check(base, 8*p, 1, 0);
    check(base, 8*p + 1, 0, 0);
    check(base + 8*p, 1, 0, 0);
    check(base + 12*p, 4*p, 1, 0);
    check(base + 16*p, p, 0, 0);
    check(base + 24*p - 1, 2, 0, 0);
    check(base + 25*p, 1, 0, 0);
    check(base + 28*p, n - 28*p, 1, 0);
    for (mach_vm_size_t off = 0; off < n; off += p) compare(base + off);
    assert(mach_vm_deallocate(mach_task_self(), base, 24*p) == KERN_SUCCESS);
    assert(mach_vm_deallocate(mach_task_self(), base + 28*p, n - 28*p) == KERN_SUCCESS);
    assert(mach_vm_allocate(mach_task_self(), &tagged, p, VM_FLAGS_ANYWHERE | VM_MAKE_TAG(241)) == KERN_SUCCESS);
    compare(tagged);
    check(tagged, 1, 2, 241);
    assert(mach_vm_deallocate(mach_task_self(), tagged, p) == KERN_SUCCESS);
    return 0;
}
C
} > "$tmp/check.c"
# ARCH=x86_64 exercises Rosetta on Apple silicon with Rosetta installed.
xcrun clang -arch "${ARCH:-$(uname -m)}" -std=gnu11 -O2 -Wall -Wextra -Werror "$tmp/check.c" -o "$tmp/check"
VICTORY_VM_REGION_SHORT=0 "$tmp/check" 0
VICTORY_VM_REGION_SHORT=1 "$tmp/check" 1
VICTORY_VM_REGION_SHORT=invalid "$tmp/check" 0
echo "Mach region permissions agree for writable, read-only, inaccessible, unmapped and tagged memory"
