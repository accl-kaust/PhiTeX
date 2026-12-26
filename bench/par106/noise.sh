#!/bin/bash
# noise.sh: amsldoc at -j1 alone, beside processes that only wake and sleep and
# beside busy ones, each on another core: what the machine takes from one
# thread when others are up.
set -u
S=$r/summary.txt; CARGO_TARGET_DIR=$w/t-new cargo build -q --release -p phitex-cli
. bench/par106/common.sh; mkdir -p "$w/b/new"; cp "$w/t-new/release/phitex" "$w/b/new/phitex"
d=amsldoc; doc $d; m=$(main_of $d); gone() { while pgrep -f "^$w/b/" > /dev/null; do sleep 0.05; done; }
one() { gone; rm -rf "$w"/run-*; n=$((${n:-0}+1)); u=$w/run-$n; mkdir -p $u; cp -a "$D/$d" $u/wd; [ -d "$w/tc" ] && cp -a "$w/tc" $u/cc
  (cd $u/wd; TIMEFORMAT=%R; time env PHITEX_CACHE_DIR=$u/cc $2 taskset -c ${3:-$cores} "$w/b/new/phitex" build --exact-pdf --no-synctex -j ${J:-1} $m > /dev/null 2> $u/err) 2>&1 | tail -1 > $u/t; say "$1 $(cat $u/t)"; }
one warm PHITEX_GRAPH=sync; gone; cp -a $u/cc "$w/tc"; rm -rf "$w/tc/docs"
IFS=, read -ra cs <<< "$cores"
bg() { local k=$1 how=$2 i; ps=(); for i in $(seq $k); do taskset -c ${cs[$((i))]} python3 -c "
import time
while True:
    $how" & ps+=($!); done; }
for i in $(seq ${REPS:-5}); do
  one alone A=1 ${cs[0]}
  one alone-free A=1
  for k in 1 2 7; do
    bg $k 'time.sleep(0.0001)'; one wakers-$k A=1 ${cs[0]}; kill "${ps[@]}"; wait 2>/dev/null
    bg $k 'pass'; one busy-$k A=1 ${cs[0]}; kill "${ps[@]}"; wait 2>/dev/null
  done
  J=8 one j8-on-1-core A=1 ${cs[0]}
  J=8 one j8-ahead0-on-1-core PHITEX_AHEAD=0 ${cs[0]}
  J=8 one j8-ahead0-on-2-cores PHITEX_AHEAD=0 ${cs[0]},${cs[1]}
done
say; awk '!/warm|node/&&NF>1{k=$1; v[k]=v[k]" "$NF} END{for(k in v){n=split(v[k],x," ");for(i=2;i<=n;i++){t=x[i]+0;for(j=i-1;j>0&&x[j]+0>t;j--)x[j+1]=x[j];x[j+1]=t} print k, x[int((n+1)/2)], "min", x[1], "max", x[n]}}' "$S" | sort | tee -a "$S"
