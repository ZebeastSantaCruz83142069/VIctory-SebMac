"""Post-run only. python3 -B tree101.py TAG prints a JSON audit.
Add --sheet for a PNG on stdout instead. No files are created by this script.
Only the road report's 18 adjacent pairs are eligible. Never bridge the gaps.
"""
import argparse
from datetime import datetime
import json
from pathlib import Path
import sys

import numpy as np

P = Path(__file__).resolve().parents[3] / "target" / "review"
W, H, S = 640, 360, 24
N = W * H


def read(folder, meta):
    name = f"{meta['id']:08d}.seq"
    if meta["file"] != name:
        raise ValueError("unexpected filename")
    path = folder / name  # Ignore absolute paths embedded in the reports.
    if path.is_symlink():
        raise ValueError("linked capture")
    st = path.stat()
    if st.st_size != (10 if meta["fg"] else 7)*N:
        raise ValueError("wrong capture length")
    utc = datetime.fromisoformat(meta["utc"].replace("Z", "+00:00")).timestamp()
    if abs(st.st_mtime - utc) > .0011:
        raise ValueError("capture write time disagrees with manifest")
    with path.open("rb") as f:
        data = f.read(7*N)  # Ignore interpolated RGB even if present.
    if len(data) != 7*N or path.stat().st_mtime_ns != st.st_mtime_ns:
        raise ValueError("incomplete or changing capture")
    z = np.frombuffer(data, "<f4", N).reshape(H, W)
    if not np.isfinite(z).all():
        raise ValueError("invalid sampled depth")
    rgb = np.frombuffer(data, "u1", 3*N, 4*N).reshape(H, W, 3)
    r, g, b = rgb.astype(np.int16).transpose(2, 0, 1)
    light = (r + 2*g + b)//4
    leaf = (z > 0) & (z < .004) & (light < 185) & (g > b+8) & (g >= r-24)
    return z, rgb, light, leaf, utc


def sums(mask, side):
    t = np.pad(mask, ((1, 0), (1, 0))).cumsum(0, dtype=np.int32).cumsum(1, dtype=np.int32)
    return t[side:, side:] - t[:-side, side:] - t[side:, :-side] + t[:-side, :-side]


def scan(before, after, direction):
    # Search both directions. For losses, "before" here is the later frame.
    z, _, light, prior, _ = before
    sky = z == 0
    new = sky & after[3] & ((light - after[2]) >= 24)
    clear = sums(np.pad(~sky, 3, constant_values=True), 7) == 0
    hits, core, empty = [sums(m[:200], S)[::4, ::4] for m in (new, new & clear, sky)]
    score = np.where((hits >= 42) & (core >= 18) & (empty >= 345), hits+core, 0)
    # Keep the translation check away from frame edges.
    score[:5] = 0
    score[:, :5] = score[:, -5:] = 0
    best = None
    for _ in range(6):
        v, u = map(int, np.unravel_index(score.argmax(), score.shape))
        if not score[v, u]:
            break
        score[v-4:v+5, u-4:u+5] = 0
        x, y = 4*u, 4*v
        box = np.s_[y:y+S, x:x+S]
        yy, xx = np.nonzero(new[box])
        if np.ptp(xx) < 8 or np.ptp(yy) < 6:
            continue
        # Can translated foliage or other existing geometry explain the patch?
        # Try integer offsets, without wrapping around the frame. A high match
        # is a confounder, not an estimate of camera motion.
        offsets = np.arange(-18, 19)
        iy = y + yy + offsets[:, None, None]
        ix = x + xx + offsets[None, :, None]
        overlap = float(prior[iy, ix].mean(axis=2).max())
        occupied = float((z[iy, ix] > 0).mean(axis=2).max())
        texture = float(after[2][box][new[box]].std())
        flags = []
        if overlap >= .72:
            flags.append("nearby foliage")
        if occupied >= .90:
            flags.append("nearby geometry")
        if texture < 8:
            flags.append("weak texture")
        rank = (len(xx) + int(core[v, u])) * (1-overlap) * (1-.5*occupied)
        row = dict(direction=direction, xyxy=[x, y, x+S, y+S],
                   changed_px=len(xx), interior_px=int(core[v, u]), sky_px=int(empty[v, u]),
                   shifted_leaf_fraction=round(overlap, 3), shifted_geometry_fraction=round(occupied, 3),
                   luma_sd=round(texture, 2), controls=flags, review_score=round(rank, 2))
        if best is None or priority(row) > priority(best):
            best = row
    return best


def priority(hit):
    return not hit["controls"], hit["review_score"]


