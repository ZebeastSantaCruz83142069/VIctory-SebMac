# R7 Visual measurement report for v0.1.9

**Review status.** Synthetic tests show fewer wrong pixels around moving cars and on the windshield than v0.1.8. The cost of frame generation is about the same. Play sessions show no FPS gain. A matched drive against v0.1.8 has not been completed.

[Release notes](changes-v0.1.9.md) · [Installation](sebmac-setup.md) · [Validation checklist](r7-validation.md) · [v0.1.7 report](benchmarks-v0.1.7.md)

All results come from one 64 GB M1 Max with 24 GPU cores. The synthetic tests ran on AC power. The v0.1.9 renderer is the one in Preview5, revision `911a0240`. The release adds version labels, launcher text, tests and documentation.

## Motion tests against v0.1.8

Each test draws two source pictures and knows the correct result between them. Both versions received the same inputs. The scenes are synthetic and target known faults, so the figures do not predict how often a fault appears in the game.

| Test | v0.1.8 | v0.1.9 |
| --- | ---: | ---: |
| Road strip under the rear tires, cells with the wrong history | 192 of 192 | 0 of 192 |
| Sloping motion over 48 frames, wrong pixels | 192 of 7,920 | 0 of 7,920 |
| Moving corner, worst layout, correct samples | 0 of 64 | 64 of 64 |
| Moving corner, three crowded layouts, correct samples in each | 192 of 208 | 208 of 208 |
| Fast road just under the bumper, mean error in 8-bit levels | 5.281 | 4.861 |
| Same region, ghost rate over 2,501 eligible comparisons | 58.1% | 44.3% |
| Road uncovered by the moving car, mean error | 3.527 | 3.496 |
| Same region, ghost rate over 35,050 eligible comparisons | 22.6% | 21.5% |
| Trail beside a car moving sideways, mean error | 6.695 | 6.697 |

The ghost rate counts a generated pixel that sits closer to a wrong source picture than half that picture's own error. It covers only pixels where a source picture is already far from the correct result. **At 44.3%, the fast strip under the bumper can still show trails.** Of 28 measured regions around the car, 23 were identical in both versions.

### Windshield

These cases place thin streaks and dark trim on the glass while the scenery moves behind them.

| Case | Measure | v0.1.8 | v0.1.9 |
| --- | --- | ---: | ---: |
| 6 | Thin detail, mean error | 12.27 | 0.42 |
| 6 | Thin detail, plainly wrong | 33.3% | 0.0% |
| 7 | Thin detail, mean error | 27.02 | 3.83 |
| 7 | Thin detail, plainly wrong | 33.3% | 25.0% |
| 7 | Surrounding halo, plainly wrong | 14.1% | 0.0% |
| 9 | Thin detail, mean error | 22.79 | 0.00 |
| 9 | Thin detail, plainly wrong | 25.0% | 0.0% |
| 9 | Surrounding halo, plainly wrong | 14.1% | 0.0% |

Across the 22 general first-person scenes the picture was practically the same. Mean error was 0.575 levels in both. Six measured regions improved, one got worse and 146 matched.

## Cost of a generated frame

A synthetic Standard frame, 1280 × 720 to 1920 × 1080, was timed in 48 pairs per run. The order alternated between versions.

| Run | Change in GPU time against v0.1.8 |
| --- | ---: |
| v0.1.9 against itself | +0.11% |
| First repeat | −0.65% |
| Second repeat | −0.83% |
| Third repeat | −0.97% |

Median time was about 4 ms in both versions. Treat this as unchanged. The test omits the game's own drawing, streaming and display work.

## Play sessions

The table pools ordinary play with Standard frame generation on 28 and 29 December 2026. It keeps five-second reporting periods in which frame generation ran on at least 90% of real frames and at most 5% of pictures went unshown. That removes most loading and time in the background. Displayed figures include generated frames.

| Measure | v0.1.8 gameplay code | v0.1.9 Preview5 |
| --- | ---: | ---: |
| Sessions | 8 | 5 |
| Play counted | 4,479 s | 2,747 s |
| Real frames per second | 16.76 | 16.28 |
| Displayed frames per second | 33.30 | 32.37 |
| Displayed FPS by period, 5th percentile / median / 95th percentile | 29.3 / 32.7 / 39.8 | 27.4 / 32.2 / 37.2 |
| Gaps ≥90 ms | 26 | 12 |
| Unshown pictures | 938 of 150,089 | 478 of 89,407 |
| Refused draws / GPU errors | 0 / 0 | 0 / 0 |
| Skipped draws | 7 | 15 |

**These sessions are not a matched comparison.** Routes, traffic, time of day and some settings differed. Parts of two v0.1.9 sessions were screen-recorded, which can slow the game. Two checks show how much that matters.

| Subset | v0.1.8 real / displayed | v0.1.9 real / displayed |
| --- | ---: | ---: |
| All counted play | 16.76 / 33.30 | 16.28 / 32.37 |
| Without the recorded periods | 16.76 / 33.30 | 16.45 / 32.73 |
| Same detail settings, without the recorded periods | 16.85 / 33.48 | 16.34 / 32.56 |

- **v0.1.9 was 2–3% slower in this sample.** The difference is smaller than the spread between sessions, which ran from 32.3 to 34.6 displayed FPS on v0.1.8 and from 30.7 to 33.4 on v0.1.9. It does not establish a regression or rule one out.
- **The lower gap count does not show smoother play.** The first v0.1.8 session accounts for 21 of its 26 gaps. In later sessions v0.1.8 had 5 gaps in 3,979 seconds, and v0.1.9 had 12 in 2,551 seconds.

One automated drive with Preview5 was interrupted by other input and stopped early. Its timing is excluded. The next useful measurement is a repeated drive on the same route, save and settings in both orders, following the [validation guide](r7-validation.md#matched-driving).

## Repeat the synthetic tests

Run these on an idle Mac with Metal from a clone that includes the v0.1.8 tag. They use drawn inputs and need no game data.

```sh
git show v0.1.8:tools/macos/metal-bridge.sh > /tmp/bridge-v0.1.8.sh
python3 -B tools/macos/tests/fg-compare.py --self
python3 -B tools/macos/tests/fg-compare.py --base v0.1.8
sh tools/macos/tests/fg-rear.sh --scale 1.5 --r7-lamps
sh tools/macos/tests/fg-rear.sh --bridge /tmp/bridge-v0.1.8.sh --scale 1.5 --r7-lamps
sh tools/macos/tests/fg-seat.sh
for glass in 6 7 9; do
    FG_SEAT_GLASS=$glass sh tools/macos/tests/fg-seat.sh --drive 3 --view seat
done
sh tools/macos/tests/fg-corner.sh
sh tools/macos/tests/fg-trailing.sh
sh tools/macos/tests/fg-motion.sh
```

The corner and trailing tests accept another bridge file as their first argument. The v0.1.8 bridge fails several of these checks, which is the comparison above. The wire, layered lighting and overlapping copy tests use functions that v0.1.8 does not have. They pass on v0.1.9 and offer no earlier figure.
