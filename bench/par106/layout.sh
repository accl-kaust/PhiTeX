#!/bin/bash
# layout.sh REV_A REV_B DOC...: whether a difference of a percent in time between
# two revisions is their work or where the linker put it: each linked with its
# functions in SEEDS random orders, a clean -j1 build (starts off, no graph) of
# every binary in turn, REPS times. PATCH_B: applied to REV_B first.
set -u
mkdir -p "$r"; S=$r/summary.txt; A=$1 B=$2; shift 2; export SEEDS=${SEEDS:-"1 2 3 4 5 6 7 8"}
ld=$PWD/bench/par106/shuffle-clang
mk() { local s=$w/src-l$2; rm -rf "$s"; mkdir -p "$s"; git archive "$1" | tar -xm -C "$s"; ln -s "$PWD/upstream" "$s/upstream"
  [ -z "${3:-}" ] || (cd "$s" && patch -p1 < "$3") || return 1
  (cd "$s" && touch crates/cli/src/main.rs && SHUFFLED=$w/l$2 CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=$ld CARGO_TARGET_DIR=$w/t-l$2 cargo build -q --release -p phitex-cli) > "$r/build-$2.txt" 2>&1 || { tail -20 "$r/build-$2.txt"; return 1; }
  for n in $SEEDS; do mkdir -p "$w/b/l$2-$n"; cp "$w/l$2.$n" "$w/b/l$2-$n/phitex" || { tail -5 "$w/l$2.log"; return 1; }; done; }
mk "$A" a & x=$!; mk "$B" b "${PATCH_B:-}" & y=$!; wait $x || exit 1; wait $y || exit 1
. bench/par106/common.sh
for d in "$@"; do rm -rf "$D/$d"; doc $d; python3 -I bench/par106/layout.py "$D/$d" $(main_of $d) "$cores" ${REPS:-10} | tee -a "$S"; done
