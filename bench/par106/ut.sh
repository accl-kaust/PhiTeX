#!/bin/bash
# ut.sh ARGS...: cargo test ARGS, its failures to the summary.
export CARGO_TARGET_DIR=$w/t-ut; cargo test "$@" 2>&1 | grep -E "^test result|FAILED|panicked|^error|failed" | tee "$r/summary.txt" | awk '/test result/{split($0,a," "); p+=a[4]; f+=a[6]; next} {print} END{print p " passed, " f " failed"}'
