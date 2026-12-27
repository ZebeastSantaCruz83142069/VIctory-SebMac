# Victory-SebMac Mod Menu

**Press F7 with the game in front.** Use **Fn + F7** (or **Globe + F7**) if the top row controls media. The game keeps running while the menu is open, so stop the car or find a safe spot first.

## Open it

1. In VIctory Launcher 1.1.10, open **Builds**. Click **Refresh**, choose the separate **v0.1.7-F7-Race.noindex** build and check the **Selected** badge. A standard v0.1.7 runtime opens the earlier single-list menu. To roll back, quit the game and select the build you used before.
2. Under **Controls → In-game overlay**, leave **Victory-SebMac Mod Menu** on. The switch is on by default. If you added a custom `VICTORY_MOD_MENU` line in **All switches**, that line takes precedence. Remove it to use the toggle.
3. Press **Play**. Once the game is in front and has drawn a picture, tap **F7**. **⌘ Shift M** is an alternative when Wine forwards the Command key. Menu navigation requires a keyboard, even with a controller connected.

| Key | Action |
| --- | --- |
| 1 / 2 / 3 / 4 / 5 | Go straight to Race, Drive, View, Tools or Image. |
| Tab / Shift + Tab | Next or previous page. |
| ↑ or ↓ | Move between rows. Selection wraps at either end. |
| ← or → | Cycle through values. Changes take effect immediately. |
| Return | Advance one value or perform the highlighted action. |
| Delete (⌫ or Backspace) | Restore just the selected value. On Driving setup, restore the Drive page. |
| R | Restore every control and effect to the launch profile and clear timing. |
| Esc or F7 | Close the panel and keep the current choices. |

Opening the panel temporarily stops gameplay input. Release held buttons, keys and sticks before resuming. Switching away closes the panel. Changes last for this process only. Quitting clears them. The menu does not write saves or edit the launcher's profile.

## Quick start at the track

1. Park before opening F7. On **1 Race**, choose **Laps + inputs**. Choose **Circuit** for a gamepad or **Keyboard** for A/D and W. These presets change the seven Drive controls only. **Stock** undoes the setup.
2. Press **Esc**. Release held controls. In driving mode the display shows **STEER**, **THROTTLE** and **BRAKE**. The steering reading shows direction and percentage of full stick travel. Press **V** to toggle the manual driving mode if needed. A pad's vibration can also change the automatic mode.
3. At a fixed landmark, tap **7** or **F8** to start the clock. Use the same key each time you cross the line. **8** or **F9** pauses or resumes it. These four keys are only reserved when a display with laps is enabled. Mac media keys may need **Fn**.
4. After two completed laps, **Δ PRIOR BEST** shows how the last lap compared with the best time before it. Faster is negative. A new record is marked for four seconds. Lap times below one second are ignored. Use **Clear lap times** for a fresh session.

The timer uses elapsed host time, including slow motion, game menus and loading. It has no automatic finish line or track data. It pauses when F7 opens or the game loses focus. After returning, press **8** to resume. **7** also resumes a paused lap. Hiding the timer preserves the paused result until you clear it or quit. The readout shows the first logical pad’s steering and pedal inputs as sent to the game. It cannot read the car’s actual speed or tire angle. Choose **Laps only** or **Inputs only** for a smaller display. Place it in the top right, bottom right or bottom center.

## 2 Drive

- **Steering curve**, **Throttle curve** and **Brake curve** each provide Linear, Gentle, Precision or Quick response. Gentle and Precision reduce intermediate input. Quick increases it. Each curve keeps the endpoints. A digital key already goes to full input, so use a rise time for finer control on keys.
- **Steering rise** takes up to 80, 160 or 280 ms to reach full lock. **Throttle rise** takes up to 120, 260 or 500 ms to reach full gas. Both default to Instant. Releasing a control immediately lets go. Reversing direction immediately drops the previous turn. Braking has no added delay.
- **Steering gain** and **Throttle limit** work after the curves and rise times. A cap limits input and does not hold a speed. A reversed steering setting never reverses the camera.

| Driving setup | Steering gain | Gas | Brake |
| --- | --- | --- | --- |
| Stock | Linear, instant | Linear, instant | Linear |
| Circuit | Gentle, instant | Gentle, instant | Gentle |
| Keyboard | 160 ms rise | 260 ms rise | Linear |
| Wet practice | Precision | Precision, 85% limit | Gentle |

