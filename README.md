# VIctory-SebMac

**R7 Visual for Apple silicon · macOS 26 or later**

VIctory-SebMac pairs a native Mac launcher with a runtime you build locally. Choose a build, tune MetalFX and frame generation, and review frame timing after play.

| Choose a release | Download | What to expect |
| --- | --- | --- |
| **[v0.1.8 stable](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.8)** | [Launcher 1.1.11 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.8/VIctory-SebMac-v0.1.8-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.8/VIctory-SebMac-v0.1.8-macOS-arm64.zip.sha256) | First person with F6, a five-page F7 menu and fixes for moving edges, glass and shadows. [Changes and known issues](docs/changes-v0.1.8.md) |
| [v0.1.7 prerelease](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.7) | [Launcher 1.1.10 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.7/VIctory-SebMac-v0.1.7-macOS-arm64.zip) | Earlier F7 menu and chip presets. [Setup](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v0.1.7/docs/sebmac-setup.md) |
| [v0.1.6](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.6) | [Launcher 1.1.9 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.6/VIctory-SebMac-v0.1.6-macOS-arm64.zip) | Earlier release for rollback. [Setup](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v0.1.6/docs/sebmac-setup.md) |

Find v0.1.8 under **Builds → Check for updates** or download it here. Choose the **macOS-arm64.zip** asset for the app. GitHub’s automatic source archives contain source only.

**Known issues** include uneven frame times, residual trails and occasional brake-light flicker. Night driving and sustained performance need more testing. Keep a save backup and your previous build.

