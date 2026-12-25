#!/bin/bash
# lostobs.sh: REV built with `observe`, N clean builds of amsldoc at -j J, K at
# a time, the kept package loads deleted; of each wrong one (and two right) what
# it said, its reads checked again and its nodes (PHITEX_CHECK_READS, NODE_DUMP).
set -u
S=$r/summary.txt; N=${N:-600} K=${K:-10} J=${J:-8} REV=${REV:-551aa3f15}; mkdir -p "$r/keep"
export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC NO_COLOR=1 LC_ALL=C.UTF-8 PHITEX_GRAPH=sync
here=$PWD; mkdir -p "$w/src"; git archive "$REV" | tar x -C "$w/src"; cd "$w/src"
CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli --features phitex-tex/observe > "$r/build.txt" 2>&1 || { tail -30 "$r/build.txt" | tee "$S"; exit 1; }
cd "$here"; P=$w/t/release/phitex; W=$w/l; mkdir -p "$W"
one() { local u=$W/$1 j=$2; shift 2; mkdir -p "$u"; cp -a bench/amsldoc "$u/wd"; [ -d "$W/c" ] && cp -a "$W/c" "$u/c"; rm -f "$u/wd/amsldoc.pdf"
  (cd "$u/wd"; env PHITEX_CACHE_DIR=$u/c "$@" timeout 90 "$P" build --exact-pdf --no-synctex -j $j amsldoc.tex > out.txt 2>&1; echo "$? $(md5sum < amsldoc.pdf 2>/dev/null | cut -c1-10)" > "$u/r"); }
keep() { mkdir -p "$r/keep/$2"; cp "$1"/wd/out.txt "$1"/wd/*.log "$1"/nodes "$1/r" "$r/keep/$2/" 2>/dev/null; gzip -q "$r/keep/$2"/{out.txt,nodes} 2>/dev/null; }
one warm 8 A=1; cp -a "$W/warm/c" "$W/c0"; rm -rf "$W/c0/docs"; find "$W/c0" -name '*.pkgmemo' -prune -exec rm -rf {} +; mv "$W/c0" "$W/c"
t0=$(date +%s%N); one ref 1 A=1; want=$(cat "$W/ref/r"); echo "want $want, a -j1 build $(( ($(date +%s%N)-t0)/1000000 )) ms" | tee -a "$S"
bad=0 good=0 i=0
while [ $i -lt $N ] && [ $bad -lt ${MAXBAD:-8} ]; do ps=(); for k in $(seq $K); do n=$((i+k)); one $n $J PHITEX_CHECK_READS=1 PHITEX_NODE_DUMP=$W/$n/nodes PHITEX_NODE_DUMP_DEFS=1 ${ENVS:-A=1} & ps+=($!); done; wait "${ps[@]}"
  for k in $(seq $K); do n=$((i+k)) u=$W/$((i+k)); st=$(grep -ac '^check_reads: .*' "$u/wd/out.txt")
    if [ "$(cat "$u/r")" != "$want" ]; then bad=$((bad+1)); echo "BAD $n: $(cat "$u/r"), $((st-1)) stale; $(grep -m1 -a '^error' "$u/wd/out.txt")" | tee -a "$S"; keep "$u" bad-$n
    elif [ $good -lt 2 ]; then good=$((good+1)); keep "$u" good-$n; [ $good = 1 ] && grep -a '^check_reads' "$u/wd/out.txt" | head -5 | cut -c1-300 >> "$S"; fi; rm -rf "$u"; done; i=$((i+K)); done
echo "$REV observe j$J: $i builds, $bad bad" | tee -a "$S"
