#!/usr/bin/env python3
"""Rebuild a plain GCM/ISO from an extracted folder (`sys/` + `files/`, as `fepor-recomp extract` writes).

Every file goes back to the offset the FST in `sys/fst.bin` gives it, so the result has the original layout
(the gaps are zero). Used to test the disc-image path (`prepare --game disc.iso`) without the original disc.

Usage: tools/pack-gcm.py <extracted-dir> <out.iso>
"""
import struct
import sys
from pathlib import Path


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    root, out = Path(sys.argv[1]), Path(sys.argv[2])
    sysd, filesd = root / "sys", root / "files"
    boot = (sysd / "boot.bin").read_bytes()
    dol_off, fst_off, fst_size = struct.unpack(">III", boot[0x420:0x42C])
    fst = (sysd / "fst.bin").read_bytes()
    count = struct.unpack(">I", fst[8:12])[0]
    names = fst[count * 12:]

    def name(i):
        off = struct.unpack(">I", fst[i * 12:i * 12 + 4])[0] & 0xFFFFFF
        return names[off:names.index(b"\0", off)].decode("shift_jis", "surrogateescape")

    with open(out, "wb") as f:
        def put(off, data):
            f.seek(off)
            f.write(data)

        put(0, boot)
        put(0x440, (sysd / "bi2.bin").read_bytes())
        put(0x2440, (sysd / "apploader.img").read_bytes())
        put(dol_off, (sysd / "main.dol").read_bytes())
        put(fst_off, fst)
        stack = [(count, "")]  # (end index, directory path)
        end = 0
        for i in range(1, count):
            while stack and i >= stack[-1][0]:
                stack.pop()
            base = stack[-1][1] if stack else ""
            flags_name, off, length = struct.unpack(">III", fst[i * 12:i * 12 + 12])
            path = base + name(i)
            if flags_name >> 24:
                stack.append((length, path + "/"))
            else:
                put(off, (filesd / path).read_bytes())
                end = max(end, off + length)
        f.truncate(max(end, 1459978240))
    print(f"{out}: {out.stat().st_size} bytes")


if __name__ == "__main__":
    main()
