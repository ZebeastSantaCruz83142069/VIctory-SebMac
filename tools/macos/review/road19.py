"""python3 road19.py TAG   (NumPy, Pillow). Offline RGB/depth review.

Reads runs/TAG/seq, including linked run directories. Writes only to a new
road19-TAG[-N] directory in target/review. No inference of streaming cause.
"""
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path
import json
import sys

import numpy as np
from PIL import Image, ImageDraw

P = Path(__file__).resolve().parents[3] / "target" / "review"
H, W = 360, 640
N = H * W
GRID = [(int(y), int(x)) for y in (210, 250, 290) for x in range(96, 545, 64)]
Y, X = np.mgrid[-34:35:4, -34:35:4]
ring = np.maximum(abs(Y), abs(X)) >= 26
Y, X = Y[ring], X[ring]
COARSE = np.mgrid[-16:17:4, -16:17:4].reshape(2, -1, 1)
REFINE = np.mgrid[-3:4, -3:4].reshape(2, -1, 1)
RING = np.ones((5, 5), bool)
RING[1:4, 1:4] = False


def read_plane_file(path, sizes):
    if path.is_symlink() or not path.is_file():
        raise ValueError("linked or non-regular file")
    st = path.stat()
    if st.st_size not in sizes:
        raise ValueError(f"unexpected length {st.st_size}")
    with path.open("rb") as f:
        data = f.read(st.st_size + 1)
    after = path.stat()
    if (len(data) != st.st_size or after.st_size != st.st_size or
            (st.st_ino, st.st_mtime_ns) != (after.st_ino, after.st_mtime_ns)):
        raise ValueError("changed during read")
    return data, datetime.fromtimestamp(st.st_mtime, timezone.utc).isoformat(
        timespec="milliseconds").replace("+00:00", "Z")


def box(a, r):
    for axis in (0, 1):
        v = np.pad(a.swapaxes(axis, 0), ((r+1, r), (0, 0)), mode="edge")
        s = v.cumsum(0, dtype=np.float64)
        a = ((s[2*r+1:] - s[:-2*r-1]) / (2*r+1)).swapaxes(axis, 0)
    return a.astype(np.float32)


class Picture:
    def __init__(self, data, offset):
        self.rgb = np.frombuffer(data, "u1", 3*N, offset*N).reshape(H, W, 3)
        self.gray = self.rgb @ np.array([.299, .587, .114], np.float32)
        self.low = box(self.gray, 2)


