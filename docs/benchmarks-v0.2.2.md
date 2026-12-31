# v0.2.2 measurements on M1 Max

**Local candidate, not released.** These measurements cover one 64 GB M1 Max with a 24-core GPU running macOS 26.6.2. Standard renders at 1280 × 720 with MetalFX, a 1920 × 1080 output and UI, and 2× frame generation. The reference is v0.2.0.

Most numbers come from commit `56201a29`. The last change, `3163de56`, has its own section. It leaves pictures without the game's shift the same to the last bit. TO FILL: repeat the full suite and the timings on the final commit.

## Picture tests

The tests draw every scene themselves: a road with dashes and joints, a wall with thin lines, posts, lamps and the player's car. So the correct picture half way between two others is known. Errors are in 8-bit levels from 0 to 255. Lower is better. Speed is given as the distance between two real pictures: at 17 rendered pictures a second, 2.6 m is about 160 km/h.

**These are simple shapes, not the game.** A lower error here does not prove that a player sees a difference. TO FILL: comparison on recorded pictures of the game.

### Random drives

Mean error of the generated picture against the exact one. The first five sets were held back while the changes were made. We looked at them several times afterwards, so they are no longer a fully independent check. The last four were used for tuning all along.

| Drives | Distance per picture | v0.2.0 | v0.2.2 | Change |
| --- | ---: | ---: | ---: | ---: |
| 6 | 2.6 m | 1.336 | 0.829 | −38% |
| 5 | 1.3 m | 1.082 | 0.852 | −21% |
| 5, at 960 × 540 | 2.0 m | 1.765 | 0.817 | −54% |
| 4, road brighter far away | 1.3 m | 1.025 | 0.805 | −21% |
| 3 | 0.7 m | 0.911 | 0.590 | −35% |
| 8, used for tuning | 2.6 m | 1.487 | 0.906 | −39% |
| 8, used for tuning | 1.3 m | 0.864 | 0.700 | −19% |
| 3, used for tuning | 1.3 m | 0.802 | 0.644 | −20% |
| 3, used for tuning | 1.3 m | 0.782 | 0.479 | −39% |

Every set improved. For these sets we kept the mean of each set, not the result of each drive.

### Posts that pass

`fg-passing-post.sh`, wrong pixels per picture. A pixel counts as wrong if one of its colors is off by more than 12 levels and it does not lie on an edge. The last two rows come from a pass whose posts have a color that nothing else has. They count what is left of that color beside a post.

| Pass | v0.2.0 | v0.2.2 |
| --- | ---: | ---: |
| On posts, 1280 × 720, 2.6 m | 12,084 | 2,299 |
| On posts, 1280 × 720, 1.3 m | 7,422 | 1,285 |
| On posts, 960 × 540, 2.6 m | 12,300 | 2,451 |
| On posts, 960 × 540, 1.3 m | 7,513 | 1,315 |
| Left beside posts, 1280 × 720, 2.6 m | 7,171 | 512 |
| Left beside posts, 960 × 540, 2.6 m | 7,242 | 523 |

### The road behind the car

`fg-road-behind.sh`, wrong pixels per picture, counted the same way. The v0.2.2 column was measured on `3163de56`.

| Pass | Place | v0.2.0 | v0.2.2 |
| --- | --- | ---: | ---: |
| 1280 × 720, 2.6 m | Road and paint | 10,827 | 7,940 |
| | Road that neither picture shows | 1,724 | 538 |
| | The car's shadow | 5,281 | 4,726 |
| 1280 × 720, 1.3 m, first two drives | Road and paint | 7,478 | 3,545 |
| | The car's shadow | 1,567 | 1,378 |
| 1280 × 720, 1.3 m, other two drives | Road and paint | 1,252 | 967 |
| | The car's shadow | 1,166 | 387 |
| 960 × 540, 1.3 m, road brighter far away | Road and paint | 21,277 | 15,307 |
| | The car's shadow | 1,573 | 1,378 |

### Night

`fg-night.sh` at 1280 × 720 with the lamp setting of R7, mean error beside the car, behind it and along the edge of the light.

