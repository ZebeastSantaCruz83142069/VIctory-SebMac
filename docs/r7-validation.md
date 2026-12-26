# R7 validation and release checklist

The [1.0.0 milestone](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/milestone/1) tracks the original R7 work. The following checks distinguish candidate testing from stable qualification. Report any remaining gaps with the results.

## Matched driving

1. Pin the commit, profile, executable and bridge hashes. Record the Mac, memory, macOS, AC or battery, display mode, render and output sizes and frame generation setting. Use the same world state, graphics settings, controller configuration and camera.
2. Give each run an independent clone of the same idle seed and cache. Keep warm and cold runs separate. Serialize game, build and GPU workloads. Keep the app in the foreground. Record interruptions and focus loss.
3. Confirm vehicle entry and sustained speed. Use a straight road between two recognizable landmarks with roadside foliage, then repeat a controlled pan. Record route timing from world entry and speed or vehicle telemetry when available. Reject runs with collisions, respawns, missing inputs or a different route. A walking pan is a separate control.
4. Run the reference and candidate in both orders. Compare the v0.1.4 package against public v1.00, with v1.0.2 and the internal test build as separate controls. Use only settings that each reference supports. Compare on-foot, vehicle entry and moving drive intervals separately. Flag changes in shadows, traffic and other workload before interpreting the figures.
5. Record real FPS, displayed FPS, generated-frame share, median and p95/p99 frame time, worst frame, counts above 100 ms and pauses longer than one second. Include GPU failures and skipped draws. Keep capture runs separate from clean performance measurements.

Count every consecutive positive presentation timestamp in order, including transitions with no generated neighbor. Report dropped callbacks and out-of-order arrivals separately. Count long gaps both across the full session and per minute of comparable travel. Split a stopped route or lost focus from valid movement. Include the stopped time in the incident report. A display callback can represent a duplicate picture at a cut.

An increase around 5 ms on a comparable frame-time measure warrants a repeat and investigation. Check smaller sustained losses and individual stalls too. Report the resolution of binned measurements and avoid comparing bins as precise point estimates.

## Visual review

Review rendered frame A, interpolated A→B and rendered frame B in that order. Identify frame numbers, plane, dimensions and timing uncertainty. Record the actual presented image separately. File modification times approximate write times. A single screen grab cannot identify the responsible pipeline stage.

Check road detail and tree visibility against both endpoints, including depth changes and camera obstruction. Check thin geometry, people, bicycle wheels, static text, HUD glyphs, fast pans, disocclusions and hard cuts. Compare the 3D output with native UI or atlas diagnostics where available. A single improved crop is insufficient when adjacent objects regress.

For optional offline review install NumPy and Pillow in your own environment. Put local sequences under `target/review/runs/TAG/seq/`. Run `python3 -B tools/macos/review/road19.py TAG`. Results go to a fresh directory in `target/review/`. The specialized tree check, `python3 -B tools/macos/review/tree101.py TAG`, expects 18 disjoint adjacent pairs, the original road report and a local `drive.json` containing the capture epoch. Scores identify candidates for manual review. They do not prove a streaming or culling cause. Keep all captures private.

## Before a stable tag

- [ ] Clean source checks, Windows-target build and on-device Metal culling tests.
- [ ] Fresh local install, launcher dry run, first play, restart, isolated saves and autosave verified.
- [ ] Repeated matched foreground drives at 1920×1080 output show no reproducible visual or frame-time regression against the public reference and the previous local build.
- [ ] Resolve road streaming stalls, tree pop, close-up model detail, HUD defects and interpolation artifacts with evidence.
- [ ] Review licensing and package contents separately. Never publish local runtime folders or user data.
