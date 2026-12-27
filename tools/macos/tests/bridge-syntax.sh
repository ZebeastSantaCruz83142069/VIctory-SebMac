#!/bin/sh
# Is the source of the Metal bridge correct as a whole? The other tests here compile parts of it. This puts it together as
# metal-bridge.sh does and lets clang read it; nothing is built. Needs macOS 26's SDK; about two seconds.
set -eu
here="$(cd "$(dirname "$0")/.." && pwd)"
export here
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
awk '/^\{$/ { on = 1 } /^\} \| \/usr\/bin\/clang / { print "}"; whole = 1; exit } on { print } END { exit !whole }' "$here/metal-bridge.sh" > "$tmp/source.sh"
sh "$tmp/source.sh" > "$tmp/bridge.m"
grep -q '__wine_unix_call_funcs' "$tmp/bridge.m"
xcrun clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -fsyntax-only -Wall -Wno-unused-function -Wno-deprecated-declarations -x objective-c "$tmp/bridge.m"
echo 'The Metal bridge compiles as a whole'
