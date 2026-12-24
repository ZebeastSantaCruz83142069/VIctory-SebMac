# Building R7 on Apple Silicon

The CPU tests and the two launcher builds work without game data. Run the [quick checks](../README.md#start-without-a-game) before setting up a full Wine runtime.

## 1. Prepare the Mac

Use macOS 15 or newer on Apple Silicon, Rosetta 2, Homebrew, Git, Xcode Command Line Tools and Python 3. The development profile was tuned on an M1 Max with 64 GiB. Performance on smaller machines is unverified. Allow at least 15 GiB for initial setup plus room for local inputs, caches and copies of test prefixes.

Read [setup.sh](../setup.sh) before running it. It installs missing packages with Homebrew, configures Rust, creates a shared build alias under the user cache, builds Wine and uses your own Apple Game Porting Toolkit disk image in Downloads. It checks the executable under Wine. Close other Wine sessions before setup.

```sh
./setup.sh
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cargo fetch --locked --target x86_64-pc-windows-gnullvm
sh tools/macos/build-stamped.sh
```

The stamped build records the checkout state. Start with a clean commit. A source-only cross-check after preparing the toolchain is `cargo check --locked --target x86_64-pc-windows-gnullvm -p victory`.

## 2. Supply local inputs

Keep everything below outside the checkout. The default locations work with both dev apps.

| Local input | Expected location |
| --- | --- |
| Compatible game directory | `~/Games/VIctory/game-view` containing `game_scarlett_master.exe` and the matching files |
| Idle seed Wine prefix for the launcher | `~/Library/Application Support/VIctory-SebMac/seed` |
| Development saves after first launch | `~/Library/Application Support/VIctory-SebMac/R7-dev/wineprefix-play` |

You no longer need to supply the BCPack format tables. Since v1.0.2 the file is included as `launcher/app/Resources/bcpack-tables.bin`, 77,982 bytes with SHA-256 `1f1d4760419202bb5672f0c428ce51e456b5d08fbaec8f371d043fd94e01c36b`. The packer puts it into your build. VIctory Launcher 1.1.5 and later also bring a copy for builds staged earlier. The [asset policy](asset-policy.md#the-one-exception) says where it comes from.

For a new seed, use a separate empty Wine prefix with a local `drive_c`, a `dosdevices/c:` link to that drive, and an ordinary `drive_c/vmdata-zver-launcher` directory. To initialize a fresh test prefix after setup, run the following in the checkout while Wine is idle.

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

The launcher checks the prefix before cloning it once. Later saves stay in the development copy. Back up any existing saves before testing. Legacy menu entries require separate R4–R6 installations and their original prefix under `SEBMAC_LEGACY_ROOT`. They are optional.

## 3. Stage and inspect locally

```sh
python3 -B tools/macos/pack-r7.py
bash launcher/build.sh target/dev-apps
"target/dev-apps/VIctory Metal Launcher.app/Contents/MacOS/VIctory" --list-builds
"target/dev-apps/VIctory-SebMac.app/Contents/MacOS/VIctory-SebMac" --dry-run R7
```

Staging creates a **new** local runtime under `~/Library/Application Support/VIctory-SebMac/runtime-dev`. It includes local Wine and Apple dependencies and must stay private. To stage an additional build, pass an unused absolute destination to the packer and set `SEBMAC_RUNTIME` to that path when invoking the launcher from Terminal. The app checks file digests for accidental changes. Only use a runtime you built yourself.

A dry run prints local paths and the command. It does not start gameplay, verify your game or exercise streaming. To play after checking your inputs, open the development app, select R7 and press Play. No step replaces an installed launcher.

For a direct shell launch, use `launcher/scripts/ZverR7.sh` with optional absolute macOS paths in `VICTORY_GAME_DIR` and `VICTORY_BCPACK_TABLES`. The GUI clears inherited tuning variables to keep runs reproducible. The Wine wrapper translates the table path to the Windows drive mapping. A manual run of Rust tests outside Wine uses a native path.

## Troubleshooting

- **Destination exists** — choose a new output directory. Neither builder overwrites the previous result.
- **Missing or redirected directory** — check the seed or dev prefix. Keep the C drive and save folder inside that prefix.
- **Another session holds the lock** — wait for the previous run to exit and check active processes before diagnosing a stale lock.
- **Missing local BCPack tables** — the launcher and the build are both older than v1.0.2. Install the current launcher or stage the build again.
