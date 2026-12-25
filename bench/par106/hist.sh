#!/bin/bash
# hist.sh: the whole edit history of edits.py on one shared cache, copies side
# by side (correctness only): does the PDF on disk follow every edit?
set -u
S=$r/summary.txt; . bench/par106/common.sh; doc amsldoc; B=${B:-rel}
for i in $(seq ${COPIES:-6}); do
  mkdir -p "$w/h$i"; cp -r "$D/amsldoc" "$w/h$i/"
  EDITS_SHARED=1 EDITS_NOPROF=1 python3 bench/par106/edits.py "$w/b/$B/phitex" "$w/b/$B/phitex" "$w/h$i/amsldoc" amsldoc.tex "$r/h$i" 0-1023 "${JS:-1 2 4 8 16}" ${REPS:-5} --exact-pdf > "$r/h$i.txt" 2>&1 &
done
wait
for i in $(seq ${COPIES:-6}); do echo "copy $i: rows with a wrong PDF: $(grep -c "'back': False\|None" "$r/h$i.txt")"; grep -m2 "'back': False\|None" "$r/h$i.txt"; done >> "$S"
exit 0
