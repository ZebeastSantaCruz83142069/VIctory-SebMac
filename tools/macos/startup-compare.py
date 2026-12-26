#!/usr/bin/env python3
"""mac: how far each start got, side by side, and the first step a failed one never reached.

Usage: tools/macos/startup-compare.py <good log> [<log>...] [--patience S] [--json]

- The first log is the reference; each later one is held against it.
- A step is a line the runtime writes once a start has got that far (STEPS). Times are seconds after the log's
  first timestamped line. The order is the one good starts reach them in (close neighbours can swap).
- "stopped before X": X is the first step the reference reached and this start did not, though its log goes on for
  --patience seconds (30) or three times the reference's own wait, whichever is longer. A log that ends sooner says
  nothing about X: "ended early".
- "slow at X": the start got there, but waited 5 s or more and three times as long as the reference for it.
- Meanwhile: what went on after the last step. A start can go on presenting while its loading stands still.
- Switches that differ from the reference's are named. A value that holds a path is not shown, and nothing is taken
  from a line that names the machine or the player.
The exit status is 0 if every start reached the last step the reference did, else 1.
"""
import argparse
import datetime as dt
import json
import re
import sys
from pathlib import Path

ANSI = re.compile(r"\x1b\[[0-9;]*m")
STAMP = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{1,6})\d*Z\s")
SWITCH = re.compile(r"^switch\s+(VICTORY_\w+)=(.*)$")
NAMED = re.compile(r"^\d{8}_(\d\d)(\d\d)(\d\d)")
# (key, what it means, the line that says so)
STEPS = [(key, name, re.compile(line)) for key, name, line in (
    ("runtime", "game runtime started", r"InitializeApiImplEx2 .*\bflags=2\b"),
    ("input", "controller layer up", r"\bGameInputCreate\b"),
    ("file", "first storage file opened", r"dstorage: file opened"),
    ("reads", "first 1,024 storage reads done", r"dstorage: inflate cache .*\brequests=\d+"),
    ("idle", "idle loading threads made", r"the title set a thread's priority .*\basked=-15\b"),
    ("sound", "sound connected", r"audio DSP connected"),
    ("reader", "first read ordered by an idle thread", r"is lifted .*\bpart=Orderer\b"),
    ("lookup", "network lookup answered", r"network name lookup blocked"),
    ("user", "local player registered", r"\bXUserAddAsync\b"),
    ("upscaler", "upscaler made", r"the title made an upscaler context"),
    ("menu", "menu seen", r"VICTORY_KEYS menu: \w+ press 1 at"),
    ("world", "first upscaled frame of the world", r"FidelityFX: first upscaling recorded"),
    ("play", "world drawn for two reports running", r"(?!)"),
)]
KEYS = [key for key, _, _ in STEPS]
NAMES = {key: name for key, name, _ in STEPS}
SUMMARY = re.compile(r"metal frame summary frame=(\d+) fps=([\d.]+) frame_ms=[\d.]+ gpu_ms=([\d.]+)")
FIELD = re.compile(r"\b(pipelines_waiting|gpu_errors)=(\d+)")
READS = re.compile(r"dstorage: inflate cache .*\brequests=(\d+)")
MADE = re.compile(r"host pipelines all made .*\bstarted_early=(\d+)")
IDLE = re.compile(r"\bthread=(\d+) asked=-15 given=(-?\d+)")
LIFT = re.compile(r"\bis lifted thread=(\d+) part=Orderer asked=-15\b")
FLOOR = re.compile(r'startup floor ended why="([^"]+)"')
UP = re.compile(r"time since boot at this start up_s=(\d+)")
WORLD_GPU_MS = 20  # fps-window.py's anchor


