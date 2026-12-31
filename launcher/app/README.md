# VIctory Launcher 1.1.15 (build 19)

**VIctory-SebMac v0.2.3** · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.3) · [Build the launcher](#build-the-launcher)

The [VIctory-SebMac v0.2.3 ZIP](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.3/VIctory-SebMac-v0.2.3-macOS-arm64.zip) contains the SwiftUI launcher for Apple silicon on macOS 26 or later, instructions, checksums and matching source. You can open the app and explore profiles without game files.

**Play requires a local R7 Visual runtime.** Build it on your Mac with Rosetta 2 and Apple tooling. You also need your own compatible game files, an authorized local `bcpack-tables.bin` for packed textures and an idle Wine prefix for the first start. Check [which local inputs you need](../../docs/sebmac-setup.md#2-check-local-inputs) before starting a build.

## First launch

1. Download [VIctory-SebMac-v0.2.3-macOS-arm64.zip](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.3/VIctory-SebMac-v0.2.3-macOS-arm64.zip) and its [SHA-256 file](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.3/VIctory-SebMac-v0.2.3-macOS-arm64.zip.sha256) from the [v0.2.3 release](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.3). In the download folder, run `shasum -a 256 -c VIctory-SebMac-v0.2.3-macOS-arm64.zip.sha256`. Extract the ZIP once the check reports `OK`.
2. **If you already have a launcher, quit it and rename the new app to VIctory Launcher 1.1.15.app before moving it.** Move the new app into `~/Applications`. Keep both copies. Choosing **Replace** can delete your only [compatible texture tables](#upgrade-an-existing-installation). This build is ad hoc signed and has no Apple notarization. If macOS blocks it, you can [build the app locally](#build-the-launcher) from the reviewed source.
3. Complete **steps 1 and 2** of [Build R7 for v0.2.3](../../docs/sebmac-setup.md) for the Git checkout, local inputs and one-time seed. The **Setup guide** button on an empty Play or Builds page opens the same instructions. Staging requires a successful `sh tools/macos/build-stamped.sh` in that checkout. Run the following command once, skipping it if you already completed step 3 of the setup guide.

```sh
python3 -B tools/macos/pack-r7.py "$HOME/Skydive/VIctory-SebMac-1.0.0-R7-v0.2.3"
```

4. Open the new app in Finder. Check **About VIctory Launcher** for version **1.1.15** (build 19). Open **Builds → Refresh**, select **v0.2.3** with its short manifest ID and choose **Verify files**. The folder name keeps `1.0.0-R7` for compatibility. Running the packer without a destination stages a different runtime for the developer apps.
5. In **Launch options**, choose the folder containing `game_scarlett_master.exe` if it differs from the selected build’s default. New R7 builds use `~/Games/VIctory/game-view`. Under **Packed textures**, choose your local file or leave automatic lookup enabled if a [compatible file is already present](../../docs/sebmac-setup.md#packed-textures).
6. Close other Wine sessions and press **Play**. Leave at least 8 GiB free for caches and allow time for [shader preparation](#shaders-before-the-first-start).

## Upgrade an existing installation

**v0.2.3 follows v0.2.2.** Earlier builds include v0.2.0, v0.1.9, v0.1.8, v0.1.7, v0.1.6, V1.05, v0.1.4 and v1.0.2, newest first. Find the stable release under **Builds → Check for updates** or download it from GitHub.

- **Back up important saves first.** Builds in this app share `~/Library/Application Support/VIctory-SebMac/1.0.0-R7/wineprefix-play`. Keep your existing play prefix, preferences, saves and caches. A working installation does not need a fresh seed.
- **Keep your compatible texture tables.** The app, source and packer omit `bcpack-tables.bin`. Automatic lookup checks the older app at `~/Applications/VIctory Launcher.app`, local R7 installations and `~/Library/Application Support/VIctory-SebMac/bcpack-tables.bin`. If your only file is in a renamed app or one under `/Applications`, keep that app and [select the file in place](../../docs/sebmac-setup.md#packed-textures). A manual choice stays active until you select **Use automatic lookup**.
- **Choose the runtime explicitly.** The launcher remembers the previous build by folder name. If that folder is missing, it prefers the original **Installed** folder, then the most recently packaged build with a version suffix. Choose custom folders manually. For the [v0.2.3 changes](../../docs/changes-v0.2.3.md), stage the matching runtime in a fresh folder, select it in **Builds** and check the **Selected** badge. The original measured build is labeled **v1.00 · Visual**.
- **Roll back to v0.2.2.** Quit the game, open **Builds → Refresh**, select **v0.2.2** and choose **Verify files**. If you need to rebuild it, follow the [v0.2.2 setup guide](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v0.2.2/docs/sebmac-setup.md) in a separate checkout. Switching runtimes keeps your current saves. Keep using Launcher 1.1.15 for rollback. It keeps all 4,705 entries for v0.2.0 and later and filters one incompatible entry when preparing earlier supported releases. Allow time for a fresh preparation the first time you switch back.
- **Keep your profile edits.** Switching builds leaves your current profile in place. To keep edits when switching profiles, choose **Profiles → Save as new…** first.
- **Keep staged runtimes private.** They contain local Wine and Apple dependencies. Verification detects accidental file changes relative to the runtime’s own manifest. Use only trusted builds.

## Shaders before the first start

**Preparing shaders** translates the game’s shaders. **Building shaders for this Mac** asks Metal to compile matching pipelines in advance. The second step needs a v0.1.4, V1.05, v0.1.6, v0.1.7, v0.1.8, v0.1.9, v0.2.0, v0.2.2 or v0.2.3 runtime. Older releases that reject `--listed` fall back to shader translation alone. Pipelines that cannot be prepared ahead of time may still cause pauses during loading or play.

- **Skip** continues to the game. **Cancel** stops this launch. Completed cache entries remain available. The next start retries unfinished preparation.
- After an upgrade, expect a preparation pass even with existing caches. Changes to the runtime, Metal bridge, Apple converter, macOS, game files, pipeline list or relevant settings may trigger another pass. Starting with V1.05, a missing or changed Metal segment from an earlier preparation triggers a retry. New segments saved during play do not invalidate the cache.
- For v0.2.0, v0.2.2 and v0.2.3 the launcher seeds `pipelines/early-pipelines.txt` with 4,705 initial entries from `first-pipelines.txt`. When preparing earlier supported R7 builds it omits one entry that depends on the v0.2.2 blend fix. It keeps valid recent entries first when repairing a short or damaged list. The runtime updates the list as you play. Which pipelines can be built depends on the local files.
- If preparation fails, the launcher warns you and can continue to the game. Check `prepare-shaders.log` beside `prepared.txt` in the build’s translation cache. For a new build the default is `~/Library/Caches/VIctory-SebMac/translated-dev-r7`. A failed or interrupted pass does not receive a completion marker. Missing game inputs, a failed runtime check or an unsafe save location stop the launch.

## Build the launcher

With Command Line Tools and the macOS 26 SDK, run these commands from the repository root. The first command creates an app in a fresh folder. To reuse the optional original illustration from a launcher that includes it, set `VICTORY_LAUNCHER_ART` to the path of that app’s `Contents/Resources/Causeway.jpg`.

```sh
bash launcher/app/build.sh target/launcher.noindex
bash launcher/app/build.sh test target/launcher.noindex
bash launcher/app/tests/start-script.sh "target/launcher.noindex/VIctory Launcher.app/Contents/MacOS/VIctoryLauncher" target/launcher.noindex/shell-fixture
```

## Running the checks

Run the test commands one at a time with Wine idle. The start script looks for other game sessions across the Mac, so a dry run in another test can appear to be a live session. Neither suite needs game data or real texture tables.

The Swift checks use an off-screen window and a temporary home. Optional test groups are `catalogue`, `start`, `page`, `session`, `save`, `update` and `click`. No test goes online. The shell checks need a fresh output folder. They use a synthetic runtime and translator to exercise first and repeat starts, changed inputs, local table lookup, save isolation, missing caches, incomplete pipeline builds, Skip and Cancel.

## Presets for your Mac

In **Profiles**, click **Use** under **Chip presets** or **Memory presets**. You can combine one of each in either order. For example, choosing Max chip and 32 GB memory selects **Max · 32 GB**. Choose **Stop using** to remove one part. A picture preset or a custom profile replaces both. Choose **Save as new…** to keep a custom combination.

**Suggested** looks for an exact chip name before considering generic Pro or Max. A saved Pro or Max stays selected even when a more specific choice exists. Suggestions never change your settings automatically. The launcher uses the highest memory tier that fits the installed capacity. Base M1 and M2 suggestions require at least 16 GB. Unknown chips get no chip suggestion. Below 16 GB the launcher leaves the memory suggestion blank.

| Preset | Suggested for | Effect |
| --- | --- | --- |
| Pro chip | Other Apple M-series Pro | 1024 × 576 render, reduced distant detail, grass and effects, simpler shadows and reflections. The image is softer. |
| Max chip | Other Apple M-series Max or Ultra | 1280 × 720 render and standard draw distance. Disables smoke shadows and lowers water reflections to 256 × 128. |
| M1 | Base Apple M1 with at least 16 GB | 960 × 540 with coarser corner shading, smaller reflections and smoke shadows off. |
| M2 | Base Apple M2 with at least 16 GB | 1024 × 576 with smaller reflections and smoke shadows off. |
| M1 Pro | Apple M1 Pro | 1024 × 576, grass distance 0.6, coarser corner shading, smoke shadows off and 256 × 128 water reflections. |
| M2 Pro | Apple M2 Pro | 1152 × 648, smoke shadows off and 256 × 128 water reflections. Keeps standard grass and corner shading. |
| M1 Max | Apple M1 Max | 1280 × 720 with smoke shadows off and standard 512 × 256 reflections. |
| M2 Max | Apple M2 Max | 1280 × 720 with 8× anisotropic filtering for roads. Extra filtering may cost GPU time. |
| M3 Max | Apple M3 Max | Experimental 1440p presentation and contact rays, with 8× anisotropic filtering. |
| M4 Max | Apple M4 Max | The same optional passes with 16× filtering. |
| M5 Max | Apple M5 Max | The same passes and 16× filtering, with 1024 × 512 water reflections. |
| 16 GB memory | 16–31 GB | 512 MiB retained textures, no unpacked-file cache, disk-backed shaders and compact graphics buffers. |
| 32 GB memory | 32–63 GB | 2 GiB retained textures and 256 MiB of unpacked files. |
| 64 GB memory | 64 GB or more | Up to 8 GiB of retained textures and 2 GiB of unpacked files. |

For **M2 Pro · 16 GB**, choose **M2 Pro** and then **16 GB memory**. Check both selections. A chip choice alone keeps the Standard cache budgets. **Automatic** under Graphics memory budget uses a 7.2 GB threshold for releasing empty graphics heaps on a detected 16 GB Mac. Cache sizes are limits for specific caches. They do not cap total process memory. Smaller caches can increase reloading. **16 GB is experimental** and may require memory compression or swap. [Earlier machines](../../docs/TESTED-ON.md) reported poor performance under memory pressure. These profiles are starting points. The seven named Pro and Max settings preserve the standard vehicle, texture and draw distances. The Pro choices render fewer pixels, which can soften fine details. All seven keep the game’s 1920 × 1080 output and UI buffers.

**M3 Max, M4 Max and M5 Max** request two experimental features. Start with Standard for comparison. Change one setting at a time and use the same route.

- **Display → 1440p and higher upscaling** filters the 1080p scene before the separate HUD. Select **Smooth scaling** and **1920 × 1080** output. The fitted picture must be at least 2560 × 1440. A smaller window or the **Pixel art** lens bypasses the filter. The display mode stays the same. On M1 Max, this option starts off. Use **Standard** to keep smoke and dust shadows.
- **Ray-traced contact shading** uses short Metal rays against a mesh built from the visible depth image. Only nearby surfaces can add contact shade. Hidden objects and off-screen geometry cannot contribute. It requires a compatible GPU, Series S, current depth data and **Light from walls and ground → Worked out from the picture**. R7 bypasses it on M1 and M2. It does not enable full-scene ray tracing.

The launcher enables these two switches for v0.1.7, v0.1.8, v0.1.9, v0.2.0, v0.2.2 and v0.2.3 runtimes that declare support. It omits them on older builds without changing your saved settings. Compatible filtering and water settings still apply. Either effect may reduce frame rate. On moving edges, check for shimmer or incorrect shading as surfaces appear. Return to Standard to compare. The frame-delivery and menu features are independent of these choices.

Hardware evidence here is limited to a 64 GB M1 Max. Base M1 and M2, M1 Pro, M2 Pro, M2 through M5 Max, Ultra and lower memory configurations have no hardware validation for this release. An 8 GB machine falls below every memory tier. The base M1 and M2 presets prioritize a lighter workload. Both soften the picture and preserve Standard draw distance, texture settings and sound. **More frames** is a separate, softer picture option. It replaces a hardware pair. For a custom combination, set the memory tier first, change **Render resolution** in Display and save a new profile. See [earlier v0.1.7 preset measurements](../../docs/benchmarks-v0.1.7.md#memory-of-the-presets).

**Texture checks.** R7 v0.2.3 enables `VICTORY_METAL_SMALL_LOOKS=shared` by default. Small textures updated by the CPU share the usual 64 rotating checks per frame with larger textures. R7 compares every byte of a small texture on its turn and checks it again when it comes back into use. This helps catch stale colors when a texture is reused. If an older profile overrides this setting, remove that line in **All switches** to use the new default.

## Victory-SebMac Mod Menu

Choose R7 v0.2.3 in **Builds** and leave **Controls → In-game overlay → Victory-SebMac Mod Menu** on. With the game in front, park and press **F6** to switch views. Press **F7** to open the panel. Hold **Fn** too if the keys control media. Use **1–5** to change pages or use the controller after opening the panel. **Esc** closes it. The game keeps running and choices last for the session. The v0.1.7 runtime retains its original menu. See [controls, effects and camera requirements](../../docs/mod-menu.md).

## Getting around in 1.1.15

- On **Play**, choose the active profile next to the Play button. **Quick settings** opens the exact control for output resolution, render resolution or frame generation. **Last session** opens the corresponding entry in the history, even during another run.
- The **2×** setting requests one generated frame per pair. **Real FPS** measures frames rendered by the game. **Displayed FPS** includes generated frames delivered to the display. **Sessions** uses medians of qualifying log samples and shows the slowest continuous 30 seconds when enough samples exist. The graph leaves gaps for missing data. These summaries can miss short stalls.
- Use **Profiles** to preview the changes in each preset before applying one. [Chip and memory presets](#presets-for-your-mac) can be paired. Sidebar counts show differences from Standard. Follow a disabled control’s link to see what to change first.
- **Builds → Check for updates** asks GitHub for a release later than the one this launcher came with, starting with v0.1.6. It makes a public release request only when you press the button. It sends no profile, game files, paths, logs or saves. Drafts and prereleases are ignored. **Download** and **Release notes** open in your browser. Nothing is installed or replaced.
- With v0.1.6 and later, **Controls → Hide the mouse pointer** and **Launch options → Skip the studio intro** are on by default. **Effects → Reduce blur along cutscene bars** restores the previous workaround if the bars look soft. It can introduce glare in interiors.
- Press `⌘F` to search. Use the up and down arrows to select a match, Return to open it and Escape to clear the search. If no setting matches, Return looks for the term in **All switches**. Press `⌘1` to return to Play.
- **GitHub** opens the public project, **Setup guide** opens the tagged instructions and **Buy me a coffee** opens [the creator’s page](https://buymeacoffee.com/sebastianletamendi). Each opens in your browser only when clicked. The launcher never processes payments.
- The window supports 1040 × 700 points and up. The launcher respects the macOS Reduce Motion setting.

## How a start works

1. A profile stores changes from Standard and the player’s own lines. `Compose` turns these into runtime switches (`NAME=value` or `-NAME`) and keys for `settings.xml`. It omits inactive settings and picks the nearest compatible render size for the output. Play shows any adjustment. Standard applies the selected build’s defaults and ignores the older `render-size` file (`VICTORY_PLAYER_OPTIONS=0`).
2. The bundled start script reserves the session, checks for active Wine processes and confirms its identity to the launcher. This happens before the launcher writes start files or makes an automatic backup. A preview uses a temporary folder under the same session guard. Competing requests leave the active session alone.
3. If automatic backups are enabled and saves have changed, the launcher makes a backup. It writes options and tells the waiting script to proceed. Closing the launcher before this point cancels the request. The script checks required files, executable permissions, `RELEASE.sha256`, local inputs, available space and the play prefix.
4. When preparation is due, the launcher runs `victory.exe translate --cache --pipelines --listed` on the top-level `.exe`, `.dll` and `.rpf` files with the game’s launch settings. It retries with `translate --cache` if an older runtime rejects `--listed`. **Skip** asks the current session to stop preparing shaders.
5. With the game closed and the lock held, `--game-settings` updates `settings.xml` in the play prefix. It remembers the original value of each changed key and restores it when no longer requested, unless the player or game changed it in the meantime.
6. The build’s `forjavi-play.sh` starts the game. Closing the launcher leaves the game running. A launcher opened later can find it again.
7. After an early error, Play reports whether the log contained gameplay samples and how many settings changed. **Start once with the tested settings** can retry without those changes while preserving the profile. If it fails again, check **Builds → Verify files** and the log in **Sessions**.

## Rules

- The launcher labels untried settings. Add a value to `Setting.tried` only after a run using it.
- The display controls cap render size at 1280 × 720 and output at 1920 × 1080 to stay within the Series S picture buffer limits. When you override the render size in **All switches**, the launcher adjusts the lighting grid to the size the loader accepts. For example, 1024 × 576 uses a 32 × 18 grid. A size takes precedence over a scale. An explicit grid setting or unset takes precedence over the automatic choice.
- Profile settings and custom lines cannot redirect saves or caches. `OwnLine.kept` and `start.sh` enforce the same exclusions. Use **Launch options** for game and texture table paths.
- A restore takes the same lock as a launch. The app checks for an interrupted restore on opening, on visiting **Saves** and before backups, restores and starts. If the two folders cannot be reconciled safely, the launcher preserves them and blocks launch. Keep the game closed and retain both copies for recovery.
- Keep older launchers closed during upgrades and restores. A reopened launcher can observe an older game session. It only sends **Stop** or **Skip** when it can confirm ownership. A leftover game lock can indicate that Wine is still running. A process number alone cannot establish that it is safe to clear.
- Backups include `saves` and `storage`. Restore replaces only `saves`. The app removes older automatic backups beyond the selected limit. Manual backups go to the Trash only at the player’s request.
- Tests use `VICTORY_LAUNCHER_HOME` to point the launcher at an isolated home containing copies of builds, saves, logs and caches.

## What it writes

The app uses `~/Library/Application Support/VIctory-SebMac/Launcher` for the following files.

| Files | Purpose |
| --- | --- |
| `profiles/`, `current.json`, `preferences.json` | Saved profiles, active settings, selected build and local file choices |
| `save-backups/` | Local backups |
| `run-v017/`, `starts.json`, `sessions.json` | Last launch options and output, start records and log summaries. Older launchers use `run/`. |
| `game-settings.json`, `game-settings-before/` | Tracked settings and originals of `settings.xml` |

The app also writes settings and restored saves in the play prefix, a session lock, local shader and Metal caches, preparation logs and the selected build’s `runs` folder. Logs can contain private paths. Review them before sharing.

## Command line

| Option | Purpose |
| --- | --- |
| `--print-options PROFILE.json [BUILD_DIR]` | Show the proposed switches and game settings. Give a build directory to apply its feature checks without changing the selection. |
| `--game-settings WANTED SETTINGS.XML MEMORY.json` | Update settings while the game is closed, called by `start.sh` |
| `--snapshot DIR [page …]` | Render pages off-screen at 1180 × 780 points by default. Set `SNAPSHOT_WIDTH` and `SNAPSHOT_HEIGHT` to check other sizes |
| `--play PROFILE.json` | Test Play with `VICTORY_LAUNCHER_HOME`. Print states and the foreground app. Send `USR1` to stop |
| `--restore BACKUP` | Test Restore by backup folder name with `VICTORY_LAUNCHER_HOME` |
| `--presets DIR` | Write each individual preset to a file for tests |
| `--all-presets DIR` | Include the 27 chip and memory combinations alongside the individual presets |
| `--icon DIR` | Generate icon sizes for `build.sh` |

With `VICTORY_LAUNCHER_HOME` set, the window also accepts `USR1` for Stop. Setting `VICTORY_LAUNCHER_PLAY=1` in this mode presses Play when the window opens.

## Files

| Source | Purpose |
| --- | --- |
| `Core.swift`, `Main.swift` | Paths, settings, profile types, app state, custom lines, window, menus and command line |
| `Catalogue.swift`, `Compose.swift`, `Presets.swift` | Settings, option generation and presets |
| `Runner.swift`, `GameSettings.swift`, `Resources/start.sh` | Launch, monitor, stop and manage game settings |
| `Saves.swift`, `ProfileStore.swift`, `Builds.swift`, `Sessions.swift` | Backups, profiles, builds and session history |
| `Updates.swift` | The check for a newer release on GitHub |
| `Switches.swift`, `Resources/switches.json` | Switch catalogue generated by `tests/make-switches.py` |
| `Theme.swift`, `RootView.swift`, `Look*.swift`, `*Page.swift`, `Icon.swift` | SwiftUI pages, controls, sidebar mark and Dock icon |
| `VICTORY_LAUNCHER_ART` | Optional original illustration on Play when ready |
