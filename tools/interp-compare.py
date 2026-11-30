#!/usr/bin/env python3
"""Measure what frame interpolation did in a dump made with `tools/interp-check.sh --dump DIR --every 1`.

For every guest frame F that has an interpolated image `frame_F_t50.png` and the real frames F-1 and F, the
pixels that changed between the two real frames are the ones interpolation can improve. Reported (ticket #83):
- identical: the share of those pixels the interpolated image leaves equal to the real frame F (the picture
  was not interpolated there; 100 % would be a frame that was not interpolated at all);
- error: the mean difference of the interpolated image to frame F on those pixels, against the difference
  of frame F-1 to F (about half of it is what an image halfway between them has when it is right).
`--show F OUT.png` writes the pictures side by side: F-1, interpolated, F, and the interpolated image's
difference to F (x4) for the frame you want to look at.

Usage: tools/interp-compare.py DIR [--first N] [--last M] [--thr 8] [--show F OUT.png]
Needs numpy and Pillow (tools/venv.sh makes .venv-tools).
"""
import argparse
import statistics
from pathlib import Path

import numpy as np
from PIL import Image


def load(path):
    return np.asarray(Image.open(path).convert("RGB"), dtype=np.int16)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dir", type=Path)
    ap.add_argument("--first", type=int, default=0)
    ap.add_argument("--last", type=int, default=10**9)
    ap.add_argument("--thr", type=int, default=8, help="a channel difference above this counts as different")
    ap.add_argument("--show", nargs=2, metavar=("F", "OUT"))
    a = ap.parse_args()

    if a.show:
        f = int(a.show[0])
        prev, mid, cur = (load(a.dir / n) for n in (f"frame_{f - 1:05}.png", f"frame_{f:05}_t50.png", f"frame_{f:05}.png"))
        diff = np.clip(np.abs(mid - cur) * 4, 0, 255)
        row = np.concatenate([prev, mid, cur, diff], axis=1).astype(np.uint8)
        Image.fromarray(row).save(a.show[1])
        print("wrote", a.show[1])
        return

    frames = sorted(int(p.name[6:11]) for p in a.dir.glob("frame_?????_t50.png"))
    frames = [f for f in frames if a.first <= f <= a.last and (a.dir / f"frame_{f - 1:05}.png").exists() and (a.dir / f"frame_{f:05}.png").exists()]
    if not frames:
        raise SystemExit("no frame with its t50 image and the real frames before it (dump with --every 1)")
    ident, e_mid, e_prev, used = [], [], [], 0
    for f in frames:
        prev, mid, cur = (load(a.dir / n) for n in (f"frame_{f - 1:05}.png", f"frame_{f:05}_t50.png", f"frame_{f:05}.png"))
        changed = np.abs(cur - prev).max(axis=2) > a.thr
        n = int(changed.sum())
        if n < 50:
            continue
        used += 1
        same = (np.abs(mid - cur).max(axis=2) <= a.thr) & changed
        ident.append(100.0 * int(same.sum()) / n)
        e_mid.append(float(np.abs(mid - cur).mean(axis=2)[changed].mean()))
        e_prev.append(float(np.abs(prev - cur).mean(axis=2)[changed].mean()))
    print(f"{used} of {len(frames)} frames change by more than 50 pixels")
    if used:
        print(f"identical to the real frame: mean {statistics.mean(ident):.1f} %, median {statistics.median(ident):.1f} %")
        print(f"error on changed pixels: interpolated {statistics.mean(e_mid):.2f}, previous frame {statistics.mean(e_prev):.2f}")


if __name__ == "__main__":
    main()
