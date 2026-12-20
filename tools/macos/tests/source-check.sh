#!/bin/bash
# The same source checks run on CI and on a developer's machine.
set -euo pipefail
cd "$(dirname "$0")/../../.."
cargo metadata --locked --format-version 1 --no-deps >/dev/null
cargo run --locked -q -p xtask -- policy
cargo test --locked -p xtask
cargo test --locked -p victory-formats --lib
cargo test --locked -p victory-loader --lib
for script in tools/macos/{forjavi-play,play-main-mac,victory,metal-bridge,zver-r[4567]}.sh launcher/scripts/*.sh; do
    sh -n "$script"
done
bash -n launcher/build.sh
python3 -B - <<'PY'
import ast
from pathlib import Path
for path in Path("tools/macos").rglob("*.py"):
    ast.parse(path.read_text(), filename=str(path))
PY
sh tools/macos/tests/cull-cut.sh
