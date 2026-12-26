#!/bin/sh
# Compile the bridge's opt-in guard and its actual call site as plain C.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    echo '#include <assert.h>'
    echo '#include <stdlib.h>'
    echo '#include <string.h>'
    sed -n '/^enum { ENC_TITLE,/p; /^static int title_pull_enabled(/,/^}/p; /^static int title_pull_eligible(/,/^}/p' "$src"
    cat <<'C'
#define nil 0
#define pull_one_enc() merge_prep
#define AB_ON(name) active
int main(int argc, char **argv)
{
    assert(argc == 2);
    const int enabled = atoi(argv[1]);
    assert(title_pull_enabled() == enabled);
    for (int compute_opened = 0; compute_opened < ENC_CAUSES; ++compute_opened) {
        const int title = compute_opened == ENC_TITLE || compute_opened == ENC_INDIRECT_SPLIT
                       || compute_opened == ENC_DEPTH_SYNC || compute_opened == ENC_CLEAR_UAV;
        for (unsigned bits = 0; bits < 256; ++bits) {
            const int compute = bits & 1, serial_compute = bits & 2, compute_conc = bits & 4;
            const int prep_gonly = bits & 8, batched = bits & 16, batch_here = bits & 32;
            const int merge_prep = bits & 64, active = bits & 128;
C
    sed -n '/const int concurrent = !serial_compute/,/batched || batch_here);/p' "$src"
    cat <<'C'
            const int can_share = compute && (!serial_compute || compute_conc);
            assert(one_enc == (merge_prep && active && can_share && compute_opened == ENC_PASS_PREP));
            assert(in_title == (enabled && can_share && title && !prep_gonly && !batched && !batch_here));
            assert(!(one_enc && in_title));
        }
    }
    return 0;
}
C
} | cc -std=c11 -Wall -Wextra -Werror -x c -o "$tmp/check" -
unset VICTORY_METAL_PULL_IN_TITLE
"$tmp/check" 0
VICTORY_METAL_PULL_IN_TITLE=0 "$tmp/check" 0
VICTORY_METAL_PULL_IN_TITLE=01 "$tmp/check" 0
VICTORY_METAL_PULL_IN_TITLE=1 "$tmp/check" 1
echo 'Mesh pull encoder checks passed'
