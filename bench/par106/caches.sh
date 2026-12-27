#!/bin/bash
# caches.sh DOC: whether an edit's time depends on the graph its session
# loads. At each of JS, N caches of their own: a first session (clean, its
# graph saved) and a second on that graph, KINDS edited in both, by the
# release binary and by the profiling one (its log kept).
set -u
S=$r/summary.txt; O=$r/log; N=${N:-10} JS=${JS:-"8 16"}; mkdir -p "$O" "$w/b/rel" "$w/b/po"
b() { CARGO_TARGET_DIR=$w/t-$1 cargo build -q --release -p phitex-cli ${2:+--features $2} > "$r/build-$1.txt" 2>&1 && cp "$w/t-$1/release/phitex" "$w/b/$1/phitex" || { grep -A12 '^error' "$r/build-$1.txt" | head -40 | tee -a "$S"; }; }
b rel & b po phitex-tex/profile,phitex-tex/observe & wait
[ -x "$w/b/rel/phitex" ] && [ -x "$w/b/po/phitex" ] || exit 1
. bench/par106/common.sh
export EDITS_PROF_WARM=2 KINDS=${KINDS:-sentence} PHITEX_RUN_TIMES=1 PHITEX_TIMELINE_ALL=1 PHITEX_RUN_LOG=1
doc $1
for i in $(seq $N); do for j in $JS; do
  c=$w/caches/$i-$j; mkdir -p "$c"; cp -a "$D/$1" "$c/$1"
  for s in 1 2; do
    o=$O/$i-j$j-s$s
    python3 -I bench/par106/edits.py "$w/b/rel/phitex" "$w/b/po/phitex" "$c/$1" "$(main_of $1)" "$o" "$cores" "$j" "${REPS:-3}" --exact-pdf > "$o.txt" 2>&1 || say "FAILED $o"
    say "cache $i -j$j session $s: $(grep -oE "^  [a-z]+ +j[0-9]+ +\{'ms': [0-9]+" "$o.txt" | sed "s/{'ms'://" | tr -s ' ' | tr '\n' ' ') | profiled $(grep '^  acct' "$o.txt" | grep -oE '"(wall|runs)": [0-9.]+' | tr '\n' ' ')"
    gzip -f "$o"/*.err "$o"/*.log
  done
done; done
exit 0
