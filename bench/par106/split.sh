#!/bin/bash
# split.sh: split.py of clean builds at -j1 and -j$J (8), REPS logged each (the
# one of the middle end is reported), one after the other on their own cores.
set -u
S=$r/summary.txt; O=$r/log; mkdir -p "$O"; DOCS=${DOCS:-amsldoc,acm,grail}; J=${J:-8} REPS=${REPS:-3}
CARGO_TARGET_DIR=$w/t-po cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build.txt" 2>&1 || { grep -m20 -A12 "^error" "$r/build.txt" | tee "$S"; exit 1; }
rm -rf "$w/docs" "$w"/tc-*; mkdir -p "$w/b/po"; cp "$w/t-po/release/phitex" "$w/b/po/"; . bench/par106/common.sh; cp "$w/t-po/release/phitex" "$w/b/po/phitex"
for d in ${DOCS//,/ }; do
  doc $d; m=$(main_of $d); c=$w/tc-$d
  one() { while pgrep -f "^$w/b/" > /dev/null; do sleep 0.05; done; rm -rf "$w/wd" "$w/cc"; cp -a "$D/$d" "$w/wd"; [ -d "$c" ] && cp -a "$c" "$w/cc"; rm -f "$w/wd/${m%.tex}.pdf"; rm -rf "$w/cc/docs"
    (cd "$w/wd" && env PHITEX_CACHE_DIR=$w/cc PHITEX_RUN_LOG=${3:-1} PHITEX_STARTS_REPORT=1 ${ENVS//+/ } taskset -c $cores "$w/b/po/phitex" build --exact-pdf --no-synctex -j $1 $m > /dev/null 2> "$O/$2.err"); say "$2 exit $? md5 $(md5sum < "$w/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10)"; }
  ENVS=${ENVS:-A=1}; one 8 $d-warm 0; while pgrep -f "^$w/b/" > /dev/null; do sleep 0.05; done; cp -a "$w/cc" "$c"
  for i in $(seq $REPS); do one 1 $d-1-$i; one $J $d-$J-$i; done
  for j in 1 $J; do for i in $(seq $REPS); do echo "$(grep -a '^run: ' "$O/$d-$j-$i.err" | sed 's/.*\tt [0-9]* \([0-9]*\) .*/\1/' | sort -n | tail -1) $i"; done | sort -n | sed -n "$(((REPS+1)/2))p" | cut -d' ' -f2 > "$O/mid-$j"; done
  a=$O/$d-1-$(cat "$O/mid-1").err b=$O/$d-$J-$(cat "$O/mid-$J").err; gzip -c "$a" > "$O/$d-1.gz"; gzip -c "$b" > "$O/$d-$J.gz"; rm -f "$O/$d"-*.err
  say; say "=== $d"; python3 bench/par106/split.py "$O/$d-1.gz" "$O/$d-$J.gz" 2>&1 | tee -a "$S"; python3 bench/par106/shape.py "$O/$d-$J.gz" 2>&1 | tee -a "$S"
  # (OFF=1: and without ENVS, on the same cores)
  if [ -n "${OFF:-}" ]; then K=$ENVS; ENVS=A=1; for i in $(seq $REPS); do one $J $d-off-$i; done; ENVS=$K; for i in $(seq $REPS); do echo "$(grep -a '^run: ' "$O/$d-off-$i.err" | sed 's/.*\tt [0-9]* \([0-9]*\) .*/\1/' | sort -n | tail -1) $i"; done | sort -n | sed -n "$(((REPS+1)/2))p" | cut -d' ' -f2 > "$O/mid-off"; gzip -c "$O/$d-off-$(cat "$O/mid-off").err" > "$O/$d-off.gz"; rm -f "$O/$d"-off-*.err; python3 bench/par106/split.py "$O/$d-1.gz" "$O/$d-off.gz" 2>&1 | head -12 | tee -a "$S"; python3 bench/par106/shape.py "$O/$d-off.gz" 2>&1 | tee -a "$S"; fi
done
exit 0
