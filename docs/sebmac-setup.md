# Build R7 for VIctory-SebMac v0.2.3

To get v0.2.3, use **Builds → Check for updates** or download the macOS arm64 ZIP below. Keep your v0.2.2 runtime for rollback. If you need to rebuild it, follow the [v0.2.2 setup guide](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/blob/v0.2.2/docs/sebmac-setup.md) in a separate checkout.

[Download VIctory Launcher 1.1.15 (build 19) and the matching source](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.3/VIctory-SebMac-v0.2.3-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.2.3/VIctory-SebMac-v0.2.3-macOS-arm64.zip.sha256) · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.2.3)

The [release launcher](../launcher/app/README.md) runs on Apple silicon with macOS 26 or later. You can open it without a runtime. To play with the [v0.2.3 rendering changes](changes-v0.2.3.md), build the matching R7 runtime on your Mac and select it in **Builds**. The [developer apps](#developer-apps) have separate runtime and save locations.

**Before you build**, check that you have your own compatible game files and an authorized local `bcpack-tables.bin` for packed textures. The download, source and runtime packer supply neither. If you used R7 before, [check your existing installation](#packed-textures) first. You can run the [source and launcher checks](../README.md#project) without either input.

## 1. Prepare the Mac

You need Rosetta 2, Homebrew, Git, Xcode Command Line Tools, Python 3 and your own Apple Game Porting Toolkit disk image. Leave the `Game_Porting_Toolkit*.dmg` in Downloads or set `GPTK_DMG` to its absolute path. Allow at least 15 GiB for initial setup, plus room for your game, the packaged runtime and Wine prefixes. The launcher warns when less than 8 GiB is free for caches.

Start in a folder with room for a new checkout. The stamped build and packer read Git metadata, so use a clone of the release tag. The source snapshot in the ZIP is suitable for reviewing the code or [rebuilding the Swift app](../launcher/app/README.md#build-the-launcher).

```sh
git clone --depth 1 --branch v0.2.3 https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac.git VIctory-SebMac-v0.2.3
cd VIctory-SebMac-v0.2.3
```

Close other Wine sessions. Review [setup.sh](../setup.sh) before running it. It installs missing Homebrew packages, configures Rust, points a shared cache alias at this checkout, builds Wine, adds Apple’s D3DMetal locally and checks the executable under Wine. Run one setup at a time. Continue in the same checkout for the remaining steps.

```sh
./setup.sh
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cargo fetch --locked --target x86_64-pc-windows-gnullvm
sh tools/macos/build-stamped.sh
```

Proceed once each command succeeds. **The stamped build is required before staging.** It records the Git revision, source state and SHA-256 hashes of `victory.exe` and both Metal bridge files in `target/build-manifest.txt`. The packer checks the build stamps, checkout and hashes before copying and checks the staged binaries again. If you change revisions, run `sh tools/macos/build-stamped.sh` again. An optional source check is `cargo check --locked --target x86_64-pc-windows-gnullvm -p victory`.

## 2. Check local inputs

Keep your files outside the checkout. New R7 builds look for `game_scarlett_master.exe` and its matching files in `~/Games/VIctory/game-view`. For a different location, open **Launch options → The game → Choose a folder…** in VIctory Launcher.

### Packed textures

Use only a local copy you have permission to use. The launcher checks the SHA-256 before every start. The compatible file is 77,982 bytes and its digest is `1f1d4760419202bb5672f0c428ce51e456b5d08fbaec8f371d043fd94e01c36b`.

- **Fresh setup.** In **Launch options → Packed textures**, choose **Choose file…** and select your `bcpack-tables.bin`. The launcher remembers the path and leaves the file in place. Alternatively, the standard lookup location for both release and developer apps is `~/Library/Application Support/VIctory-SebMac/bcpack-tables.bin`.
- **Upgrade.** Quit the old launcher and keep it in place if it supplies your only copy. Rename the **new** app to `VIctory Launcher 1.1.15.app` before moving it into `~/Applications` so Finder can keep both. Automatic lookup checks `~/Applications/VIctory Launcher.app/Contents/Resources`, local R7 runtimes under `~/Skydive` and `runtime-dev` in the support folder. A v1.0.2 runtime may hold the file at `launcher/app/Resources/bcpack-tables.bin`.
- **Older app elsewhere.** If the old app has a different name or lives in `/Applications`, use **Show Package Contents** in Finder and locate `Contents/Resources/bcpack-tables.bin`. In the new app, open **Launch options → Packed textures → Choose file…** and press `⇧⌘G` to enter the full path to that folder. Select the file there and keep the old app in place.
- **If a selected file moves**, choose it again or select **Use automatic lookup**. A manual choice takes priority even if the file is missing or incompatible. Without a compatible file, the launcher stops before starting Wine.

Keep these local inputs private. See the [asset policy](asset-policy.md).

### Wine prefix and saves

A Wine prefix is the folder holding the Windows drive and game saves. **If you have an existing working R7 play prefix, keep it.** Back up your saves before switching builds. All builds selected in VIctory Launcher share `~/Library/Application Support/VIctory-SebMac/1.0.0-R7/wineprefix-play`.

For a first installation, the launcher clones an idle seed prefix once. If you already have a suitable seed, skip this command. To create one from the checkout while Wine is closed, run the following. It refuses to reuse an existing path.

```sh
(
  set -eu
  export WINEPREFIX="$HOME/Library/Application Support/VIctory-SebMac/seed"
  test ! -e "$WINEPREFIX" && test ! -L "$WINEPREFIX" || exit 1
  mkdir -p "$(dirname "$WINEPREFIX")"
  target/wine-cx/bin/wine wineboot -i
  target/wine-cx/bin/wineserver -w
  mkdir -p "$WINEPREFIX/drive_c/vmdata-zver-launcher"
)
```

The seed needs a local `drive_c`, a relative `dosdevices/c:` link to `../drive_c` and a `dosdevices/z:` link to `/`. Keep `drive_c/vmdata-zver-launcher` inside the prefix and free of symbolic links and hard-linked files. The launcher checks the copy before using it. Later saves stay in the play prefix.

## 3. Stage the release runtime

**Keep earlier builds for rollback.** The launcher keeps your saved selection when available. Otherwise it prefers the **Installed** folder, then the most recently packaged build with a version suffix. Choose a custom build manually. The launcher does not sort by version number.

Use the explicit destination below so VIctory Launcher can find your build. This creates a **new** folder beside any earlier R7 builds. The packer refuses to replace an existing folder. Keep the output private because it contains local Wine and Apple dependencies.

```sh
mkdir -p "$HOME/Skydive"
python3 -B tools/macos/pack-r7.py "$HOME/Skydive/VIctory-SebMac-1.0.0-R7-v0.2.3"
```

1. Open **VIctory Launcher → Builds → Refresh**.
2. Select **v0.2.3** with its short manifest ID and choose **Verify files**. Check the **Selected** badge before playing. To roll back, quit the game, select **v0.2.2** and choose **Verify files** again. Your saves and profile stay in place. The internal `1.0.0-R7` name preserves the existing folder layout.
3. Check your game folder and packed textures in **Launch options**. In **Profiles**, choose the [presets for your chip and memory](../launcher/app/README.md#presets-for-your-mac) if you like. Close other Wine sessions and press **Play**. Allow time for [shader preparation](../launcher/app/README.md#shaders-before-the-first-start). The launcher starts with 4,705 pipeline entries. The number Metal can prepare depends on your local files.
4. In the game, park and press **F6** or **Fn + F6** to switch first person on or off. Press **F7** or **Fn + F7** to open the optional [Victory-SebMac Mod Menu](mod-menu.md). Check the camera status on **3 View** and press **Esc** to close the panel.

Verification checks files against the package’s own manifest. Use only a runtime you trust and built yourself.

## Developer apps

The two development apps target macOS 15 or later on Apple silicon. To try them after steps 1 and 2, use the default packer destination, `~/Library/Application Support/VIctory-SebMac/runtime-dev`. VIctory Launcher scans `~/Skydive` instead. The developer apps keep a separate play prefix in `~/Library/Application Support/VIctory-SebMac/R7-dev/wineprefix-play`.

```sh
python3 -B tools/macos/pack-r7.py
bash launcher/build.sh target/dev-apps
"target/dev-apps/VIctory Metal Launcher.app/Contents/MacOS/VIctory" --list-builds
"target/dev-apps/VIctory-SebMac.app/Contents/MacOS/VIctory-SebMac" --dry-run R7
```

A dry run prints local paths and the command. It skips checking your game and texture tables and starts no gameplay. With inputs in place, open the development app, select R7 and press Play. Optional R4–R6 entries need separate installations and their original prefix under `SEBMAC_LEGACY_ROOT`.

For another local runtime, pass an unused absolute destination to the packer and set `SEBMAC_RUNTIME` to that path when running the developer app from Terminal. To launch directly, `launcher/scripts/ZverR7.sh` also accepts absolute macOS paths in `VICTORY_GAME_DIR` and `VICTORY_BCPACK_TABLES`. The developer GUI clears inherited tuning variables. The Wine wrapper maps the table path to the Windows drive. Rust tests outside Wine use a native path.

## Troubleshooting

- **No build found.** Check the destination in step 3. It must be a real folder directly under `~/Skydive` with a `RELEASE.sha256` file and `tools/macos/zver-r7.sh`. Click **Refresh**.
- **Destination exists.** To keep both builds, choose an unused suffix such as `VIctory-SebMac-1.0.0-R7-v0.2.3-local`. Select the new suffix in **Builds**.
- **Missing stamp, wrong revision or binary mismatch.** Use a clean checkout of the tag, run `sh tools/macos/build-stamped.sh` and wait for it to finish before packing. Keep the generated files together in that checkout.
- **Verification failed.** Check the file list and executable permissions. Stage a fresh copy in a new folder if files are missing or damaged.
- **Missing or incompatible BCPack tables.** Check [the file and its location](#packed-textures). Rebuilding R7 does not create the file.
- **Wine or another session is running.** Wait for the session and its Wine processes to close. Do not remove a live lock.
- **Missing or redirected drive or save folder.** Check the [seed and play prefix](#wine-prefix-and-saves). Avoid links to another prefix.
