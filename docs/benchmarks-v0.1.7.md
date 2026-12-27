# R7 Visual measurement report for v0.1.7

**Review status — hold.** The measurements below describe the v0.1.6 control and earlier development experiments. A repeatable speedup, visual improvement and sustained stability of the packaged v0.1.7 runtime remain unverified.

## First reproducible fault

In the control, a generated frame could finish its GPU work and pass its scheduled display time while the following real frame remained queued for the display callback. The next submission often coincided with the display starting again. This establishes a pacing problem. It cannot identify the cause inside the display system or determine whether a visible split was scanout tearing or an interpolation error.

Two experiments alternated a bounded wait with the old scheduling every 64 frames. One deferred the real-frame submission to a separate queue. The other also changed how the generated frame was handed over. The table uses the gameplay window starting five seconds after world entry. A gap belongs to the side of its ending picture. Nearby blocks share conditions and are correlated.

| Earlier experiment | Seconds | Displayed FPS | Gaps ≥90 ms | Per minute | Worst gap | Unshown generated / real | Motion error RMS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| First, off | 139.3 | 32.41 | 13 | 5.60 | 141.7 ms | 4 / 1 | 5.87 ms |
| First, on | 141.0 | 32.19 | 1 | 0.43 | 95.8 ms | 4 / 1 | 4.12 ms |
| Second, off | 140.8 | 32.27 | 6 | 2.56 | 129.1 ms | 3 / 0 | 4.55 ms |
| Second, on | 139.6 | 32.44 | 1 | 0.43 | 91.6 ms | 6 / 0 | 3.98 ms |

In the first experiment the displayed rate declined by 0.22 FPS. The second had more unshown generated pictures with the change enabled. Neither test establishes higher throughput. The candidate retains the simpler handoff with an adaptive 14–35 ms limit. It still needs a matched comparison. No callback with a zero display time counts as a visible frame.

## Reference drive

The earlier v0.1.6 first drive used a 64 GB M1 Max on macOS 26.6.2, R7 Visual, 1280 × 720 scene, 1920 × 1080 output and UI, MetalFX, MVFG, display sync and 4096 MiB retained textures. The display reported 120 Hz and a 4112 × 2580 drawable. The 100 W adapter was connected but the battery reading averaged −68 W over this section. All 23 thermal samples read 0. No swap was reported. Application caches had normal preparation. The operating system's Metal cache was not isolated.

World entry took 19.15 seconds from menu input. The route reached the highway, toll and town, then the end marker. The 2,375 m driving section lasted 122.32 seconds, including 14.8 seconds below 0.5 m/s. The median speed was 20.0 m/s and the peak was 42.4 m/s. Foreground and input samples recorded no interference. This is one drive.

| v0.1.6 sample | Timed seconds | FPS | p50 | p95 | p99 | Worst | 1% low FPS | Gaps ≥90 / ≥100 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Real-frame handoff | 122.26 | 16.07 | 61.7 | 73.9 | 82.7 | 177.7 | 8.31 | 15 / 13 |
| Displayed, including generated | 122.27 | 32.08 | 29.2 | 37.5 | 37.5 | 179.1 | 13.01 | 14 / 14 |
| Moving, real-frame handoff | 94.09 | 16.23 | 61.0 | 72.1 | 84.2 | 167.6 | 8.47 | 13 / 11 |
| Moving, displayed | 94.18 | 32.38 | 29.2 | 37.5 | 41.6 | 175.0 | 12.78 | 12 / 12 |

All interval columns are in milliseconds. Counts at 200, 500 and 1000 ms were zero in each row. The display had 6.87 gaps per minute at 90 ms or more for the full section and 7.64 while moving. The title's own counters reported **1,864 presents in 115.772 seconds, or 16.10 FPS**, across 23 complete reporting periods. The callback sample alone cannot measure all rendered work.

- Of 3,923 visible timestamps, 1,958 were generated (49.91%). There were eight unshown pictures, eight skipped positions between positives, six equal times, zero missing IDs, zero duplicate IDs and zero reversals. These categories overlap. The display thread's separate skip counter did not increase over its 111.634 seconds of coverage.
- There were 15 local spikes of at least 25 ms and 63 uneven pairs, including 12 touching a tied timestamp. Motion error RMS was 7.22 ms. Real-frame submission to presentation was 118.9 ms at p50 and 138.5 ms at p95. Physical input latency was not measured.
- Across 23 storage periods, the median of five-second read p95s was 5.9 ms, the worst period p95 was 22.0 ms and the slowest read was 204.7 ms. Worker maximum was 198.3 ms. For batches of at least 1 MiB the worst period p95 was 52.4 ms. No failed or dropped reads, audio underruns, late decodes or GPU errors were reported in the measured section.

## Memory of the presets

These are sampled process footprints from distinct short diagnostic runs on the same **64 GB** Mac. Several runs also varied presentation or mesh scheduling. They describe likely memory pressure and do not isolate the cost of a single switch.

| Cache configuration | Texture / file cache MiB | Highest sample | Reported peak |
| --- | ---: | ---: | ---: |
| Standard budgets | 4096 / 512 | 20.92 GiB | 20.97 GiB |
| Early 16 GB settings without compact buffers | 512 / 0 | 16.56 GiB | 16.56 GiB |
| 32 GB budgets | 2048 / 256 | 18.78 GiB | 18.80 GiB |
| 64 GB budgets | 8192 / 2048 | 22.90 GiB | 22.99 GiB |

The active 16 GB profile also uses compact buffers. An interrupted compact-buffer run is excluded. There is no verified fit on 16 GB hardware. The larger cache can keep growing on long drives. M1, M1 Pro, M2, M2 Pro including the 16 GB configuration, M2 Max and M3 through M5 Max have no direct results here. See [profiles](../launcher/app/README.md#presets-for-your-mac).

## Reproduction and release gates

Use [R7 validation](r7-validation.md) and the same copied save, route, camera, audio, power mode and display. Record actual dimensions. Keep first play, restart, warm travel and diagnostics separate. Alternate order across at least three clean, matched warm drives per package. Preserve the raw spans and compare moving samples at 10 m/s or more without joining intervals across excluded stops. Verify normal shutdown, unchanged package hashes and copied-save integrity. Reject interrupted or contaminated runs.

For timing diagnostics enable `VICTORY_FRAMEGEN_TIMES=1` and `VICTORY_DSTORAGE_STATS=1` on both sides, then repeat without them. See [frame-pacing.py](../tools/macos/frame-pacing.py). Sort every positive presentation timestamp and keep ties. Count gaps across missing callbacks. Select handoffs by handoff time and display events by display time. Nearest rank gives the percentiles. The 1% low is 1000 divided by the mean of the slowest 1% of intervals in milliseconds, rounding the number of intervals up. A local spike exceeds its centered 31-interval median by at least 25 ms. Uneven neighbors differ by at least 12 ms with the longer at least twice the shorter. Motion error compares the change in represented scene time with display time, treating generated pictures as midpoints.

The exact packaged comparison, diagnostics-off repeat, visual inspection of moving vehicle edges, controller reconnection, and a continuous one-to-two-hour session remain open. Exposure, thin wires, glass, foliage, the rear window, bumper, plate, dust and newly exposed road need separate checks. Report time spent actively driving, panning and stationary separately. A stationary soak cannot establish driving stability.
