# Contributing to VIctory-SebMac

Start with the [open issues](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/issues) or [good first issues](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/issues?q=is%3Aopen+label%3A%22good+first+issue%22). Portable tests, reproducible regressions, setup fixes and documentation are useful even without game access.

## Make a change

1. Fork the repo, clone your fork and create a topic branch from `main`.
2. Read the [asset policy](docs/asset-policy.md). Keep proprietary inputs outside Git. Install the local policy hook with `cargo xtask install-hooks`.
3. Change one behavior, add a synthetic regression case and run `bash tools/macos/tests/source-check.sh`.
4. For launcher changes, run the [developer app checks](README.md#start-without-a-game) and the [Swift launcher build and tests](launcher/app/README.md#build-the-launcher). Run the full Swift suite on an interactive Mac to include accessibility checks. For performance or rendering changes, follow the [R7 validation guide](docs/r7-validation.md).
5. Inspect `git diff --cached`. Open a pull request explaining the reproduction, change, test results and remaining limitations. State the origin and license of any code you port.

For the [full runtime](docs/sebmac-setup.md), development uses macOS on Apple Silicon. Run hardware tests serially, including GPU replays. Never use a player's live prefix for a test. Do not invoke the full setup on a shared build machine without coordinating the Wine environment.

## Reporting

Share the commit, platform, relevant settings and a short sanitized description. Keep game imagery, raw logs, absolute paths, saves, credentials and computer or account identifiers out of GitHub. Use the [private reporting process](SECURITY.md) for sensitive issues.

The project uses [GPL-3.0-or-later](LICENSE). Submit only contributions you have the right to share under those terms. Treat other people respectfully and keep reviews focused on the code and evidence.
