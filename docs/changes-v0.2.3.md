# VIctory-SebMac v0.2.3

**Not released yet.** This page describes a local candidate. The current release is [v0.2.0](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.0). v0.2.1 and v0.2.2 were local previews only. v0.2.3 contains [everything in v0.2.2](changes-v0.2.2.md).

For M1 Max, start with **Standard**. It keeps the 1280 × 720 scene, 1920 × 1080 output and UI, MetalFX, 2× frame generation and the 4 GiB texture cache. Settings, controls, the list of 4,705 pipeline keys and your saves stay as they were in v0.2.0.

## Changes since v0.2.2

- **Less GPU time for generated pictures.** Eleven changes to the shader let it wait less for memory. The pictures they make are the same to the last bit. In the tests a generated picture takes 6 to 27% less GPU time than in v0.2.2.
- **No more pieces of posts on the road.** This was the known fault of v0.2.2. The renderer remembers the road ahead and took the middle of wide posts, walls and parked cars for road. It now leaves out whatever does not recede like the ground.
- **The road that comes out from behind your car.** That ground lies in your car's shadow first. The renderer now learns it there, up close. Before, it kept what it had seen of it forty meters ahead, so paint could look soft or end too early.
- **Distant trees while you drive.** Crowns went soft as soon as the car moved, because MetalFX filled the gaps between leaves with old pictures. It now takes less of the old pictures there. This is in the upscaler, so it helps every picture, not only the generated ones.

## Results and limits

**Everything here was measured on drawn test scenes, where the correct picture is known. Nothing was measured in the game yet.** In 36 random drives that were used only once, at the end, the mean error of the generated picture was lower than in v0.2.2 in 30 and higher in 2. See the [benchmarks](benchmarks-v0.2.3.md) for all numbers, including the cases that got worse.

**Do not expect more frames per second from this.** The generated picture costs about 4 ms and a picture of the game about 55 ms on this Mac. The time saved is about a quarter of a millisecond on a drive.

Known limits:

- **Small distant lamps can flicker** as much as in v0.2.2. What we tried brought the flicker down, but made that step take 1.8 to 3.7 times as long. It is not included.
- The edge of a light on the road at night can be less exact than in v0.2.0, as in v0.2.2.
- Passing posts look as in v0.2.2. That is far better than in v0.2.0, but not exact.
- **Trees could look worse in one case:** if the game draws soft leaf edges that carry the depth of the sky. We do not know whether it does.
- Trees that stand still on the screen, or after a turn that ends in a stop, are as soft as before.
- On a road that is brighter far away than close by, painted lines behind the car can be slightly less exact.
- After a camera cut the renderer has to learn the road again. For the first 35 to 45 m, pale patches can appear on the road behind the car.
- Brake lights can flicker. Fast motion and reflections can still leave trails. Texture streaming and shader preparation can still cause brief stalls.
- Only one 64 GB M1 Max with a 24-core GPU was tested. Other chips and memory sizes need separate testing.

TO FILL: result of the day and night playtest with the exact build.

## Install or roll back

There is no download for v0.2.3 yet.

1. A local build goes into a folder of its own beside the others. Quit the game, open **Builds → Refresh**, select the build and choose **Verify files**.
2. The Metal bridge is new, so the first start prepares shaders once more. Let it finish before driving.
3. To go back, quit the game, then select and verify v0.2.2-Preview1 or v0.2.0. All builds share the same play prefix and saves.

[Release history](../WHATS-NEW.md) · [R7 settings](macos.md#r7-defaults-in-v020) · [Validation procedure](r7-validation.md)
