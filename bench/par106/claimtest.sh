#!/bin/bash
# claimtest.sh: the claim tests with the fix, and without it (commit.rs of BASE
# with this tree's tests): they must fail there.
set -u
S=$r/summary.txt; export CARGO_TARGET_DIR=$w/t
cargo test -q -p phitex-defuse --test tests claim 2>&1 | tail -15 | tee "$S"
cargo test -q -p phitex-defuse --lib claim 2>&1 | tail -6 | tee -a "$S"
git show ${BASE:-551aa3f15}:crates/core/defuse/src/commit.rs > crates/core/defuse/src/commit.rs 2>/dev/null || { mkdir -p "$w/b"; git archive ${BASE:-551aa3f15} crates/core/defuse/src/commit.rs | tar x -C "$w/b"; cp "$w/b/crates/core/defuse/src/commit.rs" crates/core/defuse/src/commit.rs; }
echo "== without the fix" >> "$S"
cargo test -q -p phitex-defuse --test tests claim_stood 2>&1 | grep -E "^test |panicked|claimed|stands|test result|left|right" | head -30 | tee -a "$S"
