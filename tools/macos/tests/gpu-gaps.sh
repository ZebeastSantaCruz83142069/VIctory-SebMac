#!/bin/sh
# Check optional GPU gap accounting with synthetic counter values only.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    echo '#include <assert.h>'
    echo '#include <math.h>'
    echo '#include <stdint.h>'
    echo 'typedef unsigned long long u64;'
    sed -n '/^enum { ENC_TITLE,/p; /^struct gt_rec {/p; /^\/\/ GT_GAP_BEGIN/,/^\/\/ GT_GAP_END/p' "$src"
    cat <<'C'
int main(void) {
    struct gt_rec next = { .cause = ENC_CLEAR_UAV };
    assert(gt_gap_bucket(&next, 0) == ENC_CLEAR_UAV);
    next.after_metalfx = 1;
    assert(gt_gap_bucket(&next, 0) == GT_GAP_FX);
    assert(gt_gap_bucket(&next, 1) == GT_GAP_UNSAMPLED);
    next = (struct gt_rec){ .kind = 1 };
    assert(gt_gap_bucket(&next, 0) == ENC_CAUSES);
    next.kind = 2;
    assert(gt_gap_bucket(&next, 0) == ENC_CAUSES + 1);

    assert(gt_span_ms(5, 5, 1, 1) == 0);
    assert(gt_span_ms(5, 500005, 2, 1) == 1);
    assert(gt_span_ms(5, 3400000005ull, 1, 3450) == 3400);
    assert(gt_span_ms(5, 3400000005ull, 1, 100) < 0);
    assert(gt_span_ms(0, 10, 1, 1) < 0);
    assert(gt_span_ms(5, ~0ull, 1, 1) < 0);
    assert(gt_span_ms(10, 5, 1, 1) < 0);
    assert(gt_span_ms(5, 10, NAN, 1) < 0);
    assert(gt_span_ms(5, 10, 1, INFINITY) < 0);
    assert(gt_span_ms(5, 10, 1, 0) < 0);
    return 0;
}
C
} | cc -std=c11 -Wall -Wextra -Werror -x c -o "$tmp/gpu-gaps" -
"$tmp/gpu-gaps"
echo 'GPU gap checks passed'
