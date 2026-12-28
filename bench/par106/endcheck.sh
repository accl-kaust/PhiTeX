#!/bin/bash
# endcheck.sh DOC...: edits.py's kinds in one watch session per -j (JS), REPS
# times each, every read asked again at the end of every evaluation.
set -u
S=$r/summary.txt; O=$r/log; mkdir -p "$O" "$w/b/rel"
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli > "$r/build.txt" 2>&1 && cp "$w/t/release/phitex" "$w/b/rel/phitex" || { tail -30 "$r/build.txt" | tee "$S"; exit 1; }
. bench/par106/common.sh
export EDITS_NOPROF=1 PHITEX_END_CHECK=1
for d in "$@"; do doc $d
  python3 -I bench/par106/edits.py "$w/b/rel/phitex" - "$D/$d" "$(main_of $d)" "$O" "$cores" "${JS:-1 8 16}" "${REPS:-20}" --exact-pdf 2>&1 | tee -a "$S"
  for e in "$O"/*.err; do say "$(basename "$e"): evaluations checked $(grep -ac '^end-checked' "$e"), reads that do not hold $(grep -ac '^end-check:' "$e")"; grep -a '^end-check:' "$e" | head -5 | cut -c1-300 | tee -a "$S"; done
done
gzip -f "$O"/*.err
