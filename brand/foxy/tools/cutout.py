"""Cuts Foxy poses out of a source sheet with a flat #00FF00 background.

    python brand/foxy/tools/cutout.py SOURCE OUT_DIR NAME[@EDGE],NAME[@EDGE],...

One name: the whole picture is one pose. Several names: the picture is a sheet; poses are found as separate
shapes and named in reading order (row by row, left to right). Use "-" to skip a pose.
EDGE (right|left|top|bottom): the side where the pose is cut by the screen edge. That side becomes a perfectly
straight cut, flush with the image border; a drawn edge line, if the sheet has one, is removed."""
import argparse
import pathlib

import numpy as np
from PIL import Image
from scipy import ndimage

PAD = 8    # transparent margin kept around a pose, except on its edge side
TRIM = 3   # pixels shaved off the edge side so the cut is clean
ROT = {"bottom": 0, "right": 1, "top": 2, "left": 3}  # quarter turns that bring each edge to the bottom


def key(rgb):
    """Alpha from how green a pixel is, then remove green spill from the outline."""
    f = rgb.astype(np.float32)
    r, g, b = f[..., 0], f[..., 1], f[..., 2]
    green = g - np.maximum(r, b)                                   # background ~255, character <= 0
    alpha = np.clip((150.0 - green) / (150.0 - 60.0), 0.0, 1.0)    # >150 transparent, <60 opaque
    g = np.minimum(g, np.maximum(r, b))                            # despill: Foxy has no real green
    return np.clip(np.dstack([r, g, b, alpha * 255.0]) + 0.5, 0, 255).astype(np.uint8)


def shapes(alpha, count):
    """Boxes [y0, y1, x0, x1] of the `count` biggest shapes in reading order; small bits join the nearest one."""
    mask = ndimage.binary_closing(alpha > 40, iterations=6)
    labels, n = ndimage.label(mask)
    sizes = ndimage.sum(mask, labels, range(1, n + 1))
    order = np.argsort(sizes)[::-1]
    found = ndimage.find_objects(labels)
    big = [[s[0].start, s[0].stop, s[1].start, s[1].stop] for s in (found[i] for i in order[:count])]
    for i in order[count:]:
        if sizes[i] < 50:
            continue
        s = found[i]
        cy, cx = (s[0].start + s[0].stop) / 2, (s[1].start + s[1].stop) / 2
        b = min(big, key=lambda b: abs((b[0] + b[1]) / 2 - cy) + abs((b[2] + b[3]) / 2 - cx))
        b[0], b[1], b[2], b[3] = min(b[0], s[0].start), max(b[1], s[0].stop), min(b[2], s[1].start), max(b[3], s[1].stop)
    big.sort(key=lambda b: (b[0] + b[1]) / 2)
    row_h = np.median([b[1] - b[0] for b in big])
    out, line = [], []
    for b in big:
        if line and (b[0] + b[1]) / 2 - (line[0][0] + line[0][1]) / 2 > row_h / 2:
            out += sorted(line, key=lambda x: x[2]); line = []
        line.append(b)
    return out + sorted(line, key=lambda x: x[2])


def tight(a):
    """Crop an RGBA array to its visible pixels."""
    ys, xs = np.nonzero(a[..., 3] > 8)
    return a[ys.min():ys.max() + 1, xs.min():xs.max() + 1]


def cut_bottom(a):
    """`a` has its screen edge at the bottom. Remove a drawn edge line and make the bottom a straight cut."""
    al = a[..., 3] > 128
    h, w = al.shape
    cov = al.mean(1)
    # A drawn edge line: a thin band of rows that is almost fully opaque, clearly more than the rows around it.
    r = h - 1
    while r > h // 2:
        if cov[r] >= 0.93:
            top = r
            while top > 0 and cov[top - 1] >= 0.93:
                top -= 1
            near = [cov[max(0, top - 8)]] + ([cov[r + 8]] if r + 8 < h else [])
            if r - top < max(14, h // 30) and max(near) < 0.88:
                a = a[:top - TRIM]
                break
            r = top
        r -= 1
    a = tight(a)
    return a[:max(1, a.shape[0] - TRIM)]


def pose(rgba, box, edge):
    y0, y1, x0, x1 = box
    a = rgba[y0:y1, x0:x1]
    if edge:
        k = ROT[edge]
        a = np.rot90(cut_bottom(np.rot90(a, -k)), k)  # turn so the edge is at the bottom, cut, turn back
    else:
        a = tight(a)
    p = {s: (0 if s == edge else PAD) for s in ROT}
    return np.pad(a, ((p["top"], p["bottom"]), (p["left"], p["right"]), (0, 0)))


def main():
    p = argparse.ArgumentParser()
    p.add_argument("source"); p.add_argument("out"); p.add_argument("names")
    a = p.parse_args()
    specs = [(n.split("@") + [None])[:2] for n in a.names.split(",")]
    rgba = key(np.asarray(Image.open(a.source).convert("RGB")))
    out = pathlib.Path(a.out); out.mkdir(parents=True, exist_ok=True)
    for (name, edge), box in zip(specs, shapes(rgba[..., 3], len(specs))):
        if name == "-":
            continue
        piece = pose(rgba, box, edge)
        Image.fromarray(np.ascontiguousarray(piece), "RGBA").save(out / f"{name}.png", optimize=True)
        print(f"{name}.png  {piece.shape[1]}x{piece.shape[0]}  edge={edge}")


if __name__ == "__main__":
    main()
