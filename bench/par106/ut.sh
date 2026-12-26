#!/bin/bash
# ut.sh "ARGS" ["ARGS"...]: cargo test with each, the failures to the summary.
export CARGO_TARGET_DIR=$w/t-ut
for a in "$@"; do echo "== $a"; cargo test $a 2>&1 | grep -E "^test result|FAILED|panicked|^error|failed|left:|right:|runs,|seed|used" | awk '/^test result/{split($0,a," "); p+=a[4]; f+=a[6]; next} {print} END{print p " passed, " f " failed"}'; done | tee "$r/summary.txt"
