#!/usr/bin/env python3
"""mac: serialized, matched game runs of several Zver checkouts, each as the launcher starts it.

Usage: tools/macos/zver-trial.py <name> <arm> [<arm> ...]
  <arm>: <tag>@<checkout>[:SWITCH=VALUE[+SWITCH=VALUE...]]   SWITCH=- unsets it.
  The arms run in the order given, one at a time (write A B B A for a balanced pair).

Every run starts from the same state: the switches of the launcher script ZT_LAUNCH (ZverR2.sh), then the arm's;
a fresh clone of the Wine prefix (with the save) and of the warm shader cache in ZT_SEEDS. An arm's ZT_CACHE=<dir>
(absolute, or a name in ZT_SEEDS) is another warm cache to clone; ZT_KEEP_CACHE=<name> keeps the run's cache there
under that new name: the warm-up of a switch that changes translations, whose own numbers do not count.
ZT_PROFILE=<file> (in the checkout; first in the arm) takes the switches of that file's export lines instead of the
launcher script's. Only the clones are written to, and they are removed after the run. Real controllers are left
out (VICTORY_HOST_PADS=0) unless an arm sets it to 1: one in use moved the scene in two runs of 18 December. The run is
tools/macos/bounded-run.sh of the arm's checkout: it waits for thermal pressure 0, and ends as soon as the
measured window is over (ZV_AFTER_WORLD). Before it, the Mac has to be quiet: everything that runs takes less than a
core together in three samples 5 s apart (waited for up to ZT_SETTLE_MAX s, 600; `busy_before` is the last sum in %).
Keep ZT_LAB out of folders iCloud Drive syncs: its daemons scanned every run's clones there, beside the run. The launcher's Wine lock is held meanwhile, so neither starts beside
the other.

The results go to ZT_OUT/<name>.jsonl, one line a run: fps-window.py's numbers and, from the summaries' frame
histograms, the median (linear within its bucket), how many of the window's frames took 100 ms or more, the 99th
percentile and the 1% low; and the same
rates over its still part (`still`), which also shows a run somebody played in, or one the processor held up
(`still_wait_ms`, the frame time less the GPU's: 2 ms in a quiet run); `other_cores`, what ran beside the game.
"""
import collections
import datetime as dt
import json
import os
import re
import shlex
import shutil
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

HOME = Path.home()
SKY = Path(os.getenv("SEBMAC_LEGACY_ROOT", HOME / "Library/Application Support/VIctory-SebMac/legacy"))
LAB = Path(os.getenv("ZT_LAB", HOME / "zver-r3-lab"))
SEEDS = Path(os.getenv("ZT_SEEDS", LAB / "seeds"))
OUT = Path(os.getenv("ZT_OUT", LAB / "results"))
LAUNCH = Path(os.getenv("ZT_LAUNCH", SKY / "launcher-zver-r2/ZverR2.sh"))
LOCK = HOME / "Library/Caches/victory-macos/harness/wine.lock"
SKIP, SECONDS = 10, 40
ANSI = re.compile(r"\x1b\[[0-9;]*m")


def launcher_switches():
    """The switches and the game's arguments of the launcher's own script."""
    text = LAUNCH.read_text()
    env = {}
    for line in text.splitlines():
        if line.startswith("export "):
            for word in shlex.split(line)[1:]:
                k, _, v = word.partition("=")
                env[k] = v
    words = shlex.split(text[text.index(" VICTORY_FRAMEGEN=mvfg"):].replace("\\\n", ""))
    cut = words.index("/bin/sh")
    for word in words[:cut]:
        k, _, v = word.partition("=")
        env[k] = v
    env = {k: v.replace("$HOME", str(HOME)) for k, v in env.items() if k.startswith("VICTORY_")}
    return env, words[cut + 2:]


def exports(path):
    """The VICTORY_ switches of a shell file's export lines."""
    env = {}
    for line in Path(path).read_text().splitlines():
        if line.startswith("export "):
            for word in shlex.split(line, comments=True)[1:]:
                k, _, v = word.partition("=")
                if k == "VICTORY_GAME_DIR" and v == "${VICTORY_GAME_DIR:-$HOME/Games/VIctory/game-view}":
                    v = os.getenv(k) or str(HOME / "Games/VIctory/game-view")
                env[k] = v.replace("$HOME", str(HOME))
    return {k: v for k, v in env.items() if k.startswith("VICTORY_")}


