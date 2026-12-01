#!/usr/bin/env bash
# Scan files with VirusTotal and print a Markdown table of the verdicts (ticket: RecompLauncher validation asks for
# a scan of the release archives). Used by .github/workflows/virustotal.yml after a release; runs locally too.
# Usage: VT_API_KEY=<key> tools/virustotal-scan.sh [--max-malicious N] [--out report.md] <file>...
# - A file whose SHA-256 VirusTotal already knows is not uploaded again: its last report is used.
# - Otherwise it is uploaded (files over 32 MB through the upload URL the API hands out) and the analysis polled.
# - Prints one Markdown table row per file: engines that flag it malicious / suspicious, harmless, undetected, and the
#   link to the report. --out also writes the table to a file.
# - Exit code: 0 done, 1 an error (key, network, timeout), 3 a file flagged malicious by more engines than
#   --max-malicious (default: never fails on verdicts: Rust executables draw a few false positives).
# Environment: VT_API_KEY (required); VT_API_URL (default https://www.virustotal.com/api/v3, for tests);
#   VT_REQUEST_INTERVAL seconds between API calls (default 16: the free key allows 4 a minute; 0 for tests or a premium key);
#   VT_POLL_INTERVAL (default 20) and VT_POLL_TIMEOUT (default 900) seconds for a running analysis.
set -euo pipefail

API="${VT_API_URL:-https://www.virustotal.com/api/v3}"
SPACING="${VT_REQUEST_INTERVAL:-16}"
POLL="${VT_POLL_INTERVAL:-20}"
TIMEOUT="${VT_POLL_TIMEOUT:-900}"
max_malicious="" out="" files=()
while [ $# -gt 0 ]; do
  case "$1" in
    --max-malicious) max_malicious="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    -h|--help) sed -n 2,15p "$0"; exit 0 ;;
    -*) echo "unknown option $1" >&2; exit 1 ;;
    *) files+=("$1"); shift ;;
  esac
done
[ "${#files[@]}" -gt 0 ] || { echo "usage: VT_API_KEY=... tools/virustotal-scan.sh [options] <file>..." >&2; exit 1; }
[ -n "${VT_API_KEY:-}" ] || { echo "VT_API_KEY is not set" >&2; exit 1; }
for tool in curl jq sha256sum; do command -v "$tool" >/dev/null || { echo "$tool is required" >&2; exit 1; }; done

body="$(mktemp)"
trap 'rm -f "$body"' EXIT
last_call=0

# vt <curl args>: one API call with the key; the HTTP status on stdout, the body in $body. Waits `SPACING` seconds
# after the previous call and retries a minute later on 429 (quota), up to five times.
vt() {
  local code tries=0
  while :; do
    local wait=$(( last_call + SPACING - $(date +%s) ))
    [ "$wait" -gt 0 ] && sleep "$wait"
    code="$(curl -sS -o "$body" -w '%{http_code}' -H "x-apikey: $VT_API_KEY" "$@")" || code=000
    last_call=$(date +%s)
    if [ "$code" = 429 ] && [ "$tries" -lt 5 ]; then
      tries=$((tries + 1)); echo "virustotal: quota reached, waiting a minute ($tries/5)" >&2
      [ "$SPACING" -gt 0 ] && sleep 60 || sleep 1
      continue
    fi
    printf '%s' "$code"
    return 0
  done
}

fail() { echo "virustotal: $*" >&2; [ -s "$body" ] && head -c 400 "$body" >&2 && echo >&2; exit 1; }

rows="" worst=0
for f in "${files[@]}"; do
  [ -f "$f" ] || { echo "no such file: $f" >&2; exit 1; }
  name="$(basename "$f")"
  sha="$(sha256sum "$f" | cut -d' ' -f1)"
  stats=""
  code="$(vt "$API/files/$sha")"
  case "$code" in
    200) stats="$(jq -c '.data.attributes.last_analysis_stats' "$body")"
         echo "virustotal: $name already known ($sha)" >&2 ;;
    404) ;;
    401|403) fail "the API key was refused (HTTP $code)" ;;
    *) fail "looking up $name: HTTP $code" ;;
  esac
  if [ -z "$stats" ] || [ "$stats" = null ]; then
    url="$API/files"
    if [ "$(stat -c %s "$f")" -gt 33554432 ]; then
      [ "$(vt "$API/files/upload_url")" = 200 ] || fail "asking for an upload URL for $name"
      url="$(jq -r .data "$body")"
    fi
    echo "virustotal: uploading $name" >&2
    [ "$(vt -F "file=@$f" "$url")" = 200 ] || fail "uploading $name"
    id="$(jq -r .data.id "$body")"
    deadline=$(( $(date +%s) + TIMEOUT ))
    while :; do
      [ "$(vt "$API/analyses/$id")" = 200 ] || fail "polling the analysis of $name"
      [ "$(jq -r .data.attributes.status "$body")" = completed ] && break
      [ "$(date +%s)" -lt "$deadline" ] || fail "the analysis of $name did not finish in ${TIMEOUT}s"
      sleep "$POLL"
    done
    stats="$(jq -c .data.attributes.stats "$body")"
  fi
  read -r mal sus har und < <(jq -r '[.malicious // 0, .suspicious // 0, .harmless // 0, .undetected // 0] | @tsv' <<<"$stats")
  [ "$mal" -gt "$worst" ] && worst="$mal"
  rows+="| \`$name\` | $mal | $sus | $har | $und | [report](https://www.virustotal.com/gui/file/$sha) |"$'\n'
done

table="| Archive | Malicious | Suspicious | Harmless | Undetected | VirusTotal |"$'\n'"|---|---|---|---|---|---|"$'\n'"$rows"
printf '%s' "$table"
[ -n "$out" ] && printf '%s' "$table" > "$out"
if [ -n "$max_malicious" ] && [ "$worst" -gt "$max_malicious" ]; then
  echo "virustotal: a file is flagged malicious by $worst engines (limit $max_malicious)" >&2
  exit 3
fi
