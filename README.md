# VIctory-SebMac v1.0.6

[**Download the launcher and source**](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v1.0.6/VIctory-SebMac-v1.0.6-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v1.0.6/VIctory-SebMac-v1.0.6-macOS-arm64.zip.sha256) · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v1.0.6)

Choose **v1.0.6** in **Builds** to use the new runtime. An upgrade keeps your previous selection until you change it.

**R7 Visual · VIctory Launcher 1.1.9 (build 13)** · [ZebeastSantaCruz83142069](https://github.com/ZebeastSantaCruz83142069) · Apple silicon · macOS 26 or later

VIctory-SebMac pairs a native Mac launcher with a locally built runtime. Choose a profile, tune MetalFX and frame generation, then check frame pacing in the session reports.

[Setup guide](docs/sebmac-setup.md) · [Changes and test results](docs/changes-v1.0.6.md) · [Upgrade and rollback](launcher/app/README.md#upgrade-an-existing-installation)

## What changed

- **Builds → Check for updates** checks GitHub on request. It offers the matching Apple silicon ZIP when a newer stable release has one.
- The R7 profile skips the studio intro and hides the pointer over the game. Both settings can be changed in the launcher.
- Metal now measures the exposure interval once per frame. Storage workers can continue after a read targets unavailable memory. The updated Wine build protects concurrent device discovery.
- The cutscene bar workaround is optional. See [graphics settings and remaining issues](docs/changes-v1.0.6.md#graphics).

## Benchmarks

The following results are from **V1.05**. They describe that earlier playtest only.

**M1 Max · 24-core GPU · 64 GB unified memory**

1280 × 720 internal resolution, MetalFX upscaling, frame generation on, 4 GiB texture cache.

| One V1.05 playtest | Time | Native FPS | Displayed FPS | Display gaps ≥90 ms |
| :--- | ---: | ---: | ---: | ---: |
| **Active gameplay estimate** | **135.88 s** | **15.32** | **30.37** | **2** |
| Longest continuous stretch around the bridge drive | 70.47 s | 14.76 | 29.49 | 1 |
| Five complete reports during recording | 25.16 s | 14.31 | 28.53 | 1 |
| Bridge highlight | 10.05 s | 15.13 | 30.26 | **0** |
| Full reporting span, including pauses | 311.72 s | 22.90 | 28.44 | 6 |

Native FPS counts rendered frame intervals. Displayed FPS counts both rendered and generated frames shown. The bridge highlight had **152 rendered and 152 generated frames**. It was the fastest adjacent pair of complete reports inside the 30-second capture.

The samples overlap. The active estimate combines 27 reports that passed the gameplay filter. The longest uninterrupted stretch contains 14 of them. Menus and pauses raise the native average in the full reporting span.

The playtest used runtime revision `53a59f17` and launcher 1.1.7. [How the samples were selected](docs/changes-v1.05.md#benchmark-method)

## Get started

1. Download the ZIP and checksum. In the download folder, run `shasum -a 256 -c VIctory-SebMac-v1.0.6-macOS-arm64.zip.sha256`. Extract after the check reports `OK` and read `START HERE.txt`. The app is ad hoc signed and unnotarized.
2. Back up your saves and keep your previous build. Follow the [R7 setup guide](docs/sebmac-setup.md). You supply the game files, [texture table](docs/sebmac-setup.md#packed-textures) and local dependencies. The ZIP includes the launcher and matching source.
3. In **Builds → Refresh**, select **v1.0.6** and choose **Verify files**. Check the **Selected** badge. Allow several minutes for first-time preparation.

## Start without a game

Explore the launcher profiles or run the [source checks](tools/macos/tests/source-check.sh) and [launcher checks](launcher/app/README.md#build-the-launcher).

[GPL-3.0-or-later](LICENSE) · [Notices and credits](NOTICE.md) · [Asset policy](docs/asset-policy.md)
