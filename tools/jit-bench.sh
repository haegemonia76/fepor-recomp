#!/usr/bin/env bash
# Speed of the compiled game code, headless: plays the title, menus and demo from a fresh start with no pad
# input and prints the game frames per real second (`FEPOR_TRACE=vi`) summarised, optionally with a `perf`
# profile of the guest threads (ticket #80, ADR 0024/0036).
# Usage: tools/jit-bench.sh --data <data-dir> [--bin <fepor-game>] [--speed 4] [--seconds 60]
#                           [--perf [--perf-delay <seconds>]] [--card <raw>] [--trace <list>] [--out <log>]
# --bin    another build to compare (e.g. a `git worktree` of the commit before, built with
#          CARGO_TARGET_DIR=<dir> cargo build --release -p fepor-game); default target/release/fepor-game
# --perf   `perf record` (cpu-clock) for the whole run, or from --perf-delay on (the slow scenes start about
#          19 s into a x4 run), then the 20 symbols with the most samples
# --trace  extra FEPOR_TRACE items besides vi (e.g. gxhash: a hash of every presented frame, to compare builds
#          at x1, where no frame is dropped; at x4 a slower build drops frames and the sequences differ)
# Output: the number of one-second samples, the minimum, the median and the share of seconds at 95 % of the
# speed's full rate (speed x 60) after the first 5 s. Read the vi: lines in --out for the series.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
data="" bin="$ROOT/target/release/fepor-game" speed=4 seconds=60 perf=0 delay="" card="" trace="" out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --data) data="$2"; shift 2 ;;
    --bin) bin="$2"; shift 2 ;;
    --speed) speed="$2"; shift 2 ;;
    --seconds) seconds="$2"; shift 2 ;;
    --perf) perf=1; shift ;;
    --perf-delay) delay="$2"; shift 2 ;;
    --card) card="$2"; shift 2 ;;
    --trace) trace=",$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
[ -n "$data" ] || { echo "usage: tools/jit-bench.sh --data <data-dir> [options]" >&2; exit 2; }
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
log="${out:-$work/run.log}"
# a copy of the card: the game writes to it
if [ -n "$card" ]; then cp "$card" "$work/card.raw"; else card_env=none; fi
export FEPOR_HEADLESS=1 FEPOR_SPEED="$speed" FEPOR_NO_AUDIO=1 FEPOR_TRACE="vi$trace"
export FEPOR_MEMCARD_A="${card:+$work/card.raw}${card_env:-}"
cmd=(timeout "$seconds" "$bin" --data "$data")
if [ "$perf" = 1 ]; then
  pargs=(-F 999 -e cpu-clock:u -o "$work/perf.data")
  [ -n "$delay" ] && pargs+=(-D "$((delay * 1000))")
  perf record "${pargs[@]}" -- "${cmd[@]}" > "$log" 2>&1 || true
else
  "${cmd[@]}" > "$log" 2>&1 || true
fi
python3 - "$log" "$speed" <<'EOF'
import re, statistics, sys
log, speed = sys.argv[1], sys.argv[2]
full = 60.0 * (4.0 if speed == "max" else float(speed))
rates = [float(m.group(1)) for l in open(log) if (m := re.search(r"([\d.]+) game frames/s", l))][5:]
if not rates:
    sys.exit("no vi: lines: did the game start? see " + log)
ok = sum(r >= 0.95 * full for r in rates)
print(f"game frames/s at speed x{speed} (full rate {full:.0f}), {len(rates)} s after the first 5: "
      f"min {min(rates):.1f}, median {statistics.median(rates):.1f}, {100 * ok / len(rates):.0f} % of seconds at 95 % or more")
EOF
if [ "$perf" = 1 ]; then
  perf report -i "$work/perf.data" --no-children --sort symbol 2>/dev/null | grep -v '^#' | grep . | sed 's/  *$//' | cut -c1-120 | head -20
fi
