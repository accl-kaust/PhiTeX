#!/bin/bash
# revexit.sh: DOC built once from nothing at -j1 and -j8 by each of REVS: the
# exit code, the PDF, the errors told.
set -u
S=$r/summary.txt; . bench/par106/common.sh; d=${DOC:-grail}; doc $d; m=$(main_of $d)
for v in $REVS; do (git clone -q --shared . "$w/s-$v" && git -C "$w/s-$v" checkout -q $v && cd "$w/s-$v" && CARGO_TARGET_DIR=$w/o-$v cargo build -q --release -p phitex-cli > "$r/b-$v.txt" 2>&1) & done; wait
for v in $REVS; do for j in ${JS:-1 8}; do u=$w/u-$v-$j; mkdir -p "$u"; cp -a "$D/$d" "$u/wd"; rm -f "$u/wd/${m%.tex}.pdf"
  (cd "$u/wd" && PHITEX_GRAPH=sync PHITEX_CACHE_DIR=$u/c timeout 600 "$w/o-$v/release/phitex" build --exact-pdf --no-synctex -j $j $m > /dev/null 2> "$r/$v-j$j.err"; echo $? > "$u/e")
  say "$v -j$j exit $(cat "$u/e") md5 $(md5sum < "$u/wd/${m%.tex}.pdf" 2>/dev/null | cut -c1-10) errors $(grep -ac '^error' "$r/$v-j$j.err")"; rm -rf "$u"; done; done
exit 0
