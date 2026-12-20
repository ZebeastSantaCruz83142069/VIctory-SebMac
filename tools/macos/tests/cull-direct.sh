#!/bin/sh
# Direct meshlet cull on the bridge submit path. Synthetic data, Metal only.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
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
            "kernel void add(device atomic_uint *p [[buffer(0)]], constant uint2 &op [[buffer(2)]]) {"
            "atomic_fetch_add_explicit(p + op.x, op.y, memory_order_relaxed); }"
            "kernel void publish(device uint *p [[buffer(0)]], constant uint &mask [[buffer(2)]]) {"
            "p[4] = p[0] & mask; }";
        id<MTLLibrary> lib = [device newLibraryWithSource:src options:nil error:&err];
        if (!lib) { NSLog(@"%@", err); return 1; }
        id<MTLComputePipelineState> add = [device newComputePipelineStateWithFunction:[lib newFunctionWithName:@"add"] error:&err];
        id<MTLComputePipelineState> publish = [device newComputePipelineStateWithFunction:[lib newFunctionWithName:@"publish"] error:&err];
        if (!add || !publish) { NSLog(@"%@", err); return 1; }
        id<MTLBuffer> source = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
        id<MTLBuffer> state = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
        assert(source && state);
        make_resident(source); make_resident(state);
        u64 a = hand_out(source), b = hand_out(state), ordinary = hand_out(add), target = hand_out(publish);
        atomic_store(&cull_pipe, target);
        uint32_t *in = source.contents, *p = state.contents;
        const uint32_t increment[] = {0, 1}, mask = 15;
        uint32_t payload[] = {8, 0};
        // Both producers write 16+n to p[0]. The direct cull publishes n
        // as dispatch X at byte 16. The consumer has NO count buffer.
        const u64 copy[] = { HEADER(K_COPY,6), a, 0, b, 0, 4 };
        const u64 producer[] = {
            HEADER(K_INDIRECT,17), 2, a, 0, 16, 1, a, 16, 65535, ordinary, b, 0, (u64)increment, 8, 1, 1, 1
        };
        const u64 direct[] = { HEADER(K_DISPATCH,12), target, b, 0, (u64)&mask, 4, 1, 1, 1, 1, 1, 1 };
        const u64 consumer[] = {
            HEADER(K_INDIRECT,17), 2, b, 16, 16, 1, 0, 0, 65535, ordinary, b, 0, (u64)payload, 8, 1, 1, 1
        };
        const char *names[] = {"copy ordered", "indirect ordered", "indirect without barriers (diagnostic)"};
        int failed = 0;
        for (int mode = 0; mode < 3; ++mode) {
            // Barriers stop clamp lookahead. Only the diagnostic lets the
            // producer's clamp scan reach the consumer across K_DISPATCH.
            const int ordered = mode != 2;
            u64 words[17 + 1 + 12 + 1 + 17], *w = words;
            if (mode == 0) { memcpy(w, copy, sizeof copy); w += 6; }
            else { memcpy(w, producer, sizeof producer); w += 17; }
            if (ordered) *w++ = HEADER(K_BARRIER,1);
            memcpy(w, direct, sizeof direct); w += 12;
            if (ordered) *w++ = HEADER(K_BARRIER,1);
            memcpy(w, consumer, sizeof consumer); w += 17;
            unsigned stale = 0, unsplit = 0, batched = 0;
            for (unsigned i = 0; i < 64; ++i) {
                const unsigned n = i % 16;
                in[0] = 16 + n; in[1] = in[2] = in[4] = 1;
                p[0] = p[8] = 0;
                p[4] = n ? 0 : 3; p[5] = p[6] = 1; // stale X always differs
                payload[1] = 0x1234 + i;
                const u64 last = last_serial, cuts = atomic_load(&cull_cuts);
                const u64 runs = atomic_load(&ic_n[IC_RUNS]), jobs = atomic_load(&ic_n[IC_JOBS]);
                const u64 clamped = atomic_load(&ic_n[IC_CLAMPED]);
                struct submit_args s = { .stream = (u64)words, .words = w - words };
                submit(&s);
                assert(s.ok);
                struct wait_args wait = { .serial = s.serial, .timeout_ms = 5000 };
                wait_serial(&wait);
                assert(wait.done >= s.serial && !atomic_load(&errors));
                const u64 splits = atomic_load(&cull_cuts) - cuts;
                assert(s.serial == last + 1 + splits);
                const u64 expected = mode == 0 ? 1 : 2;
                assert(atomic_load(&ic_n[IC_JOBS]) - jobs == expected);
                assert(atomic_load(&ic_n[IC_CLAMPED]) - clamped == expected);
                if (!splits) ++unsplit;
                if (atomic_load(&ic_n[IC_RUNS]) - runs < expected) ++batched;
                if (p[0] != 16 + n || p[4] != n || p[8] != n * payload[1]) {
                    if (!stale) fprintf(stderr, "%s i=%u producer=%u X=%u payload=%u expected=%u/%u/%u\n",
                                        names[mode], i, p[0], p[4], p[8], 16 + n, n, n * payload[1]);
                    ++stale;
                }
            }
            printf("%s: %u stale, %u without a cut, %u batched in 64\n", names[mode], stale, unsplit, batched);
            // The known visibility pipeline provides a boundary in all
            // three streams, independent of the guest's explicit barriers.
            if (stale || batched || unsplit) failed = 1;
        }
        return failed;
    }
}
C
} | /usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Wno-unused-function \
    -x objective-c - -framework Metal -framework MetalFX -framework QuartzCore -framework Foundation \
    -framework ImageIO -framework CoreGraphics -framework AppKit -o "$tmp/check"
VICTORY_METAL_CACHE="$tmp/cache" VICTORY_METAL_AB= VICTORY_METAL_INDIRECT_NO_CLAMP=0 \
    VICTORY_METAL_CLAMP_NO_SPLIT=1 VICTORY_METAL_SERIAL_COMPUTE=0 "$tmp/check"
