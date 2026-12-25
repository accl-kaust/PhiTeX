#!/bin/bash
# hop.sh: one document at -j8, each ENVS variant, the release build and the
# profile one (with and without its run log), walls.
set -u
S=$r/summary.txt; F=phitex-tex/profile,phitex-tex/observe
CARGO_TARGET_DIR=$w/t-new cargo build -q --release -p phitex-cli ${FEAT:+--features $FEAT} || exit 1
. bench/par106/common.sh; mkdir -p "$w/b"/new; cp "$w/t-new/release/phitex" "$w/b/new/phitex"
d=${DOC:-amsldoc}; doc $d; m=$(main_of $d); gone() { while pgrep -f "^$w/b/" > /dev/null; do sleep 0.05; done; }
one() { gone; rm -rf "$w"/run-*; n=$((${n:-0}+1)); u=$w/run-$n; mkdir -p $u; cp -a "$D/$d" $u/wd; [ -d "$w/tc-$1" ] && cp -a "$w/tc-$1" $u/cc
  (cd $u/wd; TIMEFORMAT=%R; time env PHITEX_CACHE_DIR=$u/cc $3 taskset -c $CORES "$w/b/$1/phitex" build --exact-pdf --no-synctex -j ${J:-8} $m > /dev/null 2> $u/err) 2>&1 | tail -1 > $u/t; say "$2 $(cat $u/t)"; }
CORES=$cores; for b in new; do one $b warm-$b PHITEX_GRAPH=sync; gone; cp -a $u/cc "$w/tc-$b"; rm -rf "$w/tc-$b/docs"; done
for i in $(seq ${REPS:-7}); do for e in ${ENVS//,/ }; do e=${e//+/ }; for J in $(echo ${JS:-8} | tr + " "); do for c in $(echo ${CS:-all} | tr + " "); do case $c in all) CORES=$cores ;; *) CORES=$(echo $cores | cut -d, -f$c) ;; esac; one new "c$c-j$J $e" "$e"; done; done; done; done
say; awk '!/warm|node/&&NF>1{k=$1" "$2" "($3~/=/?$3:""); v[k]=v[k]" "$NF} END{for(k in v){n=split(v[k],x," ");for(i=2;i<=n;i++){t=x[i]+0;for(j=i-1;j>0&&x[j]+0>t;j--)x[j+1]=x[j];x[j+1]=t} print k, x[int((n+1)/2)], "min", x[1], "max", x[n]}}' "$S" | sort | tee -a "$S"
