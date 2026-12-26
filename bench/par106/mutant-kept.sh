#!/bin/bash
# mutant-kept.sh: `a_kept_read_of_the_field_parked_on_is_checked` here, and with
# `Node::kept_moved` not looked at (8182d008d, a45df3926 undone): red there.
export CARGO_TARGET_DIR=$w/t-fix; R=$PWD
t() { cargo test -q --release -p phitex-defuse a_kept_read_of_the_field 2>&1 | grep -aE "test result: .* [1-9][0-9]* (passed|failed)|FAILED|left:|error" | cut -c1-240; }
echo "== with the fix"; t
s=$w/src-mut; rm -rf "$s"; mkdir -p "$s"; git archive HEAD | tar -xm -C "$s"; ln -s "$R/upstream" "$s/upstream"; cd "$s"; export CARGO_TARGET_DIR=$w/t-mut
sed -i 's/&& !self.me.kept_moved.load(std::sync::atomic::Ordering::Acquire)/\&\& true/' crates/core/defuse/src/ctx.rs
echo "== without ($(grep -c '&& true$' crates/core/defuse/src/ctx.rs) changed)"; t
