#!/bin/bash
# stale.sh: bench/par106/stale.py, trials side by side (correctness only).
set -u
S=$r/summary.txt; . bench/par106/common.sh; doc amsldoc; mkdir -p "$w/st"
B=${B:-rel}
for i in 1 2 3; do for j in 1 4 8; do
  python3 bench/par106/stale.py "$w/b/$B/phitex" "$D/amsldoc" amsldoc.tex "$w/st" $j ${N:-24} s$i-$j >> "$S" 2>&1 &
  python3 bench/par106/stale.py "$w/b/$B/phitex" "$D/amsldoc" amsldoc.tex "$w/st" $j ${N:-24} r$i-$j reload >> "$S" 2>&1 &
done; done
wait; sort -o "$S" "$S"; exit 0
