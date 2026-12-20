# R7 validation and release checklist

Use the [1.0.0 milestone](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/milestone/1) for current blockers. An automated source check cannot qualify gameplay.

## Matched driving

1. Pin the commit, profile, executable and bridge hashes. Record the Mac, memory, macOS, AC or battery, display mode, render and output sizes and frame generation setting. Use the same world state, graphics settings, controller configuration and camera.
2. Give each run an independent clone of the same idle seed and cache. Keep warm and cold runs separate. Serialize game, build and GPU workloads. Keep the app in the foreground. Record interruptions and focus loss.
3. Confirm vehicle entry and sustained speed. Use a straight road between two recognizable landmarks with roadside foliage, then repeat a controlled pan. Record route timing from world entry and speed or vehicle telemetry when available. Reject runs with collisions, respawns, missing inputs or a different route. A walking pan is a separate control.
4. Alternate R6, R7, R7, R6. Compare equivalent intervals. Flag changes in shadows, traffic and other workload before interpreting the figures.
5. Record real FPS, displayed FPS, generated-frame share, median and p95/p99 frame time, worst frame, counts above 100 ms and pauses longer than one second. Include GPU failures and skipped draws. Keep capture runs separate from clean performance measurements.

## Visual review

Review rendered frame A, interpolated A→B and rendered frame B in that order. Identify frame numbers, plane, dimensions and timing uncertainty. Record the actual presented image separately. File modification times approximate write times. A single screen grab cannot identify the responsible pipeline stage.

Check road detail and tree visibility against both endpoints, including depth changes and camera obstruction. Check thin geometry, people, bicycle wheels, static text, HUD glyphs, fast pans, disocclusions and hard cuts. Compare the 3D output with native UI or atlas diagnostics where available. A single improved crop is insufficient when adjacent objects regress.

For optional offline review install NumPy and Pillow in your own environment. Put local sequences under `target/review/runs/TAG/seq/`. Run `python3 -B tools/macos/review/road19.py TAG`. Results go to a fresh directory in `target/review/`. The specialized tree check, `python3 -B tools/macos/review/tree101.py TAG`, expects 18 disjoint adjacent pairs, the original road report and a local `drive.json` containing the capture epoch. Scores identify candidates for manual review. They do not prove a streaming or culling cause. Keep all captures private.

## Before a stable tag

- [ ] Clean source checks, Windows-target build and on-device Metal culling tests.
- [ ] Fresh local install, launcher dry run, first play, restart, isolated saves and autosave verified.
- [ ] Repeated matched foreground drives at 1920×1080 output show no reproducible visual or frame-time regression against R6.
- [ ] Resolve road streaming stalls, tree pop, close-up model detail, HUD defects and interpolation artifacts with evidence.
- [ ] Review licensing and package contents separately. Never publish local runtime folders or user data.
