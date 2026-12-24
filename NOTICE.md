# Source credits and import notes

VIctory-SebMac starts from a clean source snapshot of the ZverDVD R6 line at `a78bb465a9a6c2ed79dd3f3dbaf28889ab80f707` with the local R7 Build C work in the GPU, DirectStorage, profile, bridge and tests. Its two Objective-C launchers and macOS packaging tools come from the R7 project. Historical commit IDs in the documentation refer to upstream checkouts. This repository starts a new history to exclude personal data and binary inputs.

The public fork substitutes exact fingerprints for selected original instruction windows, defaults to private development paths and adds synthetic launcher tests. The upstream fleet workers and scheduled workflows are omitted. The historical notes describe prior versions. Their performance numbers do not establish R7 performance.

## Upstream work

See the [original ZverDVD credits](ZverDVD.md#credits-and-origins) and [change history](WHATS-NEW.md) for authors, components and source revisions. Preserve the original file-level notices.

- [ZverDVD](https://github.com/Animacustoms/ZverDVD_M1_Max), [ForjaVI](https://github.com/devkingsos/ForjaVI), VIctory and ApplePickerVI by halfwave50, Marvis, Pragyaan Gaur, maxdp66 and their contributors.
- The macOS work includes contributions attributed upstream to [vodka-macos](https://github.com/mathiash98/vodka-macos), [WinMac](https://github.com/sahib453/WinMac), Native-Victory-macOS, notmytempo and other ports named in the source. See [Metal architecture](docs/metal/ARCHITECTURE.md) and [macOS notes](docs/macos.md).
- The [texture layout implementation](crates/victory-formats/src/texture.rs) retains the AMD address library notice. The XMA implementation credits FFmpeg’s [WMA Pro decoder](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/wmaprodec.c) and [data tables](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/wmaprodata.h). See the [decoder](crates/victory-formats/src/xma.rs) and [tables](crates/victory-formats/src/xma/tables.rs) for the authors and original license.
- The [BCPack tables](launcher/app/Resources/bcpack-tables.bin) are ZverDVD’s `crates/victory-formats/src/bcpack-tables.bin` unchanged, first added there at `284947741`. They are constants of the console’s texture format. This project’s license does not cover them. See the [asset policy](docs/asset-policy.md#the-one-exception).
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

The project source is distributed under [GPL-3.0-or-later](LICENSE). Please report missing attribution or provenance information to the maintainer.
