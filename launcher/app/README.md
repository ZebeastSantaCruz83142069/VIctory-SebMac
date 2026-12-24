# VIctory Launcher 1.1.5 (build 9)

The [VIctory-SebMac v1.0.2 ZIP](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v1.0.2/VIctory-SebMac-v1.0.2-macOS-arm64.zip) includes this native SwiftUI app for macOS 26 or later on Apple silicon, its artwork, setup guide, checksums and matching source. The app opens on its own and reuses existing R7 build and save locations. Play needs a separate local build of the experimental R7 Visual runtime, Rosetta 2 and the inputs below.

The [M1 Max manual run](../../docs/BENCHMARKS-M1MAX.md) with v1.00 averaged 14.56 rendered and 28.55 displayed FPS with 2× frame generation. The automated drive logged a GPU error.

## First launch

1. Download **VIctory-SebMac-v1.0.2-macOS-arm64.zip** and its SHA-256 file from [GitHub Releases](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v1.0.2). In the download folder, run `shasum -a 256 -c VIctory-SebMac-v1.0.2-macOS-arm64.zip.sha256`. Once it reports OK, extract the ZIP. Keep a copy of any existing launcher and move **VIctory Launcher.app** into your user Applications folder.
2. This build is ad hoc signed and has no Apple notarization. If macOS blocks it, you can build the app locally from the reviewed source below.
3. If you already have a compatible build under `~/Skydive`, open **Builds**, select it and choose **Verify files**. Existing preferences take priority. The original measured build appears as **v1.00 · Visual**. Locally rebuilt runtimes have their own manifest IDs.
4. For a fresh runtime, follow steps 1 and 2 of [Building R7](../../docs/sebmac-setup.md) in a clean checkout of tag `v1.0.2`. Use your own compatible files, Apple tooling and a separate seed prefix. The BCPack tables come with the launcher and the source. Then stage a new folder from the checkout root.

```sh
mkdir -p "$HOME/Skydive"
python3 -B tools/macos/pack-r7.py "$HOME/Skydive/VIctory-SebMac-1.0.0-R7-v1.0.2"
```

The packer refuses to replace a folder. Keep its output private. Open **Builds → Refresh**, select the new build and verify its files. Use **Launch options** to choose another game folder. The launcher uses the selected build’s own default when no override is set. It keeps its play prefix in `~/Library/Application Support/VIctory-SebMac/1.0.0-R7/wineprefix-play`. Builds in this launcher share that prefix. Back up important saves before switching versions.

## Shaders before the first start

The first time you press Play, the launcher prepares the game’s shaders before the game starts. The Play page shows how far it is. There are two steps:

1. **Preparing shaders.** The runtime translates the game’s shaders. Up to v1.00 the game did this while you played and stood still for the slow ones.
2. **Building shaders for this Mac.** Metal’s compiler builds the pipelines that earlier sessions used, so the game finds them done. This needs a runtime built from source after v1.0.2. An older runtime builds them while the game loads, and the first world can then stand still for 15 seconds at a time.

- **Skip** starts the game right away. It may stutter while it builds the rest, and the next start continues where this one stopped. **Cancel** calls the start off and keeps what is done.
- Once both steps have finished, they run again only when the runtime build, macOS, the game’s shader files or a setting that can change shaders is different, or when a cache was emptied. What is still in the cache is not made again: when everything was there, both steps together took 27 seconds.
- On the M1 Max the first step needed 97 to 134 seconds for 25,770 shaders, which take 897 MB on the disk. The second needed 177 to 189 seconds for 3,200 pipelines, which take 803 MB. A changed effect such as the vignette needs a set of its own shaders: about the same time and space again for the first step. Other Macs are unmeasured, and slower ones need longer.
- `first-pipelines.txt` says which pipelines to build. It lists 4,615 that earlier sessions used, the ones the first world needs at its top. Its lines are hashes and hold nothing of the game. The game’s files describe 3,200 of them completely enough to build them ahead. The game makes the others while it loads. The runtime then keeps the list up to date by itself.
- With every cache empty, macOS’s own Metal cache included, both steps ran twice. In three first starts after them the picture stopped once each, for about 2 seconds. With the runtime of v1.0.2 it stopped four times, for up to 15.1 seconds and 46.9 seconds in all, and was still frozen when that test ended after 97 seconds. The figures published with v1.0.1 (three freezes, 18.9 seconds) were too good, because macOS’s own Metal cache was not empty on that Mac. All of this is from one M1 Max with other apps open.
- If something goes wrong, the game starts anyway and the launcher says so. The details are in `prepare-shaders.log` in the build’s folder for translated shaders, `~/Library/Caches/VIctory-SebMac/translated-…`.

