# VIctory-SebMac V1.05

**R7 Visual and VIctory Launcher 1.1.8 (build 12)** · Released by [ZebeastSantaCruz83142069](https://github.com/ZebeastSantaCruz83142069)

[Benchmarks](../README.md#benchmarks) · [Build R7](sebmac-setup.md) · [Upgrade or roll back](../launcher/app/README.md#upgrade-an-existing-installation)

## Benchmark method

One playtest ran on an M1 Max with a 24-core GPU and 64 GB of unified memory. It used 1280 × 720 internal resolution, MetalFX, frame generation and a 4 GiB texture cache. The first V1.05 runtime was built from local revision `53a59f17` and launched with 1.1.7. The release includes later shader preparation changes and launcher 1.1.8. Those changes have separate recovery and launcher tests. A repeat drive on this exact pairing is pending.

The runtime reports native frame intervals and delivered frames about every five seconds. Native FPS divides the interval count by the time between corresponding frame reports. Displayed FPS divides the sum of rendered and generated frames shown by the reported delivery time. The two clocks can differ by milliseconds. Each row uses total counts and elapsed time.

| Sample | Reports | Time | Native FPS | Displayed FPS | Rendered shown | Generated shown | Gaps ≥90 ms |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Full reporting span, including pauses and transitions | 62 | 311.72 s | 22.90 | 28.44 | 6,684 | 2,182 | 6 |
| Estimated active gameplay | 27 | 135.88 s | 15.32 | 30.37 | 2,080 | 2,047 | 2 |
| Longest uninterrupted active stretch | 14 | 70.47 s | 14.76 | 29.49 | 1,039 | 1,039 | 1 |
| Complete reports inside the recording | 5 | 25.16 s | 14.31 | 28.53 | 359 | 359 | 1 |
| Selected bridge highlight | 2 | 10.05 s | 15.13 | 30.26 | 152 | 152 | 0 |

- The full span starts with the first report containing generated frames. Menus and idle periods can raise the native average.
- The gameplay estimate excludes the first transition, windows with at least 20 unshown frames and windows with fewer than one generated frame per two rendered frames shown. These 27 windows form groups of 11, 14 and 2 consecutive reports. The middle group surrounds the bridge capture. This filter can miss gameplay or retain a menu.
- Only five complete reports fit inside the 30-second recording. Of the four consecutive pairs, the fastest averaged 30.26 displayed FPS. Its longest native frame took 88 ms. The video alignment is approximate because the counters cover whole reports.
- The samples overlap. They do not establish a speedup over another version, a recording penalty or a typical result on other hardware.

## Changes and checks

| Area | Change | Evidence |
| :--- | :--- | :--- |
| Startup | Keep idle loading threads runnable until the world appears. Record startup milestones, uptime and waits. | The [idle thread test](../tools/macos/tests/idle-floor.sh) reduced an induced 8.1-second wait to 1 ms. The playtest reached the world. |
| Frame pacing | Temporarily raise the priority of the memory lock holder and handle frame deadlines directly. | The [lock test](../tools/macos/tests/lock-holder.sh) eliminated waits of at least 10 ms in the checked runs. The [deadline test](../tools/macos/tests/frame-wait.sh) reduced late-frame wait overhead. |
| Sound | Schedule voice decoding alongside the mixer and log buffer pressure. | The [synthetic sound test](../tools/macos/tests/sound-load.sh) reported no missing blocks in the revised load cases. It uses silence. |
| Night driving | Distinguish a missing motion vector from zero motion and keep stationary lights in place. | The [night test](../tools/macos/tests/fg-night.sh) improved the road checks from 60/108 to 108/108 and reduced the light-edge error from 34.6 to 6.9 levels at 1.5×. |
| Shader preparation | Finish pending archive saves on the host before successful listed preparation exits. Check previously prepared Metal segments on later starts. | With eight segments removed from an isolated cache, the earlier exit path ended with signal 9. The revised path completed 3,277 of 3,277 pipelines. A rescan recorded 5,760 hits and zero misses. |
| Launcher | Recognize V1.05 alongside v0.1.4, retain the selected build and link to the matching setup guide. | [Launcher checks](../launcher/app/tests/StartChecks.swift) cover render resolution and texture cache persistence. [Startup checks](../launcher/app/tests/start-script.sh) cover shader retries. |

[Switch reference](macos.md) · [Startup comparison tool](../tools/macos/startup-compare.py)

## Still open

Two earlier starts stalled between player registration and upscaler creation. The cause remains unconfirmed. A successful playtest cannot rule out a recurrence after reboot. Repeat the drive under matched conditions to judge native frame pacing, night banding and audible dropouts. The archive check compares file metadata, so corruption that preserves that metadata can go undetected.
