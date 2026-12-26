# VIctory-SebMac v0.1.6

**Apple silicon · macOS 26 or later · R7 Visual · Launcher 1.1.9 (build 13)**

VIctory-SebMac pairs a native Mac launcher with a runtime you build locally. Choose a build, tune MetalFX and frame generation, and review frame timing after you play.

[**Download the launcher and source**](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.6/VIctory-SebMac-v0.1.6-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.6/VIctory-SebMac-v0.1.6-macOS-arm64.zip.sha256) · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.6)

[Setup](docs/sebmac-setup.md) · [Benchmarks](#benchmarks) · [Changes and limitations](docs/changes-v0.1.6.md) · [Upgrade and rollback](launcher/app/README.md#upgrade-an-existing-installation)

## Get started

1. **Verify the download.** Put the ZIP and checksum in the same folder, then run `shasum -a 256 -c VIctory-SebMac-v0.1.6-macOS-arm64.zip.sha256` there. Extract the ZIP after the check reports `OK`. Read `START HERE.txt`. The app is ad hoc signed and unnotarized.
2. **Keep your previous build and back up your saves.** The ZIP contains the launcher and matching source. Follow the [R7 setup guide](docs/sebmac-setup.md) to build the runtime. You supply the game files, [texture table](docs/sebmac-setup.md#packed-textures) and local dependencies.
3. **Open Builds → Refresh.** Select **v0.1.6**, choose **Verify files** and check the **Selected** badge. Upgrades keep your previous selection. Let shader preparation finish before the first play.

## What changed

- **Builds → Check for updates** looks for a newer stable release on GitHub when you ask. The download button opens the matching Apple silicon ZIP in your browser.
- R7 skips the studio intro and hides the mouse pointer during play. Change these defaults in **Launch options** and **Controls**.
- The Metal bridge measures the exposure interval once per frame. Storage workers check the destination of a read and can continue after a failed read. Wine protects the device list while controllers connect.
- The optional cutscene bar workaround can cause indoor glare. It starts off. See [graphics settings and remaining issues](docs/changes-v0.1.6.md#graphics).

## Benchmarks

**M1 Max · 24-core GPU · 64 GB unified memory · macOS 26.6.2**

1280 × 720 internal resolution, 1920 × 1080 output, MetalFX upscaling, frame generation on, 4 GiB texture cache.

Full unattended A/B scripted highway runs against published `V1.05` were deferred after visual verification of `first16r`. The rows below are **not directly comparable** to one another; each describes its exact conditions.

| Run | Runtime (commit) | Type | Span | Rendered FPS | Displayed FPS | Display gaps ≥90 ms |
| :--- | :--- | :--- | ---: | ---: | ---: | ---: |
| `first16r` | v0.1.6 (`15a8a48e`) | Clean cold-start world boot (`dt ≥ 5 s` steady slice) | 17.31 s | 17.61 | 32.05 | 1 |
| `c9p` | `v1.0.6` dev (`fea51e47`) | Manual drive toll stretch (non-comparable) | 37.17 s | 15.55 | 31.08 | 1 |
| `cr105p` | Local V1.05 (`53a59f17`) | Earlier road reference (non-comparable) | 139.32 s | 15.63 | 31.26 | 3 |

- **`first16r` startup:** first input to world in **19.97 s** (`VICTORY_SKIP_INTRO=1`), **0** GPU errors, **0** pipelines waiting in world, **0** audio underruns, and `65,536` storage destination checks with **0** mismatches (`all world frames`, 22.21 s: 17.02 rendered / 31.37 displayed FPS, 3 gaps ≥90 ms).
- **Shader preparation (`prep016`):** 25,985 containers in **90.7 s** (25,782 translated, 203 refused — 12 fewer untracked lane-mask join refusals than V1.05) and **3,202 / 3,202** pipelines in **66.8 s** (**183 s** clock / **188.0 s** lock-to-exit; 788.2 MB archive saved, 0 failures). Upgrading from V1.05 triggers fresh preparation.
- **Bounded Wine memory query microbenchmark:** median **349.36 ms → 3.91 ms** (**89.3×**) across 3 rounds of 4,000 queries (7,682 equivalence checks passed).

[Full measurements and test conditions](docs/benchmarks-v0.1.6.md) · [Earlier V1.05 playtest](docs/changes-v1.05.md#benchmark-method)

## Project

Explore the launcher without a runtime or run the [source checks](tools/macos/tests/source-check.sh) and [launcher checks](launcher/app/README.md#build-the-launcher).

[ZebeastSantaCruz83142069](https://github.com/ZebeastSantaCruz83142069) · [GPL-3.0-or-later](LICENSE) · [Notices and credits](NOTICE.md) · [Asset policy](docs/asset-policy.md)
