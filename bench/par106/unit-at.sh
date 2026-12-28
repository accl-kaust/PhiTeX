#!/bin/bash
# unit-at.sh TEST REV...: one unit test of the defuse crate at each revision.
set -u; R=$PWD; t=$1; shift; mkdir -p "$r"
for v in "$@"; do s=$w/src-u-$v; mkdir -p "$s"; git archive "$v" | tar -xm -C "$s"; [ -e "$s/upstream" ] || ln -s "$R/upstream" "$s/upstream"; echo "== $v"
  (cd "$s" && CARGO_TARGET_DIR=$w/t-unit timeout 1200 cargo test -q --release -p phitex-defuse --lib -- "$t" 2>&1 | grep "panicked\|kept\|^test result\|error" | head -8); done | tee "$r/summary.txt"