| Scene | v0.2.0 | v0.2.2 |
| --- | ---: | ---: |
| Out of the dark into light | 5.9 / 10.2 / 7.6 | 5.3 / 8.4 / **9.5** |
| The same, softer | 6.7 / 11.0 / 5.9 | 5.8 / 7.6 / **6.4** |
| A round pool of light | 3.7 / 9.5 / 10.1 | 3.0 / 8.3 / **10.3** |
| Out of the light into the dark | 2.1 / 1.5 / 5.9 | 1.8 / 1.1 / 5.9 |
| Half the road in the dark | 4.5 / 8.9 / 6.3 | 3.8 / 7.3 / **6.5** |
| Street lamps | 0.8 / 1.7 / – | 0.6 / 1.7 / – |
| The bars of a crossing | 9.2 / 16.9 / – | 8.5 / 15.4 / – |
| Bands one step apart | 27.6 / 39.7 / – | 15.9 / 26.7 / – |

**The edge of a light got worse**, by up to 2.1 levels (7.7 to 9.8 at 960 × 540). It is shown in bold. Beside and behind the car no scene got worse at either size.

R7 sets `VICTORY_FRAMEGEN_LAMP=2`. If you turn that switch off, three of these scenes are now clearly worse than in v0.2.0. The largest change is a round pool of light at 960 × 540, from 11.6 to 51.2 levels behind the car. Keep the default.

### Two smaller cases

- `fg-wall-edge.sh`, a dark line on a wall that meets a tilted orange post at 960 × 540: v0.2.0 lost red or blue on 8 pixels. None are lost now. The difference was at most 4 levels, too small to notice by itself.
- `fg-rear.sh` with the lamps of R7 at 1152 × 648, road just below the bumper: 356 of 1,918 pixels were wrong in v0.2.0, 240 are now.

### The last change by itself

`3163de56` accounts for the game's shift of up to half a pixel. These numbers compare it with the commit before it, not with v0.2.0. The drives include the shift.

- 35 random drives that were not used before: mean error 0.711 before and 0.689 after. 26 drives got better, 3 stayed the same and 6 got worse, by 0.016 at most.
- `fg-road-behind.sh`, new pass at 960 × 540: 8,689 wrong pixels on the road before and 5,525 after, 3,090 and 2,658 in the car's shadow.

TO FILL: v0.2.0 on the same 35 drives and in the new pass.

## GPU time for one generated picture

Each scene uses eight views over six repetitions. For each of the 48 pairs both versions process the same input, and the first one alternates. The last column is the median change **within pairs**.

| Synthetic scene | v0.2.0 median | v0.2.2 median | v0.2.0 p95 | v0.2.2 p95 | Paired change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Chase | 3.751 ms | 3.996 ms | 3.976 ms | 4.228 ms | +6.71% |
| Bridge | 3.718 ms | 3.985 ms | 3.919 ms | 4.193 ms | +6.76% |
| Shade | 2.997 ms | 3.096 ms | 3.374 ms | 3.538 ms | +3.38% |
| Slow | 2.879 ms | 2.947 ms | 2.927 ms | 2.995 ms | +2.25% |
| Idle | 2.116 ms | 2.246 ms | 2.152 ms | 2.289 ms | +6.17% |

**v0.2.2 is slower here in all five scenes.** On a drive that is 0.24 to 0.27 ms for each generated picture. Two copies of the same shader differed by 0.00% in the control run. TO FILL: the same table on the final commit.

## Driving

An early v0.2.2 preview (`56201a29`) and v0.2.0 drove the same daytime route from the same starting save, on AC power, with warm caches and a 120 Hz display. The series was planned as three pairs and was cut short after five valid drives.

| Build | Valid drives | Displayed FPS, mean (range) | GPU time, mean | Displayed p99 | Gaps of 90 ms or more |
| --- | ---: | ---: | ---: | ---: | ---: |
| v0.2.0 | 3 | 33.90 (33.68–34.12) | 55.10 ms | 37.5 ms | 0 |
| v0.2.2 preview | 2 | 33.78 (33.24–34.32) | 54.83 ms | 37.5 ms | 0 |

**This is no verdict.** Drives of the same build differ by more than the 0.26 ms that the shader tests predict. Traffic differed, and a small battery draw was recorded on AC in every drive. Four more preview drives were not counted: the first start, one that did not finish the route, one that prepared the caches and one that was interrupted by another window. The five valid drives reported no GPU error. TO FILL: drives with the final build, if there are any.

## Repeat the synthetic checks

Use an idle Mac with Metal, Xcode command line tools and Rosetta. Run from the v0.2.2 checkout with the v0.2.0 tag present. Run one command at a time.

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

The first command includes the tests for posts, the road behind the car and the wall edge. Each of these also takes the path of another bridge script, so you can score v0.2.0 with it. The random drives were a separate development test.

[Changes](changes-v0.2.2.md) · [v0.2.0 results](benchmarks-v0.2.0.md) · [Validation procedure](r7-validation.md)
