#!/bin/bash
# cost.sh: the kept runs' cost (PHITEX_RUNCOST: CPU, cycles, instructions,
# cache misses) at -j1 and -j8 under each of ENVS, the medians of REPS builds.
set -u
S=$r/summary.txt; CARGO_TARGET_DIR=$w/t-po cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe || exit 1
. bench/par106/common.sh; mkdir -p "$w/b/po"; cp "$w/t-po/release/phitex" "$w/b/po/phitex"
gone() { while pgrep -f "^$w/b/" > /dev/null; do sleep 0.05; done; }
one() { gone; rm -rf "$w"/run-*; n=$((${n:-0}+1)); u=$w/run-$n; mkdir -p $u; cp -a "$D/$d" $u/wd; [ -d "$w/tc-$d" ] && cp -a "$w/tc-$d" $u/cc
  (cd $u/wd; env PHITEX_CACHE_DIR=$u/cc PHITEX_RUNCOST=1 $2 taskset -c ${3:-$cores} "$w/b/po/phitex" build --exact-pdf --no-synctex -j $J $m > /dev/null 2> $u/err)
  grep -a '^runcost' $u/err | awk -v k="$1" '{o=$2; for(i=4;i<=12;i++)c[i]+=$i} END{printf "%s cpu_ms %.0f Mcycles %.0f Minstr %.0f Mcref %.1f Mcmiss %.2f lock_ms %.0f reads %d wall_ms %.0f runs %d\n",k,c[4]/1e6,c[5]/1e6,c[6]/1e6,c[7]/1e6,c[8]/1e6,c[9]/1e6,c[10],c[11]/1e6,c[12]}' | tee -a "$S"; }
for d in ${DOCS//,/ }; do doc $d; m=$(main_of $d); J=8; one warm-$d PHITEX_GRAPH=sync; gone; cp -a $u/cc "$w/tc-$d"; rm -rf "$w/tc-$d/docs"
for i in $(seq ${REPS:-5}); do J=1 one "$d-j1" A=1; for e in ${ENVS//,/ }; do J=8 one "$d-j8-$e" "$e"; J=8 one "$d-j8-2cores-$e" "$e" $(echo $cores | cut -d, -f1-2); done; done; done
say; sort -k1,1 -k3n "$S" | awk '$2=="cpu_ms"&&!/warm/{if($1!=p&&p!=""){print m[int((n+1)/2)];n=0} p=$1; m[++n]=$0} END{print m[int((n+1)/2)]}' | tee -a "$S"
