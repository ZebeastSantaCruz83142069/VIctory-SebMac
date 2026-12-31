"""Synthetic macOS packaging check. No real game files, Wine, GPU or player prefix."""
from pathlib import Path
import os
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
from unittest.mock import patch

if not __debug__:
    raise SystemExit("Packaging tests require Python assertions. Remove -O and unset PYTHONOPTIMIZE.")

ROOT = Path(__file__).resolve().parents[3]
pack = runpy.run_path(str(ROOT / "tools/macos/pack-r7.py"))
launcher = ROOT / "launcher/scripts/ZverR7.sh"
staging_only = sys.argv[1:] == ["--staging-only"]

# The launcher and its start script must know the release that the packer writes, and call it the newest.
app = ROOT / "launcher/app"
assert f'static let releases = ["{pack["RELEASE"]}", ' in (app / "Sources/Builds.swift").read_text()
start_sh = (app / "Resources/start.sh").read_text()
assert 'elif [ "$archive_tag_required" = 1 ]; then' in start_sh
known = re.search(
    r"grep -Fqx ((?:-e 'Runtime release [^']+'\s+)+)\"\$rt/PROVENANCE\.txt\"; then\s+track_segments=1 archive_tag_required=1",
    start_sh,
)
driver_releases = ("v0.1.7", "v0.1.8", "v0.1.9", "v0.2.0", "v0.2.2", pack["RELEASE"])
assert known and set(driver_releases) <= set(re.findall(r"-e 'Runtime release ([^']+)'", known.group(1))), known


def reject(command, env, message):
    result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=15)
    assert result.returncode > 0 and message in result.stdout + result.stderr, result


