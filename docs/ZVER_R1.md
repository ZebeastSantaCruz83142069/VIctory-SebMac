# Zver R1 on M1 Max

The VI-M build menu keeps Build 404 and Zver (experimental) alongside Zver R1.
R1 uses the same save, cache, 720p render, 1080p MetalFX output, 0.2 sharpening
strength, fullscreen path and MVFG frame generation as Zver. Pick the original
Zver for the old renderer. The launcher selection is unchanged on installation.

## Release contents

The release executable is the local clean 9742041 build, SHA-256
`e75a8895bd3f513ce9b786e9a7ab8249f153fbca3a0b877bf50f576686d86c4d`.
The optimized Metal bridge is e4ffa37. The release launcher supplies three
switches, each off by default in source.

* `VICTORY_METALFX_FAST_PACK=1` extracts the shared RGB9E5 exponent from the
  float bits. Applying all of the 404 math changed rounding at boundaries on
  the M1 Max. Zver retains its own scaling, carry and unpack.
* `VICTORY_METAL_SHARPEN_LIMIT=1` bounds sharpening by the five local samples
  before converting back from working space. Adapted from VIctory Metal
  3ac803c2 and the bridge at 49001f3c. The UI is separate.
* `VICTORY_METAL_SHARPEN_TILE=1` shares 64 tone-mapped samples and the 32
  adjoining samples across the 8×8 group. This replaces 320 reads and
  conversions with 96 for a complete block on the packed sharpening path.
  Partial groups populate the tile before any out-of-frame thread returns.

## Checks on 18 December 2026

Run `tools/metal/rgb9e5/run.sh` on a Mac with Metal. It compiles the production
shaders and alternates command buffers. These are shader timings only.

* **Passed** on M1 Max. Zero differences in 65,536 boundary words. With the
  same limiter on both sides the tile and packing changes matched all
  2,073,600 pixels in each of HDR and SDR. Packing alone matched four more
  1080p cases, including bilinear fallback and zero sharpen.
* **Passed** on grayscale steps, 1917×1079 with partial groups. In each of HDR
  and SDR the original had 573,186 pixels outside the input plateaus. R1
  had zero. This checks ringing on a controlled pattern only.
* **Passed** optimized bridge build, staged policy for both changed files,
  signature and unchanged 404 resources and settings on the staged launcher.
* **Failed** repository-wide asset policy on the unchanged base, 17 findings
  (oversize lower.rs, Python and Swift files and a localization catalog).
  The allowlist and size limits were kept intact.
* **Not run** full Rust workspace, full Wine GPU suite, long drive, other Macs
  and human review of R1.

## Game measurements

Same cloned save and warm cache per launch. The 40-second selection starts
10 seconds after the first summary at or above 20 ms GPU. Each measurement
uses the elapsed time between the first and last selected summaries.
Generated pictures are excluded. Use `python3 tools/macos/fps-window.py LOG --skip 10 --seconds 40`.

| Build | Real fps | GPU ms | Worst ms | GPU errors |
| --- | ---: | ---: | ---: | ---: |
| Zver A1 | 15.20 | 63.7 | 123 | 0 |
| Zver without detailed profiling B1 | 15.03 | 64.4 | 144 | 0 |
| Zver without detailed profiling B2 | 15.29 | 63.4 | 123 | 0 |
| Zver A2 | 15.25 | 63.5 | 138 | 0 |
| Zver R1 | 15.29 | 63.3 | 133 | 0 |

The light profiling option was inconclusive and is omitted. R1 was one
140-second launch, including startup. Capture was armed for that launch and
triggered after the measured window. Its real and generated frames showed
the same intact balcony scene in a visual spot check. No unhandled exceptions
or command buffer failures were logged. The small real FPS difference is
inconclusive. The broader 5–60 second selection gave 15.25 fps versus 15.47
for both controls. Average deviation from the middle of presented pairs was
48.7 ms versus 39.1 and 37.7 ms, a possible pacing regression. Selection
remains opt-in. Do not infer display rate from generated frame counts.

**Passed** installed launcher, signature, unchanged old Zver scripts, 404
resources and settings. Installed R1 dry run matched the tested configuration
apart from the isolated benchmark data paths, log tag and diagnostic capture.
