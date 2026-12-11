#!/usr/bin/env bash
# Print the path of the newest complete frame Dolphin dumped (`dolphin-run.sh --dump-frames`): the game's own
# picture, never the desktop. The older frames are deleted (`--keep N`, default 300) so the dump does not fill the disk.
# Usage: tools/dolphin-frame.sh --user <dir> [--keep N] [--back K]   (--back K: the frame K frames before the newest)
set -euo pipefail
user="/tmp/dolphin-run-user"; keep=300; back=0
while [ $# -gt 0 ]; do
  case "$1" in
    --user) user="$2"; shift 2 ;;
    --keep) keep="$2"; shift 2 ;;
    --back) back="$2"; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
d="$user/Dump/Frames"
n=$(ls "$d" | sed -n 's/framedump_\([0-9]*\)\.png/\1/p' | sort -n | tail -2 | head -1)   # the newest may be half written
[ -n "$n" ] || { echo "no frames in $d" >&2; exit 1; }
find "$d" -name 'framedump_*.png' | while read -r f; do
  k=${f##*framedump_}; k=${k%.png}
  if [ "$k" -lt $((n - keep)) ]; then rm -f "$f"; fi
done
echo "$d/framedump_$((n - back)).png ($((n)) frames so far)"
