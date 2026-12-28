# PLAYBOOK — what we tested on an M1 Max and what we learned (17 Dec)

[est.] = estimate, [hyp.] = hypothesis.

Everything else was measured in a log or read in code. Single-run numbers are marked as such; they are not A/B results.

Field notes from another M1 Max: [docs/M1-MAX-FIELD-NOTES.md](M1-MAX-FIELD-NOTES.md).

---

## 1. How we test

### The machine and the build
- One Apple M1 Max, macOS 27.3. The title's Windows build runs under CrossOver Wine, x86-64 under Rosetta. The D3D12.X work is translated by our own Metal bridge, not by Apple's D3DMetal.
- The title renders 1280x720 and outputs 1080p (the console profile we target).
- Game time step: the title's own 1/15 s; launchers do not override it. Runs before that change used 0.25 s and cannot be mixed with later ones.

### Two kinds of runs
1. **Autoruns of the prologue cutscenes** (our autorun script). They are repeatable and need nobody at the keyboard.
   - The launcher presses Enter on a timer (`VICTORY_KEYS`, at 20/30/40 s, and at 60/90/120 s for slow starts).
   - A hang watch stops a run that is stuck (limit 900 s). It does not catch every GPU hang: we also stop a run by hand when gpu_errors pass 1000 or a frame stays above 2 s for over a minute.
   - The cutscenes are GPU-bound: frame − GPU time is about 1 ms in the cutscenes (owner's prologue runs by hand, 13 Dec), against 4–16 ms when driving (owner's drives 12–14 Dec: 13–16 on 12 Dec, 4–7 on 13 Dec, 11–14 on 14 Dec). CPU-side changes are invisible in cutscenes by construction.
