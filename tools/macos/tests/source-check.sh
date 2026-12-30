#!/bin/bash
# The same source checks run on CI and on a developer's machine.
set -euo pipefail
cd "$(dirname "$0")/../../.."
cargo metadata --locked --format-version 1 --no-deps >/dev/null
cargo run --locked -q -p xtask -- policy
cargo test --locked -p xtask
cargo test --locked -p victory-formats --lib
cargo test --locked -p victory-loader --lib
(
    # The standalone PCM tests exercise the worker policy without audio hardware.
    tmp=$(mktemp -d)
    trap 'rm -f "$tmp/pcm"; rmdir "$tmp"' EXIT
    rustc --test --edition=2024 crates/victory-hle/tests/pcm.rs -o "$tmp/pcm"
    "$tmp/pcm"
)
for script in tools/macos/{forjavi-play,play-main-mac,victory,metal-bridge,zver-r[4567]}.sh launcher/scripts/*.sh; do
    sh -n "$script"
done
bash -n launcher/build.sh
sh -n tools/macos/tests/visual-stability.sh
sh tools/macos/tests/visual-stability.sh --syntax-only
python3 -B - <<'PY'
import ast
from pathlib import Path
for path in Path("tools/macos").rglob("*.py"):
    ast.parse(path.read_text(), filename=str(path))
PY
sh tools/macos/tests/cull-cut.sh
sh tools/macos/tests/fg-slots.sh
sh tools/macos/tests/residency-keep.sh
sh tools/macos/tests/gpu-gaps.sh
sh tools/macos/tests/region-permissions.sh
sh tools/macos/tests/pull-in-title.sh
python3 -B tools/macos/tests/frame-pacing.py
python3 -B tools/macos/tests/startup-compare.py
if [[ $(uname -s) == Darwin ]]; then
    zsh tools/macos/tests/controller-build.sh
    bash tools/macos/tests/pull-prep.sh
    sh tools/macos/tests/fg-turn.sh
    sh tools/macos/tests/fg-rear.sh --score-selftest
    sh tools/macos/tests/bridge-syntax.sh
    sh tools/macos/tests/mod-menu-layout.sh
fi