def staged_build(src, runtime, env):
    # Exercise the same checkout, stamp and artifact checks as the CLI.
    def git(*args):
        return subprocess.check_output(["git", "-c", "user.name=fixture", "-c", "user.email=test@invalid",
                                        "-c", "core.hooksPath=/dev/null", *args], cwd=src, env=env,
                                       text=True).strip()

    def refused(reason):
        try:
            pack["stage"](src, runtime)
        except ValueError as error:
            assert reason in str(error), error
        else:
            raise AssertionError(f"staged despite {reason}")
        assert not runtime.exists() and not list(runtime.parent.glob(".r7-*"))

    manifest = src / "target/build-manifest.txt"
    exe_stamp = src / (pack["BINARY"] + ".stamp")
    bridge_stamp = src / "target/metal-forja/build.stamp"

    def stamp(revision, previous=None):
        exe_stamp.write_text(f"commit={previous or revision}\ntree=clean\nbuilt=fixture\n")
        bridge_stamp.write_text(f"commit={revision}\ntree=clean\nbuilt=fixture\n")
        unchanged = f", unchanged since it was built from {previous}" if previous else ""
        manifest.write_text(f"commit={revision}\nvictory.exe sources: clean{unchanged}\n"
                            "bridge sources: clean\nbuilt=fixture\nrustc=fixture\n" +
                            "".join(f"{pack['digest'](src / name)}  {name}\n" for name in pack["BINARIES"]))

    git("init", "-q")
    (src / ".gitignore").write_text("/target/\n")
    for item in pack["BRIDGE_SOURCES"]:
        (src / item).write_text("# fixture\n")
    shutil.copy2(ROOT / pack["WINE_BUILD"], src / pack["WINE_BUILD"])
    for folder in pack["WINE_SOURCES"][1:]:
        shutil.copytree(ROOT / folder, src / folder)
    wine_stamp = src / pack["WINE_STAMP"]

    def wine_id(ble):
        return subprocess.check_output(
            ["zsh", "-f", pack["WINE_BUILD"], "--stamp"], cwd=src,
            env=dict(env, VICTORY_WINE_XBOX_BLE=ble), text=True,
        )

    regular, optional = wine_id("0"), wine_id("1")
    assert regular != optional
    wine_stamp.write_text(regular)
    (src / "Cargo.lock").write_text("# fixture\n")
    seed = src / "launcher/app/Resources/first-pipelines.txt"
    seed.parent.mkdir(parents=True, exist_ok=True)
    seed.write_text("0" * 32 + "\n")
    notice = src / pack["OPUS_LICENSE"]
    notice.parent.mkdir(parents=True, exist_ok=True)
    original_notice = (ROOT / pack["OPUS_LICENSE"]).read_bytes()
    notice.write_bytes(original_notice)
    git("add", ".gitignore", "tools", "Cargo.lock", "launcher/app/Resources/first-pipelines.txt", pack["OPUS_LICENSE"])
    assert pack["OPUS_LICENSE"] in git("ls-files", "--", *pack["EXE_SOURCES"]).splitlines()
    git("commit", "-qm", "fixture")
    original = git("rev-parse", "HEAD")
    refused("build-manifest.txt")
    stamp(original)
    wine_stamp.write_text("0" * 64 + "\n")
    refused("Wine patch set differs")
    wine_stamp.write_text(regular)
    for name in (pack["OPUS_LICENSE"], "tools/macos/zver-r7.sh", "tools/macos/forjavi-play.sh", "tools/macos/metal-contact-rays.sh"):
        source = src / name
        saved = source.read_bytes()
        source.write_bytes(saved + b"\n# unsaved release change\n")
        refused("uncommitted changes")
        source.write_bytes(saved)
    # An early runtime with the right release name and fresh checksums must
    # never advertise controls it does not implement.
    for name, missing in ((pack["BINARY"], "VICTORY_MOD_MENU"),
                          (pack["BINARY"], "VICTORY_METAL_PREPARE_R7"),
                          (pack["BINARIES"][2], "VICTORY_METAL_CONTACT_RAYS"),
                          (pack["BINARIES"][2], "VICTORY_METAL_UPSCALE_QHD"),
                          (pack["BINARIES"][2], "VICTORY_FRAMEGEN_ORDER"),
                          (pack["BINARIES"][2], "VICTORY_FRAMEGEN_CABIN"),
                          (pack["BINARIES"][2], "VICTORY_FRAMEGEN_TRAFFIC"),
                          (pack["BINARIES"][2], "VICTORY_FRAMEGEN_HAND")):
        binary = src / name
        content = binary.read_bytes()
        binary.write_bytes(content.replace(missing.encode(), b"earlier"))
        stamp(original)
        refused("Missing runtime feature")
        binary.write_bytes(content)
    stamp(original)
    changed_patch = src / "tools/macos/patches/ntdll-storage-region.patch"
    saved = changed_patch.read_bytes()
    changed_patch.write_bytes(saved + b"changed")
    refused("uncommitted changes")
    changed_patch.write_bytes(saved)
    valid = manifest.read_text()
    manifest.write_text(valid.replace("bridge sources: clean", "bridge sources: dirty"))
    refused("clean executable and bridge")
    manifest.write_text(valid.replace(pack["BINARIES"][2], pack["BINARIES"][1]))
    refused("Invalid binary hashes")
    manifest.write_text(valid)
    for path in (exe_stamp, bridge_stamp):
        content = path.read_text()
        path.write_text(content.replace("tree=clean", "tree=dirty"))
        refused(path.name)
        path.write_text(content)
    for name in pack["BINARIES"]:
        path = src / name
        content = path.read_bytes()
        path.write_bytes(content + b"stale")
        refused(name)
        path.write_bytes(content)
    # The Mach source is compiled into the same shared library as the main bridge.
    part = src / "tools/macos/metal-bridge-mach.sh"
    part.write_text("# changed\n")
    refused("uncommitted changes")
    part.write_text("# fixture\n")
    (src / "Cargo.lock").write_text("# changed\n")
    refused("uncommitted changes")
    git("commit", "-qam", "change exe source")
    revised = git("rev-parse", "HEAD")
    refused("wrong checkout revision")
    stamp(revised, original)
    refused("Executable sources changed")
    stamp(revised)

    # The seed embedded in the runtime must match even on a bridge-only build.
    seed.write_text("1" * 32 + "\n")
    refused("uncommitted changes")
    git("commit", "-qam", "change embedded preparation seed")
    previous, revised = revised, git("rev-parse", "HEAD")
    stamp(revised, previous)
    refused("Executable sources changed")
    stamp(revised)

    # A bridge-only build cannot reuse an executable stamped with a different notice.
    notice.write_bytes(original_notice + b"\n")
    git("commit", "-qam", "changed notice fixture")
    stamp(git("rev-parse", "HEAD"), revised)
    refused("Executable sources changed")
    notice.write_bytes(original_notice)
    git("commit", "-qam", "restore notice fixture")
    revised = git("rev-parse", "HEAD")
    stamp(revised)

    def race(folder):
        pack["freeze"](folder)
        (folder.parents[1] / pack["BINARY"]).write_text("replaced after preflight\n")

    with patch.dict(pack["stage"].__globals__, freeze=race):
        refused("Binary changed during staging")
    def replace_wine(folder):
        pack["freeze"](folder)
        (folder.parents[1] / "target/wine-cx/lib/wine/x86_64-windows/setupapi.dll").write_text("stale")

    with patch.dict(pack["stage"].__globals__, freeze=replace_wine):
        refused("Binary changed during staging")
    for changed in ("tools/macos/victory.sh", "tools/macos/forjavi-play.sh", "tools/macos/zver-r7.sh",
                    "target/dxc-d3dmetal", pack["FRAMEWORK"] + "/Resources/libdxcompiler.dylib"):
        def replace_file(folder):
            pack["freeze"](folder)
            (folder.parents[1] / changed).write_text("replacement after preflight\n")

        with patch.dict(pack["stage"].__globals__, freeze=replace_file):
            refused("Binary changed during staging")
    wine_stamp.write_text(optional)
    # A bridge-only rebuild may use an older executable with identical sources.
    (src / "tools/macos/metal-bridge.sh").write_text("# revised bridge\n")
    git("commit", "-qam", "bridge only")
    head = git("rev-parse", "HEAD")
    stamp(head, revised)
    pack["stage"](src, runtime)
    raw_provenance = (runtime / "PROVENANCE.txt").read_bytes()
    assert original_notice and raw_provenance.endswith(original_notice)
    assert raw_provenance.count(original_notice) == 1
    assert not (runtime / pack["OPUS_LICENSE"]).exists()
    provenance = raw_provenance.decode("utf-8")
    declarations = [line for line in provenance.splitlines() if line.startswith(("Runtime release ", "Runtime feature "))]
    assert declarations == [f"Runtime release {pack['RELEASE']}", *(f"Runtime feature {item}" for item in pack["FEATURES"])]
    assert f"Checkout at staging {head} clean" in provenance
    assert f"Wine patch set {optional.strip()}" in provenance
    for item in pack["BRIDGE_SOURCES"]:
        assert f"{pack['digest'](src / item)} {item}" in provenance.splitlines()


