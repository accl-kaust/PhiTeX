#!/bin/bash
# lost.sh: N clean builds of amsldoc by each of ARMS (COMMIT, or COMMIT-norec:
# the kept package loads deleted before each), all arms at once, each on its own
# 12 threads with K builds at a time, against that binary's own -j1 PDF.
set -u
S=$r/summary.txt; N=${N:-300} K=${K:-4} J=${J:-8}
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LC_ALL=C.UTF-8 PHITEX_GRAPH=sync
echo "node ${SLURMD_NODENAME:-?}" >> "$S"
mapfile -t cpus < <(taskset -pc $$ | sed 's/.*: //' | tr , '\n' | awk -F- '{for(i=$1;i<=($2==""?$1:$2);i++)print i}')
one() { local u=$W/$1 j=$2; mkdir -p "$u"; cp -a bench/amsldoc "$u/wd"; [ -d "$W/c" ] && cp -a "$W/c" "$u/c"; rm -f "$u/wd/amsldoc.pdf"
  (cd "$u/wd"; PHITEX_CACHE_DIR=$u/c timeout 60 "$P" build --exact-pdf --no-synctex -j $j amsldoc.tex > out.txt 2>&1; echo "$? $(md5sum < amsldoc.pdf 2>/dev/null | cut -c1-10)" > "$u/r"); }
arm() { local a=$1 b=${1%-norec}; W=$w/a-$a; mkdir -p "$W"; P=$(ls "$w"/bin/$b*/cli/rel/phitex | head -1)
  one warm 8; cp -a "$W/warm/c" "$W/c0"; rm -rf "$W/c0/docs"; [ "$a" = "$b" ] || find "$W/c0" -name '*.pkgmemo' -prune -exec rm -rf {} +
  mv "$W/c0" "$W/c"; local recs; recs=$(find "$W/c" -path '*pkgmemo*' -type f | wc -l)
  one ref 1; local want bad=0 i=0; want=$(cat "$W/ref/r")
  while [ $i -lt $N ]; do ps=(); for k in $(seq $K); do one $((i+k)) $J & ps+=($!); done; wait "${ps[@]}"
    for k in $(seq $K); do u=$W/$((i+k)); [ "$(cat "$u/r")" = "$want" ] || { bad=$((bad+1)); echo "BAD $a $((i+k)): $(cat "$u/r") $(grep -m1 -a error "$u/wd/out.txt")" >> "$S"; }; rm -rf "$u"; done; i=$((i+K)); done
  echo "$a j$J: want $want, $recs record files, $i builds, $bad bad" >> "$S"; }
n=0; ps=(); for a in ${ARMS//,/ }; do set=$(printf '%s,' "${cpus[@]:$((n*12)):12}"); ( taskset -pc "${set%,}" $BASHPID > /dev/null; arm "$a" ) & ps+=($!); n=$((n+1)); done; wait "${ps[@]}"; cat "$S"
