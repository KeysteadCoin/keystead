#!/bin/bash
# Runs every fuzz target for 10 minutes each, the pre-testnet gate (ADR
# 0087). WSL only, with nothing else heavy running: from the WSL shell,
# `bash <checkout>/tools/ci/fuzz-all.sh`, where <checkout> is the Windows
# checkout as WSL sees it (for example /mnt/c/src/keystead; set KEYSTEAD_SRC
# to use another). It works in the ~/keystead mirror (building over /mnt is
# slow), copies each target's corpus and any crash back to the checkout as
# it goes, and writes one line per target to
# fuzz/artifacts/fuzz-all-results.txt.
#
# To resume a run that was stopped, name the first target still to run:
# `bash <checkout>/tools/ci/fuzz-all.sh chat_group`. Targets before it
# are skipped and the results file is added to, not started afresh.
set -u
FROM="${1:-}"
SRC="${KEYSTEAD_SRC:-$(cd "$(dirname "$0")/../.." && pwd)}"
# Run from the mirror itself, SRC would be the mirror: the sync would copy
# the stale mirror onto itself and the corpus copies would go nowhere.
MIRROR="$(mkdir -p ~/keystead && cd ~/keystead && pwd -P)"
if [ "$(cd "$SRC" && pwd -P)" = "$MIRROR" ]; then
  echo "fuzz-all.sh: run it from the Windows checkout (or set KEYSTEAD_SRC), not from ~/keystead" >&2
  exit 1
fi
OUT="$SRC/fuzz/artifacts/fuzz-all-results.txt"
[ -z "$FROM" ] && : > "$OUT"
rsync -a --delete \
  --exclude .git --exclude .cargo --exclude '.env*' --exclude .claude \
  --exclude target --exclude data --exclude node_modules \
  --exclude fuzz/corpus --exclude fuzz/artifacts \
  "$SRC/" ~/keystead/
cd ~/keystead || exit 1
export CARGO_BUILD_JOBS=2
TARGETS=$(grep -A1 '^\[\[bin\]\]' fuzz/Cargo.toml | grep '^name' | sed 's/name = //; s/"//g' | tr -d '\r')
if [ -n "$FROM" ]; then
  echo "$TARGETS" | grep -qx "$FROM" || { echo "no fuzz target named $FROM" >&2; exit 1; }
  TARGETS=$(echo "$TARGETS" | sed -n "/^$FROM\$/,\$p")
fi
echo "start $(date -u +%FT%TZ) targets: $(echo $TARGETS | wc -w)${FROM:+ (resumed at $FROM)}" >> "$OUT"
for t in $TARGETS; do
  mkdir -p "fuzz/corpus/$t"
  [ -d "$SRC/fuzz/corpus/$t" ] && cp -r --update=none "$SRC/fuzz/corpus/$t/." "fuzz/corpus/$t/"
  dirs="fuzz/corpus/$t"
  [ -d "fuzz/seeds/$t" ] && dirs="$dirs fuzz/seeds/$t"
  log="/tmp/fuzz_$t.log"
  # Crash files left by an earlier run stay in the mirror; report only new ones.
  touch /tmp/fuzz_stamp
  timeout 1500 cargo +nightly fuzz run "$t" $dirs -- -max_total_time=600 > "$log" 2>&1
  rc=$?
  runs=$(grep -a -o 'Done [0-9]* runs' "$log" | tail -1)
  mkdir -p "$SRC/fuzz/corpus/$t"
  cp -r --update=none "fuzz/corpus/$t/." "$SRC/fuzz/corpus/$t/"
  new=$(find "fuzz/artifacts/$t" -type f -newer /tmp/fuzz_stamp 2>/dev/null)
  if [ -n "$new" ]; then
    mkdir -p "$SRC/fuzz/artifacts/$t"
    cp -r --update=none "fuzz/artifacts/$t/." "$SRC/fuzz/artifacts/$t/"
    crash="NEW artifacts: $(echo $new | xargs -n1 basename | tr '\n' ' ')"
    cp "$log" "$SRC/fuzz/artifacts/$t/last-run.log"
  else
    crash=""
  fi
  echo "$t exit=$rc ${runs:-no-runs} corpus=$(ls fuzz/corpus/$t | wc -l) $crash" >> "$OUT"
  if [ $rc -ne 0 ] && [ -z "$runs" ]; then tail -5 "$log" | sed "s/^/  $t: /" >> "$OUT"; fi
done
echo "end $(date -u +%FT%TZ)" >> "$OUT"
