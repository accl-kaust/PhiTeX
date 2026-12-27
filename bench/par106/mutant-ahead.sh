#!/bin/bash
# mutant-ahead.sh: `a_node_past_the_frontier_runs_three_times_a_pass_on_the_last_passs_state`
# here ten times, and with no run on the last pass's state, and with no end to them: red there.
export CARGO_TARGET_DIR=$w/t-fix; R=$PWD
t() { cargo test -q --release -p phitex-defuse a_node_past_the_frontier_runs_three 2>&1 | grep -aE "test result: .* [1-9][0-9]* (passed|failed)|left:|page:|error" | cut -c1-240; }
echo "== here"; for i in $(seq 10); do t; done
for k in 0 200; do s=$w/src-$k; rm -rf "$s"; mkdir -p "$s"; git archive HEAD | tar -xm -C "$s"; ln -s "$R/upstream" "$s/upstream"; cd "$s"; export CARGO_TARGET_DIR=$w/t-$k
  sed -i "s/^const AHEAD_A_PASS: u64 = 3;/const AHEAD_A_PASS: u64 = $k;/" crates/core/defuse/src/sched.rs; echo "== $k times"; t; cd "$R"; done
