#!/bin/bash
# guidetest.sh: the two tests of the guide's wait and of a start behind the
# front, 30 times, and that each fails without what it tests.
S=$r/summary.txt; export CARGO_TARGET_DIR=$w/t-chk
t() { cargo test -q --release -p phitex-defuse --test tests -- "$2" > "$r/$1.txt" 2>&1; echo $?; }
A=start::the_text_waits_for_its_guide B=start::a_node_placed_behind_the_front
for x in $A $B; do bad=0; for i in $(seq 30); do e=$(t new $x); [ $e = 0 ] || { bad=$((bad+1)); grep -A3 panicked "$r/new.txt" | head -5 | tee -a "$S"; }; done; echo "$x: $bad bad of 30" | tee -a "$S"; done
echo "no wait: exit $(PHITEX_GUIDE_WAIT=0 t nowait $A) (101 wanted)" | tee -a "$S"; grep -A2 panicked "$r/nowait.txt" | tee -a "$S"
F=crates/core/defuse/src/start.rs; cp $F "$w/keep.rs"; sed -i 's/at_front() || passed(eng, node)/at_front()/' $F
echo "a start behind the front: exit $(t mutant $B) (101 wanted)" | tee -a "$S"; grep -A2 panicked "$r/mutant.txt" | tee -a "$S"; cp "$w/keep.rs" $F
