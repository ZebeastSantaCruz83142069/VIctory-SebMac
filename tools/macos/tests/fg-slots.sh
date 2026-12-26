#!/bin/sh
# Exercise the shipping ring selector without a display, Wine or Metal.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    echo '#include <assert.h>'
    echo '#include <math.h>'
    sed -n '/^\/\/ FG_LIMIT_BEGIN/,/^\/\/ FG_LIMIT_END/p' "$src"
    echo '#include <stdatomic.h>'
    echo '#include <stdint.h>'
    echo '#include <string.h>'
    echo 'typedef unsigned long long u64;'
    sed -n '/^\/\/ UPSCALE_HISTORY_BEGIN/,/^\/\/ UPSCALE_HISTORY_END/p' "$src"
    sed -n '/^#define FG_SLOTS /p; /^\/\/ FG_SLOT_BEGIN/,/^\/\/ FG_SLOT_END/p' "$src"
    sed -n '/^struct fg_inputs {/p' "$src"
    echo 'static struct fg_inputs fg_pin; static int fg_road_slot, fg_mfx_last; static struct upscale_history up_previous;'
    sed -n '/^static void missing_picture_locked(void)$/,/^}$/p' "$src"
    sed -n '/^static int fg_motion_grid(/,/^}$/p' "$src"
    cat <<'C'
int main(void) {
    const double limit = fg_least(120, 0);
    assert(fabs(limit - 0.020) < 1e-9);
    assert(fabs(fg_least(60, 0) - 0.040) < 1e-9);
    assert(fg_least(120, 60) == fg_least(60, 0));
    assert(fg_least(0, 0) == fg_least(NAN, 0));
    assert(fg_least(4800, 0) == fg_least(60, 0));
    assert(fg_least(120, 1) == limit && fg_least(120, 240) == limit);
    assert(!fg_short(0.030, limit, 0) && fg_short(0.030, fg_least(60, 0), 0));
    int brief = fg_short(limit, limit, 0);
    assert(brief);
    for (int i=0; i<120; ++i) {
        brief = fg_short(i%2 ? 0.021 : 0.019, limit, brief);
        assert(brief);
    }
    assert(!fg_short(0.0221, limit, brief));
    assert(!fg_short(0.021, limit, 0));

    uint32_t c[20] = {1280,720,1920,1080};
    assert(fg_motion_grid(c,1280,720) && fg_motion_grid(c,1920,1080)); // padded render grid
    assert(!fg_motion_grid(c,1279,720) && !fg_motion_grid(c,1280,719));
    c[8] = 16u | 2u;
    assert(!fg_motion_grid(c,1920,1080) && !fg_motion_grid(c,2048,1152));
    assert(fg_motion_grid(c,1280,720)); // no display grid in this texture
    c[2] = 1280;
    assert(!fg_motion_grid(c,1280,1080));
    c[3] = 720;
    assert(fg_motion_grid(c,1280,720) && fg_motion_grid(c,1920,1080));
    c[1] = 0;
    assert(!fg_motion_grid(c,1280,720));
    struct upscale_history h = {0};
    char scaler[2];
    assert(upscale_discontinuity(&h, 1, 40, 1, scaler, 0));
    assert(!upscale_discontinuity(&h, 2, 40, 1, scaler, 0));
    assert(!upscale_discontinuity(&h, 500000001, 41, 1, scaler, 0));
    assert(upscale_discontinuity(&h, 1000000001, 42, 1, scaler, 0));
    assert(!upscale_discontinuity(&h, 1000000002, 43, 1, scaler, 0));
    assert(upscale_discontinuity(&h, 1000000003, 45, 1, scaler, 0));
    assert(upscale_discontinuity(&h, 1000000004, 46, 2, scaler, 0));
    assert(upscale_discontinuity(&h, 1000000005, 47, 2, scaler+1, 0));
    assert(upscale_discontinuity(&h, 1000000006, 48, 2, scaler+1, 1));
    assert(upscale_discontinuity(&h, 1000000007, 49, 2ull | (2ull << 32), scaler+1, 0));
    // Even an upscale immediately before an empty present cannot seed the next pair.
    fg_pin.valid = fg_pin.reset = 1; fg_road_slot = 1; fg_mfx_last = 2;
    up_previous = h;
    missing_picture_locked();
    assert(!fg_pin.valid && !fg_pin.reset && fg_road_slot == -1 && fg_mfx_last == -1);
    assert(upscale_discontinuity(&up_previous, 1000000008, 50, 2ull | (2ull << 32), scaler+1, 0));
    _Atomic int readers[FG_SLOTS];
    for (int l = -1; l < FG_SLOTS; ++l) {
        for (int p = -1; p < FG_SLOTS; ++p) {
            for (unsigned mask = 0; mask < (1u << FG_SLOTS); ++mask) {
                int usable = 0;
                for (int i = 0; i < FG_SLOTS; ++i) {
                    atomic_store(&readers[i], (mask >> i & 1) ? 2 : 0);
                    usable += i != l && i != p && !atomic_load(&readers[i]);
                }
                int w = fg_write_slot(l, p, readers);
                if (!usable) assert(w == -1);
                else {
                    assert(w >= 0 && w < FG_SLOTS && w != p && w != l);
                    assert(atomic_load(&readers[w]) == 0);
                }
            }
        }
    }
    // Two display commands reference the same slot. Only the second
    // completion makes the texture reusable.
    for (int i = 0; i < FG_SLOTS; ++i) atomic_store(&readers[i], 2);
    atomic_fetch_sub(&readers[3], 1);
    assert(fg_write_slot(0, 1, readers) == -1);
    atomic_fetch_sub(&readers[3], 1);
    assert(fg_write_slot(0, 1, readers) == 3);
    return 0;
}
C
} | cc -std=c11 -Wall -Wextra -Werror -x c -o "$tmp/fg-slots" -
"$tmp/fg-slots"
echo 'Frame slot checks passed'
