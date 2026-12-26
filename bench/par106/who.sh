#!/bin/bash
# who.sh: which nodes of a clean build run more than once and what refuted
# each run (bench/intermed/): the logs of one traced build of each of DOCS at
# each of JS, REPS times, and classify.py's summary. ENVS="A=1+B=2,C=3":
# variants v1, v2, ...
set -u
S=$r/summary.txt; O=$r/log; mkdir -p "$O"; DOCS=${DOCS:-amsldoc,acm} JS=${JS:-1,8} REPS=${REPS:-2} ENVS=${ENVS:-A=1}
CARGO_TARGET_DIR=$w/t-po cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 || { grep -A12 '^error' "$r/build.txt" | head -40 | tee "$S"; exit 1; }
. bench/par106/common.sh; P=$w/t-po/release/phitex
export PHITEX_GRAPH=0
gone() { while pgrep -f "^$P " > /dev/null; do sleep 0.05; done; }
one() { local d=$1 j=$2 u=$w/one m log=$3; m=$(main_of $d); shift 3
  rm -rf "$u"; mkdir -p "$u"; cp -a "$D/$d" "$u/wd"; [ -d "$w/c-$d" ] && cp -a "$w/c-$d" "$u/cc"; rm -f "$u/wd/${m%.tex}.pdf"
  (cd "$u/wd"; env PHITEX_CACHE_DIR=$u/cc "$@" taskset -c $cores "$P" build --exact-pdf --no-synctex -j $j $m > out.txt 2> err.txt); gone
  gzip -c "$u/wd/err.txt" > "$log"; echo "$d j$j $(md5sum < "$u/wd/${m%.tex}.pdf" | cut -c1-10)" >> "$S"; }
for d in ${DOCS//,/ }; do doc $d; one $d 8 /dev/null PHITEX_GRAPH=sync; rm -rf "$w/c-$d"; cp -a "$w/one/cc" "$w/c-$d"; rm -rf "$w/c-$d/docs"; done
n=0; for E in ${ENVS//,/ }; do n=$((n+1)); echo "v$n $E" >> "$S"; done
for i in $(seq $REPS); do for d in ${DOCS//,/ }; do for j in ${JS//,/ }; do n=0; for E in ${ENVS//,/ }; do n=$((n+1))
  l=$O/$d-j$j-v$n-$i
  # (LIGHT=1: the runs' times alone, near a build's own pace)
  [ -z "${LIGHT:-}" ] || { one $d $j $l.gz PHITEX_RUN_LOG=1 PHITEX_TEX_TIME=1 PHITEX_TIMELINE_ALL=1 ${LOGS_ENV:-A=1} ${E//+/ }; continue; }
  one $d $j $l.gz PHITEX_RUN_LOG=1 PHITEX_INTERMED_LOG=1 PHITEX_RUN_TIMES=1 PHITEX_TEX_TIME=1 PHITEX_TIMELINE_ALL=1 ${E//+/ }
  python3 -I bench/intermed/parse.py $l.gz $l.pkl >> "$S" 2>&1 && python3 -I bench/intermed/classify.py $l.pkl --json $l.json > /dev/null 2>> "$S"
done; done; done; done
exit 0
