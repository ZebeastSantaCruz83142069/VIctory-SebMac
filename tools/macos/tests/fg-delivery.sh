#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Drive the bridge's real display callbacks with a deterministic clock. No window or GPU needed.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'C'
#include <math.h>
#include <os/lock.h>
#include <stdio.h>
typedef unsigned long long u64;
static u64 now = 1;
static u64 now_ns(void) { return now; }
C
    sed -n '/^static os_unfair_lock fg_pace_lock =/,/^}$/p; /^static void fg_presented(/,/^}$/p' "$src"
    cat <<'C'
int main(void) {
    fg_delivery_report();
    fg_presented(0, 0, 1.00);
    fg_presented(1, 1, 1.02);
    fg_presented(0, 1, 1.14);
    fg_presented(1, 1, 1.09); // a delayed callback must not move the clock backwards
    fg_presented(0, 0, 0.0);
    fg_presented(1, 1, NAN);
    fg_presented(0, 1, 1.21);
    now += 5000000000ull;
    fg_delivery_report();
    fg_presented(1, 1, 1.31); // starts in the last window
    fg_presented(0, 1, 1.35);
    now += 5000000000ull;
    fg_delivery_report();
    now += 5000000000ull; // no callbacks
    fg_delivery_report();
    return 0;
}
C
} | xcrun clang -Wall -Wextra -Werror -x c - -o "$tmp/show"
"$tmp/show" 2>"$tmp/report"
cat >"$tmp/expected" <<'END'
victory_metal: delivery 5.000 s: real 3 generated 2 unshown 2 gaps90 1 visible_fps 1.00 longest_ms 120.00
victory_metal: zero display timestamps unpaired 1 paired 0 generated 1
victory_metal: delivery 5.000 s: real 1 generated 1 unshown 0 gaps90 1 visible_fps 0.40 longest_ms 100.00
victory_metal: delivery 5.000 s: real 0 generated 0 unshown 0 gaps90 0 visible_fps 0.00 longest_ms 0.00
END
diff -u "$tmp/expected" "$tmp/report"
echo "Display gap counters and window boundaries passed."
