#!/bin/sh
# Drive the bridge's actual sizing predicate with synthetic command words.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    echo '#include <assert.h>'
    echo '#include <stdint.h>'
    echo 'typedef uint64_t u64;'
    echo 'enum {'
    sed -n '/^    K_DISPATCH = 1,/,/^};/p' "$src"
    sed -n '/^\/\/ CULL_CUT_BEGIN/,/^\/\/ CULL_CUT_END/p' "$src"
    cat <<'C'
int main(void) {
    const u64 target = 11;
    u64 args[17] = { [1] = 2, [5] = 1, [9] = target };
    u64 direct[12] = { [1] = target, [6] = 1, [7] = 1, [8] = 1 };
    u64 ordinary[12] = { [1] = 42, [6] = 1, [7] = 1, [8] = 1 };
    struct cull_scan s = {0};
    // A fresh buffer, even with leading barriers, never emits an empty prefix.
    assert(!cut_before_cull(&s, 0, K_BARRIER, 1, target));
    assert(!cut_before_cull(&s, args, K_INDIRECT, 17, target));
    assert(!cut_before_cull(&s, args, K_INDIRECT, 17, target));
    // A new producer needs one cut. Rescan its consumer at the head of the suffix.
    assert(!cut_before_cull(&s, ordinary, K_DISPATCH, 12, target));
    assert(!cut_before_cull(&s, 0, K_BARRIER, 1, target));
    assert(cut_before_cull(&s, direct, K_DISPATCH, 12, target));
    assert(!cut_before_cull(&s, 0, K_DISPATCH, 11, target));
    for (int i = 6; i <= 8; i++) {
        direct[i] = 0;
        assert(!cut_before_cull(&s, direct, K_DISPATCH, 12, target));
        direct[i] = 1;
    }
    assert(cut_before_cull(&s, args, K_INDIRECT, 17, target));
    s = (struct cull_scan){0};
    assert(!cut_before_cull(&s, direct, K_DISPATCH, 12, target));
    assert(!cut_before_cull(&s, args, K_INDIRECT, 17, target));
    assert(!cut_before_cull(&s, 0, K_PASS, 1, target));
    assert(!cut_before_cull(&s, direct, K_DISPATCH, 12, target));
    assert(!cut_before_cull(&s, args, K_INDIRECT, 17, target));
    assert(!cut_before_cull(&s, 0, K_END_PASS, 1, target));
    assert(cut_before_cull(&s, args, K_INDIRECT, 17, target));
    // No match on another pipeline, a malformed record, draw, mesh or empty dispatch.
    assert(!cut_before_cull(&s, args, K_INDIRECT, 17, 12));
    assert(!cut_before_cull(&s, 0, K_INDIRECT, 16, target));
    for (int kind = 0; kind <= 5; kind++) {
        args[1] = kind;
        assert(cut_before_cull(&s, args, K_INDIRECT, 17, target) == (kind == 2));
    }
    args[1] = 2; args[5] = 0;
    assert(!cut_before_cull(&s, args, K_INDIRECT, 17, target));
    return 0;
}
C
} | cc -std=c11 -Wall -Wextra -Werror -x c -o "$tmp/cull-cut" -
"$tmp/cull-cut"
echo 'cull-cut checks passed'
