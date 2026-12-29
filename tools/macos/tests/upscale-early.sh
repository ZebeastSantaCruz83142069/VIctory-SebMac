#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Exercise R7 early preparation and a normal request through the real bridge and MetalFX.
# Compare every packed pixel after the first history reset and after an explicit cut.
# Requires a Mac with MetalFX. No game, Wine, or saved data needed.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src="$here/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
sh "$here/bridge-body.sh" core > "$tmp/body.m"

# Only the temporary test translation unit gets these hooks. Hold an already
# completed warmup immediately before publication. A real descriptor change
# must finish even while the old worker is still held. Abort if a hook is lost.
awk '
    /^static id<MTLComputePipelineState> wire_resolve_compile\(/ {
        wire_controls++
        print "static int fixture_wire_refuse, fixture_wire_attempts;"
        print "static dispatch_semaphore_t fixture_wire_done;"
    }
    /\*pipelines = wire_sets\[attempt\];/ {
        wire_counts++
        print "        fixture_wire_attempts++;"
    }
    /if \(!pipelines\[i\]\) fprintf.*wire overlay resolve/ {
        wire_errors++
        print "            if (i == 1 && fixture_wire_refuse > attempt) pipelines[i] = nil;"
    }
    /const BOOL ready = wire_resolve_compile\(0, 0\)/ {
        wire_signal++
        print
        print "            dispatch_semaphore_signal(fixture_wire_done);"
        next
    }
    END { if (wire_controls != 1 || wire_counts != 1 || wire_errors != 1 || wire_signal != 1) exit 1 }
    /^static BOOL up_early;$/ {
        controls++
        print "static int fixture_force_fail, fixture_hold, fixture_history;"
        print "static int fixture_refuse, fixture_attempts;"
        print "static dispatch_semaphore_t fixture_enter, fixture_leave, fixture_done;"
    }
    /\*made = sets\[attempt\]\.made;/ {
        attempts++
        print
        print "        fixture_attempts++;"
        next
    }
    /if \(!made\[i\]\) fprintf.*upscaler/ {
        failures++
        print "            if (fixture_refuse > attempt) made[i] = nil;"
    }
    /int made = s && picture && warmed;/ {
        held++; publishing = 1
        print
        print "        if (early && fixture_force_fail) made = 0;"
        print "        if (early && fixture_hold) {"
        print "            dispatch_semaphore_signal(fixture_enter);"
        print "            if (dispatch_semaphore_wait(fixture_leave, dispatch_time(DISPATCH_TIME_NOW, 60000000000ull))) abort();"
        print "        }"
        next
    }
    publishing && /os_unfair_lock_unlock\(&up_lock\);/ {
        published++; publishing = 0
        print
        print "        if (early && fixture_hold) dispatch_semaphore_signal(fixture_done);"
        next
    }
    /us\.reset = history_cut;/ {
        reset++
        print "                    fixture_history = history_cut;"
    }
    { print }
    END { if (attempts != 1 || failures != 1 || controls != 1 || held != 1 || published != 1 || reset != 1) exit 1 }
' "$tmp/body.m" > "$tmp/test.m"
cat >> "$tmp/test.m" <<'C'
#include <assert.h>
#include <math.h>
#define HEADER(k, n) ((k) | ((u64)(n)<<16))
enum { W = 1280, H = 720, OW = 1920, OH = 1080 };
static id<MTLTexture> tex(MTLPixelFormat f, int w, int h, MTLTextureUsage u) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
    d.usage = u;
    d.storageMode = (f == MTLPixelFormatDepth32Float || f == MTLPixelFormatDepth32Float_Stencil8)
        ? MTLStorageModePrivate : MTLStorageModeShared;
    id<MTLTexture> t = [device newTextureWithDescriptor:d]; assert(t); make_resident(t); return t;
}
static id<MTLTexture> color, depth, motion, out;
static uint32_t c[20];
static u64 words[8];
static _Atomic u64 done, errors, ns;
static __fp16 px[W * H * 4];
static uint32_t packed_frame[OW * OH];

