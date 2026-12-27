#!/bin/bash
# timeswap.sh DOC: whether an edit's time goes with the run times saved in the
# graph its session loads. At -j J, N caches of their own, each the graph of a
# clean build; KINDS edited in sessions on a fresh copy of each; then the
# slowest and the fastest (by KIND) crossed: each graph with its own times and
# with the other's (PHITEX_EXP_TIMES), ROUNDS times in turn.
set -u
S=$r/summary.txt; O=$r/log; N=${N:-20} J=${J:-8} KIND=${KIND:-sentence} ROUNDS=${ROUNDS:-10}; mkdir -p "$O" "$w/b/rel" "$w/kept"
CARGO_TARGET_DIR=$w/t-rel cargo build -q --release -p phitex-cli > "$r/build.txt" 2>&1 && cp "$w/t-rel/release/phitex" "$w/b/rel/phitex" || { tail -30 "$r/build.txt" | tee -a "$S"; exit 1; }
. bench/par106/common.sh
export EDITS_NOPROF=1 KINDS="${KINDS:-letter word sentence}"
doc $1; m=$(main_of $1); C=$w/cur
sess() { local g=$1 t=$2 o=$3; rm -rf "$C"; if [ "$g" = - ]; then mkdir -p "$C"; cp -a "$D/$doc" "$C/$doc"; else cp -a "$w/kept/$g" "$C"; fi
  while pgrep -f "^$w/b/" > /dev/null; do sleep 0.1; done
  PHITEX_EXP_TIMES=$t PHITEX_EXP_DUMP=$o.times python3 -I bench/par106/edits.py "$w/b/rel/phitex" - "$C/$doc" "$m" "$o" "$cores" "$J" "${REPS:-5}" --exact-pdf > "$o.txt" 2>&1 || say "FAILED $o"
  while pgrep -f "^$w/b/" > /dev/null; do sleep 0.1; done
  grep "^  $KIND " "$o.txt" | grep -o "'ms': [0-9.]*" | cut -c7-11; }
doc=$1
for i in $(seq $N); do a=$(sess - "" "$O/$i-first"); rm -rf "$w/kept/$i"; cp -a "$C" "$w/kept/$i"
  b=$(sess $i "" "$O/$i-1"); c=$(sess $i "" "$O/$i-2"); say "graph $i: first $a loaded $b $c"; echo "$i $b $c" >> "$r/med.txt"; done
read slow fast <<< "$(awk '{print ($2+$3)/2, $1}' "$r/med.txt" | sort -n | awk 'NR==1{f=$2} {s=$2} END{print s, f}')"
say "slowest graph $slow, fastest $fast"
for k in $(seq $ROUNDS); do for g in $slow $fast; do for t in $slow $fast; do
  say "graph $g times $t: $(sess $g "$O/$t-1.times" "$O/x-$g-$t-$k")"; done; done; done
grep "^graph [0-9]* times" "$S" | awk '{k=$2" "$4; sub(":","",k); v[k]=v[k]" "$5} END{for (k in v) print "graph, times:", k, "|", v[k]}' | tee -a "$S"
gzip -f "$O"/*/*.err
exit 0
