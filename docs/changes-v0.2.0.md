# VIctory-SebMac v0.2.0 development builds

This is a local preview for Apple silicon. The last stable release is [v0.1.9](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.9). The preview folder identifies the build. The runtime still reports the previous release version.

## What to look for

- **Fast turns and passing traffic.** Frame generation checks which surface was actually visible in each input. A thin post beside a vehicle and the road paint under the rear bumper can move in different directions. The renderer checks their motion separately before reusing detail.
- **Lighting and reflections.** Thin lamps and their reflections get checks for coverage, depth and motion. Adjacent lights can share a boundary. An edge that reverses its color in a reflection can lose support in one channel while the other two retain detail.
- **Trees and fences.** The upscaler checks depth and motion near gaps in foliage. Texture streaming retains compatible detail across partial uploads and retries failed requests. The renderer rejects a substitute texture with an incompatible layout.
- **Frame pacing.** Startup preparation includes more of the pipeline variants used on the road. The renderer also shares work between nearby texture checks and descriptor updates. A specialized frame-generation pass handles eligible 1280 × 720 inputs with a 1920 × 1080 SDR output. Other sizes, HDR and reset pairs retain the general path.

See the [Florida source comparison](florida-v1.5.0-review.md) for the upstream changes and hardware differences.

## Verification and rollback

Follow the [R7 checks](r7-validation.md) for matched driving, lighting and synthetic tests. Synthetic results alone cannot establish frame pacing or verify the appearance of streetlamps at night. Compare real and generated frame rates separately, including long gaps, after each build has prepared its own shaders.

Keep each runtime in its own folder. After quitting the game, open **Builds**, refresh the list, select the intended folder and choose **Verify files**. Select and verify the previous folder to go back. The normal launcher uses the same play prefix and saves for both builds. Keep a save backup.
