# v0.2.2 measurements on M1 Max

These measurements cover one 64 GB M1 Max with a 24-core GPU running macOS 26.6.2. Standard renders at 1280 × 720 with MetalFX, a 1920 × 1080 output and UI, and 2× frame generation. The reference is v0.2.0. Some image tests also cover lower resolutions.

The release preserves the rendering code tested at `3cb49c4a`. Earlier development results at `56201a29` predate the subpixel depth lookup in `3163de56`. That change leaves unshifted inputs unchanged. The new 36-drive set and the five GPU timing comparisons use the final rendering code. The two [gameplay sessions](#gameplay-with-the-release-renderer) use the same code. The [earlier daytime comparison](#earlier-daytime-comparison) used a different preview.

## Picture tests

The tests draw a road with dashes and joints, a wall with thin lines, posts, lamps and a car. They can render the exact midpoint between two input frames and measure the error of the generated frame on a 0–255 scale. Lower is better. At 17 rendered frames per second, moving 2.6 m between frames corresponds to about 160 km/h.

These synthetic scenes isolate specific errors. The separate [recorded gameplay check](#recorded-pictures-of-the-game) found no clear visual difference.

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

### Final set of 36 drives

After the depth change we scored 36 new synthetic drives once, including shifts of up to half a pixel. Giving each drive equal weight, mean midpoint error fell from **1.044 to 0.709** (about **32%**). We used the 36 individual scores rounded to three decimals. The rows below group different numbers of drives, so averaging the eight rows would give a different result.

| Drives | Distance per picture | v0.2.0 | v0.2.2 | Change |
| --- | ---: | ---: | ---: | ---: |
| 5 | 2.6 m | 1.017 | 0.745 | −27% |
| 5 | 2.6 m | 1.273 | 0.869 | −32% |
| 5 | 2.0 m | 1.013 | 0.577 | −43% |
| 4 | 1.3 m | 0.782 | 0.698 | −11% |
| 4 | 1.3 m | 0.816 | 0.654 | −20% |
| 3 | 0.7 m | 0.447 | 0.405 | −9% |
| 5, at 960 × 540 | 2.6 m | 1.251 | 0.859 | −31% |
| 5, at 960 × 540 | 2.0 m | 1.416 | 0.730 | −48% |

**34 drives improved and two regressed.** In one, error rose from 0.358 to 0.359. In the other, it rose from 0.703 to 0.835. Violet fragments of passing posts remained on a dark road beside the car. The test counted 8,102 violet pixels in the wrong place, versus 1,448 in v0.2.0 and 994 in `56201a29`. This regression appeared after the depth lookup changed. The same drive with a different post color produced fewer traces than v0.2.0. The cause remains unresolved.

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

In the new pass v0.2.0 has 10,461 wrong pixels on the road and 3,128 in the shadow. It was not scored on these 35 drives, only on the 36 new ones above.

### Recorded pictures of the game

Seven recorded drives at 640 × 360 contain 105 usable groups of three pictures. The middle one is the truth for a picture made from the other two.

| Pictures | Groups | v0.2.0 | v0.2.2 |
| --- | ---: | ---: | ---: |
| Driving | 24 | 10.17 | 10.19 |
| Slow, turning or on foot | 81 | 6.10 | 6.10 |

**The recorded sequences are inconclusive.** On posts (14.32 and 14.44) and at the sky line (15.40 and 15.48) v0.2.2 is slightly worse. There are never more than three pictures in a row, and the remembered road needs about 34 m of driving. The game's shift is not known for these recordings, so the last change has no effect here.

### Memory of the graphics processor

With Metal's shader validation on, the final shader ran at 13 picture sizes and in 7 special cases: HDR, depth stored the other way round, no road plane, a scene cut, a standstill, a changed size and a short range. It never read or wrote outside its memory. Deliberate errors in the same setup were reported.

## GPU time for one generated picture

Each scene uses eight views over six repetitions. For each of the 48 pairs both versions process the same input, and the first one alternates. The last column is the median change **within pairs**.

| Synthetic scene | v0.2.0 median | v0.2.2 median | v0.2.0 p95 | v0.2.2 p95 | Paired change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Chase | 3.781 ms | 4.015 ms | 3.989 ms | 4.276 ms | +6.92% |
| Bridge | 3.718 ms | 4.011 ms | 3.939 ms | 4.222 ms | +6.98% |
| Shade | 3.027 ms | 3.121 ms | 3.403 ms | 3.569 ms | +3.51% |
| Slow | 2.965 ms | 3.020 ms | 3.131 ms | 3.191 ms | +2.27% |
| Idle | 2.187 ms | 2.317 ms | 2.352 ms | 2.478 ms | +5.97% |

**v0.2.2 is slower here in all five scenes.** The chase and bridge medians rose by 0.23 and 0.29 ms per generated frame, respectively. Two copies of the same shader differed by 0.01% in the control run. The table was measured on `3cb49c4a`.

## Gameplay with the release renderer

Two local v0.2.2 Preview1 sessions used the same Metal bridge source as this release (`3cb49c4a`) with motion-vector frame generation, road history and the default lamp setting. The launcher and release packaging changed afterward. The sessions were ordinary play with no paired v0.2.0 run.

| Session | Windows | Sampled delivery time | Median rendered FPS | Median displayed FPS | Gaps ≥90 ms | Longest gap | Unshown frames |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| A | 86 | 432.64 s | 18.32 | 36.57 | 2 | 550.00 ms | 65 |
| B | 22 | 110.47 s | 17.68 | 35.26 | 2 | 529.17 ms | 31 |

The calculation follows [the launcher’s session reader](../launcher/app/Sources/Sessions.swift). Each sample covers roughly five seconds. The reader keeps summaries with positive rendered FPS and GPU time of at least 20 ms to filter out most menus and loading screens. It pairs each summary with the most recent delivery report since the previous summary. The two reports use independent clocks, so the sampled time is approximate. Displayed FPS includes generated frames. Each FPS column is the median of the reported rates in that session, rounded to two decimals.

Both longest gaps fell in the first counted window. The other two gaps measured 91.67 ms and 95.83 ms. These observations include the transition into play and cannot determine the cause of an individual hitch. Neither session reported a GPU error. The routes and conditions were uncontrolled. These measurements cannot establish a frame-rate or pacing change against v0.2.0.

## Earlier daytime comparison

An earlier local preview (`56201a29`, before the subpixel depth change) and v0.2.0 followed the same daytime route from the same starting save on AC power with warm caches and a 120 Hz display. Three pairs were planned. The comparison ended after five qualifying drives.

| Build | Valid drives | Displayed FPS, mean (range) | GPU time, mean | Displayed p99 | Gaps ≥90 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| v0.2.0 | 3 | 33.90 (33.68–34.12) | 55.10 ms | 37.5 ms | 0 |
| Earlier preview | 2 | 33.78 (33.24–34.32) | 54.83 ms | 37.5 ms | 0 |

Traffic differed and the battery discharged slightly on AC during every drive. Four preview runs were excluded for first startup, an incomplete route, cache preparation and interruption by another window. The five qualifying drives reported no GPU errors. The within-build spread and incomplete series prevent a reliable comparison. These means cover a different build and route from the two session medians above.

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

The first command includes the tests for posts, the road behind the car and the wall edge. Each of these also takes the path of another bridge script, so you can score v0.2.0 with it. The randomized drives used a separate development harness. The public commands reproduce the individual fixtures and GPU timing procedure only.

[Changes](changes-v0.2.2.md) · [v0.2.0 results](benchmarks-v0.2.0.md) · [Validation procedure](r7-validation.md)
