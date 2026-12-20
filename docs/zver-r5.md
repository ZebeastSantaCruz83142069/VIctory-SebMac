# Zver R5 on the M1 Max

Choose Game → Zver R5 → Play in VIctory Metal Launcher. R4 remains selectable. Both use the existing Zver save directory and separate Metal archives. The runtime build is b2ac00a and the profile is 5542beb. The profile is in `tools/macos/zver-r5.sh`.

## Changes

- The game records complementary sample masks during detail transitions. R4 counts the masks when asked but draws both objects at full coverage. R5 can apply whole-pixel masks on a two-by-two grid for 24 observed pixel programs. The regular pipeline stays in use for ordinary draws and until a complete masked pipeline is available. This avoids a shader cost on every object and preserves ordinary early depth testing. Masked draws discard excluded pixels before updating depth. Screen passes and unsupported masks keep the original behavior.
- `VICTORY_HIZ_GUARD=1` extends the first occlusion depth reduction by a pixel around its old footprint to tolerate camera jitter. Small-object culling uses 0.75 and vehicle detail bias uses +0.15. Global world detail, output resolution, temporal upscaling and frame generation remain at R4 settings.
- Texture level retention rises from 1536 to 4096 MiB and the decompression cache from 256 to 512 MiB. These are limits for the 64 GiB machine. Ambient lighting reuses depth samples and gathers in groups of 8 by 4. Frame generation pacing stays at 0.80.
- For this installation the R5 Metal cache started as a clone of R4's. Added missing compiled entries after the final run, 28 in R5's Metal cache and 26 in the shared content-addressed translation cache. No existing cache entry was replaced.

## Matched local test on 19 December 2026

One run each, in R4 then R5 order. Both used clones of the same test prefix and copies of the same live shader translations and early pipeline list. Each used its own warm Metal archive. The local logs are `052212_recomendado_paired-1-r4` and `052452_recomendado_paired-2-r5`. Both reached the first world marker after 50 s. Movement used W for 24 s starting 108 s after input initialization. This is a short walk at the test save. There was no scripted drive.

| Metric | R4 | R5 |
| --- | ---: | ---: |
| Still mesh draws per frame | 5947 | 5984 |
| Still rendered FPS | 15.37 | 15.38 |
| Still displayed FPS including generated frames | 30.7 | 30.8 |
| Still 1% low FPS | 13.16 | 12.99 |
| Still p99 frame time | 75 ms | 75 ms |
| Moving rendered FPS | 14.23 | 14.22 |
| Moving displayed FPS including generated frames | 28.5 | 28.3 |
| Worst moving frame | 119 ms | 106 ms |
| Outstanding streaming requests, sampled mean | 38.2 | 30.8 |
| Outstanding streaming requests, sampled peak | 134 | 72 |

Moving results use five consecutive five-second reporting windows ending within 25 seconds of movement onset. Streaming counts sum the five counters sampled every two seconds during the input. Display rates come from presentation callbacks. Timing excludes the screenshot run. Frame rate was effectively flat. The smaller backlog is encouraging, but does not measure time to visible geometry. The camera and scene can vary. No significant FPS gain or guarantee against regressions follows from this pair.

R5 prepared 64 masked pipeline variants across 22 pixel programs. All R5 frame summaries reported zero missing or refused draws and zero GPU errors. No mesh scratch overflows were reported. Objects omitted by the game's own streaming or culling can still disappear. A moving frame was inspected in a separate capture run. Fast driving, sustained driving into new areas and a human comparison of pop-in remain unverified.

## Checks

- Passed 62 selected tests on Wine across GPU pipeline creation, shader cache, mask handling and shader lowering. Three tests requiring local shader dumps were ignored. The full workspace test suite was not run.
- Passed the staged asset policy on the R5 changes. The repository-wide policy still reports existing issues outside the change.
- Passed launcher selection in both directions using the AppKit menu action, bundle signature and resource verification, and installed R4 and R5 launch script dry runs. Gameplay tests used the same release binary and profile with isolated test saves.
