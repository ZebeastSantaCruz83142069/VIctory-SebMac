# VIctory-SebMac v0.2.2

**[Download v0.2.2](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.2)** · [Launcher 1.1.14 (build 18) and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.2/VIctory-SebMac-v0.2.2-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.2/VIctory-SebMac-v0.2.2-macOS-arm64.zip.sha256) · [Setup](sebmac-setup.md)

v0.2.2 follows [v0.2.0](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.0). The v0.2.1 builds were local previews. This release includes their rendering changes.

## Changes since v0.2.0

R7 draws an extra frame between two frames rendered by the game. This update changes how that intermediate frame handles surfaces that come into view.

- **Passing posts.** A foreground post can cross a patch of road between frames. The renderer checks where the post should be at the midpoint and preserves more of its lower edge.
- **Road markings.** R7 remembers the pavement before it passes under the car. It now stores every row, keeps more of the original brightness and places dashes, seams and shadows more accurately as they reappear.
- **Camera motion.** The game shifts the image by up to half a pixel in a repeating pattern. The new depth lookup accounts for that shift after MetalFX has aligned the color image.
- **Night lighting.** Dim pavement uses nearby lighting samples. The renderer is less likely to treat a stripe of paint as a change in illumination.
- **Colored edges.** Thin lines retain more red and blue detail where they cross a colored post.
- **Launcher 1.1.14.** Builds recognizes v0.2.2, checks its controller component and verifies its shader cache before reuse. It retains support for v0.2.0 and earlier R7 releases.

## Results and limits

Across 36 new synthetic drives, 34 had lower midpoint error and two had higher error. The mean fell from 1.044 to 0.709 on a 0–255 scale. In 105 short sequences from recorded gameplay, the difference was inconclusive.

All five synthetic scenes took more GPU time to generate a frame. The median increase within pairs ranged from **2.27% to 6.98%**. In the chase scene the median rose from 3.781 to 4.015 ms. Two ordinary sessions with the release rendering code recorded median displayed rates of 36.57 and 35.26 FPS, including generated frames. No matched comparison establishes a change in gameplay FPS. See [measurements and methods](benchmarks-v0.2.2.md).

- **Dark roads.** One synthetic drive left 8,102 violet pixels from passing posts beside the car, up from 1,448 in v0.2.0. The regression appeared with the subpixel depth change.
- **Lighting.** The edge of a pool of light can be less precise. Leave `VICTORY_FRAMEGEN_LAMP=2` at its default. Some night scenes deteriorate further when it is disabled.
- **After a camera cut.** The renderer needs to see the road again. Pale patches can appear for the first 35–45 m. Some dashes begin too early or look patchy, and a dark pavement joint can disappear.
- **Motion and loading.** Reflections and fast movement can leave trails. Trees may sparkle or soften briefly after a turn. Brake lights and small lamps can flicker. Streaming and shader preparation can cause stalls. Both measured sessions had a display gap over half a second in the first counted window.
- **Test coverage.** The measurements cover one 64 GB M1 Max with a 24-core GPU. There was no controlled day and night comparison of the final renderer against v0.2.0.

## Install or roll back

1. Back up your saves and keep your previous build. Follow the [setup guide](sebmac-setup.md) to build the v0.2.2 runtime in a new folder. The download contains the launcher and source. You supply the game, texture table and local dependencies.
2. Quit the game and open **Builds → Refresh**. Select **v0.2.2**, choose **Verify files** and confirm the **Selected** badge. Updating the launcher alone keeps the old selection.
3. Allow time to prepare shaders on first launch. Standard retains 1280 × 720 rendering, 1920 × 1080 output and UI, MetalFX, 2× frame generation and the 4 GiB texture cache. The launcher still supplies 4,705 pipeline keys.
4. To roll back, quit the game and select and verify **v0.2.0** in the same launcher. R7 runtimes share a play prefix and saves. Switching builds leaves your profiles and controls in place.

[Release history](../WHATS-NEW.md) · [R7 settings](macos.md#r7-defaults-in-v022) · [Validation procedure](r7-validation.md)
