# VIctory-SebMac v0.1.8

R7 Visual and VIctory Launcher 1.1.11, build 15. [Download the stable release](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.8) or read the [setup guide](sebmac-setup.md).

The ZIP contains the Apple silicon launcher, corresponding source, documentation and notices. Build the runtime locally from a clone of the v0.1.8 tag. You supply the game files, an authorized texture table and the local dependencies.

## Start and rollback

Keep the previous runtime, launcher and a save backup. Keep the runtimes in separate folders. In **Builds**, choose **Refresh**, select the new folder and choose **Verify files**. To go back, quit the game, select your previous runtime and verify it. R7 builds share the same play prefix and saves. The launcher checks for the controller driver and respects supported menu and display options when you switch back to v0.1.7.

Use **Standard** to retain smoke and dust shadows on an M1 Max. If you previously chose a sharpening setting, it takes priority. Set it to **0.60** to match the new default.

## The picture in motion

The frame generator makes a picture between two real ones. The following changes affect these intermediate pictures.

- The road uncovered by a moving car draws on both real pictures. The aim is to keep the car’s shadow, reflected red light and the road moving at their own speeds.
- At the corner of a moving object, the generator checks the motion of nearby pixels before relying on the older picture alone. This avoids carrying a trailing edge forward when every nearby foreground pixel moves the other way.
- The camera follows the road and the scenery even when the dashboard takes up much of the screen. A cut clears the old car bounds. Oncoming vehicles, their shadows and their lights get separate motion estimates.
- Fine windshield streaks can move with the cabin while the scenery moves behind them. A light passing behind a faint streak retains its color even if it has the same brightness as its surroundings. The check looks at both real pictures and rejects repeating patterns that also match the world motion.
- In first person, bright pairs moving sideways in a reflection can slide across the mirror while its housing stays still. Both lights must move together and lie at the expected depth. The previous real picture helps reject alternating flashes. It supplies no color. A camera cut resets tracking.
- `VICTORY_FRAMEGEN_MIRROR=0` disables the reflection correction. `VICTORY_FRAMEGEN_GLASS=0` disables both glass corrections. See [the R7 settings](macos.md#r7-defaults-in-v018) for the individual controls.

## Light and detail

- Fixed the address calculation for the widened transparency mask used by the shadow pass. Two previously skipped screen-space shadow variants can now run. Correct reads of the mask and of changing depth maps have been checked in controlled GPU tests.
- The upscaler gives less weight to stale detail beside a moving car or a changing shadow. The sharpeners preserve more fine detail. The exposure and color settings stay the same.
- For a higher-resolution screen, try **Display → 1440p and higher upscaling** with **Smooth** and **1920 × 1080** output. It applies a bounded cubic filter to the finished 1080p picture before drawing the HUD. The title still renders at 1280 × 720. Frame Blend now filters both matching inputs before combining them, keeping stationary edges steady. Smaller viewports and the Pixel Art lens bypass the extra step. It remains optional on the M1 Max.

## First person and F7

Park the car and press **F6**, or **Fn + F6** on a keyboard with media keys. Press it again to return. **F7 → 3 View** shows **Pending**, then **Waiting** if the game has yet to accept the camera. **First person on** confirms acceptance. A phone view already active when you press F6 no longer confirms the request. Each session starts with first person off.

The redesigned panel supports controller navigation. Use the D-pad to move, LB and RB to change pages, A to choose, X to reset a row and B to close. The game continues while the panel is open. Brief interruptions keep the menu settings. Held lap keys stay suppressed until release if the panel loses its picture. A held D-pad direction can no longer take over a keyboard tap, and a reconnected controller cannot inherit a repeating row change. See [the menu guide](mod-menu.md).

## Startup and pacing

A draw that needs a queued pipeline can now raise its priority only after the queue has counted the work. Late requests share the remaining wait time for the current frame. Threads waiting together for one pipeline count that time once, even across a frame boundary. The startup list includes 79 additional pipelines. The runtime can supplement a valid older launcher list, including car-paint work that previously caused a long pause. An option that increased median control delay by 8–9 ms in earlier testing stays off. Standard keeps `VICTORY_FRAMEGEN_ORDER=0`.

## What has been checked

Drawn scenes provide a known true middle picture. In four moving mirror cases, 83–90% of the reflected lamp pixels were wrong by over 24 color levels with cabin motion alone. With the reflection correction this fell to 11–28%. In eight controls, including alternating lights, the images were byte-identical with the correction on or off. A narrow pair of lights moving ten pixels per frame matched the reference at the measured lamp and trail samples. The windshield tests include a stationary cabin and camera sway. In the latter, mean error on a bright streak fell from 95.60 to 13.30 levels.

In a separate crossing test, a red light passes behind a faint streak against a blue background. The earlier correction lost its color at all 183 samples. The new correction kept the light red at all 183 and reduced mean color error there from 95.67 to 9.67 on an eight-bit scale.

In a separate test of overlapping edges, the earlier renderer selected the old color incorrectly in 160 of 416 cases. The new check passed all 416, including controls where one neighboring pixel moved with the object.

These figures measure the test scenes. For the remaining checks in the title, see [the validation guide](r7-validation.md).

## Open issues

Some driving scenes still show interpolation trails and uneven frame delivery. Earlier daytime tests found brake lights that alternated between bright and dim in real frames before interpolation. That issue remains open. Window shadows and night lighting still need in-game confirmation. The final build has not completed repeated matched foreground drives, a sustained driving comparison or a physical controller reconnection test. Hardware checks so far cover a 64 GB M1 Max.

An 11-minute playtest of the release gameplay code on that Mac recorded 46 gaps of at least 90 ms between display timestamps. Eight reporting intervals had no displayed frames. The session includes loading and lacks continuous focus tracking, so it does not isolate driving performance. There is no confirmed FPS gain yet.
