#!/bin/bash
# check.sh: the tracer's code checked in an accl job: fmt, clippy with and
# without observe; the two crates' tests on this commit and on BASE, one
# after the other in the same box, and the tests that fail on one only.
S=$r/summary.txt; mkdir -p "$w"
run() { n=$1; shift; "$@" > "$r/$n.txt" 2>&1; echo "$n exit $?" | tee -a "$S"; }
export CARGO_TARGET_DIR=$w/t-check
run fmt cargo fmt --all -- --check
run clippy cargo clippy -q --workspace --all-targets -- -D warnings
run clippy-observe cargo clippy -q -p phitex-cli --features phitex-tex/observe -- -D warnings
git worktree add -q --detach "$w/wt-base" "$BASE"
tests() { # tests NAME: each crate's failing tests, a line each
  run "$1-defuse" cargo test --no-fail-fast -p phitex-defuse
  run "$1-tex" cargo test --no-fail-fast -p phitex-tex
  cat "$r/$1-defuse.txt" "$r/$1-tex.txt" | grep -E "^test .*FAILED$" | sort -u > "$r/$1-failed.txt"
  echo "$1: $(cat "$r/$1-defuse.txt" "$r/$1-tex.txt" | grep -cE '^test .* ok$') passed, $(wc -l < "$r/$1-failed.txt") failed" | tee -a "$S"
}
tests here
cd "$w/wt-base" && tests base
diff "$r/base-failed.txt" "$r/here-failed.txt" > "$r/failed.diff"; echo "failing on one only (< base, > here):" | tee -a "$S"; tee -a "$S" < "$r/failed.diff"
exit 0
