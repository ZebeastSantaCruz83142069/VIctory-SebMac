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
    echo '#include <stdlib.h>'
    sed -n '/^static int fw_overlay_mode(/,/^}$/p' "$src"
    echo 'typedef unsigned long long u64;'
    sed -n '/^static double fg_five\[5\]/,/^}$/p' "$src"
    sed -n '/^\/\/ UPSCALE_HISTORY_BEGIN/,/^\/\/ UPSCALE_HISTORY_END/p' "$src"
    sed -n '/^#define FG_SLOTS /p; /^\/\/ FG_SLOT_BEGIN/,/^\/\/ FG_SLOT_END/p' "$src"
    sed -n '/^\/\/ FG_WAIT_BEGIN/,/^\/\/ FG_WAIT_END/p' "$src"
    sed -n '/^struct fg_inputs {/p' "$src"
    sed -n '/^static int fg_pair_reset(/,/^}$/p; /^static int fw_pair(/,/^}$/p' "$src"
    echo 'static struct fg_inputs fg_pin; static int fg_road_slot, fg_mfx_last; static struct upscale_history up_previous; static u64 wires_drawn, wires_depth;'
    sed -n '/^\/\/ LIGHT_HISTORY_BEGIN/,/^\/\/ LIGHT_HISTORY_END/p' "$src"
    sed -n '/^static void reset_temporal_locked(void)$/,/^}$/p' "$src"
    sed -n '/^static void missing_picture_locked(void)$/,/^}$/p' "$src"
    sed -n '/^static int fg_motion_grid(/,/^}$/p' "$src"
    sed -n '/^static int upscale_fits(/,/^}$/p' "$src"
    sed -n '/^static int temporal_inputs_fit(/,/^}$/p' "$src"
    sed -n '/^static int fg_camera_planes(/,/^}$/p' "$src"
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

    // Missing present, changed HUD, absent motion and a camera cut.
    // A skipped transition still marks the old motion for the next pair.
    for (int reason = 0; reason < 4; ++reason) {
        struct fg_inputs before = {.valid = reason != 2};
        struct fg_inputs a = {.valid = 1, .reset = reason == 3};
        struct fg_inputs b = {.valid = 1}, c = {.valid = 1};
        assert(fg_pair_reset(2, &a, reason == 0 ? NULL : &before, reason == 1));
        assert(a.reset && a.valid);
        assert(!fg_pair_reset(2, &b, &a, 0));
        assert(a.reset && !b.reset);
        assert(!fg_pair_reset(2, &c, &b, 0) && !c.reset);
    }
    struct fg_inputs mfx = {.valid = 1};
    assert(fg_pair_reset(3, &mfx, NULL, 0) && !mfx.reset);

    // Match the real MVFG cadence, including the newest interval.
    const double gaps[5]={0.061,0.059,0.060,0.058,0.150};
    memcpy(fg_five, gaps, sizeof gaps);
    assert(fg_middle()==0.060 && fg_five[4]==0.150);
    assert(fg_gap_reset(2,1,fg_five[4],fg_middle()));
    assert(!fg_gap_reset(2,0,0.150,0.060));
    assert(!fg_gap_reset(1,1,0.150,0.060));
    assert(!fg_gap_reset(3,1,0.150,0.060));
    assert(!fg_gap_reset(2,1,0.095,0.030));
    assert(fg_gap_reset(2,1,0.096,0.030));
    // The old moving average can still be in the fast-frame range here.
    const double slowed=0.030*.85+0.096*.15;
    assert(fg_short(slowed,0.040,1) && !fg_short(slowed*.85+0.068*.15,0.040,1));
    assert(!fg_gap_reset(2,1,0.060*2.2,0.060));
    assert(!fg_gap_reset(2,1,0.150,0.0));
    assert(!fg_gap_reset(2,1,0.150,NAN));
    // The next healthy pair is immediately eligible. Sustained slow
    // frames also keep generating once they are the usual cadence.
    fg_five[4]=0.062;
    assert(!fg_gap_reset(2,1,fg_five[4],fg_middle()));
    fg_five[2]=fg_five[3]=fg_five[4]=0.150;
    assert(!fg_gap_reset(2,1,fg_five[4],fg_middle()));

    uint32_t c[20] = {1280,720,1920,1080};
    uint32_t planes[2];
    assert(!fg_camera_planes(c,NULL));
    for(int reverse=0;reverse<2;reverse++) {
        c[16+reverse]=0x3e19999a; // 0.15
        c[17-reverse]=0x461c4000; // 10000
        assert(fg_camera_planes(c,planes) && !memcmp(planes,c+16,sizeof planes));
        c[17-reverse]=0;
        assert(fg_camera_planes(c,planes) && planes[reverse]==0x3e19999a && planes[1-reverse]==0x4b800000);
        c[17-reverse]=0x7f800000;
        assert(fg_camera_planes(c,planes) && planes[reverse]==0x3e19999a && planes[1-reverse]==0x4b800000);
        c[17-reverse]=0x7fc01234;
        assert(!fg_camera_planes(c,NULL));
        c[17-reverse]=0xff800000;
        assert(!fg_camera_planes(c,NULL));
    }
    c[16]=0x461c4000; c[17]=0x3e19999a; c[18]=0x7fc01234;
    assert(!fg_camera_planes(c,NULL));
    c[18]=0;
    assert(fg_motion_grid(c,1280,720) && fg_motion_grid(c,1920,1080)); // padded render grid
    assert(!fg_motion_grid(c,1279,720) && !fg_motion_grid(c,1280,719));
    c[6] = c[7] = c[9] = 0x3f800000u;
    assert(upscale_fits(c,1280,720,1920,1080));
    assert(!upscale_fits(c,1200,720,1920,1080) && !upscale_fits(c,1280,720,1920,1079));
    assert(temporal_inputs_fit(c,1280,720,1280,720));
    assert(!temporal_inputs_fit(c,1279,720,1280,720) && !temporal_inputs_fit(c,1280,719,1280,720));
    for (int k = 4; k <= 9; k++) {
        if (k == 8) continue;
        uint32_t good = c[k];
        c[k] = 0x7fc01234u;
        assert(!temporal_inputs_fit(c,1280,720,1280,720));
        c[k] = 0xff800000u;
        assert(!temporal_inputs_fit(c,1280,720,1280,720));
        c[k] = 0x80000000u;
        assert(temporal_inputs_fit(c,1280,720,1280,720) == (k < 6));
        c[k] = good;
    }
    c[8] = 16u | 2u;
    assert(!temporal_inputs_fit(c,1280,720,1920,1080));
    assert(temporal_inputs_fit(c,1280,720,1280,720));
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
    assert(upscale_discontinuity(&h, 1, 40, 1, scaler, 0, 10, 11) == 2u);
    assert(!upscale_discontinuity(&h, 2, 40, 1, scaler, 0, 10, 11));
    assert(!upscale_discontinuity(&h, 500000001, 41, 1, scaler, 0, 10, 11));
    assert(upscale_discontinuity(&h, 1000000001, 42, 1, scaler, 0, 10, 11) == 32u);
    assert(!upscale_discontinuity(&h, 1000000002, 43, 1, scaler, 0, 10, 11));
    assert(upscale_discontinuity(&h, 1000000003, 45, 1, scaler, 0, 10, 11) == 16u);
    assert(upscale_discontinuity(&h, 1000000004, 46, 2, scaler, 0, 10, 11) == 4u);
    assert(upscale_discontinuity(&h, 1000000005, 47, 2, scaler+1, 0, 10, 11) == 8u);
    assert(upscale_discontinuity(&h, 1000000006, 48, 2, scaler+1, 1, 10, 11) == 1u);
    assert(upscale_discontinuity(&h, 1000000007, 49, 2ull | (2ull << 32), scaler+1, 0, 10, 11) == 4u);
    assert(upscale_discontinuity(&h, 1000000008, 50, 2ull | (2ull << 32), scaler+1, 0, 12, 11) == 64u);
    assert(upscale_discontinuity(&h, 1000000009, 51, 2ull | (2ull << 32), scaler+1, 0, 12, 13) == 64u);
    assert(!upscale_discontinuity(&h, 1000000010, 52, 2ull | (2ull << 32), scaler+1, 0, 12, 13));
    assert(fw_overlay_mode(NULL,NULL,NULL,NULL)==2);
    assert(fw_overlay_mode("1","1","4","0.85")==2);
    assert(fw_overlay_mode(" 0 ","1","4","0.85")==0);
    assert(fw_overlay_mode("1","-1","4","0.85")==0);
    assert(fw_overlay_mode("1","0","4","0.85")==0);
    assert(fw_overlay_mode("1","1","4","0")==0);
    assert(fw_overlay_mode("1","1","8","0.85")==1);
    assert(fw_overlay_mode("1","1","16","0.85")==1);
    // Physical frames must be adjacent and match the captured layer.
    struct fg_inputs wa={.valid=1,.inverted=1,.wire_serial=11,.wire_size=1920ull|(1080ull<<32),.rsz={1280,720}};
    struct fg_inputs wb=wa; wb.wire_serial++;
    assert(fw_pair(&wa,&wb,12,1920,1080));
    assert(!fw_pair(&wa,&wb,13,1920,1080) && !fw_pair(&wa,&wb,12,1280,720));
    wb.reset=1; assert(!fw_pair(&wa,&wb,12,1920,1080)); wb.reset=0;
    wa.reset=1; assert(!fw_pair(&wa,&wb,12,1920,1080)); wa.reset=0;
    wb.inverted=0; assert(!fw_pair(&wa,&wb,12,1920,1080)); wb.inverted=1;
    wa.rsz[1]=wb.rsz[1]=0; assert(!fw_pair(&wa,&wb,12,1920,1080)); wa.rsz[1]=wb.rsz[1]=720;
    wa.wire_serial=0; assert(!fw_pair(&wa,&wb,12,1920,1080)); wa.wire_serial=11;
    wb.rsz[0]++; assert(!fw_pair(&wa,&wb,12,1920,1080)); wb.rsz[0]--;
    wb.planes[1]=.15f; assert(!fw_pair(&wa,&wb,12,1920,1080));
    // Even an upscale immediately before an empty present cannot seed the next pair.
    fg_pin.valid = fg_pin.reset = 1; fg_road_slot = 1; fg_mfx_last = 2;
    fg_pin.wire_serial = fg_pin.wire_size = fg_pin.wire_target = 99;
    up_previous = h;
    wires_drawn = 17; wires_depth = 19;
    reset_temporal_locked();
    assert(wires_drawn == 17 && wires_depth == 19);
    assert(!fg_pin.wire_serial && !fg_pin.wire_size && !fg_pin.wire_target);
    assert(!fg_pin.valid && !up_previous.at_ns && fg_road_slot == -1 && fg_mfx_last == -1);
    fg_pin.valid = fg_pin.reset = 1; fg_road_slot = 1; fg_mfx_last = 2;
    fg_pin.wire_serial = fg_pin.wire_size = fg_pin.wire_target = 99;
    up_previous = h;
    assert(!ambient_ready(5,0) && !ambient_ready(6,0));
    ambient_gather_done(1);
    assert(ambient_ready(4,1) && ambient_ready(5,0) && ambient_ready(6,0) && light_last.depth);
    light_last.now = 1;
    assert(ambient_ready(4,0) && !light_last.now && !light_last.depth);
    assert(!ambient_ready(5,0) && !ambient_ready(6,0));
    // A flat fill stays invalid across lists until another gather.
    assert(ambient_ready(0,0) && ambient_ready(4,1) && !ambient_ready(6,0));
    ambient_gather_done(0);
    assert(ambient_ready(5,0) && ambient_ready(6,0) && !light_last.depth);
    // Age at title presents, never at recording or display cadence.
    ambient_presented();
    assert(ambient_ready(5,0) && ambient_ready(6,0));
    assert(ambient_ready(0,0) && ambient_ready(1,0));
    ambient_presented();
    assert(!ambient_ready(5,0) && !ambient_ready(6,0));
    ambient_gather_done(1);
    ambient_presented();
    ambient_gather_done(1);
    ambient_presented();
    assert(ambient_ready(6,0) && light_last.depth);
    // VICTORY_METAL_LIGHT_EVERY can hold the immediately preceding
    // estimate on purpose. A further empty picture still expires it.
    light_last.now = 1;
    assert(ambient_ready(4,1));
    light_last.now = 0;
    ambient_presented();
    assert(ambient_ready(6,0) && light_last.depth);
    ambient_presented();
    assert(!ambient_ready(6,0) && !light_last.depth);
    ambient_gather_done(1);
    missing_picture_locked();
    assert(!ambient_ready(5,0) && !ambient_ready(6,0));
    assert(!wires_drawn && !wires_depth);
    assert(!fg_pin.wire_serial && !fg_pin.wire_size && !fg_pin.wire_target);
    assert(!fg_pin.valid && !fg_pin.reset && fg_road_slot == -1 && fg_mfx_last == -1);
    assert(upscale_discontinuity(&up_previous, 1000000011, 53, 2ull | (2ull << 32), scaler+1, 0, 12, 13));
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
    // Frames that wait for the display thread, oldest first. Whatever the title, that thread and the GPU do in between, a
    // frame is never written over one that waits, is being shown or is still drawn from, and there is a slot for each.
    for (int limit = 1; limit <= FG_WAITING; ++limit) {
        unsigned dice = 1;
        int last = -1, before = -1, held = -1, drawing = -1;
        u64 seq = 0, begun = 0, left_out = 0;
        for (int i = 0; i < FG_SLOTS; ++i) atomic_store(&readers[i], 0);
        fg_waiting_n = 0;
        for (int i = 0; i < 300000; ++i) {
            dice = dice * 1103515245u + 12345u;
            const unsigned who = dice >> 16 & 3;
            if (who < 2) { // the title has a frame, now and then (a cut) without the one before it
                const int w = fg_write_slot(last, before, readers);
                assert(w >= 0 && w != held && w != drawing);
                for (int k = 0; k < fg_waiting_n; ++k) assert(w != fg_waiting[k].slot);
                before = dice >> 18 & 15 ? last : -1;
                last = w;
                const struct fg_frame f = { .seq = ++seq, .slot = w, .previous = before, .generated = 1, .order = limit > 1,
                                            .dt = 0, .middle = 0, .put = 0 };
                fg_wait_put(f, limit, readers);
                assert(fg_waiting_n >= 1 && fg_waiting_n <= limit);
            } else if (who == 2 && fg_waiting_n) { // the display thread begins with the next; the last one may still be drawn
                const struct fg_frame f = fg_wait_take();
                assert(f.seq > begun && f.seq + (u64)limit > seq && atomic_load(&readers[f.slot]) > 0);
                left_out += f.seq - begun - 1;
                begun = f.seq;
                if (drawing >= 0) atomic_fetch_sub(&readers[drawing], 1);
                drawing = held;
                held = f.slot;
            } else if (who == 3 && drawing >= 0) { // the GPU has drawn it
                atomic_fetch_sub(&readers[drawing], 1);
                drawing = -1;
            }
        }
        assert(begun > 50000 && left_out > 0);
        int pins = 0;
        for (int i = 0; i < FG_SLOTS; ++i) pins += atomic_load(&readers[i]);
        assert(pins == fg_waiting_n + (held >= 0) + (drawing >= 0));
    }
    return 0;
}
C
} | cc -std=c11 -Wall -Wextra -Werror -x c -o "$tmp/fg-slots" -
"$tmp/fg-slots"
echo 'Frame slot checks passed'
