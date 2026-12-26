#!/bin/bash
# Stage both development bundles. No game, framework, installed app or prefix required.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:-target/launchers.noindex}  # a folder that Spotlight does not list
mkdir -p "$(dirname "$out")"
mkdir "$out" # Refuse to overwrite any prior bundle.
for variant in standalone main; do
    if [[ $variant == main ]]; then
        name="VIctory Metal Launcher"
        exe=VIctory
    else
        name=VIctory-SebMac
        exe=VIctory-SebMac
    fi
    app="$out/$name.app"
    contents="$app/Contents"
    mkdir -p "$contents/MacOS" "$contents/Resources"
    cp launcher/scripts/*.sh "$contents/Resources/"
    if [[ $variant == main ]]; then cp launcher/main/Builds.json "$contents/Resources/"; fi
    python3 -B - "$contents" "$name" "$exe" "$variant" <<'PY'
import pathlib
import plistlib
import sys

root, name, exe, variant = sys.argv[1:]
with (pathlib.Path(root) / "Info.plist").open("xb") as f:
    plistlib.dump(dict(
        CFBundleIdentifier="com.sebmac.victory.dev." + variant,
        CFBundleExecutable=exe, CFBundleName=name, CFBundleDisplayName=name + " (dev)",
        CFBundlePackageType="APPL", CFBundleShortVersionString="1.0.0",
        CFBundleVersion="1", LSMinimumSystemVersion="15.0",
        NSHighResolutionCapable=True, NSPrincipalClass="NSApplication"
    ), f)
PY
    clang -fobjc-arc -fmodules -fmodules-cache-path="$PWD/target/launcher-modules" \
        -O2 -Wall -Wno-unused-function -mmacosx-version-min=15.0 \
        -framework AppKit -framework QuartzCore \
        -o "$contents/MacOS/$exe" "launcher/$variant/App.m"
    codesign --force --sign - --timestamp=none "$app"
    codesign --verify --deep --strict "$app"
    printf 'Built %s\n' "$app"
done
