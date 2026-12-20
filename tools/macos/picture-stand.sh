#!/bin/sh
# The picture stand: the same frames of two runs, compared pixel by pixel.
#
#   tools/macos/picture-stand.sh shoot   <shot folder> <label> [frames] [seconds between]
#   tools/macos/picture-stand.sh noise   <set folder>
#   tools/macos/picture-stand.sh compare <set folder A> <set folder B> [output folder]
#
# A run for the stand is an ordinary run with VICTORY_METAL_SHOT=<shot folder> (a macOS
# folder that exists): the bridge then writes a frame's pictures as PNGs whenever the file
# <shot folder>/go appears (tools/macos/metal-bridge.sh, "VICTORY_METAL_SHOT"). Load one
# save, stand still, and once the picture has settled run `shoot` in another terminal: it
# asks for `frames` frames (8), `seconds between` apart (1.5), and moves each frame's
# presented plane and window picture into <shot folder>/<label>/. Nothing here starts the
# game, and nothing is built.
#
# `compare` takes the median of each set's planes pixel by pixel (the title's temporal
# resolve, clouds and wind differ from frame to frame; a median of 8 frames a second and a
# half apart leaves what stays) and compares the two medians. A pixel differs when the
# medians are further apart than that pixel's own unrest in the two sets allows (3/255 and
# two and a half times its mean distance from its median): moving leaves and water are
# allowed much, a wall little. A 16x16 block differs when its mean moved further than the
# block's own unrest allows, which sees a faint change over an area. The verdict is
# "DIFFERENT" for a block with more than a quarter of differing pixels, for two blocks
# whose means moved, or for more than 0.5% of differing pixels; compare-map.png shows both
# medians and the difference times 8 with the differing blocks in red. A run of the same
# build against itself must come out "same": that is how the scene and the frame count
# are chosen. `noise` prints one set's unrest alone. It exits 1 when the pictures differ.
#
# The pictures are the title's: they stay where they are written, outside the repository.
# Needs python3 with numpy and Pillow.
set -eu
usage() { sed -n 3,7p "$0"; exit 2; }
[ $# -ge 2 ] || usage
cmd=$1; shift

case "$cmd" in
shoot)
    [ $# -ge 2 ] || usage
    dir=$1; label=$2; frames=${3:-8}; gap=${4:-1.5}
    [ -d "$dir" ] || { echo "picture-stand: no folder $dir (it must exist before the run starts)"; exit 2; }
    out="$dir/$label"
    mkdir -p "$out"
    n=0
    while [ "$n" -lt "$frames" ]; do
        before=$(ls "$dir" | grep -c '^frame[0-9]*-plane\.png$' || true)
        : > "$dir/go"
        waited=0
        # The bridge takes `go` at a present, records the next frame and writes at the present after it.
        while [ "$(ls "$dir" | grep -c '^frame[0-9]*-plane\.png$' || true)" -le "$before" ]; do
            sleep 0.2
            waited=$((waited + 1))
            if [ "$waited" -gt 100 ]; then
                echo "picture-stand: no picture after 20 s (is the run started with VICTORY_METAL_SHOT=$dir and showing the world?)"
                rm -f "$dir/go"
                exit 1
            fi
        done
        # The PNGs are written one after another: wait for the last one (the window's) to be whole.
        sleep 0.5
        for f in "$dir"/frame*-plane.png "$dir"/frame*-window.png; do
            [ -e "$f" ] && mv "$f" "$out/"
        done
        # The render targets of the frame are not kept: they are many and large.
        rm -f "$dir"/frame*-rt*.png "$dir"/frame*-overlay.png
        n=$((n + 1))
        echo "picture-stand: frame $n of $frames"
        sleep "$gap"
    done
    echo "picture-stand: $(ls "$out" | grep -c -- '-plane\.png$') planes in $out"
    ;;
noise|compare)
    exec python3 - "$cmd" "$@" <<'PY'
import glob, os, sys
import numpy as np
from PIL import Image

BLOCK = 16

def planes(folder):
    files = sorted(glob.glob(os.path.join(folder, "frame*-plane.png")))
    if len(files) < 4:
        sys.exit(f"picture-stand: {folder}: {len(files)} planes, at least 4 are needed")
    stack = np.stack([np.asarray(Image.open(f).convert("RGB"), dtype=np.float32) for f in files])
    return files, stack

