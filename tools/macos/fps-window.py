#!/usr/bin/env python3
"""mac: real and generated frame rates of one forjavi-play.sh run log, over one fixed window.

Usage: tools/macos/fps-window.py <log> [--anchor world|start] [--skip S] [--seconds N] [--world-gpu-ms M]

- Real FPS: the title's own frames. From the Metal backend's "metal frame summary" lines (frame=, one every
  ~5 s): the frames between the first and the last summary inside the window, over the time between them.
  Generated frames are not in frame= (a run whose generator made a frame for every title frame still shows
  the title's rate there).
- Generated: the bridge's generator lines ("framegen: mvfg, <T> frames of the title's, <G> generated to")
  count from the start of the run. The window's share is (G2 - G1) / (T2 - T1) between the generator lines
  nearest its ends (they come every 300 title frames, so the share's span is printed), and the pictures shown
  a second are real FPS x (1 + share). Shown pictures are not more title frames: a generated picture carries no
  new input or game state.
- Pacing: the "framegen: shown" lines inside the window, how far the title's picture was from the middle of
  its pair on average (weighted by pairs) and at worst. 0 is even pacing.
- Anchor "world" (default): the first summary whose gpu_ms is at least --world-gpu-ms (20), the first frames
  of the world to within one summary (~5 s); "start": the run's "forjavi-play: started" line.
- Stability: GPU command buffer failures (codes), first-chance and unhandled exceptions, and the summaries'
  gpu_errors, for the whole log and inside the window.
The last line is the same numbers as key=value, for collecting runs.
"""
import argparse
import datetime as dt
import re
import sys

ANSI = re.compile(r"\x1b\[[0-9;]*m")
TS = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)Z")
STARTED = re.compile(r"forjavi-play: started (\d{4}-\d\d-\d\d \d\d:\d\d:\d\d) ([+-]\d{4})")
SUMMARY = re.compile(r"metal frame summary frame=(\d+) fps=([\d.]+) frame_ms=([\d.]+) gpu_ms=([\d.]+)")
FIELD = re.compile(r"\b(drawable|pipelines_waiting|skipped_unmade|gpu_errors|worst_ms)=(\S+)")
FG = re.compile(r"framegen: \w+, (\d+) frames of the title.s, (\d+) generated to;.*?(\d+) without inputs")
SHOWN = re.compile(
    r"framegen: shown \(since the line before\): (\d+) pairs of ([\d.]+) ms; the title.s frame off the middle "
    r"of its pair by ([\d.]+) ms on average, ([\d.]+) at worst \(VICTORY_FRAMEGEN_PACE ([\d.]+)\)"
)
CB_FAIL = re.compile(r"command buffer \d+ failed: code (\d+)")
EXC = re.compile(r"(first-chance|unhandled) exception (0x[0-9a-f]+)")


