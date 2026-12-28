#!/bin/bash
# layout.sh REV...: whether a difference of a percent in time between revisions
# is their work or where the linker put it: each linked with its functions in
# SEEDS random orders, a clean -j1 build (starts off, no graph) of DOCS by every
# binary in turn, REPS times; each revision against the first.
set -u
mkdir -p "$r"; S=$r/summary.txt; export SEEDS=${SEEDS:-"1 2 3 4 5 6 7 8"} REVS="$*"
ld=$PWD/bench/par106/shuffle-clang
mk() { local n=$1 s=$w/src-l$1; rm -rf "$s"; mkdir -p "$s"; git archive "$1" | tar -xm -C "$s"; ln -s "$PWD/upstream" "$s/upstream"
  (cd "$s" && touch crates/cli/src/main.rs && SHUFFLED=$w/l$n CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=$ld CARGO_TARGET_DIR=$w/t-l$n cargo build -q --release -p phitex-cli) > "$r/build-$n.txt" 2>&1 || { tail -20 "$r/build-$n.txt"; return 1; }
  for x in $SEEDS; do mkdir -p "$w/b/l$n-$x"; cp "$w/l$n.$x" "$w/b/l$n-$x/phitex" || { tail -5 "$w/l$n.log"; return 1; }; done; }
ps=; for n in "$@"; do mk "$n" & ps="$ps $!"; done; for p in $ps; do wait $p || exit 1; done
. bench/par106/common.sh
for d in ${DOCS:-amsldoc acm}; do rm -rf "$D/$d"; doc $d; python3 -I bench/par106/layout.py "$D/$d" $(main_of $d) "$cores" ${REPS:-10} | tee -a "$S"; done
