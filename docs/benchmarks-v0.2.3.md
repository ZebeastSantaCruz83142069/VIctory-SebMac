# v0.2.3 measurements on M1 Max

Tests used one M1 Max with 64 GB of memory and a 24-core GPU running macOS 26.6.2. Standard renders at 1280 × 720 with MetalFX, 1920 × 1080 output and UI, and 2× frame generation.

[Gameplay](#gameplay-on-m1-max) reports five ordinary sessions. The comparisons below use synthetic scenes where the correct image is known. A lower pixel error may be hard to see in play. The synthetic comparisons used the same Metal bridge as the public releases. The v0.2.2 baseline was `2ab73f06` and the v0.2.3 measurements used `84d37d0c` unless otherwise indicated.

The initial suite passed 49 of 50 steps. The [trailing paint test](#the-road-behind-the-car) failed, then passed after the scene geometry was corrected. The [tree test](#distant-trees) also changed its expectation. Both changes are described below.

## GPU time for one generated picture

Each scene uses eight views over six repetitions. For each of the 48 pairs both versions process the same input, and the first one alternates. The last column is the median change **within pairs**.

| Synthetic scene | v0.2.2 median | v0.2.3 median | Paired change |
| --- | ---: | ---: | ---: |
| Chase | 4.1226 ms | 3.7656 ms | −6.62% |
| Bridge | 4.0324 ms | 3.7518 ms | −6.21% |
| Shade | 3.1368 ms | 2.8646 ms | −8.82% |
| Slow | 2.9791 ms | 2.6434 ms | −11.13% |
| Idle | 2.3181 ms | 1.7005 ms | −26.56% |

For comparison, a separate run used v0.2.0 as the baseline.

| Synthetic scene | v0.2.0 median | v0.2.3 median | Paired change (middle half) |
| --- | ---: | ---: | ---: |
| Chase | 3.7795 ms | 3.7814 ms | 0.00% (−0.62 to +0.66%) |
| Bridge | 3.7427 ms | 3.7805 ms | +0.12% (−0.59 to +0.52%) |
| Shade | 3.0216 ms | 2.8639 ms | −6.42% (−7.15 to −4.48%) |
| Slow | 2.9001 ms | 2.6199 ms | −9.46% (−10.12 to −8.85%) |
| Idle | 2.1457 ms | 1.6988 ms | −20.76% (−21.07 to −20.63%) |

The v0.2.2 frame-generation pass took longer than v0.2.0 in all five scenes. In the chase and bridge tests, v0.2.3 returned to within 0.12% of v0.2.0. That difference was smaller than the variation between runs. Two copies of the same shader differed by −0.01% in the control run.

The performance changes were also tested separately from the image-quality changes. Across 53 synthetic drives and 795 pairs of images, the optimized shader produced byte-identical frames and road history. Tests covered day and night, multiple resolutions, traffic, camera cuts, stops and HDR.

## Random drives

Each row reports mean image error against a known reference on a 0–255 scale. Lower is better. At 17 rendered frames per second, traveling 2.6 m between frames corresponds to about 160 km/h. The scenes include the game's shift of up to half a pixel.

These eight sets were held out during development and scored once on the final shader.

| Drives | Distance per picture | v0.2.0 | v0.2.2 | v0.2.3 | Better / worse than v0.2.2 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 5 | 2.6 m | 1.606 | 0.765 | 0.760 | 4 / 1 |
| 5 | 2.6 m | 1.167 | 0.773 | 0.769 | 4 / 0 |
| 5, at 960 × 540 | 2.6 m | 1.492 | 0.908 | 0.878 | 5 / 0 |
| 5, at 960 × 540 | 2.0 m | 1.379 | 0.687 | 0.684 | 4 / 1 |
| 5 | 2.0 m | 1.167 | 0.800 | 0.782 | 5 / 0 |
| 4 | 1.3 m | 1.266 | 0.962 | 0.954 | 2 / 0 |
| 4 | 1.3 m | 1.281 | 0.547 | 0.527 | 3 / 0 |
| 3 | 0.7 m | 0.538 | 0.518 | 0.506 | 3 / 0 |

Against v0.2.2, 30 of 36 drives improved, 4 tied and 2 got worse. The largest increase in error was 0.006. All 36 improved over v0.2.0.

An intermediate build reduced violet fragments on the dark road. Mean error in that scene measured 0.703 in v0.2.0, 0.835 in v0.2.2 and 0.459 in the intermediate build. Incorrect road pixels fell from 16,719 to 2,475. This measurement predates the final road change.

## The road behind the car

`fg-road-behind.sh`, wrong pixels per picture. A pixel counts as wrong if one of its colors is off by more than 12 levels and it does not lie on an edge.

| Pass | Place | v0.2.2 | v0.2.3 |
| --- | --- | ---: | ---: |
| 1280 × 720, 2.6 m | Road and paint | 7,940 | 7,134 |
| | Road that neither picture shows | 538 | 537 |
| | The car's shadow | 4,726 | 4,693 |
| 1280 × 720, 1.3 m, first two drives | Road and paint | 3,545 | 3,540 |
| | The car's shadow | 1,378 | 1,377 |
| 1280 × 720, 1.3 m, other two drives | Road and paint | 967 | 967 |
| | The car's shadow | 387 | 384 |
| 960 × 540, 1.3 m, road brighter far away | Road and paint | 15,307 | 15,250 |
| | The car's shadow | 1,378 | 1,401 |
| 960 × 540, 2.0 m, with the game's shift | Road and paint | 5,525 | 5,109 |
| | The car's shadow | 2,658 | 2,659 |
| 1280 × 720, 2.6 m, wide posts, with the game's shift | Road and paint | 14,734 | 7,557 |

The last pass is new. Its posts are as wide as a person. On a road that is brighter far away, painted lines alone got 3 to 13% more wrong pixels in three of four other pairs of drives.

`fg-trailing.sh` asks what the remembered road may take over. In four of its cases a piece of paint had the same depth from top to bottom, as a wall has. The renderer leaves such things out on purpose now, so these cases failed. The paint now lies on the road, and a new case checks that an upright piece is not remembered. v0.2.2 fails that new case.

## Posts that pass, and night

`fg-passing-post.sh` gives the same numbers as v0.2.2: 2,299, 1,285, 2,451 and 1,315 wrong pixels on posts in its four passes, 512 and 523 left beside them in the other two.

`fg-night.sh` with the lamp setting of R7: of 60 numbers 18 are lower than in v0.2.2 and 2 higher, by 0.1 levels at most. The edge of a light is still less exact than in v0.2.0 (9.5 / 9.8 against 7.6 / 7.7 levels at the two sizes).

## Distant trees

Five additional synthetic scenes measured the upscaler mask and MetalFX in isolation. Leaves moved 0.25 to 2 pixels per frame. These scenes were held out during tuning and selection.

| Trees | Error, v0.2.2 | Error, v0.2.3 | Detail kept, v0.2.2 | Detail kept, v0.2.3 |
| --- | ---: | ---: | ---: | ---: |
| Far, slow | 11.87 | 10.08 | 41% | 47% |
| Middle distance, slow | 8.33 | 7.45 | 45% | 50% |
| 26 m away, slow | 6.99 | 6.98 | 47% | 48% |
| Turn, then drive on | 11.56 | 9.60 | 39% | 47% |
| Bend | 9.40 | 8.48 | 50% | 52% |

- The error fell in all 15 groups of scene and speed. The flicker of the leaves changed by −0.46 to +0.03 levels.
- **At rest, and after a turn that ends in a stop, nothing changed.** Trees before a plain sky or wall changed next to nothing.
- **One kind of drawing got worse:** soft leaf edges that carry the depth and motion of the sky (8.55 to 9.44 in a slow pan, at most 21% worse). We do not know whether the game draws such edges.
- This step takes 0.072 instead of 0.081 ms on eight recorded pictures of the game. A picture of nothing but leaves costs more: 0.144 instead of 0.081 ms in slow motion.
- `upscale-cutouts.sh` wanted its scene with parallax to stay exactly as it was. That scene improved (14.38 to 13.37), so the test now wants it to improve. Its 17 other scenes are unchanged.

**Small lamps did not improve.** Every form that brought their flicker down took 1.8 to 3.7 times the GPU time of this step. None is included.

## GPU memory validation

With Metal's shader validation on, the final shader ran at 13 picture sizes and in 7 special cases. It never read or wrote outside its memory. Deliberate errors in the same setup were reported.

## Gameplay on M1 Max

Five ordinary Preview1 sessions used the same rendering code as v0.2.3, with motion-based frame generation, road history and the default lamp setting. Each FPS column gives the median of the launcher’s roughly five-second gameplay samples for that session. The launcher counts samples with positive FPS and at least 20 ms of GPU time. **Displayed FPS includes generated frames.** A gap measures the interval between displayed frames.

| Session | Samples | Rendered FPS | Displayed FPS | Gaps ≥90 ms | Longest gap |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 156 | 16.99 | 33.48 | 4 | 1420.83 ms |
| 2 | 151 | 17.06 | 33.76 | 2 | 466.67 ms |
| 3 | 64 | 16.20 | 32.20 | 1 | 95.83 ms |
| 4 | 11 | 16.04 | 31.79 | 1 | 108.33 ms |
| 5 | 102 | 17.04 | 33.84 | 2 | 570.83 ms |

The 484 samples cover about 40.6 minutes. They include 10 gaps of 90 ms or more, with a longest gap of 1.42 seconds. The runtime reported zero GPU errors across these sessions. These counts do not identify the cause of any pause.

The routes, traffic, cache state and time of day were uncontrolled. There was no matched v0.2.2 run, so these sessions cannot establish an FPS or frame-pacing gain. Loading times, brake lights and night driving still need a controlled comparison.

## Repeat the synthetic checks

Use an idle Mac with Metal, Xcode command line tools and Rosetta. Run from the v0.2.3 checkout with the v0.2.2 tag present. Run one command at a time.

```sh
sh tools/macos/tests/visual-stability.sh
sh tools/macos/tests/fg-motion.sh
sh tools/macos/tests/fg-night.sh
sh tools/macos/tests/fg-rear.sh --r7-lamps --scale 5/3
python3 -B tools/macos/tests/fg-compare.py --self
for scene in chase bridge shade slow idle
do
    python3 -B tools/macos/tests/fg-compare.py --base v0.2.2 --scene "$scene"
done
```

The first command includes the tests for posts, the road behind the car and distant leaves. The random drives were a separate development test.

[Changes](changes-v0.2.3.md) · [v0.2.2 results](benchmarks-v0.2.2.md) · [v0.2.0 results](benchmarks-v0.2.0.md) · [Validation procedure](r7-validation.md)
