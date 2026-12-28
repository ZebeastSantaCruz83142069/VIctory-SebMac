# VIctory-SebMac v0.1.8

A local candidate, not published. It uses VIctory Launcher 1.1.10 and the R7 Visual profile. v0.1.7 F7 Cockpit stays the build to go back to. The candidate still names itself v0.1.7 to the launcher, which checks that text.

## Start and rollback

Keep the Cockpit runtime, the previous launcher and a save backup. Leave the two runtimes in separate folders. In **Builds**, refresh, select the new folder and choose **Verify files**. To go back, quit the game, select the Cockpit folder and verify it. Both use the same play prefix and leave game progress in place.

If you changed **Sharpening** in the launcher before, set it to 0.60 once. A saved value wins over the new default.

## The picture in motion

About every second picture on the screen is generated from two real ones. These changes are all in the generated pictures. A fault that both real pictures have stays.

- **The road behind your car.** At speed at night the car's shadow and the red of its tail lamps ran away with the road in every generated picture, a trail that blinked. They now stay with the car, also while it passes a street lamp and its shadow swings round it.
- **Other cars** appear where they were at that time. An oncoming car ran ahead of itself. Its shadow and the light of its lamps go along with it, and a headlight behind a window pillar no longer goes out.
- **First person.** From the driver's seat the dashboard could pass for the world, and the camera's movement was not found. It is worked out from the road and what stands beside it now.
- **The road between street lamps and under trees** moves with the car's speed. Most of it stood still.

`VICTORY_FRAMEGEN_LAMP=1`, `_TRAFFIC=0`, `_CABIN=0` and `_SHADE=1` bring the behavior of v0.1.7 back one by one.

## The real picture

- The upscaler keeps less of the frames before where light moves over the picture (`VICTORY_METALFX_REACTIVE=1`), so a car and its shadow leave less of a trail.
- Both sharpening steps were too weak for a large screen and are stronger (`VICTORY_METAL_UPSCALER_SHARPEN=0.6`, `VICTORY_METAL_PRESENT_STRENGTH=1.0`). Brightness, contrast and colors are unchanged.
- 78 more of the title's programs are prepared before play. Two of them once stopped the game for 2.5 seconds.

## First person, F7 and the race readout

- Park and press **F6** for the native first-person camera, and again to return. Use **Fn** with it on keyboards whose top row controls media. **F7 → 3 View** shows the state. **Waiting** means the game has not confirmed it yet. First person starts off for each session.
- The F7 panel and the race readout are redrawn. A controller works inside the panel: D-pad to move, LB and RB for the pages, A to choose, X to reset a row, B to close. The game goes on while it is open. See [the menu](mod-menu.md).
- A short interruption of the picture no longer clears what you chose in F7.

## Pacing

The pacing of v0.1.7 stays. A different order of real and generated pictures (`VICTORY_FRAMEGEN_ORDER=1`) was tried in a pre-release and made the controls 8 to 9 ms slower in the median. It is off.

## What was checked

See [the settings](macos.md#r7-defaults-in-v018) for each change and how it was measured. The picture tests use drawn scenes with a known true picture in the middle, seen from behind the car and from the driver's seat, by day and by night. They show what the generator does, not how the title looks. [The checklist](r7-validation.md) covers what a drive has to show.
