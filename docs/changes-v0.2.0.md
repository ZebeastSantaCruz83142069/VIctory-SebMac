# VIctory-SebMac v0.2.0

**[Download v0.2.0](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.0)** · [Launcher 1.1.13 (build 17) and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.0/VIctory-SebMac-v0.2.0-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.0/VIctory-SebMac-v0.2.0-macOS-arm64.zip.sha256) · [Installation](sebmac-setup.md)

For M1 Max, start with **Standard**. It keeps the 1280 × 720 scene, 1920 × 1080 output and UI, MetalFX, 2× frame generation and the 4 GiB texture cache. If you already use a custom profile, check its overrides after switching runtimes.

## Changes since v0.1.9

- **Fast turns and passing traffic.** Frame generation checks which surface was visible in each input. A thin post beside a vehicle and the road paint under the rear bumper can move in different directions. The renderer checks their motion separately before reusing detail.
- **Lighting and reflections.** Thin lamps and their reflections get checks for coverage, depth and motion. Adjacent lights can share a boundary. A reflection that reverses color can lose support in one channel while the other two retain detail. Stale fog and reflections expire after a missing frame.
- **Trees and fences.** MetalFX checks depth and motion near gaps in foliage and repairs invalid color samples before upscaling. Texture streaming retains compatible detail across partial uploads, retries failed requests and rejects substitutes with a different layout.
- **Frame delivery.** A waiting pair now wakes directly. The renderer rejects invalid display timestamps, shares texture checks and batches descriptor updates. Eligible 720p to 1080p SDR pairs use a faster frame-generation path. Other sizes, HDR and reset pairs keep the general path.
- **First launch.** The launcher supplies 4,705 pipeline keys, including 11 additional road entries. The runtime prepares more depth variants and corrects a verified blend mismatch. When preparing older R7 builds, the launcher omits the one entry that requires this correction.
- **Launcher.** Builds recognizes v0.2.0 and preserves your selection. The settings catalogue contains 773 switches. F6 still toggles first person and F7 opens the [mod menu](mod-menu.md).

See the [Florida v1.5.0 source review](florida-v1.5.0-review.md) for the upstream work, hardware differences and choices for M1 Max. [Source notices](../NOTICE.md)

## Results and limits

The frame-generation pass took 4.2–5.7% less GPU time than v0.1.9 in five synthetic scenes on one 64 GB M1 Max with a 24-core GPU. All ten comparisons between the specialized and general v0.2.0 paths matched pixel for pixel. See the [benchmarks](benchmarks-v0.2.0.md) for timings, image tests, a lower-resolution regression and the scope of the driving checks.

Day and night playtesting of the release gameplay code covered motion, windows, mirrors, shadows and lighting. Fast motion and reflections can still leave trails. Brake lights and small lamps can flicker. Texture streaming and shader preparation can still cause brief stalls. Other chips and memory sizes need separate testing.

## Install or roll back

1. Download the macOS arm64 ZIP and checksum. Follow the [setup guide](sebmac-setup.md) to verify the archive and build R7 locally. The app is ad hoc signed and unnotarized. You supply the game files, compatible texture table and build dependencies.
2. Keep each runtime in its own folder and back up your saves. Quit the game, open **Builds → Refresh**, select v0.2.0 and choose **Verify files**. Let shader preparation finish before driving.
3. To go back, select and verify your previous runtime. The [v0.1.9 release](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.9) remains available. Both builds share the same play prefix and saves.

[Release history](../WHATS-NEW.md) · [R7 settings](macos.md#r7-defaults-in-v020) · [Validation procedure](r7-validation.md)
