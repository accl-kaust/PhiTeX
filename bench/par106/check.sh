#!/bin/bash
# check.sh: format, lints (with and without the skeleton) and the two crates' tests.
S=$r/summary.txt; export CARGO_TARGET_DIR=$w/t-chk; bad=0
run() { local n=$1; shift; "$@" > "$r/$n.txt" 2>&1; local e=$?; echo "$n exit $e" | tee -a "$S"; [ $e = 0 ] || { bad=1; grep -A14 '^error\|^warning\|FAILED\|panicked' "$r/$n.txt" | head -${LINES_MAX:-150} | tee -a "$S"; }; }
run fmt cargo fmt --all --check
run clippy cargo clippy -q -p phitex-tex -p phitex-defuse -p phitex-cli --all-targets -- -D warnings
run clippy-skel cargo clippy -q -p phitex-tex -p phitex-defuse --features phitex-tex/skel -- -D warnings
run test cargo test -q --release -p phitex-tex -p phitex-defuse --no-fail-fast
grep '^test result' "$r/test.txt" | tee -a "$S"
exit $bad