[Setup](docs/sebmac-setup.md) · [Menu controls](#victory-sebmac-mod-menu) · [Presets](#choose-a-preset) · [Benchmarks](#benchmarks) · [Release history](WHATS-NEW.md)

## Get started

1. **Verify the ZIP.** Save the ZIP and its checksum in the same folder. For v0.1.8, open Terminal in that folder and run the command below. Wait for `OK` before extracting.

   ```sh
   shasum -a 256 -c VIctory-SebMac-v0.1.8-macOS-arm64.zip.sha256
   ```

2. **Keep your previous build and back up your saves.** Extract the ZIP and read `START HERE.txt`. The app is ad hoc signed and unnotarized. It opens without a runtime.
3. **Build R7 locally to play.** Follow the [setup guide](docs/sebmac-setup.md). You supply your own compatible game files, [texture table](docs/sebmac-setup.md#packed-textures) and local dependencies. The game and playable runtime stay on your Mac.
4. **Open Builds → Refresh.** Select the **v0.1.8 runtime**, choose **Verify files** and check the **Selected** badge. A launcher upgrade preserves your previous selection. Let shader preparation finish before the first play.

**To roll back**, quit the game, select your previous runtime in **Builds**, verify its files and reopen the previous launcher. R7 builds share the play prefix. Changing builds keeps the same saves. [Upgrade and rollback guide](launcher/app/README.md#upgrade-an-existing-installation)

## Victory-SebMac Mod Menu

Park the car and press **F6** or **Fn + F6** to switch first person on or off. Check the camera state in **F7 → 3 View**. The new controls require the [v0.1.8 runtime](docs/sebmac-setup.md). Updating the launcher alone keeps your previous runtime selected. [Camera requirements and rollback](docs/mod-menu.md#first-person)

The menu requires native Metal and a runtime with menu support. Leave **Controls → In-game overlay → Victory-SebMac Mod Menu** on. Start the game and press **F7** with the game in front. Use **Fn + F7** or **Globe + F7** if the top row controls media.

| Key | Action |
| --- | --- |
| ↑ / ↓ | Move between rows |
| ← / → or Return | Change or activate a setting |
| ⌫ | Restore the selected value in the multi-page menu |
| R | Restore the launch profile and clear the lap timer in the multi-page menu |
| Esc or F7 | Close the panel |

In v0.1.8, open the panel with the keyboard first. Use the D-pad to navigate, LB/RB to change pages, A to choose, X to reset a row and B to close.

Try night vision, neon edges, fisheye, camera speed, steering response or a throttle limit. The game keeps running while the menu is open. Changes last for the session. The menu leaves saves, money, inventory and mission progress alone. [All effects and controls](docs/mod-menu.md)

## Choose a preset

Start with **Standard** to keep the reference image quality. In **Profiles**, combine a chip choice with one memory tier. Suggestions leave existing choices in place.

| Chip | Starting point |
| --- | --- |
| M1 · M2 | Separate lighter presets. M1 renders at 960 × 540 and M2 at 1024 × 576. |
| M1 Pro · M2 Pro | Separate 1024 × 576 and 1152 × 648 presets. Lower render sizes soften the image. |
| M1 Max · M2 Max | Separate presets that keep the 1280 × 720 scene. |
| M3 Max · M4 Max · M5 Max | Experimental 1440p or higher presentation after MetalFX and short ray-traced contact shadows on visible surfaces. Both can increase GPU time. |

Generic **Pro** and **Max** remain available. The **16, 32 and 64 GB** options set cache budgets. A 16 GB Mac may still run out of memory. Hardware measurements for this release cover a **64 GB M1 Max** only. [Preset details and tradeoffs](launcher/app/README.md#presets-for-your-mac)

## Benchmarks

Standard uses a 1280 × 720 scene, 1920 × 1080 output and UI, MetalFX, frame generation and a 4 GiB texture cache. In v0.1.8 the display timing defaults stay the same. Optional 1440p presentation can increase GPU time.

The [v0.1.8 test results](docs/changes-v0.1.8.md#what-has-been-checked) cover controlled scenes with known reference images. The new moving-edge check passed 416 of 416 cases. Real driving still needs a matched comparison. There is no confirmed FPS gain.

### Earlier driving results

Earlier drives between common landmarks used the same starting save on a 24-core GPU M1 Max. The v0.1.7 test runtime was built from `c976fc46`, before the final launcher changes. Traffic and trip lengths varied.

| First drive | v0.1.6 | v0.1.7 test build |
| --- | ---: | ---: |
| Duration | 91.36 s | 102.55 s |
| Title handoffs per second | 16.20 | 16.15 |
| Displayed FPS including generated frames | 32.34 | 32.29 |
| Display interval p95 / p99 | 37.5 / 41.6 ms | 37.5 / 41.7 ms |
| Longest display interval | 137.5 ms | 62.5 ms |
| Gaps ≥90 ms | 9 | 0 |
| Unshown pictures | 8 | 3 |

The short samples show fewer large pauses. They do not establish an FPS gain. The full 355-second restart sample still had one 116.7 ms display gap on v0.1.7. Sustained driving, live visual quality and physical controller reconnects need further testing.

### Earlier motion and lighting tests

These controlled tests use synthetic scenes with a known midpoint. Lower values mean fewer errors.

| Synthetic test | v0.1.6 | v0.1.7 test build |
| --- | ---: | ---: |
| Rear glass mean error in a lateral pan, 8-bit RGB levels | 2.398 | 0.144 |
| Rear glass ghost rate, eligible endpoint comparisons | 26.06% | 0.41% |
| Brightness outliers in dim light, out of 586,232 samples | 13,409 | 5,471 |

Sliding reflections still break up in the harder test. Some text embedded in the scene is slightly less accurate. See [measurements and reproduction steps](docs/benchmarks-v0.1.7.md), [changes and limitations](docs/changes-v0.1.7.md) and the [v0.1.6 report](docs/benchmarks-v0.1.6.md).

## Project

Explore the launcher without a runtime or run the [source checks](tools/macos/tests/source-check.sh) and [launcher checks](launcher/app/README.md#build-the-launcher).

[ZebeastSantaCruz83142069](https://github.com/ZebeastSantaCruz83142069) · [GPL-3.0-or-later](LICENSE) · [Notices and credits](NOTICE.md) · [Asset policy](docs/asset-policy.md)
