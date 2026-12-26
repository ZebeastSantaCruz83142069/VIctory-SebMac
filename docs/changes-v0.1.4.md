# VIctory-SebMac v0.1.4

This is an experimental Apple silicon runtime and a separate macOS launcher. The app shows **1.1.7 (build 11)**. The ZIP includes the launcher and source. Build and stage the R7 runtime locally. Its internal directory still starts with `VIctory-SebMac-1.0.0-R7` to preserve compatibility with existing installations.

[Download launcher and source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.4/VIctory-SebMac-v0.1.4-macOS-arm64.zip) · [Checksums and release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.4) · [M1 Max measurements](measurements-v0.1.4.md)

## Upgrading

**v0.1.4 is the release after v1.0.2.** The launcher keeps a saved choice, then prefers the Installed folder, then the most recently packaged build. It does not compare version numbers. If the Play page shows an older selection, choose **Builds → Refresh**, select **v0.1.4** and use **Verify files**.

Keep the previous app and runtime until you have tested the new pair. The launcher remembers a selected build, so installing a new app alone can leave you running the previous code. [Stage the new runtime beside it](sebmac-setup.md#3-stage-the-release-runtime), refresh **Builds**, select **v0.1.4** and verify the manifest. The selected R7 builds share the normal play prefix. Back up your saves before switching.

The download excludes game data, Wine, Apple binaries and the packed-texture table. A new installation needs an authorized local copy of the table. The launcher can find an existing compatible file or remember one you select in **Launch options → Packed textures**. Keep the older app if it holds your only copy. [See local input requirements and recovery steps](sebmac-setup.md#packed-textures).

## What to look for

- **Startup.** The launcher prepares shaders and a list of common Metal pipelines. It verifies that the translator cache and a matching archive still exist before skipping a pass. A failed cache write or interrupted pass can retry on the next start. The report separates unsupported programs from positive cache hits. The first read can still take time after preparation. A black screen during startup has been observed. New scenes and shader variants can still do work during play.
- **Driving.** Descriptor workers can look up immutable shapes without competing for a read lock on every record. Streaming reuses bounded buffers. Texture eviction updates its lookup index while the same memory is locked, and concurrent refills of one typed view are serialized.
- **Night lighting.** Standard synchronizes compute-written depth maps at grouped barriers before lighting can sample them through an index. It samples small light sources over a wider area and stabilizes contact shading in the dark-sky ambient floor. A missing sky view falls back to the constant floor. When the area sampler cannot compile, the renderer retries with matching scalar dispatch sizes. A partial depth copy no longer suppresses a later retry. True ray-traced lamp shadows remain unavailable on this profile.
- **Movement.** Interpolation checks the nearer surface at crossings and distinguishes an unknown motion vector from a measured zero. It checks newly visible backgrounds and breaks pairs when the picture or HUD layout changes. The threshold follows the reported display refresh rate and uses hysteresis to avoid rapid toggling.
- **Loading screens.** Scaled overlays retain their opacity. A missing main picture can still display the interface over black and invalidates the prior picture. These changes address specific compositing errors. Other title-specific loading defects remain possible.
- **Audio.** A short adaptive queue feeds the host audio endpoint at 48 kHz for supported static objects. It adds delay in exchange for a reserve during short mixer stalls. Dynamic or unsupported streams use the host path. The XMA decoder preserves complete frames split across two valid inputs and handles a frame skipped in full without adding a silent block. It preserves input refills during cursor updates, sends ready samples when space opens and allows completed Opus results through during another decode. A short timed wait after mixer polls and a bounded queue refill aim to reduce interruptions. If the decoder worker cannot start, later requests can retry without a restart. The optional mono effects ramp remains off.
- **Controls.** The keyboard and mouse fallback remains available in addition to controller support. A change of profile can also change input options.

## Upstream scope

[ZverDVD 0.4.0](https://github.com/Animacustoms/ZverDVD_M1_Max/releases/tag/zverdvd-v0.4.0) and [0.5.0](https://github.com/Animacustoms/ZverDVD_M1_Max/releases/tag/zverdvd-v0.5.0) are upstream references. Their version numbers and benchmark results are independent of SebMac. The first 57 source selections span several versions. Of these, 55 were already in the 0.3.3 history. See [credits and individual revisions](../NOTICE.md) and the [switch reference](macos.md#selected-zverdvd-changes).

| Area | Choice for R7 |
| --- | --- |
| Standard rendering | Keep MetalFX upscaling and the dedicated motion-vector interpolation path. Restore work needed for glass, counters and the phone display. The default list contains 33 lighting skips. Migrate recognized historical sets without rewriting stored preferences. |
| Frame delivery | Retain the separate presentation queue and timing based on when the generated picture was shown. Apply the upstream refresh-aware limit to MVFG. With no refresh override, a reported 60 Hz gives a 40 ms threshold and 120 Hz gives 20 ms. An unavailable or invalid rate falls back to 60 Hz. A picture substituted at a cut can count as a display event without adding new motion. |
| Audio | Adapt the [WinMac buffering work](https://github.com/sahib453/WinMac/commit/110083958627cde57f77b89b0f853c8331e246ee) and ZverDVD decoder optimizations. The queue and decoder tables are independent switches. |
| Worker priorities | With `record_high`, temporarily give idle workers a chance to reach the first storage request. At that request the reader runs at normal priority and the others return to their requested levels. Upstream 0.5 Max selects `record_fixed`. The effect on large reads and driving hitches needs comparable routes. Keep the saved QoS choice. |
| Streaming | Retain shortest-first batching by default. `VICTORY_DSTORAGE_BATCH=oldest` is available for testing. Keep integrity checks. The ARM decompression helper and replacement pager are excluded. The helper adds a separate worker path and the pager needs stronger protection against reuse during outstanding reads. |
| Memory | Retire replaced scaling and interpolation resources after the GPU passes their work. Refreshing residency requests remains optional. The experimental `VICTORY_METAL_PULL_IN_TITLE=1` setting lets some mesh pulls share an open compute encoder. It is off in Standard. |
| Other experiments | The full upstream XMem allocation changes, targeted yield skips and alternate worker counts remain outside Standard. R7 has its own release batching and inline descriptor storage. These cover only part of the same workload. |

## WinMac compatibility

[WinMac v0.1.6](https://github.com/sahib453/WinMac/releases/tag/v0.1.6) and [v0.1.16](https://github.com/sahib453/WinMac/releases/tag/v0.1.16) are distinct releases. The 40 × 23 conservative light grid was already active. This build adapts the grouped depth change [merged after v0.1.18](https://github.com/sahib453/WinMac/pull/652) and recognizes restored scalar values in tiled shadow shaders. It keeps R7’s full GPU barriers. The new path checks existing depth planes, ignores split beginnings and discarded data, and lets ordinary barriers work as before. For troubleshooting, disable `VICTORY_DEPTH_TWIN_GROUPS` and `VICTORY_METAL_NIGHT_CONTACT` separately.

The M1 Max path retains 32-bit locks for 64-bit image updates. A shader can stop competing for a maximum when the upper word already exceeds its candidate and it does not need the old value. Ties still take the lock. The runtime leaves newer Apple GPU atomics, Metal 4 visibility changes and native ARM-only audio changes out of this profile.

## Checks and limits

The [motion fixture](../tools/macos/tests/fg-motion.sh) checks synthetic moving edges, crossing depths, text, and intermediate positions. The [overlay fixture](../tools/macos/tests/overlay-alpha.sh) tests layout and alpha. The [audio tests](../crates/victory-hle/src/modules/audio/steady/queued/contract.rs) check channel order, object reuse, short final packets, reset and host negotiation. The [buffer tests](../crates/victory-hle/src/modules/audio/steady/queued/reserve.rs) check that one device period and a writable packet fit before the queue starts. If they cannot fit, the runtime uses the host audio path. These tests do not measure the sound heard in a busy scene.

The [light sampling test](../tools/macos/tests/lamp-area.sh) checks small highlights and dense light fields. The [contact test](../tools/macos/tests/lamp-contact.sh) checks night, daylight, measured light and incomplete tiles. The [loading test](../tools/macos/tests/fg-menu.sh) distinguishes flat panel changes from scenes with visible depth. In the GPU unit tests, run `grouped_depth_reaches_a_bindless_reader_on_metal` with the Metal bridge and `VICTORY_DEPTH_TWIN_GROUPS` set to 0 and 1 in separate processes. It checks a synthetic 16-bit depth map after two grouped barriers. Additional tests cover array slices, command lists submitted in a different order than they were recorded and a failed copy followed by a retry.

The [mesh pull test](../tools/macos/tests/pull-in-title.sh) checks when a pull can reuse an encoder. It does not measure GPU time.

Use the [validation guide](r7-validation.md) to distinguish startup, uninterrupted walking, vehicle entry, moving drives and traffic stops. Rendered frames measure new game pictures. Displayed pictures can include generated or repeated images. A synthetic kernel time cannot predict a whole-game FPS improvement. Long stalls, occlusion errors and audio dropouts remain possible.
