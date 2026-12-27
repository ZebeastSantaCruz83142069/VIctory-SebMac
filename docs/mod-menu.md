# Victory-SebMac Mod Menu

**Press F7 with the game in front.** Use **Fn + F7** (or **Globe + F7**) if the top row controls media. The game keeps running while the menu is open, so stop the car or find a safe spot first.

## Open it

1. In VIctory Launcher 1.1.10, open **Builds**. Choose **R7 v0.1.7** and check the **Selected** badge. Older runtimes do not contain the menu.
2. Under **Controls → In-game overlay**, leave **Victory-SebMac Mod Menu** on. The switch is on by default. If you added a custom `VICTORY_MOD_MENU` line in **All switches**, that line takes precedence. Remove it to use the toggle.
3. Press **Play**. Once the game is in front and has drawn a picture, tap **F7**. **⌘ Shift M** is an alternative when Wine forwards the Command key. Menu navigation requires a keyboard, even with a controller connected.

| Key | Action |
| --- | --- |
| ↑ or ↓ | Move between rows. Selection wraps at either end. |
| ← or → | Cycle through values. Changes take effect immediately. |
| Return | Advance one value or activate **Reset all mods**. |
| R | Reset every effect and control to the current profile. |
| Esc or F7 | Close the panel and keep the current choices. |

Opening the panel temporarily stops gameplay input. Release held buttons, keys and sticks before resuming. Switching away closes the panel. Changes last for this process only. Quitting clears them. The menu does not write saves or edit the launcher's profile.

## Picture

| Row | What changes |
| --- | --- |
| Color | Original, sunset, noir, night vision, heat map, neon edges, poster, cyanotype or negative. Heat map colors follow brightness. Night vision brightens dark areas. Neither detects objects behind walls. |
| Lens | Normal, mirror, fisheye, kaleidoscope, vortex or pixel art. Mirror flips the image horizontally and leaves the controls alone. |
| Zoom | Crop the center to 1×, 1.25×, 1.5×, 2× or 3×. This magnifies the rendered image and can hide objects near the edges. |
| Aim marker | Add a dot, cross or ring at screen center. It does not track targets or adjust aim. |
| Framing | Full image, rule of thirds, cinema bars at 2.39:1 or side bars at 4:3. |
| FPS counter | Follow the profile, always show or always hide the counter. |

Filters apply to the scene on both rendered and generated frames. **Pixel art** bypasses the 1440p presentation filter until you switch lenses. A separate HUD remains upright and readable. Any lettering baked into the scene changes with it. Effects are optional and can cost GPU time. Try **Neon edges** with **Vortex**, or **Sunset** with **Cinema** and a hidden counter.

## Controls

| Row | What changes |
| --- | --- |
| Camera speed | Scale camera stick input, including mouse look, to 0.4×, 0.7×, 1×, 1.5× or 2×. The stick still stops at full deflection. |
| Invert vertical look | Reverse the camera's vertical direction. |
| Sprint forward | Press the sprint button when forward input reaches 80% on foot. |
| Repeat jump | Hold jump (A or Space) on foot to alternate presses and releases four times per second. The game still decides when a jump is possible. |
| Steering | Use normal steering, fine control (0.5×), quick response (1.5×) or reversed steering. |
| Throttle limit | Cap accelerator input at 35%, 60% or 85%. This does not add throttle or set a vehicle speed. |
| Swap sticks | Exchange the movement and look sticks before applying the other adjustments. |

Steering and throttle use the runtime's driving mode. **V** toggles it manually. Automatic detection uses controller feedback and can lag behind vehicle entry or exit. If walking and driving controls disagree, check the mode before changing settings. **R** in the panel is the fastest way back to the original controls.

## Limits and troubleshooting

The menu operates on the Metal display and GameInput controls. It cannot change money, health, wanted level, inventory, mission progress, time or weather. It cannot spawn vehicles, teleport the player, fly through walls or provide a free camera.

If no panel appears, check the selected runtime, the Controls toggle and custom switches, then quit and relaunch the game. With the game focused, release all keys and try **Fn + F7** once. The panel requires native Metal. If a display effect cannot load, the panel marks it **Unavailable**. Use the launcher toggle to disable the shortcuts for the next session.
