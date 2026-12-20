#!/bin/sh
# Exercise the bridge submit path with a GPU-written indirect dispatch
# count. Requires a Mac with Metal. No game, Wine, or saved data needed.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    # The bridge proper, excluding the Wine call table and Mach helpers.
    sed -n "/^cat <<'OBJC'$/,/^OBJC$/ { /^cat <</d; /^OBJC$/q; p; }" "$src"
    cat <<'C'
#include <assert.h>
#define HEADER(k,n) ((k) | ((u64)(n)<<16))
int main(void) {
    @autoreleasepool {
        static _Atomic u64 done, errors, ns;
        struct init_args setup = { .abi = ABI, .completion = (u64)&done, .errors = (u64)&errors, .gpu_ns = (u64)&ns };
        init(&setup);
        if (!setup.ok) { fprintf(stderr, "%s\n", setup.err); return 1; }
        NSError *err = nil;
        NSString *src = @"#include <metal_stdlib>\nusing namespace metal;\n"
            "kernel void add(device atomic_uint *out [[buffer(0)]], constant uint &index [[buffer(2)]]) {"
            "atomic_fetch_add_explicit(out+index, 1u, memory_order_relaxed); }";
        id<MTLLibrary> lib = [device newLibraryWithSource:src options:nil error:&err];
        id<MTLFunction> fn = [lib newFunctionWithName:@"add"];
        if (!fn) { NSLog(@"%@",err); return 1; }
        id<MTLComputePipelineState> pipe = [device newComputePipelineStateWithFunction:fn error:&err];
        if (!pipe) { NSLog(@"%@",err); return 1; }
        id<MTLBuffer> source = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
        id<MTLBuffer> counts = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
        id<MTLBuffer> output = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
        assert(source && counts && output);
        make_resident(source); make_resident(counts); make_resident(output);
        u64 a = hand_out(source), b = hand_out(counts), c = hand_out(output), shader = hand_out(pipe);
        uint32_t *in = source.contents, *out = output.contents;
        uint32_t first = 0, second = 1;
        // Two different counts overwrite the same indirect argument slot.
        // No intervening CPU wait. A single completion covers both results.
        u64 words[] = {
            HEADER(K_COPY,6), a, 0, b, 0, 12,
            HEADER(K_BARRIER,1),
            HEADER(K_INDIRECT,17), 2, b, 0, 16, 1, 0, 0, 65535, shader, c, 0, (u64)&first, 4, 1, 1, 1,
            HEADER(K_BARRIER,1),
            HEADER(K_COPY,6), a, 16, b, 0, 12,
            HEADER(K_BARRIER,1),
            HEADER(K_INDIRECT,17), 2, b, 0, 16, 1, 0, 0, 65535, shader, c, 0, (u64)&second, 4, 1, 1, 1
        };
        for (unsigned i = 0; i < 256; i++) {
            in[0] = i % 65; in[4] = (i * 11 + 3) % 127;
            in[1] = in[2] = in[5] = in[6] = 1;
            out[0] = out[1] = 0;
            atomic_store(&cull_pipe, i < 128 ? 0 : shader);
            const u64 last = last_serial;
            struct submit_args s = { .stream = (u64)words, .words = sizeof words / sizeof *words };
            submit(&s);
            assert(s.ok && s.serial == last + (i < 128 ? 1 : 3));
            struct wait_args wait = { .serial = s.serial, .timeout_ms = 5000 };
            wait_serial(&wait);
            assert(wait.done >= s.serial && !atomic_load(&errors));
            assert(out[0] == in[0] && out[1] == in[4]);
        }
        assert(atomic_load(&cull_cuts) == 256);
        // The first dispatch writes X for the very next indirect job.
        // Clamping both up front would see its old count of zero. The
        // synthetic consumer has a different pipeline handle.
        id<MTLComputePipelineState> consumer = [device newComputePipelineStateWithFunction:fn error:&err];
        assert(consumer);
        u64 next = hand_out(consumer);
        assert(next != shader);
        u64 chain[] = {
            HEADER(K_COPY,6), a, 0, b, 0, 12,
            HEADER(K_BARRIER,1),
            HEADER(K_INDIRECT,17), 2, b, 0, 16, 1, 0, 0, 65535, shader, c, 0, (u64)&first, 4, 1, 1, 1,
            HEADER(K_INDIRECT,17), 2, c, 0, 16, 1, 0, 0, 65535, next, c, 0, (u64)&second, 4, 1, 1, 1
        };
        for (unsigned i = 1; i <= 64; i++) {
            in[0] = i;
            out[0] = 0; out[1] = out[2] = 1;
            struct submit_args s = { .stream = (u64)chain, .words = sizeof chain / sizeof *chain };
            submit(&s);
            assert(s.ok);
            struct wait_args wait = { .serial = s.serial, .timeout_ms = 5000 };
            wait_serial(&wait);
            assert(wait.done >= s.serial && !atomic_load(&errors));
            if (out[0] != i || out[1] != i + 1) {
                fprintf(stderr, "stale consumer: produced %u, consumed %u, expected %u\n", out[0], out[1] - 1, i);
                return 1;
            }
        }
        // Producer -> middle -> consumer. The first dispatch writes
        // middle.x, the second writes the *count*, not consumer.x.
        // A barrier before each read is the ordered control. The no-barrier
        // stress case is diagnostic only, not a D3D12 state transition.
        id<MTLBuffer> count_buf = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
        id<MTLBuffer> observed = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
        assert(count_buf && observed);
        make_resident(count_buf); make_resident(observed);
        u64 d = hand_out(count_buf), e = hand_out(observed);
        uint32_t *count = count_buf.contents, *result = observed.contents;
        const uint32_t at4 = 4, cap = 4;
        // Nonzero aligned argument and count offsets. Each consumer
        // record adds one to a shared total. Unused words are sentinels.
        for (unsigned j = 0; j < cap; ++j) {
            in[4+j*4] = in[5+j*4] = in[6+j*4] = 1;
            in[7+j*4] = 0xfeedface;
        }
        const uint32_t series[] = {0, 8, 1, 4, 0, 3, 7, 2};
        for (int mode = 0; mode < 3; ++mode) {
            const int counted = mode != 0;
            const int ordered = mode != 2;
            unsigned stale = 0;
            for (unsigned i = 0; i < 64; ++i) {
                unsigned n = series[i % (sizeof series / sizeof *series)];
                in[0] = n;
                in[1] = in[2] = 1;
                out[0] = 0; out[1] = out[2] = 1;
                count[0] = 99; count[4] = 0; result[0] = 0;
                u64 stream[64] = {
                    HEADER(K_COPY,6), a, 0, b, 0, 12,
                    HEADER(K_BARRIER,1),
                    HEADER(K_INDIRECT,17), 2, b, 0, 16, 1, 0, 0, 65535, shader, c, 0, (u64)&first, 4, 1, 1, 1,
                    HEADER(K_BARRIER,1),
                    HEADER(K_INDIRECT,17), 2, c, 0, 16, 1, 0, 0, 65535, next, d, 0, (u64)&at4, 4, 1, 1, 1
                };
                unsigned pos = 6 + 1 + 17 + 1 + 17;
                if (ordered) stream[pos++] = HEADER(K_BARRIER,1);
                const u64 tail[] = {
                    HEADER(K_INDIRECT,17), 2, a, 16, 16, cap, counted ? d : 0, counted ? 16 : 0,
                    65535, next, e, 0, (u64)&first, 4, 1, 1, 1
                };
                assert(pos + 17 <= sizeof stream / sizeof *stream && sizeof tail == 17 * sizeof(u64));
                memcpy(stream + pos, tail, sizeof tail);
                struct submit_args s = { .stream = (u64)stream, .words = pos + 17 };
                submit(&s);
                assert(s.ok);
                struct wait_args wait = { .serial = s.serial, .timeout_ms = 5000 };
                wait_serial(&wait);
                assert(wait.done >= s.serial && !atomic_load(&errors));
                assert(out[0] == n && count[4] == n && count[0] == 99);
                unsigned want = counted && n < cap ? n : cap;
                if (result[0] != want) {
                    if (!stale) fprintf(stderr, "mode %d iteration %u expected %u got %u, GPU count %u\n",
                                        mode, i, want, result[0], count[4]);
                    ++stale;
                }
            }
            printf("indirect %s %s: %u mismatches in 64\n", counted ? "counted" : "uncounted",
                   ordered ? "ordered" : "without middle barrier (diagnostic)", stale);
            if (ordered && stale) return 1;
        }
        // Restore the input used by the existing failure-path check.
        in[0] = 1;
        // Failure in the last piece must report the original word offset
        // and leave the earlier work complete before the caller releases it.
        u64 broken[sizeof words / sizeof *words + 1];
        memcpy(broken, words, sizeof words);
        broken[sizeof words / sizeof *words] = 0;
        struct submit_args bad = { .stream = (u64)broken, .words = sizeof broken / sizeof *broken };
        out[0] = 0;
        submit(&bad);
        assert(!bad.ok && bad.bad == sizeof words / sizeof *words && out[0] == in[0]);
        puts("Metal cull dispatch checks passed");
    }
    return 0;
}
C
} | /usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Wno-unused-function \
    -x objective-c - -framework Metal -framework MetalFX -framework QuartzCore -framework Foundation \
    -framework ImageIO -framework CoreGraphics -framework AppKit -o "$tmp/check"
VICTORY_METAL_CACHE="$tmp/cache" VICTORY_METAL_CLAMP_NO_SPLIT=1 "$tmp/check"
