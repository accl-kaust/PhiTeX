#!/bin/bash
# j8why.sh DOC...: why an edit takes longer on more threads (j8why.py). KINDS,
# REPS, CFGS.
set -u
S=$r/summary.txt; O=$r/log; mkdir -p "$O" "$w/b/rel" "$w/b/po"
b() { CARGO_TARGET_DIR=$w/t-$1 cargo build -q --release -p phitex-cli ${2:+--features $2} > "$r/build-$1.txt" 2>&1 && cp "$w/t-$1/release/phitex" "$w/b/$1/phitex" || { grep -A12 '^error' "$r/build-$1.txt" | head -40 | tee -a "$S"; }; }
b rel & b po phitex-tex/profile,phitex-tex/observe & wait
[ -x "$w/b/rel/phitex" ] && [ -x "$w/b/po/phitex" ] || exit 1
. bench/par106/common.sh
for d in "$@"; do doc $d
  python3 -I bench/par106/j8why.py "$w/b/rel/phitex" "$w/b/po/phitex" "$D/$d" "$(main_of $d)" "$O" "$cores" "${KINDS:-sentence}" "${REPS:-12}" "${CFGS:-j1:1:all j8:8:all j8l3:8:l3}" 2>&1 | tee -a "$S"
done
gzip -f "$O"/*.err
exit 0
