#!/usr/bin/env python3
"""EXPERIMENTAL (spike/41-upscaling): the upper bound of temporal accumulation on a STATIC scene.

Input: raw x1 dumps made with FEPOR_SPIKE_JITTER=1 FEPOR_SPIKE_OUT=1 (one per frame, a 4x4 grid of sub-pixel
offsets, the game's jitter index in spike_times.txt as the 4th column). Each x1 pixel is a point sample of the
scene at a known sub-pixel position, so the 16 frames interleave exactly into the 4x grid (ideal history, no
motion, no rejection, no blur). Writes the 4x composite; compare it to an x4 render with
spike-upscale-metrics.py.

  spike-taa-accumulate.py DIR OUT.png [--frames a,b,c...] [--scale 4]
"""
import argparse, sys
import numpy as np
from PIL import Image

ap = argparse.ArgumentParser()
ap.add_argument("dir"); ap.add_argument("out"); ap.add_argument("--frames"); ap.add_argument("--scale", type=int, default=4)
a = ap.parse_args()
n = a.scale
ji_of = {}
for line in open(f"{a.dir}/spike_times.txt"):
    f, m, us, ji = line.split()
    ji_of[int(f)] = int(ji)
frames = [int(x) for x in a.frames.split(",")] if a.frames else sorted(ji_of)
acc = cnt = None
for f in frames:
    im = np.asarray(Image.open(f"{a.dir}/frame_{f:05d}_m0.png").convert("RGB"), dtype=np.float64)
    h, w, _ = im.shape
    if acc is None:
        acc = np.zeros((h * n, w * n, 3)); cnt = np.zeros((h * n, w * n, 1))
    ix, iy = ji_of[f] % 4, ji_of[f] // 4
    # sample (x, y) sits at x + 0.5 - jx of the scene: cell 4x + 3 - ix of the 4x grid
    acc[n - 1 - iy::n, n - 1 - ix::n] += im
    cnt[n - 1 - iy::n, n - 1 - ix::n] += 1
filled = (cnt > 0).mean()
print(f"{len(frames)} frames, {filled * 100:.0f} % of the 4x cells filled", file=sys.stderr)
out = acc / np.maximum(cnt, 1)
# unfilled cells (fewer than 16 distinct offsets) stay black: pass all 16 jitter indices
Image.fromarray(np.clip(out + 0.5, 0, 255).astype(np.uint8)).save(a.out)
