# VIctory-SebMac v0.2.2

**Not released yet.** This page describes a local candidate. The current release is [v0.2.0](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.0). There is no public v0.2.1. That number was used for local previews only.

For M1 Max, start with **Standard**. It keeps the 1280 × 720 scene, 1920 × 1080 output and UI, MetalFX, 2× frame generation and the 4 GiB texture cache. Settings, controls, the list of 4,705 pipeline keys and your saves stay as they were in v0.2.0.

## Changes since v0.2.0

All of them are in frame generation, the step that draws one extra picture between two pictures of the game.

- **Posts beside the road.** Half way between two pictures a near post stands where both of them show bare road. v0.2.0 painted road over its lower part and left pieces of the post beside it. In the tests, about four of five wrong pixels on posts are gone, and more than nine of ten beside them.
- **The road behind your car.** The renderer remembers the road ahead and shows it again where it comes out from behind the car. It now keeps every row, puts it where it belongs and leaves it as bright as it was seen. Lane dashes and joints hold together better.
- **Where the game draws.** The game shifts every picture by up to half a pixel, in 18 places that repeat. MetalFX takes the shift out of the picture, but the depth still has it, so the remembered road moved a little from picture to picture. The renderer now looks the depth up where the game drew it.
- **Light on the road at night.** Remembered road no longer turns dark by itself. A place with hardly any light takes the light of its neighbors. Stripes on the road, such as the bars of a crossing, are mistaken for light less often.
- **Colored edges.** Where a dark line on a wall meets a colored post, the edge keeps its red and blue.

## Results and limits

**Picture quality was measured on synthetic drives only**, where the correct picture between two others is known. In five sets of drives that were held back while the changes were made, the mean error fell by 21 to 54%. In 36 new drives, scored once at the end, it fell in 34 and rose in 2. On recorded pictures of the game neither version is better. Those recordings are too short to show what the remembered road does.

**There is no gain in frames per second.** One generated picture takes about a quarter of a millisecond more GPU time on a drive, 4.02 instead of 3.78 ms. A picture of the game takes about 55 ms on this Mac. Five drives in the game showed no difference larger than that between two drives of the same build. The series was cut short and gives no verdict. See the [benchmarks](benchmarks-v0.2.2.md) for all numbers, including the cases that got worse.

Known limits:

- **Pieces of posts on the road.** In one of the 36 new drives, on a dark road, pieces of passing posts stay on the road beside the car in the color of the post. That drive is worse than in v0.2.0. The last change, where the depth is looked up, brought it. It is not fixed.
- The edge of a light on the road can be less exact than in v0.2.0.
- In single synthetic drives a dark joint beside the car is missing, or a dash that the car hides begins too early. The dash behind the car can look patchy.
- After a camera cut the renderer has to learn the road again. For the first 35 to 45 m, pale patches can appear on the road behind the car.
- Distant trees can look soft or sparkle for a second or two after a quick turn. Brake lights and small lamps can flicker. In synthetic scenes a mask in the upscaler causes most of that, but without the mask other lamps get worse. It stays as it was. Fast motion and reflections can still leave trails.
- Texture streaming and shader preparation can still cause brief stalls.
- Only one 64 GB M1 Max with a 24-core GPU was tested. Other chips and memory sizes need separate testing.

TO FILL: result of the day and night playtest with the exact build.

## Install or roll back

There is no download for v0.2.2 yet.

1. A local build goes into a folder of its own beside v0.2.0. Quit the game, open **Builds → Refresh**, select the build and choose **Verify files**.
2. The Metal bridge is new, so the first start prepares shaders once more. Let it finish before driving.
3. To go back, quit the game, then select and verify v0.2.0. Both builds share the same play prefix and saves.

[Release history](../WHATS-NEW.md) · [R7 settings](macos.md#r7-defaults-in-v020) · [Validation procedure](r7-validation.md)
