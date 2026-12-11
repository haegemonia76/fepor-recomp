#!/usr/bin/env bash
# Send pad steps to a Dolphin started with `tools/dolphin-run.sh --detach --user <dir>`.
# Usage: tools/dolphin-pad.sh --user <dir> <step>...   (steps as in dolphin-run.sh: wait:<s> press:<BTN> stick:<dir> mash:<BTN>:<s>)
set -euo pipefail
user="/tmp/dolphin-run-user"
if [ "${1:-}" = "--user" ]; then user="$2"; shift 2; fi
[ -p "$user/Pipes/pad" ] || { echo "no pad pipe in $user (start Dolphin with dolphin-run.sh --detach)" >&2; exit 2; }
exec 3>"$user/Pipes/pad"
for step in "$@"; do
  case "$step" in
    wait:*) sleep "${step#wait:}" ;;
    press:*) echo "PRESS ${step#press:}" >&3; sleep 0.3; echo "RELEASE ${step#press:}" >&3 ;;
    stick:*)
      case "${step#stick:}" in
        left) xy="0 0.5" ;; right) xy="1 0.5" ;; up) xy="0.5 1" ;; down) xy="0.5 0" ;;
        *) echo "unknown stick direction ${step#stick:}" >&2; exit 2 ;;
      esac
      echo "SET MAIN $xy" >&3; sleep 0.4; echo "SET MAIN 0.5 0.5" >&3 ;;
    mash:*)
      IFS=: read -r _ btn secs <<< "$step"
      end=$((SECONDS + secs))
      while [ "$SECONDS" -lt "$end" ]; do
        echo "PRESS $btn" >&3; sleep 0.3; echo "RELEASE $btn" >&3; sleep 1.2
      done ;;
    *) echo "unknown step $step" >&2; exit 2 ;;
  esac
done