static void fixture_inputs(int mismatch) {
    color = tex(MTLPixelFormatRGBA16Float, W, H, MTLTextureUsageShaderRead);
    depth = tex(mismatch ? MTLPixelFormatDepth32Float : MTLPixelFormatDepth32Float_Stencil8, W, H,
                MTLTextureUsageShaderRead | MTLTextureUsageRenderTarget);
    motion = tex(MTLPixelFormatRG16Float, W, H, MTLTextureUsageShaderRead);
    out = tex(MTLPixelFormatR32Uint, OW, OH, MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite);
    id<MTLCommandBuffer> b = [[device newCommandQueue] commandBuffer];
    MTLRenderPassDescriptor *p = [MTLRenderPassDescriptor new];
    p.depthAttachment.texture = depth;
    p.depthAttachment.loadAction = MTLLoadActionClear; p.depthAttachment.clearDepth = 0.5;
    p.depthAttachment.storeAction = MTLStoreActionStore;
    if (!mismatch) {
        p.stencilAttachment.texture = depth;
        p.stencilAttachment.loadAction = MTLLoadActionClear; p.stencilAttachment.clearStencil = 0;
        p.stencilAttachment.storeAction = MTLStoreActionStore;
    }
    [[b renderCommandEncoderWithDescriptor:p] endEncoding]; [b commit]; [b waitUntilCompleted];
    assert(b.status == MTLCommandBufferStatusCompleted);
    static uint32_t zero[W * H];
    [motion replaceRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0 withBytes:zero bytesPerRow:W * 4];
    c[0] = W; c[1] = H; c[2] = OW; c[3] = OH; c[8] = 1 | 2 | 4; c[11] = 1;
    c[12] = W; c[13] = H; c[14] = OW; c[15] = OH;
    union { float f; uint32_t u; } v;
    v.f = 1; c[6] = c[7] = c[9] = c[18] = v.u; v.f = .65f; c[10] = v.u;
    v.f = .1f; c[16] = v.u; v.f = 1000; c[17] = v.u; v.f = 1000.f / 30; c[19] = v.u;
    u64 set[] = {HEADER(K_UPSCALE, 8), hand_out(color), hand_out(depth), hand_out(motion), 0, hand_out(out), (u64)c, sizeof c};
    memcpy(words, set, sizeof set);
}

// The two frames differ at every checkerboard square. Poison all output first.
static void fixture_frame(int phase, FILE *file, int expected) {
    for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) {
        __fp16 *p = px + 4 * (y * W + x);
        if (phase == 2) {
            p[0]=p[1]=p[2]=(x>=c[0] || y>=c[1]) ? 32 : .25f; p[3] = 1;
            continue;
        }
        p[0] = .2f + .35f * ((x / 16 + y / 16 + phase) & 1); p[1] = .1f + x * .5f / W; p[2] = .4f + y * .22f / H; p[3] = 1;
    }
    [color replaceRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0 withBytes:px bytesPerRow:W * 8];
    for (int i = 0; i < OW * OH; i++) packed_frame[i] = 0xdeadbeef;
    [out replaceRegion:MTLRegionMake2D(0, 0, OW, OH) mipmapLevel:0 withBytes:packed_frame bytesPerRow:OW * 4];
    fixture_history = -1;
    c[8] = 1 | 2 | 4 | (phase == 1 ? 8 : 0);
    struct submit_args s = { .stream = (u64)words, .words = 8 };
    submit(&s); assert(s.ok);
    struct wait_args w = { .serial = s.serial, .timeout_ms = 10000 };
    wait_serial(&w); assert(w.done >= s.serial && !atomic_load(&errors));
    assert(fixture_history == expected);
    [out getBytes:packed_frame bytesPerRow:OW * 4 fromRegion:MTLRegionMake2D(0, 0, OW, OH) mipmapLevel:0];
    if (fixture_refuse == 2) {
        for (int i = 0; i < OW * OH; i++) assert(packed_frame[i] == 0xdeadbeef);
        assert(!fg_pin.valid && fg_pin.reset && !up_previous.at_ns);
        assert(fg_road_slot == -1 && fg_mfx_last == -1);
        return;
    }
    int different = 0;
    for (int i = 0; i < OW * OH; i++) {
        assert(packed_frame[i] != 0xdeadbeef);
        different |= packed_frame[i] != packed_frame[0];
    }
    if (phase == 2) {
        assert(!different && !fg_pin.valid && fg_pin.reset);
        int red = packed_frame[0] & 511;
        assert(fabsf(ldexpf(red,(int)(packed_frame[0]>>27)-24) - .25f) < .002f);
        return;
    }
    assert(different);
    if (file) assert(fwrite(packed_frame, sizeof packed_frame, 1, file) == 1);
}

