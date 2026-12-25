#!/bin/bash
# lint.sh: fmt and clippy, with and without observe, in an accl job.
S=$r/summary.txt; mkdir -p "$w"; export CARGO_TARGET_DIR=$w/t-check
run() { n=$1; shift; "$@" > "$r/$n.txt" 2>&1; echo "$n exit $?" | tee -a "$S"; grep -E "^error|^ +--> " "$r/$n.txt" | head -20; }
run fmt cargo fmt --all -- --check
run clippy cargo clippy -q --workspace --all-targets -- -D warnings
run clippy-observe cargo clippy -q -p phitex-cli --features phitex-tex/observe -- -D warnings
exit 0