## Build the launcher

With Command Line Tools and the macOS 26 SDK, run these commands at the repository root. The first command builds a self-contained launcher app in a fresh folder. The optional original illustration is in the release app only. To include it in a rebuild, set `VICTORY_LAUNCHER_ART` to the path of its `Contents/Resources/Causeway.jpg`.

```sh
bash launcher/app/build.sh target/launcher
bash launcher/app/build.sh test target/launcher
bash launcher/app/tests/start-script.sh "target/launcher/VIctory Launcher.app/Contents/MacOS/VIctoryLauncher" target/launcher/shell-fixture
```

The Swift checks use an off-screen window and a temporary home. The shell checks use an empty output folder and a synthetic build. Run them one at a time with Wine idle. Neither suite needs game data. The shell checks also cover the shader step with a stand-in translator: a first and a repeated start, changed settings and game files, an emptied cache, a failed pass, Skip and Cancel. The optional Swift test groups are `catalogue`, `start`, `page`, `session`, `save` and `click`.

## Getting around in 1.1.5

- On Play, choose the active profile next to the Play button. Quick settings opens the exact control for output resolution, render resolution or frame generation. Last session opens the corresponding session in the history, even during another run.
- The 2× setting requests one generated frame per pair. Real FPS measures frames rendered by the game. Displayed FPS includes generated frames that reached the screen. Sessions includes the slowest 30 seconds and a graph of real FPS. The graph leaves gaps where the log has no continuous samples.
- Select Refresh in Builds after adding a new R7 folder. New packages without built-in notes use the folder suffix or a short manifest ID to distinguish builds from the same day. If the launcher can’t find a build, select Check builds to open the list and scan again.
- Use Profiles to preview the changes in each of the six presets before applying one. Sidebar counts show where your active settings differ from Standard. If a control depends on another setting, follow its link to see what to change first.
- Press `⌘F` to search. Use the up and down arrows to select a match, Return to open it and Escape to clear the search. If no setting matches, Return looks for the term in All switches. Press `⌘1` to return to Play.
- **GitHub** opens the public project. **Buy me a coffee** opens [the creator’s page](https://buymeacoffee.com/sebastianletamendi) in your default browser. Both links open only when clicked. The launcher never processes payments.
- The window supports 1040 × 700 points and up. The launcher respects the macOS Reduce Motion setting.

## How a start works

1. A profile holds only what differs from the standard: setting id and value, and the player's own lines.
2. `Compose` turns it into two lists: switches of the layer (`NAME=value`, or `-NAME` to take one away) and keys of the game's own `settings.xml`. A setting that cannot act now is left out, and a picture size that does not fit the output is replaced by the nearest one. The Play page says so.
3. If the player wants it, the saves are backed up when they changed since the last backup.
4. `start.sh BUILD OPTIONS GAME_SETTINGS` checks the options and every file of the build against its `RELEASE.sha256`, reads the build's own profile (`tools/macos/zver-r7.sh`) and puts the options on top. Then it takes the lock, makes sure that no Wine and no game runs, and checks the free disk space and the folder the game plays in.
5. If the build has not prepared the shaders for these switches yet, it runs `victory.exe translate --cache --pipelines --listed` on the `.exe`, `.dll` and `.rpf` files beside the game’s program, with the surroundings the game would get: a translation only fits the switches it was made with. That translates the shaders and then builds the pipelines listed in the cache’s `pipelines/early-pipelines.txt`. A cache without that list gets the launcher’s own before. A runtime up to v1.0.2 does not know `--listed` and is run again with `translate --cache` alone. Skip sends the script the signal USR1, which ends this step alone. `prepared.txt` in the cache says what was prepared. A pass that failed or was cut off is not noted there, so the next start goes on with it.
6. Just before the game starts it calls the app back (`--game-settings`), which edits `settings.xml` in the play prefix. It remembers the original of each key it changes, and puts it back when the key is no longer wanted. A key that the game or the player changed since stays as it is.
7. It hands over to the build's `forjavi-play.sh`. The script and the game do not belong to the app: closing the launcher does not end them, and a launcher opened later finds them again.

8. If the game ends itself, the page Play says whether that was while loading (`Sessions.read` finds no picture of the world in the log) and how many settings were changed. "Start once with the tested settings" then starts it without them; the player's profile stays as it is.

With the profile Standard no switch is changed. The start is then the same as the old launcher's, except that the shaders are prepared first and the file `render-size` is not read (`VICTORY_PLAYER_OPTIONS=0`).

## Rules

- The standard of a setting is the value the build was tested with. A value nobody tried in the game says so in the launcher (`Setting.tried`). Add a value there only after a run showed it.
- No 3D picture above 1280x720 is offered: as a Series S the game keeps a fixed 1,277 MiB for its picture buffers, and at 1600x900 it stopped itself while loading, twice of two starts. The outputs 2560x1440 (it stopped the same way in a second area, one of one start) and 3840x2160 are left out too.
- Saves and caches cannot be redirected by a setting or an own line (`OwnLine.kept`; `start.sh` refuses the same names). Choose the game folder in Launch options.
- Nothing is started, stopped or restored without a click. The one exception: a restore that was cut off, by a power cut for example, is finished or taken back when the launcher opens, when the page Saves opens, and before every backup, restore and start.
- Save backups are clones in the launcher's own folder. Automatic ones beyond the chosen number are removed; the player's own go to the Trash, and only by hand.
- A restore holds the same lock as a start of the game. A lock of somebody else is never touched.
- Tests set `VICTORY_LAUNCHER_HOME` to a folder of copies. The launcher then takes that folder for the home folder and looks for saves, builds, logs and caches only there.

## Running the checks

Run the two test commands in sequence. The start script checks for other game sessions across the Mac. A dry run in one test can look like an active session to another test even if they have separate home folders.

## What it writes

In `~/Library/Application Support/VIctory-SebMac/Launcher`: `profiles/`, `current.json` (what the next start uses), `preferences.json`, `save-backups/`, `run/` (options and output of the last start), `starts.json`, `sessions.json` (what was read from the logs), `game-settings.json` and `game-settings-before/` (originals of `settings.xml`). Outside of it: `settings.xml` in the play prefix, `saves` in a restore, the lock, the translated shaders with `prepared.txt` and `prepare-shaders.log` beside them, and the folder `runs` of a build that has none.

## Command line

| | |
|---|---|
| `--print-options PROFILE.json` | what a start with this profile is given |
| `--game-settings WANTED SETTINGS.XML MEMORY.json` | used by `start.sh` with the game closed |
| `--snapshot DIR [page …]` | render pages without a visible window at 1180 × 780 points by default. Use `SNAPSHOT_WIDTH` and `SNAPSHOT_HEIGHT` to check other sizes |
| `--play PROFILE.json` | does what the Play button does, prints each state and which program is in front, and stops the game on the signal USR1 as the Stop button does; only with `VICTORY_LAUNCHER_HOME`, for tests |
| `--restore BACKUP` | does what "Restore" on the page Saves does with the backup of that folder name; only with `VICTORY_LAUNCHER_HOME`, for tests |
| `--presets DIR` | every preset as a file, for tests that start the game with it |
| `--icon DIR` | the icon in all sizes, used by `build.sh` |

With `VICTORY_LAUNCHER_HOME` the window too takes USR1 for its Stop button, and `VICTORY_LAUNCHER_PLAY=1` presses Play as soon as it is there.

## Files

| | |
|---|---|
| `Core.swift`, `Main.swift` | places, setting and profile types, the app's state, rules for own lines; the window, the menus and the modes above |
| `Catalogue.swift`, `Compose.swift`, `Presets.swift` | the settings, from profile to options, the presets |
| `Runner.swift`, `GameSettings.swift`, `Resources/start.sh` | start, follow and stop; the game's own settings |
| `Saves.swift`, `ProfileStore.swift`, `Builds.swift`, `Sessions.swift` | backups, profiles, builds, past sessions |
| `Switches.swift`, `Resources/switches.json` | every switch, made from the source by `tests/make-switches.py` |
| `Theme.swift`, `RootView.swift`, `Look*.swift`, `*Page.swift`, `Icon.swift` | SwiftUI pages, controls, monochrome sidebar mark and full-colour Dock icon |
| `VICTORY_LAUNCHER_ART` | optional original illustration, shown as a muted detail in the Play panel while ready |
