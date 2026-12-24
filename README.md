# VIctory-SebMac v1.0.2

**[Download the Mac launcher and source ↓](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v1.0.2/VIctory-SebMac-v1.0.2-macOS-arm64.zip)** · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v1.0.2/VIctory-SebMac-v1.0.2-macOS-arm64.zip.sha256) · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v1.0.2) · [Setup guide](launcher/app/README.md) · [Buy me a coffee](https://buymeacoffee.com/sebastianletamendi)

VIctory-SebMac pairs a native macOS launcher with **R7 Visual**, an experimental runtime that runs a compatible Xbox Series title on Apple silicon through Rust, Wine, Rosetta 2 and a native Metal bridge. The launcher manages local builds, profiles, save backups and performance history. It primarily targets **M1 Pro and M1 Max** on macOS 26 or later.

**New in v1.0.2:** the launcher includes the BCPack table file that packed textures need. You no longer have to find it yourself, and the error “Missing local BCPack tables” is gone, also with runtimes you built earlier.

**Since v1.0.1,** the launcher prepares the game’s shaders before the first start instead of while you play. A progress bar shows how far it is, and you can skip it. With a runtime from v1.0.2 or earlier, Metal still builds its pipelines while the game loads, and the first world can stand still for 15 seconds at a time.

**In the source, not in v1.0.2 yet:** the launcher also has Metal build those pipelines before the game starts, which takes about three more minutes on the M1 Max. With every cache empty, the picture then stopped once, for about 2 seconds, where it had stopped four times, for 46.9 seconds in all. You need a runtime built from the current source. [How the first start works](launcher/app/README.md#shaders-before-the-first-start)

## Measured on M1 Max

The manual run with v1.00 averaged **14.56 rendered FPS** and **28.55 displayed FPS**. v1.0.1 and v1.0.2 change only the launcher and the packaging, so these figures were not measured again. The 24-core GPU M1 Max had 64 GB of unified memory. M1 Pro performance has yet to be measured.

| Manual run | Rendered FPS | Displayed FPS with 2× frame generation |
| --- | ---: | ---: |
| Average of 35 qualifying windows | 14.56 | 28.55 |
| Best 30 seconds by displayed FPS | 14.93 | 29.87 |
| Best five seconds by displayed FPS | 16.34 | 32.67 |

The Series S profile renders at 1280×720 and uses MetalFX to upscale to 1920×1080. Generated frames smooth motion while input and simulation follow the rendered frame rate. A separate automated drive logged a GPU error and a background pause. [See the full results, lows and test method](docs/BENCHMARKS-M1MAX.md).

## Get started

1. **Download** `VIctory-SebMac-v1.0.2-macOS-arm64.zip` and its checksum file from [GitHub Releases](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v1.0.2). GitHub’s automatic source archives omit the compiled launcher.
2. **Verify and open.** Run `shasum -a 256 -c VIctory-SebMac-v1.0.2-macOS-arm64.zip.sha256` in the download folder. After it reports OK, extract the ZIP and read `START HERE.txt`. **VIctory Launcher 1.1.5 (build 9)** is ad hoc signed and has no Apple notarization. You can also [build it locally](launcher/app/README.md#build-the-launcher).
3. **Choose a runtime.** If you already have R7, open **Builds → Refresh** and verify your build. For a fresh setup, [build R7 locally](docs/sebmac-setup.md) using your own compatible game files, a separate Wine seed prefix, Rosetta 2 and Apple tooling.

The ZIP includes the launcher, original artwork, setup guide, checksums, license and matching source with tests and benchmarks. Game data and third-party runtime binaries stay outside the package. The launcher opens without a runtime. Its GitHub and optional Buy me a coffee buttons open the corresponding page in your browser only when clicked.

## Start without a game

[![Source checks](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/actions/workflows/ci.yml/badge.svg)](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

[Contribute](CONTRIBUTING.md) · [Build for macOS](docs/sebmac-setup.md) · [Track 1.0.0](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/milestone/1) · [Report a bug](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/issues/new/choose)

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

The v1.0.2 package keeps the internal R7 version string `1.0.0` for compatibility. High-speed streaming, motion artifacts, save behavior and frame pacing still need real-device validation. The R7 runtime remains experimental.

## Repository map

- [apps/victory](apps/victory) contains the executable. [crates](crates) contains the loader, HLE, GPU, shader translator, codecs and native bridge support.
- [tools/macos](tools/macos) contains the cross-compiler wrappers, Wine setup, Metal bridge and R7 configuration.
- [VIctory Launcher](launcher/app) manages R7 builds, profiles, settings and backups. [launcher](launcher) also contains VIctory Metal Launcher and the standalone VIctory-SebMac app. Development bundles use their own identifiers.
- [Architecture](docs/architecture.md) and [Metal backend](docs/metal/ARCHITECTURE.md) describe the inherited design. The [ZverDVD notes](ZverDVD.md) and [historical changes](WHATS-NEW.md) include older hardware measurements and switches. Use the [R7 setup](docs/sebmac-setup.md) for this fork.

## Source and license

Git contains source and one small binary file, the [BCPack tables](docs/asset-policy.md#the-one-exception), which this project’s license does not cover. The macOS launcher binary is a separate release asset. Bring your own compatible game and Apple tooling for play. Never upload game data, third-party runtime binaries, saves, captures or credentials. See the [asset policy](docs/asset-policy.md) and [security policy](SECURITY.md).

Distributed under [GPL-3.0-or-later](LICENSE). Built on ZverDVD, ForjaVI and VIctory. See [credits and provenance](NOTICE.md) for upstream contributions. This project is independent of game publishers, Apple and Microsoft.
