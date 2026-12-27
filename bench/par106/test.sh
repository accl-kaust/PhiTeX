#!/bin/bash
# test.sh ARGS...: `cargo test` with these arguments, each failure's
# output in the job's summary.
set -u
cargo test --release "$@" > "$r/test.txt" 2>&1; e=$?
{ grep -E '^test result|^error|FAILED|panicked' "$r/test.txt" | sort | uniq -c | head -60
  grep -A14 '^---- ' "$r/test.txt" | cut -c1-600 | head -200; echo "exit $e"; } | tee "$r/summary.txt"
