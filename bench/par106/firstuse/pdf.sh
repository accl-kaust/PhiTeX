#!/bin/bash
# pdf.sh: DOCS built at -j1 and -j$J by this tree, REPS each: the PDFs and logs
# kept, a build whose PDF is not the -j1 build's with its refute log (observe).
set -u
S=$r/summary.txt; J=${J:-8} REPS=${REPS:-3} DOCS=${DOCS:-grail}
F="--features phitex-tex/profile,phitex-tex/observe"; [ -z "${REL:-}" ] || F=
CARGO_TARGET_DIR=$w/t-new cargo build -q --release -p phitex-cli $F > "$r/build.txt" 2>&1 || { grep -A12 '^error' "$r/build.txt" | head -40 | tee "$S"; exit 1; }
. bench/par106/common.sh; mkdir -p "$w/b/new"; cp "$w/t-new/release/phitex" "$w/b/new/phitex"
gone() { while pgrep -f "^$w/b/" > /dev/null; do sleep 0.05; done; }
one() { gone; rm -rf "$w/wd" "$w/cc"; cp -a "$D/$1" "$w/wd"; [ -d "$w/c-$1" ] && cp -a "$w/c-$1" "$w/cc"; m=$(main_of $1); rm -f "$w/wd/${m%.tex}.pdf"
  (cd "$w/wd"; env PHITEX_CACHE_DIR=$w/cc PHITEX_END_CHECK=1 PHITEX_REFUTE_LOG=1 PHITEX_RUN_LOG=1 ${ENVS:-A=1} timeout 300 taskset -c $cores "$w/b/new/phitex" build --exact-pdf --no-synctex -j $2 $m > out.txt 2> err.txt; echo $? > e.txt); h=$(md5sum < "$w/wd/${m%.tex}.pdf" | cut -c1-10)
  say "$1 j$2 exit $(cat "$w/wd/e.txt") md5 $h errors $(grep -ac '^!' "$w/wd/${m%.tex}.log") end-check $(grep -ac '^end-check:' "$w/wd/err.txt")"
  [ -f "$r/$1-$h.pdf" ] || { cp "$w/wd/${m%.tex}.pdf" "$r/$1-$h.pdf"; cp "$w/wd/${m%.tex}.log" "$r/$1-$h.log"; gzip -c "$w/wd/err.txt" > "$r/$1-$h.err.gz"; }; }
for d in ${DOCS//,/ }; do doc $d; one $d 8; gone; cp -a "$w/cc" "$w/c-$d"; rm -rf "$w/c-$d/docs"; one $d 1; for i in $(seq $REPS); do one $d $J; done; done
