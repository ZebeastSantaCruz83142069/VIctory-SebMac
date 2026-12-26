# v0.1.4 on M1 Max

[Release notes](changes-v0.1.4.md) · [Installation](sebmac-setup.md) · [Original v1.00 results](BENCHMARKS-M1MAX.md)

We tested the release code on an Apple M1 Max with a 24-core GPU and 64 GB unified memory, running macOS 26.6.2. **The repeatable tests cover startup and parts of rendering and audio.** The manual sessions below document two different builds and the limits of each measurement. We have no matched whole-game frame-rate comparison for this release.

## Startup

In one run with an empty translation cache, the translator processed 25,985 distinct containers in 106.3 seconds. It translated 25,770. The remaining 215 comprised 198 without a supported program type, 13 with an untracked lane-mask join and four reading a lane-mask flag as data. The translator declines these operations when it cannot preserve their meaning. Scanning every file does not establish whether play uses a given program.

The translation time excludes Wine startup, Metal preparation, save loading and play. The launcher ships 4,615 pipeline identifiers. The matching set depends on local inputs and profile. In that same cold run, the pipeline pass prepared 3,201 of 3,201 matches in 224.9 seconds. The complete launcher preparation path took 359.917 seconds. A repeat with the completed caches took 4.151 seconds. Both stopped before gameplay. These checks used the same translator and renderer as the release, before its final version label and startup scheduling changes.

A refusal is a stored decision to skip unsupported code. Reusing that decision avoids work on the next start but cannot render that program. The translator reports those entries separately from successful cache hits. A failed disk write, incomplete pipeline pass or missing matching archive prevents the launcher from remembering that preparation as complete.

## Motion on the synthetic road

The [timing test](../tools/macos/tests/fg-compare.py) feeds both shaders the same moving road, posts, wall and car. The Standard SDR path uses 1280 × 720 motion and depth with 1920 × 1080 color and a separate HUD. Each round warms 14 views, then times eight views. Six rounds give 48 pairs per row. The first shader alternates by view and round. The numbers below use Metal command-buffer GPU timestamps, the median and nearest-rank p95. Lower is better.

| Comparison | Earlier median / p95 | v0.1.4 median / p95 | v0.1.4 maximum |
| --- | ---: | ---: | ---: |
| v1.00, first run | 3.256 / 3.585 ms | 3.346 / 3.680 ms | 3.754 ms |
| Internal test1 | 3.316 / 3.863 ms | 3.463 / 3.872 ms | 3.940 ms |
| v1.0.2 | 3.347 / 3.658 ms | 3.375 / 3.743 ms | 4.106 ms |
| Earlier development build | 3.417 / 3.792 ms | 3.340 / 3.682 ms | 3.701 ms |
| v1.00, repeat | 3.278 / 3.660 ms | 3.339 / 3.682 ms | 3.752 ms |

v1.00, test1 and v1.0.2 contain the same frame-generation shader source. These rows repeat that baseline. The extra checks for edges and motion carry a small cost on this scene. The median difference from that baseline ranged from +0.029 to +0.147 ms. Against the preview, the direction changed with run order. This test excludes the game, MetalFX upscaling, presentation and display waits. Converting these times into FPS would give a misleading result.

In a separate [correctness test](../tools/macos/tests/fg-motion.sh), both source pictures missed the expected midpoint of a moving post by at least 40 red levels at 1,229 samples across five positions. The generated picture came within 16 levels at 1,081 samples. The preview achieved the same score. The test also checks crossing surfaces, camera cuts, missing motion near a moving edge, a static interface and shadows crossing the road. Hair, hands, wires and fast turns can still show trails.

## Night lighting and loading

- At 720p the [lighting test](../tools/macos/tests/lamp-area.sh) used the same 2,301 isolated single-pixel lights and three controls for both samplers. Sparse sampling missed 2,156 lights in 25.26 µs. Area sampling missed none in 163.48 µs. Its extra 0.138 ms per dispatch buys more consistent light estimates. The area sampler also matched all 2,304 reference values in a separate mix of 768 isolated lights, 1,533 dense cells and three controls at four image sizes. Synthetic shader failures exercised the fallback to scalar sampling.
- [Depth tests](../crates/victory-gpu/src/list/metal.rs) exercise writes followed by two barriers, array slices, command lists recorded in reverse order, and a failed copy followed by a retry. An unsuccessful copy can still leave the first read stale. The tests verify the contents of a depth texture. They cannot show which outdoor lights use that path.
- The [contact test](../tools/macos/tests/lamp-contact.sh) measures the indirect light floor. It does not establish visibility from a streetlamp. This profile lacks full ray-traced shadows.
- The [loading tests](../tools/macos/tests/fg-menu.sh) cover 14 combinations of panel changes, scene depth and interface layout. [Overlay tests](../tools/macos/tests/overlay-alpha.sh) check opacity and placement.

## Audio

