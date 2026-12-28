# Source credits and import notes

VIctory-SebMac starts from a clean source snapshot of the ZverDVD R6 line at `a78bb465a9a6c2ed79dd3f3dbaf28889ab80f707` with the local R7 Build C work in the GPU, DirectStorage, profile, bridge and tests. Its two Objective-C launchers and macOS packaging tools come from the R7 project. Historical commit IDs in the documentation refer to upstream checkouts. This repository starts a new history to exclude personal data and binary inputs.

The public fork substitutes exact fingerprints for selected original instruction windows, defaults to private development paths and adds synthetic launcher tests. The upstream fleet workers and scheduled workflows are omitted. The historical notes describe prior versions. Their performance numbers do not establish R7 performance.

## F7 Cockpit local edition

On 27 December 2026 the SebMac camera module was adapted from [vodka-macos](https://github.com/mathiash98/vodka-macos) and the native selector design by the LARP contributors, under GPL-3.0-or-later. Relevant upstream files are [the build table](https://github.com/mathiash98/vodka-macos/blob/main/crates/larp-game/src/hooks.rs), [the controller](https://github.com/mathiash98/vodka-macos/blob/main/crates/larp-hle/src/firstperson.rs), [startup](https://github.com/mathiash98/vodka-macos/blob/main/apps/larp/src/hooks.rs) and [the x64 calling convention](https://github.com/mathiash98/vodka-macos/blob/main/apps/larp/src/camera_x64.s). The compatibility profile was cross-checked against [WinMac 60f9694c](https://github.com/sahib453/WinMac/blob/60f9694c1668e1c1695d4738649df8d7d67c875d/crates/winmac-game/src/hooks.rs). These contributions retain their authors’ copyright and GPL-3.0-or-later terms. See [LICENSE](LICENSE).

SebMac uses its own loader and F7 Race menu. Local changes include verification of both code ranges and the entry fingerprint, per-camera restoration, checks on live view storage, session-only controls, the Metal row and regression tests. No third-party camera binary or title content is included.

## Upstream work

See the [original ZverDVD credits](ZverDVD.md#credits-and-origins) and [change history](WHATS-NEW.md) for authors, components and source revisions. Preserve the original file-level notices.

- [ZverDVD](https://github.com/Animacustoms/ZverDVD_M1_Max), [ForjaVI](https://github.com/devkingsos/ForjaVI), VIctory and ApplePickerVI by halfwave50, Marvis, Pragyaan Gaur, maxdp66 and their contributors.
- The macOS work includes contributions attributed upstream to [vodka-macos](https://github.com/mathiash98/vodka-macos), [WinMac](https://github.com/sahib453/WinMac), Native-Victory-macOS, notmytempo and other ports named in the source. See [Metal architecture](docs/metal/ARCHITECTURE.md) and [macOS notes](docs/macos.md).
- The [texture layout implementation](crates/victory-formats/src/texture.rs) retains the AMD address library notice. The XMA implementation credits FFmpeg’s [WMA Pro decoder](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/wmaprodec.c) and [data tables](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/wmaprodata.h). See the [decoder](crates/victory-formats/src/xma.rs) and [tables](crates/victory-formats/src/xma/tables.rs) for the authors and original license.
- BCPack support requires a compatible table supplied locally by the user. The table is excluded from v0.1.4 and its license. See the [asset policy](docs/asset-policy.md#bcpack).
- The optional Wine Bluetooth patch is credited to u4pak, revision `50e629b5`. External tools and libraries retain their respective terms. This repository includes no Wine installation, Apple framework, console SDK or game distribution.

## R7 integration, December 20, 2026

The DirectStorage submission queue reuses its command buffer following
[WinMac v0.1.14](https://github.com/sahib453/WinMac/blob/77ead6e17fe84a29287cf933c5a7d4d194a7743d/crates/winmac-hle/src/modules/dstorage.rs).
Copyright © 2026 WinMac contributors, GPL-3.0-or-later. The R7 adaptation
keeps the existing held-read ordering and tests it across two queues.
The reporting interval correction is local to R7.

## Local work after R7, December 21, 2026

Each change below is behind a switch that is off by default
([switches](docs/macos.md#optional-switches-for-slow-storage-low-memory-and-speed)).
The revisions are of [WinMac](https://github.com/sahib453/WinMac), copyright
© 2026 WinMac contributors, GPL-3.0-or-later; the authors and credits are those
its commits name.

| Revision | Author | What was taken | Here |
| --- | --- | --- | --- |
| `3c6cd9a38703f770dc67d6105e3e601f55eacf1b` | Parsa Jiravand, crediting geektechniquestudios and rinsrevenge | The fog classifier's fix (its words, length and FNV-1a) | `VICTORY_FOG_FIX`, `crates/victory-shader/src/emit/fixes.rs`; part of the shader cache's key |
| `49279d00e` | Parsa Jiravand, crediting Nerr, aqu1nex, TibixDev, iceboerg00 and PoolBoyVI | The water's fixes (their words, lengths and FNV-1a, and the ray-ID test of the resolve's fallback searches) | `VICTORY_WATER_FIX`, `crates/victory-shader/src/emit/fixes.rs`, `lower.rs`; part of the shader cache's key. Passed as an option, not a thread-local |
| `d89a21922126b1c04e489f6c65a18b55dcbb7044` | dartersfloss | The partial-unmap part of its textures; the idea that a released address pair is cleared only when the GPU is done with it | `VICTORY_METAL_PARTIAL_UNMAP`, `VICTORY_PAIR_LATE_NULL` (own implementation). Its page-table ordering and defaults are not taken |
| `c83faa494450e58fea78b538dce6f2f770a85986` | dartersfloss | The order of the span list's lookup (a reader first) | `metal/memory.rs`. Its canonical spans are not taken |
| `3056cd66baa5ea5f734658904673a8ba76b1c890` | dartersfloss | Barriers after listed compute programs and after clears of writable views | `VICTORY_METAL_BARRIER_AFTER_PIPES`, `VICTORY_METAL_CLEAR_BARRIER` |
| `97d37940aaad700a31fb5aeb1d150e2d7e472985`, `722b6dde5702777d2a3956c54ec60223e244522b`, `7a35ca2ec62a4beca1828cdce14ef9a3677a7c9e` | Julian; dartersfloss | The upscaler's colour input kept from going below zero | `VICTORY_METALFX_CLEAN_INPUT` (own pass; NaN and infinity too) |
| `d58509e1fc4c166739a19e3df516728f1a0b58b1` (the tree's `list/metal.rs`) | WinMac contributors | Integer render targets cleared with integers | `VICTORY_METAL_INT_CLEARS` |
| `4916bf91291575c7b1f70a358a616df577093be6` (pull request 301, not merged there) | froziiik | That the title lowers texture detail above a speed, and where it keeps the speed | `VICTORY_SPEED_DETAIL_PATCH`, `crates/victory-loader/src/speed_detail.rs` (own implementation: one branch, not the held threshold) |
| `1a780cc2a8390280516d2bc631384bf7883d9fbb` (pull request 522, not merged there) | hugomoran159 | A pixel program of our own for depth-only draws under a sample mask; variants made off the recording thread at a draw's first need, the draw whole until then; nothing drawn under an empty mask | `VICTORY_LOD_MASK_ALL`, `crates/victory-shader/src/emit/coverage.rs` (own implementation: the mask is the draw's, not the pipeline's) |
| `0e60f9706166f2c4be7a2c7efa17f3584cfe51ce` | sahib453 | That the title draws its overhead wires with conservative rasterization, and that they break into dashes without it | `VICTORY_METAL_CONSERVATIVE`, `crates/victory-shader/src/emit/touched.rs` (own implementation: the pixels are covered in the scene's own draw; no overlay after the upscaler) |
| `2bf381c3e8d762da5d0aca0008663c44a352a139` (pull request 532, not merged there) | 2vv22mchg6-star | The geometry program that stands in for conservative rasterization where volumes are sorted into a grid, the rule for the pixel programs it suits, and their tests | `VICTORY_METAL_CONSERVATIVE_GRID`, `conservative_gs` and `only_flat_inputs` in `crates/victory-shader/src/emit/rect.rs` (changed: the grid's size is an argument; the pixel program's inputs are read by our own code) |
| `ec2ea91f1d63de270a8f6a34e0deace1efe5946a` (`window_scale`) | sahib453 | The Metal layer at its window's backing scale | `VICTORY_METAL_RETINA`, `tools/macos/metal-bridge.sh` (own code; the FPS pill scaled with it) |

The grouped page mapping (`VICTORY_RELEASE_TOGETHER`), the probes
(`VICTORY_POP_WATCH`, `VICTORY_MIP_TIMES`) and the counters are local.
MacBox (`35064f5`) and ForjaVI (`505815a`) were read as well; nothing of
theirs was taken in this work.

## Selected changes through ZverDVD 0.4.0

The first two integration groups select 35 and 22 changes from Twister and
the [ZverDVD contributors](https://github.com/Animacustoms/ZverDVD_M1_Max),
GPL-3.0-or-later. Of these 57 changes, 55 were already in the history of
[0.3.3](https://github.com/Animacustoms/ZverDVD_M1_Max/tree/zverdvd-v0.3.3).
The two later additions were recording thread priority (`32bf1a21`) and typed
heap cache entries (`4057b0d2`). Further adaptations are credited separately below.
The reference for [0.4.0](https://github.com/Animacustoms/ZverDVD_M1_Max/releases/tag/zverdvd-v0.4.0)
is `f9398e67d2641ce0115c552e55bfd079f676d130`.
See the [macOS notes](docs/macos.md#selected-zverdvd-changes).

| Revision there | What was taken | Here | Taken there from |
| --- | --- | --- | --- |
| `477221ad`, `b0e5b281` | Compute programs whose light is replaced anyway are not run | `VICTORY_METAL_SKIP_DISPATCH` with the original 61 entries reduced to 33 below | |
| `010f2adc`, `eeee538b` | Rectangle lists drawn by their vertex programs | `VICTORY_METAL_RECT_VERTEX` | |
| `85973c6f` | Compute programs without the converter's bounds checks, their buffer writes guarded | `VICTORY_METAL_NOBOUNDS_ALL` | macbox-gdk #279 |
| `f8c2a07c`, `cc097cb2` | First reads without a fence, copies inside compute encoders, one encoder for a pass's pulled meshes | `VICTORY_NOFENCE`, `VICTORY_METAL_COPIES_IN_COMPUTE`, `VICTORY_METAL_PULL_ONE_ENC`, `VICTORY_METAL_LIGHT_EVERY` | |
| `f8c2a07c` | Slots of their own for lockstep branches | `VICTORY_HALVES_SITE_SLOTS` | macbox-gdk `a7b3583` |
| `5a826da3` and the commits after it | The order in which the title's threads run | `VICTORY_THREAD_PRIORITY=record_high` and its other values | |
| `4968677b`, `4057b0d2`, `2e6082f4` | View records kept by thread, typed buffer views too, counts added up by thread | `VICTORY_HEAP_SYNC_CACHE=thread2`, `VICTORY_HEAP_SYNC_TYPED`, `VICTORY_SLOT_COUNT_LOCAL` | WinMac `875d165` (the cache by thread) |
| `5c68168d` | An unmapping waits for our writes still to come to that memory | `VICTORY_PAID_BEFORE_UNMAP` (on by default) | macbox-gdk #268, `cfec6bc` |
| `638e2d91` | Gathers at a level read no texel outside it | `VICTORY_GATHER_CLAMP` | WinMac `bf755d0` |
| `7584e777`, `14fb6c7f` | The median of a NaN, and the float-to-unorm patch for compute programs | `VICTORY_MED3_NAN`, `VICTORY_MSC_COMPUTE_UNORM` | macbox-gdk #171, `1cbc567` |
| `7a5aec12` | Whole numbers cleared into a normalized texture are its channels' bits | `VICTORY_METAL_UNORM_CLEARS` | WinMac #234, `ef69b38` |
| `4ae21847` | Buffer lookups of aligned addresses have places of their own in a thread's cache | `crates/victory-gpu/src/shadow.rs` | WinMac #328, `fc714a1` |
| `0c66cde1` | SOFFSET counts in the range check of a load from a table in the code | `crates/victory-shader/src/emit/lower/code_table.rs` | macbox-gdk #367, `808ef1b` |
| `04cb5796` | Two moves are no longer patched as `vextracti128` | `crates/victory-loader/src/masked.rs` | WinMac #277, `6df1e28` |
| `553d6ed9` | The release build optimises across crates, in one unit | `Cargo.toml` | WinMac #288 and #224 |

[WinMac](https://github.com/sahib453/WinMac) and
[macbox-gdk](https://github.com/srt54558/macbox-gdk) are GPL-3.0; their revisions are
those ZverDVD's commits name.

After those, on December 25, 2026:

| Revision there | What was taken | Here | Taken there from |
| --- | --- | --- | --- |
| `9ef83950` | The race in the title's range allocator | `VICTORY_RANGE_ALLOCATOR_FIX`, `crates/victory-loader/src/range_allocator.rs` | larp `d3ef0dae`, Victory-xmem #466 |
| `dbdf13d9`, `f0c7e28e` and the commits between them | The title's pauses of the world in the log | `VICTORY_PAUSE_WATCH`, `crates/victory-loader/src/pause_watch.rs` | |
| `078b32fa` | A scratch buffer that grows is held until the GPU is past it | `tools/macos/metal-bridge.sh` | |
| `6b602c0b`, `0a25d060` (its audio part) | The sound's stream retried on a full buffer | `VICTORY_AUDIO_STEADY`, `crates/victory-hle/src/modules/audio/steady.rs` | WinMac `c7590ae`, by sahib453, adapted there from Farhan Akhtar's `4481306` |
| `cb19898a` | The process ended by the system's own call | `VICTORY_EXIT_BY_HOST` (here what was built is saved first) | |
| `a40ef3d2` | The thread that asks for a heap sync makes its shares itself and waits for no helper that has not begun | `VICTORY_HEAP_SYNC_CALLER`, `crates/victory-gpu/src/sync_caller.rs` | |
| `a0753872` | The hair's colour rows are read as their copy is recorded, so that a later frame's rows do not reach it | `VICTORY_HAIR_TABLES`, `crates/victory-gpu/src/hairtables.rs` | vodka-macos `31c12b6`, `2d2073b`, `67ab19f` |

Changed here: the views one title call releases together
(`VICTORY_RELEASE_TOGETHER`) also wait for the writes still to come, and the view
records kept by thread are told of the views a partial unmapping takes away. Where both
trees had fixed the same thing, stores kept inside their views and the barrier after
listed programs, this tree's version stays.

## Additional adaptations for VIctory-SebMac v0.1.4

The following changes draw from [ZverDVD 0.5.0](https://github.com/Animacustoms/ZverDVD_M1_Max/releases/tag/zverdvd-v0.5.0)
(`a55e3017912a4b5745dca0b94076f555b02f5ea5`) and its earlier history. Credit
to Twister and contributors, GPL-3.0-or-later. SebMac carries a selection of
source changes and keeps its own launcher, Standard profile and settings.

| Upstream revisions | SebMac implementation |
| --- | --- |
| `5b33b5ca`, `ed0264e3` | Keep programs needed by the phone display and counter clears. The profile skips 33 replaced lighting programs. |
| `bf907a6a`, `2e45be10` | Keep the most recent typed shadow use and invalidate cached descriptor entries when the last view goes away. Serializing refills of one shared buffer is a local change. |
| `078b32fa` and the 0.4.0 Metal bridge | Retire replaced scaling and frame generation resources after the GPU passes their submission. SebMac orders the retirement queue and resets history on replacement. |
| `bbe5132d`, `42cc5bea` from WinMac `72c1ccb`, and WinMac `97d37940` above | Optional MetalFX input cleanup. SebMac also handles nonfinite values and shares a pass with wire and dither cleanup when available. |
| `5d67cb06` | Optional oldest-first DirectStorage batches, with the existing shortest-first setting retained as the Standard default. |
| vodka-macos `e64c6ae` | Reusable DirectStorage buffers with a local cap on capacity growth. |
| ZverDVD `3fb99a825c0726f37590f8b3aee799c344aab358` | Optional reuse of a compute encoder for mesh pulls. SebMac retains its own batch and synchronization guards. |
| ZverDVD `5ff6e3aed5e19916f74fd5b8cf6e289f4aea9136` | Refresh-aware interpolation threshold and hysteresis for MVFG. The existing presentation pacing remains in place. |
| ZverDVD `0d9d74638b69a52e2448851d6c1ff1b790c46bd1` | XMA decoding tables and arithmetic, with local sample comparisons. See the FFmpeg notices in the decoder. |
| ZverDVD `938704c5b08f8b4c2027bbd01e8141ed2cb0e301` | Optional refresh of the Metal residency request, with local bounds and worker cleanup. |

The static spatial output queue and buffer policy adapt [WinMac's adaptive buffering](https://github.com/sahib453/WinMac/commit/110083958627cde57f77b89b0f853c8331e246ee)
and the [speaker position fallback](https://github.com/sahib453/WinMac/commit/ab50fd9fbe82341fd0eb82111e5edb5ecce56cc2).
Copyright © 2026 goodshepard and WinMac contributors, GPL-3.0-or-later.
SebMac changes include packet ownership, fallback, levels, end-of-stream handling and testing.

The atomic XMA context updates and ready-block refill adapt
[froziik’s WinMac XMA changes](https://github.com/sahib453/WinMac/commit/a5e24fc7372af307c44e3f98b95aeef56d490783).
The mixer wait option adapts [WinMac’s timed wait](https://github.com/sahib453/WinMac/commit/20535cce474f7a78b51b807167ae25ae937fa64a)
and ZverDVD’s sleep implementation. Cell coverage for small light sources follows
[WinMac v0.1.18](https://github.com/sahib453/WinMac/tree/v0.1.18/tools/metal/bridge).
The grouped depth update adapts [bgrishin’s WinMac pull request #652](https://github.com/sahib453/WinMac/pull/652)
(aa76840395df) to R7’s full barriers and existing depth planes. Tiled shadow translation uses
[TeamConceptKR’s scalar-copy analysis](https://github.com/sahib453/WinMac/commit/a8574dfc3c3ed42796a02089363032d828773139).
The optional mono effects ramp follows the
[WinMac v0.1.6 mixer](https://github.com/sahib453/WinMac/blob/v0.1.6/crates/winmac-hle/src/modules/dsp.rs).
Copyright © 2026 WinMac contributors, GPL-3.0-or-later.

## Additional adaptations for VIctory-SebMac v0.1.6

[ZverDVD 0.5.0](https://github.com/Animacustoms/ZverDVD_M1_Max/releases/tag/zverdvd-v0.5.0)
by Twister and contributors, GPL-3.0-or-later, supplies the following changes.

| ZverDVD revisions | Adaptation |
| --- | --- |
| `20af7dc7`, `3519d8d6`, `25588283` | Metal bridge optimization, fault handling priority and pipeline argument plans. The last two follow mattvicemusic’s WinMac [fault priority](https://github.com/sahib453/WinMac/pull/625) (`5f27d1bb`) and [argument plans](https://github.com/sahib453/WinMac/pull/627) (`171f5feb`). |
| `aa5161fc`, `55b1c76e`, `0811594e` | Single primitive writes during mesh processing, edge tests and wide storage for atomic texture updates. The latter follows the findings in [vodka-macos issue 53](https://github.com/mathiash98/vodka-macos/issues/53). |
| `bb0f4626`, `34c640fe`, `999a84f6` | Delayed retirement of typed views and reuse of empty descriptor records. |
| `736a0b03`, `dbd91a46`, `f2e1bb6e` | Recording thread and DirectStorage worker priorities. |
| `4c3aa189` | Optional road normal filtering, based on [vodka-macos](https://github.com/mathiash98/vodka-macos) `1951ae2` and `31f7b40`. SebMac checks the program identifier and a digest of the prologue and four samples before changing reads. |

[WinMac 0.1.18](https://github.com/sahib453/WinMac/releases/tag/v0.1.18)
by sahib453 and contributors, GPL-3.0-or-later, supplies the following adaptations.

| WinMac revisions | Contributors and work |
| --- | --- |
| `5cd282c`, `c227f1c`, `16d6c02` | itar3 and sahib453, optional shader passes for unused values, barriers and cross-lane reads. |
| `1b27597`, `038a342`, `faf0142` | ivibes, exposure timing. sahib453, DirectStorage destination checks. dartersfloss, opt-in cutscene depth workaround. |
| [343](https://github.com/sahib453/WinMac/pull/343) (`32f9d61`), [505](https://github.com/sahib453/WinMac/pull/505) (`d1ede33`) | Alexey, first pipeline use. SimoneBuccolieri, wave32 masks on unused paths. |

The following Wine patches retain the Wine license, LGPL-2.1-or-later.
WinMac [425](https://github.com/sahib453/WinMac/pull/425) (`9658fbe`, 2vv22mchg6-star)
serializes access to device nodes. [237](https://github.com/sahib453/WinMac/pull/237)
(`609f124`) and [243](https://github.com/sahib453/WinMac/pull/243) (`334ec11`), both by Denis,
address spatial stream release and fullscreen coordinates. [326](https://github.com/sahib453/WinMac/pull/326)
(`e160be6`, Andrés Pizá Bückmann) changes the wait-on-address lock after a short spin.
SebMac adapts the incremental Wine build to install the affected components.

The project source is distributed under [GPL-3.0-or-later](LICENSE). Please report missing attribution or provenance information to the maintainer.