// State and object visibility must agree for every published ticket.
static void fixture_want_state(u64 ticket, int expected, int early) {
    u64 start = now_ns();
    for (;;) {
        os_unfair_lock_lock(&up_lock);
        u64 t = up_ticket; int s = up_state, flag = up_early;
        int scaler = up_scaler != nil, scratch = up_scratch != nil;
        os_unfair_lock_unlock(&up_lock);
        int tidy = atomic_load(&up_tidy_state);
        if (ticket != t || s == 3 || tidy == 3 || now_ns() - start > 45000000000ull) {
            fprintf(stderr, "upscale-early wanted ticket %llu state %d early %d, got %llu %d %d tidy %d\n",
                    ticket, expected, early, t, s, flag, tidy);
            abort();
        }
        if (s == expected && (s != 2 || tidy == 2)) {
            assert(flag == early && scaler == (s == 2) && scratch == (s == 2));
            return;
        }
        usleep(5000);
    }
}

static void fixture_request(void) {
    pthread_mutex_lock(&submit_lock);
    id<MTLTexture> scratch = nil;
    id<MTLFXTemporalScaler> s = upscale_scaler(color, depth, motion, out, c, &scratch);
    pthread_mutex_unlock(&submit_lock);
    assert(!s && !scratch);
}

// No work is in flight on the test queue. Exercise actual queue replacement.
static void fixture_recover(void) {
    pthread_mutex_lock(&submit_lock);
    id<MTLCommandQueue> q = queue;
    // These commands were encoded, but the retired queue may never run
    // them. None of its outputs may seed the next submission.
    ambient_gather_done(1);
    light_last.now = 1;
    assert(ambient_ready(5, 1) && ambient_ready(6, 1));
    wires_drawn = 7;
    wires_depth = 8;
    fg_pin.valid = 1;
    fg_road_slot = fg_mfx_last = 1;
    up_previous.at_ns = 1;
    atomic_store(&queue_dead, 1);
    recover_queue_locked();
    assert(q != queue && !atomic_load(&queue_dead));
    if (ambient_ready(5, 1) || ambient_ready(6, 1) || light_last.depth || light_last.now) {
        fprintf(stderr, "retired queue left lighting valid\n");
        exit(2);
    }
    assert(!wires_drawn && !wires_depth && !fg_pin.valid && !up_previous.at_ns);
    assert(fg_road_slot == -1 && fg_mfx_last == -1);
    pthread_mutex_unlock(&submit_lock);
}

static void fixture_wait(dispatch_semaphore_t sem) {
    assert(dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 60000000000ull)) == 0);
}

static void fixture_profile(void) {
    // No worker may read the configuration while the test varies it.
    setenv("VICTORY_RENDER_SIZE", "960x540", 1); assert(!upscale_standard_r7());
    unsetenv("VICTORY_RENDER_SIZE");
    setenv("VICTORY_OUTPUT", "2560x1440", 1); assert(!upscale_standard_r7());
    setenv("VICTORY_OUTPUT", "1920x1080", 1);
    setenv("VICTORY_FRAMEGEN", "metalfx", 1); assert(!upscale_standard_r7());
    setenv("VICTORY_FRAMEGEN", "mvfg", 1);
    setenv("VICTORY_METAL_UPSCALER", "off", 1); assert(!upscale_standard_r7());
    setenv("VICTORY_METAL_UPSCALER", "metalfx", 1);
    setenv("VICTORY_METAL_PREPARE_R7", "0", 1); assert(!upscale_standard_r7());
    setenv("VICTORY_METAL_PREPARE_R7", "1", 1);
    assert(upscale_standard_r7());
}

