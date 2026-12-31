# VIctory-SebMac v0.2.3

**[GitHub release](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.3)** · [Launcher 1.1.15 (build 19) and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.3/VIctory-SebMac-v0.2.3-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.3/VIctory-SebMac-v0.2.3-macOS-arm64.zip.sha256) · [Setup](sebmac-setup.md) · [Benchmarks](benchmarks-v0.2.3.md)

For M1 Max, start with **Standard**. It keeps the 1280 × 720 scene, 1920 × 1080 output and UI, MetalFX, 2× frame generation and the 4 GiB texture cache. Controls, settings and the 4,705 initial pipeline keys stay the same.

## Changes since v0.2.2

- **Fewer streaks behind the car.** R7 checks how depth changes across the ground before storing an image of the road. This helps exclude wide posts, walls and parked cars. R7 also samples road paint in the car’s shadow, closer to where it comes back into view.
- **Distant trees in motion.** The upscaler uses less history between moving leaves. This affects both rendered and generated frames.
- **Lower GPU cost.** Shader changes reduce memory stalls. In 795 pairs of synthetic images the speed changes alone preserved every pixel and the stored road data.
- **Launcher 1.1.15.** Builds recognizes v0.2.3 alongside v0.2.2 and earlier releases. Installing the launcher preserves your selection. Select the matching runtime for the new renderer.

## Results and limits

Across five synthetic scenes, the frame-generation pass took 6.21–26.56% less GPU time than in v0.2.2. The generated frame was closer to the reference in 30 of 36 synthetic drives. Four tied and two regressed. [Five ordinary play sessions](benchmarks-v0.2.3.md#gameplay-on-m1-max) showed occasional pauses, the longest lasting 1.42 seconds. There was no controlled in-game comparison.

- **Small distant lamps can flicker** as much as in v0.2.2. What we tried brought the flicker down, but made that step take 1.8 to 3.7 times as long. It is not included.
- The edge of a light on the road at night can be less exact than in v0.2.0, as in v0.2.2.
- Passing posts look as in v0.2.2. That is far better than in v0.2.0, but not exact.
- **Trees could look worse** if the game draws soft leaf edges that carry the depth of the sky. We do not know whether it does.
- Trees that stand still on the screen, or after a turn that ends in a stop, are as soft as before.
- On a road that is brighter far away than close by, painted lines behind the car can be slightly less exact.
- After a camera cut the renderer has to learn the road again. For the first 35 to 45 m, pale patches can appear on the road behind the car.
- Brake lights can flicker. Fast motion and reflections can still leave trails. Texture streaming and shader preparation can still cause brief stalls.
- Only one 64 GB M1 Max with a 24-core GPU was tested. Other chips and memory sizes need separate testing.

## Install or roll back

1. Download the ZIP and its checksum. Verify the ZIP, keep your previous app and back up your saves. The launcher is ad hoc signed and unnotarized.
2. Follow the [setup guide](sebmac-setup.md) to build v0.2.3 locally in a separate folder. The ZIP includes the launcher and source. You supply compatible game files, texture tables and local dependencies.
3. Quit the game, open **Builds → Refresh**, select **v0.2.3** and choose **Verify files**. Allow shader preparation to finish.
4. To go back, quit the game and select and verify v0.2.2. The runtimes share saves.

[Release history](../WHATS-NEW.md) · [R7 settings](macos.md#r7-defaults-in-v023-and-v022) · [Validation procedure](r7-validation.md)
