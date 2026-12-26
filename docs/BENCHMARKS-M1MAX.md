# M1 Max benchmarks for VIctory-SebMac v1.00

On the manual run, the system rendered **14.56 FPS** and displayed **28.55 FPS** on average with frame generation. The best five-second display window reached **32.67 FPS** while rendering **16.34 FPS**. Input and simulation still follow the real frames.

## Test setup

- 16-inch MacBook Pro (2021) with an Apple M1 Max, 10 CPU cores, 24 GPU cores and 64 GB of unified memory. macOS 26.6.2.
- R7 Visual, 24 December 2026. Both logs identify the same local runtime by the first 12 characters of its manifest digest, `4e4afd688304`. The public [R7 profile](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v1.00/tools/macos/zver-r7.sh) uses portable paths for local inputs and caches.
- Native Metal, Series S profile, 1280×720 render resolution, MetalFX to 1920×1080, 2× motion-vector frame generation and warm shader caches.

## Five-second windows

| Run | Windows | Rendered FPS, mean | Low | High | Displayed FPS, mean | Low | High |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Manual | 35 | 14.56 | 13.14 | 17.71 | 28.55 | 25.53 | 32.67 |
| Automated drive | 70 | 14.21 | 13.09 | 16.25 | 27.23 | 0.00 | 32.37 |

| Run | Mean frame time | Mean GPU time | Longest rendered frame in the samples | GPU errors |
| --- | ---: | ---: | ---: | ---: |
| Manual | 69.1 ms | 64.8 ms | 209 ms | 0 |
| Automated drive | 70.6 ms | 67.3 ms | 149 ms | 1 |

The manual run's highest rendered average came near a transition. The best six consecutive qualifying windows, about 30 seconds, averaged 14.93 rendered FPS and 29.87 displayed FPS. No qualifying window in either run averaged below 8 rendered FPS.

The automated drive continued after a GPU error. Its displayed peak came after that error. The window lost foreground visibility for about 14 seconds. Three display samples dropped to 4.77, 0.00 and 4.18 FPS. The table includes all three. Excluding just those windows gives 28.32 displayed FPS. The error disqualifies this run from matched performance comparisons.

## How to read the numbers

As in the [M2 Pro methodology](BENCHMARKS-M2PRO.md), keep each `metal frame summary` with `gpu_ms >= 40` to reduce the effect of menus and loading screens. The filter can include transitions. Each summary covers approximately five seconds. Match it to the last `victory_metal: delivery` line since the preceding summary. Use `fps` for rendered frames and `visible_fps` for pictures shown, including generated ones.

Each column reports the arithmetic mean, minimum or maximum of these window averages. Lows are five-second averages, not 1% lows. The 35 and 70 windows cover about three and six minutes of qualifying samples. The routes differed, and neither run establishes endurance or a speedup over a previous build. For matched testing, see the [validation guide](r7-validation.md).
