#!/bin/sh
# Is the source of the Metal bridge correct as a whole? The other tests here compile parts of it. This puts it together as
# metal-bridge.sh does and lets clang read it; nothing is built. Needs macOS 26's SDK; about two seconds.
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
sh "$(dirname "$0")/bridge-body.sh" whole > "$tmp/bridge.m"
sh "$(dirname "$0")/bridge-body.sh" core > "$tmp/core.m"
head -c "$(wc -c < "$tmp/core.m" | tr -d ' ')" "$tmp/bridge.m" | cmp - "$tmp/core.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -fsyntax-only -Wall -Wno-unused-function -Wno-deprecated-declarations -x objective-c "$tmp/bridge.m"
echo 'The Metal bridge compiles as a whole'
