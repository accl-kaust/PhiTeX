#!/bin/bash
# check.sh: the tracer's code checked in an accl job: fmt, clippy with and
# without observe, the two crates' tests.
S=$r/summary.txt; mkdir -p "$w"
run() { n=$1; shift; "$@" > "$r/$n.txt" 2>&1; echo "$n exit $?" | tee -a "$S"; }
export CARGO_TARGET_DIR=$w/t-check
run fmt cargo fmt --all -- --check
run clippy cargo clippy -q --workspace --all-targets -- -D warnings
run clippy-observe cargo clippy -q -p phitex-cli --features phitex-tex/observe -- -D warnings
run test-defuse cargo test -q -p phitex-defuse
run test-tex cargo test -q -p phitex-tex
exit 0
