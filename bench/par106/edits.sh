#!/bin/bash
# edits.sh DOC...: bench/par106/edits.py on the cluster job's documents.
# The binaries come from a store under $w/bin holding "rel" and "po"; JS, REPS.
set -u
O=$r/log; mkdir -p "$O"; S=$r/summary.txt; JS=${JS:-"1 2 4 8 16"} REPS=${REPS:-5}
. bench/par106/common.sh
for d in "$@"; do
  doc $d
  python3 -I bench/par106/edits.py "$w/b/rel/phitex" "$w/b/po/phitex" "$D/$d" "$(main_of $d)" "$O" "$cores" "$JS" "$REPS" --exact-pdf 2>&1 | tee -a "$S"
done
exit 0
