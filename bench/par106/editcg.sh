#!/bin/bash
# editcg.sh DOC...: the instructions of each of KINDS' edits (editcg.py), and
# what the profile build's PHITEX_MACRO_PROF says of the long runs.
set -u
S=$r/summary.txt; mkdir -p "$w/b/cg" "$w/b/po"
export CARGO_PROFILE_RELEASE_DEBUG=1 CARGO_PROFILE_RELEASE_STRIP=none
CARGO_TARGET_DIR=$w/t-cg cargo build -q --release -p phitex-cli > "$r/build.txt" 2>&1 & 
CARGO_TARGET_DIR=$w/t-po CARGO_PROFILE_RELEASE_DEBUG=0 cargo build -q --release -p phitex-cli --features phitex-tex/profile,phitex-tex/observe > "$r/build-po.txt" 2>&1; wait
cp "$w/t-cg/release/phitex" "$w/b/cg/phitex" && cp "$w/t-po/release/phitex" "$w/b/po/phitex" || { tail -30 "$r"/build*.txt; exit 1; }
. bench/par106/common.sh
export PHITEX_TIME_LIMIT_SECS=6000
for d in "$@"; do doc $d; m=$(main_of $d)
  ( PHITEX_MACRO_PROF=1 KINDS="$KINDS" python3 -I bench/par106/edits.py "$w/b/po/phitex" "$w/b/po/phitex" "$D/$d" $m "$r/mp-$d" "$cores" 1 1 --exact-pdf > "$r/mp-$d.txt" 2>&1; gzip -f "$r/mp-$d"/*.log ) &
  python3 -I bench/par106/editcg.py "$w/b/cg/phitex" "$D/$d" $m "$r/cg-$d" "$KINDS" 2>&1 | tee -a "$S" &
done; wait
exit 0