2. **The owner's drives.** They are the only real test for CPU-side changes and streaming, but each drive takes a different route.
   - Driving is 10–15 times noisier than the prologue (8 prologue runs played by the owner by hand, a new game each time, 12–13 Dec, before the autorun script existed, against drives; background load was not recorded in them).
   - Until 14 Dec an out-of-memory error came after 26–28 min of driving because of a buffer leak (owner's drives, 13 Dec). The leak is fixed in the current build (see §4), but so far only two prologue autoruns of ≈ 7 min each have run with the fix; no drive yet. The fix is confirmed by a drive of ≥ 30 min, and drives for stability last ≥ 30 min to catch anything new.

### Noise and how many runs
- Owner's prologue runs by hand: σ of the mean frame 0.19 ms (8 runs). Autoruns: σ ≈ 0.39 ms (three pairs of runs) [est.]; σ between blocks ≈ 0.58 ms (warm autoruns, 4+4+4).
- 2+2 runs resolve ≈ 1.2 ms, 3+3 ≈ 0.95 ms [est.]. In a static scene with async-compute changes, 2+2 could not resolve effects below ≈ 4–9 ms (static 2+2 series).
- Order **ABBA** (or blocks: one warm-up run, then counted runs) so that drift and warm-up do not favour one arm.
- **Warm cache, own cache per variant.** Switches that change shaders evict each other's Metal pipelines when they share a cache. Each variant gets its own `VICTORY_METAL_CACHE`, and the warm-up run is not counted.
- **Criterion first.** The pass/fail rule is written down before the first counted run.
- "Noise" is not "no effect": we state the smallest effect the series could have seen.
- **A/B inside one run** (since 16 Dec). `VICTORY_METAL_AB=<name>` switches one change on and off by halves of 64 frames (about 4 s), and the log gives each half its own GPU times. Both halves see the same route and the same time of day, so a GPU change of a few tenths of a millisecond can be read from one 3–5 minute run. One name per run; a change that alters shaders needs its programs built for both halves before counting.
- **Equal-load bins.** Different routes are compared only in bins of equal draws (for example 900 draws or more), never as whole-run means.

### Sharing one Mac between many workers
- A lock file on the Mac names who measures and since when. While it exists, nobody builds, runs tests or heavy scripts. If something must run, it runs with `nice -n 19`, one process.
- **No builds during counted runs.** A build in the background spoils the run (see §3).
- Background load is measured, not guessed. `VICTORY_CPU_LOAD=1` writes a line a minute on the Mac's cores (the game, Wine, the Metal compiler, other processes) and a summary at the end of the log.

### Log lines we read
- `switches given from outside` — what the run really had on. We compare these lines between runs before comparing any numbers.
- `metal frame summary` (frame, GPU, gpu_errors, `pipelines_waiting`) and `frame_hist`. A `frame_hist` bucket is named by its **upper** edge: `100:n` counts frames from 90 to under 100 ms, so "100 ms or more" is the buckets from `110` up. 1% low = 1000 / the 99th percentile of the frame time from the summed buckets.
- Scene windows only: 5 s windows with GPU > 30 ms and > 20 frames; means are weighted by frames.
- Cost lines:
  - `metal heap sync split`, `send report`, `metal upload split`;
  - `mesh pull`, `mesh pull variants`, `gpu gaps`;
  - `framegen` / `framegen: shown`;
  - `dstorage lag`;
  - `timeline SLOW FRAME` (dumps of slow frames);
  - `buffer sources`;
  - `cpu_load summary`.
- **Read the whole log, not its first screen.** Report first how the run ended (reached the end, the game quit by itself, a hang), then the numbers.

---

## 2. Hypotheses that did not hold

For the v0.1.7 display and GPU experiments, see [Tried and not kept](benchmarks-v0.1.7.md#tried-and-not-kept).

| idea | how we tested | number | why it did not work |
|---|---|---|---|
| **More parallel heap sync** (`HEAP_SYNC_PAR_MIN=512`; the default threshold is 4096 slots) | two owner drives against three base drives; compared at equal load (equal "told" slots) | "compare and write" 14.2 / 11.3 ms vs 6.7 / 7.2 / 5.5; at equal load ×1.8–2.3; heap-sync wait in the frame 15.0 / 12.0 vs 6.4–7.9 ms (owner's drives of 23 and 13 min, 14 Dec, against three base drives of 13 Dec) | Each share was about 20 µs, shorter than waking a worker [hyp.], and the workers are busy recording the title's lists. The submit thread waited for them. `HEAP_SYNC_REPORT=1` was on in the same drives; its share is not separated [est. ≤ 1 ms]. It did not work; the default stays 4096. |
| **Detile at bind time on a separate thread** (`BIND_DETILE`) | same drives | wait +0.86…+1.11 ms per frame; detile on the submit thread did not drop (2.54 / 2.65 vs 1.23–1.82); the extra thread costs 4.0–4.7 ms CPU per frame | Work moved but the submit thread still waits. Effect on route not separated. No gain seen in two drives (not A/B, routes differ); it stays off until a separate measurement. |
| **GS emulation, part B** (rect lists through the vertex pipeline instead of mesh) | code review, then a GPU probe run (`VICTORY_METAL_GS_PROBE`) | rect pixels 2.41 + 0.12 ms, paid by the title's pixel shader; ceiling ≈ 1.1 ms, realistic 0.4–0.8 ms [est.] (one prologue autorun with the probe, 13 Dec) | Code review: our path does not make fragments dearer. About 1 % of the frame for a risky translator change: not done. |
| **Merge draws with mesh pull** (`MERGE_DRAWS`) | owner A/B, 11 Dec | without it GPU −2.1…−3.5 ms (noise), pipelines −29 % | No gain. Removed. |
| **`RR_FRAG_WAIT=3`, `CLAMP_NO_SPLIT=1`** | bench, then owner A/B ×3 | `RR_FRAG_WAIT`: bench −3.6 ms GPU, in play ≈ 0 on average (−4.3, +1.1, +3.2); `CLAMP_NO_SPLIT`: frame +0.4, GPU −2.1 without it — noise | Neutral in play. They stay in the base and may only be removed together. |
| **Unmapping on placeholder `VirtualFree` as the cause of the memory leak** (`XMEM_UNMAP_PLACEHOLDER`) | code review, a fix behind a switch, counters of free paths and buffer sources in a drive | the game's sections were 4 buffers, 4679 MiB, outside the pool; the pool grew from typed shadow buffers: 2737 → 15243 (171 → 953 MiB) in 15 min of one drive (14 Dec); 17 159 (1073 MiB) at 23 min | Placeholder reservations are rare with Metal. The leak is elsewhere and is fixed (see §4). |
| **Write-order barriers from a sibling fork** (`uav_order`, upstream 254ad95) | code reading | 0 ms: our write-order barriers exist only under `VICTORY_HALVES_ORDER=1`, off in the base; among the top-20 shaders there is only one barrier without a UAV fence | Nothing to remove. Closed without code. |
| **Fewer barriers between dispatches** (a "ComputeWave"-style barrier pass) | trial run, 10 Dec | removable barriers 0 of 32 558; the trial cost +2.75 ms and failures | Every dispatch reads and writes "unknown" resources, so no barrier can be proven safe. Not ported. |
| **"MetalFX frame interpolation does not work on M1"** | direct call to `MTLFXFrameInterpolator` outside the game, then in the game | outside: `supportsDevice` = 1, created for 4 colour formats × depth, 0 failures in 18 calls per set, native and under Rosetta (stand outside the game); in the game: 3.74 ms GPU per generated frame, run reached the end (one prologue autorun) | What failed was another port's path through D3DMetal (error `0xbad00000`). MetalFX interpolation itself works on M1 Max. |
| **Prototype: fewer repeated loads in a heavy compute shader** | shader override in the bridge, equal work | +3.4 % (control), +5.5 %, +15.2 % per call | Slower. Spill rose in the same order (304 → 1008 B) [hyp.: longer value lifetimes]. |
| **Writer threads off the submit path** | owner A/B drives, 12 Dec | frame −6.0 ms (76.4 → 70.4), but streaming p95 ×≈ 2 and heap sync +5.8 | Faster frames, worse streaming. Not accepted: the owner ranks streaming above fps. |
| **Spin on `BUILDING`** (`METAL_BUILDING_SPIN=1`) | owner A/B | heap sync +1.03; ≥ 100 ms frames +7.7 pp | Worse everywhere. Reverted. |
| **`HOT_OPEN=2`** | owner A/B | upload +8.7; p99 +26.5 | Worse. |
| **Two async-compute chains in one queue** (`QUEUE_FENCES=ceiling`) | static scene, 2+2 | GPU busy −1.2 ms (noise); idle 2.3 → 11.9 ms | No effect in static scenes; not tried in driving. |
| **Loop constants in registers** (`VICTORY_LOOP_CONSTANTS`, 8 programs) | A/B inside one run, 17 Dec | GPU −0.10 ms (90 %: −0.26…+0.09), the same difference where the change does not apply | Noise. The code stays, off. |
| **Clears that wait past other passes** (`VICTORY_METAL_CLEAR_PAST_PASS`) | A/B inside one run, 17 Dec | passes without draws 28.1 vs 28.4 a frame, 1.12 ms in both halves; 13 704 clears waited, 0 were taken by their own pass | A clear's own pass never comes before the next barrier, so waiting gains nothing. Off. |
| **Clears that wait past dispatches** | code reading | 73 % of dispatches (127 645 of 174 243 in 5 s) read textures by heap index, so their resource list says "any" | Not safe to prove; for the rest the gain would be ≤ 0.05 ms [est.]. Not done. |
| **Culling hidden triangles in mesh pull** | stand in the title's shape (39 passes, 3 315 draws), three runs | 2.25 → 2.14–2.22 ms (1–6 %) at 40 % of the triangles kept; −21…−24 % only where geometry dominates | Under the 30 % threshold: the passes themselves hold the time. Closed. |
| **Fewer command buffers** | stand | gap at a buffer boundary 15.8 µs vs 15.0 µs between two encoders (27.1/27.2, 36.8/35.8) | Nothing to gain. Closed. |
| **"Depth is not compressed on the M1 Max"** | stand | depth targets are already compressed | Wrong premise. Closed. |
| **"Our compute is slower than D3DMetal"** | one trace of each, program by program, 14 Dec | compute 29 vs 35.5 ms: ours is faster; render passes lag about 5.8 ms | Refuted for compute; the render lag is real. |
| **Farther detail** (`VICTORY_LOD_SCALE=1.3`, `VICTORY_VEHICLE_LOD_BIAS=0.5`, 10 texture upgrades a frame) | owner's eye against a base run on the same route, 17 Dec | no visible change; frame +0.3 ms; peak 15.3 GiB | The models are not too coarse by distance: standing still they fill in within about 3 s, so it is a delay. Off. |
| **"The streamer's stages hold the world back"** | a streamer instrument in a drive, 17 Dec | request lists empty while driving (35 of 36 lines), no request older than 1 s | Not our queue. Where the 3 s go is still open. |
| **`FLOAT_EMU=ftz,minmax`** | warm autoruns, 4+4+4 | −0.54 ms frame, under the −0.83 threshold; a code 9 in warm-up | Not a candidate. (The `plain` variant: −1.33 frame / −1.64 GPU, ≈ 2.3σ; in the base since 16 Dec.) |
| **Bounds checks off in eleven more heavy compute programs** (after the eight that have them off) | A/B inside one parked run, 32 windows, 23 Dec | GPU −0.03 ms (90 %: −0.13…+0.06); 0 GPU errors | The offline bench promised fewer instructions and spills in each of them. Static counts do not tell the frame time. |
| **A larger thread group written into heavy compute programs** (512 threads, in the third dimension, so that no thread's number changes; dispatched with their own) | A/B inside one parked run, 24 windows, 23 Dec: nine programs ran with it | GPU **+0.48 ms** (90 %: +0.33…+0.64); 0 GPU errors | The driver does follow: 124 registers a thread at up to 128 threads, 104 at 512, 80 at 640, 52 at 1024. What no longer fits spills to memory and costs more than the extra threads bring. One group alone fell, the one with the luminance grid: −0.18 of 1.02 ms. |
| **"Reads into page lists the title changes after its Submit" as the cause of a crash while driving** | the crash recorder over two drives (327 000 reads), then a check on every such read in a third, 23 Dec | not one read into a page list while driving | The title maps its pages first and reads to addresses. |
| **What lies behind a thing shown right up to its edge in generated frames** | 36 recorded pairs with a known middle frame, with and without it, then recorded bursts | wrong patches 257 / 257, outlines 299 / 298, lone dots 316 / 304, +0.17 ms on the bench | The rim it cuts off is a pixel wide; on a chain-link fence, drawn as scattered points, it left specks. Taken out again (23 Dec). |
| **A wheel told from the road at its foot in generated frames** | 54 recorded pairs with a known middle frame, with and without it, then the game's own consecutive frames | seen from the side, wrong places near the car 205 without it, 189 with it; on the two scenes set aside 9 / 10 | It turned away one frame's sample beside a painted line, and the colour limits left over drew hard olive blocks on the road behind the bumper below a bridge. Holding the ground to its own colour did not bring the count back. Taken out again (24 Dec). |

---

## 3. Mistakes in our process (and the lesson)

1. **Builds during counted runs.** A run in one arm had 5.16 cores of background load (a Rust build in the background). Cutscenes started at 149 s instead of 59–62 s, and the run was useless (prologue autorun, 13 Dec). Bridge builds were also done twice under someone else's lock, and one database reload overlapped a counted run of a static series.
   **Lesson:** the lock is checked in the same command that does the work. Builds use `CARGO_BUILD_JOBS=1 nice -n 19`, and only when the lock is free. A queue runner may drop the lock between runs, so wait for the runner process to exit, not only for the lock file to disappear.
2. **Black screen from a missing translator library.** A run in a fresh worktree had no `wine-cx` in its `target`, so `libmetalirconverter` was not found. Every pipeline was refused (≈ 2600–2900 skipped) and the picture stayed black. At first it looked like an effect of the change under test.
   **Lesson:** a dry run checks that the converter library loads. A run with `skipped_refused > 0` is void.
3. **Auto-press lost.**
   - With `VICTORY_DUALSENSE=1` the HID pad took slot 0 and the keyboard's stand-in pad went away. The script's Enter presses reached nobody. Fix: 882bec21, in the current build; not yet verified in play.
   - When a background build slowed the start, the presses at 20/30/40 s came before the "press a key" screen. Fix: extra presses at 60/90/120 s.
   **Lesson:** check in the log that the title left the menu before you read any numbers.
4. **First start without data.** A run of another port stopped on the first-start menus (licence, gamma) because it was pointed at a data folder that had never been started.
   **Lesson:** use a copy of a data folder that has already been through first start.
5. **"Code 3 in every D3DMetal log".** We counted `Code=3` lines in another port's logs and called them GPU page faults. A real `MTLCommandBufferErrorDomain Code=3` page fault appeared in 1 log of 6 (2 lines). The other lines (16–31 in each of 5 logs, 2 in the sixth) were a different error with the same number: `AGXMetalG13X Code=3 "Unsupported i64 atomic operation"` while building a compute pipeline.
   **Lesson:** match the error domain and text, not the code number.
6. **Comparing drives on different routes.** A new build looked 3.5 ms worse than the base. Part of it was the route: a heavy stretch with GPU 72–74 ms existed only in the new drive. But the heap-sync slowdown was real and was separated at equal load, and the base also had frame generation on. Only heap sync could be separated reliably, by comparing windows at equal load.
   **Lesson:** A/B on one route, or compare at equal load (bins by draws or by slots), and say which numbers are separated and which are not.
7. **Detached chains not dry-run.** A night chain died on a shell quoting bug (`"$@"`) and the Mac stood idle for 1 h 45 min (13 Dec).
   **Lesson:** dry-run every step and run the first command by hand before detaching.
8. **Instrumentation that was not there.** A CPU-load switch was set in a series, but the tree under test did not contain the observer. The flag was in the log, the data was not (autorun series, 13 Dec).
   **Lesson:** a switch counts only if its own output line is in the log.
9. **A histogram read by the wrong edge.** `frame_hist` buckets were read as lower edges for several days, so our "frames of 100 ms or more" were really 90 ms or more. Comparisons held (the threshold was the same everywhere), absolute shares did not.
   **Lesson:** read the meaning of a log field in the code that writes it, not from its look.
10. **A run name already taken.** A new run group got a name an older group already had, so the run would have gone without its switches. A dry run caught it: its switch list was compared against the base.
   **Lesson:** every run group is dry-run and diffed against the base before the series; only its own switches may differ.
11. **A warm-up that warmed something else.** The warm-up for a shader-changing switch ran it as an in-run A/B, which builds the second variant of compute programs only. The counted run then built about 2 950 pixel pipelines while driving, and its numbers were void.
   **Lesson:** warm up with exactly the counted run's switches, until `pipelines_waiting` is 0.
12. **The pipeline archive failed to save.** A draw pipeline that shares a function with pipelines already saved in a segment made the next save of that segment fail (`cannot pack`; 180 failures in 347 resaves, 15–17 Dec). Fixed: a segment with draw pipelines is saved once, and new ones go to a new segment; a stand checks it.
   **Lesson:** count failures in the log lines of every save, not only the first error.
13. **Keeping every texture level without the GPU mip streaming.** `MIP_DROP=0` alone ran out of memory (21.8 GiB, code 8).
   **Lesson:** the code now raises `MIP_DROP` to 2 by itself when the mip streaming is asked for but cannot be set up, and the run script keeps the two together.

---

## 4. What worked

| change | number | switch | source |
|---|---|---|---|
| **Concurrent compute encoders** | without it frame +14.4, GPU +19.5 ms (owner A/B) | `VICTORY_METAL_SERIAL_COMPUTE=0` | owner A/B drive, 11 Dec |
| **Mesh pull** (M1 has no mesh shading: mesh programs run as compute before the pass) | without it (with AHEAD) frame +7.4, GPU +8.8 ms; bench GPU 71.30 → 66.00 | `VICTORY_METAL_MESH_PULL=1`, `MESH_PULL_AHEAD=1`, needs `MSC_FLAGS=0x487` | owner A/B drive, 11 Dec; static bench, 9 Dec |
| **Mesh pull for linked mesh + pixel pairs, and for `SV_ClipDistance`** | linked: un-pulled 144 → 0, frame 57.2 vs 59.3 (one run); in drives (all new switches together, base with frame generation): GPU −1.4…−6 ms at equal draws, of which 1.1–1.5 is frame generation off; linked's own share not separated; idle after pull −1.4…−3.2 ms [est.]. The 57.2 vs 59.3 arm had clip on too (clip did not work then: 38 → 39); clip: 38 → 0 after a fix | `VICTORY_METAL_MESH_PULL_MORE=linked` or `=clip`; both are in the current build and on GitHub (`arch/ports`) | prologue autoruns, one run per arm; owner's drives, 14 Dec, at equal draws |
| **f16 through host conversion + plain legacy multiply** | without them frame +10.0, GPU +12.1 ms (pair not split) | `VICTORY_F16_HOST=1`, `VICTORY_LEGACY_MUL=plain` | owner A/B drive, 11 Dec |
| **Group skips in the half-wave walk** | bench: compute 32.44 → 26.50, frame 69.1 → 64.6 (static only; not measured in driving) | `HALVES_GROUP_SKIP=1` | static bench |
| **Fast detile + background refresh + streaming fast path** | upload −5.1 ms; without `STREAM_FAST` upload +1.7 | `DETILE_FAST=1`, `BG_REFRESH=1`, `STREAM_FAST=1` | owner A/B drives, 11 Dec |
| **Submit thread does not wait for the background view** | wait 0.80–1.17 → 0.17–0.19 ms per frame (−0.6…−1.0) | `VICTORY_METAL_BG_NO_WAIT=1` | owner's drives, 14 Dec, against 13 Dec |
| **MetalFX upscaler + RCAS instead of the title's TAA** | MetalFX 1.89 + RCAS 0.21 ≈ 2.1 ms vs ≈ 4.8 ms for the title's TAA (GPU costs from one measurement, primary log not named); cutscene frame −1.9…−2.2, GPU −2.2…−3.4 (single runs); a head run gave ≈ 0 on the frame | `VICTORY_METAL_UPSCALER=metalfx` | prologue autoruns, single runs, 13 Dec |
| **Frame generation, our own port of a motion-vector generator** | 0.94 ms GPU per generated frame in the prologue, 0.97–0.98 in driving; runs to the end with shader build on its own thread (1214 ms); about 29–30 fps on screen in driving (title + generated frames per second, three drives 13 Dec) | `VICTORY_FRAMEGEN=mvfg` | prologue autoruns, one run each; owner's drive, 13 Dec |
| **Frame generation with MetalFX interpolation** | 3.74 ms GPU per generated frame (one run) | `VICTORY_FRAMEGEN=metalfx` | prologue autorun, one run, 13 Dec |
| **DualSense** (triggers, rumble, haptics) | Wine exposes a 4-channel output of the pad (float32, 48 kHz); haptics over USB only | `VICTORY_DUALSENSE`, `_DS_TRIGGERS`, `_DS_RUMBLE`, `_DS_HAPTICS` | stand tests; full-build prologue autorun, 13 Dec |
| **Memory leak fixed by evicting typed shadow buffers** (in the current build; both switches are in the recommended command of the README) | before: live = made, 2737 → 15243 typed shadows (171 → 953 MiB) in 15 min of one drive (14 Dec), 17 159 (1073 MiB) at 23 min; code 8 (out of memory) after 26–28 min (owner's drives, 13 Dec); one code 8 at 11 min in a drive of 14 Dec (cause not established). After: two prologue autoruns (≈ 7 min each): 1261 of 1361 and 1321 of 1415 evicted, 94–100 live (6.1–6.5 MiB), sweep ≤ 53 ms on its own thread; 0 and 1 GPU errors (an early code 9 at load, seen in runs without eviction too); confirmed in play: 28 minutes on 17 Dec without out-of-memory, peak 15.3 GiB | `VICTORY_SHADOW_TYPED_EVICT=120`, `VICTORY_SHADOW_TYPED_REFILL=1` | before: owner's drives, 13–14 Dec; after: two prologue autoruns with eviction |
| **Mip streaming on the GPU** (from WinMac) | pair of drives, 17 Dec: frame 66.8 → 64.2 ms, frames of 90 ms or more 11.4 → 6.0 %, inspect + wait in heavy windows 4.2 → 1.1 ms, peak 16.0 → 15.0 GiB, 0 out-of-memory; owner: smoother, the world loads in better. With it every texture level is kept (`MIP_DROP=0`): sharp loading-screen art | `VICTORY_MIPS_ON_CARD=1` with `VICTORY_METAL_TEX_MIP_DROP=0` | owner's drives, 17 Dec |
| **Bounds checks off in four shadow programs** | GPU −1.17 ± 0.21 ms (A/B inside one run, 12 of 12 programs built both ways); the volumetric-light list gave −0.09 ± 0.14 and was not taken | `VICTORY_METAL_NOBOUNDS=<4 hashes>`, `VICTORY_METAL_NULL_GUARD=1` | owner's drive, 17 Dec |
| **Bounds checks off in four more programs** (particles, projected decals, a classified gather, a draw batch) | GPU about −1.4 ms (90 %: −1.7…−1.1; A/B inside one parked run, and against two unchanged runs); 0 GPU errors | `VICTORY_METAL_NOBOUNDS=<8 hashes>` | parked runs on copied saves, 22 Dec |
| **An even rhythm of generated and real frames** | the real frame off the middle between its generated neighbours: 9.6 ms with a share of 0.80, 4.6 with `even`, 2.6 with `seen` (three by turns in one run, frames of 57 ms); it is shown 13 ms later | `VICTORY_FRAMEGEN_QUEUE=1`, `VICTORY_FRAMEGEN_PACE=seen` | one run by turns, 23 Dec |
| **The car's own shadow whole in generated frames** | 24 of 24 recorded driving frames better by eye; the game's own pictures equal the bench's in every pixel; generation 2.6 → 3.2 ms while driving | `VICTORY_FRAMEGEN_LIGHT=1` | a drive on copied saves, 23 Dec |
| **The road the car hides, remembered** | wrong patches around the car in 39 held-out pictures a scene, made from every second frame of recorded drives: 103 → 37 on a highway, 227 → 118 in traffic, 47 → 29 below a bridge, 201 → 183 in a street under trees; drawn drive: behind the bumper 13.7 → 8.0 levels off, with a bridge's shadow across it 10.5 → 5.4, beside near posts 11.2 → 3.4; +0.6 ms of GPU time a generated picture over 26 scenes (2.83 → 3.43), +0.24 to 0.33 with a full memory | `VICTORY_FRAMEGEN_ROAD=1` | drives on copied saves, 23 Dec |
| **Wires as lines before the upscaler** | how much a wire's darkness jumps along its length, levels of 255, in recorded frames through the same upscaler: 15.3 → 7.5 at a U-turn, 14.0 → 6.8 at a plaza; with the next row 0.21 to 0.32 ms of GPU time a real frame in the first bench runs, 0.22 to 1.00 in the last one (ten scenes), where the rows after it saved 0.09 to 1.09 ms a generated picture | `VICTORY_METALFX_WIRES=1` | recorded drives, day and night, 23 Dec |
| **Shadow edges without their checkerboard** | the hatching is gone from soft shadows in motion; with the row above, the fine detail of open road in the title's own pictures is 0.1 to 1.7 % lower on average in each of nine scenes, 3.4 % at most in one place | `VICTORY_METALFX_DITHER=1` | recorded drives, 23 Dec |
| **Fine detail in generated frames** | median of the title's own detail, 36 recorded pairs with a known middle frame: far away 0.74 → 0.80, road 0.61 → 0.66; with the row below: wrong patches 490 → 396, outlines 437 → 372, lone dots 315 → 303, mean error 4.16 → 4.01, generation 3.80 → 2.86 ms on the bench | `VICTORY_FRAMEGEN_DETAIL=1` | held-out pictures, 23 Dec |
| **Road in tree shade whole in generated frames** | 13 recorded pairs with a known middle frame: wrong patches near the car 143 → 109, elsewhere 235 → 180; mean error 7 % lower, 1.3 ms less GPU time for such a frame | `VICTORY_FRAMEGEN_SHADE=1` | held-out pictures, 23 Dec |
| **Road between street lamps carried along** | drawn drives with a known middle frame, road nearer than 25 m: night at 0.8 m a frame 5.1 → 0.4 levels off from behind the car, 2.1 → 0.7 from the driver's seat; not measured in the game yet | `VICTORY_FRAMEGEN_SHADE=2` | drawn pictures, 27 Dec |
| **Other cars where they were** | drawn drives, the other cars: day 7.3 → 4.1 levels off from the driver's seat, 8.1 → 3.1 from behind the car; night 3.3 → 2.1 and 2.6 → 1.3; not measured in the game yet | `VICTORY_FRAMEGEN_TRAFFIC=2` | drawn pictures, 27 Dec |
| **The road behind the car at night** | drawn drives from one street lamp to the next, plainly wrong share of the road behind the car: 14.0 % → 3.0 % at 2.0 m a frame, 15.7 % → 2.5 % at 2.6 m; by day 2.0 % → 1.4 %; not measured in the game yet | `VICTORY_FRAMEGEN_LAMP=2` | drawn pictures, 27 Dec |
| **Fast reciprocals** | GPU −1.0 ms in a direct pair (90 %: −2.2…0.0), −1.5 ms against four base runs (−2.3…−0.7); both runs with it faster than every base run; no GPU errors, no visible change | `VICTORY_RCP_FAST=1` | owner's drives, 17 Dec |
| **Streaming batches in WinMac's order** | owner: the world fills in sooner, fps higher; large batches' status latency p50/p95 18/114 vs 22/121 ms; the frame gain is within noise | `VICTORY_DSTORAGE_BATCH=1` | owner's drives, 17 Dec |
| **The 17 Dec base in a long session** | 28 minutes of classic title gameplay: 19.5 fps, median frame 50.1 ms, 1% low 10.5 fps, GPU 47.8 ms, 0.7 % of frames at 100 ms or more, peak 15.3 GiB, no crash, no out-of-memory, one GPU error without effect | the README's command | owner's session, 17 Dec |
| **CPU I/O: libdeflate + inflate cache** | libdeflate 2.23× faster than miniz under Rosetta, byte-identical; frame not measured (one run with all switches; no A/B); inflate cache 11 % hits, 2049 MiB reused in one run | libdeflate, `INFLATE_CACHE`, `BCPACK_DIRECT`, `QOS`; in the current build and on GitHub (`arch/ports`), all off by default | decompression stand outside the game; full-build prologue autorun, one run |

---

## 5. Where to go next (17 Dec)

Where the frame goes in the 17 Dec base: the GPU mostly waits. Arithmetic is busy 14 % of the time in pixel work and 20 % in compute, memory bandwidth does not limit. 8.2 ms of the 38 ms of compute a frame run with the GPU less than 3 % full: the last threads of a launch hold it. Inside command buffers 6.0–6.8 ms a frame are gaps between passes; between buffers the GPU idles 3.3 ms a frame on average, mostly in rare holes longer than 1 ms.

| idea | why | expected [est.] | status |
|---|---|---|---|
| **Rectangles without mesh emulation** | three rectangle passes after compute go through the mesh path; on a stand in their shape the buffer costs 3.53 ms that way and 0.36 ms as plain vertex draws | −0.8 ms, ceiling −1.6 | stand passed; in work |
| **Volumetric light without a fence** | the light program is more than half empty; a variant without the fence spills 208 B instead of 352 | −0.5, ceiling −1.2 | in work, A/B inside one run |
| **Light estimate every other frame** | the ambient estimate is recomputed every frame | −0.35, ceiling −0.5; the light lags one frame | in work, the owner judges the picture |
| **Fewer barriers in the two heaviest shadow programs** | they sit at an even 8 % fill with no tail | −0.4, ceiling −1 | in work |
| **Holes of more than 1 ms between buffers** | 2.7 ms of the 3.3 ms of idle; their cause is not proven | an instrument first | in work |
| **Copies inside the compute encoder; pull kernels in their own preparation encoder** | gaps before blits and before mesh pull | −0.3…−0.4 each | in work |
| **The 3 s until models fill in** | the requests do not wait in our queue; one read of 250–450 ms holds the batches behind it in 40 % of driving windows | an instrument of batches first | open |
| **Hitches right after the start** | long frames follow the heap sync (correlation 0.72), not the GPU (0.41) | a pair of runs without `MIRROR_PUT_OFF` + `BUILDING_SHORT`, 0 lines of code | open |
| **New launcher** | the current launcher is out of date | — | in progress: core team |
| **Pixel programs without bounds checks** | the drawing passes take about 8 ms of pixel work | at most −0.5 | an idea, 23 Dec; null descriptors need the guard |

Still open from 14 Dec: heap sync fixes V and B, skipping textures that did not change, and the encoder-order changes from a reviewer's branch (`CB_CARRY` + `BLIT_KEEP`).
