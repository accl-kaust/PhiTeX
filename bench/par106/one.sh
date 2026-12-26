#!/bin/bash
# one.sh: the tests matching T (of crate P), N times; the output of a failure.
S=$r/summary.txt; export CARGO_TARGET_DIR=$w/t-chk; bad=0
for i in $(seq ${N:-1}); do cargo test -q --release -p ${P:-phitex-tex} ${T:-} > "$r/o-$i.txt" 2>&1 || { bad=$((bad+1)); grep -A25 'panicked\|^error' "$r/o-$i.txt" | head -60 | cut -c1-600 | tee -a "$S"; }; done
grep -h '^test result' "$r"/o-*.txt | grep -v ' 0 passed; 0 failed' | sort | uniq -c | tee -a "$S"; echo "$bad bad of ${N:-1}" | tee -a "$S"; exit $bad
