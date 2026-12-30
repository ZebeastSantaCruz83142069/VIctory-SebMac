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

## Additional adaptations for VIctory-SebMac v0.1.9

On 29 December 2026, the SebMac contributors adapted selected source from
[Animacustoms/ZverDVD 0.6.5](https://github.com/Animacustoms/ZverDVD/tree/098a8d385b0734d7890d6a6d661de3b03434e899)
by Twister and contributors, including work from
[0.6.0](https://github.com/Animacustoms/ZverDVD/tree/a7111f90befba1d9c44a0f21f1280ccc420788a6).
ZverDVD builds on ForjaVI by devkingsos, VIctory and ApplePickerVI.
The port is distributed under [GPL-3.0-or-later](LICENSE).
The original component notices and licenses remain in effect. See the
[upstream credits](https://github.com/Animacustoms/ZverDVD/blob/098a8d385b0734d7890d6a6d661de3b03434e899/docs/CREDITS.md)
and [source notices](https://github.com/Animacustoms/ZverDVD/blob/098a8d385b0734d7890d6a6d661de3b03434e899/NOTICE.txt)
for the authors, revisions and distinction between adapted code and design ideas.

SebMac adapted the renderer for its x86-64 Wine and Metal bridge. Changes include
current-frame wire coverage and depth compositing, stricter selection of small
compute passes, layered ambient lighting, shadow sampling, shader translation
and cache handling, recovery of late texture levels, page mapping, DirectStorage,
explicit 4K output, audio decoding and synthetic test cases. The credits below
cover source in this tree, including optional paths.

The [texture update check](crates/victory-gpu/src/metal/texture.rs) applies
SebMac's existing per-lane comparison more widely, following ZverDVD and
Florida v0.10.2. The optional [burst allocation worker](crates/victory-gpu/src/metal/mip_ahead.rs)
adapts ZverDVD's advance allocation for texture uploads with bounded memory
and a separate pressure check.

### HybridMac attribution and additional terms

On 29 December 2026 SebMac contributors adapted the lost indirect command
handling from HybridMac by bobaknabe (commit `17f0c32`) through ZverDVD.
The changes in [recording](crates/victory-gpu/src/list/metal.rs),
[stream replay](crates/victory-gpu/src/metal/stream.rs) and
[page management](crates/victory-gpu/src/metal/pages.rs) keep a released
count or short record from drawing with unrelated scratch data.

On 29 December 2026, SebMac contributors adapted the wide BCPack decoder
and native half conversion from [HybridMac revision 9921af4](https://github.com/TheHandsomeShr3k/HybridMac/tree/9921af4)
through ZverDVD. The [BCPack implementation](crates/victory-formats/src/bcpack)
uses SebMac's table loader, bounded decoding and scalar fallback.
SebMac kept its existing half arithmetic and added optional nearest-even
rounding in [host16.rs](crates/victory-shader/src/emit/lower/host16.rs).
Additional shader rules for lamp loops, guards, selections, paired barriers
and integer reads follow HybridMac's designs (`9921af4`, `59b50e3`
and `BAR_FUSE`). The following excerpts from HybridMac's `NOTICE`
apply to its contributions.

```text
HybridMac
A modified version (fork) of WinMac v0.1.1, https://github.com/sahib453/WinMac
Copyright (C) 2026 WinMac contributors
Copyright (C) 2026 bobaknabe (https://github.com/TheHandsomeShr3k), for the changes

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See LICENSE.

This program is distributed in the hope that it will be useful, but WITHOUT
ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS
FOR A PARTICULAR PURPOSE.

Additional terms under section 7 of the GNU General Public License, version 3,
for everything HybridMac added or changed after the first commit of this
repository. They do not cover the parts of others named further down, nor the
patches for Wine, which are under Wine's licence.
- 7 b) Keep the author. The line that names bobaknabe stays at the top of every
  file that has it. This line stands in the NOTICE of what you pass on, in a
  place as easy to find, or in the legal notices your program displays:
    Contains parts of HybridMac by bobaknabe,
    https://github.com/TheHandsomeShr3k/HybridMac
- 7 c) Do not misrepresent where it comes from. Nobody else's name goes on it as
  its author, and a changed version says that it was changed.
- 7 d), e) The names bobaknabe, TheHandsomeShr3k and HybridMac say where a
  part comes from. They may not be used to advertise another program or to
  suggest that it comes from us.
```

### Rendering and shader translation

- [WinMac](https://github.com/sahib453/WinMac), copyright © 2026 WinMac contributors,
  GPL-3.0-or-later. The wire overlay follows sahib453 (`0e60f97`, `d58509e1`,
  `07e5f471`, `219b658d`) and 2vv22mchg6-star (`624fbad2`, `165692b1`,
  `af8e61b8`), building on earlier GPL projects identified by WinMac. Other
  contributions include the optional B8G8R8X8 alpha mapping by Alyx-ML (`9aca9480`),
  the optional anisotropy floor by Petre (`7d2b6d9f`, #719), shadow pairs (`313d6f9`), sampler bias (#300),
  the phone camera's linear photo target identified by bgrishin (#533) with
  [copy-back tests](crates/victory-gpu/src/texback.rs) adapted from ZverDVD,
  ordering of compute copies across overlapping Metal buffers,
  descriptor initialization by dartersfloss (#571), the grouped depth update
  by bgrishin (#652, `78110c5b`), one-time draws (#718), streaming (`525a124`),
  App Nap control (`267d93b`), buffer heap sizing, row bounds (#497) and
  ultrawide work (`1e076848`) used in the 4K changes. The resolution code
  builds on avatarmanz/VIctory-7900XTX (`e151e71` and its follow-up).
- WinMac shader work includes itar3's #609–611 with corrections by sahib453,
  TeamConceptKR's scalar-copy walk (`a8574df`), Petre (kali113) on cube
  arrays (#699) and the first active lane (`7303f0d9`, found by alexesprit),
  froziik on guarded work (`63e3a494`, after nerofrizzy/Whiskey),
  jackforlife101 on legacy multiplication (#653) and Alexey on normalized
  products (`c497761`). Table and first-lane passes follow sahib453
  (`67a7236`, `bfe524b`) and ryriiiigh's notmytempo.
- [Florida Driving Sim](https://codeberg.org/RobinWithoutBatman/florida-driving-sim)
  v0.9.1 and v0.10.2 supplied address and typed-buffer optimizations,
  the basis for shared-memory bounds and view reuse, and Metal threadgroup
  sizing. The long frame gap rule adapts Florida v0.10.2 after WinMac #145
  through ZverDVD 0.6.5. [BareMetalVI](https://github.com/BareMetalVI/BareMetalVI)
  supplied lakshan's shader buffer checks (`82d2c157`, `6dfc190e`, `e51943b9`).
  The existing streaming and shader code also draws on
  [macbox-gdk](https://github.com/srt54558/macbox-gdk).
- [vodka-macos](https://github.com/mathiash98/vodka-macos) `1fb9306`
  supplied paired lanes through a ZverDVD-contributor patch, after
  skuza-oss/vodka 0.7.2, megafist-dragon and frizzynero. Related shader
  rules follow its derivative and joint-guard designs.
  [larp-macos](https://git.gtahub.st/baghdady92usa/larp-macos) and larp
  are credited for distant-tree synchronization (`50e7f89c`), fog and
  shadow ideas (`7ee22266`, `408a6127`), 16-bit depth bias (`5866f17d`,
  Logan's `93c1b0f8`) and streamed texture repair (`09574128`, `35829100`,
  `da3ec4ed`, `eb3e34e5`).
- The [texture implementation](crates/victory-formats/src/texture.rs)
  retains the AMD address library notice. The [opcode table](crates/victory-shader/src/gfx10/opcodes.rs)
  retains Valve Corporation's Mesa notice.

### Streaming and audio

- The page batching work follows Florida (`ab50149`). Reservation tracking,
  bounded path reads and the optional null queue check follow larp
  `dde59866` and skuza-oss/vodka `3d4510e6`, `272d26f9` (Selene0623)
  and `8f6d27d9` (Nik1313132). The optional compressed file retry follows
  gamingwithhomie's larp `1d6b05b7`. SebMac uses the existing file handle,
  staging limit and checksum verification.
- The audio worker design follows skuza-oss/vodka and froziik's WinMac
  `f3376aa`. Vectorized sample conversion follows WinMac `03c87e1b`.
  The [XMA decoder](crates/victory-formats/src/xma.rs) and
  [tables](crates/victory-formats/src/xma/tables.rs) derive from FFmpeg's
  `wmaprodec.c` and `wmaprodata.h`, LGPL-2.1-or-later, used under
  GPL-3.0-or-later. Table copyright (c) 2007 Baptiste Coudurier, Benjamin
  Larsson and Ulion, copyright (c) 2008–2009 Sascha Sommer.
- The optional [Opus decoder](crates/victory-hle/src/opus) includes
  [opus-pure 0.2.4](https://github.com/stephenberry/opus-pure)
  by Stephen Berry, derived from rusty-opus, opus-rs and libopus.
  ZverDVD adapted the module paths and added the vectorized transform.
  The complete [BSD-3-Clause license and inherited notices](crates/victory-hle/src/opus/LICENSE)
  stay with the source. The R7 packager copies this text into
  `PROVENANCE.txt` for runtime distribution.

## Florida Driving Sim v1.5.0, December 30, 2026

The optional tree atlas correction follows Florida’s
[imposter mip calculation](https://codeberg.org/RobinWithoutBatman/florida-driving-sim/src/tag/v1.5.0/apps/fds-run/src/imposters.rs)
and [build metadata](https://codeberg.org/RobinWithoutBatman/florida-driving-sim/src/tag/v1.5.0/apps/fds-run/src/builds.rs)
by RobinWithoutBatman and contributors, GPL-3.0-or-later. Florida credits
PengVIn for the idea. SebMac supplies a private read-only quality table for
the standard Series S profile and leaves the original setter in charge.

The exact-preview optimization in the Metal mip registry draws on
[Florida Driving Sim v1.5.0](https://codeberg.org/RobinWithoutBatman/florida-driving-sim/src/commit/5f5cf64acde501fed8fd8dfc01c3b38c8c5fe572/crates/fds-gpu/src/metal/mipcard.rs)
by RobinWithoutBatman and contributors, GPL-3.0-or-later. See their
[credits](https://codeberg.org/RobinWithoutBatman/florida-driving-sim/src/tag/v1.5.0/NOTICE)
and [source history](https://codeberg.org/RobinWithoutBatman/florida-driving-sim/src/tag/v1.5.0/docs/provenance.md).
SebMac verifies the binding of each read-only slot separately. Writable,
partial, replaced and alternate views still take the ordinary update path.
The batched update in the same files adapts the idea of sharing heap and lock
lookups from Florida’s [descriptor updates](https://codeberg.org/RobinWithoutBatman/florida-driving-sim/src/tag/v1.5.0/crates/fds-gpu/src/descriptor/metal.rs).
SebMac preserves exchange order, retains the displaced texture until the GPU
has finished and checks the ownership of every slot before updating it.

The Metal ambient pass adapts the [sky sample validation](https://codeberg.org/RobinWithoutBatman/florida-driving-sim/src/tag/v1.5.0/crates/fds-gpu/src/metal/ambient.rs)
from that revision. SebMac uses a bit test under Metal fast math. The
single-source limit and color continuity for reflections are local.

The page-list retry in SebMac also addresses the hazard described by the
[Florida physical-page code](https://codeberg.org/RobinWithoutBatman/florida-driving-sim/src/tag/v1.5.0/crates/fds-hle/src/modules/xmem.rs).
Our implementation keeps SebMac’s table lock, validates the entire list,
waits outside the lock and rechecks outstanding work before retiring it.
