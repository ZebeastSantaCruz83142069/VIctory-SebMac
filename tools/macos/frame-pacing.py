#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Measure a VICTORY_FRAMEGEN_TIMES=1 log, optionally by pilot step.

Example: python3 -B tools/macos/frame-pacing.py LOG --steps 6-17 18 20-27
Range endpoints are inclusive. A step ends at the next reported step.
Measurements use the same display callback fields on old and new builds.
A title handoff is a real picture submitted for presentation. It is not
a simulated frame, a GPU execution duration or a measure of input latency.
Only positive presentation timestamps count as pictures seen on screen.
observed_title_put samples publications recovered from title callbacks.
Pilot ranges use the latest callback ID seen at each marker. A late callback
can shift that boundary. No field counts every title Present.
"""
import argparse
import json
import math
import re
import statistics
import subprocess
from pathlib import Path

PIC = re.compile(
    r"framegen times: (\d+) (title|made) handed ([\d.]+) hold [\d.]+ shown ([\d.]+)"
    r"(?: .*? put ([\d.]+) woke )?"
)
PILOT = re.compile(r"pilot: t ([\d.]+).*? step (\d+): (\w+)")
ANSI = re.compile(r"\x1b\[[0-9;]*m")
ERRORS = re.compile(r"gpu_errors=(\d+)")


def gaps(stamps):
    """Use every positive time. A missed display lengthens the next gap."""
    times = sorted(round(t * 10000) for t in stamps if t > 0)
    if len(times) < 2 or times[0] == times[-1]:
        return None
    ticks = [b - a for a, b in zip(times, times[1:])]
    values = [x / 10 for x in ticks]
    ordered = sorted(values)
    n = len(values)
    sec = (times[-1] - times[0]) / 10000
    result = dict(intervals=n, seconds=sec, fps=round(n / sec, 3), max_ms=ordered[-1])
    for p in (50, 95, 99):
        result[f"p{p}_ms"] = ordered[math.ceil(n * p / 100) - 1]
    result["mean_ms"] = round(sec * 1000 / n, 3)
    # The 1% low is the reciprocal of the mean of the longest ceil(n/100) intervals.
    slow = ordered[-((n + 99) // 100):]
    result["one_percent_low_fps"] = round(1000 * len(slow) / math.fsum(slow), 3)
    for limit in (90, 100, 125, 200, 500, 1000):
        count = sum(x >= limit for x in values)
        result[f"ge{limit}"] = count
        result[f"ge{limit}_per_min"] = round(60 * count / sec, 3)
    result["equal_times"] = ticks.count(0)
    hitches = sum(
        x >= 250 and x - statistics.median(ticks[max(0, i - 15):i + 16]) >= 250
        for i, x in enumerate(ticks)
    )
    result["local_25ms"] = hitches
    result["local_25ms_per_min"] = round(hitches * 60 / sec, 3)
    return result


def read(lines):
    frames, steps = {}, []
    newest = 0
    errors = None
    for raw in lines:
        if "framegen times:" in raw:
            m = PIC.search(ANSI.sub("", raw))
            if not m:
                continue  # Separate GPU timestamps have no presentation data.
            number = int(m[1])
            if number in frames:
                raise ValueError("duplicate picture number, use one session per file")
            frames[number] = (m[2], float(m[3]), float(m[4]), float(m[5] or 0))
            newest = max(newest, number)
        elif "pilot: t " in raw:
            m = PILOT.search(ANSI.sub("", raw))
            if m:
                step = int(m[2])
                if not steps or step != steps[-1][0]:
                    steps.append((step, newest, float(m[1]), m[3]))
        elif "gpu_errors" in raw:
            for m in ERRORS.finditer(ANSI.sub("", raw)):
                errors = max(errors or 0, int(m[1]))
    if not frames:
        raise ValueError("no picture timestamps, enable VICTORY_FRAMEGEN_TIMES=1")
    return frames, steps, errors


def report(frames, steps, interval=None):
    start, stop = min(frames) - 1, max(frames)
    result = {}
    if interval:
        first, last = interval
        begin = next((i for i, s in enumerate(steps) if s[0] == first), None)
        end = next((i for i, s in enumerate(steps) if s[0] == last + 1), None)
        if begin is None or end is None or end <= begin:
            raise ValueError(f"missing boundary for pilot steps {first}-{last}")
        segment = steps[begin:end]
        reported = [s[0] for s in segment]
        if reported != sorted(set(reported)) or max(reported) > last:
            raise ValueError(f"reversed pilot steps {first}-{last}")
        # The pilot samples about twice a second. A short intermediate
        # step can go unreported even when both endpoints are present.
        if steps[end][2] <= steps[begin][2] or steps[end][1] <= steps[begin][1]:
            raise ValueError("pilot span did not advance")
        result["boundary_basis"] = "callback ID high-water marks, approximate"
        result["unreported_steps"] = sorted(set(range(first, last + 1)) - set(reported))
        start, stop = steps[begin][1], steps[end][1]
        result.update(actions=sorted({s[3] for s in segment}), start_s=steps[begin][2], end_s=steps[end][2])
    # Completions can arrive out of order. Group by picture ID, then use
    # each clock independently, with no pair filter or outlier rejection.
    pictures = [frames[i] for i in sorted(frames) if start < i <= stop]
    positive = [f[2] for f in pictures if f[2] > 0]
    result.update(shown_inversions_by_id=sum(b < a for a, b in zip(positive, positive[1:])),
                  equal_shown=len(positive) - len(set(positive)))
    titles = [f for f in pictures if f[0] == "title"]
    real = gaps(f[1] for f in titles)
    if real is None:
        raise ValueError("too few title pictures in this interval")
    result.update(
        missing_callbacks=stop - start - len(pictures),
        unshown=sum(f[2] <= 0 for f in pictures),
        title_shown=sum(f[2] > 0 for f in titles),
        generated_shown=sum(f[0] == "made" and f[2] > 0 for f in pictures),
        title_handoff=real,
        title_display=gaps(f[2] for f in titles),
        all_display=gaps(f[2] for f in pictures),
    )
    puts = [f[3] for f in titles if f[3] > 0]
    result["missing_title_puts"] = len(titles) - len(puts)
    result["repeated_title_puts"] = len(puts) - len(set(puts))
    result["observed_title_put"] = gaps(set(puts))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("--steps", nargs="+", help="inclusive pilot ranges, e.g. 6-17 18 20-27")
    args = parser.parse_args()
    with subprocess.Popen(["/usr/bin/grep", "-av", r"network name\|given from outside", str(args.log.resolve())],
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env={"LC_ALL": "C"},
                          encoding="utf-8", errors="replace") as proc:
        with proc.stdout as stream:
            frames, steps, errors = read(stream)
        if proc.wait() not in (0, 1):
            raise OSError("input filter failed")
    output = {"max_gpu_errors": errors}
    if args.steps:
        for value in args.steps:
            if not re.fullmatch(r"\d+(?:-\d+)?", value):
                parser.error(f"invalid range {value}")
            ends = list(map(int, value.split("-")))
            output[value] = report(frames, steps, (ends[0], ends[-1]))
    else:
        output["whole_log"] = report(frames, steps)
    print(json.dumps(output, indent=2))


if __name__ == "__main__":
    main()