The [portable queue tests](../crates/victory-hle/tests/pcm.rs) check sample conservation, recovery and deadlines under synthetic load. The [endpoint test](../crates/victory-hle/src/modules/audio/steady/queued/contract.rs) opens a stopped output device. It does not play or record sound. On this Mac, both stereo and eight-channel output opened at 48 kHz with a 4,800-frame buffer and a 480-frame device period. The target queue starts at 64 ms and can grow to 96 ms. Sustained producer overload can exhaust it. Audible distortion, latency and device-specific behavior still need listening tests.

## Manual v0.1.4 playtest

The [release candidate](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/commit/e70cb7de63e9417624d152636fc387f155178692) used Standard, 0.40 sharpening, an 8 GiB mip budget, a 2 GiB decompression cache and QoS. It used manual menu controls, warm caches and the buffered stereo path. On the first attempt, a black screen persisted for more than two minutes. On the next start with the optional mixer timing override off, the thread that orders reads took 41.6 seconds to reach its first request after receiving idle priority. The title then loaded. This sequence does not identify the cause. The release adds a temporary priority floor before that request. Its effect on time to play remains unmeasured.

We used the first 60 complete five-second reports from the first report with a generated picture. The middle column includes all 60 reports, including periods with no interpolation. The right column keeps every report with at least one generated picture, including the first transition. The 17 excluded reports had no generated pictures. That selection can omit gameplay and includes mixed transitions. No route, walking or driving labels are available.

| Counter | All 60 reports | 43 with generation |
| --- | ---: | ---: |
| Rendered intervals | 6,227 in 301.918 s | 3,666 in 216.581 s |
| Rendered FPS | 20.62 | 16.93 |
| Displayed real + generated | 6,213 + 3,134 in 301.898 s | 3,652 + 3,134 in 216.565 s |
| Displayed FPS | 30.96 | 31.33 |
| Rendered median / p95 / p99 | 30–40 / 70–75 / 80–90 ms | 60–65 / 75–80 / 90–100 ms |
| Rendered intervals ≥100 ms / ≥200 ms | 22 / 1 | 22 / 1 |
| Longest rendered interval | 2,264 ms | 2,264 ms |
| Reported display gaps ≥90 ms | 4 | 4 |
| Unshown callbacks | 1 | 1 |

The longest interval fell in the first report with generated pictures. It is included in both columns. Presentation and render summaries cover slightly different intervals. The display counters can include a repeated picture at a cut. They do not measure whether every picture looked correct.

## Earlier development build

The earlier development build ran Standard with 0.40 sharpening, an 8 GiB retained mip budget, a 2 GiB decompression cache and QoS enabled. We used all 61 complete reports starting with the first report containing generated pictures and ending at the last complete report. These are approximately five-second windows. The first eight reports, which include startup and a transition with a 2,145 ms native interval, are outside this sample.

| What the counters measured | Earlier preview |
| --- | ---: |
| Rendered | 4,621 intervals over 307.22 s · **15.04 FPS** |
| Displayed | 4,607 real and 4,519 generated picture callbacks over 307.221 s · **29.7 FPS** |
| Rendered interval, median / p95 / p99 | 65–70 / 90–100 / 125–150 ms |
| Rendered intervals ≥100 ms / ≥200 ms | 172 / 12 |
| Longest rendered interval | 288 ms |
| Reported display gaps ≥90 ms | 33 · about 6.4 per minute |
| Unshown callbacks | 4 |

The native percentiles are histogram bins, with the upper edge excluded. The display counter counts positive presentation timestamps. Unshown callbacks lack a finite positive presentation timestamp. It ignores a late callback for gap timing if its timestamp goes backward. A generated slot can show a repeated image at a cut. The two counters have slightly different boundaries.

Of the 33 long display gaps, 24 came in two adjacent reports. The worst native window fell to 8.76 FPS. A nearby display window reached 16.52 FPS. GPU time rose without a backlog of waiting pipelines. The summaries do not establish the cause. No route markers separate walking, vehicle entry and moving drives. Lighting, motion, mixer scheduling and decoding changed after this run. Use the [matched route guide](r7-validation.md) for whole-game comparisons.

## Repeating the component tests

Use a trusted Git checkout of the release on an idle Apple silicon Mac with the Xcode command-line tools. A shallow checkout can fetch the baseline tag with the first command. No game files are required for these tests.

```sh
git fetch --depth=1 origin tag v1.00
python3 -B tools/macos/tests/fg-compare.py --base v1.00
sh tools/macos/tests/fg-motion.sh
sh tools/macos/tests/fg-menu.sh
sh tools/macos/tests/overlay-alpha.sh
LAMP_TIMING=1 sh tools/macos/tests/lamp-area.sh
sh tools/macos/tests/lamp-contact.sh
```

For an offline check of the timing harness without running Metal, use `python3 -B tools/macos/tests/fg-compare.py --self --check`. The [source checks](../README.md#start-without-a-game) include the portable audio tests.
