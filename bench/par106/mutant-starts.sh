#!/bin/bash
# mutant-starts.sh: the tests of starts put right at once, here and with each of
# what does it taken out: green here, one red for each of the others.
set -u
export CARGO_TARGET_DIR=$w/t-fix; R=$PWD; mkdir -p "$r"
t() { { cargo test -q --release -p phitex-defuse --test tests -- start::a_start_is_put start::a_names_read start::a_run_lost_on_a_node start::a_read_its start::a_start_in start::a_start_that_names park::a_kept_read relocate::a_node_placed_after_one_lifted; cargo test -q --release -p phitex-defuse --lib -- a_placement_is_kept_by_labels a_move_leaves_a_node_where; } 2>&1 | grep -aE "^test .*FAILED|^[a-z:]*::.*FAILED|test result|^error" | cut -c1-160; }
{ echo "== here"; t
f=crates/core/defuse/src
for m in "stood on the old start|start.rs|s/let holds = now == rd.seen();/let holds = now == rd.seen() || true;/" \
         "not at work|start.rs|s/if n.start_fixes.load(Ordering::Relaxed) >= CORRECTIONS || !read_moved/if true || !read_moved/" \
         "lost for the front|start.rs|s/if to.raw() >= eng.front.had.load(Ordering::Acquire)/if to.raw() < u64::MAX/" \
         "nothing foreseen|start.rs|s/if !s.by || f == eng.depth_field {/if !s.by || f != eng.depth_field {/" \
         "none taken over|start.rs|s/    } else if !fr.moved_about.load(Ordering::Acquire) {/    } else if true {/" \
         "a label nobody notes|read.rs|/fn label/,/^}/s/if WATCHING.get() == 0 {/if true {/" \
         "a node gone waited for|start.rs|s/(!ended(b)).then_some(b)/Some(b)/" \
         "a late move|commit.rs|s/only_at.is_none_or(|at| m.anchor() == Some(at))/true/" \
         "nobody told after a move|commit.rs|s/x.1.push((by, n));/let _ = (by, n);/" \
         "the kept read not looked at|ctx.rs|s/\&\& !self.me.kept_moved.load(std::sync::atomic::Ordering::Acquire)/\&\& true/"; do
  IFS='|' read -r name file sub <<< "$m"
  s=$w/src-mut; rm -rf "$s"; mkdir -p "$s"; (cd "$R" && git archive HEAD) | tar -xm -C "$s"; ln -s "$R/upstream" "$s/upstream"; cd "$s"; export CARGO_TARGET_DIR=$w/t-mut
  sed -i "$sub" $f/$file; echo "== $name ($(diff "$R/$f/$file" $f/$file | grep -c '^>') lines changed)"; t
done; } | tee "$r/summary.txt"
