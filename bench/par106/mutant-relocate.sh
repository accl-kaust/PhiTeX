#!/bin/bash
# mutant-relocate.sh: defuse's relocate tests here, and with `covers` as it was
# (the range that begins at the node before the old place left out): red there.
export CARGO_TARGET_DIR=$w/t-rel; R=$PWD
t() { cargo test -q --release -p phitex-defuse relocate 2>&1 | grep -aE "test result: .* [1-9][0-9]* passed|FAILED|fill"; }
echo "== with the fix"; t
s=$w/src-mut; rm -rf "$s"; mkdir -p "$s"; git archive HEAD | tar -x -C "$s"; ln -s "$R/upstream" "$s/upstream"; cd "$s"
sed -i 's/if at < from || (at == from \&\& left.is_none())/if at <= from/' crates/core/defuse/src/commit.rs; echo "== without ($(grep -c 'if at <= from' crates/core/defuse/src/commit.rs) changed)"; t
