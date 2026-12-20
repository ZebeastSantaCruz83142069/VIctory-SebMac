# M1 Max field notes

Observations from running the `baja` profile on an M1 Max (32-core GPU, 64 GB) over several sessions. Each item says how
sure it is: **measured** (a number from a run log), **observed** (seen on screen or in behaviour, one machine), or
**unproven** (a hypothesis). Nothing here changes the build; it records what was learned so the next person does not
repeat it.

## Launching: two traps that look like a slow or broken build

| Symptom | Cause | Status |
|---|---|---|
| 1 to 2 fps, log says `host D3D12 device ready` | Launched through `play-main-mac.sh` without `VICTORY_GPU=metal`, so the slow D3DMetal path ran | measured |
| Black screen, pipelines refused | The Metal bridge DLL (`target/metal-forja`) or `VICTORY_MSC_LIB` is missing | observed |

Use `tools/macos/forjavi-play.sh <profile> <exe>` and check the log first: the line `host D3D12 device ready` means the
wrong path.

## A cold start looks hung and is not

After a relaunch the shader and texture cache refills. On an M1 Max the first minutes show a black screen, a GPU at
0.8 to 1.8 ms a frame and a steady 30 fps (the loading and menu state). In one run it took about five minutes before the
world rendered (observed). Watch `metal frame summary`: while `wrapped_mib` is still growing and `gpu_ms` is near 1, it
is loading.

## Mouse stuck to the window

Cause (read from `crates/victory-hle/src/modules/gameinput.rs`): while the window has focus the build holds the cursor at
the window's middle to turn the mouse into the right stick, and there is no release key. Cmd+Tab frees it. This is the
build, not Wine.

Workaround: `VICTORY_MOUSE=0` leaves the mouse out (the code checks for exactly `0`). `VICTORY_MOUSE_SENS` scales the
look when it is on. A release key (as WinMac and MacBox have: click to capture, F8 or Option+Esc to release) would fix it
properly but needs a rebuild. Status: workaround observed to work.

## Dark world

With `VICTORY_AMBIENT=estimate` the launcher shipped a floor of 0.1 and a night level of 0.01, below the documented
0.3 and 0.05. Car bodies, asphalt and night streets render nearly black. Raising both to the documented values brightens
the picture with no change to fps in the spot compared (11 to 13 fps before and after, GPU 65 to 90 ms; one run each).
See the pull request that changes them.

## GPU page fault (code 3)

`kIOGPUCommandBufferCallbackErrorPageFault`: the GPU reads memory the bridge already released. One run faulted after
about 6 minutes. `VICTORY_METAL_HOLD_RELEASE=1` holds released memory until the GPU is past it. Runs with it on, 15 and
then 30 minutes, showed no fault and `gpu_errors=0` (**unproven**: the fault is random and the faulting run was short).

## Memory pressure

A cold game process held 13 to 14 GB with swap at 8.7 of 10 GB and about 20 MB of free pages (measured with `vm_stat`
and `sysctl vm.swapusage`). A local LLM server must be stopped first; with one running, the Mac swapped heavily.
Frame time in the same period was 7 to 10 fps against 11 to 13 earlier, but the scene also differed (dense foliage
against a parking lot), so memory is a suspect, not a proven cause.

## Reading frame time

`gpu_ms` close to `frame_ms` means GPU-bound (it was, 65 to 136 ms in the world). `upload_ms` spikes are first-time
texture uploads and `pipelines_waiting` above 0 is first-time shader builds; both explain a hitch once, then go away on
a warm cache. Compare runs at the same place: a dense hillside costs about 20 to 40 ms more GPU time than a lot.

## Checking colour without looking at pictures

A script can capture the game window (`screencapture -x -o -l <window id>`) and print the share of coloured pixels that
are green, purple and red by hue (saturation above 0.25). On a vegetated hill green should lead. In one session the
frame read 0.2 % green and 53 % purple/magenta where the trees should have been green, a finding that is **observed
and unexplained**: it is not yet known whether it comes from a texture format, a shader translation or an ambient
setting, so it is recorded here as an open problem.

## Where M1 sits against the field (MetalWatch, 12 December)

On M1 Max this build is the fastest listed (14.7 fps median, 16.4 max, development `eddccd8`), ahead of MacBox GDK
srt54558 (8.2) and 0xjohnny (about 10). The 25 to 36 fps entries are M4 and M5 Pro, a different GPU class.

## 17 December: about 20 fps real, about 44 fps with frame generation (M1 Max 64 GB)

Build: `development` `be5a7171`, MacBookPro18,2 (M1 Max, 32-core GPU, 64 GB), macOS 27.3. Profile `recomendado` with
every switch of the README's 17 December command, plus frame generation and the DualSense set:

