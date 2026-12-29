# VIctory-SebMac v0.1.9 Preview5

This is a local preview based on v0.1.8. The R7 compatibility label stays at v0.1.8. Identify a preview by its folder and build stamp. To try it, close the game, refresh **Builds**, select the Preview5 folder and choose **Verify files**. To roll back, quit the game and select the previous verified folder. R7 installations share the same regular play prefix and saves.

## Changes in Preview5

- Follow the road markings immediately below the rear bumper in chase view. The generator rejects nearly stationary trim when the ground is moving and both frames confirm the road surface. It checks surrounding depth before reconstructing a strip of road. This reduces short streaks under the tires while keeping the car in front.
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
- Watch signs and moving road markings as the camera turns. The preview preserves sampler bias and compute color conversion, repairs missing texture levels and checks for stale data when mappings change. A late or failed upscaler must leave a complete picture.

## Work carried over

The preview adapts [ZverDVD v0.6.5](https://github.com/Animacustoms/ZverDVD/releases/tag/zverdvd-v0.6.5) for the existing x86-64 Wine and Metal path. See [source notices](../NOTICE.md#additional-adaptations-for-victory-sebmac-v019) for credits and the [R7 launch script](../tools/macos/zver-r7.sh) for exact defaults.

- Graphics work includes specialized small passes, a shorter presentation path for eligible frames, reuse of compatible mesh work, stage-specific shader translation, revised shader cache keys and prioritization of short compilations. A rejected pipeline archive can fall back to rebuilding.
- Streaming work includes batched page mapping, priority for older storage requests, bounded recovery of failed reads, vectorized texture decoding and fewer duplicate copies during shader preparation. Audio changes include vectorized sample conversion and a leaner XMA decode path.
- The launcher checks the three game settings for an explicit 30 or 60 FPS request together. An invalid or incomplete request leaves them alone. A requested cap is not a guaranteed frame rate. This check requires a launcher built from this source.

The preview does not force a title clock, change the player's chosen FPS limit, lower default detail, remove crowds or disable interpolation. Explicit 4K output and experimental texture preallocation remain optional. The extra controls for B8G8R8X8 alpha and higher anisotropy on existing anisotropic samplers are also off by default. Native ARM desktop audio changes do not apply to this Wine path.

## Scope of testing

Synthetic tests cover lighting transitions, depth and coverage, texture updates, shader translation, queue recovery, decoder output and launcher settings. They do not establish in-game frame rates. Check real driving, night lighting, reflective surfaces and frame pacing before treating this preview as a release candidate.
