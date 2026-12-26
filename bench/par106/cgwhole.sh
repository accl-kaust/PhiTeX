#!/bin/bash
# cgwhole.sh: a clean -j1 build of DOC under callgrind, inclusive counts and
# the callees of the functions FNS names (a regular expression).
set -u
S=$r/summary.txt; . bench/par106/common.sh; d=${DOC:-amsldoc}; doc $d; m=$(main_of $d)
export CARGO_PROFILE_RELEASE_DEBUG=1; CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli > "$r/build.txt" 2>&1 || { tail "$r/build.txt" > "$S"; exit 1; }
cd "$D/$d"; export PHITEX_CACHE_DIR=$w/cgc
PHITEX_GRAPH=sync "$w/t/release/phitex" build --exact-pdf --no-synctex -j 1 $m > /dev/null 2>&1; rm -rf "$w/cgc/docs"
PHITEX_GRAPH=0 valgrind --tool=callgrind --callgrind-out-file="$r/cg.out" "$w/t/release/phitex" build --exact-pdf --no-synctex -j 1 $m > "$r/cg.txt" 2>&1
callgrind_annotate --inclusive=yes --threshold=99.9 "$r/cg.out" 2>/dev/null | cut -c1-220 | head -170 >> "$S"
callgrind_annotate --tree=calling --inclusive=yes --threshold=99.99 "$r/cg.out" 2>/dev/null | awk -v fns="${FNS:-commit::commit}" 'BEGIN{RS=""} $0 ~ "\\* .*(" fns ")"' | cut -c1-220 | head -150 > "$r/calls.txt"
gzip "$r/cg.out"
