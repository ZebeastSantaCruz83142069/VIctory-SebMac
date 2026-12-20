# Source credits and import notes

VIctory-SebMac starts from a clean source snapshot of the ZverDVD R6 line at `a78bb465a9a6c2ed79dd3f3dbaf28889ab80f707` with the local R7 Build C work in the GPU, DirectStorage, profile, bridge and tests. Its two Objective-C launchers and macOS packaging tools come from the R7 project. Historical commit IDs in the documentation refer to upstream checkouts. This repository starts a new history to exclude personal data and binary inputs.

The public fork uses local BCPack tables, substitutes exact fingerprints for selected original instruction windows, defaults to private development paths and adds synthetic launcher tests. The upstream fleet workers and scheduled workflows are omitted. The historical notes describe prior versions. Their performance numbers do not establish R7 performance.

## Upstream work

See the [original ZverDVD credits](ZverDVD.md#credits-and-origins) and [change history](WHATS-NEW.md) for authors, components and source revisions. Preserve the original file-level notices.

- [ZverDVD](https://github.com/Animacustoms/ZverDVD_M1_Max), [ForjaVI](https://github.com/devkingsos/ForjaVI), VIctory and ApplePickerVI by halfwave50, Marvis, Pragyaan Gaur, maxdp66 and their contributors.
- The macOS work includes contributions attributed upstream to [vodka-macos](https://github.com/mathiash98/vodka-macos), [WinMac](https://github.com/sahib453/WinMac), Native-Victory-macOS, notmytempo and other ports named in the source. See [Metal architecture](docs/metal/ARCHITECTURE.md) and [macOS notes](docs/macos.md).
- The [texture layout implementation](crates/victory-formats/src/texture.rs) retains the AMD address library notice. The XMA implementation credits FFmpeg’s [WMA Pro decoder](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/wmaprodec.c) and [data tables](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/wmaprodata.h). See the [decoder](crates/victory-formats/src/xma.rs) and [tables](crates/victory-formats/src/xma/tables.rs) for the authors and original license.
- The optional Wine Bluetooth patch is credited to u4pak, revision `50e629b5`. External tools and libraries retain their respective terms. This repository includes no Wine installation, Apple framework, console SDK or game distribution.

## R7 integration, December 20, 2026

The DirectStorage submission queue reuses its command buffer following
[WinMac v0.1.14](https://github.com/sahib453/WinMac/blob/77ead6e17fe84a29287cf933c5a7d4d194a7743d/crates/winmac-hle/src/modules/dstorage.rs).
Copyright © 2026 WinMac contributors, GPL-3.0-or-later. The R7 adaptation
keeps the existing held-read ordering and tests it across two queues.
The reporting interval correction is local to R7.

The project source is distributed under [GPL-3.0-or-later](LICENSE). Please report missing attribution or provenance information to the maintainer.