def read(lines):
    """One log: when it reached each step, and what it counted meanwhile."""
    run = dict(steps={}, switches={}, end=0.0, frames=[], reads=[], pipelines=[], idle={}, floor=None, up=None)
    first, now, busy = None, 0.0, 0
    for raw in lines:
        line = ANSI.sub("", raw.rstrip("\r\n"))
        m = STAMP.match(line)
        if m:
            at = dt.datetime.fromisoformat(m[1])
            first = first or at
            now = run["end"] = (at - first).total_seconds()
        else:
            m = SWITCH.match(line)
            if m:
                run["switches"][m[1]] = m[2]
            continue
        for key, _, pattern in STEPS:
            if key not in run["steps"] and pattern.search(line):
                run["steps"][key] = now
        if m := SUMMARY.search(line):
            more = {k: int(v) for k, v in FIELD.findall(line)}
            run["frames"].append((now, int(m[1]), float(m[2]), more.get("gpu_errors", 0), more.get("pipelines_waiting", 0)))
            busy = busy + 1 if float(m[3]) >= WORLD_GPU_MS else 0
            if busy == 2:
                run["steps"].setdefault("play", now)
        elif m := READS.search(line):
            run["reads"].append((now, int(m[1])))
        elif m := MADE.search(line):
            run["pipelines"].append((now, int(m[1])))
        elif m := IDLE.search(line):
            run["idle"].setdefault(int(m[1]), dict(given=int(m[2]), lifted=None))
        elif m := LIFT.search(line):
            run["idle"].setdefault(int(m[1]), dict(given=None, lifted=None))["lifted"] = now
        elif m := FLOOR.search(line):
            run["floor"] = run["floor"] or (now, m[1].strip())
        elif m := UP.search(line):
            run["up"] = int(m[1])
    return run


def waits(run, keys):
    """How long each step in `keys` came after the latest step before it."""
    out, last = {}, 0.0
    for key in keys:
        if key in run["steps"]:
            out[key] = max(run["steps"][key] - last, 0.0)
            last = max(last, run["steps"][key])
    return out


def verdict(reference, run, patience=30.0):
    """What became of `run`, against the steps the reference reached."""
    keys = [k for k in KEYS if k in reference["steps"]]
    usual = waits(reference, keys)
    missing = next((k for k in keys if k not in run["steps"]), None)
    mine = waits(run, keys)
    slow = {k: w for k, w in mine.items() if w >= 5 and w >= 3 * usual[k]}
    out = dict(outcome="reached", step=None, last=None, waited=0.0, slow=slow)
    if missing is None:
        return out
    # A later step without this one: the line is missing, not the start.
    if any(k in run["steps"] for k in keys[keys.index(missing) + 1:]):
        rest = [k for k in keys[keys.index(missing) + 1:] if k not in run["steps"]]
        out["unsaid"] = missing
        if not rest:
            return out
        missing = rest[0]
    reached = [k for k in keys if k in run["steps"]]
    last = max(reached, key=lambda k: run["steps"][k]) if reached else None
    waited = run["end"] - (run["steps"][last] if last else 0.0)
    enough = waited >= max(patience, 3 * usual[missing])
    return dict(out, outcome="stopped" if enough else "ended early", step=missing, last=last, waited=waited)


def meanwhile(run, since):
    """What the log counted from `since` to its end."""
    later = [f for f in run["frames"] if f[0] > since]
    count = lambda rows: next((n for _, n in reversed(rows)), 0)
    return dict(frames=later[-1][1] if later else 0,
                fps=round(sum(f[2] for f in later) / len(later), 1) if later else 0.0,
                gpu_errors=max((f[3] for f in run["frames"]), default=0),
                pipelines_waiting=later[-1][4] if later else 0,
                reads=count(run["reads"]), last_read=run["reads"][-1][0] if run["reads"] else None,
                pipelines=count(run["pipelines"]), last_pipeline=run["pipelines"][-1][0] if run["pipelines"] else None)


