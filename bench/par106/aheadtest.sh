#!/bin/bash
# aheadtest.sh: ahead.rs's test, 20 times, and that it fails where a node let
# go is held again on the old limit.
S=$r/summary.txt; export CARGO_TARGET_DIR=$w/t-chk
t() { cargo test -q --release -p phitex-defuse --test tests -- ahead:: > "$r/$1.txt" 2>&1; echo $?; }
for i in $(seq 20); do e=$(t new); [ $e = 0 ] || { echo "FAILED at $i" | tee -a "$S"; tail -20 "$r/new.txt" | tee -a "$S"; exit 1; }; done; echo "new: 20 of 20" | tee -a "$S"
F=crates/core/defuse/src/ahead.rs; cp $F "$w/keep.rs"
sed -i '/a.limit.store(u64::MAX, Ordering::SeqCst);/d' $F; echo "mutant: $(diff "$w/keep.rs" $F | grep -c '^<') lines out, exit $(t mutant) (101 wanted)" | tee -a "$S"
grep "panicked" -A1 "$r/mutant.txt" | tee -a "$S"; cp "$w/keep.rs" $F
