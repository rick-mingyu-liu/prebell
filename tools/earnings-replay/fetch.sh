#!/usr/bin/env bash
# Saves what the replay reads: the stored facts of every published earnings
# check (from the live D1 and R2, read-only) and each check's press-release
# exhibit (from sec.gov, public).
#
#   tools/earnings-replay/fetch.sh [WORK] [TICKER ACCESSION URL]...
#
# WORK defaults to tools/earnings-replay/work. Extra exhibits that have no
# published check (a failed run's) are given as TICKER ACCESSION URL triples.
# sec.gov is read as the generator reads it: with PreBell's declared
# User-Agent, one request at a time, under two a second. A file already saved
# is not fetched again. Needs wrangler (through pnpm, from crates/generator),
# python3 and curl.
set -euo pipefail

tool="$(cd "$(dirname "$0")" && pwd)"
work="${1:-$tool/work}"
[ $# -gt 0 ] && shift
mkdir -p "$work/facts" "$work/exhibits"
work="$(cd "$work" && pwd)"
ua="PreBell/0.1 (+https://prebell.site; ops@prebell.site)"
cd "$tool/../../crates/generator"

pnpm exec wrangler d1 execute prebell --remote --json \
  --command "SELECT facts_r2_key FROM posts WHERE content_type='earnings' ORDER BY trading_date" \
  | python3 -I -c "import sys,json; [print(r['facts_r2_key']) for r in json.load(sys.stdin)[0]['results']]" \
  > "$work/keys.txt"

while read -r key; do
  f="$work/facts/${key//\//_}"
  [ -s "$f" ] && continue
  pnpm exec wrangler r2 object get "prebell-facts/$key" --remote --file "$f" >/dev/null
done < "$work/keys.txt"

python3 -I - "$work" > "$work/urls.txt" <<'PY'
import glob, json, sys
for f in sorted(glob.glob(sys.argv[1] + "/facts/*.json")):
    d = json.load(open(f))
    u = d["exhibit_url"]
    u = u.get("Value") if isinstance(u, dict) else u
    if u:
        print(d["ticker"], d["accession"], u)
PY
while [ $# -ge 3 ]; do
  echo "$1 $2 $3" >> "$work/urls.txt"
  shift 3
done

failed=0
while read -r ticker accession url; do
  f="$work/exhibits/${ticker}_${accession}.htm"
  [ -s "$f" ] && continue
  case "$url" in
    https://www.sec.gov/Archives/*) ;;
    *) echo "not an EDGAR archive url: $url" >&2; failed=1; continue ;;
  esac
  code="$(curl -s -o "$f" -w "%{http_code}" -A "$ua" "$url")"
  if [ "$code" != 200 ]; then
    echo "$code $ticker $url" >&2
    rm -f "$f"
    failed=1
  fi
  sleep 0.7
done < "$work/urls.txt"

echo "facts: $(ls "$work/facts" | wc -l | tr -d ' '); exhibits: $(ls "$work/exhibits" | wc -l | tr -d ' '); in $work"
exit "$failed"
