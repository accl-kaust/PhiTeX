#!/bin/bash
# loadcg.sh: the preambles of DOCS (their bodies empty) at -j1 under
# callgrind, with the loads' records and without: inclusive and own counts.
set -u
S=$r/summary.txt; . bench/par106/common.sh
export CARGO_PROFILE_RELEASE_DEBUG=1; CARGO_TARGET_DIR=$w/t cargo build -q --release -p phitex-cli > "$r/build.txt" 2>&1 || { tail "$r/build.txt" > "$S"; exit 1; }
b=$w/b/cg/phitex; mkdir -p "$w/b/cg"; cp "$w/t/release/phitex" "$b"
for d in ${DOCS:-acm amsldoc grail}; do doc $d; m=$(main_of $d)
  python3 - "$D/$d/$m" <<'PY'
import sys
p=sys.argv[1]; s=open(p,encoding='latin-1').read(); i=s.index('\n\\begin{document}')
open(p,'w',encoding='latin-1').write(s[:i]+'\n\\begin{document}\nx\n\\end{document}\n')
PY
  for i in 1 2; do rm -rf "$w/c-$d/docs"; (cd "$D/$d" && PHITEX_CACHE_DIR=$w/c-$d PHITEX_GRAPH=sync "$b" build --exact-pdf --no-synctex -j 1 $m > /dev/null 2>&1); done
  for k in rec norec; do (x=$w/x-$d-$k; cp -a "$D/$d" "$x"; cp -a "$w/c-$d" "$x-c"; rm -rf "$x-c/docs"
    [ $k = rec ] || find "$x-c" -type d \( -name '*.pkgrecs' -o -name '*.pkgmemo' \) -prune -exec rm -rf {} +
    cd "$x"; PHITEX_CACHE_DIR=$x-c PHITEX_GRAPH=0 valgrind --tool=callgrind --callgrind-out-file="$r/$d-$k.out" "$b" build --exact-pdf --no-synctex -j 1 $m > "$r/$d-$k.txt" 2>&1
    callgrind_annotate --inclusive=yes --threshold=99.9 "$r/$d-$k.out" 2>/dev/null | cut -c1-200 | head -260 > "$r/$d-$k-incl.txt"
    callgrind_annotate --threshold=99 "$r/$d-$k.out" 2>/dev/null | cut -c1-200 | head -120 > "$r/$d-$k-own.txt"
    gzip "$r/$d-$k.out") & done
done; wait
for f in "$r"/*-incl.txt; do echo "$(basename $f) $(grep -m1 'PROGRAM TOTALS' "$f")" >> "$S"; done
exit 0
