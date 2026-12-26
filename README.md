# VIctory-SebMac v0.1.5

[**Download the launcher and source**](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/V1.05/VIctory-SebMac-V1.05-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/V1.05/VIctory-SebMac-V1.05-macOS-arm64.zip.sha256) · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/V1.05)

The launcher, build and archive use the identifier **V1.05**. Choose **V1.05** under **Builds**.

**R7 Visual · VIctory Launcher 1.1.8 (build 12)** · [ZebeastSantaCruz83142069](https://github.com/ZebeastSantaCruz83142069) · Apple silicon · macOS 26 or later

VIctory-SebMac pairs a native Mac launcher with a locally built runtime. Choose a profile, tune MetalFX and frame generation, then check frame pacing in the session reports.

[Setup guide](docs/sebmac-setup.md) · [Changes and test results](docs/changes-v1.05.md) · [Upgrade and rollback](launcher/app/README.md#upgrade-an-existing-installation)

## Benchmarks

**M1 Max · 24-core GPU · 64 GB unified memory**

1280 × 720 internal resolution, MetalFX upscaling, frame generation on, 4 GiB texture cache.

| One v0.1.5 playtest | Time | Native FPS | Displayed FPS | Display gaps ≥90 ms |
| :--- | ---: | ---: | ---: | ---: |
| **Active gameplay estimate** | **135.88 s** | **15.32** | **30.37** | **2** |
| Longest continuous stretch around the bridge drive | 70.47 s | 14.76 | 29.49 | 1 |
| Five complete reports during recording | 25.16 s | 14.31 | 28.53 | 1 |
| Bridge highlight | 10.05 s | 15.13 | 30.26 | **0** |
| Full reporting span, including pauses | 311.72 s | 22.90 | 28.44 | 6 |

Native FPS counts rendered frame intervals. Displayed FPS counts both rendered and generated frames shown. The bridge highlight had **152 rendered and 152 generated frames**. It was the fastest adjacent pair of complete reports inside the 30-second capture.

The samples overlap. The active estimate combines 27 reports that passed the gameplay filter. The longest uninterrupted stretch contains 14 of them. Menus and pauses raise the native average in the full reporting span.

The playtest used local runtime revision `53a59f17` and launcher 1.1.7. The archive save and recovery fixes below came later and were tested separately. [How the samples were selected](docs/changes-v1.05.md#benchmark-method)

## What changed

- The runtime keeps loading threads runnable until the world appears and records where startup stalls. Intermittent black screens still need testing after a restart.
- The frame scheduler reduces waits under load. The audio decoder runs at mixer priority. Both changes passed isolated load tests.
- Frame generation handles missing motion vectors and stationary lights more accurately in night tests.
- Shader preparation now waits for pending Metal saves before exit. The launcher retries when a previously prepared archive segment disappears or changes.

### Shader recovery

In an isolated test with eight Metal archive segments removed, the revised preparation step completed **3,277 of 3,277 pipelines**. A forced rescan recorded **5,760 cache hits and zero misses**. These counts measure cache recovery, separate from gameplay FPS.

## Get started

1. Download the ZIP and checksum. In the download folder, run `shasum -a 256 -c VIctory-SebMac-V1.05-macOS-arm64.zip.sha256`. Extract after the check reports `OK` and read `START HERE.txt`. The app is ad hoc signed and unnotarized.
2. Back up your saves and keep your previous build. Follow the [R7 setup guide](docs/sebmac-setup.md). You supply the game files, [texture table](docs/sebmac-setup.md#packed-textures) and local dependencies. The ZIP includes the launcher and matching source.
3. In **Builds → Refresh**, select **V1.05** and choose **Verify files**. Check the **Selected** badge. Allow several minutes for first-time preparation.

## Start without a game

Explore the launcher profiles or run the [source checks](tools/macos/tests/source-check.sh) and [launcher checks](launcher/app/README.md#build-the-launcher).

[GPL-3.0-or-later](LICENSE) · [Notices and credits](NOTICE.md) · [Asset policy](docs/asset-policy.md)