def differing(reference, run):
    """The switches that are not as in the reference, with no path in what is shown."""
    show = lambda v: "unset" if v is None else "<path>" if re.search(r"[/\\~]", v) else v
    a, b = reference["switches"], run["switches"]
    return {k: (show(a.get(k)), show(b.get(k))) for k in sorted(a.keys() | b.keys()) if a.get(k) != b.get(k)}


def label(path, n):
    m = NAMED.match(Path(path).name)
    return ":".join(m.groups()) if m else f"log {n}"


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("logs", nargs="+")
    ap.add_argument("--patience", type=float, default=30.0)
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args()
    runs = []
    for n, path in enumerate(a.logs, 1):
        with open(path, errors="replace") as f:
            runs.append((label(path, n), read(f)))
    reference = runs[0][1]
    if not reference["steps"]:
        print("the first log reached no known step: it cannot be the reference")
        return 2
    found = [(name, run, verdict(reference, run, a.patience)) for name, run in runs]
    if a.json:
        print(json.dumps([dict(start=name, steps=run["steps"], idle=run["idle"], floor=run["floor"], up=run["up"], end=run["end"], **v,
                               meanwhile=meanwhile(run, run["steps"].get(v["last"], 0.0) if v["last"] else 0.0),
                               switches=differing(reference, run)) for name, run, v in found], indent=1))
        return int(any(v["outcome"] != "reached" for _, _, v in found))

    keys = [k for k in KEYS if any(k in run["steps"] for _, run, _ in found)]
    wide = max(len(NAMES[k]) for k in keys)
    print(f"{'seconds after the log began':<{wide}}" + "".join(f"{name:>10}" for name, _, _ in found))
    for k in keys:
        print(f"{NAMES[k]:<{wide}}" + "".join(f"{run['steps'][k]:>10.2f}" if k in run["steps"] else f"{'-':>10}" for _, run, _ in found))
    for n, (name, run, v) in enumerate(found):
        print(f"\n{name}{' (reference)' if n == 0 else ''}: ", end="")
        if run["up"] is not None:
            print(f"{run['up'] / 60:.1f} min after the Mac's start: ", end="")
        if v["outcome"] == "reached":
            print("reached every step the reference did" if n else f"reached {len(run['steps'])} steps")
        else:
            m = meanwhile(run, run["steps"].get(v["last"], 0.0) if v["last"] else 0.0)
            print(f"{v['outcome']} before \"{NAMES[v['step']]}\", {v['waited']:.0f} s after \"{NAMES.get(v['last'], 'the log began')}\"")
            print(f"  meanwhile: {m['frames']} frames shown by the end at {m['fps']} a second, {m['gpu_errors']} GPU errors, "
                  f"{m['pipelines_waiting']} pipelines waiting")
            for what, count, at in (("storage reads", m["reads"], m["last_read"]), ("early pipelines", m["pipelines"], m["last_pipeline"])):
                if at is not None:
                    print(f"  {what}: {count} counted, none after {at:.2f} s")
        for k, w in v["slow"].items():
            print(f"  slow at \"{NAMES[k]}\": {w:.1f} s")
        if "unsaid" in v:
            print(f"  no line for \"{NAMES[v['unsaid']]}\", though later steps came")
        if run["idle"]:
            each = [f"{t} given {'?' if d['given'] is None else d['given']}" + (f", lifted as a reader at {d['lifted']:.2f} s" if d["lifted"] is not None else "")
                    for t, d in sorted(run["idle"].items())]
            print(f"  idle threads: {'; '.join(each)}")
        if run["floor"]:
            print(f"  their startup floor ended at {run['floor'][0]:.2f} s: {run['floor'][1]}")
        if n:
            changed = differing(reference, run)
            print(f"  switches: {len(run['switches'])}, " + ("as in the reference" if not changed else f"{len(changed)} differ"))
            for k, (was, now) in changed.items():
                print(f"    {k}: {was} -> {now}")
    return int(any(v["outcome"] != "reached" for _, _, v in found))


if __name__ == "__main__":
    sys.exit(main())
