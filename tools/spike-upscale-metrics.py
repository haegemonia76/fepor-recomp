#!/usr/bin/env python3
"""EXPERIMENTAL (spike/41-upscaling): PSNR / SSIM of candidate upscaled dumps against a reference dump of
the same frame, plus zoomed crops side by side. Needs .venv-tools (numpy, Pillow).

  spike-upscale-metrics.py REF.png CAND.png... [--crop x,y,w,h --zoom N --out sheet.png]
"""
import argparse, math
import numpy as np
from PIL import Image, ImageDraw

def load(p): return np.asarray(Image.open(p).convert("RGB"), dtype=np.float64)

def psnr(a, b):
    m = ((a - b) ** 2).mean()
    return float("inf") if m == 0 else 10 * math.log10(255 * 255 / m)

def box(a, k=7):
    # separable box filter via cumulative sums (valid region)
    c = np.cumsum(np.pad(a, ((1, 0), (0, 0))), axis=0); a = c[k:] - c[:-k]
    c = np.cumsum(np.pad(a, ((0, 0), (1, 0))), axis=1); return (c[:, k:] - c[:, :-k]) / (k * k)

def ssim(a, b):
    a = a @ [0.299, 0.587, 0.114]; b = b @ [0.299, 0.587, 0.114]
    C1, C2 = (0.01 * 255) ** 2, (0.03 * 255) ** 2
    ma, mb = box(a), box(b)
    va, vb, cov = box(a * a) - ma * ma, box(b * b) - mb * mb, box(a * b) - ma * mb
    s = ((2 * ma * mb + C1) * (2 * cov + C2)) / ((ma * ma + mb * mb + C1) * (va + vb + C2))
    return s.mean()

ap = argparse.ArgumentParser()
ap.add_argument("ref"); ap.add_argument("cand", nargs="+")
ap.add_argument("--crop"); ap.add_argument("--zoom", type=int, default=4); ap.add_argument("--out")
ap.add_argument("--labels")
a = ap.parse_args()
ref = load(a.ref)
for c in a.cand:
    x = load(c)
    print(f"{c}: PSNR {psnr(ref, x):6.2f} dB  SSIM {ssim(ref, x):.4f}")
if a.crop and a.out:
    cx, cy, cw, ch = map(int, a.crop.split(","))
    names = [a.ref] + a.cand
    labels = a.labels.split(",") if a.labels else names
    tiles = []
    for n, l in zip(names, labels):
        im = Image.open(n).convert("RGB").crop((cx, cy, cx + cw, cy + ch))
        im = im.resize((cw * a.zoom, ch * a.zoom), Image.NEAREST)
        d = ImageDraw.Draw(im); d.rectangle((0, 0, 8 * len(l) + 6, 14), fill=(0, 0, 0)); d.text((3, 2), l, fill=(255, 255, 0))
        tiles.append(im)
    cols = min(len(tiles), 3); rows = (len(tiles) + cols - 1) // cols
    W, H = tiles[0].size
    sheet = Image.new("RGB", (W * cols, H * rows))
    for i, t in enumerate(tiles): sheet.paste(t, ((i % cols) * W, (i // cols) * H))
    sheet.save(a.out)
