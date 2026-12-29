#!/bin/sh
# Drive the actual pass-merging predicate on depth and stencil transitions.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    echo '#include <assert.h>'
    echo '#include <stdint.h>'
    echo '#include <stdatomic.h>'
    echo 'typedef uint64_t u64;'
    echo 'enum {'
    sed -n '/^    K_DISPATCH = 1,/,/^};/p' "$src"
    sed -n '/^static const u64 K_PASS_DEPTH_READ_ONLY =/p; /^static const u64 K_PASS_WIRES =/p' "$src"
    sed -n '/^static int bpx_same_targets(.*clear)$/,/^}/p' "$src"
    echo 'static _Atomic u64 mp_depth, mp_store, mp_state, mp_prep;'
    sed -n '/^static int mp_continues(/,/^}/p' "$src"
    cat <<'C'
int main(void)
{
    // An encoder followed by a barrier and a pass using the same slices.
    u64 cur[52] = {0}, words[55] = {0};
    words[0] = K_BARRIER | (1ull << 16);
    words[1] = K_PASS | (53ull << 16);
    words[54] = K_END_PASS | (1ull << 16);
    u64 *next = words + 2;
    next[40] = cur[40] = next[44] = cur[44] = 9;
    next[48] = next[49] = cur[48] = cur[49] = 64;
    next[50] = next[51] = cur[50] = cur[51] = 1;
    next[42] = K_PASS_WIRES;
    assert(!mp_continues(words, 55, 0, cur, 0, 0, 2, 0));
    next[42] = 0; cur[42] = K_PASS_WIRES;
    assert(!mp_continues(words, 55, 0, cur, 0, 0, 2, 0));
    for (unsigned a = 0; a < 4; a++) for (unsigned b = 0; b < 4; b++) {
        cur[42] = (a & 1 ? K_PASS_DEPTH_READ_ONLY : 0) | (1ull << 17);
        cur[46] = a & 2 ? K_PASS_DEPTH_READ_ONLY : 0;
        next[42] = b & 1 ? K_PASS_DEPTH_READ_ONLY : 0;
        next[46] = b & 2 ? K_PASS_DEPTH_READ_ONLY : 0;
        // Moving to read-only needs the previous store. Moving away from
        // read-only can still merge if the other aspect stays writable.
        assert(mp_continues(words, 55, 0, cur, 0, 0, 1, 0) == ((b & ~a) == 0));
        assert(mp_continues(words, 55, 0, cur, 0, 0, 2, 0));
        next[46] |= 1;
        assert(!mp_continues(words, 55, 0, cur, 0, 0, 2, 0));
    }
    return 0;
}
C
} | cc -std=c11 -Wall -Wextra -Werror -x c -o "$tmp/merge-aspects" -
"$tmp/merge-aspects"
echo 'all 16 depth and stencil transitions, 32 controls and two wire boundaries passed'
