# VIctory-SebMac v0.1.7

**Apple silicon · macOS 26 or later · R7 Visual · Launcher 1.1.10 (build 14)**

VIctory-SebMac pairs a native Mac launcher with a runtime you build locally. Choose a build, tune MetalFX and frame generation, and review frame timing after you play. The launcher and source ship together. The game and playable runtime stay on your Mac.

[**Download the launcher and source**](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.7/VIctory-SebMac-v0.1.7-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.7/VIctory-SebMac-v0.1.7-macOS-arm64.zip.sha256) · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.7)

[Setup](docs/sebmac-setup.md) · [Mod Menu](docs/mod-menu.md) · [Benchmarks](#benchmarks) · [Changes and limitations](docs/changes-v0.1.7.md) · [Upgrade and rollback](launcher/app/README.md#upgrade-an-existing-installation)

## Get started

1. **Verify the download.** Put the ZIP and checksum in the same folder, then run `shasum -a 256 -c VIctory-SebMac-v0.1.7-macOS-arm64.zip.sha256` there. Extract the ZIP after the check reports `OK`. Read `START HERE.txt`. The app is ad hoc signed and unnotarized.
2. **Keep your previous build and back up your saves.** The ZIP contains the launcher and matching source. Follow the [R7 setup guide](docs/sebmac-setup.md) to build the runtime. You supply the game files, [texture table](docs/sebmac-setup.md#packed-textures) and local dependencies.
3. **Open Builds → Refresh.** Select **v0.1.7**, choose **Verify files** and check the **Selected** badge. Upgrades keep your previous selection. Let shader preparation finish before the first play.

## What changed

- **Frame delivery.** R7 limits how long a rendered frame waits for a late display callback from the generated frame before it. The previous behavior is available with `VICTORY_FRAMEGEN_HAND=0` in **All switches**.
- **Victory-SebMac Mod Menu.** Press **F7** in the game, or **Fn + F7** on a media keyboard. Change view effects and controller behavior with the arrows. **R** resets the changes. **Esc** closes the panel. The game keeps running. See the [complete list and limitations](docs/mod-menu.md).
- **Hardware presets.** In **Profiles**, combine a base **M1** or **M2**, **M1 Pro**, **M2 Pro** or **M1 Max** through **M5 Max** with 16, 32 or 64 GB memory. Generic Pro and Max stay available. These are optional starting points. Base and Pro choices render a softer image. **16 GB** is experimental and can still run out of memory. [Compare the presets](launcher/app/README.md#presets-for-your-mac).
- **Experimental graphics on M3 Max through M5 Max.** These presets request 1440p or higher presentation and short ray-traced contact shading. The display and GPU determine which effects run. They cost extra GPU time and remain off in Standard.
- **Shader recovery.** The launcher detects more changes to translation inputs, including a file rewritten in place within one second. It checks the selected archive and its segments before reusing prepared shaders.

**Rollback.** Keep the previous launcher and verified v0.1.6 runtime. To switch back, quit the game, select v0.1.6 in **Builds** and choose **Verify files**. R7 builds share the play prefix. Switching builds leaves the saves in place.

## Benchmarks

The [measurement report](docs/benchmarks-v0.1.7.md) separates real frame rate from displayed frame rate, including generated frames. Standard settings retain the 1280 × 720 scene, 1920 × 1080 output and UI, MetalFX, MVFG and 4 GiB texture cache. Hardware presets are reported separately.

The moving-car test compares an interpolated frame with a separately drawn midpoint. The night test counts brightness errors in stable parts of the scene. Both use a 1280 × 720 scene and 1920 × 1080 output.

| Synthetic test | v0.1.6 | v0.1.7 review |
| --- | ---: | ---: |
| Rear glass mean error in a lateral pan, 8-bit RGB levels | 2.398 | 0.144 |
| Rear glass ghost rate, eligible endpoint comparisons | 26.06% | 0.41% |
| Brightness outliers in dim light, out of 586,232 samples | 13,409 | 5,471 |

Sliding reflections still break up in the harder test. Some text embedded in the scene is slightly less accurate. The [test instructions](docs/benchmarks-v0.1.7.md#motion-and-lighting) explain the limits of these measurements.

[Earlier v0.1.6 report](docs/benchmarks-v0.1.6.md)

## Project

Explore the launcher without a runtime or run the [source checks](tools/macos/tests/source-check.sh) and [launcher checks](launcher/app/README.md#build-the-launcher).

[ZebeastSantaCruz83142069](https://github.com/ZebeastSantaCruz83142069) · [GPL-3.0-or-later](LICENSE) · [Notices and credits](NOTICE.md) · [Asset policy](docs/asset-policy.md)
