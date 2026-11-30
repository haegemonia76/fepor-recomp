#!/usr/bin/env bash
# What the frame interpolation matcher does on a scripted scene (ticket #83, ADR 0019 and 0097): plays the
# prologue (no card) or the first chapter's map (a card with a save) headless with FEPOR_FPS_MULT, and prints
# the `interp:` lines of FEPOR_TRACE=interp (every 120 frames: the share of frames whose draws all found their
# counterpart, of draws paired and of draws that are the same object, moving, still or fading, and the time
# the pairing takes per frame) and their average over the run.
# Usage: tools/interp-check.sh --data <data-dir> [--scene prologue|map] [--card <raw>] [--mult 2] [--seconds N]
#                              [--bin <fepor-game>] [--dump <dir> [--every N]]
# --scene  prologue (default): new game, no card; map: needs --card with the chapter 1 save (the route of
#          tools/regress.py's `save` script up to the map and the unit list)
# --dump   also write the frames (with the interpolated ones, `frame_N_tXX.png`) to <dir>, one every N guest
#          frames (default 20), to compare crops before/after a change
# The run takes the script's length (110 s for the prologue, 160 s for the map) unless --seconds says less.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
data="" scene=prologue card="" mult=2 seconds="" bin="$ROOT/target/release/fepor-game" dump="" every=20
while [ $# -gt 0 ]; do
  case "$1" in
    --data) data="$2"; shift 2 ;;
    --scene) scene="$2"; shift 2 ;;
    --card) card="$2"; shift 2 ;;
    --mult) mult="$2"; shift 2 ;;
    --seconds) seconds="$2"; shift 2 ;;
    --bin) bin="$2"; shift 2 ;;
    --dump) dump="$2"; shift 2 ;;
    --every) every="$2"; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
[ -n "$data" ] || { echo "usage: tools/interp-check.sh --data <data-dir> [options]" >&2; exit 2; }
intro="A@400+8,START@1000+8,START@1400+8,A@1800+6,LEFT@2000+6,A@2100+6,A@2500+6,START@3000+6,START@3600+6"
case "$scene" in
  prologue) pad="$intro"; card_env=none; seconds="${seconds:-110}"
    for f in $(seq 4200 200 8800); do pad="$pad,A@$f+6"; done ;;
  map) [ -n "$card" ] || { echo "--scene map needs --card" >&2; exit 2; }
    pad="$intro"; seconds="${seconds:-160}"
    for f in $(seq 4200 250 8450); do pad="$pad,A@$f+6"; done ;;
  *) echo "unknown scene $scene" >&2; exit 2 ;;
esac
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
if [ -n "$card" ]; then cp "$card" "$work/card.raw"; card_env="$work/card.raw"; fi
export FEPOR_HEADLESS=1 FEPOR_NO_AUDIO=1 FEPOR_FPS_MULT="$mult" FEPOR_RES=1 FEPOR_TRACE=interp
export FEPOR_PAD="$pad" FEPOR_MEMCARD_A="$card_env"
export FEPOR_DUMP_FRAMES="${dump:-$work/frames}" FEPOR_DUMP_EVERY="$every"
timeout "$seconds" "$bin" --data "$data" > "$work/run.log" 2>&1 || true
grep '^interp:' "$work/run.log" | cut -c1-260 || true
python3 - "$work/run.log" <<'EOF'
import re, sys
rows = [l for l in open(sys.argv[1]) if l.startswith("interp: 120 frames")]
if not rows:
    sys.exit("no interp: lines: did the game start and reach 120 interpolated frames?")
keys = [("frames fully aligned", r"([\d.]+) % of frames fully aligned", "%"), ("draws paired", r"draws ([\d.]+) % paired", "%"),
        ("draws the same object", r"([\d.]+) % same object", "%"), ("  moving", r"\(([\d.]+) % moving", "%"),
        ("  fading", r"([\d.]+) % fading", "%"), ("pairing time per frame", r"pairing ([\d.]+) ms", "ms")]
print(f"average of {len(rows)} windows of 120 frames:")
for name, rx, unit in keys:
    v = [float(m.group(1)) for l in rows if (m := re.search(rx, l))]
    print(f"  {name}: {sum(v) / len(v):.2f} {unit}")
EOF