def blocks_of(picture):
    """The means of the picture's BLOCK x BLOCK blocks (whole blocks only), per channel."""
    h, w = picture.shape[-3], picture.shape[-2]
    bh, bw = h // BLOCK, w // BLOCK
    cut = picture[..., : bh * BLOCK, : bw * BLOCK, :]
    return cut.reshape(*picture.shape[:-3], bh, BLOCK, bw, BLOCK, 3).mean(axis=(-4, -2))

class Set:
    def __init__(self, folder):
        self.folder = folder
        self.files, stack = planes(folder)
        self.n = len(self.files)
        self.median = np.median(stack, axis=0)
        # Each pixel's own unrest: its mean distance from the median over the frames (largest channel).
        self.unrest = np.abs(stack - self.median).max(axis=3).mean(axis=0)
        # Each block's own unrest: how its mean moves from frame to frame.
        per_frame = blocks_of(stack)                          # frames x bh x bw x 3
        self.block_median = np.median(per_frame, axis=0)
        self.block_unrest = np.abs(per_frame - self.block_median).max(axis=3).mean(axis=0)

    def say(self):
        h, w = self.unrest.shape
        print(f"{self.folder}: {self.n} frames of {w}x{h}; a pixel's mean distance from its median (of 255): "
              f"mean {self.unrest.mean():.2f}, 99.9th percentile {np.percentile(self.unrest, 99.9):.1f}, largest {self.unrest.max():.0f}; "
              f"a {BLOCK}x{BLOCK} block's mean: mean {self.block_unrest.mean():.2f}, largest {self.block_unrest.max():.1f}")

cmd = sys.argv[1]
if cmd == "noise":
    Set(sys.argv[2]).say()
    sys.exit(0)

a, b = Set(sys.argv[2]), Set(sys.argv[3])
out = sys.argv[4] if len(sys.argv) > 4 else b.folder
if a.median.shape != b.median.shape:
    sys.exit(f"picture-stand: sizes differ: {a.median.shape[1]}x{a.median.shape[0]} and {b.median.shape[1]}x{b.median.shape[0]}")
a.say()
b.say()
# A pixel differs when the medians are further apart than its own unrest allows: where the scene
# moves (leaves, water, a flag) much is allowed, where it stands still little.
diff = np.abs(a.median - b.median).max(axis=2)
allowed = 3.0 + 2.5 * np.maximum(a.unrest, b.unrest)
over = diff > allowed
h, w = diff.shape
bh, bw = h // BLOCK, w // BLOCK
clustered = over[: bh * BLOCK, : bw * BLOCK].reshape(bh, BLOCK, bw, BLOCK).mean(axis=(1, 3)) > 0.25
# A block differs when its mean moved further than its own unrest allows: this sees a faint
# change over an area (a shadow a little darker) that no single pixel shows.
block_diff = np.abs(a.block_median - b.block_median).max(axis=2)
block_allowed = 1.5 + 4.0 * np.maximum(a.block_unrest, b.block_unrest)
shifted = block_diff > block_allowed
print(f"medians: mean difference {diff.mean():.2f}, 99th percentile {np.percentile(diff, 99):.1f}, largest {diff.max():.0f} (of 255)")
print(f"pixels past what their own unrest allows: {100 * over.mean():.3f}%; blocks of {BLOCK}x{BLOCK} with more than a quarter "
      f"of such pixels: {int(clustered.sum())} of {bh * bw}; blocks whose mean moved past its own unrest: {int(shifted.sum())}")
os.makedirs(out, exist_ok=True)
mark = np.repeat(np.clip(diff * 8, 0, 255)[:, :, None], 3, axis=2)
bad = np.kron((clustered | shifted).astype(np.float32), np.ones((BLOCK, BLOCK), np.float32))
mark[: bh * BLOCK, : bw * BLOCK, 0] = np.maximum(mark[: bh * BLOCK, : bw * BLOCK, 0], 160 * bad)   # the blocks named, in red
strip = np.concatenate([a.median, b.median, mark], axis=1).astype(np.uint8)
path = os.path.join(out, "compare-map.png")
Image.fromarray(strip).save(path)
print(f"A's median, B's median and the difference times 8 (differing blocks in red), side by side: {path}")
differs = bool(clustered.any() or shifted.sum() >= 2 or over.mean() > 0.005)
print("verdict:", "DIFFERENT" if differs else "same")
sys.exit(1 if differs else 0)
PY
    ;;
*) usage ;;
esac
