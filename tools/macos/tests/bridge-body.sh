#!/bin/sh
# Emit the bridge exactly as the build assembles it, including mid-file fragments.
# The standalone tests supply their own main and omit the Wine and Mach entries.
set -eu
case "${1-core}" in core|whole) part="${1-core}" ;; *) exit 2 ;; esac
here=$(cd "$(dirname "$0")/.." && pwd)
export here
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
awk -v part="$part" '
    /^\{$/ && !on { on = 1 }
    on && ((part == "core" && /^sh "\$here\/metal-bridge-mach.sh"$/) ||
           (part == "whole" && /^\} \| \/usr\/bin\/clang /)) {
        print "}"; found = 1; exit
    }
    on { print }
    END { exit !found }
' "$here/metal-bridge.sh" > "$tmp/source.sh"
sh -eu "$tmp/source.sh" > "$tmp/bridge.m"
grep -q '^static BOOL contact_encode(' "$tmp/bridge.m"
grep -q '^static NTSTATUS submit(' "$tmp/bridge.m"
if [ "$part" = whole ]; then
    grep -q '__wine_unix_call_funcs' "$tmp/bridge.m"
elif grep -q '__wine_unix_call_funcs' "$tmp/bridge.m"; then
    exit 1
fi
cat "$tmp/bridge.m"