class Frame(Picture):
    def __init__(self, path):
        data, self.utc = read_plane_file(path, (7*N, 10*N))
        super().__init__(data, 4)
        self.id = int(path.stem)
        self.z = np.frombuffer(data, "<f4", N).reshape(H, W)
        self.fg = Picture(data, 7) if len(data) == 10*N else None
        self.coverage = None
        phase = path.with_suffix(".seq.phase")
        status = "absent"
        if phase.exists() or phase.is_symlink():
            try:
                packed, _ = read_plane_file(phase, (N//2,))
                raw = np.frombuffer(packed, "u1").reshape(H, W//2)
                mask = np.empty((H, W), np.uint8)
                mask[:, ::2], mask[:, 1::2] = raw & 15, raw >> 4
                if np.any((mask & 1) != (self.z > 0)):
                    raise ValueError("phase/depth disagreement")
                self.coverage = mask == 15
                status = "valid"
            except (ValueError, OSError) as ex:
                status = "ignored: " + str(ex)
        self.meta = dict(id=self.id, file=path.name, utc=self.utc,
                         fg=self.fg is not None, phase=status)


def crop(a, pos, r=24):
    y, x = pos
    return a[y-r:y+r, x-r:x+r]


def ground(f, pos):
    """Positive, nearly planar reverse depth with a downward gradient."""
    z = crop(f.z, pos)
    if not np.isfinite(z).all() or z.min() <= 0 or z.max() > 1:
        return None
    if f.coverage is not None and not crop(f.coverage, pos).all():
        return None
    d = float(np.median(z))
    if d < 1e-8:
        return None
    z = z[::4, ::4] / d
    dy, dx = np.diff(z, axis=0), np.diff(z, axis=1)
    slope = float(np.median(dy))
    if not (.006 < slope < .18 and (abs(dy-slope) < .012).mean() >= .80
            and (abs(dx) < .04).mean() >= .85):
        return None
    return d


def surround(pic, pos):
    return pic.low[pos[0]+Y, pos[1]+X]


def search(ref, dest, pos, offsets):
    yy, xx = offsets[0]+pos[0], offsets[1]+pos[1]
    # A reverse search can end near the lower edge. Never wrap indices.
    inside = ((yy >= 34) & (yy < H-34) & (xx >= 34) & (xx < W-34)).ravel()
    yy, xx = yy[inside], xx[inside]
    errors = abs(dest.low[yy+Y, xx+X]-ref).mean(axis=1)
    i = int(errors.argmin())
    return (int(yy[i, 0]), int(xx[i, 0])), float(errors[i]), yy.ravel(), xx.ravel(), errors


def locate(src, dest, pos):
    ref = surround(src, pos)
    rough, _, ys, xs, errors = search(ref, dest, pos, COARSE)
    q, err, *_ = search(ref, dest, rough, REFINE)
    distant = np.maximum(abs(ys-q[0]), abs(xs-q[1])) >= 8
    sd = float(ref.std())
    if (sd <= 3 or err >= min(9, .65*sd) or err+.25 >= .9*errors[distant].min()
            or max(abs(i-j) for i, j in zip(pos, q)) >= 18):
        return None
    return q, err


def track(src, dest, pos):
    hit = locate(src, dest, pos)
    if hit is None:
        return None
    q, err = hit
    back = locate(dest, src, q)
    if back is None or max(abs(i-j) for i, j in zip(back[0], pos)) > 2:
        return None
    return q, err


class Patch:
    def __init__(self, pic, pos, depth=None):
        self.pos, self.depth = pos, depth
        self.center = crop(pic.low, pos)
        v = crop(pic.gray, pos, 40)
        fine = np.minimum(abs(v-box(v, 1)), 24)
        cells = fine.reshape(5, 16, 5, 16).mean((1, 3))
        self.tiles = cells[1:4, 1:4]
        self.fine = float(self.tiles.mean())
        self.ring = float(np.median(cells[RING]))

    def summary(self):
        return dict(xy=list(self.pos[::-1]), fine=round(self.fine, 3),
                    ring=round(self.ring, 3), z=self.depth)


def ratio(a, b):
    return (b+.4)/(a+.4)


def gain(a, b):
    return (b.fine-a.fine >= .45 and ratio(a.fine, b.fine) >= 1.32
            and int((b.tiles > a.tiles+.22).sum()) >= 5)


def stable(a, b):
    return (1/1.18 <= ratio(a.fine, b.fine) <= 1.18 and
            int((abs(a.tiles-b.tiles) <= .4+.35*np.maximum(a.tiles, b.tiles)).sum()) >= 6)


def cautions(a, b):
    flags = []
    if a.depth is not None and b.depth is not None and max(
            a.depth/b.depth, b.depth/a.depth) > 1.16:
        flags.append("scale/depth")
    if min(a.ring, b.ring) < .4:
        flags.append("weak blur control")
    elif max(ratio(a.ring, b.ring), ratio(b.ring, a.ring)) > 1.22:
        flags.append("surround sharpness/blur")
    if abs(float((a.center-b.center).mean())) > 8:
        flags.append("brightness")
    if float(abs(a.center-b.center).mean()) > 10:
        flags.append("structure/motion")
    return flags


def midpoint(fg, a, b, pa, pb):
    # Fit only the low-pass surround, never the scored center. FG has no depth.
    guess = tuple((i+j+1)//2 for i, j in zip(pa.pos, pb.pos))
    ref = (surround(a, pa.pos)+surround(b, pb.pos))*.5
    pos, err, *_ = search(ref, fg, guess, REFINE)
    if err >= min(8, .60*float(ref.std())) or max(
            abs(i-j) for i, j in zip(guess, pos)) >= 3:
        return None
    return Patch(fg, pos), err


def fg_state(a, b):
    if b.fg is None:
        return "missing"
    if np.array_equal(b.fg.rgb, a.rgb) or np.array_equal(b.fg.rgb, b.rgb):
        return "endpoint copy"
    return "available"


def followup(a, b, c):
    if cautions(b, c):
        return "unstable control"
    if not stable(b, c):
        return "changed again"
    if abs(c.fine-a.fine) < .65*abs(b.fine-a.fine) or (c.fine-a.fine)*(b.fine-a.fine) <= 0:
        return "not retained"
    return "held one real frame"


def assess(frames, patches, fits, left, fg_status, repeated, counts):
    i = left
    a, b = frames[i:i+2]
    pa, pb = patches[i:i+2]
    counts["matched"] += 1
    flags = cautions(pa, pb)
    change = "gain" if gain(pa, pb) else "loss" if gain(pb, pa) else "none"
    steady = stable(pa, pb)
    record = dict(real=change, stable=steady, warnings=flags,
                  real_ratio=round(ratio(pa.fine, pb.fine), 3),
                  real_patches=[p.summary() if p else None for p in patches],
                  ring_mae=fits, fg=fg_status)
    if not flags:
        counts["controlled_real"] += 1
        if steady:
            counts["stable_real"] += 1
    if change != "none":
        counts["raw_"+change] += 1
        if not flags:
            counts["real_"+change] += 1
        if i+2 >= len(frames):
            held = "no next real"
        elif repeated:
            held = "duplicate next real"
        elif patches[i+2] is None:
            held = "next real unmatched"
        else:
            held = followup(pa, pb, patches[i+2])
            if not flags and held != "unstable control":
                counts["checkable_"+change] += 1
        record["followup"] = held
        if not flags and held == "held one real frame":
            counts["held_"+change] += 1
    for reason in flags:
        counts["warning: "+reason] += 1

    if fg_status == "available":
        hit = midpoint(b.fg, a, b, pa, pb)
        if hit is None:
            record["fg"] = "unmatched"
        else:
            mid, err = hit
            record.update(fg_patch=mid.summary(), fg_ring_mae=round(err, 3))
            if any(np.array_equal(crop(b.fg.rgb, mid.pos), crop(f.rgb, p.pos))
                   for f, p in ((a, pa), (b, pb))):
                record["fg"] = "local endpoint copy"
            else:
                counts["matched_fg"] += 1
                fg_flags = sorted(set(cautions(pa, mid)+cautions(pb, mid)))
                # Classify only excursions beyond BOTH real endpoints.
                excursion = ("dip" if gain(mid, pa) and gain(mid, pb) else
                             "spike" if gain(pa, mid) and gain(pb, mid) else "none")
                record.update(fg=excursion, fg_warnings=fg_flags,
                              fg_minus_mean=round(mid.fine-(pa.fine+pb.fine)*.5, 3))
                if excursion != "none":
                    counts["raw_fg_"+excursion] += 1
                if not flags and not fg_flags:
                    counts["common"] += 1
                    if change != "none":
                        counts["common_real_"+change] += 1
                    if steady:
                        counts["common_stable"] += 1
                    if excursion != "none":
                        counts["common_fg_"+excursion] += 1
                        if steady:
                            counts["stable_fg_"+excursion] += 1
                        if change != "none":
                            counts["both"] += 1
                else:
                    counts["common_rejected"] += 1
    if record["fg"] in ("unmatched", "local endpoint copy"):
        counts["fg_"+record["fg"]] += 1
    return record


def picture_row(frames, record, left, category):
    """Native samples with 48x48 corner marks. Only the named interval is scored."""
    tile, h = 184, 160
    row = Image.new("RGB", (5*tile, h), "#101922")
    pen = ImageDraw.Draw(row)
    flags = sorted(set(record["warnings"]+record.get("fg_warnings", [])))
    text = (f'{category}   {frames[left].id} -> {frames[left+1].id}    '
            f'real {record["real"]}  {record.get("followup", "")}    '
            f'FG {record["fg"]}    {", ".join(flags)}')
    pen.text((5, 3), text, fill="#f4f7ff")
    for j in range(5):
        idx = (j+1)//2
        if idx >= len(frames):
            continue
        f = frames[idx]
        if j % 2:
            pic, pt = f.fg, record.get("fg_patch")
            if j != 2*left+1:
                # Other FG is context only. Keep it centered at the predicted midpoint.
                ends = record["real_patches"][idx-1:idx+1]
                pt = None
                if pic is not None and all(ends):
                    xy = [(a+b+1)//2 for a, b in zip(ends[0]["xy"], ends[1]["xy"])]
                    pt = dict(xy=xy, fine=None)
        else:
            pic, pt = f, record["real_patches"][idx]
        x0 = j*tile+4
        color = "#ffc875" if j % 2 else "#e0efff"
        pen.text((x0, 22), ("FG " if j % 2 else "R ")+str(f.id), fill=color)
        pen.text((x0, 36), f.utc, fill="#a1afbf")
        if pt is None or pic is None:
            reason = record["fg"] if j == 2*left+1 else "unmatched"
            pen.text((x0, 78), "missing" if pic is None else reason, fill=color)
            continue
        x, y = pt["xy"]
        value = "context" if pt["fine"] is None else f'{pt["fine"]:.2f}'
        pen.text((x0+91, 22), value, fill=color)
        # All matched centers are at least 48 pixels from the vertical edge.
        start = min(max(0, x-88), W-176)
        row.paste(Image.fromarray(pic.rgb[y-48:y+48, start:start+176]), (x0, 54))
        for s in (-1, 1):
            for t in (-1, 1):
                u, v = x0+x-start+s*25, 102+t*25
                pen.line((u-s*5, v, u, v, u, v-t*5), fill=color)
    return row


def select_rows(frames, samples, left, gallery):
    # Select at most one example per category per pair. Preserve rare classes.
    best = {}
    for r in samples:
        a, b = r["real_patches"][left:left+2]
        if r["real"] != "none":
            label = ("WARN real" if r["warnings"] else
                     "HELD" if r["followup"] == "held one real frame" else "PAIR")
            score = abs(a["fine"]-b["fine"])
            if label not in best or score > best[label][0]:
                best[label] = score, r
        if r["fg"] in ("dip", "spike"):
            label = ("WARN FG" if r["warnings"] or r["fg_warnings"] else
                     "FG stable reals" if r["stable"] else "FG varying reals")
            score = abs(r["fg_minus_mean"])
            if label not in best or score > best[label][0]:
                best[label] = score, r
    if not best and samples and "CONTEXT" not in gallery:
        best["CONTEXT"] = 0, samples[0]
    for label, (score, r) in best.items():
        bucket = gallery.setdefault(label, [])
        if len(bucket) < 3 or score > bucket[-1][0]:
            bucket.append((score, picture_row(frames, r, left, label)))
            bucket.sort(key=lambda item: -item[0])
            del bucket[3:]


def window(frames, final, report, gallery):
    # B is the anchor in A,B[,C]. Score A->B, then B->C only on the final
    # window. With a fourth real, B->C instead gets D as its follow-up.
    anchor = frames[1]
    links = []
    for i in range(2 if final and len(frames) == 3 else 1):
        a, b = frames[i:i+2]
        assert b.id == a.id+1
        entry = dict(ids=[f.id for f in frames], left=i, pair=[a.id, b.id],
                     duplicate=bool(np.array_equal(a.rgb, b.rgb)), fg=fg_state(a, b),
                     counts=Counter(), samples=[])
        report["intervals"].append(entry)
        if not entry["duplicate"]:
            links.append((i, entry))
    if not links:
        return
    if "UNMATCHED" not in gallery:
        # Keep one explicitly unscored crop if registration fails everywhere.
        fallback = dict(warnings=[], real="unscored", fg="unscored",
                        real_patches=[dict(xy=[224, 250], fine=None) for _ in frames],
                        fg_patch=dict(xy=[224, 250], fine=None))
        gallery["UNMATCHED"] = [(0, picture_row(frames, fallback, links[0][0], "FIXED CROP"))]
    repeated = len(frames) == 3 and any(
        np.array_equal(frames[2].rgb, f.rgb) for f in frames[:2])
    for pos in GRID:
        z = ground(anchor, pos)
        if z is None:
            continue
        patches = [None]*len(frames)
        fits = [None]*len(frames)
        patches[1] = Patch(anchor, pos, z)
        for j, f in enumerate(frames):
            if j == 1:
                continue
            hit = track(anchor, f, pos)
            if hit is None:
                continue
            q, err = hit
            d = ground(f, q)
            if d is not None and .70 < d/z < 1.30:
                patches[j], fits[j] = Patch(f, q, d), round(err, 3)
        for i, entry in links:
            counts = entry["counts"]
            counts["anchor_ground"] += 1
            if patches[i] is not None and patches[i+1] is not None:
                entry["samples"].append(assess(frames, patches, fits, i,
                                               entry["fg"], repeated, counts))
    for i, entry in links:
        select_rows(frames, entry["samples"], i, gallery)


NOTES = [
    "Each sample is a patch comparison, not a unique incident. Grid cells overlap. "
    "Per-pair totals count a pair once if any qualifying patch exists.",
    "UTC times are file mtimes. IDs must be consecutive. Gaps are unsampled. "
    "Neither FG capture nor file time proves display, latency or dropped frames.",
    "Real RGB8 samples are (3x+1,3y+1) from 1920x1080. Reverse depth is (2x,2y) "
    "from 1280x720. Valid .seq.phase masks require all four depth samples positive. "
    "Without a valid mask only the recorded depth plane is available.",
    "xy is a center in 640x360. A lower-screen depth slope is a road proxy and "
    "can include other surfaces. Real matches use an outer ring, integer translation "
    "and a two-pixel round trip. Perspective and disocclusion can defeat matching.",
    "Fine = mean absolute luma residual from a 3x3 box, clipped at 24 over 48x48. "
    "Gain requires +0.45, ratio >=1.32 with 0.4 offset and +0.22 in >=5/9 tiles. "
    "Loss reverses endpoints. The surrounding 16 tiles supply a blur control.",
    "Controls flag weak texture, >22% surround change, >16% depth scale change, "
    "brightness or structure drift. Local motion blur, aliasing, temporal sharpening, "
    "lighting and scale can pass these controls. Thresholds are heuristic.",
    "Held = one following distinct matched real retaining >=65% of the change "
    "with stable detail (ratio within factor 1.18 plus >=6 consistent tiles). "
    "Two frames cannot establish persistence. No result proves late mip delivery.",
    "FG belongs to the later real file. Its position is fitted near the midpoint "
    "without depth. Dip/spike requires an excursion past both reals. A stable-real "
    "FG outlier is a review lead. Interpolation blur and motion error can look alike.",
    "raw counts precede controls. common includes only comparable real and FG matches. "
    "stable_fg counts use common_stable. Missing/copy/unmatched FG is excluded. "
    "Real changes and FG excursions may co-occur. No matches means unknown.",
    "FG marked context is unscored and centered on the estimated halfway position.",
    "Each interval lists frame ids in real_patches order. left indexes the measured "
    "pair. The anchor is index 1. ring_mae is null for the anchor or missing matches.",
]


def collect(seq, tag):
    report = dict(tag=tag, source=str(seq), notes=NOTES, frames=[], skipped=[],
                  bursts=[], intervals=[])
    files, gallery, pending = {}, {}, []
    for f in seq.glob("*.seq"):
        if not f.stem.isascii() or not f.stem.isdecimal() or len(f.stem) > 20:
            report["skipped"].append([f.name, "invalid ID"])
            continue
        files.setdefault(int(f.stem), []).append(f)

    def flush():
        if len(pending) >= 2:
            window(pending, True, report, gallery)
        pending.clear()

    for i, paths in sorted(files.items()):
        if len(paths) != 1:
            report["skipped"].append([i, "duplicate ID"])
            continue
        try:
            frame = Frame(paths[0])
        except (ValueError, OSError, OverflowError) as ex:
            report["skipped"].append([i, str(ex)])
            continue
        if pending and i != pending[-1].id+1:
            flush()
        if not pending:
            report["bursts"].append([i, i])
        report["bursts"][-1][1] = i
        report["frames"].append(frame.meta)
        if len(pending) == 3:
            window(pending, False, report, gallery)
            pending.pop(0)
        pending.append(frame)
    flush()

    pairs = report["intervals"]
    totals, events = Counter(), Counter()
    for link in pairs:
        totals.update(link["counts"])
        events.update(k for k, v in link["counts"].items() if v)
    report.update(patch_counts=totals, pairs_with=events,
                  fg_pairs=Counter(r["fg"] for r in pairs),
                  duplicate_pairs=sum(int(r["duplicate"]) for r in pairs))
    sizes = [b-a+1 for a, b in report["bursts"]]
    assert len(pairs) == sum(n-1 for n in sizes)
    lines = [
        f'{tag} | {len(report["frames"])} real, {len(sizes)} bursts, '
        f'{sizes.count(3)} triplets, {len(pairs)} adjacent pairs, '
        f'{report["duplicate_pairs"]} repeats, {len(report["skipped"])} skipped',
        f'FG pairs: {dict(report["fg_pairs"])} | valid phase sidecars: '
        f'{sum(f["phase"] == "valid" for f in report["frames"])}',
        f'Real patches: {totals["controlled_real"]}/{totals["matched"]} passed controls. '
        f'Gains/losses {totals["real_gain"]}/{totals["real_loss"]}, '
        f'held gains {totals["held_gain"]} of {totals["checkable_gain"]} checkable, '
        f'held losses {totals["held_loss"]} of {totals["checkable_loss"]} checkable.',
        f'Comparable real + FG patches: {totals["common"]}. '
        f'Real gains/losses {totals["common_real_gain"]}/{totals["common_real_loss"]}, '
        f'FG dips/spikes {totals["common_fg_dip"]}/{totals["common_fg_spike"]}, '
        f'both {totals["both"]}.',
        f'Stable real endpoints: {totals["common_stable"]} comparable patches, '
        f'FG dips/spikes {totals["stable_fg_dip"]}/{totals["stable_fg_spike"]}.',
        f'Pairs with a real gain: {events["real_gain"]}/{events["controlled_real"]} eligible. '
        f'Pairs with held gains: {events["held_gain"]}.',
        "Overlapping patches. A zero denominator means no evidence. Local blur, "
        "motion and resampling can mimic detail changes. Cause and display unknown."
    ]
    report["summary"] = lines
    return report, gallery


def sheet(gallery):
    rows = []
    order = ("HELD", "FG stable reals", "PAIR", "FG varying reals", "WARN real", "WARN FG")
    for i in range(3):
        for group in order:
            if i < len(gallery.get(group, ())):
                rows.append(gallery[group][i][1])
    if not rows and "CONTEXT" in gallery:
        rows = [gallery["CONTEXT"][0][1]]
    if not rows and "UNMATCHED" in gallery:
        rows = [gallery["UNMATCHED"][0][1]]
    if not rows:
        return None
    rows = rows[:12]
    out = Image.new("RGB", (920, 44+160*len(rows)), "#101922")
    pen = ImageDraw.Draw(out)
    pen.text((6, 4), "R = real, FG = generated. UTC file times. Numbers are fine-detail scores. 48x48 centers.", fill="white")
    pen.text((6, 22), "Selected examples only. Blur, resampling and motion can mimic changes. HELD checks one later real.", fill="#ffcb89")
    for j, row in enumerate(rows):
        out.paste(row, (0, 44+160*j))
    return out


def main(tag):
    if tag in ("", ".", "..") or Path(tag).name != tag:
        sys.exit("Expected one run tag")
    try:
        seq = (P/"runs"/tag/"seq").resolve(strict=True)
    except (OSError, RuntimeError) as ex:
        sys.exit(f"Cannot resolve sequence directory: {ex}")
    if not seq.is_dir():
        sys.exit("Missing sequence directory")
    report, gallery = collect(seq, tag)
    image = sheet(gallery)
    report["review_png"] = "review.png" if image is not None else None
    payload = json.dumps(report, indent=2, allow_nan=False)
    # Never write through a run symlink. Reserve the whole output set together.
    for n in range(10000):
        out = P/("road19-"+tag+(f"-{n}" if n else ""))
        try:
            out.mkdir()
            break
        except FileExistsError:
            continue
    else:
        sys.exit("No unused report directory")
    with (out/"report.json").open("x", encoding="utf-8") as f:
        f.write(payload+"\n")
    if image is not None:
        with (out/"review.png").open("xb") as f:
            image.save(f, "PNG")
    print(*report["summary"], sep="\n")
    print(out/"report.json")
    print(out/"review.png" if image is not None else "No matched crops for review.")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("Usage: python3 road19.py <tag>")
    main(sys.argv[1])