def panel(pair, frames, hit, times):
    from PIL import Image, ImageDraw
    x, y, x1, y1 = hit["xyxy"]
    l, t = max(0, min(x-52, W-128)), max(0, y-24)
    im = Image.new("RGB", (1080, 222), "#101923")
    d = ImageDraw.Draw(im)
    label = ", ".join(hit["controls"]) or "review candidate"
    d.text((10, 5), f"{pair[0]} to {pair[1]}    {hit['direction']}    box {x},{y}    "
           f"{hit['changed_px']} changed    {hit['interior_px']} interior    {label}", fill="#ffc175")
    for j, (z, rgb, _, _, _) in enumerate(frames):
        p = 10 + 536*j
        depth = np.where((z[t:t+80, l:l+128] > 0)[..., None],
                         [143, 207, 244], [28, 40, 57]).astype(np.uint8)
        d.text((p, 28), f"Real {pair[j]}   +{times[j]:.3f}s    /    depth > 0", fill="white")
        for k, arr in enumerate((rgb[t:t+80, l:l+128], depth)):
            a = p + 262*k
            im.paste(Image.fromarray(arr).resize((256, 160), 0), (a, 49))
            bx, by = a + 2*(x-l), 49 + 2*(y-t)
            d.rectangle((bx-1, by-1, bx+48, by+48), outline="#ffc175")
    return im


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("tag")
    cli.add_argument("--sheet", action="store_true")
    args = cli.parse_args()
    if args.tag in ("", ".", "..") or Path(args.tag).name != args.tag:
        cli.error("Expected one run tag")
    root = P / "runs" / args.tag
    report = json.loads((P / ("road19-"+args.tag) / "report.json").read_text())
    epoch = json.loads((root / "drive.json").read_text())["epoch"]
    records = {r["id"]: r for r in report["frames"]}
    pairs = report["bursts"]
    if (report["tag"] != args.tag or len(pairs) != 18 or len(report["frames"]) != 36
            or len(records) != 36 or any(len(p) != 2 or p[1] != p[0]+1 for p in pairs)
            or sorted(i for p in pairs for i in p) != sorted(records)):
        sys.exit("Expected a manifest with 18 disjoint adjacent pairs")
    rows, panels, skipped = [], {}, []
    for pair in pairs:
        meta = [records[i] for i in pair]
        try:
            frames = [read(root / "seq", m) for m in meta]
            if np.array_equal(frames[0][0], frames[1][0]) and np.array_equal(frames[0][1], frames[1][1]):
                raise ValueError("identical recorded planes")
        except (OSError, ValueError) as e:
            skipped.append(dict(pair=pair, reason=str(e)))
            continue
        times = [round(f[4]-epoch, 3) for f in frames]
        gain = scan(frames[0], frames[1], "gain")
        loss = scan(frames[1], frames[0], "loss")
        hits = sorted([h for h in (gain, loss) if h], key=priority, reverse=True)
        rows.append(dict(pair=pair, utc_write=[m["utc"] for m in meta], delta_s=times,
                         candidates=hits))
        if args.sheet and hits:
            panels[pair[0]] = panel(pair, frames, hits[0], times)
    ranked = sorted([r for r in rows if r["candidates"]],
                    key=lambda r: priority(r["candidates"][0]), reverse=True)
    for i, r in enumerate(ranked, 1):
        r["review_rank"] = i
    summary = dict(checked_pairs=len(rows), skipped=skipped, flagged_pairs=len(ranked),
                   flagged_pairs_without_control_flags=sum(not r["candidates"][0]["controls"] for r in ranked))
    if args.sheet:
        from PIL import Image, ImageDraw
        if sys.stdout.isatty():
            sys.exit("PNG requires redirected stdout")
        sheet = Image.new("RGB", (1080, 90+222*len(ranked)), "#101923")
        draw = ImageDraw.Draw(sheet)
        draw.text((10, 8), f"{args.tag}   /   {len(rows)} of 18 pairs checked   /   "
                  f"{len(ranked)} flagged pairs   /   strongest patch per flagged pair", fill="white")
        draw.text((10, 31), "Real RGB and even/even depth. Times are file writes relative to observer epoch. Gaps are unsampled.", fill="#acd1ec")
        draw.text((10, 54), "Screening only. No tree identity, persistence, display timing or cause established.", fill="#ffc175")
        for j, r in enumerate(ranked):
            sheet.paste(panels[r["pair"][0]], (0, 90+222*j))
        sheet.save(sys.stdout.buffer, "PNG")
    else:
        print(json.dumps(dict(tag=args.tag, epoch=epoch, summary=summary,
              method="Best 24x24 per direction in upper 200 rows. Sky to darkening olive/green sampled geometry, or reverse. "
                     "At least 42 changes, 18 clear of prior geometry within 3px and 345 sky pixels. "
                     "Test translations +/-18px. Boxes xyxy end exclusive. Scores order manual review only.",
              limitations="Only one depth phase, no third frame. Dither, motion, occlusion, lighting and unrelated objects can mimic or hide changes. "
                          "UTC is file mtime, not presentation. No cause inferred. A negative screen cannot exclude pop-in.",
              pairs=rows), indent=2, allow_nan=False))
    if skipped:
        sys.exit("Incomplete pair coverage")


if __name__ == "__main__":
    main()
