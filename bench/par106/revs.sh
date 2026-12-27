#!/bin/bash
# revs.sh: clean builds of each of DOCS at each of JS by the binaries of REVS
# (commits, comma-separated) in turn, REPS rounds, the package loads kept: the
# medians, s.
set -u
S=$r/summary.txt; DOCS=${DOCS:-acm} JS=${JS:-1} REPS=${REPS:-11}; ORIG=$PWD
for v in ${REVS//,/ }; do git clone -q --shared . "$w/s-$v" && git -C "$w/s-$v" checkout -q $v || exit 1
  (cd "$w/s-$v"; CARGO_TARGET_DIR=$w/t-$v cargo build -q --release -p phitex-cli > "$r/build-$v.txt" 2>&1) & done; wait
cd "$ORIG"; . bench/par106/common.sh
one() { local d=$1 j=$2 v=$3 u=$w/one m; m=$(main_of $d); rm -rf "$u"; mkdir -p "$u"; cp -a "$D/$d" "$u/wd"; [ -d "$w/c-$d-$v" ] && cp -a "$w/c-$d-$v" "$u/cc"; rm -f "$u/wd/${m%.tex}.pdf"
  while pgrep -f "/release/phitex " > /dev/null; do sleep 0.05; done
  (cd "$u/wd"; TIMEFORMAT='%R %U %S'; { time PHITEX_CACHE_DIR=$u/cc PHITEX_GRAPH=$4 taskset -c $cores "$w/t-$v/release/phitex" build --exact-pdf --no-synctex -j $j $m > /dev/null 2>&1; } 2> "$u/t")
  echo "$v $d j$j $(cat "$u/t") $(md5sum < "$u/wd/${m%.tex}.pdf" | cut -c1-10)"; }
for d in ${DOCS//,/ }; do doc $d; for v in ${REVS//,/ }; do one $d 8 $v sync; rm -rf "$w/c-$d-$v"; cp -a "$w/one/cc" "$w/c-$d-$v"; rm -rf "$w/c-$d-$v/docs"; done; done
for i in $(seq $REPS); do for d in ${DOCS//,/ }; do for j in ${JS//,/ }; do for v in ${REVS//,/ }; do one $d $j $v 0 >> "$r/runs.txt"; done; done; done; done
python3 -I - "$r/runs.txt" <<'P' | tee -a "$S"
import sys, collections, statistics as s
t = collections.defaultdict(list)
for l in open(sys.argv[1]):
    # (bash's own `time` may print a carry as 3.:00: left out)
    v, d, j, a, u, y, m = l.split()
    if ':' in a + u + y: continue
    t[d, j, v].append((float(a), float(u), float(y), m))
for k, x in t.items():
    print(*k, "wall %.3f user %.3f sys %.3f" % tuple(s.median(q[i] for q in x) for i in range(3)), *sorted({q[3] for q in x}))
P
