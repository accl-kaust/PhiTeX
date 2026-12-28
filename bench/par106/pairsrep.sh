#!/bin/bash
# pairsrep.sh: pairs.sh's count of CLASSES in LAYOUT, REPS times, this tree's
# observe build and BASE_REV's: how often a load's record is told to leave
# what its run does not, and the order its decisions were made in.
set -u
S=$r/summary.txt; export SOURCE_DATE_EPOCH=1700000000 FORCE_SOURCE_DATE=1 TZ=UTC LC_ALL=C.UTF-8
git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q $BASE_REV
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/b-$2.txt" 2>&1 && mkdir -p "$w/pb/$2" && cp "$w/t-$2/release/phitex" "$w/pb/$2/phitex"); }
b . new & b "$w/baset" base & wait
for i in $(seq ${REPS:-20}); do for v in new base; do
  python3 bench/par106/pairs.py count "$w/pb/$v/phitex" "$r/log/$v-$i" > "$w/o.txt" 2>> "$r/err.txt"
  echo "$v $i $(grep "^pairs:" "$w/o.txt")" >> "$S"
  if grep -q WRONG "$w/o.txt"; then grep -h "WRONG" "$w/o.txt" | cut -c1-150 >> "$S"; grep -ha "^pkgmemo: load\|^memo-check" "$r/log/$v-$i"/*-check.err | cut -c1-110 >> "$S"; else rm -rf "$r/log/$v-$i"; fi
done; done
grep "pairs:" "$S" | awk '{n[$1]++; bad[$1]+=($6>0)} END {for (v in n) print v, bad[v] "/" n[v], "rounds with a wrong one"}' >> "$S"
exit 0
