"""Stage a verified local runtime for launcher development. Never publish its contents."""
import argparse
import datetime
import hashlib
import mmap
import os
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
# The launcher (Builds.releases) and its start.sh tell a runtime by this name.
RELEASE = "v0.2.3"
DEFAULT_DEST = Path.home() / "Library/Application Support/VIctory-SebMac/runtime-dev"
BINARY = "target/x86_64-pc-windows-gnullvm/release/victory.exe"
BINARIES = (BINARY, "target/metal-forja/x86_64-windows/victory_metal.dll",
            "target/metal-forja/x86_64-unix/victory_metal.so")
# Keep in sync with the stamp inputs in build-stamped.sh.
EXE_SOURCES = ("crates", "apps", "Cargo.toml", "Cargo.lock", "launcher/app/Resources/first-pipelines.txt", ":(exclude,glob)crates/*/examples/**")
# Under crates, so both the executable stamp and bridge-only reuse cover it.
OPUS_LICENSE = "crates/victory-hle/src/opus/LICENSE"
BRIDGE_SOURCES = ("tools/macos/metal-bridge.sh", "tools/macos/metal-bridge-mach.sh", "tools/macos/metal-contact-rays.sh", "tools/macos/gnullvm-cc.sh")
WINE = "target/wine-cx"
FRAMEWORK = f"{WINE}/lib/external/D3DMetal.framework/Versions/A"
WINE_STAMP = f"{WINE}/.victory-patches"
WINE_BUILD = "tools/macos/build-crossover-wine.sh"
WINE_SOURCES = (WINE_BUILD, "tools/macos/patches", "tools/macos/patches-optional")
WINE_UPGRADE = (
    WINE_STAMP, f"{WINE}/bin/wineserver", f"{WINE}/lib/libSDL2-2.0.0.dylib",
    *(f"{WINE}/lib/wine/x86_64-unix/{name}.so" for name in ("ntdll", "winemac", "winebus")),
    *(f"{WINE}/lib/wine/x86_64-windows/{name}.dll" for name in ("ntdll", "setupapi", "mmdevapi")),
)
WINE_FILES = (
    *WINE_UPGRADE, f"{WINE}/bin/wine",
    f"{WINE}/lib/wine/x86_64-windows/winemac.drv",
    f"{FRAMEWORK}/D3DMetal", f"{FRAMEWORK}/Resources/libmetalirconverter.dylib",
    f"{FRAMEWORK}/Resources/libdxcompiler.dylib",
)
EXECUTABLES = {
    f"{WINE}/bin/wine", f"{WINE}/bin/wineserver", "target/dxc-d3dmetal",
    "tools/macos/forjavi-play.sh", "tools/macos/play-main-mac.sh", "tools/macos/victory.sh",
}
FILES = [
    *BINARIES, "target/dxc-d3dmetal",
    WINE, "tools/macos/forjavi-play.sh", "tools/macos/play-main-mac.sh",
    "tools/macos/victory.sh", "tools/macos/cpu-load.py", "tools/macos/zver-r7.sh",
    "tools/macos/bounded-run.sh", "tools/macos/fps-window.py",
]
WRAPPERS = tuple(name for name in FILES if name.startswith("tools/"))
FEATURES = ("mod-menu-v1", "max-visuals-v1")


def check_features(root):
    """Guard against version labels or profile exports attached to old binaries."""
    profile = (root / "tools/macos/zver-r7.sh").read_text().splitlines()
    for switch, value in (("VICTORY_MOD_MENU", "1"), ("VICTORY_FRAMEGEN_HAND", "1"), ("VICTORY_FRAMEGEN_ORDER", "0"),
                          ("VICTORY_FRAMEGEN_CABIN", "1"), ("VICTORY_FRAMEGEN_TRAFFIC", "2"), ("VICTORY_FRAMEGEN_SHADE", "2"),
                          ("VICTORY_FRAMEGEN_LAMP", "2"), ("VICTORY_METAL_PREPARE_R7", "1")):
        if [line.split("#")[0].strip() for line in profile if line.startswith(f"export {switch}=")] != [f"export {switch}={value}"]:
            raise ValueError(f"Missing or conflicting profile default for {switch}")
    for path, tokens in (
        (BINARY, (b"VICTORY_MOD_MENU", b"VICTORY_METAL_PREPARE_R7")),
        (BINARIES[2], (b"Victory-SebMac Mod Menu", b"VICTORY_FRAMEGEN_HAND", b"VICTORY_FRAMEGEN_ORDER",
                       b"VICTORY_FRAMEGEN_CABIN", b"VICTORY_FRAMEGEN_TRAFFIC",
                       b"VICTORY_METAL_UPSCALE_QHD", b"VICTORY_METAL_CONTACT_RAYS")),
    ):
        with (root / path).open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as image:
            for token in tokens:
                if image.find(token) < 0:
                    raise ValueError(f"Missing runtime feature in {path}: {token.decode()}")


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def splice(text, start, end, replacement):
    left = text.index(start)
    right = text.index(end, left + len(start))
    return text[:left] + replacement + text[right:]


