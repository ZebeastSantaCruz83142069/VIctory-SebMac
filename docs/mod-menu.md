# Victory-SebMac Mod Menu

**Press F7 with the game in front.** Use **Fn + F7** (or **Globe + F7**) if the top row controls media. The game keeps running while the menu is open, so stop the car or find a safe spot first.

## Open it

1. For this guide, use **Builds → Refresh** in VIctory Launcher 1.1.10 and select the separate local **v0.1.8** runtime. Confirm its **Selected** badge. The launcher lists only builds already present on your Mac. Quit the game normally before changing builds. To roll back, select your previous build and relaunch. The local **v0.1.7-F7-Cockpit.noindex** supports first person through the View page, while **F6**, camera status and controller navigation in the panel require the new preview. The standard v0.1.7 prerelease opens the earlier single-list menu.
2. Under **Controls → In-game overlay**, leave **Victory-SebMac Mod Menu** on. The switch is on by default. If you added a custom `VICTORY_MOD_MENU` line in **All switches**, that line takes precedence. Remove it to use the toggle.
3. Press **Play**. Once the game is in front and has drawn a picture, tap **F7**. **⌘ Shift M** is an alternative when Wine forwards the Command key. Opening the panel takes the keyboard. Once it is open, a controller works it too.

| Key | Xbox | PlayStation | Action |
| --- | --- | --- | --- |
| 1 / 2 / 3 / 4 / 5 | | | Go straight to Race, Drive, View, Tools or Image. |
| Tab / Shift + Tab | RB / LB | R1 / L1 | Next or previous page. |
| ↑ or ↓ | D-pad | D-pad | Move between rows. Selection wraps at either end. Hold to keep moving. |
| ← or → | D-pad | D-pad | Cycle through values. Changes take effect immediately. Holding changes one step only. |
| Return | A | ✕ | Advance one value or perform the highlighted action. |
| Delete (⌫ or Backspace) | X | □ | Restore just the selected value. On Driving setup, restore the Drive page. |
| R | | | Restore every control and effect to the launch profile and clear timing. |
| Esc or F7 | B | ○ | Close the panel and keep the current choices. |
| F6 | | | Switch first person on or off, with the panel open or closed. |

The line at the bottom of the panel shows the signs of whatever you used last, keyboard or controller. A dot on a page marks changed settings there. A controller has no button for resetting everything. Use **Reset all mods** on the Image page.

Opening the panel temporarily stops gameplay input. Release held buttons, keys and sticks before resuming. Switching to another app closes the panel and pauses the lap timer. Your choices, first person included, are still on when you come back. Changes last for this process only. Quitting clears them. The menu does not write saves or edit the launcher's profile.

## Quick start at the track

1. Park before opening F7. On **1 Race**, choose **Laps + inputs**. Choose **Circuit** for a gamepad or **Keyboard** for A/D and W. These presets change the seven Drive controls only. **Stock** undoes the setup.
2. Press **Esc**. Release held controls. In driving mode the display shows **BRAKE**, **STEER** and **GAS**, in the order they have on a controller. The steering reading shows direction and percentage of full stick travel. Press **V** to toggle the manual driving mode if needed. A pad's vibration can also change the automatic mode.
3. At a fixed landmark, tap **7** or **F8** to start the clock. Use the same key each time you cross the line. **8** or **F9** pauses or resumes it. These four keys are only reserved when a display with laps is enabled. Mac media keys may need **Fn**.
4. After two completed laps, **Δ PRIOR BEST** shows how the last lap compared with the best time before it. Faster is negative. A new record is marked for four seconds. Lap times below one second are ignored. Use **Clear lap times** for a fresh session.

The timer uses elapsed host time, including slow motion, game menus and loading. It has no automatic finish line or track data. It pauses when F7 opens or the game loses focus. After returning, press **8** to resume. **7** also resumes a paused lap. The Race page shows the current lap, last lap, best and gap while the panel is open. Hiding the timer preserves the paused result until you clear it or quit. The readout shows the first logical pad’s steering and pedal inputs as sent to the game. It cannot read the car’s actual speed or tire angle. Choose **Laps only** or **Inputs only** for a smaller display. Place it in the top right, bottom right or bottom center.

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

### First person

1. Park the vehicle and press **F6**, or **Fn + F6** if the top row controls media. **First person pending** appears until the game acknowledges the request or the brief message expires. **First person on** confirms the game picked it up. No control is taken away while you drive.
2. Press **F6** again for the normal camera.
3. To enable it from the panel, press **F7 → 3**, highlight **First person** on the View page and, if it is off, press **Return → Esc**. Delete (⌫) on that row turns it off. **R** resets all controls, effects and timing too. To remove the feature entirely, quit and select **v0.1.7-F7-Race.noindex** in Builds.

The camera starts off at every launch. The cockpit build asks the game’s own camera selector for the view from the character’s eyes. The same switch applies on foot. Steering, acceleration and right-stick look keep their current mappings. No phone, zoom or special driving input is needed. The title controls transitions and can choose a different view for scripted scenes. Changing cameras can briefly darken the picture. Turn the setting off before a mission or cutscene if the view behaves unexpectedly.

**Pending** appears in the panel during the first second of a camera request. **Waiting** means the choice was made more than a second ago and the game’s camera code has not picked it up yet, as in a load or a scripted scene. **On** means the game has accepted the request. A phone view already active when you press F6 does not count. The game can still show another view of its own after that.

This local option requires native Metal and the exact supported Series 1.0.2.1 build. The loader checks compatibility at launch. **Unavailable** means the check failed or the camera module was disabled. Normal driving and the other View controls are still available. The camera changes only this session.

### Standard controller shortcuts

**Native view keys** is off by default. Turn it on and close F7. These shortcuts send one ordinary controller button to the first active pad while held, including when a physical controller normally takes over from the keyboard.

| Key | Button | Use |
| --- | --- | --- |
| U | D-pad up | Open the phone. |
| O | B | Back out of the phone. The button also has other in-game uses. |
| G | D-pad down | Hold to bring up the vehicle view controls where available. |
| N | View | Follow the title’s current View button assignment, normally the map. |
| T | Right-stick click | Look behind, or use with the left trigger for the game’s close inspection view on foot. |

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

The menu controls Metal display effects, GameInput and the native first-person camera. It cannot change money, health, wanted level, inventory, mission progress, time or weather. It cannot spawn vehicles, teleport the player, fly through walls or provide a free camera.

If the picture stops reaching the screen for two seconds, or one is lost, the panel closes and gives the controls back. Every choice stays as it was. Earlier builds cleared them all. Only if the menu itself cannot be drawn on pictures that keep coming, for two seconds with the game in front, does everything return to the launch profile, because nothing else could switch it off. Keep the packaged executable and its Metal bridge together. They must match.

If no panel appears, check the selected runtime, the Controls toggle and custom switches, then quit and relaunch the game. With the game focused, release all keys and try **Fn + F7** once. The panel requires native Metal. If a display effect cannot load, the panel marks it **Unavailable**. Use the launcher toggle to disable the shortcuts for the next session.
