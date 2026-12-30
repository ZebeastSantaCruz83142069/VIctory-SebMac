# v0.2.0 measurements on M1 Max

These measurements cover one 64 GB M1 Max with a 24-core GPU running macOS 26.6.2. Standard renders at 1280 × 720 with MetalFX, a 1920 × 1080 output and UI, and 2× frame generation. The reference is v0.1.9. The specialized path applies to eligible SDR frames at these dimensions.

## GPU time for one generated frame

Each synthetic scene uses eight views over six repetitions. For each of the 48 pairs, both versions process the same input. The first version alternates. The test times the GPU work without presentation or output readback. The final column gives the median percentage change **within pairs**. It can differ from the ratio of the two medians.

| Synthetic scene | v0.1.9 median | v0.2.0 median | v0.1.9 p95 | v0.2.0 p95 | Paired change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Chase | 4.016 ms | 3.853 ms | 4.558 ms | 4.107 ms | −5.73% |
| Bridge | 3.987 ms | 3.784 ms | 4.286 ms | 4.095 ms | −5.37% |
| Shade | 3.201 ms | 3.076 ms | 3.891 ms | 3.691 ms | −4.82% |
| Slow | 3.042 ms | 2.915 ms | 3.333 ms | 3.186 ms | −4.20% |
| Idle | 2.257 ms | 2.160 ms | 2.592 ms | 2.448 ms | −4.44% |

The median change favored v0.2.0 in both execution orders in all five scenes. A separate run using the public comparison script measured reductions of 5.36% in chase, 6.17% on the bridge, 4.30% in shade, 4.02% at low speed and 3.66% at idle. Two independent copies of the current code gave a median change of 0.00% in the control run. This covers one GPU pass. Simulation, drawing the original frame, streaming and waiting for presentation also contribute to the frame time a player sees.

## Image checks

- We compared the specialized path against the full v0.2.0 path for each scene in RGBA and BGRA, including cuts and resets. All 220 outputs matched byte for byte across 456,192,000 pixels. Motion and history data also matched. This tests the optimization against its fallback. Both can still show the same visual defect.
- A separate moving-edge test compared v0.2.0 with its first preview. At 1280 × 720, total absolute error on the 3,958 changed samples fell from 330,550 to 2,363. At 960 × 540 it fell from 288,156 to 2,663 on 3,614 changed samples. One focused 960 × 540 sloped-wall case got slightly worse, from 424 to 441 over 23 changed samples. These totals describe synthetic edges only.
- The final gameplay code was playtested by day and at night. The tester reported good results for motion, windows, mirrors, shadows and lighting. This was a visual check on one Mac. Rare streaks, lamp flicker, texture pop-in and frame drops remain possible.

## Driving

Both builds ran on AC power using the same starting save, route and 120 Hz display. Each build prepared its own shaders from empty application caches. The warm tests started from independent copies of that build’s first drive cache. macOS caches were shared. All four runs completed the 38 scripted steps. The road timing covers travel between landmarks. Displayed FPS includes generated frames.

| Version and cache | Road time | Rendered FPS | Displayed FPS | Rendered p99 | Displayed p99 | Longest display interval on road |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| v0.1.9 first drive | 105.8 s | 16.39 | 32.75 | 76.6 ms | 37.5 ms | 50.0 ms |
| v0.2.0 first drive | 86.2 s | 17.02 | 33.99 | 75.3 ms | 37.5 ms | 54.2 ms |
| v0.1.9 warm | 93.3 s | 16.63 | 33.27 | 75.4 ms | 37.5 ms | 50.0 ms |
| v0.2.0 warm | 118.0 s | 16.68 | 33.36 | 73.9 ms | 37.5 ms | 54.2 ms |

**These are individual observations.** Traffic, stopping time and the point of entry into the measured road differed. One warm v0.2.0 drive spent 15.2 s stopped and had two rendered intervals of at least 100 ms. Its longest rendered interval was 117.7 ms. A small battery draw was recorded on AC in three runs. These differences prevent a matched FPS claim.

No GPU errors, missing display callbacks or failed road draws were reported in these samples. Five pictures on the first v0.2.0 road segment were marked unshown. The warm v0.2.0 drive had none. Across the full warm v0.2.0 session after world entry, one display interval reached 104.1 ms outside the measured road. A smooth road interval cannot rule out stutters elsewhere.

The first drive and one warm drive per version are listed here. A reverse-order attempt ended before launch and provided no driving measurement.

The [driving procedure](r7-validation.md#matched-driving) explains how to separate these measurements from a matched comparison.

## Repeat the synthetic checks

Use an idle Mac with Metal, Xcode command line tools and Rosetta. Run from the v0.2.0 checkout with the v0.1.9 tag present. Run one command at a time.

```sh
sh tools/macos/tests/visual-stability.sh
sh tools/macos/tests/fg-motion.sh
sh tools/macos/tests/fg-grid.sh
python3 -B tools/macos/tests/fg-compare.py --self
for scene in chase bridge shade slow idle
do
    python3 -B tools/macos/tests/fg-compare.py --base v0.1.9 --scene "$scene"
done
```

The timing command measures the five scenes above. The visual and motion suites provide smaller regression checks. The full ten-way equality comparison and the preview wall sweep were separate development tests.

[Release notes](changes-v0.2.0.md) · [v0.1.9 results](benchmarks-v0.1.9.md) · [Source comparison](florida-v1.5.0-review.md)
