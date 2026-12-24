"""Synthetic macOS packaging check. No real game files, Wine, GPU or player prefix."""
from pathlib import Path
import os
import re
import runpy
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
pack = runpy.run_path(str(ROOT / "tools/macos/pack-r7.py"))
launcher = ROOT / "launcher/scripts/ZverR7.sh"


def reject(command, env, message):
    result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=15)
    assert result.returncode and message in result.stdout + result.stderr, result


with tempfile.TemporaryDirectory(prefix="sebmac checks ") as base:
    home = Path(base)
    src = home / "inputs"
    runtime = home / "runtime"
    support = home / "Library/Application Support/VIctory-SebMac"
    play = support / "R7-dev/wineprefix-play"
    lock = home / "Library/Caches/victory-macos/harness/wine.lock"
    env = dict(HOME=base, SEBMAC_RUNTIME=str(runtime), PATH="/usr/bin:/bin")
    launch = ["/bin/sh", launcher]
    reject(launch, env, "Missing R7 runtime")
    for rel in [*pack["FILES"], *pack["WINE_FILES"]]:
        if rel == pack["WINE"]:
            continue
        p = src / rel
        p.parent.mkdir(exist_ok=True, parents=True)
        if rel.startswith("tools/"):
            shutil.copy2(ROOT / rel, p)
        elif rel.endswith("/wineserver"):
            p.write_text('#!/bin/sh\n[ "$1" = -w ] && touch "$HOME/WAITED"\n')
        elif rel in pack["EXECUTABLES"]:
            p.write_text('#!/bin/sh\ntouch "$HOME/WINE_STARTED"\nexit 97\n')
        else:
            p.write_text("synthetic fixture\n")
        if rel in pack["EXECUTABLES"]:
            p.chmod(0o755)
    for rel in (pack["BINARY"], pack["TABLES"], "target/wine-cx/bin/wineserver",
                "target/wine-cx/lib/wine/x86_64-unix/winemac.so",
                pack["FRAMEWORK"] + "/Resources/libmetalirconverter.dylib"):
        missing = src / rel
        parked = missing.rename(home / "parked")
        try:
            pack["stage"](src, runtime)
        except FileNotFoundError as error:
            assert missing.name in str(error), error
        else:
            raise AssertionError(f"staged without {rel}")
        assert not runtime.exists()
        parked.rename(missing)
    # An existing, readable dependency must still resolve inside the Wine tree.
    driver = src / "target/wine-cx/lib/wine/x86_64-unix/winemac.so"
    outside = driver.rename(home / "external-driver")
    driver.symlink_to(outside)
    try:
        pack["stage"](src, runtime)
    except ValueError as error:
        assert "Wine dependency outside the packaged tree" in str(error), error
    else:
        raise AssertionError("staged a Wine dependency outside the package")
    assert not runtime.exists()
    outside.replace(driver)
    pack["stage"](src, runtime)
    try:
        pack["stage"](src, runtime)
    except FileExistsError:
        pass
    else:
        raise AssertionError("overwrote an existing runtime")
    commands = [[*launch, "--dry-run"]]
    if len(sys.argv) > 1:
        bundles = Path(sys.argv[1]).resolve()
        for name, exe in [("VIctory-SebMac", "VIctory-SebMac"), ("VIctory Metal Launcher", "VIctory")]:
            commands.append([bundles / (name + ".app") / "Contents/MacOS" / exe, "--dry-run", "R7"])
    for command in commands:
        output = subprocess.check_output(command, env=env, text=True)
        for marker in ("VICTORY_OUTPUT=1920x1080", "VICTORY_FRAMEGEN=mvfg", "VICTORY_CPU_LOAD=0",
                       "VICTORY_BCPACK_TABLES=Z:", r"\launcher\app\Resources\bcpack-tables.bin", "verified SHA-256", "game_scarlett_master.exe"):
            assert marker in output, (marker, output)
    assert not play.parent.exists() and not lock.exists()
    manifest = (runtime / "RELEASE.sha256").rename(home / "manifest")
    reject(launch, env, "Missing RELEASE.sha256")
    manifest.rename(runtime / "RELEASE.sha256")
    server = runtime / "target/wine-cx/bin/wineserver"
    server.chmod(0o644)
    reject(launch, env, "non-executable R7 dependency")
    server.chmod(0o755)
    for key in ("SEBMAC_RUNTIME", "VICTORY_GAME_DIR", "VICTORY_BCPACK_TABLES"):
        reject(launch, {**env, key: "relative/path"}, f"{key} must be an absolute macOS path")
    # A build brings its tables. The launcher wants exactly those of this repository.
    assert pack["digest"](ROOT / pack["TABLES"]) in launcher.read_text()
    tables = runtime / pack["TABLES"]
    support.mkdir(parents=True, exist_ok=True)
    other = support / "bcpack-tables.bin"
    for path in (support, other):
        reject(launch, dict(env, VICTORY_BCPACK_TABLES=str(path)), "Missing local BCPack tables")
    game = home / "Games/VIctory/game-view/game_scarlett_master.exe"
    reject(launch, env, "game executable is missing")
    game.mkdir(parents=True)
    reject(launch, env, "game executable is missing")
    game.rmdir()
    game.symlink_to(home / "missing-game")
    reject(launch, env, "game executable is missing or empty")
    game.unlink()
    game.touch()
    reject(launch, env, "game executable is missing or empty")
    game.write_text("synthetic executable\n")
    reject(launch, env, "Incompatible BCPack tables")
    other.write_bytes(bytes(77_982))  # Correct length, wrong digest.
    reject(launch, dict(env, VICTORY_BCPACK_TABLES=str(other)), "Incompatible BCPack tables")
    other.unlink()
    assert not play.parent.exists() and not lock.parent.exists()
    assert not (home / "WINE_STARTED").exists() and not (home / "PLAYED").exists()

    # Only the disposable launcher accepts our tables. Stub host process
    # inspection and disk prompts so these checks never depend on live Wine.
    script, pins = re.subn(r"\b[a-f0-9]{64}\b", pack["digest"](tables), launcher.read_text())
    assert pins == 1
    script = script.replace("/usr/bin/pgrep", "/usr/bin/false").replace(
        'df -Pk "$HOME"', r"printf 'header\nfs 0 0 99999999\n'")
    local = home / launcher.name
    local.write_text(script)
    simulate = ["/bin/sh", local]
    reject(simulate, env, "Missing R7 launcher helper")
    (home / "forjavi-r7.sh").write_text(
        'printf "%s\\n" "$WINEPREFIX" "$VICTORY_DATA_DIR" > "$HOME/PLAYED"\n')
    reject(simulate, env, "Missing or redirected directory")
    assert not play.parent.exists() and not lock.exists()
    seed = support / "seed"
    saves = Path("drive_c/vmdata-zver-launcher")
    (seed / saves).mkdir(parents=True)
    devices = seed / "dosdevices"
    devices.mkdir()
    reject(simulate, env, "C drive")
    (devices / "c:").symlink_to("../drive_c")
    reject(simulate, env, "Wine Z drive")
    (devices / "z:").symlink_to("/")
    original = seed / saves / "slot"
    original.write_text("seed")
    marker_name = ".victory-r7-100-seeded"
    seed_marker = seed / marker_name
    seed_marker.write_text("1.0.0-R7\n")
    reject(simulate, env, "Unexpected seed marker")
    assert original.read_text() == "seed" and not play.exists() and not lock.exists()
    assert not (home / "PLAYED").exists()
    seed_marker.unlink()
    slot = play / saves / "slot"
    for expected in ("seed", "updated"):
        subprocess.run(simulate, env=env, check=True, timeout=15)
        assert (home / "PLAYED").read_text().splitlines() == [str(play), r"C:\vmdata-zver-launcher"]
        (home / "PLAYED").unlink()
        (home / "WAITED").unlink()
        assert not lock.exists() and slot.read_text() == expected
        if expected == "seed":
            slot.write_text("updated")
            assert original.read_text() == "seed"
            seed.rename(home / "retired")
    original = home / "retired" / saves / "slot"
    play_marker = play / marker_name
    marker = play_marker.rename(home / "marker")
    reject(simulate, env, "Unrecognized R7 play prefix")
    play_marker.write_text("1.0.0-R6\n")
    reject(simulate, env, "Unrecognized R7 play prefix")
    play_marker.unlink()
    play_marker.symlink_to(marker)  # Valid contents through a redirected marker.
    reject(simulate, env, "Unrecognized R7 play prefix")
    assert slot.read_text() == "updated" and not lock.exists()
    marker.replace(play_marker)
    (play / "dosdevices/c:").unlink()
    (play / "dosdevices/c:").symlink_to(home / "retired/drive_c")
    reject(simulate, env, "C drive")
    (play / "dosdevices/c:").unlink()
    (play / "dosdevices/c:").symlink_to("../drive_c")
    slot.unlink()
    slot.symlink_to(original)
    reject(simulate, env, "cannot isolate")
    slot.unlink()
    os.link(original, slot)
    reject(simulate, env, "cannot isolate")
    assert original.read_text() == "seed" and not (home / "PLAYED").exists()
    assert not lock.exists()

    (runtime / pack["BINARY"]).write_text("changed fixture\n")
    for command in commands:
        reject(command, env, "verification failed")
    assert not (home / "WINE_STARTED").exists()
    print("Packaging, missing inputs, dry runs, prefix isolation and tamper rejection passed.")
