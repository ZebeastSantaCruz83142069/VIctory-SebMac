# VIctory-SebMac

**[v0.2.3 · R7 Visual](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.3)** · Apple silicon · macOS 26 or later

VIctory-SebMac pairs a native Mac launcher with an R7 runtime you build locally. Choose a build, tune MetalFX and frame generation, and review frame timing after play.

**[Download Launcher 1.1.15 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.3/VIctory-SebMac-v0.2.3-macOS-arm64.zip)** · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.3/VIctory-SebMac-v0.2.3-macOS-arm64.zip.sha256) · [Setup](docs/sebmac-setup.md) · [Release notes](docs/changes-v0.2.3.md) · [Benchmarks](#benchmarks)

## What changed in v0.2.3

- **Road detail behind the car.** R7 now samples the pavement in the car’s shadow, closer to the bumper. It also checks how depth changes along the ground so wide posts and parked cars are less likely to leave colored streaks on the road.
- **Trees in motion.** MetalFX relies less on older frames in the gaps between moving leaves. In the turn-and-drive test, the upscaler retained 47% of distant detail, up from 39%.
- **Frame generation.** Generating an extra frame took **6.21–26.56% less GPU time** than in v0.2.2 across five synthetic scenes on M1 Max. The largest saving came at idle. The chase scene saved about 0.36 ms per generated frame.
- **Launcher 1.1.15 (build 19).** Existing profiles, saves and runtime selections carry over. Build and select the **v0.2.3 runtime** to get the rendering changes.

**Known limits** · Fast motion can still leave trails. Small lamps and brake lights can flicker, and scenery streaming can interrupt frame delivery. Distant leaves can still look soft when you stop after a turn. [See the full list](docs/changes-v0.2.3.md#results-and-limits).

**Recommended for M1 Max** · Start with **Standard** for 1280 × 720 rendering, 1920 × 1080 output and UI, MetalFX, 2× frame generation and a 4 GiB texture cache. Keep the default lamp setting.

[Menu controls](#victory-sebmac-mod-menu) · [Presets](#choose-a-preset) · [Release history](WHATS-NEW.md)

## Get started

Open **Builds → Check for updates** or download the **macOS-arm64.zip** asset above. GitHub’s automatic source archives contain source only.

1. **Verify the ZIP.** Save the ZIP and its checksum in the same folder. For v0.2.3, open Terminal in that folder and run the command below. Wait for `OK` before extracting.

   ```sh
   shasum -a 256 -c VIctory-SebMac-v0.2.3-macOS-arm64.zip.sha256
   ```

2. **Keep your previous build and back up your saves.** Extract the ZIP and read `START HERE.txt`. The app is ad hoc signed and unnotarized. It opens without a runtime.
3. **Build R7 locally to play.** Follow the [setup guide](docs/sebmac-setup.md). You supply your own compatible game files, [texture table](docs/sebmac-setup.md#packed-textures) and local dependencies. The game and playable runtime stay on your Mac.
4. **Open Builds → Refresh.** Select the **v0.2.3 runtime**, choose **Verify files** and check the **Selected** badge. A launcher upgrade preserves your previous selection. Let shader preparation finish before the first play.

**To roll back**, quit the game and use Launcher 1.1.15 to select your previous runtime in **Builds**. Choose **Verify files**. The launcher keeps the complete pipeline list for v0.2.0 and later and omits one incompatible entry for older supported runtimes. R7 builds share the play prefix. Changing builds keeps the same saves. [Upgrade and rollback guide](launcher/app/README.md#upgrade-an-existing-installation)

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

### Gameplay

Five Preview1 sessions on a **24-core M1 Max with 64 GB** used the same rendering code as v0.2.3. Session medians ranged from **16.04 to 17.06 rendered FPS** and **31.79 to 33.84 displayed FPS** with frame generation. Across 484 gameplay samples, the launcher counted 10 gaps of 90 ms or more. The longest lasted 1.42 seconds. These sessions had no matched v0.2.2 run, so we can’t infer an in-game FPS gain.

### GPU time per generated frame

Standard at 1280 × 720 with MetalFX, 1920 × 1080 output and 2× frame generation. Each scene uses 48 paired timings. The last column shows the median change within pairs. These timings cover only the frame-generation pass.

| Synthetic scene | v0.2.2 median | v0.2.3 median | Paired change |
| --- | ---: | ---: | ---: |
| Chase | 4.1226 ms | 3.7656 ms | −6.62% |
| Bridge | 4.0324 ms | 3.7518 ms | −6.21% |
| Shade | 3.1368 ms | 2.8646 ms | −8.82% |
| Slow | 2.9791 ms | 2.6434 ms | −11.13% |
| Idle | 2.3181 ms | 1.7005 ms | −26.56% |

### Image quality

Generated frames were closer to the reference in **30 of 36 synthetic drives**. Four tied and two got worse. In a fast drive past wide posts, incorrect road pixels per frame fell from **14,734 to 7,557**. Some painted lines on roads that brighten in the distance lost accuracy. Certain soft leaf edges also got worse.

[Gameplay samples, test methods and results](docs/benchmarks-v0.2.3.md) · [v0.2.2 results](docs/benchmarks-v0.2.2.md) · [v0.2.0 results](docs/benchmarks-v0.2.0.md)

## Earlier releases

| Earlier release | Download | What to expect |
| --- | --- | --- |
| [v0.2.2](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.2) | [Launcher 1.1.14 and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.2/VIctory-SebMac-v0.2.2-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.2/VIctory-SebMac-v0.2.2-macOS-arm64.zip.sha256) | Passing posts, road markings and night lighting. [Benchmarks](docs/benchmarks-v0.2.2.md) [Changes](docs/changes-v0.2.2.md) · [Setup](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v0.2.2/docs/sebmac-setup.md) |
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
