# VIctory-SebMac v0.1.7

R7 Visual and VIctory Launcher 1.1.10, build 14. This [prerelease](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.7) is available as a manual download. The stable update channel remains on [v0.1.6](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.6). See the [measurement report](benchmarks-v0.1.7.md) for test coverage and the [setup guide](sebmac-setup.md) for the required local components.

## Start, upgrade and rollback

Keep the previous launcher, verified runtime and save backup. Build v0.1.7 in a separate folder. In **Builds**, refresh, select the new folder and choose **Verify files**. The launcher respects your saved selection when a newer build appears. A custom review folder needs an explicit selection. To go back, quit the game, select the older folder and verify it. Switching builds shares the play prefix and leaves game progress in place.

- The launcher checks the runtime's feature list before offering the new menu and passing the two experimental display options. An earlier runtime can still use the compatible parts of a saved profile.
- The runtime packer checks the build revision, binary hashes, Wine patch stamp and frozen startup scripts. It refuses a dirty checkout or an incomplete build. The distributable ZIP contains the launcher, source, documentation and notices. Keep the playable runtime private.
- Shader preparation looks for rapid in-place changes to its inputs. Archive segments must belong to the selected archive. A failed save of the early pipeline list is retried on the next save. Let preparation finish before the first start or after a recovery.

## Frame delivery

With Metal frame generation, a generated picture can finish on the GPU while the display takes too long to report it. Waiting for that report can hold up the following real frame. R7 now gives the display a bounded wait after the picture is ready and due. The limit follows recent callback delays between 14 and 35 ms. It leaves display sync on.

Set `VICTORY_FRAMEGEN_HAND=0` in **All switches** to compare with the previous scheduling behavior. Remove the override to return to the R7 default. Look at the count of unshown pictures alongside pauses and frame rate. A shorter wait cannot repair a bad interpolated image or establish that physical tearing has gone away.

Two separate corrections address movement in the generated picture. One checks an opening behind a moving post before filling a dark streak. The other follows thin moving lines, including detail on a sloping rear window, when the two frames agree. Compare them independently with `VICTORY_FRAMEGEN_UNCOVER=0` and `VICTORY_FRAMEGEN_TRACK=0`. These switches leave the real frames alone. Moving reflections, fine glass detail and dust can still break up.

The generator can combine overlapping updates from adjacent pixels before writing the winning motion key. Both paths produced identical keys in the tested cases. Set `VICTORY_FRAMEGEN_COALESCE=0` to compare separate writes.

## Profiles and graphics

Custom render sizes now update the lighting grid. A manual grid override still wins. A rejected size follows the game’s two-thirds fallback. This keeps a saved chip preset’s grid from carrying over after a change in **All switches**.

**Profiles** combines one chip choice and one memory tier. Generic Pro and Max remain available alongside base M1 and M2, M1 Pro, M2 Pro and M1 through M5 Max. Adding a new chip does not renumber a saved combination. The 16, 32 and 64 GB choices set cache budgets. They cannot cap total process memory. A 16 GB Mac can still run out of memory.

The three newest Max presets request two experimental effects. **1440p and higher upscaling** reconstructs the scene at the fitted display size after MetalFX. The separate HUD, title buffers and display mode keep their original sizes. **Ray-traced contact shading** traces short rays against a mesh of surfaces already visible in the depth image. Hidden geometry is unavailable. Neither effect is enabled in Standard. They can increase GPU time. See [hardware requirements and tradeoffs](../launcher/app/README.md#presets-for-your-mac).

## Victory-SebMac Mod Menu

With the compatible runtime selected and **Controls → In-game overlay** enabled, tap **F7** in the game. Use **Fn + F7** if your Mac uses the top row for media. The game keeps running. Stop somewhere safe before adjusting settings. Use the arrows to navigate and change a value, **R** to restore defaults and **Esc** to close. The [full controls and effects](mod-menu.md) describe which changes apply to a controller, a keyboard or the picture.

The menu starts with all effects off. Changes last for this session only. It does not write to saves or grant currency, inventory, missions, teleports or invulnerability.

After closing the menu or returning to the game, release any controls held while the menu was open. The input guard follows a connected controller if it changes slots. A simulated rest during recovery cannot clear a captured input.

## Validation and credits

The [validation checklist](r7-validation.md) covers motion, streaming, audio, controls, startup, sustained play and recovery. Several on-device checks remain open. Do not infer stability or a frame-rate increase from a diagnostic comparison. See [v0.1.6](changes-v0.1.6.md) for inherited ZverDVD and WinMac changes and [NOTICE](../NOTICE.md) for attribution.
