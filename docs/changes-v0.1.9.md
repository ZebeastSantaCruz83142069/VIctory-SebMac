# VIctory-SebMac v0.1.9

R7 Visual and VIctory Launcher 1.1.12, build 16. [Download the stable release](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.9) or read the [setup guide](sebmac-setup.md). This release was tested as Preview5.

The ZIP contains the Apple silicon launcher, corresponding source, documentation and notices. Build the runtime locally from a clone of the v0.1.9 tag. You supply the game files, an authorized texture table and the local dependencies.

## Start and rollback

Keep the previous runtime, launcher and a save backup. Keep the runtimes in separate folders. In **Builds**, choose **Refresh**, select the new folder and choose **Verify files**. To go back, quit the game, select your previous runtime and verify it. R7 builds share the same play prefix and saves. The new runtime prepares its own shaders, so allow time for that before the first start.

If you already run Preview5, the picture and performance stay the same. The release adds the v0.1.9 label, the matching launcher and these notes.

## What changed

- In chase view, the renderer follows the road markings immediately below the rear bumper. The generator rejects nearly stationary trim when the ground is moving and both frames confirm the road surface. It checks surrounding depth before reconstructing a strip of road. This reduces short streaks under the tires while keeping the car in front.
- The optional MetalFX edge check can reduce color left behind by high-contrast moving silhouettes. Standard keeps it off because corrections that help a real frame can still make a generated one worse. It uses the current depth edge and up to three earlier positions to bound the colors at the edge. It leaves the sharpened image alone across cuts, ambiguous steps, changes of exposure and unsupported formats. The history stores depth and positions only.
- On open sky, the renderer checks the wire’s position, coverage and depth in both real frames before correcting a generated frame. A foreground obstruction, conflicting motion or an invisible wire limits the correction. The regular wire overlay still works when the extra pass is unavailable.
- Layered lights keep their drawing order while the GPU batches distant light lookups. Motion and light histories now reset after incomplete work. CPU and GPU fence signals also wake waiting Metal queues.
- The renderer now orders overlapping compute copies when separate Metal buffers refer to the same address range. Phone camera images can update the linear readback target repeatedly. Both changes come from [ZverDVD v0.6.5](https://github.com/Animacustoms/ZverDVD/releases/tag/zverdvd-v0.6.5).

## What to look for

Keep **Standard** and the same camera, save, render size and display settings for comparisons. Standard still renders at 1280 × 720 and presents at 1920 × 1080 with MetalFX and motion interpolation. Allow a first pass to populate new shader caches. Compare subsequent passes on power, recording actual rendered frames, presented frames and the longest gaps separately.

- Drive across lane markings at speed in chase view, then turn. Check the road immediately under the bumper, the tire silhouettes and bright lines next to them. Look for short trails, double edges or patches that linger.
- After a stall, look for a doubled silhouette. MVFG skips one interpolation if the gap exceeds both 95 ms and 2.2 times the median of the last five frame intervals. The next pair starts from the new real picture.
- Drive past utility lines against the sky, cut to a different camera and check the next frame. The renderer draws eligible wires from current coverage and depth. When no prior resolve is available it keeps them in the scene. A skipped view drops its old coverage.
- Pass a thin pole in front of a lamp or the edge of a headlight beam. The lighting grid keeps separate depths and follows nearby surfaces in the same frame. Watch for jumps at cell boundaries and check brake lights at night.
- Check glass, window trim and vehicle shadows from chase and cockpit views. Texture comparison now catches changes to alpha alone. Compatible shadow operations can run together, with the original path available for other inputs.
- Watch signs and moving road markings as the camera turns. The renderer preserves sampler bias and compute color conversion, repairs missing texture levels and checks for stale data when mappings change. A late or failed upscaler must leave a complete picture.

## Work carried over

This release adapts [ZverDVD v0.6.5](https://github.com/Animacustoms/ZverDVD/releases/tag/zverdvd-v0.6.5) for the existing x86-64 Wine and Metal path. See [source notices](../NOTICE.md#additional-adaptations-for-victory-sebmac-v019) for credits and the [R7 launch script](../tools/macos/zver-r7.sh) for exact defaults.

- Graphics work includes specialized small passes, a shorter presentation path for eligible frames, reuse of compatible mesh work, stage-specific shader translation, revised shader cache keys and prioritization of short compilations. A rejected pipeline archive can fall back to rebuilding.
- Streaming work includes batched page mapping, priority for older storage requests, bounded recovery of failed reads, vectorized texture decoding and fewer duplicate copies during shader preparation. Audio changes include vectorized sample conversion and a leaner XMA decode path.
- The launcher checks the three game settings for an explicit 30 or 60 FPS request together. An invalid or incomplete request leaves them alone. A requested cap is not a guaranteed frame rate. This check requires launcher 1.1.12.

This release does not force a title clock, change the player's chosen FPS limit, lower default detail, remove crowds or disable interpolation. Explicit 4K output and experimental texture preallocation remain optional. The extra controls for B8G8R8X8 alpha and higher anisotropy on existing anisotropic samplers are also off by default. Native ARM desktop audio changes do not apply to this Wine path.

## What has been checked

Synthetic tests with a known correct picture compared this renderer with v0.1.8 on the same inputs.

| Test | v0.1.8 | v0.1.9 |
| --- | ---: | ---: |
| Road strip under the rear tires, cells with the wrong history | 192 of 192 | 0 of 192 |
| Sloping motion, wrong pixels | 192 of 7,920 | 0 of 7,920 |
| Fast road just under the bumper, ghost rate | 58.1% | 44.3% |
| Thin windshield detail in one hard case, mean error in 8-bit levels | 12.27 | 0.42 |
| GPU time of a synthetic generated frame | about 4 ms | about 4 ms |

The renderer tests passed 1,525 checks with 57 skipped, and the translator tests passed 546 with 16 skipped. The [benchmark report](benchmarks-v0.1.9.md) has every figure, the method and the commands to repeat the synthetic tests. The remaining checks in the title are in [the validation guide](r7-validation.md).

## Open issues

- **There is no FPS gain.** Five play sessions with Preview5 averaged 16.3 real and 32.4 displayed frames per second. Eight sessions with the v0.1.8 gameplay code averaged 16.8 and 33.3. Routes, traffic and some settings differed and parts of two sessions were screen-recorded. A matched drive is still needed to tell whether v0.1.9 is slower.
- **Long gaps remain.** The Preview5 sessions had 12 display gaps of at least 90 ms in 46 minutes of counted play.
- **Trails can still appear** behind fast-moving edges and in reflections. The windshield correction still misses some thin detail in the hardest test.
- **Brake lights** can still alternate between bright and dim in real frames.
- Night driving, long sessions, window shadows and controller reconnection need more testing in the game. Hardware checks cover a 64 GB M1 Max only.