def frozen_wrappers(folder):
    """Return the exact bytes allowed to differ from the source checkout."""
    s = splice((folder / "victory.sh").read_text(), "export PATH=", 'if [ -z "${WINE:-}" ]', "export FORJAVI_NO_BUILD=1\n")
    s = splice(s, '    [ -x "$WINE" ] || WINE=', '\nfi', "")
    s = splice(s, "# FORJAVI_NO_BUILD=1:", "# VICTORY_SET=", 'target_dir="$ROOT/target"\n')
    s = splice(s, "# VICTORY_METAL=1:", "# mac: VICTORY_QOS",
               'set -- "$WINE" "$target_dir/$TARGET/release/victory.exe" "$@"\n')
    victory = s.encode()

    p = folder / "forjavi-play.sh"
    s = splice(p.read_text(), "#!/bin/sh", "R=$(cd", "#!/bin/sh\nset -e\n")
    s = splice(s, "# What runs is what was built", "# FORJAVI_DRY_RUN=1: nothing is built", '''
[ "$B" = metal-forja ] && [ "${ZV_REBUILD:-0}" = 0 ] && [ -z "${CARGO_TARGET_DIR:-}" ] ||
    { echo "Only the packaged runtime is supported" >&2; exit 3; }
verdict() {
    /usr/bin/shasum -a 256 -c --status RELEASE.sha256 ||
        { echo "R7 verification failed" >&2; exit 3; }
    warning=
    header="forjavi-play: VIctory-SebMac R7 RELEASE verified SHA-256 $(/usr/bin/shasum -a 256 RELEASE.sha256 | cut -c1-64)
"
}

'''.replace("R7 RELEASE ", f"R7 {RELEASE} "))
    s = splice(s, '    if [ "${ZV_REBUILD', '    [ "${VICTORY_CPU_LOAD',
               """    verdict
    printf '%s' "$header"
""")
    s = splice(s, "# The run before must be gone", "alive() {", "# Wait without killing Wine.\n")
    s = s.replace('[ "${ZV_REBUILD:-0}" != 1 ] || rebuild', '')
    if 'wineserver" -k' in s or "|| rebuild" in s:
        raise ValueError("unexpected build or process control in frozen wrapper")
    return {"victory.sh": victory, "forjavi-play.sh": s.encode()}


def freeze(folder):
    """Make the staged scripts independent of Cargo, git and the source checkout."""
    for name, content in frozen_wrappers(folder).items():
        (folder / name).write_bytes(content)
    for script in folder.glob("*.sh"):
        subprocess.run(["sh", "-n", script], check=True)


def check_inputs(root):
    # A directory alone can be a partial Wine install. Check again after
    # copying because cp -P preserves links and the manifest skips them.
    wine = (root / WINE).resolve(strict=True)
    for item in [*FILES, *WINE_FILES]:
        if item == WINE:
            continue
        path = root / item
        resolved = path.resolve(strict=True)
        if item in WINE_FILES and wine not in resolved.parents:
            raise ValueError(f"Wine dependency outside the packaged tree: {item}")
        # Even an internal link, including a linked parent, leaves the required
        # path out of RELEASE.sha256. Both launcher checks require that path.
        if item in WINE_FILES and resolved != wine / Path(item).relative_to(WINE):
            raise ValueError(f"Required Wine dependency uses a link: {item}")
        if not path.is_file() or not os.access(path, os.R_OK) or not path.stat().st_size:
            raise ValueError(f"Expected a readable, nonempty file: {item}")
        if item in EXECUTABLES and not os.access(path, os.X_OK):
            raise PermissionError(f"Not executable: {item}")


def build_identity(source):
    """The frozen wrapper cannot ask git whether the staged binaries are current."""
    def metadata(name):
        path = source / name
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"Missing or redirected {name}")
        return path.read_text(encoding="utf-8").splitlines()

    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip()
    lines = metadata("target/build-manifest.txt")
    if len(lines) != 5 + len(BINARIES) or lines[0] != f"commit={commit}":
        raise ValueError("Incomplete build manifest or wrong checkout revision")
    exe = re.fullmatch(r"victory\.exe sources: clean(?:, unchanged since it was built from ([0-9a-f]{40}(?:[0-9a-f]{24})?))?", lines[1])
    if not exe or lines[2] != "bridge sources: clean":
        raise ValueError("Build manifest requires clean executable and bridge sources")
    built_from = exe.group(1) or commit
    for name, revision in ((BINARY + ".stamp", built_from), ("target/metal-forja/build.stamp", commit)):
        stamp = metadata(name)
        if stamp[:2] != [f"commit={revision}", "tree=clean"]:
            raise ValueError(f"Wrong revision or source state in {name}")
    # ZV_BRIDGE_ONLY=1 may legitimately keep an earlier executable.
    if built_from != commit and subprocess.run(
        ["git", "diff", "--quiet", built_from, commit, "--", *EXE_SOURCES], cwd=source
    ).returncode:
        raise ValueError("Executable sources changed since the previous build")
    if subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=all"], cwd=source):
        raise ValueError("Checkout has uncommitted changes")

    # Check the stamp written by setup.sh. Accept either supported controller
    # build even if the build-time option is no longer set in the packer's shell.
    stamp = metadata(WINE_STAMP)
    for ble in ("0", "1"):
        if ble == "1" and not (source / "tools/macos/patches-optional/winebus-xbox-ble.patch").is_file():
            continue
        want = subprocess.check_output(
            ["zsh", "-f", WINE_BUILD, "--stamp"], cwd=source, text=True,
            env=dict(os.environ, VICTORY_WINE_XBOX_BLE=ble),
        ).strip()
        if re.fullmatch("[0-9a-f]{64}", want) and stamp == [want]:
            break
    else:
        raise ValueError("Wine patch set differs from this checkout. Rebuild Wine with setup.sh")

    expected = {}
    for line in lines[5:]:
        value, _, name = line.partition("  ")
        if name not in BINARIES or name in expected or not re.fullmatch("[0-9a-f]{64}", value):
            raise ValueError("Invalid binary hashes in target/build-manifest.txt")
        expected[name] = value
    # Pin the upgraded components across the copy, including the stamp.
    expected.update((name, digest(source / name)) for name in (*WINE_FILES, "target/dxc-d3dmetal", *WRAPPERS))
    return commit, expected


