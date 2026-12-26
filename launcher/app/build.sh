#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Build a local application or run the isolated Swift tests. See README.md.
# Spotlight lists every copy of the app beside the installed one, except in a folder whose name ends in .noindex.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
mode=app
if [[ ${1:-} == test ]]; then mode=test; shift; fi
out=${1:-$(cd "$here/../.." && pwd)/target/launcher.noindex}
mkdir -p "$out"
out=$(cd "$out" && pwd)
if [[ $# -gt 0 ]]; then shift; fi
swift=(xcrun swiftc -j 6 -swift-version 5 -target arm64-apple-macosx26.0 -parse-as-library
       -warnings-as-errors -module-cache-path "$out/modules")
if [[ $mode == test ]]; then
    sources=()
    for source in "$here"/Sources/*.swift; do
        [[ $source == */Main.swift ]] || sources+=("$source")
    done
    # Tests use #filePath to locate fixtures, so keep real paths in test executables.
    "${swift[@]}" -Onone -D CHECKS -module-name VIctoryChecks \
        -o "$out/checks" "${sources[@]}" "$here"/tests/*.swift
    exec "$out/checks" "$@"
fi
app="$out/VIctory Launcher.app"
[[ ! -e "$app" && ! -L "$app" ]] || { echo "Choose a fresh output directory." >&2; exit 1; }
temp=$(mktemp -d "$out/launcher.XXXXXXXX")
trap 'rm -rf "$temp"' EXIT
new="$temp/VIctory Launcher.app"
mkdir -p "$new/Contents/MacOS" "$new/Contents/Resources"
optimise=(-O -wmo -num-threads 6)
if [[ -n ${DEBUG:-} ]]; then optimise=(-Onone); fi
"${swift[@]}" -file-prefix-map "$here=/launcher/app" "${optimise[@]}" -module-name VIctoryLauncher \
    -o "$new/Contents/MacOS/VIctoryLauncher" "$here"/Sources/*.swift
cp -X "$here/Resources/Info.plist" "$new/Contents/Info.plist"
cp -X "$here"/Resources/{start.sh,switches.json,first-pipelines.txt} "$new/Contents/Resources/"
if [[ -n ${VICTORY_LAUNCHER_ART:-} ]]; then
    cp -X "$VICTORY_LAUNCHER_ART" "$new/Contents/Resources/Causeway.jpg"
fi
chmod 755 "$new/Contents/Resources/start.sh"
"$new/Contents/MacOS/VIctoryLauncher" --icon "$temp/AppIcon.iconset"
iconutil -c icns -o "$new/Contents/Resources/AppIcon.icns" "$temp/AppIcon.iconset"
codesign --force --sign - "$new"
codesign --verify --strict --deep "$new"
mv -n "$new" "$app"
[[ ! -e "$new" ]] || exit 1
echo "$app"
