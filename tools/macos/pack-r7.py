"""Stage a verified local runtime for launcher development. Never publish its contents."""
import argparse
import datetime
import hashlib
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_DEST = Path.home() / "Library/Application Support/VIctory-SebMac/runtime-dev"
BINARY = "target/x86_64-pc-windows-gnullvm/release/victory.exe"
FILES = [
    BINARY, "target/metal-forja/x86_64-windows/victory_metal.dll",
    "target/metal-forja/x86_64-unix/victory_metal.so", "target/dxc-d3dmetal",
    "target/wine-cx", "tools/macos/forjavi-play.sh", "tools/macos/play-main-mac.sh",
    "tools/macos/victory.sh", "tools/macos/cpu-load.py", "tools/macos/zver-r7.sh",
    "tools/macos/bounded-run.sh", "tools/macos/fps-window.py",
]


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


def freeze(folder):
    """Make the staged scripts independent of Cargo, git and the source checkout."""
    p = folder / "victory.sh"
    s = splice(p.read_text(), "export PATH=", 'if [ -z "${WINE:-}" ]', "export FORJAVI_NO_BUILD=1\n")
    s = splice(s, '    [ -x "$WINE" ] || WINE=', '\nfi', "")
    s = splice(s, "# FORJAVI_NO_BUILD=1:", "# VICTORY_SET=", 'target_dir="$ROOT/target"\n')
    s = splice(s, "# VICTORY_METAL=1:", "# mac: VICTORY_QOS",
               'set -- "$WINE" "$target_dir/$TARGET/release/victory.exe" "$@"\n')
    p.write_text(s)

    p = folder / "forjavi-play.sh"
    s = splice(p.read_text(), "#!/bin/sh", "R=$(cd", "#!/bin/sh\nset -e\n")
    s = splice(s, "# What runs is what was built", "# FORJAVI_DRY_RUN=1: nothing is built", '''
[ "$B" = metal-forja ] && [ "${ZV_REBUILD:-0}" = 0 ] && [ -z "${CARGO_TARGET_DIR:-}" ] ||
    { echo "Only the packaged runtime is supported" >&2; exit 3; }
verdict() {
    /usr/bin/shasum -a 256 -c --status RELEASE.sha256 ||
        { echo "R7 verification failed" >&2; exit 3; }
    warning=
    header="forjavi-play: VIctory-SebMac R7 dev verified SHA-256 $(/usr/bin/shasum -a 256 RELEASE.sha256 | cut -c1-64)
"
}

''')
    s = splice(s, '    if [ "${ZV_REBUILD', '    [ "${VICTORY_CPU_LOAD',
               """    verdict
    printf '%s' "$header"
""")
    s = splice(s, "# The run before must be gone", "alive() {", "# Wait without killing Wine.\n")
    s = s.replace('[ "${ZV_REBUILD:-0}" != 1 ] || rebuild', '')
    if 'wineserver" -k' in s or "|| rebuild" in s:
        raise ValueError("unexpected build or process control in frozen wrapper")
    p.write_text(s)
    for script in folder.glob("*.sh"):
        subprocess.run(["sh", "-n", script], check=True)


def stage(source, dest):
    if source == ROOT:
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
        dirty = subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT)
    else:
        commit, dirty = "synthetic-fixture", True
    for item in FILES:
        (source / item).resolve(strict=True)
    dest.mkdir(parents=True, exist_ok=False)
    for item in FILES:
        target = dest / item
        target.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["/bin/cp", "-cpRP", (source / item).resolve(), target], check=True)
    freeze(dest / "tools/macos")
    with (dest / "PROVENANCE.txt").open("x") as f:
        print("VIctory-SebMac R7 dev", datetime.datetime.now(datetime.timezone.utc).isoformat(), file=f)
        print("Checkout at staging", commit, "dirty" if dirty else "clean", file=f)
        for name in ["Cargo.lock", "tools/macos/metal-bridge.sh", "tools/macos/zver-r7.sh"]:
            print(digest(ROOT / name), name, file=f)
    with (dest / "RELEASE.sha256").open("x") as manifest:
        for path in sorted(dest.rglob("*")):
            if path.is_symlink() or not path.is_file() or path == dest / "RELEASE.sha256":
                continue
            print(digest(path), path.relative_to(dest), sep="  ", file=manifest)
    print(dest, digest(dest / "RELEASE.sha256"))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("destination", type=Path, nargs="?", default=DEFAULT_DEST)
    stage(ROOT, cli.parse_args().destination.absolute())
