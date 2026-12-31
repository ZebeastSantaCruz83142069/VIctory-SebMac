# VIctory-SebMac

**[v0.2.2 · R7 Visual](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.2)** · Apple silicon · macOS 26 or later

VIctory-SebMac pairs a native Mac launcher with an R7 runtime you build locally. Choose a build, tune MetalFX and frame generation, and review frame timing after play.

**[Download Launcher 1.1.14 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.2/VIctory-SebMac-v0.2.2-macOS-arm64.zip)** · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.2/VIctory-SebMac-v0.2.2-macOS-arm64.zip.sha256) · [Setup](docs/sebmac-setup.md) · [Release notes](docs/changes-v0.2.2.md) · [Benchmarks](#benchmarks)

## What changed in v0.2.2

This release improves how R7 draws the extra frame between two rendered frames. Install the matching runtime to see the changes. Updating the launcher preserves your selected build.

- **Passing posts.** Thin posts retain more of their shape as they cross the road. The renderer also leaves fewer colored fragments beside them in most synthetic tests.
- **Lane markings and shadows.** The renderer tracks the road before it disappears under the car. It accounts for the game’s half-pixel camera shifts when placing lane dashes, pavement joints and shadows behind the bumper.
- **Driving at night.** Newly visible road keeps more of its original brightness. The renderer is less likely to mistake crosswalk stripes for changes in lighting.
- **Launcher 1.1.14 (build 18).** The Builds page recognizes v0.2.2 alongside v0.2.0 and older R7 releases. Profiles, controls and save locations stay the same.

**The tradeoff** · Midpoint error fell in **34 of 36 synthetic drives**. The frame-generation pass took **2.27–6.98% more GPU time** on M1 Max. The tests establish no in-game FPS gain. One dark-road test left more violet trails beside the car, and some light boundaries were less precise. [See the results and exceptions](docs/benchmarks-v0.2.2.md).

**Recommended for M1 Max** · Start with **Standard** for 1280 × 720 rendering, 1920 × 1080 output and UI, MetalFX, 2× frame generation and a 4 GiB texture cache. Keep the default lamp setting. Fast turns can still produce trails or briefly soft trees. Small lights can flicker and loading scenery can interrupt frame delivery.

[Menu controls](#victory-sebmac-mod-menu) · [Presets](#choose-a-preset) · [Release history](WHATS-NEW.md)

## Get started

Open **Builds → Check for updates** or download the **macOS-arm64.zip** asset above. GitHub’s automatic source archives contain source only.

1. **Verify the ZIP.** Save the ZIP and its checksum in the same folder. For v0.2.2, open Terminal in that folder and run the command below. Wait for `OK` before extracting.

   ```sh
   shasum -a 256 -c VIctory-SebMac-v0.2.2-macOS-arm64.zip.sha256
   ```

2. **Keep your previous build and back up your saves.** Extract the ZIP and read `START HERE.txt`. The app is ad hoc signed and unnotarized. It opens without a runtime.
3. **Build R7 locally to play.** Follow the [setup guide](docs/sebmac-setup.md). You supply your own compatible game files, [texture table](docs/sebmac-setup.md#packed-textures) and local dependencies. The game and playable runtime stay on your Mac.
4. **Open Builds → Refresh.** Select the **v0.2.2 runtime**, choose **Verify files** and check the **Selected** badge. A launcher upgrade preserves your previous selection. Let shader preparation finish before the first play.

**To roll back**, quit the game and use Launcher 1.1.14 to select your previous runtime in **Builds**. Choose **Verify files**. The launcher keeps the complete pipeline list for v0.2.0 and omits one incompatible entry for older supported runtimes. R7 builds share the play prefix. Changing builds keeps the same saves. [Upgrade and rollback guide](launcher/app/README.md#upgrade-an-existing-installation)

## Victory-SebMac Mod Menu

Park the car and press **F6** or **Fn + F6** to switch first person on or off. Check the camera state in **F7 → 3 View**. First person requires a [v0.1.8 or later runtime](docs/sebmac-setup.md). Updating the launcher alone keeps your previous runtime selected. [Camera requirements and rollback](docs/mod-menu.md#first-person)

The menu requires native Metal and a runtime with menu support. Leave **Controls → In-game overlay → Victory-SebMac Mod Menu** on. Start the game and press **F7** with the game in front. Use **Fn + F7** or **Globe + F7** if the top row controls media.

| Key | Action |
| --- | --- |
| ↑ / ↓ | Move between rows |
| ← / → or Return | Change or activate a setting |
| ⌫ | Restore the selected value in the multi-page menu |
| R | Restore the launch profile and clear the lap timer in the multi-page menu |
| Esc or F7 | Close the panel |

Open the panel with the keyboard first. Use the D-pad to navigate, LB/RB to change pages, A to choose, X to reset a row and B to close.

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

Measurements come from one M1 Max with a 24-core GPU and 64 GB of memory running macOS 26.6.2. The synthetic tests use Standard at 720p with 1080p output unless a row specifies another size.

### Image quality

The test renderer knows what the exact frame halfway between two inputs should look like. Lower values mean fewer errors. The first row gives each of the 36 new synthetic drives equal weight. The other rows show specific cases.

| Synthetic test | v0.2.0 | v0.2.2 |
| --- | ---: | ---: |
| Mean midpoint error across 36 drives, 8-bit levels | 1.044 | **0.709** |
| Wrong pixels on passing posts at 2.6 m per frame | 12,084 | **2,299** |
| Wrong pixels on road and markings behind the car at 2.6 m per frame | 10,827 | **7,940** |
| Violet traces on a dark road in the worst regression, pixels | 1,448 | **8,102** |

Error fell by about **32% on average** across the 36 synthetic drives. Two drives got worse. A separate check using 105 short sequences from recorded gameplay showed no clear improvement. Those clips were too short to test how the renderer remembers the road.

### GPU time to generate one frame

Each scene used 48 pairs of matching inputs. The last column gives the median percentage change within pairs. A positive change means the pass took longer.

| Scene | v0.2.0 median | v0.2.2 median | Paired change |
| --- | ---: | ---: | ---: |
| Chase | 3.781 ms | 4.015 ms | +6.92% |
| Bridge | 3.718 ms | 4.011 ms | +6.98% |
| Shade | 3.027 ms | 3.121 ms | +3.51% |
| Slow | 2.965 ms | 3.020 ms | +2.27% |
| Idle | 2.187 ms | 2.317 ms | +5.97% |

### Frame rate in play

Two ordinary play sessions used the same rendering code as v0.2.2. The launcher reports medians over roughly five-second gameplay windows. **Displayed FPS includes generated frames.**

| Session | Sampled time | Rendered FPS | Displayed FPS | Gaps ≥90 ms | Longest gap |
| --- | ---: | ---: | ---: | ---: | ---: |
| A | 433 s | 18.32 | 36.57 | 2 | 550 ms |
| B | 110 s | 17.68 | 35.26 | 2 | 529 ms |

Both longest gaps occurred in the first counted window. These sessions had no matched v0.2.0 runs. An earlier comparison used different preview code and ended early. Neither establishes a change in gameplay FPS or stutter.

[Full measurements, methods and repeatable tests](docs/benchmarks-v0.2.2.md) · [v0.2.0 report](docs/benchmarks-v0.2.0.md) · [v0.1.9 report](docs/benchmarks-v0.1.9.md)

## Earlier releases

| Earlier release | Download | What to expect |
| --- | --- | --- |
| [v0.2.0](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.0) | [Launcher 1.1.13 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.0/VIctory-SebMac-v0.2.0-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.0/VIctory-SebMac-v0.2.0-macOS-arm64.zip.sha256) | Earlier motion, lighting, foliage and streaming fixes. [Changes](docs/changes-v0.2.0.md) · [Setup](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v0.2.0/docs/sebmac-setup.md) |
| [v0.1.9](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.9) | [Launcher 1.1.12 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.9/VIctory-SebMac-v0.1.9-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.9/VIctory-SebMac-v0.1.9-macOS-arm64.zip.sha256) | Fewer trails behind the car and on the windshield, steadier overhead wires, lighting fixes and better recovery after a stall. [Changes and known issues](docs/changes-v0.1.9.md) |
| [v0.1.8](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.8) | [Launcher 1.1.11 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.8/VIctory-SebMac-v0.1.8-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.8/VIctory-SebMac-v0.1.8-macOS-arm64.zip.sha256) | First person with F6, a five-page F7 menu and fixes for moving edges, glass and shadows. [Changes and known issues](docs/changes-v0.1.8.md) |
| [v0.1.7 prerelease](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.7) | [Launcher 1.1.10 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.7/VIctory-SebMac-v0.1.7-macOS-arm64.zip) | Earlier F7 menu and chip presets. [Setup](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v0.1.7/docs/sebmac-setup.md) |
| [v0.1.6](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.6) | [Launcher 1.1.9 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.6/VIctory-SebMac-v0.1.6-macOS-arm64.zip) | Earlier release for rollback. [Setup](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v0.1.6/docs/sebmac-setup.md) |

<details>
<summary>Earlier motion tests and driving results through v0.1.9</summary>

### Picture quality, v0.1.8 against v0.1.9

These tests give both versions the same synthetic input with a known correct picture. Lower is better, except for the moving corner.

| Test | v0.1.8 | v0.1.9 |
| --- | ---: | ---: |
| Road under the rear tires, cells with the wrong history | 192 of 192 | **0 of 192** |
| Sloping motion over 48 frames, wrong pixels | 192 of 7,920 | **0 of 7,920** |
| Moving corner, worst layout, correct samples | 0 of 64 | **64 of 64** |
| Fast road just under the bumper, ghost rate | 58.1% | **44.3%** |
| Road uncovered by the moving car, ghost rate | 22.6% | **21.5%** |
| Thin windshield detail, three hard cases, mean error in 8-bit levels | 12.27 / 27.02 / 22.79 | **0.42 / 3.83 / 0.00** |
| First-person picture, 22 scenes, mean error in 8-bit levels | 0.575 | 0.575 |
| GPU time to generate one frame | about 4 ms | about 4 ms (0.7–1.0% less) |

### Frame rate in play

These figures pool ordinary play on Standard, 1080p output. Displayed frames include generated ones.

| Measure | v0.1.8 gameplay code | v0.1.9 Preview5 |
| --- | ---: | ---: |
| Sessions and play counted | 8 in 75 min | 5 in 46 min |
| Real frames per second | 16.8 | 16.3 |
| Displayed frames per second | 33.3 | 32.4 |
| Typical range of displayed FPS (5th to 95th percentile) | 29.3–39.8 | 27.4–37.2 |
| Gaps of 90 ms or more | 26 | 12 |
| GPU errors | 0 | 0 |

**Read these as samples of play.** Routes, traffic and some settings differed, and parts of two v0.1.9 sessions were screen-recorded. v0.1.9 was 2–3% lower here, which is within the spread between sessions. One v0.1.8 session caused 21 of its 26 gaps, so the lower count does not show smoother play. A matched drive between the two versions is still needed.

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

</details>

## Project

Explore the launcher without a runtime or run the [source checks](tools/macos/tests/source-check.sh) and [launcher checks](launcher/app/README.md#build-the-launcher).

[ZebeastSantaCruz83142069](https://github.com/ZebeastSantaCruz83142069) · [GPL-3.0-or-later](LICENSE) · [Notices and credits](NOTICE.md) · [Asset policy](docs/asset-policy.md)
