#!/bin/bash
# hist2.sh: hist.sh small, with the engine's run log: which session's edit
# leaves the PDF behind, and what the output's node did there.
set -u
S=$r/summary.txt; . bench/par106/common.sh; doc amsldoc
export EDITS_SHARED=1 EDITS_NOPROF=1
try() { # NAME JS REPS
  mkdir -p "$w/$1"; cp -r "$D/amsldoc" "$w/$1/"
  python3 bench/par106/edits.py "$w/b/po/phitex" "$w/b/po/phitex" "$w/$1/amsldoc" amsldoc.tex "$r/$1" 0-1023 "$2" $3 --exact-pdf > "$r/$1.txt" 2>&1
  echo "$1 (-j $2, $3 rounds): $(grep -c "'back': False\|None" "$r/$1.txt") wrong"; grep -n "'back': False\|None" "$r/$1.txt" | head -2 | cut -c1-160
}
try a "1 1 1" 1 >> "$S" & try b "1 1 1" 2 >> "$S" & try c "1 1" 5 >> "$S" & try d "1 1 1" 5 >> "$S" & wait
export PHITEX_ROUND_ACCT=1 PHITEX_GRAPH_VERIFY=1
try e "1 1 1" 5 >> "$S" & PHITEX_RUN_LOG=1 try f "1 1 1" 5 >> "$S" & wait
exit 0
