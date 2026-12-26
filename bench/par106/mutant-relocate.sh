#!/bin/bash
# mutant-relocate.sh: ten tests of lost re-asks here, and with the code as it was
# (`covers`: the range that begins at the node before the old place left out;
# `Ranges::sweep`: a reader asked twice whether it lives;
# `lift`: the walks that stopped at the node left to its commit,
# or taken once it had landed; `stop_at`: not asked whether the node moved;
# `rel_value_at`: searched on no one layout;
# `reask_later`, `reask_on`: not asked whether a rebalance came in between, or a split;
# `lift`, `retract`: contributions taken back and not walked yet left out;
# `Beside`: a neighbour that has moved since taken for one that stayed): red there.
export CARGO_TARGET_DIR=$w/t-fix; R=$PWD
t() { for x in relocate a_reader_that_dies_during a_walk_ a_relations_input a_relation_moved a_walk_goes_from a_contribution_taken a_nodes_old_place; do cargo test -q --release -p phitex-defuse $x 2>&1; done | grep -aE "test result: .* [1-9][0-9]* passed|FAILED|R kept|the walk is left|the mover took|a step from|N stands|R kept|N never|fill|2\^20"; }
echo "== with the fix"; t
s=$w/src-mut; rm -rf "$s"; mkdir -p "$s"; git archive HEAD | tar -xm -C "$s"; ln -s "$R/upstream" "$s/upstream"; cd "$s"
export CARGO_TARGET_DIR=$w/t-mut  # (its own: in one folder cargo ran the last job's changed build as this one)
sed -i 's/if at < from || (at == from \&\& left.is_none())/if at <= from/' crates/core/defuse/src/commit.rs; sed -i 's/m.retain(|k, _| at.contains_key(&k.1));/m.retain(|_, (_, r)| live(r));/' crates/core/defuse/src/index.rs; sed -i 's/let stopped = m.stopped.lock().take();/let stopped = Vec::new();/; s/for \&(f, level) in \&left.stopped {/let late = if left.hole { m.stopped.lock().take() } else { left.stopped.clone() }; for \&(f, level) in \&late {/; s/    if n.pos_hint() != at {/    if false {/; /^pub(crate) fn rel_value_at/,/^}/s/read::on_one_layout(eng, || {/({/; s/    if eng.layout_gen.load(Ordering::Acquire) != layout {$/    if false {/; s/\&\& (eng.seg(at).lo > s.lo || (seen.is_none() \&\& at != cur))$/\&\& at.0 == u32::MAX/; s/ == k)$/ >= k)/; s/^    add_missing(\&mut contribs, ranges);$/    drop(ranges);/; s/^        add_missing(\&mut changed_contribs, ranges);$/        drop(ranges);/' crates/core/defuse/src/commit.rs; echo "== without ($(grep -c 'if at <= from' crates/core/defuse/src/commit.rs) and $(grep -c 'retain(|_, (_, r)| live(r))' crates/core/defuse/src/index.rs) changed)"; t
