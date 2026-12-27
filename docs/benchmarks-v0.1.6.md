# VIctory-SebMac v0.1.6 on M1 Max

[Release notes](changes-v0.1.6.md) · [Installation](sebmac-setup.md) · [Validation checklist](r7-validation.md) · [Earlier V1.05 playtest](changes-v1.05.md#benchmark-method)

This report records the verified measurements available for **VIctory-SebMac v0.1.6** (`rt-016`, staged from `15a8a48e`; runtime sources match the v0.1.6 release tag because later commits touch only `launcher/app/Resources/start.sh`, `tools/macos/tests/r7-package.py`, and release documentation). It covers first play after normal preparation (`first16r`), shader preparation from empty application caches (`prep016`, `prep106`, and `prep105`), the bounded Wine memory-query microbenchmark, automated GPU/runtime/launcher checks, and earlier non-comparable driving runs for context.

**Matched-route scope note:** Full unattended A/B scripted highway drives comparing `rt-016` (`15a8a48e`) against published `V1.05` (`e4c2aec5`) were deferred after visual verification of `first16r` booting cleanly into the world. Every earlier driving run below is explicitly separated as non-comparable.

## Test conditions

| Item | Value |
| :--- | :--- |
| Machine | Apple M1 Max · 24-core GPU · 64 GB unified memory |
| Display / Metal | Built-in `3456 × 2234` Retina · Metal 4 |
| macOS | `26.6.2` (build `25G83`) |
| Resolution & UI | `1280 × 720` internal render (`VICTORY_RENDER_SIZE` unset / default), `1920 × 1080` output and UI (`VICTORY_METAL_PRESENT_ASPECT=fit`) |
| Upscaling & frame generation | MetalFX upscaling (`VICTORY_METAL_UPSCALER=metalfx`), MVFG frame generation (`VICTORY_FRAMEGEN=mvfg`, `VICTORY_FRAMEGEN_PAIR=1`, `VICTORY_FRAMEGEN_PACE=seen`), `VICTORY_KEPT_MIPS_MB=4096` |
| Audio & presentation | Audio enabled, fullscreen (`VICTORY_METAL_FULLSCREEN=1`), no video/screen capture |
| Candidate runtime (`rt-016`) | `15a8a48e` (`Runtime release v0.1.6`), Wine patch set `281f693304391764fddd8aace42e7063ae39a7d2667e3b9413e66bf71ac179f9`, `zver-r7.sh` SHA-256 prefix `c5df9f27` |
| Reference runtime (`rt-public105`) | `e4c2aec5` (`Runtime release V1.05`), pre-v0.1.6 Wine build, `zver-r7.sh` SHA-256 prefix `b72d6fe8` |
| Wine patch set in `v0.1.6` | 7 patches in `tools/macos/patches/`: `mmdevapi-spatial-stream-release.patch`, `ntdll-futex-lock-sleeps.patch`, `ntdll-skip-host-mappings.patch`, `ntdll-storage-region.patch`, `setupapi-devinst-lock.patch`, `winemac-fullscreen-mask-offset.patch`, `wineserver-view-tree.patch` |
| Launcher | VIctory Launcher 1.1.9 (build 13) |

Key R7 profile (`tools/macos/zver-r7.sh`) changes from `V1.05` (`rt-public105`) to `v0.1.6` (`rt-016`):

- Added (on): `VICTORY_ARGS_PLAN=1`, `VICTORY_DSTORAGE_CHECK=1`, `VICTORY_DSTORAGE_LIMIT=1`, `VICTORY_FAULT_PRIORITY=1`, `VICTORY_HAIR_TABLES=1`, `VICTORY_HIDE_CURSOR=1`, `VICTORY_METAL_PULL_IN_TITLE=1`, `VICTORY_METAL_PULL_ONCE=1`, `VICTORY_METAL_R8_ATOMICS=1`, `VICTORY_SKIP_INTRO=1`, `VICTORY_SLOT_NULLS=1`, `VICTORY_TYPED_VIEW_SWEEP=1200`, `VICTORY_VM_REGION_SHORT=1`.
- Added (off / empty): `VICTORY_NO_DEPTH_WRITE=''`, `VICTORY_ROAD_NORMAL_BIAS=0`, `VICTORY_SHADER_CLEAN=0`.
- Changed: `VICTORY_THREAD_PRIORITY` from `record_high` to `record_fixed`.

See [R7 defaults in v0.1.6](macos.md#r7-defaults-in-v016) for the full list.

<a id="cold-start-world-verification-first16r"></a>

## First play after normal preparation (`first16r`)

The application caches were prepared before play. The OS-level Metal cache was shared with other sessions, so these measurements do not establish an OS-cold launch.

`first16r` ran the release `rt-016` (`15a8a48e`) runtime from an independent clone of the idle seed prefix (`h-seed`) and the freshly prepared `prep016` cache, with `VICTORY_MOUSE=0`, `1280 × 720` render to `1920 × 1080` output (`drawable=4112 × 2580`), on `100 W` AC power (`13/13` polled ticks, `80% → 80%`, `battery_w = 0.0 W`, thermal state `0`). It stayed continuously in the foreground with zero touches (`idle = 98.5 s` prior) until a single trackpad gesture triggered the strict unattended abort at `22.3 s` into the world. **This verifies clean startup, rendering, storage checks, and initial world pacing; it is not a highway driving benchmark.**

| Metric | Value |
| :--- | :--- |
| First input to world | **`19.97 s`** (`VICTORY_SKIP_INTRO=1`) |
| Errors / GPU errors | `0` / `0` |
| Pipelines waiting | `0` in all 4 world summaries (`613` max during loading) |
| Skipped draws (`unmade` / `refused`) | `0.00` / `0.00` |
| Missing / unshown callbacks | `0` / `0` |
| Focus loss / touches before abort | `0` / `0` (aborted by single gesture at `dt = 22.3 s`) |
| Audio underruns / `decode_late` | `0` / `0` (9 whole-run reports, 3 inside world) |
| DirectStorage bounded mode | `True` (`failed = 0`, `dropped = 0`) |
| Destination checks | `asked = 65,536`, `without_wine = 33,004`, `differ = 0` (all intermediate batches `1,024–32,768` also `differ = 0`) |
| Storage, whole run (9 periods) | `111,761` reads; p50 / p95 / worst 5 s p95 / max: `5.4` / `67.1` / `217.9` / `284.8 ms`; worker p95 `1.92 ms` (large p95 `39.5 ms`, small p95 `3.3 ms`) |
| Storage, world 5 s windows (4 periods) | `11,062` reads; p50 / p95 / worst 5 s p95 / max: `0.6` / `25.8` / `217.9` / `249.7 ms`; worker p95 `2.30 ms` (large p95 `26.6 ms`, small p95 `3.9 ms`) |

Frame pacing inside `first16r`:

| Span | Duration | Pictures (title / made) | Rendered FPS | Displayed FPS | Real p50 / p95 / p99 / max (ms) | Shown p50 / p95 / p99 / max (ms) | Gaps ≥90 ms (`/min`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| All world frames | `22.21 s` | `698` (`379` / `319`) | `17.02` | `31.37` | `61.7` / `73.6` / `89.9` / `230.1` | `33.3` / `33.4` / `58.4` / `229.1` | `3` (`8.10`) |
| Steady slice (`dt ≥ 5 s`) | `17.31 s` | `554` | `17.61` | `32.05` | `61.2` / `68.5` / `77.6` / `119.7` | `29.2` / `33.4` / `50.0` / `91.7` | `1` (`3.48`) |

Per-5 s world summaries (`dt`: real FPS / `gpu_ms` / `worst_ms` / `pipelines_waiting` / skipped): `4.0 s`: `15.28 / 50.0 / 538 / 0 / 0`; `9.0 s`: `18.30 / 43.1 / 73 / 0 / 0`; `14.0 s`: `18.91 / 41.6 / 73 / 0 / 0`; `19.1 s`: `16.26 / 58.8 / 74 / 0 / 0`.

## Shader preparation

Three preparation passes completed from empty translation and Metal archive directories on the M1 Max (`macOS 26.6.2`, build `25G83`). Each processed `25,985` shader containers and built all `3,202` matched pipelines out of `28,164` pipelines in the pack (`25,471` graphics and `2,693` compute; `63` depth-stencil, `12` rasterizer, and `91` blend states named). All three reported `3202 of 3202 ready for Metal` and `warm reuse verified`.

| Run | Runtime (commit) | Shader cache key | Translate (s) | Translated / refused | Untracked lane-mask join | Pipelines (s) | Ready | Archive segments | Hits / misses / added | Saves (failed) | Archive saved (MB) | Add / save beside builds (s) | Clock duration (s) | Lock-to-exit (s) |
| :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `prep105` | V1.05 (`e4c2aec5`) | `6552b20428ea70dc` | 112.3 | 25,770 / 215 | 13 | 79.5 | 3,202 / 3,202 | 11 | 673 / 4,904 / 4,904 | 17 (0) | 792.6 | 15.6 / 52.3 | 218 (`3m 38s`) | 222.331 |
| `prep106` | `v1.0.6` dev (`fea51e47`) | `475171ca40fa2131` | 102.4 | 25,782 / 203 | 1 | 143.4 | 3,202 / 3,202 | 20 | 993 / 4,584 / 4,584 | 31 (0) | 785.3 | 15.5 / 59.1 | 258 (`4m 18s`) | 261.446 |
| `prep016` | v0.1.6 (`15a8a48e`) | `475171ca40fa2131` | 90.7 | 25,782 / 203 | 1 | 66.8 | 3,202 / 3,202 | 19 | 923 / 4,654 / 4,654 | 24 (0) | 788.2 | 13.4 / 35.9 | 183 (`3m 03s`) | 188.000 |

Refusal breakdown (all three runs refused `198` containers with no supported stage and `4` reading a lane-mask flag as data):

- `prep105` (`V1.05`): `215` refused (`198` + `4` + `13` untracked lane-mask join).
- `prep106` (`fea51e47`) and `prep016` (`15a8a48e`): `203` refused (`198` + `4` + `1` untracked lane-mask join), translating `12` additional containers.

Notes on these timings:

- `prep106` and `prep016` came from identical translator and Metal bridge sources (`fea51e47..15a8a48e` changed zero files under `crates/`, `apps/`, `metal-bridge*.sh`, `patches/`, `gnullvm-cc.sh`, or `Cargo.{toml,lock}`; `rt-016` differs from `rt-c9` only in `PROVENANCE.txt`, staged header/comment text in `forjavi-play.sh` and `zver-r7.sh`, PE `TimeDateStamp` in `victory_metal.dll`, and Mach-O `LC_UUID`/signature in `victory_metal.so`, while `victory.exe` is byte-identical) and produced the same shader cache key (`475171ca40fa2131`). Because `prep106` ran first, its longer pipeline pass (`143.4 s` vs `66.8 s` in `prep016`) reflects run-to-run variation (for example, OS/compiler state or background load) rather than a code speedup from renaming. Treat pipeline-build duration as one observation per run, not a benchmark delta.
- All three Metal cache directories measured approximately `1.05–1.06 GB` total on disk (`prep105`: `1,058.2 MB` across `4,389` files; `prep106`: `1,050.8 MB` across `4,398` files; `prep016`: `1,053.7 MB` across `4,397` files); the saved archive portion is listed in the table above. `Archive segments` quotes `this run's N` from the preparation log (which includes 1 non-`.metallib` entry above the `10` / `19` / `18` `.metallib` files on disk).
- All three runs reported `0` failed archive adds, `0` failed saves, and `0` saves smaller than the file. `228` depth-only entries were not stored in the archive in each run.
- Because the shader cache key changed from `6552b20428ea70dc` (`V1.05`) to `475171ca40fa2131` (`v0.1.6`), upgrading from `V1.05` triggers fresh shader preparation even with default settings.
- Clock duration is the elapsed time between the first and last timestamps printed in each preparation log (1-second resolution). Lock-to-exit covers the full wrapper run recorded in the serial harness log.

## Bounded Wine memory-query microbenchmark

The updated Wine patch (`tools/macos/patches/ntdll-storage-region.patch`) bounds permission walks for short streaming reads. Validation checked `7,682` equivalent aligned and unaligned queries (including mixed, guarded, unmapped, and file-backed views) with `all query checks passed`, then timed 3 rounds of `4,000` queries each:

| Round | Full (unbounded) | Bounded | Speedup |
| :--- | ---: | ---: | ---: |
| Round 1 | `349.356 ms` | `4.122 ms` | `84.8×` |
| Round 2 | `348.830 ms` | `3.913 ms` | `89.1×` |
| Round 3 | `349.767 ms` | `3.796 ms` | `92.1×` |
| **Median** | **`349.36 ms`** | **`3.91 ms`** | **`89.3×`** |

This is an isolated Wine memory-query microbenchmark, not an end-to-end FPS speedup.

## Manual driving run (`c9p`, non-comparable)

`c9p` ran development revision `fea51e47` (same translator, runtime, and Wine patch-set sources as `rt-016` `15a8a48e`). It is **excluded from matched comparisons** because it used manual input at the start, lost focus outside the toll stretch (`not_front = 82`, `touches = 1,029` in `world`), and polled mixed power (`69` AC / `9` battery ticks, `80% → 80%`, `battery_w = −45.2..0.0 W`). All slices recorded `errors = 0`, `gpu_errors = 0`, `bounded = True`, destination checks `asked = 262,144 / without_wine = 92,334 / differ = 0`, `failed = 0`, `dropped = 0`, audio `0` underruns / `0` `decode_late` whole-run, and `world_s = 20.3 s`.

| Slice | Source | Time (s) | Real / Src FPS | Disp FPS | Real / Src p95 / p99 (ms) | Delivery p95 (ms) | Peak / Show peak (ms) | Gaps ≥90 ms (`/min`) | `nf` / `touch` | Storage reads / p50 / p95 / worst 5 s p95 / worker p95 |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- |
| `entry` | `measure` | 20.92 | 17.07 | 31.20 | 75.1 / 87.2 | — | 124.9 / 91.7 | 1 (`2.86`) | `0` / `80` | `10,650` / `1.4` / `10.2` / `237.9` / `2.00` ms |
| `free_all` | `measure` | 268.89 | 15.84 | 31.60 | 75.8 / 90.5 | — | 1,114.8 / 2,358.4 | 4 (`0.91`) | `32` / `752` | `181,261` / `1.1` / `6.1` / `60.5` / `1.84` ms (lg `22.0`, sm `3.5`) |
| `free_all` | `hitches` (fg) | 258.60 | 15.96 | 31.92 | 77.6 / 95.2 | 75.4 | 144.8 / 91.6 | 1 (`0.20`) | excl. | — |
| `free` (`≥10 m/s`) | `hitches` (fg) | 90.40 | 15.76 | 31.56 | 86.6 / 111.6 | 77.6 | 144.8 / 91.6 | 1 (`0.70`) | excl. | — (disp p95/p99 `41.6` / `41.7` ms) |
| `toll_run` (`39.0 m/s` p50) | `measure` | 37.17 | 15.55 | 31.08 | 76.8 / 92.3 | — | 147.9 / 150.0 | 1 (`1.61`) | `0` / `132` | `47,261` / `1.1` / `9.3` / `38.5` / `2.13` ms (lg `50.5`, sm `4.2`) |
| `toll_run` | `hitches` (fg) | 37.20 | 15.55 | 31.18 | 84.7 / 111.6 | 76.8 | 142.8 / 66.7 | 0 (`0.00`) | excl. | — (disp p95/p99 `41.6` / `41.7` ms) |
| `world` | `measure` | 354.82 | 15.56 | 29.88 | 78.4 / 100.1 | — | 1,114.8 / 13,675.0 | 6 (`1.03`) | `82` / `1,029` | `212,517` / `1.1` / `6.1` / `237.9` / `1.90` ms (lg `26.3`, sm `3.5`) |

Measurement definitions: `measure` reports `handed → handed` intervals including background frames; `hitches` reports pre-queue `put → put` intervals and drops intervals within `±0.75 s` of `top = False` or non-consecutive frame IDs.

## Earlier non-comparable and supporting runs

These earlier runs provide diagnostic context and storage/pacing checks (verified via independent `frame-pacing.py` / `road106.py` recomputation with `0` mismatches, `0` GPU errors, `0` storage failures/drops, and `0` `decode_late`), but they are excluded from matched comparisons for the reasons listed below. Route note: `cb105`, `cb105b`, `c6cold`, and `c6warm` used `toll5.pilot` (`75` lines), while `c7first`, `cr105p`, `cold9`, and `cold9r` used `ac106.pilot` (`70` lines).

| Run | Runtime (commit) | Reason excluded from direct comparison | Key verified metrics |
| :--- | :--- | :--- | :--- |
| `cb105` | Local V1.05 (`53a59f17`, `w3`, `MOUSE=1`) | Earlier revision (`53a59f17` ≠ `e4c2aec5`), `toll5` route, `MOUSE=1`, no storage stats; 6 touches outside road | Road `101.21 s`, `15.74` / `31.47` FPS, p95/p99 `81.3`/`97.9` ms, peak/show `137.2`/`108.4` ms, `>=90` `5` (hitches `4`), AC 100 W (68/68), `world_s` `34.3`, audio underruns `1` world / `2` total |
| `cb105b` | Local V1.05 (`53a59f17`, `cdrive`) | Earlier revision, `toll5` route, AC→battery in world, `not_front=82`, `touches=325` | Road `88.72 s`, `15.50` / `27.34` FPS, p95/p99 `82.5`/`100.7` ms, show peak `6,625.0` ms, `shown90=2`, storage `97,519` reads / `11.6` / `64.4` / worker `3.32` ms, audio `1` world / `2` total |
| `c6cold` | `v1.0.6` dev (`6b4e2164`, `cdrive`) | Earlier dev revision, `toll5` route, AC draining (`−77.3..0.0 W`, 85→80%), `not_front=131`, `touches=309` | Road `128.8 s`, `14.37` / `21.18` FPS, p95/p99 `99.8`/`155.7` ms, show peak `17,279.1` ms, `shown90=22`, storage `104,337` / `163.3` / `1,126.1` / worker `10.38` ms, `world_s` `46.8`, audio `0` world / `2` total |
| `c6warm` | `v1.0.6` dev (`6b4e2164`, `cdrive`) | Earlier dev revision, `toll5` route, **68/74 polled ticks on battery** (80→72%), 6 touches | Road `107.47 s`, `15.46` / `30.91` FPS, p95/p99 `83.0`/`115.3` ms, show peak `283.4` ms, `shown90=17`, storage `93,833` / `77.2` / `357.4` / worker `8.04` ms, `world_s` `32.0`, audio `0/0` |
| `c7first` | `v1.0.6` dev (`bdda438c`, `cdrive`) | Earlier dev revision, `not_front=77`, `touches=72` | Road `92.74 s`, `15.56` / `24.87` FPS, p95/p99 `88.4`/`133.2` ms, show peak `20,220.8` ms, `shown90=15`, storage `96,451` / `77.7` / `539.4` / worker `8.4` ms, `world_s` `30.2`, audio `0` world / `1` total |
| `cr105p` | Local V1.05 (`53a59f17`, `cpad`) | Earlier revision (`53a59f17` ≠ `e4c2aec5`); clean road (`0/0` focus/touches) but `world` had `not_front=73`, `touches=66`, `show_peak=19,000.0` ms, 1 flagged turn (`stopped_s=18.7`) | Road `139.32 s`, `15.63` / `31.26` FPS, p95/p99 `75.1`/`82.7` ms, peak/show `155.1`/`150.0` ms, `>=90` `3` (hitches `2`), storage `116,949` / `9.0` / `48.5` / worker `3.18` ms, AC 100 W (69/69), `world_s` `33.2`, audio `0` world / `1` total |
| `cold9` | `v1.0.6` dev (`fea51e47`, `prep106`, `cpad`) | Aborted `focus lost at 71.2 s` (`TOUCH_OK=1` + active desktop input: 291 total touches; lost focus permanently at `dt=8.48 s`, watcher aborted after 240 samples; game window off-screen so `front_calls=0`) | World `69.2 s`, `12.96` / `25.81` FPS, p95/p99 `190.6`/`250.7` ms, show peak `116.7` ms, `shown90=1`, `not_front=260`, storage `20,933` / `5.9` / `250.8` / worker `2.19` ms, `world_s` `27.5`, audio `2` world / `9` total |
| `cold9r` | `v1.0.6` dev (`fea51e47`, `prep106`, `cpad`) | Aborted `focus lost at 102.8 s` (`TOUCH_OK=1` + active desktop input: 290 total touches; lost focus permanently at `dt=38.93 s`, AC/battery mixed; game window off-screen so `front_calls=0`) | World `102.7 s`, `15.34` / `24.94` FPS, p95/p99 `89.5`/`111.3` ms, show peak `8,591.7` ms, `shown90=1`, `not_front=273`, storage `30,767` / `4.9` / `220.1` / worker `2.08` ms, `world_s` `20.0`, audio `0/0` |

Note on audio underrun counts: `measure.world.underruns` sums only whole 5-second reports strictly inside `world`, omitting loading and tail reports; whole-run totals are shown alongside it above. Note on power polling: `observe109.py` polls adapter wattage every 5th tick; under heavy GPU load the system can draw from battery even while a 100 W adapter is attached (observed in `c6cold` and `cold9`).

## Automated test suites

| Suite | Result | Notes |
| :--- | :--- | :--- |
| Wine + D3DMetal GPU tests (`victory_gpu`) | `1,324` passed, `0` failed, `53` ignored (`152.28 s`) | From `c9all.txt` (identical runtime sources to `15a8a48e`) |
| Wine + D3DMetal HLE tests (`victory_hle`) | `444` passed, `0` failed, `14` ignored (`24.92 s`) | From `c9all.txt` (solo DLL thread-attach check is a subset of these `444`) |
| Asset policy (`cargo xtask policy`) | `835` files ok | Clean source tree check |
| Source checks (`source-check.sh`) | PASS | CPU, storage, Mach permission, pacing, startup, and controller checks |
| Swift launcher checks | `6,499` passed, `0` failed | VIctory Launcher `1.1.9 (build 13)` |
| Start-script checks (`start-script.sh`) | `362` passed, `0` failed | Verified on `6a5bb6cb` (segment-aware archive tag rule) |
| Packaging test (`r7-package.py`) | PASS | Updated for segment-aware `archive_tag_required` check in `start.sh` |
| Metal & visual checks | `9 / 9` exit `0` | `fg-menu`, `fg-motion`, `fg-night`, `lamp-area`, `lamp-contact`, `overlay-alpha`, `upscale-clean`, `upscale-path`, `upscale-tidy` |
| Stamped build & runtime verify | `2,661` files verified | `v0.1.6` manifest prefix `b49def` |

## Limitations

- Single hardware configuration (M1 Max, 24-core GPU, 64 GB unified memory, macOS 26.6.2). Results do not predict performance on other Apple silicon chips, memory sizes, or macOS versions.
- Full unattended A/B scripted highway drives comparing `rt-016` against published `V1.05` (`e4c2aec5`) were deferred after visual verification of `first16r`. These measurements do not establish a matched whole-game FPS delta over `V1.05`.
- Physical controller discovery/input, indoor cutscenes, night lighting, sustained audio listening, and long sessions still need separate evaluation.
- `VICTORY_SKIP_INTRO=1` changes startup sequencing relative to `V1.05`; cold-start times are not strictly apples-to-apples for the intro segment.
- `VICTORY_SHADER_CLEAN=0` remains off after experimental shader passes caused long cold-start pauses on this M1 Max.
- Single-run pipeline-build times vary widely (`prep106` vs `prep016` above); treat them as single observations rather than deltas.
- An intermittent black screen before the menu remains under investigation. HDR10 remains outside this build.