def parse_ts(s):
    return dt.datetime.fromisoformat(s).replace(tzinfo=dt.timezone.utc)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("log")
    ap.add_argument("--anchor", choices=["world", "start"], default="world")
    ap.add_argument("--skip", type=float, default=10.0, help="seconds after the anchor (10)")
    ap.add_argument("--seconds", type=float, default=60.0, help="length of the window (60)")
    ap.add_argument("--world-gpu-ms", type=float, default=20.0)
    a = ap.parse_args()

    started = None
    now = None  # time of the last timestamped line; untimestamped lines (the bridge's) take it
    summaries, fg, shown, fails, excs = [], [], [], [], []
    with open(a.log, errors="replace") as f:
        for raw in f:
            line = ANSI.sub("", raw.rstrip("\n"))
            m = TS.match(line)
            if m:
                now = parse_ts(m.group(1))
            m = STARTED.search(line)
            if m and started is None:
                started = dt.datetime.strptime(m.group(1) + " " + m.group(2), "%Y-%m-%d %H:%M:%S %z")
                now = now or started
            m = SUMMARY.search(line)
            if m and now:
                d = {k: v for k, v in FIELD.findall(line)}
                summaries.append(dict(t=now, frame=int(m.group(1)), fps=float(m.group(2)),
                                      frame_ms=float(m.group(3)), gpu_ms=float(m.group(4)),
                                      waiting=int(d.get("pipelines_waiting", 0)),
                                      unmade=float(d.get("skipped_unmade", 0)),
                                      errors=int(d.get("gpu_errors", 0)),
                                      worst=float(d.get("worst_ms", 0)), drawable=d.get("drawable", "?")))
                continue
            m = FG.search(line)
            if m and now:
                fg.append(dict(t=now, title=int(m.group(1)), gen=int(m.group(2)), noin=int(m.group(3))))
                continue
            m = SHOWN.search(line)
            if m and now:
                shown.append(dict(t=now, pairs=int(m.group(1)), pair_ms=float(m.group(2)),
                                  off=float(m.group(3)), worst=float(m.group(4)), pace=float(m.group(5))))
                continue
            m = CB_FAIL.search(line)
            if m:
                fails.append((now, int(m.group(1)), line.strip()[:160]))
                continue
            m = EXC.search(line)
            if m:
                excs.append((now, m.group(1), m.group(2)))

    if not summaries:
        print(f"{a.log}: no metal frame summary lines")
        return 1
    if a.anchor == "start":
        if not started:
            print(f"{a.log}: no 'forjavi-play: started' line; use --anchor world")
            return 1
        anchor = started
    else:
        world = [s for s in summaries if s["gpu_ms"] >= a.world_gpu_ms]
        if not world:
            print(f"{a.log}: no summary with gpu_ms >= {a.world_gpu_ms}: the world never came")
            return 1
        anchor = world[0]["t"]
    t0 = anchor + dt.timedelta(seconds=a.skip)
    t1 = t0 + dt.timedelta(seconds=a.seconds)
    win = [s for s in summaries if t0 <= s["t"] <= t1]
    since_start = (anchor - started).total_seconds() if started else float("nan")

    out = {"log": a.log, "anchor": a.anchor, "anchor_after_start_s": round(since_start, 1),
           "skip_s": a.skip, "window_s": a.seconds}
    print(f"log        {a.log}")
    print(f"anchor     {a.anchor} at {anchor.astimezone(dt.timezone.utc):%H:%M:%S}Z ({since_start:.0f} s after the run started); "
          f"window {a.skip:.0f} to {a.skip + a.seconds:.0f} s after it")
    if len(win) >= 2:
        span = (win[-1]["t"] - win[0]["t"]).total_seconds()
        real = (win[-1]["frame"] - win[0]["frame"]) / span if span > 0 else float("nan")
        gpu = sum(s["gpu_ms"] for s in win[1:]) / max(1, len(win) - 1)
        frame_ms = sum(s["frame_ms"] for s in win[1:]) / max(1, len(win) - 1)
        out.update(real_fps=round(real, 2), gpu_ms=round(gpu, 1), frame_ms=round(frame_ms, 1),
                   worst_ms=max(s["worst"] for s in win), waiting_max=max(s["waiting"] for s in win),
                   unmade_mean=round(sum(s["unmade"] for s in win) / len(win), 2),
                   drawable=win[-1]["drawable"], summaries=len(win), measured_s=round(span, 1))
        print(f"real       {real:.2f} fps over {span:.0f} s ({win[-1]['frame'] - win[0]['frame']} title frames, "
              f"{len(win)} summaries); frame {frame_ms:.1f} ms, GPU {gpu:.1f} ms, worst {out['worst_ms']:.0f} ms; "
              f"drawable {out['drawable']}")
        print(f"pipelines  waiting at most {out['waiting_max']}, skipped unmade {out['unmade_mean']:.2f} a frame on average")
    else:
        real = None
        print(f"real       not measured: {len(win)} summaries in the window (the run ended or the world came late)")

    # Generated share between the generator lines nearest the window's ends.
    if fg:
        before = [g for g in fg if g["t"] <= t0]
        inside = [g for g in fg if t0 < g["t"] <= t1]
        g1 = before[-1] if before else (inside[0] if inside else None)
        g2 = inside[-1] if inside else None
        if g1 and g2 and g2["title"] > g1["title"]:
            share = (g2["gen"] - g1["gen"]) / (g2["title"] - g1["title"])
            noin = (g2["noin"] - g1["noin"]) / (g2["title"] - g1["title"])
            out.update(gen_share=round(share, 3), noinput_share=round(noin, 3),
                       gen_span_title_frames=f"{g1['title']}-{g2['title']}")
            line = (f"generated  {share:.2f} per title frame (title frames {g1['title']} to {g2['title']}; "
                    f"{noin:.0%} without the generator's inputs)")
            if real is not None:
                shown_fps = real * (1 + share)
                out["shown_fps"] = round(shown_fps, 2)
                line += f"; pictures shown {shown_fps:.2f} a second (real {real:.2f} + generated {real * share:.2f})"
            print(line)
        else:
            out["gen_share"] = "n/a"
            print("generated  no generator line pair around the window")
    else:
        out["gen_share"] = "off"
        print("generated  none (no generator lines: VICTORY_FRAMEGEN off)")
    sw = [s for s in shown if t0 < s["t"] <= t1 and s["pairs"] > 0]
    if sw:
        pairs = sum(s["pairs"] for s in sw)
        off = sum(s["off"] * s["pairs"] for s in sw) / pairs
        pair_ms = sum(s["pair_ms"] * s["pairs"] for s in sw) / pairs
        out.update(pace=sw[-1]["pace"], off_mid_ms=round(off, 1), off_worst_ms=max(s["worst"] for s in sw),
                   pair_ms=round(pair_ms, 1))
        print(f"pacing     title picture {off:.1f} ms off the middle of its {pair_ms:.1f} ms pair on average, "
              f"{out['off_worst_ms']:.1f} at worst ({pairs} pairs; VICTORY_FRAMEGEN_PACE {sw[-1]['pace']:.2f})")

    win_fails = [x for x in fails if x[0] and t0 <= x[0] <= t1]
    codes = sorted({c for _, c, _ in fails})
    unhandled = [x for x in excs if x[1] == "unhandled"]
    out.update(gpu_errors_max=max(s["errors"] for s in summaries), cb_failures=len(fails),
               cb_failures_window=len(win_fails), cb_codes="+".join(map(str, codes)) or "none",
               unhandled_exceptions=len(unhandled))
    print(f"stability  {len(fails)} command buffer failures (codes {out['cb_codes']}; {len(win_fails)} in the "
          f"window), gpu_errors at most {out['gpu_errors_max']}, {len(unhandled)} unhandled exceptions; "
          f"log ends {summaries[-1]['t']:%H:%M:%S}Z at frame {summaries[-1]['frame']}")
    if fails:
        print(f"first fail {fails[0][2]}")
    print("kv " + " ".join(f"{k}={v}" for k, v in out.items()))
    return 0


if __name__ == "__main__":
    sys.exit(main())
