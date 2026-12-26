# VIctory-SebMac v0.1.4

**R7 Visual for Mac** · Release by [ZebeastSantaCruz83142069](https://github.com/ZebeastSantaCruz83142069)

[**Download the launcher and source**](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.4/VIctory-SebMac-v0.1.4-macOS-arm64.zip) · [SHA-256](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/download/v0.1.4/VIctory-SebMac-v0.1.4-macOS-arm64.zip.sha256) · [Release notes](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/releases/tag/v0.1.4)

VIctory Launcher 1.1.7 (build 11) runs on Apple silicon with macOS 26 or later. R7 Visual is experimental.

## What’s new

- Improved night lighting and shadow updates.
- Reduced distortion around moving characters and vehicles.
- Fixed a cause of brief audio dropouts.
- Improved loading screens and made shader preparation resumable.

## Get started

1. Download both files. In the download folder, run `shasum -a 256 -c VIctory-SebMac-v0.1.4-macOS-arm64.zip.sha256`. Once it reports `OK`, extract the ZIP and read `START HERE.txt`.
2. Follow the [setup guide](docs/sebmac-setup.md) to build R7 locally. You’ll need your own compatible game files and [texture table](docs/sebmac-setup.md#packed-textures). Neither is included. The launcher is ad hoc signed and isn’t notarized.
3. In **Builds**, choose **Refresh**, select **v0.1.4** and click **Verify files**. Allow a few minutes for the first launch.

**Upgrading from v1.0.2?** v0.1.4 is the newer release. Back up your saves and keep your old app until you’ve checked your local files. The launcher remembers your previous build. [Upgrade guide](launcher/app/README.md#upgrade-an-existing-installation)

If startup stays black, try **1152 × 648** under **Display → Render resolution** and **8 GB** under **Performance → Texture cache**. This combination worked on an M1 Max.

## Start without a game

You can explore profiles and run the [source checks](tools/macos/tests/source-check.sh) and [launcher checks](docs/sebmac-setup.md#developer-apps) without game files.

[License · GPL-3.0-or-later](LICENSE) · [Legal notices](NOTICE.md) · [Asset policy](docs/asset-policy.md)
