# Zver R3

Zver R3 is Zver R2 (`codex/zver-r2`, `98d9698`) with its switches in one file, `tools/macos/zver-r3.env`, that the launcher and
the benchmark runs both read, and with these changed. Branch `claude/zver-r3`.

| Switch | What it does |
|---|---|
| `VICTORY_PIPELINE_WAIT_MS=50` | A draw waits up to 50 ms for its shader; R2 waited 5. The start script's own value. Meant against things that flash out of view when their shader is new. Not seen to help yet: the test scene stands still, with every shader ready. |
| `VICTORY_EXPOSURE_REALTIME=1` | The game's eye gets used to light and dark in real time; without it, more slowly below 15 frames a second. As in build 404 and `play-main-mac.sh`. |

In the code, but off: build 404's native 16-bit arithmetic and leaner roundings (`f425b80`), passes prepared at once
(`d517929`), and the finished work of the R3 optimization checkout (`1d9f0ca` to `28643cd`).

## Compared with R2

Runs from one saved state, all in the same scene. "Same" is within the range that runs with R2's own switches show.

```
GPU time a frame, ms           r2    62.90 [62.82, 62.98]  r3    62.69 [62.87, 62.5]  -0.3%  same-build range 0.38: same
real fps, still scene          r2    15.39 [15.41, 15.38]  r3    15.46 [15.42, 15.49]  +0.4%  same-build range 0.11: same
real fps, whole window         r2    15.39 [15.41, 15.38]  r3    15.45 [15.43, 15.47]  +0.4%  same-build range 0.12: same
median fps                     r2    15.45 [15.5, 15.4]  r3    15.52 [15.47, 15.56]  +0.4%  same-build range 0.13: same
1% low, fps                    r2    10.47 [10.42, 10.53]  r3    11.23 [12.05, 10.42]  +7.3%  same-build range 2.57: same
slowest 1% of frames, ms       r2    80.00 [80.0, 80.0]  r3    77.50 [75.0, 80.0]  -3.1%  same-build range 5.00: same
worst frame, ms                r2   131.00 [150.0, 112.0]  r3   113.50 [97.0, 130.0]  -13.4%  same-build range 70.00: same
frames over 100 ms             r2     1.00 [1.0, 1.0]  r3     0.50 [0.0, 1.0]  -50.0%  same-build range 1.00: same
pictures shown a second        r2    30.00 [30.83, 29.17]  r3    28.46 [29.08, 27.85]  -5.1%  same-build range 3.34: same
share with a generated frame   r2     0.95 [1.0, 0.897]  r3     0.84 [0.885, 0.8]  -11.2%  same-build range 0.22: same
frame time beyond the GPU, ms  r2     2.05 [2.1, 2.0]  r3     2.05 [2.0, 2.1]  +0.0%  same-build range 0.20: same
loading time, s                r2    71.70 [68.8, 74.6]  r3    64.00 [64.1, 63.9]  -10.7%  same-build range 8.90: same
mesh draws a frame             r2 [5847, 5891]  r3 [5870, 5730]
GATE FAIL: worse in nothing, but no faster either (a picture fix needs --picture)
```

The set that let R3 into the launcher was R2, R3, R3, R2, but its last R2 run loaded the lighter scene, which made the allowed range
far too wide. The table above leaves that run out and takes R2's picture run of the same night instead, beside which a file search ran.
The pictures were not matched: the camera moves in this scene, so they show different views. They were looked at by eye only.

## The rule for every release

Better than the last build, and worse in nothing (`gate.py` in the R3 lab; the installer asks it). Only where a visual bug goes
may a frame take up to 10 ms more.

## How it is measured

- `tools/macos/zver-trial.py`. Each run starts from a fresh clone of one Wine prefix (with the save) and one warm shader cache.
  Nothing else is measured, built or searched beside it, and controllers are left out.
- The numbers are those of the still scene, 15 to 45 s after the world came. The save loads into one of two scenes: about 5,850
  mesh draws a frame and 52 passes, or about 4,200 and 44, which takes 10 ms less. Only runs of the first are compared. R2's
  recorded 18.60 fps (`runs/release.txt`) fits the second; in the first, R2 makes 15.4 to 15.5.
- A run with a stall, a move, a pipeline still being made or a GPU failure is void and is run again.
- Real frames are the game's own. Generated and shown frames are counted apart and never called fps here.

## Tried and left out, 19 December 2026

| Option | What was measured |
|---|---|
| Merged mesh kernels (`VICTORY_METAL_PULL_MERGE=1`) | 1.03 ms a frame slower, on and off within one run |
| Passes prepared at once (`VICTORY_METAL_PULL_BATCH=2`) | 0.07 ms, far within the run's own 1.3 ms |
| Barrier hints, logging off and 16-bit arithmetic, together | 62.8 ms, against 62.6 to 63.0 without them: one run |
| Mesh kernels sorted by pipeline | its one run was void (a stall) |
| Build 404's `VICTORY_FAST_MATH=1` and `VICTORY_SHADER_CLEAN=1` | not compared: the run that warms their shaders up stopped early |
| A longer clock step (`VICTORY_TIME_STEP_MAX`) | not run: the project leaves it unset since 12 December, so the game runs slow below 15 fps |

By build 404's own notes: 16-bit arithmetic in every stage, deferred clears with the cascade vote, relaxed fences, chained queues
and the second set of shader passes gave nothing, and wider fast-reciprocal and plain-multiply lists made black blotches.

## Open: flicker or flashes while playing

Reported by the player for R2; the still scene does not show it. R2 and R3 already leave out the ray passes that made noise and
tile flashes (`VICTORY_RAY_SKIP=activate,shadow`) and keep a moved texture's old slot (`VICTORY_PLACED_AT_ONCE=keep`). The longer
wait above is the first try. Next: `VICTORY_FAULT_TRACKING` is 0 here, 1 in build 404 and in `play-main-mac.sh`; build 404 also has
`VICTORY_METAL_VIEW_RECHECK` and leaves out the ray passes' `resolve` part.

## Going back

- In the launcher, pick **Zver R2**. R3 changed none of the other entries, and all Zver entries share one save.
- To take R3 out: quit the launcher, then unpack the newest zip in `the local launcher backup directory` over
  `~/Applications/VIctory Metal Launcher.app`.
- R3's shader cache is its own, `~/zverdvd-cache-r3`; R2's was not touched.

## For the next round

- The lab is `~/zver-r3-lab`, outside the folders iCloud Drive syncs. `results/*.jsonl` has every run.
- Build with `VICTORY_SHADER_HASH_PIN=06a5a5bdec3945c4` as long as no change alters the default translations, or the warm cache
  is lost. A full build needs about 0.6 GB of disk, and new shaders more; 1.6 GB were free on 19 December.
- First the flicker. Then: build 404 measured in the same scene (`run404.py`, not run yet), rectangles without the mesh
  emulation (the playbook's estimate: 0.8 ms), the volumetric light without its fence (0.5 ms), fewer barriers in the two
  dearest shadow shaders (0.4 ms).
- Where R2's 62.8 ms of GPU go: compute 38.6 (the game's own 30.4, mesh kernels 7.3), render passes 22.8. The CPU waits for it,
  so only GPU work makes a frame quicker. 30 real frames a second would need half of that; nothing found comes near.
