#!/bin/bash
# mutant-relocate.sh: three tests of lost re-asks here, and with the code as it was
# (`covers`: the range that begins at the node before the old place left out;
# `Ranges::sweep`: a reader asked twice whether it lives;
# `lift`: the walks that stopped at the node left to its commit): red there.
export CARGO_TARGET_DIR=$w/t-rel; R=$PWD
t() { for x in relocate a_reader_that_dies_during a_walk_that_stopped; do cargo test -q --release -p phitex-defuse $x 2>&1; done | grep -aE "test result: .* [1-9][0-9]* passed|FAILED|R kept|fill|2\^20"; }
echo "== with the fix"; t
s=$w/src-mut; rm -rf "$s"; mkdir -p "$s"; git archive HEAD | tar -xm -C "$s"; ln -s "$R/upstream" "$s/upstream"; cd "$s"
sed -i 's/if at < from || (at == from \&\& left.is_none())/if at <= from/' crates/core/defuse/src/commit.rs; sed -i 's/m.retain(|k, _| at.contains_key(&k.1));/m.retain(|_, (_, r)| live(r));/' crates/core/defuse/src/index.rs; sed -i 's/    if !hole {$/    if false {/' crates/core/defuse/src/commit.rs; echo "== without ($(grep -c 'if at <= from' crates/core/defuse/src/commit.rs) and $(grep -c 'retain(|_, (_, r)| live(r))' crates/core/defuse/src/index.rs) changed)"; t
