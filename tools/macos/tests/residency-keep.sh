#!/bin/sh
# Pure timing checks for the bridge's opt-in residency refresh. No Metal needed.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    echo '#include <assert.h>'
    echo '#include <stdint.h>'
    echo '#include <stddef.h>'
    echo 'typedef uint64_t u64;'
    sed -n '/^\/\/ RES_KEEP_BEGIN/,/^\/\/ RES_KEEP_END/p' "$src"
    cat <<'C'
int main(void)
{
    assert(res_keep_interval(NULL) == 0);
    assert(res_keep_interval("") == 0);
    assert(res_keep_interval("0") == 0);
    assert(res_keep_interval("99") == 0);
    assert(res_keep_interval("100") == 100000000ull);
    assert(res_keep_interval("60000") == 60000000000ull);
    assert(res_keep_interval("60001") == 0);
    assert(res_keep_interval("4294967546") == 0);
    assert(res_keep_interval("-250") == 0);
    assert(res_keep_interval("250ms") == 0);
    u64 interval = res_keep_interval("250"), delay = 0, last = 1000000000ull;
    assert(interval == 250000000ull);
    assert(!res_keep_due(0, last + interval, last, 0, &delay) && delay == 0);
    assert(!res_keep_due(interval, last - 1, last, 0, &delay) && delay == interval);
    assert(!res_keep_due(interval, last + interval - 1, last, 0, &delay) && delay == 1);
    assert(res_keep_due(interval, last + interval, last, 0, &delay) && delay == interval);
    assert(!res_keep_due(interval, last + interval, last, 1, &delay) && delay == interval);
    // A normal request just before the timer fired postpones the refresh.
    assert(!res_keep_due(interval, last + interval, last + interval - 40, 0, &delay) && delay == interval - 40);
    // A prolonged sleep results in one request and another full wait.
    assert(res_keep_due(interval, last + 8 * interval, last, 0, &delay) && delay == interval);
    return 0;
}
C
} | cc -std=c11 -Wall -Wextra -Werror -x c -o "$tmp/residency" -
"$tmp/residency"
echo 'Residency refresh timing checks passed'