def still(log):
    """15 to 45 s after the world came, where the scene of the launcher's save stands still with nobody at the controls:
    the real fps, the GPU time a frame, and how far its 5 s means lie apart (over 3 ms: not the same scene throughout)."""
    t0, rows = None, []
    for raw in open(log, errors="replace"):
        line = ANSI.sub("", raw) if "metal frame summary" in raw else ""
        if "metal frame summary frame=" not in line:
            continue
        t = dt.datetime.fromisoformat(line.split("Z")[0])
        gpu = float(re.search(r"gpu_ms=([\d.]+)", line)[1])
        if t0 is None and gpu >= 20:
            t0 = t
        if t0 is not None and 14 <= (t - t0).total_seconds() <= 46:
            rows.append((t, int(re.search(r"frame=(\d+)", line)[1]), gpu, float(re.search(r"frame_ms=([\d.]+)", line)[1])))
    if len(rows) < 3:
        return {}
    gpu = [r[2] for r in rows[1:]]
    return {"still_fps": round((rows[-1][1] - rows[0][1]) / (rows[-1][0] - rows[0][0]).total_seconds(), 2),
            "still_gpu_ms": round(sum(gpu) / len(gpu), 2),
            "still_wait_ms": round(sum(r[3] - r[2] for r in rows[1:]) / len(gpu), 1), "still_spread": round(max(gpu) - min(gpu), 1)}


def other_cores(log):
    """The cores taken beside the game over the run (VICTORY_CPU_LOAD's summary), or None."""
    for raw in open(log, errors="replace"):
        if "cpu_load summary" in raw:
            m = re.findall(r"(?:user_other|host_other) mean=([\d.]+)", ANSI.sub("", raw))
            return round(sum(map(float, m)), 2) if m else None


def settle():
    """Waits for a quiet Mac; the seconds it took and the load then, in % of a core."""
    good, start = 0, time.time()
    while True:
        busy = sum(map(float, sp.run(["ps", "-Ao", "pcpu="], text=True, stdout=sp.PIPE).stdout.replace(",", ".").split()))
        good = good + 1 if busy < 100 else 0
        waited = time.time() - start
        if good == 3 or waited > float(os.getenv("ZT_SETTLE_MAX", "600")):
            return {"settle_s": round(waited), "busy_before": round(busy)}
        time.sleep(5)


def histogram(log):
    """The window's frame times: {upper bound in ms: frames}, as fps-window.py anchors it."""
    t0, hist, first = None, collections.Counter(), True
    for raw in open(log, errors="replace"):
        line = ANSI.sub("", raw)
        if "metal frame summary frame=" not in line:
            continue
        t = dt.datetime.fromisoformat(line.split("Z")[0])
        if t0 is None:
            if float(re.search(r"gpu_ms=([\d.]+)", line)[1]) < 20:
                continue
            t0 = t
        s = (t - t0).total_seconds()
        if not SKIP <= s <= SKIP + SECONDS:
            continue
        if first:  # its frames came before the window
            first = False
            continue
        m = re.search(r"frame_hist=(\S+)", line)
        for k, v in re.findall(r"(\d+|\+):(\d+)", m[1] if m else ""):
            hist[999 if k == "+" else int(k)] += int(v)
    return hist


def median_ms(hist):
    """The median frame time, taken as linear within its bucket (a bucket is named by its upper edge)."""
    half, seen, low = sum(hist.values()) / 2, 0, 0
    for k in sorted(hist):
        if hist[k] and seen + hist[k] >= half:
            return low + (k - low) * (half - seen) / hist[k]
        seen, low = seen + hist[k], k


def tail(hist):
    n = sum(hist.values())
    if not n:
        return {}
    above = lambda ms: sum(v for k, v in hist.items() if k > ms)
    p99 = next(k for k in sorted(hist) if above(k) <= 0.01 * n)
    worst = max(1, round(n * 0.01))
    left, total = worst, 0.0
    for k in sorted(hist, reverse=True):
        take = min(left, hist[k])
        total += take * k
        left -= take
        if not left:
            break
    return {"frames": n, "median_fps": round(1000 / median_ms(hist), 2), "over100": above(100), "p99_ms": p99, "low1_fps": round(1000 * worst / total, 2)}