with tempfile.TemporaryDirectory(prefix="sebmac checks ") as base:
    home = Path(base)
    src = home / "inputs"
    runtime = home / "runtime"
    support = home / "Library/Application Support/VIctory-SebMac"
    play = support / "R7-dev/wineprefix-play"
    lock = home / "Library/Caches/victory-macos/harness/wine.lock"
    env = dict(HOME=base, SEBMAC_RUNTIME=str(runtime), PATH="/usr/bin:/bin")
    launch = ["/bin/sh", launcher]
    if not staging_only:
        reject(launch, env, "Missing R7 runtime")
    for rel in [*pack["FILES"], *pack["WINE_FILES"]]:
        if rel == pack["WINE"]:
            continue
        p = src / rel
        p.parent.mkdir(exist_ok=True, parents=True)
        if rel.startswith("tools/"):
            shutil.copy2(ROOT / rel, p)
        elif rel == pack["BINARY"]:
            p.write_text("synthetic VICTORY_MOD_MENU VICTORY_METAL_PREPARE_R7\n")
        elif rel == pack["BINARIES"][2]:
            p.write_text("synthetic Victory-SebMac Mod Menu VICTORY_FRAMEGEN_HAND VICTORY_FRAMEGEN_ORDER "
                         "VICTORY_FRAMEGEN_CABIN VICTORY_FRAMEGEN_TRAFFIC "
                         "VICTORY_METAL_UPSCALE_QHD VICTORY_METAL_CONTACT_RAYS\n")
        elif rel.endswith("/wineserver"):
            p.write_text('#!/bin/sh\n[ "$1" = -w ] && touch "$HOME/WAITED"\n')
        elif rel in pack["EXECUTABLES"]:
            p.write_text('#!/bin/sh\ntouch "$HOME/WINE_STARTED"\nexit 97\n')
        else:
            p.write_text("synthetic fixture\n")
        if rel in pack["EXECUTABLES"]:
            p.chmod(0o755)
    for rel in (pack["BINARY"], *pack["WINE_UPGRADE"],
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
    # Required files need their own checksum entry, even for internal links.
    driver = src / "target/wine-cx/lib/wine/x86_64-unix/winemac.so"
    for target, problem in ((home / "external-driver", "Wine dependency outside the packaged tree"),
                            (driver.with_name("internal-driver"), "Required Wine dependency uses a link")):
        driver.rename(target)
        driver.symlink_to(os.path.relpath(target, driver.parent))
        try:
            pack["stage"](src, runtime)
        except ValueError as error:
            assert problem in str(error), error
        else:
            raise AssertionError("staged a linked Wine dependency")
        assert not runtime.exists()
        target.replace(driver)
    with patch.dict(os.environ, env, clear=True):
        staged_build(src, runtime, env)
    try:
        pack["stage"](src, runtime)
    except FileExistsError:
        pass
    else:
        raise AssertionError("overwrote an existing runtime")
    assert f"Runtime release {pack['RELEASE']}" in (runtime / "PROVENANCE.txt").read_text().splitlines()
    assert "Runtime feature mod-menu-v1" in (runtime / "PROVENANCE.txt").read_text().splitlines()
    assert "Runtime feature max-visuals-v1" in (runtime / "PROVENANCE.txt").read_text().splitlines()
    assert "export VICTORY_MOD_MENU=1" in (runtime / "tools/macos/zver-r7.sh").read_text().splitlines()
    assert not list(runtime.rglob("bcpack-tables.bin"))
    if staging_only:
        subprocess.run(["/usr/bin/shasum", "-a", "256", "-c", "--status", "RELEASE.sha256"],
                       cwd=runtime, env=env, check=True)
        print("Synthetic runtime staging and damage checks passed. No launcher checks requested.")
        sys.exit(0)
    commands = [[*launch, "--dry-run"]]
    if len(sys.argv) > 1:
        bundles = Path(sys.argv[1]).resolve()
        for name, exe in [("VIctory-SebMac", "VIctory-SebMac"), ("VIctory Metal Launcher", "VIctory")]:
            commands.append([bundles / (name + ".app") / "Contents/MacOS" / exe, "--dry-run", "R7"])
    for command in commands:
        output = subprocess.check_output(command, env=env, text=True)
        for profiler in ("METAL_GPU_TIMES", "METAL_CPU_TIMES", "METAL_QUEUE_STATS",
                         "METAL_SEND_REPORT", "METAL_DELIVERY_LOG", "DSTORAGE_STATS"):
            assert f"VICTORY_{profiler}=" not in output, profiler
        for marker in ("VICTORY_INPUT_WATCH=0", "VICTORY_CRASH_TRAIL=0", "VICTORY_OUTPUT=1920x1080", "VICTORY_FRAMEGEN=mvfg", "VICTORY_CPU_LOAD=0",
                       "VICTORY_BCPACK_TABLES=Z:", f"R7 {pack['RELEASE']} verified SHA-256", "game_scarlett_master.exe"):
            assert marker in output, (marker, output)
    assert not play.parent.exists() and not lock.exists()
    for value in ("0", "1"):
        supplied = dict(env, VICTORY_METAL_CPU_TIMES=value, VICTORY_METAL_GPU_TIMES=value)
        output = subprocess.check_output(["sh", "tools/macos/victory.sh", "--help"], cwd=runtime,
                                         env=dict(supplied, FORJAVI_DRY_RUN="1"), text=True)
        for label in ("CPU", "GPU"):
            assert (f"VICTORY_METAL_{label}_TIMES=" in output) == (value == "1"), value
    # Keep checking the controller driver when rolling back to any prior release that requires it.
    # Even a consistent list of all other hashes must fail on the missing entry.
    listing = runtime / "RELEASE.sha256"
    metadata = runtime / "PROVENANCE.txt"
    original_list, original_metadata = listing.read_text(), metadata.read_text()
    for version in driver_releases:
        metadata.write_text(original_metadata.replace(f"Runtime release {pack['RELEASE']}", f"Runtime release {version}"))
        rows = [row for row in original_list.splitlines() if not row.endswith(("/winebus.so", "  PROVENANCE.txt"))]
        rows.append(f"{pack['digest'](metadata)}  PROVENANCE.txt")
        listing.write_text("\n".join(rows) + "\n")
        for command in commands:
            reject(command, env, "Incomplete file list")
    listing.write_text(original_list)
    metadata.write_text(original_metadata)
    manifest = (runtime / "RELEASE.sha256").rename(home / "manifest")
    reject(launch, env, "Missing RELEASE.sha256")
    manifest.rename(runtime / "RELEASE.sha256")
    server = runtime / "target/wine-cx/bin/wineserver"
    server.chmod(0o644)
    reject(launch, env, "non-executable R7 dependency")
    server.chmod(0o755)
    for key in ("SEBMAC_RUNTIME", "VICTORY_GAME_DIR", "VICTORY_BCPACK_TABLES"):
        reject(launch, {**env, key: "relative/path"}, f"{key} must be an absolute macOS path")
    reject(launch, env, "Missing local BCPack tables")
    support.mkdir(parents=True, exist_ok=True)
    reject(launch, dict(env, VICTORY_BCPACK_TABLES=str(support)), "Missing local BCPack tables")
    tables = support / "bcpack-tables.bin"
    tables.write_text("synthetic tables\n")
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
    tables.write_bytes(bytes(77_982))  # Correct length, wrong digest.
    reject(launch, env, "Incompatible BCPack tables")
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
