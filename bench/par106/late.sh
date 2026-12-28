#!/bin/bash
# late.sh DOC: a paragraph taken out or put in at each of AT (parts of the
# text), profiled at -j J: the log of each (log/AT/), for what each pass's
# end changes of what the next one reads.
set -u
S=$r/summary.txt; J=${J:-8}; mkdir -p "$w/b/po"
CARGO_TARGET_DIR=$w/t-po cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 && cp "$w/t-po/release/phitex" "$w/b/po/phitex" || { tail -30 "$r/build.txt" | tee -a "$S"; exit 1; }
. bench/par106/common.sh
export KINDS=paragraph EDITS_PROF_WARM=1 PHITEX_RUN_TIMES=1 PHITEX_RUN_LOG=1
doc $1
for a in ${AT:-0.05 0.12 0.2 0.28 0.36 0.44 0.52 0.6 0.68 0.76 0.84 0.92}; do
  EDITS_AT=$a python3 -I bench/par106/edits.py "$w/b/po/phitex" "$w/b/po/phitex" "$D/$1" "$(main_of $1)" "$r/log/$a" "$cores" "$J" 1 --exact-pdf > "$r/at-$a.txt" 2>&1 || say "FAILED $a"
  gzip -f "$r/log/$a"/*.err "$r/log/$a"/*.log; say "at $a: $(grep '^  acct' "$r/at-$a.txt")"
done
exit 0
