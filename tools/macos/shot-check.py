#!/usr/bin/env python3
"""mac: numbers from the bridge's VICTORY_METAL_SHOT pictures (PNG, 8 bits a channel), with no library beyond Python's.

Usage:
  tools/macos/shot-check.py bars <png>                 the picture's place in the window: the rectangle that is not
                                                       black, and the black bars around it
  tools/macos/shot-check.py sharp <png> [--crop x,y,w,h]
                                                       detail: the mean luma step between neighbouring pixels (higher is
                                                       sharper, or noisier), over the crop (default: the middle 60%)
  tools/macos/shot-check.py diff <png> <png> [--crop x,y,w,h]
                                                       how alike two pictures are: the mean luma difference (0-255) and
                                                       the share of pixels more than 16 apart, over the crop
Luma is 0.299 R + 0.587 G + 0.114 B of the stored values (sRGB, as the window shows them).
"""
import struct
import sys
import zlib


def read_png(path):
    with open(path, "rb") as f:
        data = f.read()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise SystemExit(f"{path}: not a PNG")
    pos, idat, w = 8, [], None
    while pos < len(data):
        n, kind = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + n]
        pos += 12 + n
        if kind == b"IHDR":
            w, h, depth, ctype, _, _, interlace = struct.unpack(">IIBBBBB", body)
            if depth != 8 or ctype not in (2, 6) or interlace:
                raise SystemExit(f"{path}: only 8-bit RGB/RGBA, not interlaced (depth {depth}, colour type {ctype})")
            bpp = 3 if ctype == 2 else 4
        elif kind == b"IDAT":
            idat.append(body)
        elif kind == b"IEND":
            break
    raw = zlib.decompress(b"".join(idat))
    stride = w * bpp
    rows, prev = [], bytearray(stride)
    for y in range(h):
        ft = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        if ft == 1:
            for i in range(bpp, stride):
                line[i] = (line[i] + line[i - bpp]) & 255
        elif ft == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 255
        elif ft == 3:
            for i in range(stride):
                left = line[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + ((left + prev[i]) >> 1)) & 255
        elif ft == 4:
            for i in range(stride):
                a = line[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(line)
        prev = line
    # luma rows
    luma = []
    for line in rows:
        r, g, b = line[0::bpp], line[1::bpp], line[2::bpp]
        luma.append([(299 * r[i] + 587 * g[i] + 114 * b[i]) // 1000 for i in range(w)])
    return w, h, luma


def crop_of(args, w, h):
    if "--crop" in args:
        x, y, cw, ch = (int(v) for v in args[args.index("--crop") + 1].split(","))
    else:
        x, y, cw, ch = int(w * 0.2), int(h * 0.2), int(w * 0.6), int(h * 0.6)
    return x, y, min(cw, w - x), min(ch, h - y)


def bars(path):
    w, h, L = read_png(path)
    dark = 2
    cols = [max(L[y][x] for y in range(0, h, 4)) for x in range(w)]
    rows = [max(L[y][0::4]) for y in range(h)]
    x0 = next((x for x in range(w) if cols[x] > dark), w)
    x1 = next((x for x in range(w - 1, -1, -1) if cols[x] > dark), -1)
    y0 = next((y for y in range(h) if rows[y] > dark), h)
    y1 = next((y for y in range(h - 1, -1, -1) if rows[y] > dark), -1)
    if x1 < x0 or y1 < y0:
        print(f"{path}: {w}x{h}, all black")
        return
    pw, ph = x1 - x0 + 1, y1 - y0 + 1
    print(f"{path}: {w}x{h}; picture {pw}x{ph} at {x0},{y0} (aspect {pw / ph:.4f}; 16:9 is 1.7778); "
          f"bars left {x0}, right {w - 1 - x1}, top {y0}, bottom {h - 1 - y1}")


def sharp(path, args):
    w, h, L = read_png(path)
    x, y, cw, ch = crop_of(args, w, h)
    total, n = 0, 0
    for yy in range(y, y + ch - 1):
        row, below = L[yy], L[yy + 1]
        for xx in range(x, x + cw - 1):
            v = row[xx]
            total += abs(row[xx + 1] - v) + abs(below[xx] - v)
            n += 1
    print(f"{path}: {w}x{h}; crop {x},{y} {cw}x{ch}: detail {total / n / 2:.3f} (mean luma step to a neighbour)")


def diff(a, b, args):
    wa, ha, La = read_png(a)
    wb, hb, Lb = read_png(b)
    if (wa, ha) != (wb, hb):
        raise SystemExit(f"sizes differ: {wa}x{ha} and {wb}x{hb}")
    x, y, cw, ch = crop_of(args, wa, ha)
    total, far, n = 0, 0, 0
    for yy in range(y, y + ch):
        ra, rb = La[yy], Lb[yy]
        for xx in range(x, x + cw):
            d = abs(ra[xx] - rb[xx])
            total += d
            far += d > 16
            n += 1
    print(f"{a} vs {b}: crop {x},{y} {cw}x{ch}: mean luma difference {total / n:.2f}, {100 * far / n:.1f}% of pixels more than 16 apart")


def main():
    a = sys.argv[1:]
    if not a or a[0] not in ("bars", "sharp", "diff"):
        print(__doc__)
        return 2
    if a[0] == "bars":
        for p in a[1:]:
            bars(p)
    elif a[0] == "sharp":
        sharp(a[1], a[2:])
    else:
        diff(a[1], a[2], a[3:])
    return 0


if __name__ == "__main__":
    sys.exit(main())
