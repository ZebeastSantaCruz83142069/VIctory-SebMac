# VIctory Launcher 1.1.9 (build 13)

**VIctory-SebMac v0.1.6** · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.6) · [Build the launcher](#build-the-launcher)

The [VIctory-SebMac v0.1.6 ZIP](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.6/VIctory-SebMac-v0.1.6-macOS-arm64.zip) contains the SwiftUI launcher for Apple silicon on macOS 26 or later, original artwork, instructions, checksums and matching source. You can open the app and explore profiles without game files.

**Play requires a local R7 Visual runtime.** Build it on your Mac with Rosetta 2 and Apple tooling. You also need your own compatible game files, an authorized local `bcpack-tables.bin` for packed textures and an idle Wine prefix for the first start. Check [which local inputs you need](../../docs/sebmac-setup.md#2-check-local-inputs) before starting a build.

## First launch

1. Download **VIctory-SebMac-v0.1.6-macOS-arm64.zip** and its [SHA-256 file](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.6/VIctory-SebMac-v0.1.6-macOS-arm64.zip.sha256) from the [v0.1.6 release](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.6). In the download folder, run `shasum -a 256 -c VIctory-SebMac-v0.1.6-macOS-arm64.zip.sha256`. Extract the ZIP once the check reports `OK`.
2. **If you already have a launcher, quit it and rename the new app to VIctory Launcher 1.1.9.app before moving it.** Move the new app into `~/Applications`. Keep both copies. Choosing **Replace** can delete your only [compatible texture tables](#upgrade-an-existing-installation). This build is ad hoc signed and has no Apple notarization. If macOS blocks it, you can [build the app locally](#build-the-launcher) from the reviewed source.
3. Complete **steps 1 and 2** of [Build R7 for v0.1.6](../../docs/sebmac-setup.md) for the Git checkout, local inputs and one-time seed. The **Setup guide** button on an empty Play or Builds page opens the same instructions. Staging requires a successful `sh tools/macos/build-stamped.sh` in that checkout. Run the following command once, skipping it if you already completed step 3 of the setup guide.

```sh
python3 -B tools/macos/pack-r7.py "$HOME/Skydive/VIctory-SebMac-1.0.0-R7-v0.1.6"
```

4. Open the new app in Finder. Check **About VIctory Launcher** for version **1.1.9** (build 13). Open **Builds → Refresh**, select **v0.1.6** with its short manifest ID and choose **Verify files**. The folder name keeps `1.0.0-R7` for compatibility. Running the packer without a destination stages a different runtime for the developer apps.
5. In **Launch options**, choose the folder containing `game_scarlett_master.exe` if it differs from the selected build’s default. New R7 builds use `~/Games/VIctory/game-view`. Under **Packed textures**, choose your local file or leave automatic lookup enabled if a [compatible file is already present](../../docs/sebmac-setup.md#packed-textures).
6. Close other Wine sessions and press **Play**. Leave at least 8 GiB free for caches and allow time for [shader preparation](#shaders-before-the-first-start).

## Upgrade an existing installation

**v0.1.6 follows V1.05. Earlier releases include v0.1.4 and v1.0.2, in that order from newest to oldest.** The launcher keeps a saved choice, then prefers the Installed folder, then the most recently packaged build. It does not compare version numbers. If the Play page shows an older selection, choose **Builds → Refresh**, select **v0.1.6** and use **Verify files**.

- **Back up important saves first.** Builds in this app share `~/Library/Application Support/VIctory-SebMac/1.0.0-R7/wineprefix-play`. Keep your existing play prefix, preferences, saves and caches. A working installation does not need a fresh seed.
- **Keep your compatible texture tables.** The app, source and packer omit `bcpack-tables.bin`. Automatic lookup checks the older app at `~/Applications/VIctory Launcher.app`, local R7 installations and `~/Library/Application Support/VIctory-SebMac/bcpack-tables.bin`. If your only file is in a renamed app or one under `/Applications`, keep that app and [select the file in place](../../docs/sebmac-setup.md#packed-textures). A manual choice stays active until you select **Use automatic lookup**.
- **Choose the runtime explicitly.** The launcher remembers the previous build by folder name. If that folder is missing, it falls back to the original **Installed** folder or the newest available build. For the v0.1.6 runtime changes, stage it in a fresh folder, select it in **Builds** and check the **Selected** badge. The original measured build is labeled **v1.00 · Visual**. To roll back, select and verify your previous build in the same list.
- **Keep your profile edits.** Switching builds leaves your current profile in place. To keep edits when switching profiles, choose **Profiles → Save as new…** first.
- **Keep staged runtimes private.** They contain local Wine and Apple dependencies. Verification detects accidental file changes relative to the runtime’s own manifest. Use only trusted builds.

## Shaders before the first start

**Preparing shaders** translates the game’s shaders. **Building shaders for this Mac** asks Metal to compile matching pipelines in advance. The second step needs a v0.1.4, V1.05 or v0.1.6 runtime. Older releases that reject `--listed` fall back to shader translation alone. Pipelines that cannot be prepared ahead of time may still cause pauses during loading or play.

- **Skip** continues to the game. **Cancel** stops this launch. Completed cache entries remain available. The next start retries unfinished preparation.
- After an upgrade, expect a preparation pass even with existing caches. Changes to the runtime, Metal bridge, Apple converter, macOS, game files, pipeline list or relevant settings may trigger another pass. Starting with V1.05, a missing or changed Metal segment from an earlier preparation triggers a retry. New segments saved during play do not invalidate the cache.
- The launcher seeds `pipelines/early-pipelines.txt` from `first-pipelines.txt`, a list of 4,615 hashes. It keeps valid recent entries first when repairing a short or damaged list. The runtime updates the list as you play. Which pipelines can be built depends on the local files.
- If preparation fails, the launcher warns you and can continue to the game. Check `prepare-shaders.log` beside `prepared.txt` in the build’s translation cache. For a new build the default is `~/Library/Caches/VIctory-SebMac/translated-dev-r7`. A failed or interrupted pass does not receive a completion marker. Missing game inputs, a failed runtime check or an unsafe save location stop the launch.

## Build the launcher

With Command Line Tools and the macOS 26 SDK, run these commands from the repository root. The first command creates an app in a fresh folder. The original illustration is optional and ships in the release app. To include it in a rebuild, set `VICTORY_LAUNCHER_ART` to the path of its `Contents/Resources/Causeway.jpg`.

```sh
bash launcher/app/build.sh target/launcher.noindex
bash launcher/app/build.sh test target/launcher.noindex
bash launcher/app/tests/start-script.sh "target/launcher.noindex/VIctory Launcher.app/Contents/MacOS/VIctoryLauncher" target/launcher.noindex/shell-fixture
```

## Running the checks

Run the test commands one at a time with Wine idle. The start script looks for other game sessions across the Mac, so a dry run in another test can appear to be a live session. Neither suite needs game data or real texture tables.

The Swift checks use an off-screen window and a temporary home. Optional test groups are `catalogue`, `start`, `page`, `session`, `save`, `update` and `click`. No test goes online. The shell checks need a fresh output folder. They use a synthetic runtime and translator to exercise first and repeat starts, changed inputs, local table lookup, save isolation, missing caches, incomplete pipeline builds, Skip and Cancel.

## Getting around in 1.1.9

- On **Play**, choose the active profile next to the Play button. **Quick settings** opens the exact control for output resolution, render resolution or frame generation. **Last session** opens the corresponding entry in the history, even during another run.
- The **2×** setting requests one generated frame per pair. **Real FPS** measures frames rendered by the game. **Displayed FPS** includes generated frames delivered to the display. **Sessions** uses medians of qualifying log samples and shows the slowest continuous 30 seconds when enough samples exist. The graph leaves gaps for missing data. These summaries can miss short stalls.
- Use **Profiles** to preview the changes in each of the six presets before applying one. Sidebar counts show differences from Standard. Follow a disabled control’s link to see what to change first.
- **Builds → Check for updates** asks GitHub for a release later than the one this launcher came with, from v0.1.6 on. It makes a public release request only when you press the button. It sends no profile, game files, paths, logs or saves. Drafts and prereleases are ignored. **Download** and **Release notes** open in your browser. Nothing is installed or replaced.
- With the v0.1.6 runtime, **Controls → Hide the mouse pointer** and **Launch options → Skip the studio intro** are on by default. **Effects → Reduce blur along cutscene bars** restores the previous workaround if the bars look soft. It can introduce glare in interiors.
- Press `⌘F` to search. Use the up and down arrows to select a match, Return to open it and Escape to clear the search. If no setting matches, Return looks for the term in **All switches**. Press `⌘1` to return to Play.
- **GitHub** opens the public project, **Setup guide** opens the tagged instructions and **Buy me a coffee** opens [the creator’s page](https://buymeacoffee.com/sebastianletamendi). Each opens in your browser only when clicked. The launcher never processes payments.
- The window supports 1040 × 700 points and up. The launcher respects the macOS Reduce Motion setting.

## How a start works

1. A profile stores changes from Standard and the player’s own lines. `Compose` turns these into runtime switches (`NAME=value` or `-NAME`) and keys for `settings.xml`. It omits inactive settings and picks the nearest compatible render size for the output. Play shows any adjustment. Standard applies the selected build’s defaults and ignores the older `render-size` file (`VICTORY_PLAYER_OPTIONS=0`).
2. If automatic backups are enabled and the saves changed, the launcher backs them up.
3. `start.sh BUILD OPTIONS GAME_SETTINGS` validates options, required files, executable permissions and the checksums in `RELEASE.sha256`. It loads `tools/macos/zver-r7.sh`, applies the options and validates local inputs. It takes the Wine lock, checks for active sessions and checks disk space and the play prefix.
4. When preparation is due, the launcher runs `victory.exe translate --cache --pipelines --listed` on the top-level `.exe`, `.dll` and `.rpf` files with the game’s launch settings. It retries with `translate --cache` if an older runtime rejects `--listed`. Skip sends `USR1` to stop preparation.
5. With the game closed and the lock held, `--game-settings` updates `settings.xml` in the play prefix. It remembers the original value of each changed key and restores it when no longer requested, unless the player or game changed it in the meantime.
6. The build’s `forjavi-play.sh` starts the game. Closing the launcher leaves the game running. A launcher opened later can find it again.
7. After an early error, Play reports whether the log contained gameplay samples and how many settings changed. **Start once with the tested settings** can retry without those changes while preserving the profile. If it fails again, check **Builds → Verify files** and the log in **Sessions**.

## Rules

- The launcher labels untried settings. Add a value to `Setting.tried` only after a run using it.
- The display controls cap render size at 1280 × 720 and output at 1920 × 1080 to stay within the Series S picture buffer limits.
- Profile settings and custom lines cannot redirect saves or caches. `OwnLine.kept` and `start.sh` enforce the same exclusions. Use **Launch options** for game and texture table paths.
- A restore takes the same lock as a launch. The app checks for an interrupted restore on opening, on visiting **Saves** and before backups, restores and starts. It completes or rolls back any interrupted restore.
- Backups include `saves` and `storage`. Restore replaces only `saves`. The app removes older automatic backups beyond the selected limit. Manual backups go to the Trash only at the player’s request.
- Tests use `VICTORY_LAUNCHER_HOME` to point the launcher at an isolated home containing copies of builds, saves, logs and caches.

## What it writes

The app uses `~/Library/Application Support/VIctory-SebMac/Launcher` for the following files.

| Files | Purpose |
| --- | --- |
| `profiles/`, `current.json`, `preferences.json` | Saved profiles, active settings, selected build and local file choices |
| `save-backups/` | Local backups |
| `run/`, `starts.json`, `sessions.json` | Last launch options and output, start records and log summaries |
| `game-settings.json`, `game-settings-before/` | Tracked settings and originals of `settings.xml` |

The app also writes settings and restored saves in the play prefix, a session lock, local shader and Metal caches, preparation logs and the selected build’s `runs` folder. Logs can contain private paths. Review them before sharing.

## Command line

| Option | Purpose |
| --- | --- |
| `--print-options PROFILE.json` | Show what a start with this profile would use |
| `--game-settings WANTED SETTINGS.XML MEMORY.json` | Update settings while the game is closed, called by `start.sh` |
| `--snapshot DIR [page …]` | Render pages off-screen at 1180 × 780 points by default. Set `SNAPSHOT_WIDTH` and `SNAPSHOT_HEIGHT` to check other sizes |
| `--play PROFILE.json` | Test Play with `VICTORY_LAUNCHER_HOME`. Print states and the foreground app. Send `USR1` to stop |
| `--restore BACKUP` | Test Restore by backup folder name with `VICTORY_LAUNCHER_HOME` |
| `--presets DIR` | Write every preset to a file for tests |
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
