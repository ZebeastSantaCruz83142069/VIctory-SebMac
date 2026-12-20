"""Synthetic macOS packaging check. No real game files, Wine, GPU or player prefix."""
from pathlib import Path
import os
import runpy
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
pack = runpy.run_path(str(ROOT / "tools/macos/pack-r7.py"))
with tempfile.TemporaryDirectory(prefix="sebmac checks ") as base:
    home = Path(base)
    src = home / "inputs"
    runtime = home / "runtime"
    for rel in pack["FILES"]:
        p = src / rel
        p.parent.mkdir(exist_ok=True, parents=True)
        if rel.startswith("tools/"):
            shutil.copy2(ROOT / rel, p)
        elif rel == "target/wine-cx":
            (p / "lib/external/D3DMetal.framework").mkdir(parents=True)
            (p / "bin").mkdir()
            wine = p / "bin/wine"
            wine.write_text('#!/bin/sh\ntouch "$HOME/WINE_STARTED"\nexit 97\n')
            wine.chmod(0o755)
        else:
            p.write_text("synthetic fixture\n")
    pack["stage"](src, runtime)
    try:
        pack["stage"](src, runtime)
    except FileExistsError:
        pass
    else:
        raise AssertionError("overwrote an existing runtime")
    env = dict(HOME=base, SEBMAC_RUNTIME=str(runtime), PATH="/usr/bin:/bin")
    commands = [["/bin/sh", ROOT / "launcher/scripts/ZverR7.sh", "--dry-run"]]
    if len(sys.argv) > 1:
        bundles = Path(sys.argv[1]).resolve()
        for name, exe in [("VIctory-SebMac", "VIctory-SebMac"), ("VIctory Metal Launcher", "VIctory")]:
            commands.append([bundles / (name + ".app") / "Contents/MacOS" / exe, "--dry-run", "R7"])
    for command in commands:
        output = subprocess.check_output(command, env=env, text=True)
        for marker in ("VICTORY_OUTPUT=1920x1080", "VICTORY_FRAMEGEN=mvfg", "VICTORY_CPU_LOAD=0",
                       "VICTORY_BCPACK_TABLES=Z:", "verified SHA-256", "game_scarlett_master.exe"):
            assert marker in output, (marker, output)
    (runtime / pack["BINARY"]).write_text("changed fixture\n")
    for command in commands:
        result = subprocess.run(command, env=env, capture_output=True, text=True)
        assert result.returncode != 0, "modified runtime accepted"
        assert "verification failed" in result.stdout + result.stderr
    assert not (home / "WINE_STARTED").exists()
    assert not (home / "Library/Application Support/VIctory-SebMac/R7-dev").exists()
    print("Packaging, dry runs and tamper rejection passed.")