def run(name, i, arm, base, args):
    head, _, rest = arm.partition(":")
    tag, _, checkout = head.partition("@")
    checkout = Path(checkout).expanduser()
    checkout = checkout if checkout.is_absolute() else SKY / checkout
    env = {k: v for k, v in os.environ.items() if not k.startswith(("VICTORY_", "RUST_LOG"))}
    env.update(base)
    cache, keep = SEEDS / "cache", None
    for kv in filter(None, rest.split("+")):
        k, _, v = kv.partition("=")
        if k == "ZT_CACHE":
            cache = SEEDS / Path(v).expanduser()
        elif k == "ZT_KEEP_CACHE":
            keep = SEEDS / v
            if keep.exists():
                sys.exit(f"zver-trial: {keep} exists already")
        elif k == "ZT_PROFILE":
            env = {a: b for a, b in env.items() if not a.startswith("VICTORY_")}
            env.update(exports(checkout / v))
        elif v == "-":
            env.pop(k, None)
        else:
            env[k] = v
    env.setdefault("VICTORY_HOST_PADS", "0")
    if sp.run(["pgrep", "-f", r"victory\.exe run |wine-cx/.*bin/wineserver"], stdout=sp.DEVNULL).returncode == 0:
        sys.exit("zver-trial: another game or wineserver is running")
    LOCK.mkdir()
    mark = f"{os.getpid()} game\n"
    (LOCK / "owner").write_text(mark)
    try:
        with tempfile.TemporaryDirectory(prefix="run-", dir=LAB) as d:
            sp.run(["cp", "-cpR", str(SEEDS / "prefix"), d + "/prefix"], check=True)
            sp.run(["cp", "-cpR", str(cache), d + "/cache"], check=True)
            env.update(VICTORY_METAL_CACHE=d + "/cache", WINEPREFIX=d + "/prefix", FORJA_TAG=f"{name}-{i}-{tag}",
                       ZV_WINDOW=f"--skip {SKIP} --seconds {SECONDS}")
            env.setdefault("ZV_AFTER_WORLD", str(SKIP + SECONDS + 6))
            env.setdefault("ZV_RUN_SECONDS", "240")
            quiet = settle()
            r = sp.run(["tools/macos/bounded-run.sh", *args], cwd=checkout, env=env, text=True, stdout=sp.PIPE, stderr=sp.STDOUT)
            sp.run([str(checkout / "target/wine-cx/bin/wineserver"), "-w"], env=env, timeout=60)
            if keep and r.returncode == 0:
                os.rename(d + "/cache", keep)
    finally:
        if (LOCK / "owner").read_text() == mark:
            shutil.rmtree(LOCK)
    row = {"name": name, "run": i, "tag": tag, "checkout": checkout.name, "switches": rest, "exit": r.returncode,
           "at": time.strftime("%Y-%m-%d %H:%M:%S"), **quiet}
    for line in r.stdout.splitlines():
        if line.startswith("kv "):
            row.update(kv.partition("=")[::2] for kv in line[3:].split(" ") if "=" in kv)
        if line.startswith("bounded-run: stopped"):
            row["stopped"] = line[len("bounded-run: "):]
    if row.get("log"):
        row.update(tail(histogram(row["log"])))
        row.update(still(row["log"]), other_cores=other_cores(row["log"]))
    else:
        row["output"] = r.stdout[-1500:]
    with (OUT / f"{name}.jsonl").open("a") as f:
        f.write(json.dumps(row) + "\n")
    keys = "tag exit settle_s busy_before other_cores still_fps still_gpu_ms still_wait_ms still_spread real_fps median_fps low1_fps p99_ms worst_ms over100 frames gpu_ms frame_ms gen_share noinput_share shown_fps off_mid_ms waiting_max cb_failures unhandled_exceptions stopped output"
    print(" ".join(f"{k}={row[k]}" for k in keys.split() if k in row), flush=True)
    return r.returncode


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    OUT.mkdir(parents=True, exist_ok=True)
    base, args = launcher_switches()
    for i, arm in enumerate(sys.argv[2:], 1):
        if run(sys.argv[1], i, arm, base, args) in (4, 5):
            sys.exit("zver-trial: the run was not started: stopping")


if __name__ == "__main__":
    main()