Other combinations show **Custom**. Selecting a preset replaces all seven Drive controls. Wet practice leaves weather, physics and tire grip unchanged.

## 3 View

**Native view keys** is off by default. Turn it on and close F7. These shortcuts send one ordinary controller button to the first active pad while held, including when a physical controller normally takes over from the keyboard.

| Key | Button | Use |
| --- | --- | --- |
| U | D-pad up | Open the phone. |
| O | B | Back out of the phone. The button also has other in-game uses. |
| G | D-pad down | Hold to bring up the vehicle view controls where available. |
| N | View | Follow the title’s current View button assignment, normally the map. |
| T | Right-stick click | Look behind, or use with the left trigger for the game’s close inspection view on foot. |

**First-person limit.** The game can provide a temporary driver-eye perspective while using its phone. Where supported, the in-game option is **Settings → Camera → Phone Display → First Person**. This is a game setting that you choose yourself. Back out with **O** or **B** to return to driving. The phone may obscure the road and change steering. Only try it while parked. The [game camera guide](https://www.engadget.com/2321960/gta-6-how-to-switch-camera-views/) describes those stock views. Their behavior on this Mac build still needs in-game verification.

The runtime supplies input and an overlay. It has no supported interface for locking the game camera to the driver, controlling field of view, or hiding the phone while retaining its perspective. There is no permanent cockpit mode. No third-party camera binary is bundled.

**Driving pitch** scales vertical look in driving mode to 60%, 25% or horizontal only. **Invert driving pan** flips horizontal look in that mode. Neither moves the game’s eye position. Look speed and vertical inversion also apply on foot.

## 4 Tools and 5 Image

| Row | What changes |
| --- | --- |
| Color | Original, sunset, noir, night vision, heat map, neon edges, poster, cyanotype or negative. Heat map colors follow brightness. Night vision brightens dark areas. Neither detects objects behind walls. |
| Lens | Normal, mirror, fisheye, kaleidoscope, vortex or pixel art. Mirror flips the image horizontally and leaves the controls alone. |
| Zoom | Crop the center to 1×, 1.25×, 1.5×, 2× or 3×. This magnifies the rendered image and can hide objects near the edges. |
| Aim marker | Add a dot, cross or ring at screen center. It does not track targets or adjust aim. |
| Framing | Full image, rule of thirds, cinema bars at 2.39:1 or side bars at 4:3. |
| FPS counter | Follow the profile, always show or always hide the counter. |

Filters apply to the scene on both rendered and generated frames. **Pixel art** bypasses the 1440p presentation filter until you switch lenses. A separate HUD remains upright and readable. Any lettering baked into the scene changes with it. Effects are optional and can cost GPU time. Try **Neon edges** with **Vortex**, or **Sunset** with **Cinema** and a hidden counter.

## Original controls

| Row | What changes |
| --- | --- |
| Look speed | Scale camera stick input, including mouse look, to 0.4×, 0.7×, 1×, 1.5× or 2×. The stick still stops at full deflection. |
| Invert vertical look | Reverse the camera's vertical direction. |
| Sprint forward | Press the sprint button when forward input reaches 80% on foot. |
| Repeat jump | Hold jump (A or Space) on foot to alternate presses and releases four times per second. The game still decides when a jump is possible. |
| Steering gain | Use normal steering, fine control (0.5×), quick response (1.5×) or reversed steering. |
| Throttle limit | Cap accelerator input at 35%, 60% or 85%. This does not add throttle or set a vehicle speed. |
| Swap sticks | Exchange the movement and look sticks before applying the other adjustments. |

Steering and throttle use the runtime's driving mode. **V** toggles it manually. Automatic detection uses controller feedback and can lag behind vehicle entry or exit. If walking and driving controls disagree, check the mode before changing settings. **R** in the panel is the fastest way back to the original controls.

## Limits and troubleshooting

The menu operates on the Metal display and GameInput controls. It cannot change money, health, wanted level, inventory, mission progress, time or weather. It cannot spawn vehicles, teleport the player, fly through walls or provide a free camera.

If the picture stops updating, the display lease expires and the menu releases capture and clears its settings. Keep the packaged executable and its Metal bridge together. The race display needs the matching pair.

If no panel appears, check the selected runtime, the Controls toggle and custom switches, then quit and relaunch the game. With the game focused, release all keys and try **Fn + F7** once. The panel requires native Metal. If a display effect cannot load, the panel marks it **Unavailable**. Use the launcher toggle to disable the shortcuts for the next session.
