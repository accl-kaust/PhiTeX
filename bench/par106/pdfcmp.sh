#!/bin/bash
# pdfcmp.sh DOC...: a clean build of each document by BASE_REV's binary and
# by this tree's at each of JS: the PDF's and the read-back files' md5; a
# pair that differs is kept (log/).
set -u
S=$r/summary.txt; JS=${JS:-"1 8"}; mkdir -p "$r/log" "$w/b/base" "$w/b/new"
git clone -q --shared . "$w/baset" && git -C "$w/baset" checkout -q "$BASE_REV" || exit 1
b() { (cd "$1" && CARGO_TARGET_DIR=$w/t-$2 cargo build -q --release -p phitex-cli > "$r/build-$2.txt" 2>&1 && cp "$w/t-$2/release/phitex" "$w/b/$2/phitex") || { echo "build $2 failed" >> "$S"; tail -20 "$r/build-$2.txt" >> "$S"; exit 1; }; }
b . new & b "$w/baset" base & wait
. bench/par106/common.sh
for d in "$@"; do doc $d; m=$(main_of $d); n=$(basename "$m" .tex)
  for j in $JS; do for v in base new; do
    rm -rf "$w/c"; cp -a "$D/$d" "$w/c"
    (cd "$w/c" && PHITEX_GRAPH=0 PHITEX_CACHE_DIR=$w/cc-$v taskset -c "$cores" "$w/b/$v/phitex" build -j $j "$m" > "$r/log/$d-$v-j$j.out" 2>&1)
    for e in pdf aux toc out bbl ind log; do [ -f "$w/c/$n.$e" ] && cp "$w/c/$n.$e" "$r/log/$d-$v-j$j.$e"; done
  done
  for e in pdf aux toc out bbl ind; do a=$r/log/$d-base-j$j.$e; c=$r/log/$d-new-j$j.$e
    [ -f "$a" ] || continue
    if cmp -s "$a" "$c"; then echo "$d j$j $e same" >> "$S"; rm -f "$a" "$c"; else echo "$d j$j $e DIFFERENT" >> "$S"; fi
  done; done
done
cat "$S"
