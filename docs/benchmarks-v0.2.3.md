# v0.2.3 measurements on M1 Max

**Local candidate, not released.** These measurements cover one 64 GB M1 Max with a 24-core GPU running macOS 26.6.2. Standard renders at 1280 × 720 with MetalFX, a 1920 × 1080 output and UI, and 2× frame generation. The reference is the local candidate v0.2.2 (`2ab73f06`). v0.2.0, the current release, is given where it was measured in the same run.

All numbers come from commit `84d37d0c` unless a section says otherwise. 49 of the 50 steps of the test suite passed on it. The other one, `fg-trailing.sh`, failed and passed after its scene was changed, see [the road](#the-road-behind-the-car). A test for [the trees](#distant-trees) was changed too.

**The scenes are drawn by the tests. Nothing here was measured in the game.** A lower error does not prove that a player sees a difference.

## GPU time for one generated picture

Each scene uses eight views over six repetitions. For each of the 48 pairs both versions process the same input, and the first one alternates. The last column is the median change **within pairs**.

| Synthetic scene | v0.2.2 median | v0.2.3 median | Paired change |
| --- | ---: | ---: | ---: |
| Chase | 4.123 ms | 3.766 ms | −6.62% |
| Bridge | 4.032 ms | 3.752 ms | −6.21% |
| Shade | 3.137 ms | 2.865 ms | −8.82% |
| Slow | 2.979 ms | 2.643 ms | −11.13% |
| Idle | 2.318 ms | 1.700 ms | −26.56% |

Against v0.2.0:

| Synthetic scene | v0.2.0 median | v0.2.3 median | Paired change (middle half) |
| --- | ---: | ---: | ---: |
| Chase | 3.780 ms | 3.781 ms | 0.00% (−0.62 to +0.66%) |
| Bridge | 3.743 ms | 3.780 ms | +0.12% (−0.59 to +0.52%) |
| Shade | 3.022 ms | 2.864 ms | −6.42% (−7.15 to −4.48%) |
| Slow | 2.900 ms | 2.620 ms | −9.46% (−10.12 to −8.85%) |
| Idle | 2.146 ms | 1.699 ms | −20.76% (−21.07 to −20.63%) |

v0.2.2 was slower than v0.2.0 in all five scenes. **On a drive (chase and bridge) v0.2.3 is level with v0.2.0**: the difference is as small as the spread between repetitions. Two copies of the same shader differed by −0.01% in the control run.

The changes for speed were compared byte by byte with the shader before them: 53 drawn drives, 795 pairs of pictures, by day and at night, at several sizes, with traffic, a cut, stops and HDR. No byte of a picture or of the remembered road differed.

## Random drives

Mean error of the generated picture against the exact one, in 8-bit levels from 0 to 255. Lower is better. Speed is given as the distance between two real pictures: at 17 rendered pictures a second, 2.6 m is about 160 km/h. The scenes include the game's shift of up to half a pixel.

These eight sets were set aside at the beginning and scored once, on the final shader.

| Drives | Distance per picture | v0.2.0 | v0.2.2 | v0.2.3 | Better / worse than v0.2.2 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 5 | 2.6 m | 1.606 | 0.765 | 0.760 | 4 / 1 |
| 5 | 2.6 m | 1.167 | 0.773 | 0.769 | 4 / 0 |
| 5, at 960 × 540 | 2.6 m | 1.492 | 0.908 | 0.878 | 5 / 0 |
| 5, at 960 × 540 | 2.0 m | 1.379 | 0.687 | 0.684 | 4 / 1 |
| 5 | 2.0 m | 1.167 | 0.800 | 0.782 | 5 / 0 |
| 4 | 1.3 m | 1.265 | 0.962 | 0.954 | 2 / 0 |
| 4 | 1.3 m | 1.281 | 0.547 | 0.527 | 3 / 0 |
| 3 | 0.7 m | 0.538 | 0.518 | 0.506 | 3 / 0 |

Together: 30 of 36 drives better than v0.2.2, 2 worse, the worst by 0.006. Compared with v0.2.0: 36 better, 0 worse.

The known fault of v0.2.2, the drive with pieces of violet posts on a dark road: its error was 0.703 in v0.2.0 and 0.835 in v0.2.2. It is 0.459 now, and the wrong pixels on the road fell from 16,719 to 2,475. This was measured before the last road change was added.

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

Drawn trees against the true picture, five scenes that were used neither to tune nor to choose, leaves that move 0.25 to 2 pixels a picture. Measured on the upscaler's mask and MetalFX alone.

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

## Memory of the graphics processor

With Metal's shader validation on, the final shader ran at 13 picture sizes and in 7 special cases. It never read or wrote outside its memory. Deliberate errors in the same setup were reported.

## Not measured yet

Frames per second, uneven frame times, loading time, brake lights and night driving in the game.

## Repeat the synthetic checks

Use an idle Mac with Metal, Xcode command line tools and Rosetta. Run from the v0.2.3 checkout with the v0.2.0 tag present. Run one command at a time.

```sh
sh tools/macos/tests/visual-stability.sh
sh tools/macos/tests/fg-motion.sh
sh tools/macos/tests/fg-night.sh
sh tools/macos/tests/fg-rear.sh --r7-lamps --scale 5/3
python3 -B tools/macos/tests/fg-compare.py --self
for scene in chase bridge shade slow idle
do
    python3 -B tools/macos/tests/fg-compare.py --base v0.2.0 --scene "$scene"
done
```

The first command includes the tests for posts, the road behind the car and distant leaves. The random drives were a separate development test.

[Changes](changes-v0.2.3.md) · [v0.2.2 results](benchmarks-v0.2.2.md) · [v0.2.0 results](benchmarks-v0.2.0.md) · [Validation procedure](r7-validation.md)
