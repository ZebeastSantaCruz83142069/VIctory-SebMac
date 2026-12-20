# VIctory-SebMac

[![Source checks](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/actions/workflows/ci.yml/badge.svg)](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

**R7 is in development.** VIctory-SebMac runs a compatible Xbox Series title on Apple Silicon through a Rust compatibility layer, Wine, Rosetta 2 and a native Metal bridge. This repository includes the runtime source, two AppKit launchers, build scripts and tests.

The R7 profile renders at **1280×720** and uses MetalFX temporal upscaling for **1920×1080 output**. Motion-vector frame generation adds an intermediate image between rendered frames. Report rendered and displayed FPS separately.

[Contribute](CONTRIBUTING.md) · [Build for macOS](docs/sebmac-setup.md) · [Track 1.0.0](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/milestone/1) · [Report a bug](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/issues/new/choose)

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

The 1.0.0 version string identifies the target release. High-speed streaming, motion artifacts, save behavior and frame pacing still need real-device validation. There is no stable binary release here.

## Repository map

- [apps/victory](apps/victory) contains the executable. [crates](crates) contains the loader, HLE, GPU, shader translator, codecs and native bridge support.
- [tools/macos](tools/macos) contains the cross-compiler wrappers, Wine setup, Metal bridge and R7 configuration.
- [launcher](launcher) contains VIctory Metal Launcher and the standalone VIctory-SebMac app. Development bundles use their own identifiers.
- [Architecture](docs/architecture.md) and [Metal backend](docs/metal/ARCHITECTURE.md) describe the inherited design. The [ZverDVD notes](ZverDVD.md) and [historical changes](WHATS-NEW.md) include older hardware measurements and switches. Use the [R7 setup](docs/sebmac-setup.md) for this fork.

## Source and license

This is a source-only project. Bring your own compatible game, local BCPack tables and Apple tooling for play. Never upload game data, third-party runtime binaries, saves, captures or credentials. See the [asset policy](docs/asset-policy.md) and [security policy](SECURITY.md).

Distributed under [GPL-3.0-or-later](LICENSE). Built on ZverDVD, ForjaVI and VIctory. See [credits and provenance](NOTICE.md) for upstream contributions. This project is independent of game publishers, Apple and Microsoft.
