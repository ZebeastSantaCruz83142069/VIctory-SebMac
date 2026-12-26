# VIctory-SebMac v0.1.4

**[Download the Mac launcher and source ↓](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.4/VIctory-SebMac-v0.1.4-macOS-arm64.zip)** · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.4/VIctory-SebMac-v0.1.4-macOS-arm64.zip.sha256) · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.4) · [Setup guide](launcher/app/README.md) · [Buy me a coffee](https://buymeacoffee.com/sebastianletamendi)

**Apple silicon · macOS 26+ · VIctory Launcher 1.1.7 (build 11)**

VIctory-SebMac pairs a SwiftUI launcher with **R7 Visual**, an experimental compatibility layer for a supported Xbox Series title. It runs locally through Rust, Wine, Rosetta 2 and Metal. The primary targets are M1 Pro and M1 Max.

[![VIctory for macOS, an illustrated sunset over the water](docs/images/banner.svg)](docs/sebmac-setup.md)

> [!IMPORTANT]
> **The ZIP contains the launcher and source.** To play, [build R7 locally](docs/sebmac-setup.md) and bring your own compatible game files, Apple tooling and authorized [packed-texture table](docs/sebmac-setup.md#packed-textures). Upgrading from v1.0.2? Keep your old app if it holds your only copy of the table.

**v0.1.4 follows v1.0.2.** The lower version number is intentional. The launcher keeps an existing selection. Use **Builds → Refresh → v0.1.4 → Verify files** to switch.

## What changed in v0.1.4

- **On the road** — The renderer reuses streaming buffers and shares descriptor data between workers. Interpolation checks which surface is in front when a limb, vehicle or roadside post crosses a background. A change in picture size or the separate HUD plane breaks the interpolation pair.
- **After dark** — Standard updates compute-written depth maps before lighting reads them. Wider light sampling catches narrow highlights, and the renderer keeps lighting passes used by glass and phone displays.
- **At startup** — The launcher prepares frequently used Metal pipelines, keeps completed work after an interruption and checks the cache before skipping a pass. A temporary priority floor helps the first storage request get CPU time. Scaled loading panels retain their opacity.
- **During dialogue** — A 48 kHz queue absorbs short interruptions on supported audio outputs. Split XMA frames keep both halves. The buffer adds delay and can still run dry in a long stall.

[Changes, credits and tradeoffs](docs/changes-v0.1.4.md) · [Upgrade and rollback](launcher/app/README.md#upgrade-an-existing-installation) · [Report an issue](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/issues)

## M1 Max measurements

We tested on a 24-core GPU with 64 GB of unified memory and macOS 26.6.2. Standard renders at 1280 × 720, upscales to 1920 × 1080 with MetalFX and can insert an intermediate picture. Input and simulation still follow the rendered rate.

| v0.1.4 test | What we measured |
| --- | --- |
| Startup | **360 s with empty caches, 4.2 s on a warm restart** for the launcher’s preparation path. The first run translated 25,770 programs and prepared 3,201 matching pipelines. |
| Synthetic drive, frame generation only | **3.34–3.35 ms median**, 3.68 ms p95 across two comparisons. The same work on v1.00 took 3.26–3.28 ms median and 3.58–3.66 ms p95. |
| Tiny lights at 720p | **0 of 2,301 missed**, down from 2,156 on identical synthetic input. Sampling took 0.163 ms versus 0.025 ms. The test measures highlights. Streetlamp shadows can still be incomplete. |

**Manual v0.1.4 playtest** · **16.93 rendered FPS** and **31.33 displayed FPS** including generated frames over 216.6 seconds with interpolation active. The rendered p95 was 75–80 ms. The display counter reported four gaps of at least 90 ms, and the first five-second window included a 2.26-second gap between rendered frames.

This candidate ran with mixer pacing off, before the startup scheduling change. The sample mixes scenes and excludes intervals with no generated pictures. It cannot establish a walking or driving speedup. Hitches, motion artifacts and audio breakup remain possible.

[Methods, slow frames and limits](docs/measurements-v0.1.4.md) · [Original v1.00 play sessions](docs/BENCHMARKS-M1MAX.md)

## Get started

1. **Download** `VIctory-SebMac-v0.1.4-macOS-arm64.zip` and its checksum file from [GitHub Releases](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.4). GitHub’s automatic source archives omit the compiled launcher.
2. **Verify and open.** Run `shasum -a 256 -c VIctory-SebMac-v0.1.4-macOS-arm64.zip.sha256` in the download folder. After it reports OK, extract the ZIP and read `START HERE.txt`. **VIctory Launcher 1.1.7 (build 11)** is ad hoc signed and has no Apple notarization. You can also [build it locally](launcher/app/README.md#build-the-launcher).
3. **Keep your local inputs.** You need compatible game files, Rosetta 2, Apple tooling, a separate Wine prefix and an authorized local `bcpack-tables.bin`. Select the table in **Launch options → Packed textures**. If your only copy is in an older app, keep that app and [follow the upgrade steps](docs/sebmac-setup.md#packed-textures).
4. **Build and verify R7.** [Build the v0.1.4 runtime locally](docs/sebmac-setup.md) in a separate folder. Choose **Builds → Refresh**, select **v0.1.4** and choose **Verify files**. Updating the app keeps the selected runtime while its folder is available.
5. **Allow time on first launch.** Preparation can take several minutes. Skipping it moves unfinished work into play. If movement hitches during first use, let preparation finish next time.

The ZIP includes the launcher, artwork, setup guide, checksums, license and matching source. Game data, third-party runtime binaries and packed-texture tables remain local.

## Start without a game

[![Source checks](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/actions/workflows/ci.yml/badge.svg)](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

[Contribute](CONTRIBUTING.md) · [Build for macOS](docs/sebmac-setup.md) · [Report a bug](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/issues/new/choose)

Clone the source and run the portable checks with Rust, Git, Bash, Python 3 and a C compiler. The macOS development toolchain is pinned in [rust-toolchain.toml](rust-toolchain.toml). CI also checks current stable Rust on Linux.

```sh
git clone https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac.git
cd VIctory-SebMac
bash tools/macos/tests/source-check.sh
```

On a Mac with Xcode Command Line Tools, build and check both development apps without starting Wine. The fixture uses a temporary home directory and deliberately changes a fake executable to test rejection.

```sh
bash launcher/build.sh
python3 -B tools/macos/tests/r7-package.py target/launchers
```

The bundle builder refuses to replace an existing output folder. Pass a new directory to both commands for another build.

## Where to contribute

| Area | Current question | Where to start |
| --- | --- | --- |
| Visibility | Which foliage changes survive in adjacent real frames at speed? | [Metal bridge](tools/macos/metal-bridge.sh), [culling tests](tools/macos/tests) |
| Texture streaming | When do sharper road mips become available during a drive? | [DirectStorage](crates/victory-hle/src/modules/dstorage.rs), [mip handling](crates/victory-gpu/src/mips.rs) |
| Image quality | Which defects come from the rendered endpoints, interpolation or presentation? | [Review tools](tools/macos/review), [validation guide](docs/r7-validation.md) |
| Stutters | How do walking and driving frame times compare with v1.00 on the same route? | [Trial harness](tools/macos/zver-trial.py), [R7 profile](tools/macos/zver-r7.sh) |
| Packaging | Can a fresh checkout run with isolated saves? | [Launcher sources](launcher), [runtime staging](tools/macos/pack-r7.py) |

The v0.1.4 package keeps the internal R7 version string `1.0.0` for compatibility. High-speed streaming, motion artifacts, save behavior and frame pacing still need real-device validation. The R7 runtime remains experimental.

## Repository map

- [apps/victory](apps/victory) contains the executable. [crates](crates) contains the loader, HLE, GPU, shader translator, codecs and native bridge support.
- [tools/macos](tools/macos) contains the cross-compiler wrappers, Wine setup, Metal bridge and R7 configuration.
- [VIctory Launcher](launcher/app) manages R7 builds, profiles, settings and backups. [launcher](launcher) also contains VIctory Metal Launcher and the standalone VIctory-SebMac app. Development bundles use their own identifiers.
- [Architecture](docs/architecture.md) and [Metal backend](docs/metal/ARCHITECTURE.md) describe the inherited design. The [ZverDVD notes](ZverDVD.md) and [historical changes](WHATS-NEW.md) include older hardware measurements and switches. Use the [R7 setup](docs/sebmac-setup.md) for this fork.

## Source and license

The repository contains the source for the launcher, runtime and tests. The macOS launcher binary is a separate release asset. Bring your own compatible game and Apple tooling for play. Never upload game data, third-party runtime binaries, saves, captures or credentials. See the [asset policy](docs/asset-policy.md) and [security policy](SECURITY.md).

Distributed under [GPL-3.0-or-later](LICENSE). Built on ZverDVD, ForjaVI and VIctory. See [credits and provenance](NOTICE.md) for upstream contributions. This project is independent of game publishers, Apple and Microsoft.
