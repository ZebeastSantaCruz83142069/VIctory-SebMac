# Zver R6 on the M1 Max

The VI-M launcher sources `tools/macos/zver-r6.sh` on each start. The profile retains 1080p output, temporal MetalFX, the existing two-frame presentation mode, the R6 depth margin, detail distances and texture settings. R4 and R5 have their own profiles.

## Visibility and draw ordering

A capture from the initial R6 profile showed a roadside sign disappear for one rendered frame (3132 in the fast6 run) and return on the next. Depth changed at the same time. Modifying the interpolated frame alone cannot restore this. Relaxing the occlusion estimate further failed to resolve the problem.

The earlier VIctory Metal work identified stale indirect counts for compute program `4fb416369fc50b6e`. Its `4fb41636:cut` mode separated the GPU commands without waiting on the CPU. This release scopes the change to the R6 translation of that program, identified at pipeline creation. The bridge ends the preceding command buffer before it sizes scratch or batches argument preparation across the boundary. The same submit lock, queue and final completion serial cover all the pieces. No render pass is split. No synchronous wait was added to successful submissions.

Separating the input alone was insufficient. In wheelab at frame 3098 the upper part of a roadside sign and adjacent foliage dropped out while the first fix was active. The indirect argument preparation loop could read the count for a later dispatch before the visibility dispatch wrote it. In a synthetic Metal test of that specific dependency, one group was produced and the consumer ran zero. The revised path also excludes dependent counts from that batch and ends the compute encoder after culling so subsequent preparation waits for its writes. The test shows the hazard and fix in the bridge. It cannot identify the cause of every missing object in play.

## Reproduction

- Run `tools/macos/tests/cull-cut.sh` for the boundary logic and `tools/macos/tests/cull-metal.sh` for the x86_64 Metal submit path on Apple Silicon. The second test uses its own small kernel. It checks 128 ordinary and 128 split submissions with two changing indirect counts, 64 producer-to-consumer chains and an invalid suffix after earlier work was committed.
- With the R6 profile, `VICTORY_METAL_AB=cull` alternates the change off (A) and on (B) in the mesh pull reporting intervals. Count real frames, work and GPU time in those intervals. The generated pictures do not count as additional rendered frames. Discard the first partial interval and exclude loading. Do not compare unrelated routes as if they were identical.
- For an isolated capture, use `VICTORY_METAL_SEQUENCE` with a dedicated directory and touch its `go` file once the world is visible. This writes up to 1,200 reduced frame pairs plus depth. Capturing and A/B switching are off during normal play.

## 19 December 2026 measurements

The executable is from 2adbe72, the final bridge from 40da947 and the profile from 7a3cfca. Runs used the same executable, cloned Wine data and the same warm Metal cache seed. They left the player's save files alone.

The first attempt (ddb7ecb) averaged 17.27 rendered FPS to the original 17.46, with a 12.37 to 11.11 FPS 1% low in separate short runs with different traffic. Those are not measurements of the final change.

The final bridge was tested in the roadab run. With a steady camera facing palms outside the storefront, six successive five-second windows alternated B and A, three each. The first reported end frame for these mesh pull windows was 3005 and the last was 3371. Loading, entering and leaving the car and the later camera turns are excluded.

| In the steady view | A, original ordering | B, ordered culling |
| --- | ---: | ---: |
| Real frames in three windows | 219 | 220 |
| Mean submission GPU time per frame | 65.80 ms | 65.78 ms |
| Mean pulled draws per frame | 5,839 | 5,812 |
| Mean pulled groups per frame | 45,969 | 45,993 |
| Scratch overflows | 0 | 0 |

The frame count difference is small enough to treat as flat. The two series of five-second logs have different start times, so the frame-time histograms cannot cleanly attribute 1% lows or individual stalls to A or B. The complete run included a window reporting 0.05 draws per frame with a pipeline still being built and a 146 ms frame in another window. In the steady sample, neither half showed a large one-frame dropout in the reduced sky/depth check. This does not establish a rate of improvement. Fast motion and changes in traffic can trigger that check by themselves.

The final always-on run (palms) used the installed release profile with isolated input, cache, saves and a diagnostic capture. The benchmark window averaged 16.77 rendered FPS, 33.51 displayed FPS including generated frames, 10.34 FPS for the 1% low and a 107 ms worst frame. No GPU errors, refused or missing draws or scratch overflows were logged in this run. A check of the palm silhouettes flagged by the sky detector around frame 2871 showed the trunks passing across each other as the camera moved. The vehicle varied across loads. The scripted route did not verify sustained high-speed driving. The numbers above do not guarantee flicker-free play or unchanged FPS in every scene.

The launcher signature, R4/R5/R6 resource checks and three installed dry runs passed. The R6 dry run confirmed the switch was enabled. Executable and bridge digests matched the release manifest. Both targeted bridge tests passed. The full workspace suite was not run. The previous R6 bridge, stamp, manifest and profile are preserved in the local lab under `r6-before-cull`.