int main(int argc, char **argv) {
    @autoreleasepool {
        assert(argc == 3);
        const int stock = !strcmp(argv[1], "stock"), qhd = !strcmp(argv[1], "qhd");
        const int pending = !strcmp(argv[1], "pending"), mismatch = !strcmp(argv[1], "mismatch");
        const int recovery = !strcmp(argv[1], "recovery"), late = !strcmp(argv[1], "late");
        fixture_hold = pending || mismatch || late;
        fixture_force_fail = !strcmp(argv[1], "failed");
        fixture_refuse = !strcmp(argv[1], "retry") ? 1 : !strcmp(argv[1], "lost") ? 2 : 0;
        const int warm_wires = !strcmp(argv[1], "ready") || fixture_refuse;
        setenv("VICTORY_WIRE_OVERLAY", warm_wires || qhd ? "1" : "0", 1);
        fixture_wire_refuse = fixture_refuse;
        fixture_wire_done = dispatch_semaphore_create(0);
        if (qhd) setenv("VICTORY_METAL_UPSCALE_QHD", "1", 1);
        else fixture_profile();
        fixture_enter = dispatch_semaphore_create(0);
        fixture_leave = dispatch_semaphore_create(0);
        fixture_done = dispatch_semaphore_create(0);
        struct init_args setup = { .abi = ABI, .completion = (u64)&done, .errors = (u64)&errors, .gpu_ns = (u64)&ns };
        init(&setup);
        if (!setup.ok) { fprintf(stderr, "%s\n", setup.err); return 1; }
        if (qhd) {
            assert(!upscale_standard_r7());
            pthread_mutex_lock(&submit_lock);
            upscale_prepare_r7();
            pthread_mutex_unlock(&submit_lock);
            fixture_want_state(0, 0, 0);
            puts("upscale-early qhd skipped correctly");
            return 0;
        }
        fixture_inputs(mismatch);
        u64 ticket = 1;
        if (stock) {
            fixture_request();
            fixture_want_state(ticket, 2, 0);
        } else {
            pthread_mutex_lock(&submit_lock);
            upscale_prepare_r7();
            upscale_prepare_r7(); // no second ticket
            pthread_mutex_unlock(&submit_lock);
            if (warm_wires) {
                fixture_wait(fixture_wire_done);
                assert(fixture_wire_attempts == 1);
                const u64 start = now_ns();
                for (int i = 0; i < 2; i++) {
                    assert(wire_resolve_pipeline(0));
                    assert((wire_resolve_pipeline(1) != nil) == (fixture_wire_refuse != 2));
                }
                assert(fixture_wire_attempts == 1 + (fixture_wire_refuse != 0));
                printf("upscale-early %s wire attempts %d, first lookups %.3f ms\n",
                       argv[1], fixture_wire_attempts, (now_ns() - start) * 1e-6);
            }
            if (fixture_hold) {
                fixture_wait(fixture_enter);
                fixture_want_state(ticket, 1, 1);
                if (pending) {
                    // The first title frame must fall back without waiting.
                    fixture_frame(0, NULL, -1);
                    fixture_want_state(ticket, 1, 0);
                    up_number = 0; // align the dither phase with the normal request
                } else {
                    if (late) {
                        fixture_recover();
                        fixture_want_state(++ticket, 0, 0);
                    }
                    fixture_request();
                    fixture_want_state(++ticket, 2, 0);
                }
                dispatch_semaphore_signal(fixture_leave);
                fixture_wait(fixture_done);
                fixture_want_state(ticket, 2, 0);
            } else if (fixture_force_fail) {
                fixture_want_state(ticket, 0, 0);
                fixture_request();
                fixture_want_state(++ticket, 2, 0);
            } else {
                fixture_want_state(ticket, 2, 1);
                if (recovery) {
                    fixture_recover();
                    fixture_want_state(++ticket, 0, 0);
                    fixture_request();
                    fixture_want_state(++ticket, 2, 0);
                }
            }
        }
        if (fixture_refuse) {
            assert(!upscale_compile(0)->made[1]);
            assert(fixture_attempts == 1);
            if (fixture_refuse == 2) {
                for (int i = 0; i < 2; i++) {
                    up_previous.at_ns = 1;
                    fg_road_slot = 1;
                    fg_mfx_last = 2;
                    fg_pin.valid = 1;
                    fixture_frame(i, NULL, -1);
                    assert(fixture_attempts == 2);
                }
                puts("upscale-early lost cleared both histories and bounded retries");
                return 0;
            }
        }
        for (int plain = 0; plain < 2; plain++) {
            assert(upscale_pipeline(MTLPixelFormatR32Uint, plain));
            assert(upscale_pipeline(MTLPixelFormatRGBA16Float, plain));
        }
        assert(fixture_attempts == 1 + (fixture_refuse != 0));
        FILE *f = fopen(argv[2], "wbx"); assert(f);
        fixture_frame(0, f, 1);
        fixture_frame(1, f, 1);
        assert(!fclose(f));
        if (stock) {
            // Bad motion, same backing. Plain fallback must sample only
            // the active area and the following valid frame must reset.
            c[0]=W-1; c[1]=H-1; c[6]=0x7fc00000;
            wires_drawn=11; wires_depth=13;
            fixture_frame(2,NULL,-1);
            assert(wires_drawn==11 && wires_depth==13);
            wires_drawn=wires_depth=0;
            c[0]=W; c[1]=H; c[6]=0x3f800000;
            fixture_frame(0,NULL,1);
            puts("upscale-early padded fallback and next-frame reset passed");
        }
        fixture_want_state(ticket, 2, 0);
        printf("upscale-early %s passed both history resets and wrote every pixel\n", argv[1]);
        return 0;
    }
}
C
sdk=$(sed -n '/| \/usr\/bin\/clang -arch x86_64 -mmacosx-version-min=15.0/,$p' "$src" | grep -oE '\-framework [A-Za-z]+|\-weak_framework [A-Za-z]+|-l[a-z0-9]+' | sort -u | tr '\n' ' ')
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wno-everything "$tmp/test.m" $sdk -o "$tmp/test"
for mode in stock ready pending failed retry lost mismatch recovery late qhd; do
    # Each run needs fresh process-wide once tokens, a fresh history and the
    # same options, regardless of settings inherited from the calling shell.
    /usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME="$HOME" TMPDIR="$tmp" VICTORY_METAL_CACHE="$tmp" \
        VICTORY_FRAMEGEN_TIMES=1 VICTORY_METAL_PREPARE_R7=1 VICTORY_METAL_UPSCALER=metalfx \
        VICTORY_FRAMEGEN=mvfg VICTORY_OUTPUT=1920x1080 VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 \
        VICTORY_METALFX_REACTIVE=1 VICTORY_METALFX_FAST_PACK=1 VICTORY_METAL_SHARPEN_LIMIT=1 \
        VICTORY_METAL_SHARPEN_TILE=1 "$tmp/test" "$mode" "$tmp/frame.bin" 2>"$tmp/trace" || {
            tail -20 "$tmp/trace" >&2
            exit 1
        }
    case "$mode" in
        stock) mv "$tmp/frame.bin" "$tmp/stock.bin" ;;
        qhd) test ! -f "$tmp/frame.bin" ;;
        lost) test ! -f "$tmp/frame.bin" && test "$(grep -c "UPMODE lost" "$tmp/trace")" = 1 || exit 1 ;;
        mismatch) rm "$tmp/frame.bin" ;; # This descriptor uses a different depth format.
        *)
            cmp "$tmp/stock.bin" "$tmp/frame.bin"
            rm "$tmp/frame.bin"
            echo "upscale-early $mode matched both packed 1920x1080 frames"
            ;;
    esac
done
