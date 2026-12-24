# VIctory-SebMac

[![Source checks](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/actions/workflows/ci.yml/badge.svg)](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

**VIctory-SebMac v1.0.1** pairs the R7 Visual source with **VIctory Launcher 1.1.4 (build 8)** for Apple silicon Macs running macOS 26 or later. The experimental R7 runtime uses a Rust compatibility layer, Wine, Rosetta 2 and a native Metal bridge to run a compatible Xbox Series title.

The R7 profile renders at **1280×720** and uses MetalFX temporal upscaling for **1920×1080 output**. Motion-vector frame generation adds an intermediate image between rendered frames. Report rendered and displayed FPS separately.

[Contribute](CONTRIBUTING.md) · [Build for macOS](docs/sebmac-setup.md) · [Track 1.0.0](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/milestone/1) · [Report a bug](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/issues/new/choose)

## v1.0.1 for Apple silicon

[Download the launcher and source ZIP](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v1.0.1/VIctory-SebMac-v1.0.1-macOS-arm64.zip) · [GitHub Releases and SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v1.0.1) · [Launcher setup](launcher/app/README.md) · [M1 Max results](docs/BENCHMARKS-M1MAX.md)

**New in v1.0.1:** the launcher prepares the game’s shader cache before the first start instead of while you play, and tells the runtime which Metal pipelines to make while the game loads. A progress bar shows how far it is, and you can skip it. On the M1 Max this cut the freezes in the first two minutes of a first session from 52.5 to 18.9 seconds. One of about 15 seconds is left, when the world loads for the first time. The R7 runtime has not changed since v1.00. [How the first start works](launcher/app/README.md#shaders-before-the-first-start)

Choose **VIctory-SebMac-v1.0.1-macOS-arm64.zip** in GitHub Releases. It contains the compiled SwiftUI app, original artwork, a setup guide, checksums and the matching source with benchmarks, tests and license. GitHub’s automatic source archives contain code only. The app is ad hoc signed and has no Apple notarization.

The app opens without a runtime. Its **GitHub** and optional [**Buy me a coffee**](https://buymeacoffee.com/sebastianletamendi) buttons open the corresponding page in your default browser when clicked. To play, [build R7 locally](docs/sebmac-setup.md) with your own compatible game files, BCPack tables, separate Wine seed prefix, Rosetta 2 and Apple tooling. The ZIP excludes game files and third-party runtime binaries.

The manual M1 Max run with v1.00 averaged **14.56 rendered FPS** and **28.55 displayed FPS** with 2× frame generation. Its best five-second window showed 32.67 displayed FPS at 16.34 rendered FPS. The automated run recorded one GPU error. Endurance testing is still open.

## Start without a game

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

## What needs work

| Area | Current question | Where to start |
| --- | --- | --- |
| Visibility | Which foliage changes survive in adjacent real frames at speed? | [Metal bridge](tools/macos/metal-bridge.sh), [culling tests](tools/macos/tests) |
| Texture streaming | When do sharper road mips become available during a drive? | [DirectStorage](crates/victory-hle/src/modules/dstorage.rs), [mip handling](crates/victory-gpu/src/mips.rs) |
| Image quality | Which defects come from the rendered endpoints, interpolation or presentation? | [Review tools](tools/macos/review), [validation guide](docs/r7-validation.md) |
| Stutters | How do long frames compare against R6 on the same route? | [Trial harness](tools/macos/zver-trial.py), [R7 profile](tools/macos/zver-r7.sh) |
| Packaging | Can a fresh checkout run with isolated saves? | [Launcher sources](launcher), [runtime staging](tools/macos/pack-r7.py) |

The v1.0.1 package keeps the internal R7 version string `1.0.0` for compatibility. High-speed streaming, motion artifacts, save behavior and frame pacing still need real-device validation. The R7 runtime remains experimental.

## Repository map

- [apps/victory](apps/victory) contains the executable. [crates](crates) contains the loader, HLE, GPU, shader translator, codecs and native bridge support.
- [tools/macos](tools/macos) contains the cross-compiler wrappers, Wine setup, Metal bridge and R7 configuration.
- [VIctory Launcher](launcher/app) manages R7 builds, profiles, settings and backups. [launcher](launcher) also contains VIctory Metal Launcher and the standalone VIctory-SebMac app. Development bundles use their own identifiers.
- [Architecture](docs/architecture.md) and [Metal backend](docs/metal/ARCHITECTURE.md) describe the inherited design. The [ZverDVD notes](ZverDVD.md) and [historical changes](WHATS-NEW.md) include older hardware measurements and switches. Use the [R7 setup](docs/sebmac-setup.md) for this fork.

## Source and license

Git contains source only. The macOS launcher binary is a separate release asset. Bring your own compatible game, local BCPack tables and Apple tooling for play. Never upload game data, third-party runtime binaries, saves, captures or credentials. See the [asset policy](docs/asset-policy.md) and [security policy](SECURITY.md).

Distributed under [GPL-3.0-or-later](LICENSE). Built on ZverDVD, ForjaVI and VIctory. See [credits and provenance](NOTICE.md) for upstream contributions. This project is independent of game publishers, Apple and Microsoft.
