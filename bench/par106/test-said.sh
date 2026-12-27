#!/bin/bash
# test-said.sh TEST REV...: one test of the defuse suite at each revision, all it says, with the placement log.
set -u; R=$PWD; t=$1; shift; mkdir -p "$r"
for v in "$@"; do s=$w/src-$(git rev-parse --short "$v"); mkdir -p "$s"; git archive "$(git rev-parse --verify -q "$v" || echo "origin/$v")" | tar -xm -C "$s"; [ -e "$s/upstream" ] || ln -s "$R/upstream" "$s/upstream"; echo "== $v"
  (cd "$s" && DEFUSE_PLACE_LOG=1 CARGO_TARGET_DIR=$w/t-revs timeout 1200 cargo test -q --release -p phitex-defuse --test tests -- --nocapture --exact "$t" 2>&1 | cut -c1-${C:-400} | tail -${T:-40}); done | tee "$r/summary.txt"