def opus_notice(source, commit):
    # Use the exact bytes from the same clean revision checked by build_identity.
    # A staged notice is prose, never another release or feature declaration.
    path = source / OPUS_LICENSE
    if not path.is_file() or path.resolve() != source.resolve() / OPUS_LICENSE:
        raise ValueError("Missing or redirected Opus license")
    notice = subprocess.check_output(["git", "cat-file", "blob", f"{commit}:{OPUS_LICENSE}"], cwd=source)
    if not notice.strip() or notice != path.read_bytes():
        raise ValueError("Opus license differs from the stamped source")
    text = notice.decode("utf-8")
    if any(line.startswith(("Runtime release ", "Runtime feature ")) for line in text.splitlines()):
        raise ValueError("Unexpected runtime declaration in Opus license")
    return text


def copy_runtime(source, dest, commit, expected):
    frozen = frozen_wrappers(source / "tools/macos")
    for item in FILES:
        target = dest / item
        target.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["/bin/cp", "-cpRP", (source / item).resolve(), target], check=True)
    check_inputs(dest)
    for name in WRAPPERS:
        if digest(dest / name) != expected[name]:
            raise ValueError(f"Wrapper changed before freezing: {name}")
    freeze(dest / "tools/macos")
    with (dest / "PROVENANCE.txt").open("x", encoding="utf-8", newline="") as f:
        print("VIctory-SebMac R7", RELEASE, datetime.datetime.now(datetime.timezone.utc).isoformat(), file=f)
        print("Checkout at staging", commit, "clean", file=f)
        print("Runtime release", RELEASE, file=f)
        for feature in FEATURES:
            print("Runtime feature", feature, file=f)
        print("Wine patch set", (dest / WINE_STAMP).read_text().strip(), file=f)
        for name in ["Cargo.lock", *BRIDGE_SOURCES, "tools/macos/zver-r7.sh"]:
            print(digest(source / name), name, file=f)
        f.write("\nThis runtime includes code from opus-pure 0.2.4.\n\n")
        f.write(opus_notice(source, commit))
    # Compare exactly the bytes used for RELEASE.sha256 with the *original*
    # build manifest, even if another build finished while Wine was copied.
    hashes = {str(path.relative_to(dest)): digest(path) for path in sorted(dest.rglob("*"))
              if not path.is_symlink() and path.is_file()}
    staged = dict(expected)
    staged.update(("tools/macos/" + name, hashlib.sha256(content).hexdigest()) for name, content in frozen.items())
    for name, value in staged.items():
        if hashes.get(name) != value:
            raise ValueError(f"Binary changed during staging: {name}")
    check_features(dest)
    if build_identity(source) != (commit, expected):
        raise ValueError("Checkout or build changed during staging")
    with (dest / "RELEASE.sha256").open("x") as manifest:
        for name, value in hashes.items():
            print(value, name, sep="  ", file=manifest)


def stage(source, dest):
    if dest.exists() or dest.is_symlink():
        raise FileExistsError(dest)
    check_inputs(source)
    commit, expected = build_identity(source)
    for name, value in expected.items():
        if digest(source / name) != value:
            raise ValueError(f"Binary differs from target/build-manifest.txt: {name}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".r7-", dir=dest.parent) as folder:
        staged = Path(folder) / "runtime"
        staged.mkdir()
        copy_runtime(source, staged, commit, expected)
        dest.mkdir()  # Reserve the name exclusively before the same-volume rename.
        staged.rename(dest)
    print(dest, digest(dest / "RELEASE.sha256"))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("destination", type=Path, nargs="?", default=DEFAULT_DEST)
    try:
        stage(ROOT, cli.parse_args().destination.absolute())
    except ValueError as error:
        cli.error(f"{error}. Check your inputs and run sh tools/macos/build-stamped.sh in a clean checkout.")
    except (OSError, subprocess.CalledProcessError) as error:
        cli.error(str(error))
