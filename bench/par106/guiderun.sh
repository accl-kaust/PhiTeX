#!/bin/bash
# guiderun.sh: the two tests that count the pages' routines' runs, with the guide, REPS times under each of ENVS ("A=1+B=2,C=3"): the runs, the starts used and refuted; FIELDS=1: the first of each traced, the refuted by field.
set -u
S=$r/summary.txt; REPS=${REPS:-3}; export CARGO_TARGET_DIR=$w/t-gr PHITEX_GUIDE=1 PHITEX_STARTS_REPORT=1
cargo test --release -p phitex-tex ${FIELDS:+--features profile,observe} --test latex --no-run > "$r/b.txt" 2>&1 || { tail -20 "$r/b.txt"; exit 1; }
for E in ${ENVS//,/ }; do for i in $(seq $REPS); do t=$r/${E//[^A-Za-z0-9]/_}-$i.txt
  env ${E//+/ } ${FIELDS:+PHITEX_STANDS_TRACE=1} cargo test --release -p phitex-tex ${FIELDS:+--features profile,observe} --test latex -- --nocapture --test-threads=1 floats2col_routines lineno_numbered > "$t" 2>&1
  grep -aE "finisher runs$|finishers placed, |starts: used [1-9]" "$t" | sed 's/: lines: .*//; s/^test .*\.\.\. //' | tr '\n' ';' | sed "s/^/$E $i: /" | tee -a "$S"; echo | tee -a "$S"
  [ -z "${FIELDS:-}" ] || grep -a "^start: node" "$t" | sed 's/.*refuted: \(\S*\).*/\1/; s/[0-9]\{2,\}/N/' | sort | uniq -c | sort -rn | head -25 | tee -a "$S"; done; done