```sh
VICTORY_OUTPUT=1920x1080 VICTORY_UI_SIZE=1920x1080 VICTORY_MIPS_ON_CARD=1 VICTORY_METAL_TEX_MIP_DROP=0 VICTORY_METAL_TEX_MIP_COPY_REMADE=1 VICTORY_PIPELINE_WAIT_MS=5 VICTORY_METAL_MSC_FLAGS=0x487 VICTORY_METAL_SERIAL_COMPUTE=0 VICTORY_METAL_MESH_PULL=1 VICTORY_METAL_MESH_PULL_AHEAD=1 VICTORY_F16_HOST=1 VICTORY_LEGACY_MUL=plain VICTORY_HOST_DAZ=1 VICTORY_HALVES_GROUP_SKIP=1 VICTORY_METAL_CLAMP_NO_SPLIT=1 VICTORY_METAL_RR_FRAG_WAIT=3 VICTORY_METAL_HOLD_RELEASE=1 VICTORY_METAL_STREAM_FAST=1 VICTORY_METAL_TAKE_DIRTY_BATCH=1 VICTORY_METAL_DIRECT_READ=1 VICTORY_METAL_VIEWED_FAST=1 VICTORY_METAL_DETILE_FAST=1 VICTORY_METAL_BG_REFRESH=1 VICTORY_FAST_MINMAX=1 VICTORY_HALVES_FAST_FIRST=1 VICTORY_MSC_STAGE_FLAGS=1 VICTORY_METAL_MERGE_PASSES=1 VICTORY_METAL_RT_LAZY_USAGE=1 VICTORY_METAL_UPSCALER=metalfx VICTORY_TURN_LIMIT_PATCH=1 VICTORY_SHADOW_TYPED_EVICT=120 VICTORY_SHADOW_TYPED_REFILL=1 VICTORY_MIRROR_PUT_OFF=1 VICTORY_BUILDING_SHORT=1 VICTORY_METAL_MESH_PULL_MORE=clip,linked VICTORY_FLOAT_EMU=plain VICTORY_METAL_CLEAR_PAST_BARRIER=1 VICTORY_METAL_TILE16=1 VICTORY_DSTORAGE_INFLATE=libdeflate VICTORY_DSTORAGE_INFLATE_CACHE=256 VICTORY_DSTORAGE_BATCH=1 VICTORY_METAL_NULL_GUARD=1 VICTORY_METAL_NOBOUNDS=922e1d0ee1e19a85,be6ce5d849d51127,ab5455fc6abb804f,191ecaed66eea3b1 VICTORY_RCP_FAST=1 VICTORY_METAL_BLEND_ONES=1 VICTORY_VIEW_SHAPE_PADDING=2 VICTORY_METAL_INIT_PROBE_RAYS=1 VICTORY_CONSERVATIVE_HIZ=1 VICTORY_AMBIENT_FLOOR=0.3 VICTORY_AMBIENT_SKY=0.36,0.05,0.4 VICTORY_METAL_CPU_TIMES=1 VICTORY_METAL_GPU_TIMES=1 VICTORY_METAL_QUEUE_STATS=1 VICTORY_METAL_SEND_REPORT=1 VICTORY_METAL_DELIVERY_LOG=1 VICTORY_DSTORAGE_STATS=1 VICTORY_CPU_LOAD=1 VICTORY_METAL_CACHE="$HOME/zverdvd-cache"  \
VICTORY_FRAMEGEN=mvfg \
VICTORY_DUALSENSE=1 VICTORY_DS_TRIGGERS=1 VICTORY_DS_RUMBLE=1 VICTORY_DS_HAPTICS=1 VICTORY_AUTO_DRIVE=0 VICTORY_PROMPTS=auto \
tools/macos/forjavi-play.sh recomendado 'Z:\path\to\the\game.exe'
```

| | Value | Source |
|---|---|---|
| Real fps in the world, warm cache | about 20 (14 to 20 by scene) | the title's counter, the log's `metal frame summary` |
| Shown fps with `VICTORY_FRAMEGEN=mvfg` | up to about 44 in game | the title's counter (owner, self-reported) |
| GPU a frame | 40 to 53 ms | log |
| Whole session median (menus included, 397 lines) | 18.4 fps, p90 28.5 | log |

What mattered on this Mac:

- **The README's whole switch list, not the profile alone.** `forjavi-play.sh recomendado` by itself drew at 853x480
  for a 1280x720 output and ran 8 to 10 fps; with the full list (1920x1080 output, 1280x720 drawn, MetalFX) about 20.
- **`VICTORY_METAL_CACHE` set to a folder that persists.** Without it nothing was reused (3,933 shaders built, 0 from
  cache). The first warm-up with it took about 10 minutes with `pipelines_waiting` up to 2,700 and single compute
  programs of 3 to 14 s of compile work (multi-second freezes); stand still until it reaches 0, then later launches are
  smooth. About 700 MB of cache after one session.
- **Frame generation.** `mvfg` makes no frames in menus or loading ("without inputs"); in the world it generated
  6,026 frames in the first minutes.
- **Map on the touchpad.** Over SDL/XInput the touchpad does nothing. `VICTORY_DUALSENSE=1` maps touchpad click and
  Create to View (map); it needs `DisableHidraw` = 0 under `HKLM\System\CurrentControlSet\Services\winebus` in the
  play prefix (it was 1 here).
- **Audio lags while shaders build** (the CPU is busy with them); it recovers once `pipelines_waiting` is 0.
